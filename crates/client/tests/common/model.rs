//! 假的模型服务商：说 Anthropic Messages，照剧本回答。服务端重启时它还在。别的外部服务也由它假扮。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

pub enum Answer {
    Say(&'static str),
    /// 说这么多，报这么大的输入
    SayAt(u64, &'static str),
    /// 工具名与参数
    Call(Vec<(&'static str, Value)>),
    /// 工具调用写到一半，到了长度上限
    Cut(&'static str, Value),
    /// 说了一点就再没动静
    Stall(&'static str),
    Fail(u16),
}

pub struct FakeModel {
    runtime: Runtime,
    pub address: SocketAddr,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeModel {
    /// 第 n 个请求（从 0 起）怎么回答。
    pub fn start(script: impl Fn(usize, &Value) -> Answer + Send + Sync + 'static) -> Self {
        let runtime = Runtime::new().unwrap();
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (script, log) = (Arc::new(script), requests.clone());
        let handle = move |headers: HeaderMap, Json(body): Json<Value>| {
            assert_eq!(headers["x-api-key"], "key");
            let mut log = log.lock().unwrap();
            let n = log.len();
            let answer = script(n, &body);
            log.push(body);
            std::future::ready(respond(n, answer))
        };
        let router = Router::new()
            .route("/v1/messages", post(handle))
            .route("/web/v1/tools/{what}", post(web_service))
            .route("/voice/services/aigc/multimodal-generation/generation", post(voice_service))
            .route("/v1/models", get(async || Json(json!({ "data": [{ "id": "model" }, { "id": "model-2" }] }))))
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let address = listener.local_addr().unwrap();
        runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { runtime, address, requests }
    }

    /// 另起一个服务，服务端重启时它也还在。
    pub fn spawn(&self, service: impl Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(service);
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// 请求的最后一条消息里各个工具的结果。
pub fn last_results(request: &Value) -> Vec<String> {
    let last = request["messages"].as_array().unwrap().last().unwrap()["content"].as_array().unwrap();
    let text = |r: &Value| {
        let text = r["content"].as_str().or_else(|| r["content"][0]["text"].as_str());
        text.unwrap().to_string()
    };
    last.iter().filter(|part| part["type"] == "tool_result").map(text).collect()
}

/// 网页服务：只抓得到 https://good.example 的。
async fn web_service(Path(what): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    assert_eq!(headers["authorization"], "Bearer web key");
    if what == "search" {
        let hit = json!({ "title": "找到了", "url": "https://good.example/", "summary": body["query"], "date": null });
        return Json(json!({ "results": [hit] })).into_response();
    }
    match body["url"].as_str().unwrap().starts_with("https://good.example/") {
        true => Json(json!({ "title": "好网页", "content": "正文" })).into_response(),
        false => (StatusCode::NOT_FOUND, Json(json!({ "error": { "message": "抓不到" } }))).into_response(),
    }
}

/// 转写服务：说收到了什么。
async fn voice_service(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    assert_eq!(headers["authorization"], "Bearer voice key");
    let data = body["input"]["messages"][0]["content"][0]["input_audio"]["data"].as_str().unwrap();
    if data.ends_with(",QkFE") {
        return (StatusCode::BAD_REQUEST, Json(json!({ "message": "bad audio" }))).into_response();
    }
    let text = format!(" {} {} {}字节\n", body["model"], body["parameters"], data.len());
    Json(json!({ "output": { "text": text } })).into_response()
}

fn respond(n: usize, answer: Answer) -> Response {
    let (input, blocks, stop) = match answer {
        Answer::Fail(status) => {
            return (StatusCode::from_u16(status).unwrap(), "the model is unhappy").into_response();
        }
        Answer::Say(said) => (10, vec![text(said)], Some("end_turn")),
        Answer::SayAt(input, said) => (input, vec![text(said)], Some("end_turn")),
        Answer::Stall(said) => (10, vec![text(said)], None),
        Answer::Call(calls) => (
            10,
            calls.into_iter().enumerate().map(|(i, (name, args))| call(n, i, name, args)).collect(),
            Some("tool_use"),
        ),
        Answer::Cut(name, args) => (10, vec![call(n, 0, name, args)], Some("max_tokens")),
    };
    let signature = json!({ "type": "signature_delta", "signature": format!("signed_{n}") });
    let thinking = (json!({ "type": "thinking", "thinking": "", "signature": "" }), signature);

    let mut events = vec![json!({ "type": "message_start", "message": { "usage": { "input_tokens": input } } })];
    for (index, (block, delta)) in std::iter::once(thinking).chain(blocks).enumerate() {
        events.push(json!({ "type": "content_block_start", "index": index, "content_block": block }));
        events.push(json!({ "type": "content_block_delta", "index": index, "delta": delta }));
    }
    if let Some(reason) = stop {
        let delta = json!({ "stop_reason": reason });
        events.push(json!({ "type": "message_delta", "delta": delta, "usage": { "output_tokens": 5 } }));
        events.push(json!({ "type": "message_stop" }));
    }
    let sent = stream::iter(events).map(|e| Ok::<_, std::convert::Infallible>(format!("event: x\ndata: {e}\n\n")));
    let body = match stop {
        Some(_) => Body::from_stream(sent),
        None => Body::from_stream(sent.chain(stream::pending())),
    };
    ([("content-type", "text/event-stream")], body).into_response()
}

fn text(said: &str) -> (Value, Value) {
    (json!({ "type": "text", "text": "" }), json!({ "type": "text_delta", "text": said }))
}

fn call(n: usize, i: usize, name: &str, args: Value) -> (Value, Value) {
    let block = json!({ "type": "tool_use", "id": format!("call_{n}_{i}"), "name": name, "input": {} });
    (block, json!({ "type": "input_json_delta", "partial_json": args.to_string() }))
}
