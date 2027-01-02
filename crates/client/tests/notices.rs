//! 通知从头到尾：什么时候告诉用户，推送真的加密送到（假的）推送服务，设备解得开。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::model::Answer;
use common::until;
use common::world::World;
use jiff::Timestamp;
use muliao_server::agents::AgentId;
use muliao_server::board::{Actor, Assignee, Draft, IssueId, Patch, Priority, Status};
use muliao_server::db::After;
use muliao_server::notices::{Notice, Target};
use muliao_server::sessions::{Mail, Origin, SessionId};
use muliao_server::triggers::{Check, FireWhen, Fired, How, New, Phase, TriggerId};
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client as Http, Method, Response};
use rusqlite::Transaction;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use web_push_native::p256::SecretKey;
use web_push_native::p256::elliptic_curve::Generate;

/// 哪台设备、请求头、加密的内容。
type Got = (String, HeaderMap, Vec<u8>);

/// 推送服务：照 `answer` 回状态码，记下收到的。
struct PushService {
    _runtime: Runtime,
    address: SocketAddr,
    got: Arc<Mutex<Vec<Got>>>,
}

impl PushService {
    /// `answer`：给哪台设备的第几次（从 0 起），回什么。
    fn start(answer: impl Fn(&str, usize) -> u16 + Clone + Send + Sync + 'static) -> Self {
        let runtime = Runtime::new().unwrap();
        let got: Arc<Mutex<Vec<Got>>> = Arc::default();
        let log = got.clone();
        let take = async move |Path(device): Path<String>, headers: HeaderMap, body: Bytes| {
            let mut log = log.lock().unwrap();
            let before = log.iter().filter(|(d, ..)| *d == device).count();
            let status = answer(&device, before);
            log.push((device, headers, body.to_vec()));
            StatusCode::from_u16(status).unwrap()
        };
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let address = listener.local_addr().unwrap();
        let router = axum::Router::new().route("/{device}", post(take));
        runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { _runtime: runtime, address, got }
    }

    /// 给这台设备的，收到过几次。
    fn count(&self, device: &str) -> usize {
        self.got.lock().unwrap().iter().filter(|(d, ..)| d == device).count()
    }
}

/// 一台登录着、开了推送的设备。
struct Phone {
    name: &'static str,
    http: Http,
    cookie: String,
    secret: SecretKey,
    auth: [u8; 16],
}

impl Phone {
    fn login(w: &World, name: &'static str) -> Self {
        let (http, cookie) = (Http::new(), String::new());
        let mut phone = Self { name, http, cookie, secret: SecretKey::generate(), auth: [7; 16] };
        let response = phone.ask(w, Method::POST, "login", Some(json!({ "password": "open sesame" })));
        phone.cookie = response.headers()[SET_COOKIE].to_str().unwrap().split(';').next().unwrap().into();
        phone
    }

    fn with_push(w: &World, name: &'static str, service: &PushService) -> Self {
        let phone = Self::login(w, name);
        let device = json!({
            "endpoint": format!("http://{}/{name}", service.address),
            "p256dh": URL_SAFE_NO_PAD.encode(phone.secret.public_key().to_sec1_bytes()),
            "auth": URL_SAFE_NO_PAD.encode(phone.auth),
        });
        assert_eq!(phone.ask(w, Method::POST, "push/devices", Some(device)).status(), 204);
        phone
    }

    fn ask(&self, w: &World, method: Method, path: &str, body: Option<Value>) -> Response {
        let url = format!("http://{}/api/{path}", w.server.address);
        let request = self.http.request(method, url).header(COOKIE, &self.cookie);
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        w.server.block(request.send()).unwrap()
    }

    fn get(&self, w: &World, path: &str) -> Value {
        w.server.block(self.ask(w, Method::GET, path, None).json()).unwrap()
    }

    /// 送到这台设备的各条，解开来看。
    fn shown(&self, service: &PushService) -> Vec<Value> {
        let got = service.got.lock().unwrap();
        let mine = got.iter().filter(|(device, ..)| device == self.name);
        mine.map(|(.., body)| {
            let plain = web_push_native::decrypt(body.clone(), &self.secret, &self.auth).unwrap();
            serde_json::from_slice(&plain).unwrap()
        })
        .collect()
    }
}

impl World {
    /// 各条通知，旧的在前。
    fn notices(&self) -> Vec<Notice> {
        let notices = self.server.platform.notices.clone();
        let mut all = self.server.block(self.server.db.read(move |tx| notices.recent(tx, 100))).unwrap();
        all.reverse();
        all.into_iter().map(|n| n.notice).collect()
    }

