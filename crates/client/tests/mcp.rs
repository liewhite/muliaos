//! MCP：本地进程的、HTTP 的，和中途断掉时怎样。

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use common::model::{Answer, last_results};
use common::until;
use common::world::World;
use muliao_server::mcp::{self, Server, Transport};
use muliao_server::vault::{Secret, Usage};
use serde_json::{Value, json};

const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/mcp_server.py");

fn stdio(more: &[&str]) -> Transport {
    let args = std::iter::once(DEMO).chain(more.iter().copied()).map(String::from).collect();
    Transport::Stdio { command: "python3".into(), args, env: [("TOKEN".into(), "t-${vault:TOKEN}".into())].into() }
}

fn http(url: &str) -> Transport {
    Transport::Http { url: url.into(), headers: [("x-token".into(), "${vault:TOKEN}".into())].into() }
}

/// 归那个 agent 的，连同它们要的 secret。
fn add(w: &World, servers: Vec<(&str, Transport)>) {
    let owner = Some(w.agent);
    let (name, description) = ("TOKEN".to_string(), String::new());
    let secret =
        Secret { name, owner, description, usage: Usage::Scripts, value: muliao_server::vault::Value::text("hunter2") };
    w.server.block(w.server.vault.put(secret)).unwrap();
    for (name, transport) in servers {
        put(w, Server { name: name.into(), owner, enabled: true, transport });
    }
}

fn put(w: &World, server: Server) {
    let put = move |tx: &rusqlite::Transaction| match mcp::get(tx, &server.name) {
        Ok(_) => mcp::update(tx, &server),
        Err(_) => mcp::create(tx, &server),
    };
    w.server.block(w.server.db.write(put)).unwrap();
}

fn tools(request: &Value) -> Vec<&str> {
    let names = request["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap());
    names.filter(|n| n.starts_with("mcp__")).collect()
}

fn lines(w: &World, name: &str) -> usize {
    fs::read_to_string(w.file(name)).map_or(0, |text| text.lines().count())
}

#[test]
fn a_local_server_is_used_like_any_tool() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![
            ("mcp__demo__echo", json!({ "text": "你好" })),
            ("mcp__demo__boom", json!({})),
            ("mcp__demo__token", json!({})),
            ("mcp__demo__image", json!({})),
            ("mcp__demo__crash", json!({})),
            ("mcp__demo__echo", json!({ "text": "又活了" })),
        ]),
        _ => Answer::Say("好了"),
    });
    add(&w, vec![("demo", stdio(&[])), ("broken", stdio(&["--broken"]))]);
    w.rest(w.open("试试"));
    let requests = w.model.requests();
    let names = ["boom", "crash", "echo", "image", "slow", "token"].map(|n| format!("mcp__demo__{n}"));
    assert_eq!(tools(&requests[0]), names);
    assert_eq!(requests[0]["tools"], requests[1]["tools"], "the tools stay the same during a run");
    let first = requests[0].to_string();
    assert!(
        first.contains("MCP server broken 这次不可用") && first.contains("my token is t-[secret:TOKEN]"),
        "{first}"
    );
    assert!(first.contains("mcp__demo__bad.name 没有加载"), "{first}");

    let results = last_results(&requests[1]);
    let [echo, boom, token, image, crash, again] = &results[..] else { panic!("{results:?}") };
    assert_eq!((&**echo, &**boom, &**token, &**again), ("你好", "it broke", "token=t-[secret:TOKEN]", "又活了"));
    assert_eq!(image, "[图片 1，附在后面]");
    let shown = &requests[1]["messages"].as_array().unwrap().last().unwrap()["content"][3]["content"][1];
    assert_eq!(shown["source"]["media_type"], "image/png", "the model sees it");
    assert!(crash.contains("改了什么不知道"), "{crash}");
    assert!(!requests[1].to_string().contains("hunter2"));
    assert_eq!(lines(&w, "starts"), 3, "demo twice, broken once");
    assert_eq!(w.server.executions(), 0, "every outcome was released");
}

fn slow() -> World {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("mcp__demo__slow", json!({}))]),
        _ => Answer::Say("好了"),
    });
    add(&w, vec![("demo", stdio(&[]))]);
    w
}

#[test]
fn a_server_restart_waits_for_the_same_call() {
    let w = slow();
    let id = w.open("跑");
    until("it is called", || lines(&w, "calls") == 1);
    let w = w.restart_server();
    fs::write(w.file("go"), "").unwrap();
    w.rest(id);
    assert_eq!(last_results(&w.model.requests()[1]), ["finished"]);
    assert_eq!((lines(&w, "calls"), lines(&w, "starts")), (1, 1));
}

