//! 手工扮客户端，逐条核对 docs/rewrite.md「断线之后」的表；再手工扮服务端，核对客户端认不认任期。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::{Server, shell};
use futures_util::{SinkExt, StreamExt};
use muliao_protocol::*;
use muliao_server::execution::{Call, ClientId, Settled, WhyNot, WhyUnknown};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

struct Fake(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Fake {
    /// 连上并说出手里有什么；交回任期，被拒绝是 None。
    async fn join(server: SocketAddr, token: &str, journal: JournalId, held: &[CallId]) -> Option<(Self, Epoch)> {
        static NTH: AtomicU64 = AtomicU64::new(1);
        let attempt = Attempt(NTH.fetch_add(1, Ordering::SeqCst));
        Self::join_as(server, token, journal, attempt, held, Seq(0)).await
    }

    async fn join_as(
        server: SocketAddr,
        token: &str,
        journal: JournalId,
        attempt: Attempt,
        held: &[CallId],
        last: Seq,
    ) -> Option<(Self, Epoch)> {
        let mut me = Self::connect(server, token).await?;
        let machine = Machine { os: "test".into(), arch: "test".into(), home: "/".into() };
        me.say(Hello { version: VERSION, journal, attempt, machine, held: held.to_vec(), last }).await;
        match me.hear().await? {
            Reply::Welcome { epoch } => Some((me, epoch)),
            Reply::Refused { .. } => None,
        }
    }

    async fn connect(server: SocketAddr, token: &str) -> Option<Self> {
        let mut request = format!("ws://{server}{PATH}").into_client_request().unwrap();
        request.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        Some(Self(connect_async(request).await.ok()?.0))
    }

    async fn say(&mut self, message: impl serde::Serialize) {
        self.0.send(Message::text(serde_json::to_string(&message).unwrap())).await.unwrap();
    }

    /// 下一条；断开是 None。
    async fn hear<T: serde::de::DeserializeOwned>(&mut self) -> Option<T> {
        loop {
            match self.0.next().await?.ok()? {
                Message::Text(t) => return Some(serde_json::from_str(&t).unwrap()),
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) | Message::Binary(_) | Message::Frame(_) => return None,
            }
        }
    }

    async fn expect_start(&mut self, call: CallId) {
        match self.hear().await {
            Some(ToClient::Start { call: c, .. }) => assert_eq!(c, call),
            other => panic!("expected {call} to start, got {other:?}"),
        }
    }

    async fn silent(&mut self) -> bool {
        tokio::time::timeout(Duration::from_millis(400), self.hear::<ToClient>()).await.is_err()
    }
}

const LOST: Settled<ShellDone> = Settled::Unknown(WhyUnknown::Lost);

fn ran() -> ShellDone {
    ShellDone { end: ShellEnd::Exited { code: 0 }, output: Output::default(), errors: None }
}

/// 这里提交的都是命令。
fn settled(server: &Server, call: CallId) -> Settled<ShellDone> {
    server.wait(Call::<Shell>::restore(call))
}

fn world() -> (tempfile::TempDir, Server, ClientId, String) {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(dir.path(), None);
    let (id, token) = server.add_client(dir.path());
    (dir, server, id, token)
}

#[test]
fn reconnecting_follows_the_table() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let undelivered = server.submit(id, dir.path(), shell("a")).id();
    let held = server.submit(id, dir.path(), shell("b")).id();
    let (mut c, _) = server.block(Fake::join(at, &token, journal, &[])).unwrap();
    server.block(async {
        c.expect_start(undelivered).await;
        c.expect_start(held).await;
    });
    drop(c);

    // 手里没有的重发，有的不重发，服务端不认识的让它停
    let stranger = CallId::new();
    let (mut c, _) = server.block(Fake::join(at, &token, journal, &[held, stranger])).unwrap();
    server.block(async {
        assert_eq!(c.hear().await, Some(ToClient::Cancel { call: stranger }));
        c.expect_start(undelivered).await;
        assert!(c.silent().await);
    });

    // 不认识的结局也确认，客户端才忘得掉；重复上报不改结局
    let report = |call, outcome| ToServer::Finished { call, outcome };
    server.block(async {
        for (call, outcome) in [
            (stranger, Outcome::Done(Done::Shell(ran()))),
            (held, Outcome::Done(Done::Shell(ran()))),
            (held, Outcome::Interrupted),
        ] {
            c.say(report(call, outcome)).await;
            assert_eq!(c.hear().await, Some(ToClient::Ack { call }));
        }
    });
    assert_eq!(settled(&server, held), Settled::Done(ran()));

    // 没送到就被取消：肯定没执行，不再派发
    drop(c);
    common::until("it is offline", || !server.execution.is_online(id));
    server.block(server.execution.cancel(undelivered)).unwrap();
    let (mut c, _) = server.block(Fake::join(at, &token, journal, &[])).unwrap();
    assert!(server.block(c.silent()));
    assert_eq!(settled(&server, undelivered), Settled::NotExecuted(WhyNot::Canceled));

    // 换了执行记录：派发过的说不准了
    let lost = server.submit(id, dir.path(), shell("c")).id();
    server.block(c.expect_start(lost));
    assert!(server.block(Fake::join(at, &token, JournalId::new(), &[])).is_none(), "a copied token is refused");
    drop(c);
    common::until("it is offline", || !server.execution.is_online(id));
    let (mut c, _) = server.block(Fake::join(at, &token, JournalId::new(), &[])).unwrap();
    assert!(server.block(c.silent()));
    assert_eq!(settled(&server, lost), LOST);
}

