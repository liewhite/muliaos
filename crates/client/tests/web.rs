//! 网页接口：像浏览器那样用 HTTP 登录、对话、看着它干活。

mod common;

use std::fs;

use common::model::Answer;
use common::until;
use common::world::World;
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client as Http, Method, Response, StatusCode};
use serde_json::{Value, json};

struct Page<'a> {
    w: &'a World,
    http: Http,
    cookie: String,
}

impl<'a> Page<'a> {
    fn login(w: &'a World) -> Self {
        let mut page = Self { w, http: Http::new(), cookie: String::new() };
        let response = page.ask(Method::POST, "login", Some(json!({ "password": "open sesame" })));
        let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"), "{cookie}");
        page.cookie = cookie.split(';').next().unwrap().into();
        page
    }

    fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let url = format!("http://{}/api/{path}", self.w.server.address);
        let request = self.http.request(method, url).header(COOKIE, &self.cookie);
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        self.w.server.block(request.send()).unwrap()
    }

    fn status(&self, method: Method, path: &str, body: Option<Value>) -> u16 {
        self.ask(method, path, body).status().as_u16()
    }

    fn get(&self, path: &str) -> Value {
        let response = self.ask(Method::GET, path, None);
        assert_eq!(response.status(), StatusCode::OK);
        self.w.server.block(response.json()).unwrap()
    }

    fn see(&self, id: &str) -> Value {
        self.watch(&format!("session={id}")).until(|e| e["kind"] == "saved")["saved"].clone()
    }

    fn open(&self, text: &str) -> String {
        let new = json!({ "agent": self.w.agent.to_string(), "text": text });
        let created: Value = self.w.server.block(self.ask(Method::POST, "sessions", Some(new)).json()).unwrap();
        created["id"].as_str().unwrap().into()
    }

    fn watch(&self, query: &str) -> Feed<'a> {
        self.resume(query, "")
    }

    /// 断线重连，带着收到的最后一个事件编号。
    fn resume(&self, query: &str, last: &str) -> Feed<'a> {
        let url = format!("http://{}/api/events?{query}", self.w.server.address);
        let request = self.http.get(url).header(COOKIE, &self.cookie).header("last-event-id", last);
        let response = self.w.server.block(request.send()).unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        Feed { w: self.w, response, buffer: Vec::new() }
    }
}

struct Feed<'a> {
    w: &'a World,
    response: Response,
    buffer: Vec<u8>,
}

impl Feed<'_> {
    /// 一直读到要的那一条。
    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            while let Some(end) = self.buffer.windows(2).position(|w| w == b"\n\n") {
                let event = String::from_utf8(self.buffer.drain(..end + 2).collect()).unwrap();
                let Some(data) = event.lines().find_map(|l| l.strip_prefix("data: ")) else { continue };
                let event = serde_json::from_str(data).unwrap();
                if wanted(&event) {
                    return event;
                }
            }
            let more = self.w.server.block(self.response.chunk()).unwrap().expect("the feed goes on");
            self.buffer.extend_from_slice(&more);
        }
    }
}

fn kinds(saved: &Value) -> Vec<&str> {
    saved["items"].as_array().unwrap().iter().map(|i| i["body"]["kind"].as_str().unwrap()).collect()
}

#[test]
fn nothing_is_given_away_without_a_login() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.open("秘密");
    let stranger = Page { w: &w, http: Http::new(), cookie: "muliao_login=guess".into() };
    let paths = [
        "overview",
        "events",
        "issues",
        "issues/1",
        "triggers",
        "history",
        "usage?days=1",
        "sessions?q=x",
        "models",
        "transcribe",
        "mcp",
        &format!("events?session={id}"),
    ];
    for path in paths {
        assert_eq!(stranger.status(Method::GET, path, None), 401, "{path}");
    }
    for path in ["messages", "stop", "retry"] {
        assert_eq!(stranger.status(Method::POST, &format!("sessions/{id}/{path}"), Some(json!({ "text": "x" }))), 401);
    }
    assert_eq!(stranger.status(Method::POST, "login", Some(json!({ "password": "guess" }))), 401);

    let (one, other) = (Page::login(&w), Page::login(&w));
    assert_eq!(one.status(Method::POST, "logout", None), 204);
    assert_eq!(one.status(Method::GET, "overview", None), 401, "the token itself is dead, not just the cookie");
    assert_eq!(other.status(Method::GET, "overview", None), 200);
    let w2 = other.cookie.clone();
    drop(other);
    let w = w.restart_server();
    assert_eq!(Page { w: &w, http: Http::new(), cookie: w2 }.status(Method::GET, "overview", None), 200);
}

