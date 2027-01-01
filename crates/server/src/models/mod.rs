//! 模型接入：向服务商请求一次，流式得到一条回复。不做 agent 循环，也不重试：[`ModelError`] 说明值不值得再试。
//!
//! 直接发 HTTP 而不用官方 SDK：要同时接两种协议和兼容它们的中转站，而且回复里不认识的块要原样存下、原样传回。

mod anthropic;
mod catalog;
mod openai;
mod sse;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use muliao_protocol::Sha256;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::time::timeout;

pub use catalog::Catalog;

use crate::files::Picture;

/// `<服务商>:<模型名>`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.provider, self.model)
    }
}

impl FromStr for ModelRef {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.split_once(':') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => Ok(Self { provider: p.into(), model: m.into() }),
            Some(_) | None => Err(format!("模型要写成 <服务商>:<模型名>，收到 {s}")),
        }
    }
}

impl TryFrom<String> for ModelRef {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        s.parse()
    }
}

impl From<ModelRef> for String {
    fn from(m: ModelRef) -> Self {
        m.to_string()
    }
}

// ---- 配置 ----

/// 配置文件的 `[models]`。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// 没指定模型的 agent 用哪个
    pub default: ModelRef,
    /// 经哪个代理出去，如 `http://127.0.0.1:7890`；不给就直连，不看环境变量
    pub proxy: Option<String>,
    /// 多久没有任何数据就算断了
    #[serde(default = "idle_seconds")]
    pub idle_seconds: u64,
    pub providers: BTreeMap<String, Provider>,
}

fn idle_seconds() -> u64 {
    180
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub protocol: Protocol,
    /// 不带末尾的 `/`。Anthropic 接 `/v1/messages`，OpenAI 接 `/responses`
    pub base_url: String,
    pub api_key: ApiKey,
    /// 同时最多几个请求，全部 agent 共享，超出的排队
    #[serde(default = "max_concurrency")]
    pub max_concurrency: usize,
    /// 一条回复最多多少 token；不给就用协议的默认
    pub max_output_tokens: Option<u32>,
}

fn max_concurrency() -> usize {
    4
}

#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct ApiKey(pub String);

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    Anthropic,
    OpenaiResponses,
}

// ---- 请求 ----

#[derive(Debug, Clone, Serialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// 参数的 JSON Schema
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub system: String,
    pub tools: Vec<ToolDef>,
    pub messages: Vec<Message>,
    /// 前缀相同的一组请求共用的标识（会话编号），OpenAI 据此找到同一份提示缓存
    pub cache_key: String,
}

#[derive(Debug, Clone)]
pub enum Message {
    User(Vec<UserPart>),
    Assistant(Turn),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserPart {
    Text(String),
    Picture(Arc<Vec<Picture>>),
    ToolResult { call: String, text: String, is_error: bool, pictures: Vec<Arc<Vec<Picture>>> },
}

/// 模型说过的一条，原样传回。收好的不以 [`Part::Opaque`] 结尾。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub parts: Vec<Part>,
    /// 里面的 [`Seal`] 在什么情形下有效；没有 `Seal` 的可以不给
    pub sealed: Option<Prefix>,
}

/// 产生一条回复时的模型、协议、固定说明和工具。思考和各项的编号只在原来的情形下有效，变过就不能再传回。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Prefix(Sha256);

impl Prefix {
    fn of(model: &ModelRef, protocol: Protocol, request: &Request) -> Self {
        let all = (model, protocol, &request.system, &request.tools);
        Self(Sha256::of(&serde_json::to_vec(&all).expect("strings and JSON always encode")))
    }
}

/// 去掉已经失效的 [`Seal`]：情形和现在不同的最后一条，连同它前面的全部。只能从头去掉一段，
/// 所以哪怕更早的恰好又对得上也不留。
fn without_stale_seals(messages: &[Message], now: Prefix) -> Vec<Message> {
    let stale = |m: &Message| match m {
        Message::User(_) => false,
        Message::Assistant(turn) => turn.sealed.is_some_and(|then| then != now),
    };
    let usable_from = messages.iter().rposition(stale).map_or(0, |i| i + 1);
    let strip = |(i, message): (usize, &Message)| match message {
        Message::Assistant(_) if i < usable_from => unsealed(message),
        Message::Assistant(_) | Message::User(_) => message.clone(),
    };
    messages.iter().enumerate().map(strip).collect()
}

