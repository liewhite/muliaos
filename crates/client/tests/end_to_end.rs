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

use common::{Server, request, shell, until};
use muliao_protocol::*;
use muliao_server::execution::{Call, ClientId, Settled, SubmitError, WhyNot, WhyUnknown};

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

    fn submit<P: Primitive>(&self, operation: P) -> Call<P> {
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

fn ended(settled: &Settled<ShellDone>) -> (ShellEnd, &str) {
    match settled {
        Settled::Done(ShellDone { end, output }) => (*end, std::str::from_utf8(&output.head.0).unwrap()),
        other => panic!("{other:?}"),
    }
}

fn read(path: &str) -> ReadFile {
    ReadFile { path: path.into(), offset: 0, limit: Limit::MAX }
}

fn create(path: &str, content: Vec<u8>) -> WriteFiles {
    WriteFiles { files: vec![WriteFile { path: path.into(), content: Bytes(content), expect: Expect::Absent }] }
}

const LOST: Settled<ShellDone> = Settled::Unknown(WhyUnknown::Lost);
const INTERRUPTED: Settled<ShellDone> = Settled::Unknown(WhyUnknown::Interrupted);

const OK: ShellEnd = ShellEnd::Exited { code: 0 };

#[test]
fn runs_commands_and_moves_files() {
    let w = World::new();
    let _client = w.client();
    let call = w.server.submit_with(w.id, &w.work(), shell("echo $TOKEN $MULIAO_WORKSPACE"), &["TOKEN"]);
    assert_eq!(ended(&w.server.wait(call)), (OK, &*format!("[secret:TOKEN] {}\n", w.work().display())));

    let missing = w.server.submit_with(w.id, &w.work(), shell("touch never"), &["MISSING"]);
    assert_eq!(w.server.wait(missing), Settled::NotExecuted(WhyNot::SecretDenied("no secret MISSING".into())));
    assert!(!w.work().join("never").exists());

    let content = vec![7; MAX_CONTENT];
    assert_eq!(w.server.wait(w.submit(create("a/b", content.clone()))), Settled::Done(()));
    let chunk = FileChunk { content: Bytes(content), size: MAX_CONTENT as u64 };
    assert!(w.server.wait(w.submit(read("a/b"))) == Settled::Done(chunk));
    match w.server.wait(w.submit(read("missing"))) {
        Settled::Failed(failure) => assert_eq!(failure.effect, Effect::Nothing),
        other => panic!("{other:?}"),
    }

    let slow = w.submit(shell("echo first; sleep 30"));
    until("live output arrives", || w.server.execution.recent_output(slow.id()).as_deref() == Some("first\n"));
    w.server.block(w.server.execution.cancel(slow.id())).unwrap();
    assert_eq!(ended(&w.server.wait(slow)), (ShellEnd::Canceled, "first\n"));
    assert_eq!(w.server.execution.recent_output(slow.id()), None);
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
    assert_eq!(w.server.wait(crashed), INTERRUPTED);

    let quit = w.submit(shell("echo $$ >> quit; exec sleep 60"));
    until("it runs", || w.lines("quit") == 1);
    client.quit();
    let pid: i32 = fs::read_to_string(w.work().join("quit")).unwrap().trim().parse().unwrap();
    // SAFETY: 信号 0 只查进程在不在
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "a clean exit takes its commands along");
    let _client = w.client();
    assert_eq!(w.server.wait(quit), INTERRUPTED);
    assert_eq!((w.lines("crashed"), w.lines("quit")), (1, 1));
}

#[test]
fn work_waits_for_an_offline_client_unless_canceled() {
    let w = World::new();
    let (run, drop) = (w.submit(shell("echo ran")), w.submit(shell("touch dropped")));
    assert!(w.server.block(w.server.execution.release(run.id())).is_err(), "it is not over yet");
    w.server.block(w.server.execution.cancel(drop.id())).unwrap();
    assert_eq!(w.server.wait(drop), Settled::NotExecuted(WhyNot::Canceled));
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
    assert_eq!(w.server.wait(wiped), LOST);

    let removed = w.submit(shell("echo x >> removed; sleep 20"));
    until("it runs", || w.lines("removed") == 1);
    w.server.block(w.server.execution.remove_client(w.id)).unwrap();
    assert_eq!(w.server.wait(removed), LOST);
    until("it is disconnected", || !w.server.execution.is_online(w.id));
    assert_eq!((w.lines("wiped"), w.lines("removed")), (1, 1));
}

/// 两边同时在发大消息，谁也不能因为自己在发就不收。
#[test]
fn large_messages_flow_both_ways_at_once() {
    let w = World::new();
    fs::create_dir_all(w.work()).unwrap();
    fs::write(w.work().join("big"), vec![7; MAX_CONTENT]).unwrap();
    let calls: Vec<_> =
        (0..4).map(|n| (w.submit(read("big")), w.submit(create(&format!("o{n}"), vec![1; MAX_CONTENT])))).collect();
    let _client = w.client();
    for (read, write) in calls {
        assert!(matches!(w.server.wait(read), Settled::Done(chunk) if chunk.content.0.len() == MAX_CONTENT));
        assert_eq!(w.server.wait(write), Settled::Done(()));
    }
}