#[test]
fn a_page_sees_the_work_as_it_happens() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![(
            "run_shell",
            json!({ "command": "echo 开工; until [ -e go ]; do sleep 0.05; done", "timeout": 60 }),
        )]),
        1 => Answer::Stall("说到一"),
        _ => Answer::Say("好了"),
    });
    let page = Page::login(&w);
    let id = page.open("\n干活\n细节");
    let mut feed = page.watch(&format!("session={id}"));

    let shown = feed.until(|e| e["kind"] == "outputs");
    assert!(shown["outputs"][0]["output"].as_str().unwrap().contains("开工"), "{shown}");
    let now = page.see(&id);
    let running = now["items"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((&shown["outputs"][0]["item"], &shown["outputs"][0]["position"]), (&running["id"], &json!(0)));
    assert_eq!(now["next"], running["id"], "it will change, so it has to be fetched again");
    fs::write(w.file("go"), "").unwrap();

    feed.until(|e| {
        e["live"]["doing"]["grown"]
            .as_array()
            .is_some_and(|g| g.iter().any(|g| g["text"].as_str().unwrap().contains("说到一")))
    });
    assert_eq!(page.status(Method::POST, &format!("sessions/{id}/stop"), None), 204);
    let stopped = feed.until(|e| e["kind"] == "saved" && e["saved"]["state"]["kind"] == "idle");
    assert_eq!(stopped["live"], Value::Null);
    let text = stopped["saved"].to_string();
    assert!(text.contains("说到一") && text.contains("\"cut\""), "{text}");

    assert_eq!(page.status(Method::POST, &format!("sessions/{id}/messages"), Some(json!({ "text": "接着" }))), 204);
    feed.until(|e| e["saved"].to_string().contains("好了"));
    w.rest(id.parse().unwrap());

    let all = page.see(&id);
    assert_eq!(kinds(&all)[..4], ["context", "mail", "reply", "reply"]);
    assert_eq!(all["items"][2]["body"]["pieces"][0]["progress"]["kind"], "done");
    let listed = page.get("overview");
    assert_eq!(
        (&listed["sessions"][0]["title"], &listed["sessions"][0]["agent_name"]),
        (&json!("干活"), &json!("工人"))
    );

    // 断线重连：只补没看过的
    let next = all["next"].as_i64().unwrap();
    let again = page.resume(&format!("session={id}"), &next.to_string()).until(|e| e["kind"] == "saved");
    assert_eq!((kinds(&again["saved"]).len(), &again["saved"]["next"]), (0, &json!(next)));
}

#[test]
fn requests_that_make_no_sense_say_why() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let id = page.open("做");
    w.rest(id.parse().unwrap());
    let say = |text: &str| Some(json!({ "text": text }));
    assert_eq!(page.status(Method::POST, &format!("sessions/{id}/messages"), say(" \n")), 400);
    assert_eq!(page.status(Method::POST, &format!("sessions/{id}/retry"), None), 409);
    let nobody = "00000000-0000-0000-0000-000000000000";
    for path in [nobody, "nonsense"] {
        assert_eq!(page.status(Method::POST, &format!("sessions/{path}/messages"), say("x")), 404);
    }
    assert_eq!(page.status(Method::POST, "sessions", Some(json!({ "agent": nobody, "text": "x" }))), 400);
    assert_eq!(page.status(Method::GET, "nothing", None), 404);
    let gone = page.watch(&format!("session={nobody}")).until(|e| e["kind"] != "overview");
    assert_eq!(gone["kind"], "gone");
    // 后来别处有了新会话，正开着的页面会知道
    let mut feed = page.watch("");
    feed.until(|e| e["kind"] == "overview");
    page.open("又一个");
    feed.until(|e| e["kind"] == "overview");
    until("it is listed", || page.get("overview")["sessions"][0]["title"] == "又一个");
}