    fn notify(&self, body: &str) {
        let (notices, body) = (self.server.platform.notices.clone(), body.to_string());
        let notice = Notice { title: "说一声".into(), body, target: Target::Inbox };
        let send = move |tx: &Transaction| Ok(((), notices.send(tx, notice)?));
        self.server.block(self.server.db.write_after(send)).unwrap();
    }

    /// 别的来源发给它的。
    fn prompt(&self, agent: AgentId, text: &str) -> SessionId {
        let mail = Mail::other(Origin::Cli, "测试", text);
        self.server.block(self.server.sessions.create(agent, None, mail)).unwrap()
    }

    fn arm(&self, name: &str, agent: AgentId, how: How) -> TriggerId {
        let triggers = self.server.platform.triggers.clone();
        let new = New { name: name.into(), agent, prompt: "看看".into(), how, enabled: true };
        let create = move |tx: &Transaction| triggers.create(tx, new);
        self.server.block(self.server.db.write_after(create)).unwrap().id
    }

    fn hand_over(&self, id: IssueId, status: Status, actor: Actor, said: Option<&str>) {
        let board = self.server.platform.board.clone();
        let patch = Patch { status: Some(status), assignee: Some(Some(Assignee::User)), ..Patch::default() };
        let said = said.map(String::from);
        let hand = move |tx: &Transaction| board.update(tx, &actor, id, patch, said);
        self.server.block(self.server.db.write_after(hand)).unwrap();
    }
}

fn soon(ms: i64) -> String {
    Timestamp::from_millisecond(Timestamp::now().as_millisecond() + ms).unwrap().to_string()
}

#[test]
fn an_awaited_answer_reaches_every_device() {
    let service = PushService::start(|_, _| 201);
    let exploded = AtomicBool::new(false);
    let w = World::new(move |_, request| {
        let text = request.to_string();
        let once = text.contains("先炸一次") && !exploded.swap(true, Ordering::SeqCst);
        if once || text.contains("会炸") { Answer::Fail(400) } else { Answer::Say("三点开会") }
    });
    let (one, other) = (Phone::with_push(&w, "one", &service), Phone::with_push(&w, "other", &service));
    let id = w.open("几点开会？\n说准一点");
    until("both are told", || service.count("one") == 1 && service.count("other") == 1);
    let target = json!({ "kind": "session", "id": id.to_string() });
    let expected = json!({
        "title": "工人 · 几点开会？", "body": "三点开会", "target": target, "review": false, "badge": 1,
    });
    assert_eq!((&one.shown(&service)[0], &other.shown(&service)[0]), (&expected, &expected));

    let key = one.get(&w, "push/key")["key"].as_str().unwrap().to_string();
    let headers = service.got.lock().unwrap()[0].1.clone();
    assert!(headers["authorization"].to_str().unwrap().ends_with(&format!(", k={key}")));
    assert_eq!(
        (&headers["content-encoding"], &headers["ttl"]),
        (&"aes128gcm".parse().unwrap(), &"86400".parse().unwrap())
    );

    // 打开它就是看过了
    let overview = one.get(&w, "overview");
    assert_eq!((&overview["badge"], &overview["unread"]), (&json!(1), &json!([target])));
    let opened = json!({ "kind": "opened", "target": target });
    let left: Value = w.server.block(one.ask(&w, Method::POST, "notices/read", Some(opened)).json()).unwrap();
    assert_eq!((left, &one.get(&w, "overview")["unread"]), (json!(0), &json!([])));
    assert_eq!(one.get(&w, "notices")[0]["unread"], false);

    // 没人在等的，做完了不说，失败了要说
    w.rest(w.prompt(w.agent, "自己忙"));
    w.rest(w.prompt(w.agent, "会炸"));
    until("the failure is told", || w.notices().len() == 2);
    let failure = &w.notices()[1];
    assert!(failure.title == "工人 · 会炸 运行失败" && failure.body.contains("400"), "{failure:?}");

    // 失败了还没答上：重试做成了要告诉他
    let retried = w.open("先炸一次");
    until("the failure is told", || w.notices().len() == 3);
    assert!(w.notices()[2].title.ends_with("运行失败"));
    w.rest(retried);
    w.server.block(w.server.sessions.retry(retried)).unwrap();
    until("the answer is told", || w.notices().len() == 4);
    let answered = &w.notices()[3];
    assert_eq!((&*answered.title, &*answered.body), ("工人 · 先炸一次", "三点开会"));

    // 换过平台密钥，设备就都要重新订阅
    let w = w.restart_server();
    assert_eq!(one.get(&w, "push/key")["key"], key);
}