/// 去掉它的全部 [`Seal`]：前面的内容要改时用。
pub fn unsealed(message: &Message) -> Message {
    match message {
        Message::Assistant(turn) => {
            let parts = turn.parts.iter().filter_map(Part::unsealed).collect();
            Message::Assistant(Turn { parts, sealed: None })
        }
        Message::User(_) => message.clone(),
    }
}

// ---- 回复 ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
        seal: Option<Seal>,
    },
    ToolCall(ToolCall),
    /// 平台不看、也不展示的块（思考），只为传回而留
    Opaque {
        seal: Seal,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// 模型写的参数原文，不保证是合法的 JSON
    pub args: String,
    pub seal: Option<Seal>,
}

impl Part {
    fn unsealed(&self) -> Option<Self> {
        match self {
            Self::Text { text, .. } => Some(Self::Text { text: text.clone(), seal: None }),
            Self::ToolCall(call) => Some(Self::ToolCall(ToolCall { seal: None, ..call.clone() })),
            Self::Opaque { .. } => None,
        }
    }
}

/// 协议给的、传回时要原样带上的数据。什么时候还有效见 [`Turn::sealed`]。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seal(Value);

// ---- 从旧系统搬来的 ----

impl Turn {
    /// 旧系统里说过的一条。思考只留下来看：固定说明和工具都换了，它不能再传回。
    pub fn imported(mut parts: Vec<Part>) -> Self {
        parts.retain(|part| !matches!(part, Part::Text { text, .. } if text.trim().is_empty()));
        let sealed = parts.iter().any(|part| matches!(part, Part::Opaque { .. }));
        Self { parts, sealed: sealed.then(|| Prefix(Sha256::of(b"imported"))) }
    }
}

impl Part {
    /// 旧系统存的一块思考，去掉只有服务商读得懂的部分；剩下的没有字就是 None。
    pub fn imported_thought(mut block: Value) -> Option<Self> {
        let fields = block.as_object_mut()?;
        for sealed in ["signature", "encrypted_content", "data"] {
            fields.remove(sealed);
        }
        let said = |value: &Value| match value {
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(all) => all.iter().any(|one| !text(one, "text").trim().is_empty()),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => false,
        };
        let readable = ["thinking", "summary", "content"].iter().any(|key| said(&block[*key]));
        readable.then_some(Self::Opaque { seal: Seal(block) })
    }
}

/// 照这个协议会发出去的请求，不发。
pub fn written(protocol: Protocol, model: &ModelRef, request: &Request) -> Value {
    let messages = without_stale_seals(&request.messages, Prefix::of(model, protocol, request));
    wire(protocol).body(&model.model, request, &messages, None)
}

/// 收好各段：去掉空的文字，和末尾后面没有内容的思考（想到一半被截断）。后者传回会被拒绝，而历史只往后加，
/// 留下它这个会话就再也请求不成了。
fn tidy(mut parts: Vec<Part>) -> Vec<Part> {
    parts.retain(|part| !matches!(part, Part::Text { text, .. } if text.is_empty()));
    while matches!(parts.last(), Some(Part::Opaque { .. })) {
        parts.pop();
    }
    parts
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub turn: Turn,
    pub stop: Stop,
    pub usage: Usage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "reason", rename_all = "snake_case")]
pub enum Stop {
    /// 说完了
    Finished,
    /// 要调工具。只有这时参数才是完整的，才能执行
    ToolUse,
    /// 没说完就停了（到了长度上限等）
    Cut(String),
}

/// `input` 含缓存读写的部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// 回复长出来的一步。`index` 是第几段。
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// 新的一段，或整段换成完整的
    Part { index: usize, part: Part },
    /// 正文或参数接上一截
    Grew { index: usize, text: String },
}

