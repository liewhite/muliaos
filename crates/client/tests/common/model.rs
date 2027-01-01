//! 假的模型服务商：说 Anthropic Messages，照剧本回答。服务端重启时它还在。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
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
    _runtime: Runtime,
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
            .route("/v1/models", get(async || Json(json!({ "data": [{ "id": "model" }, { "id": "model-2" }] }))))
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let address = listener.local_addr().unwrap();
        runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { _runtime: runtime, address, requests }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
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