#[test]
fn each_device_is_retried_on_its_own() {
    let service = PushService::start(|device, before| match device {
        "flaky" if before == 0 => 503,
        "gone" => 410,
        "picky" => 400,
        _ => 201,
    });
    let w = World::new(|_, _| Answer::Say("好"));
    let phone = |name| Phone::with_push(&w, name, &service);
    let (flaky, good) = (phone("flaky"), phone("good"));
    let (_gone, _picky) = (phone("gone"), phone("picky"));
    let counts = || ["flaky", "good", "gone", "picky"].map(|name| service.count(name));
    w.notify("一");
    until("each was tried", || counts() == [1, 1, 1, 1]);
    // 等着重试时重启也不丢
    let w = w.restart_server();
    until("it is tried again", || service.count("flaky") == 2);
    assert_eq!(flaky.shown(&service)[1]["body"], "一");
    w.notify("二");
    until("the next one is out", || service.count("flaky") == 3 && service.count("picky") == 2);
    assert_eq!(good.ask(&w, Method::POST, "logout", None).status(), 204);
    w.notify("三");
    until("the last one is out", || service.count("flaky") == 4 && service.count("picky") == 3);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(counts(), [4, 2, 1, 3], "neither the gone one nor the signed-out one");
}

#[test]
fn a_notice_already_seen_is_not_pushed_later() {
    let service = PushService::start(|_, before| if before == 0 { 503 } else { 201 });
    let w = World::new(|_, _| Answer::Say("好"));
    let phone = Phone::with_push(&w, "one", &service);
    w.notify("一");
    until("it was tried", || service.count("one") == 1);
    let id = phone.get(&w, "notices")[0]["id"].clone();
    phone.ask(&w, Method::POST, "notices/read", Some(json!({ "kind": "through", "id": id })));
    std::thread::sleep(Duration::from_millis(2800));
    assert_eq!(service.count("one"), 1);
}

#[test]
fn an_issue_handed_to_the_user_is_pushed_not_noted() {
    let service = PushService::start(|_, _| 201);
    let w = World::new(|_, _| Answer::Say("好"));
    let phone = Phone::with_push(&w, "one", &service);
    let (agent, session) = (w.agent, w.prompt(w.agent, "闲着"));
    w.rest(session);
    let board = w.server.platform.board.clone();
    let draft = Draft {
        key: None,
        title: "修水管".into(),
        description: String::new(),
        status: Status::Backlog,
        priority: Priority::None,
        owner: agent,
        assignee: None,
        upstream: vec![],
        upstream_keys: vec![],
    };
    let file = move |tx: &Transaction| {
        let (made, after) = board.create(tx, &Actor::User, vec![draft])?;
        Ok((made[0].reach.issue, after))
    };
    let id = w.server.block(w.server.db.write_after(file)).unwrap();
    let by = Actor::Agent { agent, session: Some(session) };
    let target = json!({ "kind": "issue", "id": 1 });
    let pushed = |title: &str, review: bool, badge: i64| json!({ "title": title, "body": "看看结果", "target": target, "review": review, "badge": badge });

    // 要他现在做的：进待处理，推一条，不记成通知
    w.hand_over(id, Status::InReview, by.clone(), Some("看看结果"));
    until("it is pushed", || service.count("one") == 1);
    w.hand_over(id, Status::Blocked, by.clone(), Some("看看结果"));
    until("it is pushed", || service.count("one") == 2);
    w.hand_over(id, Status::InReview, Actor::User, None);
    let expected = [pushed("待你审核 · #1 修水管", true, 1), pushed("等你处理 · #1 修水管", false, 1)];
    assert_eq!(phone.shown(&service), expected, "what the user does himself is no news");
    assert!(w.notices().is_empty());
    assert_eq!(phone.get(&w, "overview")["badge"], 1);

    // 留给他以后定的：只是告诉他一声
    w.hand_over(id, Status::Backlog, by, Some("看看结果"));
    until("it is pushed", || service.count("one") == 3);
    let told: Vec<_> = w.notices().into_iter().map(|n| (n.title, n.body, n.target)).collect();
    assert_eq!(told, [("留给你以后定 · #1 修水管".into(), "看看结果".into(), Target::Issue(id.into()))]);
    assert_eq!(phone.get(&w, "overview")["badge"], 1, "the notice, nothing to do now");

    let board = w.server.platform.board.clone();
    w.server.block(w.server.db.write_after(move |tx| Ok(((), board.remove(tx, id)?)))).unwrap();
    assert!(w.notices().is_empty(), "there is nothing left to open");
}

#[test]
fn an_agent_can_notify_the_user() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![
            ("notify_user", json!({ "title": "到货了", "body": "在楼下" })),
            ("notify_user", json!({ "title": "", "body": "没标题" })),
        ]),
        _ => Answer::Say("好"),
    });
    let id = w.prompt(w.agent, "盯着快递");
    let said = format!("{:?}", w.rest(id).entries);
    assert!(said.contains("已通知用户") && said.contains("标题要有"), "{said}");
    let notice = Notice { title: "到货了".into(), body: "在楼下".into(), target: Target::Session(id) };
    assert_eq!(w.notices(), [notice]);
}