impl Update {
    /// 接到现有的各段上。
    pub fn apply(&self, parts: &mut Vec<Part>) {
        match self {
            Self::Part { index, part } if *index == parts.len() => parts.push(part.clone()),
            Self::Part { index, part } => parts[*index] = part.clone(),
            Self::Grew { index, text } => match &mut parts[*index] {
                Part::Text { text: whole, .. } | Part::ToolCall(ToolCall { args: whole, .. }) => whole.push_str(text),
                Part::Opaque { .. } => {}
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    /// 一时的：断网、限流、对方过载、流断了。值得稍后再试
    #[error("{message}")]
    Transient { message: String, retry_after: Option<Duration> },
    /// 再试也一样
    #[error("{0}")]
    Permanent(String),
}

impl ModelError {
    fn transient(message: impl Into<String>) -> Self {
        Self::Transient { message: message.into(), retry_after: None }
    }

    fn outside_protocol(why: impl fmt::Display) -> Self {
        Self::Permanent(format!("模型的回复流不合协议：{why}"))
    }
}

// ---- 协议 ----

/// 一种协议怎么写请求、怎么读流。纯逻辑，收发在 [`Models::request`]。
trait Wire: Send + Sync {
    fn url(&self, base: &str) -> String;
    /// 在哪里列出它的模型。
    fn models_url(&self, base: &str) -> String;
    fn headers(&self, key: &str) -> Vec<(&'static str, String)>;
    /// `messages` 是这次能传的消息，代替请求里的。
    fn body(&self, model: &str, request: &Request, messages: &[Message], max_output_tokens: Option<u32>) -> Value;
    fn reader(&self) -> Box<dyn Reader>;
}

trait Reader: Send {
    /// 读一条事件。
    fn read(&mut self, event: &Value) -> Result<Step, ModelError>;
    /// 读到 [`Step::Done`] 之后，收好的各段。
    fn into_parts(self: Box<Self>) -> Vec<Part>;
}

enum Step {
    Nothing,
    Update(Update),
    Done(Stop, Usage),
}

fn wire(protocol: Protocol) -> &'static dyn Wire {
    match protocol {
        Protocol::Anthropic => &anthropic::Anthropic,
        Protocol::OpenaiResponses => &openai::OpenAi,
    }
}

/// 取字段里的文字，没有就是空的。
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

// ---- 收发 ----

struct Endpoint {
    provider: Provider,
    permits: Semaphore,
    catalog: catalog::Cache,
}

#[derive(Clone)]
pub struct Models(Arc<Inner>);

struct Inner {
    default: ModelRef,
    idle: Duration,
    http: reqwest::Client,
    endpoints: HashMap<String, Endpoint>,
}

impl Models {
    pub fn new(settings: Settings) -> Result<Self> {
        let Settings { default, proxy, idle_seconds, providers } = settings;
        ensure!(providers.contains_key(&default.provider), "the default model {default} names an unknown provider");
        for (name, p) in &providers {
            ensure!(p.max_concurrency > 0, "provider {name}: max_concurrency must be at least 1");
            ensure!(
                p.base_url.starts_with("http://") || p.base_url.starts_with("https://"),
                "provider {name}: base_url must start with http:// or https://"
            );
        }
        let mut http = reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(30));
        if let Some(proxy) = proxy {
            http = http.proxy(reqwest::Proxy::all(&proxy).context("models.proxy")?);
        }
        let endpoint = |p: Provider| Endpoint {
            permits: Semaphore::new(p.max_concurrency),
            provider: p,
            catalog: catalog::Cache::default(),
        };
        Ok(Self(Arc::new(Inner {
            default,
            idle: Duration::from_secs(idle_seconds),
            http: http.build()?,
            endpoints: providers.into_iter().map(|(name, p)| (name, endpoint(p))).collect(),
        })))
    }

    /// 照 [`Settings::proxy`] 出站的连接，别的领域要出站也用它。
    pub fn http(&self) -> &reqwest::Client {
        &self.0.http
    }

    pub fn default_model(&self) -> &ModelRef {
        &self.0.default
    }

    /// 请求一次。`on_update` 随流调用，应当很快。丢弃这个 future 就断开。
    pub async fn request(
        &self,
        model: &ModelRef,
        request: &Request,
        mut on_update: impl FnMut(Update) + Send,
    ) -> Result<Reply, ModelError> {
        let name = &model.provider;
        let Some(Endpoint { provider, permits, .. }) = self.0.endpoints.get(name) else {
            return Err(ModelError::Permanent(format!("没有配置服务商 {name}")));
        };
        let _permit = permits.acquire().await.expect("the semaphore is never closed");
        let wire = wire(provider.protocol);

        let now = Prefix::of(model, provider.protocol, request);
        let messages = without_stale_seals(&request.messages, now);
        let body = wire.body(&model.model, request, &messages, provider.max_output_tokens);
        let mut post = self.0.http.post(wire.url(provider.base_url.trim_end_matches('/'))).json(&body);
        for (header, value) in wire.headers(&provider.api_key.0) {
            post = post.header(header, value);
        }
        let silent = || ModelError::transient(format!("{name} 超过 {} 秒没有动静", self.0.idle.as_secs()));
        let broken =
            |e: reqwest::Error| ModelError::transient(format!("连接 {name} 出错：{:#}", anyhow::Error::new(e)));
        let response = timeout(self.0.idle, post.send()).await.map_err(|_| silent())?.map_err(broken)?;
        if !response.status().is_success() {
            return Err(rejected(name, response, self.0.idle).await);
        }

        let (mut stream, mut events, mut reader) = (response.bytes_stream(), sse::Decoder::default(), wire.reader());
        while let Some(chunk) = timeout(self.0.idle, stream.next()).await.map_err(|_| silent())? {
            for data in events.feed(&chunk.map_err(broken)?) {
                // 有的中转站照 Chat Completions 的习惯多发一条结束标记
                if data == "[DONE]" {
                    continue;
                }
                let event = serde_json::from_str(&data).map_err(ModelError::outside_protocol)?;
                match reader.read(&event)? {
                    Step::Nothing => {}
                    Step::Update(update) => on_update(update),
                    Step::Done(stop, usage) => {
                        let turn = Turn { parts: tidy(reader.into_parts()), sealed: Some(now) };
                        return Ok(Reply { turn, stop, usage });
                    }
                }
            }
        }
        Err(ModelError::transient(format!("{name} 的回复没收完就断了")))
    }
}

/// 对方回了错误状态。
async fn rejected(name: &str, response: reqwest::Response, idle: Duration) -> ModelError {
    let status = response.status();
    let retry_after = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok());
    let body = timeout(idle, response.text()).await.ok().and_then(Result::ok).unwrap_or_default();
    let message = format!("{name} 返回 {status}：{}", body.chars().take(2000).collect::<String>());
    if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
        ModelError::Transient { message, retry_after: retry_after.map(Duration::from_secs) }
    } else {
        ModelError::Permanent(message)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use futures_util::future::join_all;
    use futures_util::stream;
    use serde_json::json;

    use super::*;

    const SAID: &str = r#"data: {"type":"response.output_item.added","output_index":0,"item":{"type":"message","content":[]}}

data: {"type":"response.output_text.delta","output_index":0,"delta":"你"}

data: {"type":"response.output_text.delta","output_index":0,"delta":"好"}

data: {"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"m","content":[{"type":"output_text","text":"你好"}]}}

"#;
    const DONE: &str =
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3}}}\n\ndata: [DONE]\n\n";

    /// 按模型名决定怎么回答的 OpenAI Responses 服务。
    async fn fake(now: Arc<AtomicUsize>, headers: HeaderMap, axum::Json(body): axum::Json<Value>) -> Response {
        assert_eq!(headers["authorization"], "Bearer key");
        let sent = |text: String| Body::from(text);
        match text(&body, "model") {
            "says" => sent(format!("{SAID}{DONE}")).into_response(),
            "breaks" => sent(SAID.into()).into_response(),
            "hangs" => {
                Body::from_stream(stream::iter([Ok::<_, std::convert::Infallible>(SAID)]).chain(stream::pending()))
                    .into_response()
            }
            "busy" => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "7")], "slow down").into_response(),
            "refuses" => (StatusCode::UNAUTHORIZED, "who are you").into_response(),
            "counts" => {
                let others = now.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
                now.fetch_sub(1, Ordering::SeqCst);
                assert!(others < 2, "{others} others at once");
                sent(format!("{SAID}{DONE}")).into_response()
            }
            other => panic!("{other}"),
        }
    }

    async fn models() -> Models {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let now = Arc::<AtomicUsize>::default();
        let router = Router::new().route("/v1/responses", post(move |h, b| fake(now.clone(), h, b)));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let settings = json!({
            "default": "p:says",
            "idle_seconds": 1,
            "providers": { "p": {
                "protocol": "openai-responses", "base_url": format!("http://{address}/v1/"), "api_key": "key", "max_concurrency": 2,
            } },
        });
        Models::new(serde_json::from_value(settings).unwrap()).unwrap()
    }

    async fn ask(models: &Models, model: &str) -> (Result<Reply, ModelError>, Vec<Part>) {
        let request = Request { system: "s".into(), tools: vec![], messages: vec![], cache_key: "k".into() };
        let mut shown = Vec::new();
        let model = format!("p:{model}").parse().unwrap();
        (models.request(&model, &request, |update| update.apply(&mut shown)).await, shown)
    }

    #[test]
    fn seals_go_back_only_while_nothing_before_them_changed() {
        let empty = Request { system: "s".into(), tools: vec![], messages: vec![], cache_key: "k".into() };
        let prefix = |model: &str| Prefix::of(&model.parse().unwrap(), Protocol::Anthropic, &empty);
        let (old, now) = (prefix("a:m"), prefix("b:m"));
        assert_ne!(old, now, "another provider cannot read them");
        let said = |sealed| {
            let seal = Seal(json!("x"));
            let text = Part::Text { text: "t".into(), seal: Some(seal.clone()) };
            Message::Assistant(Turn { parts: vec![Part::Opaque { seal }, text], sealed })
        };
        let history = [said(Some(now)), said(Some(old)), said(None), said(Some(now))];
        let sent = without_stale_seals(&history, now);
        // 中间断过，之前的即使又对得上也不能传
        let sealed = |m: &Message| matches!(m, Message::Assistant(t) if t.parts.len() == 2);
        assert_eq!(sent.iter().map(sealed).collect::<Vec<_>>(), [false, false, true, true]);
        let bare = Turn { parts: vec![Part::Text { text: "t".into(), seal: None }], sealed: None };
        assert!(matches!(&sent[0], Message::Assistant(turn) if *turn == bare));
    }

    #[test]
    fn a_reply_cut_off_while_thinking_leaves_no_thinking_behind() {
        let thinking = || Part::Opaque { seal: Seal(json!({})) };
        let text = |t: &str| Part::Text { text: t.into(), seal: None };
        assert_eq!(tidy(vec![thinking(), text("")]), []);
        assert_eq!(tidy(vec![thinking(), text("a"), thinking()]), [thinking(), text("a")]);
    }

    #[tokio::test]
    async fn streams_a_reply_as_it_grows() {
        let (reply, shown) = ask(&models().await, "says").await;
        let reply = reply.unwrap();
        assert!(matches!(&reply.turn.parts[..], [Part::Text { text, seal: Some(_) }] if text == "你好"));
        assert_eq!(shown, reply.turn.parts);
        assert_eq!((reply.stop, reply.usage.input), (Stop::Finished, 3));
    }

    #[tokio::test]
    async fn tells_passing_trouble_from_real_trouble() {
        let models = models().await;
        for model in ["breaks", "hangs"] {
            let (reply, shown) = ask(&models, model).await;
            assert!(matches!(reply, Err(ModelError::Transient { retry_after: None, .. })), "{model}: {reply:?}");
            assert_eq!(shown.len(), 1);
        }
        let after = Some(Duration::from_secs(7));
        assert!(
            matches!(ask(&models, "busy").await.0, Err(ModelError::Transient { retry_after, .. }) if retry_after == after)
        );
        assert!(
            matches!(ask(&models, "refuses").await.0, Err(ModelError::Permanent(why)) if why.contains("who are you"))
        );
        let nowhere = "nobody:x".parse().unwrap();
        let request = Request { system: String::new(), tools: vec![], messages: vec![], cache_key: String::new() };
        assert!(matches!(models.request(&nowhere, &request, |_| ()).await, Err(ModelError::Permanent(_))));
    }

    #[tokio::test]
    async fn requests_queue_beyond_the_limit() {
        let models = models().await;
        for (reply, _) in join_all((0..6).map(|_| ask(&models, "counts"))).await {
            reply.unwrap();
        }
    }
}
