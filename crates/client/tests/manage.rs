//! 管理页面的接口：agent、角色、资源、工作目录、agent 页面、客户端。

mod common;

use std::fs;

use common::model::Answer;
use common::until;
use common::world::World;
use reqwest::header::{CONTENT_SECURITY_POLICY, COOKIE, RANGE, SET_COOKIE};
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
        let response = page.ask(Method::POST, "/api/login", Some(json!({ "password": "open sesame" })));
        page.cookie = response.headers()[SET_COOKIE].to_str().unwrap().split(';').next().unwrap().into();
        page
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method, format!("http://{}{path}", self.w.server.address)).header(COOKIE, &self.cookie)
    }

    fn send(&self, request: reqwest::RequestBuilder) -> Response {
        self.w.server.block(request.send()).unwrap()
    }

    fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let request = self.request(method, path);
        self.send(match body {
            Some(body) => request.json(&body),
            None => request,
        })
    }

    fn get(&self, path: &str) -> Value {
        let response = self.ask(Method::GET, &format!("/api/{path}"), None);
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        self.w.server.block(response.json()).unwrap()
    }

    /// 做成了返回答复（没有就是 null），没做成返回状态和原因。
    fn post(&self, path: &str, body: Value) -> Result<Value, (u16, String)> {
        let response = self.ask(Method::POST, &format!("/api/{path}"), Some(body));
        let (status, text) = (response.status(), self.w.server.block(response.text()).unwrap());
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        match status.is_success() {
            true => Ok(value),
            false => Err((status.as_u16(), value["error"].as_str().unwrap_or(&text).into())),
        }
    }

    /// 被拒绝，原因里有这几个字。
    fn refused(&self, path: &str, body: Value, why: &str) {
        let (status, said) = self.post(path, body).unwrap_err();
        assert!((400..500).contains(&status) && said.contains(why), "{status} {said}");
    }
}

fn names(items: &Value) -> Vec<&str> {
    items.as_array().unwrap().iter().map(|i| i["item"]["name"].as_str().unwrap()).collect()
}

fn skill(about: &str) -> String {
    format!("---\ndescription: {about}\n---\n正文")
}

fn write(at: &str, text: &str, version: Value) -> Value {
    json!({ "kind": "write", "at": at, "text": text, "version": version, "owner": null })
}