/// 开着的连接也要跟着失效：登录退出了，会话被删了。
#[test]
fn an_open_feed_ends_with_what_it_shows() {
    let w = World::new(|_, request| match request.to_string().contains("动手删") {
        true if !request.to_string().contains("tool_result") => {
            Answer::Call(vec![("delete_agent", json!({ "agent": "工人" }))])
        }
        _ => Answer::Say("好"),
    });
    let page = Page::login(&w);
    let id = page.open("做");
    w.rest(id.parse().unwrap());
    let mut feed = page.watch(&format!("session={id}"));
    feed.until(|e| e["kind"] == "saved");
    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    w.rest(w.open_with(admin, "动手删"));
    feed.until(|e| e["kind"] == "gone");

    let mut response = page.watch("").response;
    assert_eq!(page.status(Method::POST, "logout", None), 204);
    w.server.block(async { while response.chunk().await.unwrap().is_some() {} });
}

#[test]
fn other_sites_cannot_act_for_the_user() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let url = format!("http://{}/api/overview", w.server.address);
    for (site, status) in [("same-origin", 200), ("none", 200), ("same-site", 403), ("cross-site", 403)] {
        let request = page.http.get(&url).header(COOKIE, &page.cookie).header("sec-fetch-site", site);
        assert_eq!(w.server.block(request.send()).unwrap().status(), status, "{site}");
    }
    // 不等收完就拒绝，所以也可能是断开
    let huge = json!({ "agent": "", "text": "x".repeat(2 << 20) });
    let url = format!("http://{}/api/sessions", w.server.address);
    let refused = w.server.block(page.http.post(url).header(COOKIE, &page.cookie).json(&huge).send());
    if let Ok(refused) = refused {
        assert_eq!(refused.status(), 413);
        assert!(w.server.block(refused.json::<Value>()).unwrap()["error"].as_str().unwrap().contains("1 MB"));
    }
}

/// 页面上管看板：建、看、审核、删除，别处的变化推得到。
#[test]
fn the_board_is_run_from_the_page() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![(
            "issue_update",
            json!({ "issue": 1, "status": "in_review", "assignee": "user", "message": "请审" }),
        )]),
        _ => Answer::Say("好"),
    });
    let page = Page::login(&w);
    let agent = w.agent.to_string();
    let new = |title: &str, upstream: Value| {
        json!({ "title": title, "description": "细节", "status": "in_progress", "priority": "high", "owner": agent,
                "assignee": { "kind": "agent", "id": agent }, "upstream": upstream })
    };
    let mut feed = page.watch("");
    feed.until(|e| e["kind"] == "overview");
    let created = page.ask(Method::POST, "issues", Some(new("做事", json!([]))));
    assert_eq!(w.server.block(created.json::<Value>()).unwrap(), json!({ "id": 1 }));
    feed.until(|e| e["kind"] == "overview");
    assert_eq!(page.status(Method::POST, "issues", Some(new("下一步", json!([1])))), 200);
    until("it is handed over", || page.get("issues/1")["issue"]["standing"] == "with_user");

    let act = |id: i64, action: Value| page.status(Method::POST, &format!("issues/{id}"), Some(action));
    let detail = page.get("issues/1");
    assert_eq!(detail["downstream"], json!([{ "id": 2, "status": "in_progress" }]));
    let handed = detail["events"].as_array().unwrap().iter().find(|e| e["said"] == true).unwrap();
    assert_eq!((&handed["body"], &handed["who"]), (&json!("请审"), &json!("工人")));
    assert_eq!(handed["session"], detail["workers"][0]["session"]);
    // 在待处理里，不是通知
    let overview = page.get("overview");
    let pending = &overview["handed"][0];
    let said = (&pending["id"], &pending["wanted"], &pending["by"], &pending["said"]);
    assert_eq!(said, (&json!(1), &json!("review"), &json!("工人"), &json!("请审")));
    assert_eq!((&overview["badge"], page.get("notices")), (&json!(1), json!([])));
    assert_eq!(act(1, json!({ "kind": "send_back", "reason": " " })), 400);
    assert_eq!(act(1, json!({ "kind": "edit", "title": "改了", "assignee": { "kind": "nobody" } })), 204);
    let overview = page.get("overview");
    assert_eq!((&overview["handed"], &overview["badge"]), (&json!([]), &json!(0)), "handled, it is gone");
    assert_eq!(page.get("issues/1")["issue"]["assignee"], Value::Null);
    assert_eq!(act(1, json!({ "kind": "approve" })), 400, "it is not with the user any more");
    assert_eq!(act(1, json!({ "kind": "comment", "text": "算了" })), 204);
    w.rest(detail["workers"][0]["session"].as_str().unwrap().parse().unwrap());
    assert_eq!(act(1, json!({ "kind": "delete" })), 204);
    assert_eq!(page.status(Method::GET, "issues/1", None), 404);
    assert_eq!(act(2, json!({ "kind": "stop", "status": "cancelled", "message": null })), 204);
    let all = page.get("issues");
    assert_eq!((all["issues"].as_array().unwrap().len(), &all["issues"][0]["standing"]), (1, &json!("closed")));
}