#[test]
fn a_new_connection_replaces_the_old_one_and_epochs_grow() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    assert!(server.block(Fake::join(at, "wrong", journal, &[])).is_none());
    let (mut old, first) = server.block(Fake::join(at, &token, journal, &[])).unwrap();
    let (mut new, _) = server.block(Fake::join(at, &token, journal, &[])).unwrap();
    assert_eq!(server.block(old.hear::<ToClient>()), None, "the old connection is closed");
    let call = server.submit(id, dir.path(), shell("a")).id();
    server.block(new.expect_start(call));
    let server = Server::start(dir.path(), Some(server.kill()));
    let (_, second) = server.block(Fake::join(at, &token, journal, &[call])).unwrap();
    assert!(second > first);
}

/// 拒绝时说明原因，别的版本也读得懂；报上来的结果种类不对，就是说不准。
#[test]
fn refusals_say_why_and_results_must_match() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let (mut c, _) = server.block(Fake::join(at, &token, journal, &[])).unwrap();
    for (hello, reason) in [
        (r#"{"version":99}"#.to_string(), Refusal::Version { client: 99 }),
        (hello(journal, 0), Refusal::Superseded),
        (hello(JournalId::new(), 1), Refusal::InUse),
    ] {
        let reply = server.block(async {
            let mut other = Fake::connect(at, &token).await.unwrap();
            other.0.send(Message::text(hello)).await.unwrap();
            other.hear().await
        });
        assert_eq!(reply, Some(Reply::Refused { message: reason.to_string() }));
    }
    let call = server.submit(id, dir.path(), shell("a")).id();
    server.block(async {
        c.expect_start(call).await;
        c.say(ToServer::Finished { call, outcome: Outcome::Done(Done::WriteFiles) }).await;
        assert_eq!(c.hear().await, Some(ToClient::Ack { call }));
    });
    assert_eq!(settled(&server, call), Settled::Unknown(WhyUnknown::Mismatched));
}

fn hello(journal: JournalId, attempt: u64) -> String {
    let machine = Machine { os: "test".into(), arch: "test".into(), home: "/".into() };
    let attempt = Attempt(attempt);
    serde_json::to_string(&Hello { version: VERSION, journal, attempt, machine, held: vec![], last: Seq(0) }).unwrap()
}

/// 迟到的旧连接说的是过时的情况，不能顶掉新的。
#[test]
fn a_late_hello_is_refused() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let join = |nth| server.block(Fake::join_as(at, &token, journal, Attempt(nth), &[], Seq(0))).map(|(fake, _)| fake);
    let mut current = join(5).unwrap();
    assert!(join(4).is_none() && join(5).is_none());
    let call = server.submit(id, dir.path(), shell("a")).id();
    server.block(current.expect_start(call));
}

/// 记下过更大的序号、手里又没有：执行过并确认过了，是数据库忘了。没送到的照样重发。
#[test]
fn a_restored_database_never_repeats_what_was_delivered() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let join = |nth, last| server.block(Fake::join_as(at, &token, journal, Attempt(nth), &[], Seq(last))).unwrap().0;
    let [delivered, undelivered] = [(); 2].map(|()| server.submit(id, dir.path(), shell("a")).id());
    let mut c = join(1, 0);
    server.block(async {
        c.expect_start(delivered).await;
        c.expect_start(undelivered).await;
    });
    // 派发用了序号 1、2，客户端只记下过 1
    let mut c = join(2, 1);
    server.block(c.expect_start(undelivered));
    assert_eq!(settled(&server, delivered), LOST);

    // 客户端见过的比库里用过的还大：没派发过的也说不准。之后的照常
    drop(c);
    common::until("it is offline", || !server.execution.is_online(id));
    let unknown = server.submit(id, dir.path(), shell("b")).id();
    let mut c = join(3, 50);
    assert_eq!((settled(&server, unknown), settled(&server, undelivered)), (LOST, LOST));
    let next = server.submit(id, dir.path(), shell("c")).id();
    match server.block(c.hear()) {
        Some(ToClient::Start { call, seq, .. }) => assert_eq!((call, seq), (next, Seq(51))),
        other => panic!("{other:?}"),
    }
}