#[test]
fn a_client_restart_or_a_stop_ends_the_process_and_nothing_is_called_twice() {
    let alive = |w: &World| {
        let pids = fs::read_to_string(w.file("starts")).unwrap();
        // SAFETY: 信号 0 只问在不在
        pids.lines().filter(|pid| unsafe { libc::kill(pid.parse().unwrap(), 0) } == 0).count()
    };
    let w = slow();
    let id = w.open("跑");
    until("it is called", || lines(&w, "calls") == 1);
    let w = w.restart_client();
    w.rest(id);
    let results = last_results(&w.model.requests()[1]);
    assert!(results[0].contains("客户端中途退出过") && results[0].contains("没有重新执行"), "{results:?}");
    assert_eq!((lines(&w, "calls"), alive(&w)), (1, 0));

    let w = slow();
    let id = w.open("跑");
    until("it is called", || lines(&w, "calls") == 1);
    w.stop(id);
    until("the process is gone", || alive(&w) == 0);
    assert_eq!((lines(&w, "calls"), w.model.requests().len()), (1, 1));
}

/// 假的 HTTP server：只认带着密钥的；`hang` 一直不答。
fn start_http(w: &World) -> (String, Arc<Mutex<Vec<String>>>) {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = calls.clone();
    let handle = move |headers: HeaderMap, Json(body): Json<Value>| {
        let log = log.clone();
        async move { answer(&headers, &body, &log).await }
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    w.model.spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        axum::serve(listener, Router::new().route("/mcp", post(handle))).await.unwrap();
    });
    (url, calls)
}

async fn answer(headers: &HeaderMap, body: &Value, log: &Mutex<Vec<String>>) -> Response {
    if headers.get("x-token").is_none_or(|t| t != "hunter2") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = match body["method"].as_str().unwrap() {
        "initialize" => json!({
            "protocolVersion": body["params"]["protocolVersion"],
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "web", "version": "1" },
        }),
        "tools/list" => {
            let tool = |name| json!({ "name": name, "inputSchema": { "type": "object" } });
            json!({ "tools": [tool("hello"), tool("hang")] })
        }
        "tools/call" => {
            let name = body["params"]["name"].as_str().unwrap().to_string();
            log.lock().unwrap().push(name.clone());
            if name == "hang" {
                std::future::pending::<()>().await;
            }
            json!({ "content": [{ "type": "text", "text": format!("hello {}", body["params"]["arguments"]["who"]) }] })
        }
        _ => return StatusCode::ACCEPTED.into_response(),
    };
    Json(json!({ "jsonrpc": "2.0", "id": body["id"], "result": result })).into_response()
}

#[test]
fn an_http_server_is_called_once_even_if_we_restart() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("mcp__web__hello", json!({ "who": 7 })), ("mcp__web__hang", json!({}))]),
        1 => Answer::Call(vec![("mcp__web__hello", json!({}))]),
        _ => Answer::Say("好了"),
    });
    let (url, calls) = start_http(&w);
    add(&w, vec![("web", http(&url)), ("nowhere", http("http://127.0.0.1:9/mcp"))]);
    let id = w.open("跑");
    until("it hangs", || *calls.lock().unwrap() == ["hello", "hang"]);
    let enabled = Server { name: "web".into(), owner: Some(w.agent), enabled: true, transport: http(&url) };
    // 停用马上生效，这次运行里工具列表不变
    put(&w, Server { enabled: false, ..enabled });
    let w = w.restart_server();
    w.rest(id);
    let requests = w.model.requests();
    assert_eq!(tools(&requests[0]), ["mcp__web__hang", "mcp__web__hello"]);
    assert!(requests[0].to_string().contains("MCP server nowhere 这次不可用"));
    let results = last_results(&requests[1]);
    assert_eq!(results[0], "hello 7");
    assert!(results[1].contains("平台中途重启过") && results[1].contains("可能已经生效"), "{results:?}");
    assert!(last_results(&requests[2])[0].contains("已经停用"));
    assert_eq!(requests[0]["tools"], requests[2]["tools"]);
    assert_eq!(*calls.lock().unwrap(), ["hello", "hang"]);

    w.send(id, "再来");
    w.rest(id);
    assert!(tools(w.model.requests().last().unwrap()).is_empty());
}

#[test]
fn only_those_allowed_see_it_and_it_outlives_its_owner_when_shared() {
    let w = World::new(|_, _| Answer::Say("好"));
    let owner = w.add("主人", json!({}));
    for name in ["shared", "private"] {
        let transport = Transport::Http { url: "http://127.0.0.1:9".into(), headers: BTreeMap::new() };
        put(&w, Server { name: name.into(), owner: Some(owner), enabled: true, transport });
    }
    let rules = json!({ "allow": ["use:mcp:shared"], "deny": ["use:tool:mcp__shared__drop"] });
    let friend = w.add("朋友", rules);
    w.rest(w.open_with(friend, "在吗"));
    let request = w.model.requests()[0].to_string();
    assert!(request.contains("MCP server shared") && !request.contains("MCP server private"), "{request}");

    let release = move |tx: &rusqlite::Transaction| {
        let mut others = muliao_server::agents::permissions_of_all(tx)?;
        others.retain(|p| p.agent() != owner);
        mcp::release_agent(tx, owner, &others)?;
        mcp::all(tx)
    };
    let left = w.server.block(w.server.db.write(release)).unwrap();
    assert!(left.len() == 1 && left[0].name == "shared" && left[0].owner.is_none(), "{left:?}");
}