#[test]
fn a_trigger_that_cannot_do_its_job_tells_the_user() {
    let w = World::new(|_, request| match request.to_string() {
        text if text.contains("tool_result") => Answer::Say("好"),
        text if text.contains("归档它") => {
            Answer::Call(vec![("update_agent", json!({ "agent": "临时", "archived": true }))])
        }
        text if text.contains("删掉它") => Answer::Call(vec![("delete_agent", json!({ "agent": "工人" }))]),
        _ => Answer::Call(vec![("run_shell", json!({ "command": "sleep 60", "timeout": 60 }))]),
    });
    let broken = Check { command: "exit 3".into(), fire_when: FireWhen::Output, secrets: vec![], timeout_seconds: 20 };
    w.arm("坏的", w.agent, How::Once { at: soon(1500), check: Some(broken) });
    until("the broken one is told", || w.notices().len() == 1);
    let notice = &w.notices()[0];
    assert!(notice.title.contains("「坏的」到点了，但没做") && notice.body.contains("不会再补"), "{notice:?}");

    // agent 归档了：定时的只跳过，一次性的要说，常驻流的不管
    let temp = w.add("临时", json!({}));
    let once = w.arm("一次", temp, How::Once { at: soon(4000), check: None });
    w.arm("每分钟", temp, How::Schedule { cron: "* * * * *".into(), check: None });
    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    w.rest(w.prompt(admin, "归档它"));
    until("the archived one is told", || w.notices().len() == 2);
    let notice = &w.notices()[1];
    assert!(notice.body.contains("归档") && matches!(notice.target, Target::Trigger(_)), "{notice:?}");

    // 挡路的会话：在干活时不说，停在那里不动了说一次
    let slow = w.arm("慢的", w.agent, How::Schedule { cron: "0 0 1 1 *".into(), check: None });
    let triggers = w.server.platform.triggers.clone();
    let attempt = w.server.block(triggers.try_now(slow)).unwrap();
    let run = move |tx: &Transaction| triggers.run(tx, attempt);
    let Fired::Started(session) = w.server.block(w.server.db.write_after(run)).unwrap() else { panic!("it starts") };
    until("it works", || !w.see(session).entries.is_empty() && w.server.executions() == 1);
    let due = move |tx: &Transaction| {
        let phase = format!(r#"{{"kind":"on","next":{}}}"#, muliao_server::db::now());
        Ok(tx.execute("UPDATE trigger_def SET phase = ?1 WHERE name = '慢的'", [phase])?)
    };
    let triggers = w.server.platform.triggers.clone();
    let held = || {
        let triggers = triggers.clone();
        w.server.block(w.server.db.read(move |tx| muliao_server::triggers::held(tx, &triggers.get(tx, slow)?))).unwrap()
    };
    // 照看它的任务把到期时刻推到将来，就是这一次跳过了
    let ahead = || {
        let triggers = triggers.clone();
        let phase = w.server.block(w.server.db.read(move |tx| Ok(triggers.get(tx, slow)?.phase))).unwrap();
        matches!(phase, Phase::On { next: Some(next) } if next > muliao_server::db::now())
    };
    // 改过就换一个任务照看，不然它还睡着
    let nudge = || {
        w.server.block(w.server.db.write(due)).unwrap();
        let triggers = w.server.platform.triggers.clone();
        let touch = move |tx: &Transaction| triggers.update(tx, slow, Default::default());
        w.server.block(w.server.db.write_after(touch)).unwrap();
    };
    assert!(held(), "it is held up while its session works");
    let skip = || {
        nudge();
        until("it is skipped", ahead);
    };
    skip();
    assert_eq!(w.notices().len(), 2, "it is just busy");
    let age = |tx: &Transaction| Ok(tx.execute("UPDATE session SET active_at = 0", [])?);
    w.server.block(w.server.db.write(age)).unwrap();
    skip();
    skip();
    let notices = w.notices();
    assert_eq!(notices.len(), 3, "only once");
    assert!(notices[2].title.contains("「慢的」被挡住了") && notices[2].target == Target::Session(session));
    w.stop(session);
    until("it is no longer held up", || !held());

    // 东西没了，指向它的通知也没了
    w.rest(w.prompt(admin, "删掉它"));
    assert_eq!(w.notices().len(), 1);
    let triggers = w.server.platform.triggers.clone();
    let remove = move |tx: &Transaction| -> anyhow::Result<((), After)> { Ok(((), triggers.remove(tx, once)?)) };
    w.server.block(w.server.db.write_after(remove)).unwrap();
    assert!(w.notices().is_empty());
}