/// 补发到一半又断：还没补发的仍是没送到，不能因为先送到的用了更大的序号就说不准。
#[test]
fn undelivered_work_survives_repeated_disconnects() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let join = |nth, held: &[CallId], last| {
        server.block(Fake::join_as(at, &token, journal, Attempt(nth), held, Seq(last))).unwrap().0
    };
    let calls: Vec<_> = (0..20).map(|_| server.submit(id, dir.path(), shell("a")).id()).collect();
    let mut c = join(1, &[], 0);
    server.block(async {
        for call in &calls {
            c.expect_start(*call).await;
        }
    });
    let mut last = 0;
    for (n, call) in calls.iter().enumerate() {
        c = join(n as u64 + 2, &calls[..n], last);
        match server.block(c.hear()) {
            Some(ToClient::Start { call: started, seq, .. }) => {
                assert_eq!(started, *call);
                assert!(seq.0 > last);
                last = seq.0;
            }
            other => panic!("{other:?}"),
        }
    }
}

/// 恢复备份后的对账要么全做、要么没做：中途断线再连，也不能把可能做过的再派发。
#[test]
fn an_interrupted_reconciliation_forgets_nothing() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let calls: Vec<_> = (0..40).map(|_| server.submit(id, dir.path(), shell("a")).id()).collect();
    for nth in 1..=10 {
        let (token, attempt) = (token.clone(), Attempt(nth));
        let join = server.spawn(async move { Fake::join_as(at, &token, journal, attempt, &[], Seq(99)).await });
        std::thread::sleep(Duration::from_millis(nth * 3));
        join.abort();
    }
    let (mut c, _) = server.block(Fake::join_as(at, &token, journal, Attempt(11), &[], Seq(99))).unwrap();
    assert!(server.block(c.silent()), "nothing is dispatched again");
    for call in calls {
        assert_eq!(settled(&server, call), LOST);
    }
}

/// 库倒退到派发之前，客户端却正拿着它：取消要送到客户端，不能当场说没执行。
#[test]
fn held_work_unknown_to_the_database_can_still_be_canceled() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let call = server.submit(id, dir.path(), shell("a")).id();
    let attempt = Attempt(1);
    let (mut c, _) = server.block(Fake::join_as(at, &token, journal, attempt, &[call], Seq(7))).unwrap();
    assert!(server.block(c.silent()));
    server.block(server.execution.cancel(call)).unwrap();
    assert_eq!(server.block(c.hear()), Some(ToClient::Cancel { call }));
    server.block(server.execution.remove_client(id)).unwrap();
    assert_eq!(settled(&server, call), LOST);
}