#[test]
fn triggers_are_run_from_the_page() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let new = |cron: &str| {
        json!({ "name": "早报", "agent": w.agent.to_string(), "prompt": "写早报", "enabled": true,
                "how": { "kind": "schedule", "cron": cron, "check": null } })
    };
    assert_eq!(page.status(Method::POST, "triggers", Some(new("0 9 * *"))), 400);
    assert_eq!(page.status(Method::POST, "triggers", Some(new("0 9 * * *"))), 200);
    let one = || page.get("triggers")[0].clone();
    assert!(one()["phase"]["next"].is_i64() && one()["agent"]["name"] == "工人");
    let path = format!("triggers/{}", one()["id"].as_str().unwrap());
    let ran = page.ask(Method::POST, &path, Some(json!({ "kind": "run" })));
    let ran: Value = w.server.block(ran.json()).unwrap();
    assert_eq!(ran["session"], one()["last_session"]);
    w.rest(ran["session"].as_str().unwrap().parse().unwrap());
    assert_eq!(page.status(Method::POST, &path, Some(json!({ "kind": "edit", "enabled": false }))), 200);
    assert_eq!(one()["phase"], json!({ "kind": "off" }));
    assert_eq!(page.status(Method::POST, &path, Some(json!({ "kind": "delete" }))), 200);
    assert_eq!(page.get("triggers"), json!([]));
    assert_eq!(page.status(Method::POST, &path, Some(json!({ "kind": "run" }))), 400);
}

#[test]
fn files_and_cards_go_through_the_page() {
    let question = json!({ "questions": [{ "question": "哪个？", "header": "选",
        "options": [{ "label": "甲" }, { "label": "乙" }] }] });
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![("ask_user", question.clone())]),
        _ => Answer::Say("好"),
    });
    let page = Page::login(&w);
    let url = format!("http://{}/api/files?name=%3Cb%3E.html", w.server.address);
    let content = vec![b'x'; 3 << 20];
    let sent = page.http.post(url).header(COOKIE, &page.cookie).body(content).send();
    let file: Value = w.server.block(async { sent.await.unwrap().json().await.unwrap() });
    let (hash, name) = (file["hash"].as_str().unwrap(), &file["name"]);
    let got = page.ask(Method::GET, &format!("files/{hash}?name=a.html"), None);
    let header = |name: &str| got.headers()[name].to_str().unwrap().to_string();
    assert!(header("content-disposition").starts_with("attachment") && header("content-type").contains("octet-stream"));
    assert_eq!(got.content_length(), Some(3 << 20));
    let stranger = Page { w: &w, http: Http::new(), cookie: String::new() };
    assert_eq!(stranger.status(Method::GET, &format!("files/{hash}"), None), 401);

    let new = json!({ "agent": w.agent.to_string(), "text": "", "files": [{ "hash": hash, "name": name }] });
    let created: Value = w.server.block(page.ask(Method::POST, "sessions", Some(new)).json()).unwrap();
    let id = created["id"].as_str().unwrap();
    until("the card shows up", || page.get("overview")["todos"].as_array().unwrap().len() == 1);
    let overview = page.get("overview");
    assert_eq!(overview["sessions"][0]["state"]["kind"], "waiting");
    assert_eq!((&overview["badge"], page.get("notices")), (&json!(1), json!([])), "a card is not a notice");
    let todo = &overview["todos"][0];
    assert_eq!((todo["session"].as_str().unwrap(), &todo["card"]["kind"]), (id, &json!("questions")));
    assert_eq!(page.status(Method::DELETE, &format!("sessions/{id}"), None), 409, "it is still busy");
    let answer = |answers: Value| {
        let reply = json!({ "kind": "chosen", "answers": answers });
        let body = json!({ "item": todo["item"], "position": todo["position"], "mark": todo["mark"], "reply": reply });
        page.status(Method::POST, &format!("sessions/{id}/answer"), Some(body))
    };
    assert_eq!((answer(json!([])), answer(json!([["乙"]])), answer(json!([["甲"]]))), (400, 204, 400));
    until("it is done", || page.get("overview")["sessions"][0]["state"]["kind"] == "idle");
    assert_eq!(page.see(id)["items"][1]["body"]["files"][0]["name"], *name);
    assert_eq!(page.status(Method::DELETE, &format!("sessions/{id}"), None), 204);
    assert_eq!(page.status(Method::DELETE, &format!("sessions/{id}"), None), 404);
}