/// 编码后会膨胀的内容：要么照常送到，要么提交时就拒绝，不能让连接反复断开。
#[test]
fn awkward_sizes_do_not_poison_the_connection() {
    let w = World::new();
    let _client = w.client();
    let command = format!("head -c {MAX_CONTENT} /dev/zero");
    let zeros = Shell { command, timeout_ms: None, output_limit: Limit::MAX, log: None };
    let zeros = w.submit(zeros);
    assert!(ended(&w.server.wait(zeros)) == (OK, &*"\0".repeat(MAX_CONTENT)));

    let swollen = request(w.id, &w.work(), shell(&"\u{1}".repeat(2 << 20)), &[]);
    let refused = w.server.block(w.server.execution.submit(Call::new(), swollen));
    assert!(matches!(refused, Err(SubmitError::TooLarge(_))));
    let huge = w.server.submit_with(w.id, &w.work(), shell("true"), &["HUGE"]);
    assert_eq!(w.server.wait(huge), Settled::NotExecuted(WhyNot::SecretDenied("the secrets are too large".into())));
    assert_eq!(ended(&w.server.wait(w.submit(shell("echo ok")))), (OK, "ok\n"));
}

/// 调用方存下编号、提交、等结局、释放，中途重启就从头再来：只做一次。
#[test]
fn submitting_again_after_a_restart_runs_once() {
    let w = World::new();
    let _client = w.client();
    let call = Call::<Shell>::new();
    let again = || request(w.id, &w.work(), shell("echo x >> ran; echo done"), &[]);
    let submit = |server: &Server, call, request| server.block(server.execution.submit(call, request));
    let asked = [again(), again(), again()];
    let other = request(w.id, &w.work(), shell("echo other"), &[]);
    let [first, second, third] = asked;
    submit(&w.server, call, first).unwrap();
    submit(&w.server, call, second).unwrap();
    let w = w.restart_server(|| ());
    submit(&w.server, call, third).unwrap();
    assert!(matches!(submit(&w.server, call, other), Err(SubmitError::Conflict(_))));
    assert_eq!(ended(&w.server.wait(call)), (OK, "done\n"));
    assert_eq!(w.lines("ran"), 1);

    let release = || w.server.block(w.server.execution.release(call.id()));
    release().unwrap();
    release().unwrap();
    assert!(w.server.block(w.server.execution.wait(call)).is_err(), "it is forgotten");
}

/// secret 一时取不到不算失败，也不耽误后面的。
#[test]
fn unavailable_secrets_are_tried_again() {
    let w = World::new();
    let _client = w.client();
    let flaky = w.server.submit_with(w.id, &w.work(), shell("test -n \"$FLAKY\" && ls"), &["FLAKY"]);
    let next = w.submit(shell("touch next"));
    assert_eq!(ended(&w.server.wait(next)).0, OK);
    assert_eq!(ended(&w.server.wait(flaky)), (OK, "next\n"));
}

/// vault 没有回音：要 secret 的等着，别的照跑，连接也不断。
#[test]
fn a_stuck_vault_does_not_block_the_client() {
    let w = World::new();
    let _client = w.client();
    let stuck = [(); 3].map(|()| w.server.submit_with(w.id, &w.work(), shell("touch never"), &["STUCK"]));
    let begun = std::time::Instant::now();
    assert_eq!(ended(&w.server.wait(w.submit(shell("echo ok")))), (OK, "ok\n"));
    assert!(begun.elapsed() < Duration::from_secs(9), "only one of them was waited for");
    for call in stuck {
        w.server.block(w.server.execution.cancel(call.id())).unwrap();
        assert_eq!(w.server.wait(call), Settled::NotExecuted(WhyNot::Canceled));
    }
    assert!(!w.work().join("never").exists());
}

/// 备份里调用方已存下编号、执行领域还没有：恢复后先重新提交、再让客户端连上，就不会再做一遍。
#[test]
fn resubmitting_before_clients_connect_survives_a_restore() {
    let w = World::new();
    let client = w.client();
    let restored = w.dir.path().join("restored");
    fs::create_dir(&restored).unwrap();
    let live = rusqlite::Connection::open(w.data.join("muliao.db")).unwrap();
    live.execute("VACUUM INTO ?1", [restored.join("muliao.db").to_str().unwrap()]).unwrap();
    drop(live);
    let call = w.submit(shell("echo x >> ran"));
    assert_eq!(ended(&w.server.wait(call)).0, OK);
    client.quit();
    let w = World { data: restored, ..w }.restart_server(|| ());
    let again = request(w.id, &w.work(), shell("echo x >> ran"), &[]);
    w.server.block(w.server.execution.submit(call, again)).unwrap();
    let _client = w.client();
    assert_eq!(w.server.wait(call), LOST);
    assert_eq!(w.lines("ran"), 1);
}

/// 库里有一行读不出来（换过版本）：只耽误它自己。
#[test]
fn an_unreadable_request_does_not_block_the_others() {
    let w = World::new();
    let (bad, good) = (w.submit(shell("echo bad")), w.submit(shell("echo good")));
    let db = rusqlite::Connection::open(w.data.join("muliao.db")).unwrap();
    db.execute(r#"UPDATE execution SET operation = '{"kind":"old"}' WHERE id = ?1"#, [bad.id().to_string()]).unwrap();
    let _client = w.client();
    assert_eq!(ended(&w.server.wait(good)), (OK, "good\n"));
    assert!(matches!(w.server.wait(bad), Settled::NotExecuted(WhyNot::Unreadable(_))));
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
    assert_eq!(w.server.wait(call), LOST);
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