#[test]
fn agents_and_roles_are_managed_from_the_page() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    page.post("resource", write("skill/deploy/SKILL.md", &skill("上线"), Value::Null)).unwrap();

    let role = |allow: &str| json!({ "name": "ops", "description": "运维", "allow": [allow], "deny": [] });
    page.refused("roles", role("use:skill:nothing"), "指不到");
    let given = page.post("roles/preview", role("use:skill:dep*")).unwrap();
    assert_eq!(names(&given["usable"]), ["deploy"]);
    let given = page.post("roles/preview", role("write:skill:dep*")).unwrap();
    assert_eq!(given["usable"][0]["reach"], "write");
    page.post("roles", role("use:skill:dep*")).unwrap();
    page.refused("roles", role("use:skill:dep*"), "已经有");

    let draft = json!({ "agent": null, "roles": ["ops"], "allow": [], "deny": ["use:tool:run_shell"] });
    let access = page.post("agents/preview", draft).unwrap();
    let via = access["usable"].as_array().unwrap().iter().find(|u| u["item"]["name"] == "deploy").unwrap();
    assert_eq!(via["via"], json!({ "kind": "rule", "role": "ops", "rule": "use:skill:dep*" }));
    assert_eq!(names(&access["denied"]), ["run_shell"]);
    assert!(names(&access["usable"]).contains(&"read_file") && !names(&access["usable"]).contains(&"create_agent"));

    let new = json!({ "name": "新人", "description": "跑腿", "client": "test", "roles": ["ops"] });
    let id = page.post("agents", new.clone()).unwrap()["id"].as_str().unwrap().to_string();
    page.refused("agents", new, "已经有叫");
    let at = format!("agents/{id}");
    let detail = || page.get(&at);
    assert_eq!((&detail()["client"], &detail()["roles"]), (&json!("test"), &json!(["ops"])));
    page.refused("roles/ops", json!({ "kind": "delete" }), "新人");

    let edit = |change: Value| json!({ "kind": "edit", "version": detail()["version"], "change": change });
    page.post(&at, edit(json!({ "name": "老手", "roles": [] }))).unwrap();
    assert_eq!((&detail()["summary"]["name"], &detail()["summary"]["description"]), (&json!("老手"), &json!("跑腿")));
    page.refused(&at, edit(json!({ "model": "nobody:x" })), "服务商");
    // 两处同时改：后存的那份没见过刚加的禁止，不能盖掉它
    let (one, other) =
        (edit(json!({ "deny": ["use:tool:run_shell"] })), edit(json!({ "deny": ["use:tool:read_file"] })));
    page.post(&at, one).unwrap();
    let (status, why) = page.post(&at, other).unwrap_err();
    assert!(status == 409 && why.contains("改过"), "{why}");
    assert_eq!(detail()["deny"], json!(["use:tool:run_shell"]));

    let ops = || page.get("roles").as_array().unwrap().iter().find(|r| r["name"] == "ops").unwrap().clone();
    let edit = |change: Value| json!({ "kind": "edit", "version": ops()["version"], "change": change });
    let (one, other) = (edit(json!({ "description": "换了" })), edit(json!({ "allow": [] })));
    page.post("roles/ops", one).unwrap();
    assert_eq!(page.post("roles/ops", other).unwrap_err().0, 409);
    let ops = ops();
    assert_eq!((&ops["description"], &ops["allow"]), (&json!("换了"), &json!(["use:skill:dep*"])));
    page.post("roles/ops", json!({ "kind": "delete" })).unwrap();
    page.refused("roles/base", json!({ "kind": "delete" }), "内置");

    // 默认的至多一个；归档了就不再是
    let defaults = || {
        let all = page.get("agents");
        let defaults = all.as_array().unwrap().iter().filter(|a| a["default"] == true);
        defaults.map(|a| a["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let default = |yes: bool| json!({ "kind": "default", "default": yes });
    page.post(&format!("agents/{}", w.agent), default(true)).unwrap();
    page.post(&at, default(true)).unwrap();
    page.post(&format!("agents/{}", w.agent), default(false)).unwrap();
    assert_eq!(defaults(), ["老手"]);
    page.post(&at, json!({ "kind": "archive", "archived": true })).unwrap();
    assert!(defaults().is_empty());
    page.refused(&at, default(true), "归档");
    page.post(&at, json!({ "kind": "archive", "archived": false })).unwrap();
    page.post(&at, json!({ "kind": "delete" })).unwrap();
    assert_eq!(page.ask(Method::GET, &format!("/api/{at}"), None).status(), 404);
}

#[test]
fn a_busy_agent_is_neither_archived_nor_deleted_nor_moved() {
    let w = World::new(|_, _| Answer::Stall("在想"));
    let page = Page::login(&w);
    let session = w.open("做");
    let at = format!("agents/{}", w.agent);
    let edit = |change: Value| json!({ "kind": "edit", "version": page.get(&at)["version"], "change": change });
    for action in [
        json!({ "kind": "archive", "archived": true }),
        json!({ "kind": "delete" }),
        edit(json!({ "workspace": "/tmp/elsewhere" })),
    ] {
        page.refused(&at, action, "没做完");
    }
    page.post(&at, edit(json!({ "description": "说明随时能改" }))).unwrap();
    w.stop(session);
    w.rest(session);
    page.post(&at, json!({ "kind": "delete" })).unwrap();
}

#[test]
fn resources_are_edited_without_overwriting_each_other() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let read = |at: &str| page.get(&format!("resource?at={at}"));

    let mine = format!("memory/@{}", w.agent);
    let before = read(&mine);
    page.post("resource", write(&mine, "一", before["version"].clone())).unwrap();
    let seen = read(&mine)["version"].clone();
    page.post("resource", write(&mine, "二", seen.clone())).unwrap();
    let (status, why) = page.post("resource", write(&mine, "三", seen)).unwrap_err();
    assert!(status == 409 && why.contains("改过"), "{why}");
    assert_eq!(read(&mine)["text"], "二");
    page.refused("resource", write(&mine, &"长".repeat(5000), read(&mine)["version"].clone()), "4000");
    page.refused("resource", json!({ "kind": "delete", "at": "memory/global" }), "不能删");
    page.refused("resource", write("memory/me", "x", Value::Null), "用户");

    page.refused("resource", write("skill/draw/SKILL.md", "没有开头", Value::Null), "---");
    let mut new = write("skill/draw/SKILL.md", &skill("画图"), Value::Null);
    new["owner"] = w.agent.to_string().into();
    page.post("resource", new).unwrap();
    page.refused("resource", write("skill/draw/SKILL.md", &skill("又一个"), Value::Null), "已经有");
    let binary = [0u8, 255, 1, 2];
    let upload = |query: &str| {
        let request = page.request(Method::POST, &format!("/api/resource/upload?at=skill/draw/a/logo.png{query}"));
        page.send(request.body(binary.to_vec())).status().as_u16()
    };
    assert_eq!((upload(""), upload("")), (204, 409));
    let detail = page.get("skills/draw");
    let logo = &detail["files"][1];
    assert_eq!((&logo["path"], &logo["text"], &logo["size"]), (&json!("a/logo.png"), &json!(false), &json!(4)));
    assert_eq!(upload(&format!("&version={}", logo["version"].as_str().unwrap())), 204);
    assert_eq!(read("skill/draw/a/logo.png")["text"], Value::Null);
    let raw = page.ask(Method::GET, "/api/resource/raw?at=skill/draw/a/logo.png", None);
    assert_eq!(raw.headers()["content-type"], "image/png");
    assert_eq!(w.server.block(raw.bytes()).unwrap()[..], binary);

    let skill_now = || page.get("resources")["skills"][0].clone();
    assert_eq!(
        (&skill_now()["owner"]["name"], &skill_now()["users"][0]["via"]["kind"]),
        (&json!("工人"), &json!("owner"))
    );
    page.post("resource", json!({ "kind": "give_skill", "skill": "draw", "owner": null })).unwrap();
    assert_eq!((&skill_now()["owner"], &skill_now()["users"]), (&Value::Null, &json!([])));
    page.post("resource", json!({ "kind": "delete", "at": "skill/draw/SKILL.md" })).unwrap();
    assert_eq!(page.get("resources")["skills"], json!([]));

    let secret = json!({ "name": "TOKEN", "description": "令牌", "usage": "shell", "value": "hunter2", "owner": null });
    page.post("secrets", secret.clone()).unwrap();
    page.refused("secrets", secret, "已经有");
    page.post("secrets/TOKEN", json!({ "kind": "edit", "usage": "scripts" })).unwrap();
    page.post("secrets/TOKEN", json!({ "kind": "set", "value": "hunter3" })).unwrap();
    page.post("secrets/TOKEN", json!({ "kind": "give", "owner": w.agent.to_string() })).unwrap();
    let all = page.get("resources");
    let about = &all["secrets"][0];
    assert_eq!((&about["usage"], &about["description"]), (&json!("scripts"), &json!("令牌")));
    assert_eq!(about["owner"]["name"], "工人");
    assert!(!all.to_string().contains("hunter"));
    page.post("secrets/TOKEN", json!({ "kind": "delete" })).unwrap();
    page.refused("secrets/TOKEN", json!({ "kind": "delete" }), "没有 secret");
}

#[test]
fn files_are_looked_at_but_never_run_here() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    fs::create_dir(w.file("sub")).unwrap();
    fs::write(w.file("sub/片.mp4"), &big).unwrap();
    fs::write(w.file("a.html"), "<script>1</script>").unwrap();
    fs::write(w.file("../outside"), "x").unwrap();

    let base = format!("agents/{}", w.agent);
    let root = page.get(&format!("{base}/files"));
    let entries: Vec<_> = root["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(entries, ["sub", "a.html"]);
    let sub = page.get(&format!("{base}/files?path=sub"));
    assert_eq!(sub["entries"][0]["kind"], json!({ "kind": "file", "size": big.len() }));

    let file = |path: &str, range: Option<&str>| {
        let request = page.request(Method::GET, &format!("/api/{base}/file")).query(&[("path", path)]);
        page.send(match range {
            Some(range) => request.header(RANGE, range),
            None => request,
        })
    };
    let bytes = |response: Response| w.server.block(response.bytes()).unwrap();
    let whole = file("sub/片.mp4", None);
    assert_eq!(
        (&whole.headers()["content-type"], whole.content_length()),
        (&"video/mp4".parse().unwrap(), Some(3_000_000))
    );
    assert!(bytes(whole) == big);
    let part = file("sub/片.mp4", Some("bytes=1000000-2500000"));
    assert_eq!(
        (part.status().as_u16(), &part.headers()["content-range"]),
        (206, &"bytes 1000000-2500000/3000000".parse().unwrap())
    );
    assert!(bytes(part)[..] == big[1_000_000..=2_500_000]);
    assert!(bytes(file("sub/片.mp4", Some("bytes=-5")))[..] == big[big.len() - 5..]);
    assert_eq!(file("sub/片.mp4", Some("bytes=3000000-")).status(), 416);

    let html = file("a.html", None);
    assert_eq!(html.headers()["content-type"], "application/octet-stream");
    assert!(html.headers()["content-disposition"].to_str().unwrap().starts_with("attachment"));
    assert_eq!(file("../outside", None).status(), 404);
    assert_eq!(file("gone", None).status(), 404);
    let stranger = Page { w: &w, http: Http::new(), cookie: String::new() };
    for path in [format!("{base}/file?path=a.html"), format!("{base}/files"), "resource/raw?at=memory/global".into()] {
        assert_eq!(stranger.ask(Method::GET, &format!("/api/{path}"), None).status(), 401, "{path}");
    }
}

#[test]
fn a_page_opens_with_its_link_alone_and_apart_from_the_app() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    fs::create_dir_all(w.file("site/看板/data")).unwrap();
    fs::create_dir_all(w.file("site/draft")).unwrap();
    fs::write(w.file("site/看板/index.html"), "<h1>你好</h1>").unwrap();
    fs::write(w.file("site/看板/data/now.json"), "{}").unwrap();
    fs::write(w.file("private"), "x").unwrap();
    std::os::unix::fs::symlink("../../private", w.file("site/看板/up")).unwrap();

    let all = page.get("sites");
    assert_eq!((&all[0]["agent"]["name"], &all[0]["error"]), (&json!("工人"), &Value::Null));
    assert_eq!((all[0]["sites"].as_array().unwrap().len(), &all[0]["sites"][0]["name"]), (1, &json!("看板")));

    let share = |site: &str| json!({ "agent": w.agent.to_string(), "site": site, "lasts": "hour" });
    let url = page.post("sites/link", share("看板")).unwrap()["url"].as_str().unwrap().to_string();
    page.refused("sites/link", share("../x"), "页面名");
    let stranger = Page { w: &w, http: Http::new(), cookie: String::new() };
    let open = |url: &str| stranger.ask(Method::GET, url, None);
    let shown = open(&url);
    let policy = shown.headers()[CONTENT_SECURITY_POLICY].to_str().unwrap().to_string();
    assert!(policy.starts_with("sandbox allow-scripts") && !policy.contains("same-origin"), "{policy}");
    assert_eq!(shown.headers().get_all(CONTENT_SECURITY_POLICY).iter().count(), 1);
    assert_eq!(shown.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(w.server.block(shown.text()).unwrap(), "<h1>你好</h1>");
    let beside = |file: &str| url.replace("index.html", file);
    let data = open(&beside("data/now.json"));
    assert_eq!((data.status().as_u16(), &data.headers()["access-control-allow-origin"]), (200, &"*".parse().unwrap()));
    // 沙箱里的页面调平台接口，浏览器会标明是别的来源
    let cross = page.request(Method::GET, "/api/overview").header("sec-fetch-site", "cross-site");
    assert_eq!(page.send(cross).status(), 403);
    for bad in
        [beside("up"), beside("gone"), beside("..%2F..%2F..%2Fprivate"), url.replace(".", "0."), "/site/x/y/z/w".into()]
    {
        assert_eq!(open(&bad).status(), 404, "{bad}");
    }

    // 归档之后，发出去的链接也打不开
    let archive = |yes: bool| json!({ "kind": "archive", "archived": yes });
    page.post(&format!("agents/{}", w.agent), archive(true)).unwrap();
    assert_eq!(open(&url).status(), 404);
    page.post(&format!("agents/{}", w.agent), archive(false)).unwrap();
    assert_eq!(open(&url).status(), 200);
}

#[test]
fn machines_come_and_go_from_the_page() {
    let w = World::new(|_, _| Answer::Say("好"));
    let page = Page::login(&w);
    let machine = |name: &str| {
        page.get("clients").as_array().unwrap().iter().find(|c| c["name"] == name).cloned().unwrap_or_default()
    };
    let here = machine("test");
    assert!(here["online"] == true && here["connected_at"].is_i64() && here["agents"][0]["name"] == "工人", "{here}");

    page.refused("clients", json!({ "name": "test" }), "已经有");
    page.refused("clients", json!({ "name": " " }), "名字");
    let token = page.post("clients", json!({ "name": "别处" })).unwrap()["token"].as_str().unwrap().to_string();
    assert!(machine("别处")["online"] == false && machine("别处")["connected_at"].is_null());
    let other = common::Client::start(&w.dir.path().join("other"), w.server.address, &token);
    until("the other machine connects", || machine("别处")["online"] == true);

    // 离线时说清楚，而不是一直等
    let at = format!("agents/{}", w.agent);
    let version = page.get(&at)["version"].clone();
    page.post(&at, json!({ "kind": "edit", "version": version, "change": { "client": "别处" } })).unwrap();
    other.quit();
    until("the other machine is gone", || machine("别处")["online"] == false);
    let (files, sites) = (format!("/api/agents/{}/files", w.agent), page.get("sites"));
    let response = page.ask(Method::GET, &files, None);
    assert_eq!(response.status(), 503);
    assert!(w.server.block(response.text()).unwrap().contains("别处") && sites[0]["error"].is_string());

    let remove = format!("clients/{}/remove", machine("别处")["id"].as_str().unwrap());
    page.post(&remove, json!({})).unwrap();
    assert_eq!(machine("别处"), Value::Null);
    page.refused(&remove, json!({}), "没有这个客户端");
    assert_eq!(page.get(&format!("agents/{}", w.agent))["client"], Value::Null);
    assert_eq!(page.ask(Method::GET, &files, None).status(), 404);
}
