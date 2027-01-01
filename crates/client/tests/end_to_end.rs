//! 真的客户端进程连真的服务端：重启、强杀、断网之后，每件事至多做一次、结局不丢。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{Server, shell, until};
use muliao_protocol::*;
use muliao_server::execution::{ClientId, Request, Settled};

struct Client(Child);

impl Client {
    fn start(state: &Path, server: SocketAddr, token: &str) -> Self {
        let config = state.with_extension("toml");
        let text = format!("server = \"ws://{server}\"\ntoken = \"{token}\"\nstate_dir = \"{}\"\n", state.display());
        fs::write(&config, text).unwrap();
        Self(Command::new(env!("CARGO_BIN_EXE_muliao-client")).arg(&config).spawn().unwrap())
    }

    /// SIGKILL，像掉电或崩溃。
    fn crash(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }

    fn quit(mut self) {
        // SAFETY: 只发信号给自己起的子进程
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct World {
    dir: tempfile::TempDir,
    data: PathBuf,
    server: Server,
    id: ClientId,
    token: String,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let server = Server::start(&data, None);
        let (id, token) = server.add_client(&data);
        Self { dir, data, server, id, token }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn client(&self) -> Client {
        Client::start(&self.dir.path().join("state"), self.server.address, &self.token)
    }

    fn submit(&self, operation: Operation) -> CallId {
        self.server.submit(self.id, &self.work(), operation)
    }

    fn restart_server(self, between: impl FnOnce()) -> Self {
        let address = self.server.kill();
        between();
        let server = Server::start(&self.data, Some(address));
        Self { server, ..self }
    }

    fn lines(&self, file: &str) -> usize {
        fs::read_to_string(self.work().join(file)).map_or(0, |s| s.lines().count())
    }
}

fn ended(settled: &Settled) -> (ShellEnd, &str) {
    match settled {
        Settled::Finished(Outcome::Shell { end, output }) => (*end, std::str::from_utf8(&output.head.0).unwrap()),
        other => panic!("{other:?}"),
    }
}

const OK: ShellEnd = ShellEnd::Exited { code: 0 };

#[test]
fn runs_commands_and_moves_files() {
    let w = World::new();
    let _client = w.client();
    let call = w.server.submit_with(w.id, &w.work(), shell("echo $TOKEN $MULIAO_WORKSPACE"), &["TOKEN"]);
    assert_eq!(ended(&w.server.wait(call)), (OK, &*format!("[secret:TOKEN] {}\n", w.work().display())));

    let missing = w.server.submit_with(w.id, &w.work(), shell("touch never"), &["MISSING"]);
    assert_eq!(w.server.wait(missing), Settled::NotStarted("no secret MISSING".into()));
    assert!(!w.work().join("never").exists());

    let content = Bytes(vec![7; MAX_CONTENT]);
    let file = WriteFile { path: "a/b".into(), content: content.clone(), expect: Expect::Absent };
    let write = w.submit(Operation::WriteFiles(WriteFiles { files: vec![file] }));
    assert_eq!(w.server.wait(write), Settled::Finished(Outcome::Written));
    let read = w.submit(Operation::ReadFile(ReadFile { path: "a/b".into(), offset: 0, limit: MAX_CONTENT }));
    let expected = Outcome::File { content, size: MAX_CONTENT as u64 };
    assert!(w.server.wait(read) == Settled::Finished(expected));

    let slow = w.submit(shell("echo first; sleep 30"));
    until("live output arrives", || w.server.execution.recent_output(slow).as_deref() == Some("first\n"));
    w.server.block(w.server.execution.cancel(slow)).unwrap();
    assert_eq!(ended(&w.server.wait(slow)), (ShellEnd::Canceled, "first\n"));
    assert_eq!(w.server.execution.recent_output(slow), None);
}

#[test]
fn a_server_restart_does_not_disturb_commands() {
    let w = World::new();
    let _client = w.client();
    let during = w.submit(shell("echo x >> during; sleep 1; echo finished while away"));
    let across = w.submit(shell("echo x >> across; while [ ! -e go ]; do sleep 0.1; done; echo finished after"));
    until("both run", || w.lines("during") == 1 && w.lines("across") == 1);
    let w = w.restart_server(|| std::thread::sleep(Duration::from_millis(1500)));
    assert_eq!(ended(&w.server.wait(during)), (OK, "finished while away\n"));
    fs::write(w.work().join("go"), "").unwrap();
    assert_eq!(ended(&w.server.wait(across)), (OK, "finished after\n"));
    assert_eq!((w.lines("during"), w.lines("across")), (1, 1), "nothing ran twice");
}

#[test]
fn a_client_that_dies_reports_interruption_and_never_repeats() {
    let w = World::new();
    let client = w.client();
    let crashed = w.submit(shell("echo x >> crashed; sleep 20"));
    until("it runs", || w.lines("crashed") == 1);
    client.crash();
    let client = w.client();
    assert_eq!(w.server.wait(crashed), Settled::Finished(Outcome::Interrupted));

    let quit = w.submit(shell("echo $$ >> quit; exec sleep 60"));
    until("it runs", || w.lines("quit") == 1);
    client.quit();
    let pid: i32 = fs::read_to_string(w.work().join("quit")).unwrap().trim().parse().unwrap();
    // SAFETY: 信号 0 只查进程在不在
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "a clean exit takes its commands along");
    let _client = w.client();
    assert_eq!(w.server.wait(quit), Settled::Finished(Outcome::Interrupted));
    assert_eq!((w.lines("crashed"), w.lines("quit")), (1, 1));
}

#[test]
fn work_waits_for_an_offline_client_unless_canceled() {
    let w = World::new();
    let (run, drop) = (w.submit(shell("echo ran")), w.submit(shell("touch dropped")));
    w.server.block(w.server.execution.cancel(drop)).unwrap();
    assert_eq!(w.server.wait(drop), Settled::Canceled);
    let _client = w.client();
    assert_eq!(ended(&w.server.wait(run)), (OK, "ran\n"));
    assert!(!w.work().join("dropped").exists());
}

#[test]
fn losing_the_journal_or_the_client_settles_as_lost() {
    let w = World::new();
    let client = w.client();
    let wiped = w.submit(shell("echo x >> wiped; sleep 20"));
    until("it runs", || w.lines("wiped") == 1);
    client.crash();
    fs::remove_dir_all(w.dir.path().join("state")).unwrap();
    let _client = w.client();
    assert_eq!(w.server.wait(wiped), Settled::Lost);

    let removed = w.submit(shell("echo x >> removed; sleep 20"));
    until("it runs", || w.lines("removed") == 1);
    w.server.block(w.server.execution.remove_client(w.id)).unwrap();
    assert_eq!(w.server.wait(removed), Settled::Lost);
    until("it is disconnected", || !w.server.execution.is_online(w.id));
    assert_eq!((w.lines("wiped"), w.lines("removed")), (1, 1));
}

/// 两边同时在发大消息，谁也不能因为自己在发就不收。
#[test]
fn large_messages_flow_both_ways_at_once() {
    let w = World::new();
    fs::create_dir_all(w.work()).unwrap();
    fs::write(w.work().join("big"), vec![7; MAX_CONTENT]).unwrap();
    let read = || Operation::ReadFile(ReadFile { path: "big".into(), offset: 0, limit: MAX_CONTENT });
    let write = |n| WriteFile { path: format!("o{n}"), content: Bytes(vec![1; MAX_CONTENT]), expect: Expect::Absent };
    let calls: Vec<_> = (0..4)
        .flat_map(|n| [w.submit(read()), w.submit(Operation::WriteFiles(WriteFiles { files: vec![write(n)] }))])
        .collect();
    let _client = w.client();
    for call in calls {
        assert!(matches!(w.server.wait(call), Settled::Finished(Outcome::File { .. } | Outcome::Written)));
    }
}

/// 编码后会膨胀的内容：要么照常送到，要么提交时就拒绝，不能让连接反复断开。
#[test]
fn awkward_sizes_do_not_poison_the_connection() {
    let w = World::new();
    let _client = w.client();
    let command = format!("head -c {MAX_CONTENT} /dev/zero");
    let zeros = Shell { command, timeout_ms: None, output_limit: MAX_CONTENT, log: None };
    let zeros = w.submit(Operation::Shell(zeros));
    assert!(ended(&w.server.wait(zeros)) == (OK, &*"\0".repeat(MAX_CONTENT)));

    let refused = |operation| {
        let request = Request { client: w.id, cwd: "/tmp".into(), secrets: Default::default(), operation };
        w.server.block(w.server.execution.submit(request)).is_err()
    };
    assert!(refused(shell(&"\u{1}".repeat(2 << 20))));
    assert!(refused(Operation::ReadFile(ReadFile { path: "a".into(), offset: 0, limit: MAX_CONTENT + 1 })));
    let huge = w.server.submit_with(w.id, &w.work(), shell("true"), &["HUGE"]);
    assert_eq!(w.server.wait(huge), Settled::NotStarted("the secrets are too large".into()));
    assert_eq!(ended(&w.server.wait(w.submit(shell("echo ok")))), (OK, "ok\n"));
}

/// 派发之后备份，做完之后恢复：库里它还没结局，但不能再做一遍。
#[test]
fn restoring_a_backup_does_not_repeat_commands() {
    let w = World::new();
    let _client = w.client();
    let call = w.submit(shell("echo x >> ran; while [ ! -e go ]; do sleep 0.1; done"));
    until("it runs", || w.lines("ran") == 1);
    let restored = w.dir.path().join("restored");
    fs::create_dir(&restored).unwrap();
    let live = rusqlite::Connection::open(w.data.join("muliao.db")).unwrap();
    live.execute("VACUUM INTO ?1", [restored.join("muliao.db").to_str().unwrap()]).unwrap();
    drop(live);
    fs::write(w.work().join("go"), "").unwrap();
    assert_eq!(ended(&w.server.wait(call)), (OK, ""));
    until("the client forgets it", || fs::read_dir(w.dir.path().join("state/calls")).unwrap().count() == 0);
    let w = World { data: restored, ..w }.restart_server(|| ());
    assert_eq!(w.server.wait(call), Settled::Lost);
    assert_eq!(ended(&w.server.wait(w.submit(shell("echo next")))), (OK, "next\n"));
    assert_eq!(w.lines("ran"), 1);
}

/// 中间隔一个会反复掐断全部连接的代理，同时不停地派活。
#[test]
fn every_command_runs_exactly_once_over_a_flaky_network() {
    let w = World::new();
    let flaky = Arc::new(AtomicBool::new(true));
    let (proxy, cuts) = (flaky_proxy(w.server.address, flaky.clone()), 12);
    let _client = Client::start(&w.dir.path().join("state"), proxy, &w.token);
    let mut calls = Vec::new();
    for _ in 0..cuts {
        for _ in 0..5 {
            let n = calls.len();
            calls.push(w.submit(shell(&format!("echo {n} >> log; sleep 0.{}; echo {n}", n % 5))));
        }
        std::thread::sleep(Duration::from_millis(450));
    }
    flaky.store(false, Ordering::SeqCst);
    for (n, call) in calls.iter().enumerate() {
        assert_eq!(ended(&w.server.wait(*call)), (OK, &*format!("{n}\n")));
    }
    let mut ran: Vec<usize> =
        fs::read_to_string(w.work().join("log")).unwrap().lines().map(|l| l.parse().unwrap()).collect();
    ran.sort();
    assert_eq!(ran, (0..calls.len()).collect::<Vec<_>>());
    let left = || fs::read_dir(w.dir.path().join("state/calls")).unwrap().count();
    until("the client forgets what is settled", || left() == 0);
}

fn flaky_proxy(target: SocketAddr, flaky: Arc<AtomicBool>) -> SocketAddr {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            for n in 0u64.. {
                let (mut inbound, _) = listener.accept().await.unwrap();
                let flaky = flaky.clone();
                tokio::spawn(async move {
                    let mut outbound = tokio::net::TcpStream::connect(target).await.unwrap();
                    // 每条连接活的时间不一样，掐在握手、派发、上报的不同时刻
                    let life = Duration::from_millis(5 + n * 37 % 260);
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
                        () = async {
                            tokio::time::sleep(life).await;
                            if !flaky.load(Ordering::SeqCst) {
                                std::future::pending::<()>().await;
                            }
                        } => {}
                    }
                });
            }
        });
    });
    rx.recv().unwrap()
}