#[test]
fn a_session_can_use_another_model_that_exists() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let models = json!({
        "default": "fake:model",
        "providers": [{ "name": "fake", "models": ["fake:model", "fake:model-2"], "error": null }],
    });
    assert_eq!(page.get("models"), models);

    let create = |model: &str| {
        page.ask(
            Method::POST,
            "sessions",
            Some(json!({ "agent": w.agent.to_string(), "text": "干活", "model": model })),
        )
    };
    let refused = create("fake:modle-2");
    assert_eq!(refused.status(), 400);
    let refused: Value = w.server.block(refused.json()).unwrap();
    assert!(refused["error"].as_str().unwrap().contains("没有模型 modle-2"), "{refused}");

    let created: Value = w.server.block(create("fake:model-2").json()).unwrap();
    w.rest(created["id"].as_str().unwrap().parse().unwrap());
    let asked = w.model.requests();
    assert_eq!(asked.len(), 1, "the refused one never started");
    assert_eq!(asked[0]["model"], "model-2");
}

#[test]
fn speech_becomes_text() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    assert_eq!(page.get("transcribe"), json!({ "available": true }));
    let say = |audio: Vec<u8>, kind: &str| {
        let url = format!("http://{}/api/transcribe", w.server.address);
        let request = page.http.post(url).header(COOKIE, &page.cookie).header("content-type", kind).body(audio);
        let response = w.server.block(request.send()).unwrap();
        (response.status().as_u16(), w.server.block(response.json::<Value>()).unwrap())
    };
    // 比普通消息的上限大
    let (status, said) = say(vec![1; 1_500_000], "audio/webm;codecs=opus");
    assert_eq!((status, said["text"].as_str().unwrap()), (200, heard(1_500_000).as_str()));
    for (audio, kind, why) in [
        (b"x".to_vec(), "text/plain", "不认识"),
        (vec![], "audio/mp4", "空的"),
        (b"BAD".to_vec(), "audio/mp4", "bad audio"),
    ] {
        let (status, refused) = say(audio, kind);
        assert!(status == 400 && refused["error"].as_str().unwrap().contains(why), "{refused}");
    }
    assert_eq!(say(vec![1; 2_000_001], "audio/webm").0, 413);
}

fn heard(bytes: usize) -> String {
    let data = "data:audio/webm;base64,".len() + bytes.div_ceil(3) * 4;
    format!(r#""listens" {{"format":"webm","language_hints":["zh"]}} {data}字节"#)
}

#[test]
fn mcp_servers_are_managed_and_tried() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let agent = w.agent.to_string();
    let transport = |script: &str| json!({ "kind": "stdio", "command": "bash", "args": ["-c", script], "env": {} });
    let new = |name: &str, transport: Value| json!({ "name": name, "owner": agent, "enabled": false, "transport": transport });
    let create = |new: Value| page.status(Method::POST, "mcp", Some(new));
    assert_eq!(create(new("demo", transport("echo 起不来 >&2; exit 1"))), 204);
    assert_eq!(create(new("demo", transport("x"))), 400, "the name is taken");
    assert_eq!(create(new("Bad_Name", transport("x"))), 400);
    assert_eq!(create(new("other", transport("${vault:X"))), 400);

    let try_out = page.ask(Method::POST, "mcp/demo/try", Some(json!({ "agent": agent })));
    assert_eq!(try_out.status(), 400);
    let why = w.server.block(try_out.text()).unwrap();
    assert!(why.contains("起不来"), "{why}");

    let edit = json!({ "kind": "edit", "enabled": true, "owner": "" });
    assert_eq!(page.status(Method::POST, "mcp/demo", Some(edit)), 204);
    let all = page.get("mcp");
    assert!(
        all[0]["enabled"] == true && all[0]["owner"].is_null() && all[0]["transport"]["command"] == "bash",
        "{all}"
    );
    assert_eq!(page.status(Method::POST, "mcp/demo", Some(json!({ "kind": "delete" }))), 204);
    assert_eq!(page.get("mcp"), json!([]));
}