/// 写结局的事务还没完成时连接就被顶掉：等结局的人照样要被叫醒。
#[test]
fn a_waiter_hears_an_outcome_written_by_a_replaced_connection() {
    let (dir, server, id, token) = world();
    let (at, journal) = (server.address, JournalId::new());
    let (mut old, _) = server.block(Fake::join(at, &token, journal, &[])).unwrap();
    let call = server.submit(id, dir.path(), shell("a")).id();
    server.block(old.expect_start(call));
    let execution = server.execution.clone();
    let waiter = server.spawn(async move { execution.wait(Call::<Shell>::restore(call)).await.unwrap() });

    let blocker = rusqlite::Connection::open(dir.path().join("muliao.db")).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    server.block(async {
        old.say(ToServer::Finished { call, outcome: Outcome::Done(Done::Shell(ran())) }).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let (token, held) = (token.clone(), [call]);
    let new = server.spawn(async move { Fake::join(at, &token, journal, &held).await.is_some() });
    assert_eq!(server.block(old.hear::<ToClient>()), None, "the old connection is closed");
    blocker.execute_batch("ROLLBACK").unwrap();
    assert_eq!(server.block(waiter).unwrap(), Settled::Done(ran()));
    assert!(server.block(new).unwrap());
}

/// 随机断线、顶替、取消、重启服务端之后：没有一个派发过两次，每个都有结局，而且说法属实。
#[test]
fn random_failures_never_repeat_or_misreport() {
    let finished = |call| ToServer::Finished { call, outcome: Outcome::Done(Done::Shell(ran())) };
    for seed in [7932, 15851] {
        let mut state: u64 = seed;
        let mut random = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        let (dir, mut server, id, token) = world();
        let journal = JournalId::new();
        let (mut held, mut last, mut started) = (HashSet::new(), Seq(0), HashSet::new());
        let (mut all, mut canceled, mut abandoned) = (Vec::new(), HashSet::new(), Vec::new());
        const ROUNDS: u64 = 40;
        for nth in 1..=ROUNDS {
            // 最后一次不捣乱，让一切收尾
            let calm = nth == ROUNDS;
            if !calm {
                all.extend((0..random(5)).map(|_| server.submit(id, dir.path(), shell("x")).id()));
            }
            if random(9) == 0 {
                abandoned.clear();
                server = Server::start(dir.path(), Some(server.kill()));
            }
            if !calm && !all.is_empty() && random(2) == 0 {
                let call = all[all.len() - 1 - random(all.len().min(4) as u64) as usize];
                canceled.insert(call);
                let (execution, delay) = (server.execution.clone(), Duration::from_millis(random(30)));
                server.spawn(async move {
                    tokio::time::sleep(delay).await;
                    execution.cancel(call).await.unwrap();
                });
            }
            let holding: Vec<_> = held.iter().copied().collect();
            let life = Duration::from_millis(5 + random(90));
            let connection = server.block(async {
                let end = tokio::time::Instant::now() + life;
                let join = Fake::join_as(server.address, &token, journal, Attempt(nth), &holding, last);
                let (mut me, _) = join.await.unwrap();
                if calm || random(2) == 0 {
                    for call in holding {
                        me.say(finished(call)).await;
                    }
                }
                loop {
                    // 收尾要多久看磁盘多快，所以等到安静下来为止
                    let until = if calm { tokio::time::Instant::now() + Duration::from_secs(2) } else { end };
                    let Ok(message) = tokio::time::timeout_at(until, me.hear()).await else { break };
                    match message.expect("the server keeps the connection") {
                        ToClient::Start { call, seq, .. } => {
                            assert!(started.insert(call), "{call} started twice (seed {seed})");
                            assert!(seq > last);
                            last = seq;
                            held.insert(call);
                            if calm || random(3) == 0 {
                                me.say(finished(call)).await;
                            }
                        }
                        ToClient::Ack { call } => assert!(held.remove(&call)),
                        ToClient::Cancel { .. } => {}
                    }
                }
                me
            });
            // 有的旧连接不关，留给下一条来顶替
            if random(2) == 0 {
                abandoned.push(connection);
            }
        }
        for call in all {
            match settled(&server, call) {
                Settled::Done(_) => assert!(started.contains(&call)),
                Settled::NotExecuted(WhyNot::Canceled) => assert!(canceled.contains(&call) && !started.contains(&call)),
                other => panic!("{other:?}"),
            }
        }
        assert!(held.is_empty(), "everything is acknowledged");
    }
}

/// 客户端拒绝比见过的更旧的服务端，不执行它派的活。
#[tokio::test(flavor = "multi_thread")]
async fn the_client_refuses_an_older_server() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = muliao_client::Config {
        server: format!("ws://{}", listener.local_addr().unwrap()),
        token: "t".into(),
        state_dir: dir.path().join("state"),
        allow_plaintext: false,
    };
    tokio::spawn(muliao_client::run(config, std::future::pending()));
    for (epoch, accepted) in [(10, true), (9, false), (10, true)] {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ws.next().await.unwrap().unwrap();
        let call = CallId::new();
        let marker = dir.path().join(call.to_string());
        let start = ToClient::Start {
            call,
            seq: Seq(1),
            cwd: dir.path().to_str().unwrap().into(),
            secrets: Default::default(),
            operation: shell(&format!("touch {}", marker.display())).into(),
        };
        let (welcome, start) = (
            serde_json::to_string(&Reply::Welcome { epoch: Epoch(epoch) }).unwrap(),
            serde_json::to_string(&start).unwrap(),
        );
        for message in [&welcome, &start, &start] {
            let _ = ws.send(Message::text(message)).await;
        }
        let finished = async {
            while let Some(Ok(message)) = ws.next().await {
                let Ok(text) = message.to_text() else { continue };
                // 前面没确认的也会补报，只看这一个
                if text.contains("finished") && text.contains(&call.to_string()) {
                    return true;
                }
            }
            false
        };
        let finished = tokio::time::timeout(Duration::from_secs(10), finished).await.unwrap();
        assert_eq!((finished, marker.exists()), (accepted, accepted), "epoch {epoch}");
    }
}

/// wss 真的会开始 TLS 握手（加密库装配错了只在连的时候才会发现）。
#[tokio::test]
async fn wss_starts_a_tls_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = muliao_client::Config {
        server: format!("wss://{}", listener.local_addr().unwrap()),
        token: "t".into(),
        state_dir: dir.path().join("state"),
        allow_plaintext: false,
    };
    let client = tokio::spawn(muliao_client::run(config, std::future::pending()));
    let (tcp, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
    let mut first = [0];
    loop {
        tcp.readable().await.unwrap();
        match tcp.try_read(&mut first) {
            Ok(n) => break assert_eq!((n, first[0]), (1, 0x16)),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock),
        }
    }
    assert!(!client.is_finished());
}
