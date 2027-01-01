//! 和 MCP server 说话：连着的留着接着用，列工具，调用，把答复收成有界的样子。
//!
//! 服务端（连 HTTP 的）和客户端（连本地进程的）共用，各自只提供怎么连。

use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use muliao_protocol::{Bytes, Effect, Failure, McpPart, McpSaid, McpTool, Secrets, Sha256};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ContentBlock, Implementation,
    ResourceContents,
};
use rmcp::serve_client;
use rmcp::service::{ClientInitializeError, RoleClient, RunningService, RunningServiceCancellationToken, ServiceError};
use rmcp::transport::IntoTransport;
use serde_json::{Map, Value};
use tokio::time::timeout;

/// 连上、列完工具最多等多久。
const PATIENCE: Duration = Duration::from_secs(30);
/// 这么久没人用就断开。
const IDLE: Duration = Duration::from_secs(30 * 60);
/// 全部工具的名字、说明和参数合起来最多多少字节：每次请求模型都要带着。
const MAX_TOOLS: usize = 1 << 20;
/// 最多多少个工具。
const MAX_COUNT: usize = 1000;
/// 一次答复最多几段：再短的段，编码后也要占地方。
const MAX_PARTS: usize = 200;
/// 一次答复里的文字、图片最多多少字节。
const MAX_TEXT: usize = 100_000;
const MAX_IMAGES: usize = 2 << 20;
/// 图片的类型最长多少，更长的不是类型。
const MAX_MEDIA: usize = 100;

/// 一个连着的 server。
pub struct Session {
    service: RunningService<RoleClient, ClientConfig>,
    /// 随连接一起放掉的，比如进程
    _keep: Box<dyn Any + Send + Sync>,
}

impl Session {
    /// 连上并打过招呼。传输出的错原样给出，怎么说由建它的那边定。
    pub async fn open<T, E, A>(transport: T, keep: impl Any + Send + Sync) -> Result<Self, Box<dyn Error + Send + Sync>>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: Error + Send + Sync + 'static,
    {
        let me = Implementation::new("muliao", env!("CARGO_PKG_VERSION"));
        let hello = serve_client(ClientConfig::new(ClientCapabilities::default(), me), transport);
        match timeout(PATIENCE, hello).await {
            Ok(Ok(service)) => Ok(Self { service, _keep: Box::new(keep) }),
            Ok(Err(ClientInitializeError::TransportError { error, .. })) => Err(error.error),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(format!("{} 秒没有回应", PATIENCE.as_secs()).into()),
        }
    }

    /// 从外面断开它，在等的调用随之失败。
    pub fn closer(&self) -> RunningServiceCancellationToken {
        self.service.cancellation_token()
    }
}

/// 连着的各个 server，按「怎么连」区分。
#[derive(Clone, Default)]
pub struct Pool(Arc<Mutex<HashMap<Sha256, Open>>>);

struct Open {
    session: Arc<Session>,
    used: Instant,
}

impl Pool {
    /// 要在 tokio 里调用：有个任务定时断开没人用的。
    pub fn new() -> Self {
        let pool = Self::default();
        let weak = Arc::downgrade(&pool.0);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Some(pool) = weak.upgrade().map(Pool) else { return };
                pool.open().retain(|_, o| Arc::strong_count(&o.session) > 1 || o.used.elapsed() < IDLE);
            }
        });
        pool
    }

    fn open(&self) -> MutexGuard<'_, HashMap<Sha256, Open>> {
        self.0.lock().expect("no code panics while holding the sessions")
    }

    /// 全部断开。在用的等用完。
    pub fn clear(&self) {
        self.open().clear();
    }

    /// 它有哪些工具。留着的连接坏了就重连一次。
    pub async fn list<F>(
        &self,
        key: Sha256,
        secrets: &Secrets,
        connect: impl Fn() -> F,
    ) -> Result<Vec<McpTool>, Failure>
    where
        F: Future<Output = Result<Session, String>>,
    {
        let nothing = |why: String| Failure { effect: Effect::Nothing, message: secrets.mask(&why) };
        loop {
            let (session, reused) = self.session(key, &connect).await.map_err(nothing)?;
            let mut using = Using { pool: self, key, session: &session, good: false };
            let listed = timeout(PATIENCE, session.service.list_all_tools()).await;
            let why = match listed {
                Ok(Ok(tools)) => {
                    using.good = true;
                    return tools_of(tools, secrets).map_err(nothing);
                }
                Ok(Err(e)) => chain(&e),
                Err(_) => format!("{} 秒没有列出工具", PATIENCE.as_secs()),
            };
            if !reused {
                return Err(nothing(why));
            }
        }
    }

    /// 调用一个工具，只发一次。`effect` 说明没成时有没有可能已经做了。
    pub async fn call<F>(
        &self,
        key: Sha256,
        secrets: &Secrets,
        connect: impl Fn() -> F,
        tool: String,
        arguments: Map<String, Value>,
        patience: Duration,
    ) -> Result<McpSaid, Failure>
    where
        F: Future<Output = Result<Session, String>>,
    {
        let failed = |effect, why: String| Failure { effect, message: secrets.mask(&why) };
        let (session, _) = self.session(key, &connect).await.map_err(|why| failed(Effect::Nothing, why))?;
        let mut using = Using { pool: self, key, session: &session, good: false };
        let params = CallToolRequestParams::new(tool).with_arguments(arguments);
        let why = match timeout(patience, session.service.call_tool(params)).await {
            Ok(Ok(result)) => {
                using.good = true;
                return Ok(said(result, secrets));
            }
            // server 自己说的，连接还好着
            Ok(Err(ServiceError::McpError(e))) => {
                using.good = true;
                let text = ContentBlock::text(chain(&e));
                return Ok(said(CallToolResult::error(vec![text]), secrets));
            }
            Ok(Err(e)) => chain(&e),
            Err(_) => format!("{} 秒没有做完，不再等它", patience.as_secs()),
        };
        Err(failed(Effect::Unknown, why))
    }

    /// 连着的，或者新连一个；是不是原来就连着。
    async fn session<F>(&self, key: Sha256, connect: impl Fn() -> F) -> Result<(Arc<Session>, bool), String>
    where
        F: Future<Output = Result<Session, String>>,
    {
        if let Some(open) = self.open().get_mut(&key).filter(|o| !o.session.service.is_closed()) {
            open.used = Instant::now();
            return Ok((open.session.clone(), true));
        }
        let session = Arc::new(connect().await?);
        self.open().insert(key, Open { session: session.clone(), used: Instant::now() });
        Ok((session, false))
    }
}

/// 正在用一个连接。没好好用完的（出错、到时、中途不要了），它可能还卡在那里，不再留着；别的调用还在用就等它们用完。
struct Using<'a> {
    pool: &'a Pool,
    key: Sha256,
    session: &'a Arc<Session>,
    good: bool,
}

impl Drop for Using<'_> {
    fn drop(&mut self) {
        let mut open = self.pool.open();
        // 期间换了新的就不动新的
        if !self.good && open.get(&self.key).is_some_and(|o| Arc::ptr_eq(&o.session, self.session)) {
            open.remove(&self.key);
        }
    }
}

/// 错误连同它的原因。
pub fn chain(e: &(dyn Error + 'static)) -> String {
    let mut all: Vec<String> = Vec::new();
    for e in std::iter::successors(Some(e), |&e| e.source()) {
        let text = e.to_string();
        // 有的已经把原因写在自己的话里
        if !all.iter().any(|said| said.contains(&text)) {
            all.push(text);
        }
    }
    all.join("：")
}

fn tools_of(tools: Vec<rmcp::model::Tool>, secrets: &Secrets) -> Result<Vec<McpTool>, String> {
    if tools.len() > MAX_COUNT {
        return Err(format!("工具太多了（{} 个，最多 {MAX_COUNT}）", tools.len()));
    }
    let tool = |t: rmcp::model::Tool| {
        let parameters = secrets.mask(&Value::Object((*t.input_schema).clone()).to_string());
        Ok(McpTool {
            name: secrets.mask(&t.name),
            description: secrets.mask(t.description.as_deref().unwrap_or_default()),
            // 去掉里面的 secret 之后可能就不成样子了
            parameters: serde_json::from_str(&parameters).map_err(|_| format!("{} 的参数说明读不了", t.name))?,
        })
    };
    let tools = tools.into_iter().map(tool).collect::<Result<Vec<_>, String>>()?;
    let size: usize = tools.iter().map(|t| t.name.len() + t.description.len() + t.parameters.to_string().len()).sum();
    if size > MAX_TOOLS {
        Err(format!("工具的名字和说明太长了（{size} 字节，最多 {MAX_TOOLS}）"))
    } else {
        Ok(tools)
    }
}

/// 展示不了的换成一句说明，太长的截短，太多的合成一句。
fn said(result: CallToolResult, secrets: &Secrets) -> McpSaid {
    let text = |text: String| McpPart::Text { text };
    let (is_empty, more) = (result.content.is_empty(), result.content.len().saturating_sub(MAX_PARTS));
    let mut parts: Vec<McpPart> = result
        .content
        .into_iter()
        .take(MAX_PARTS)
        .map(|block| match block {
            ContentBlock::Text(t) => text(t.text),
            ContentBlock::Image(i) => image(&i.data, i.mime_type),
            ContentBlock::Audio(a) => text(format!("[音频（{}），看不了]", a.mime_type)),
            ContentBlock::Resource(r) => match r.resource {
                ResourceContents::TextResourceContents { text: content, .. } => text(content),
                ResourceContents::BlobResourceContents { uri, mime_type, .. } => {
                    text(format!("[二进制资源 {uri}（{}）]", mime_type.as_deref().unwrap_or("类型不明")))
                }
                _ => text("[不认识的资源]".into()),
            },
            ContentBlock::ResourceLink(link) => text(format!("[资源链接 {}：{}]", link.name, link.uri)),
            _ => text("[不认识的内容]".into()),
        })
        .collect();
    parts.extend(result.structured_content.filter(|_| is_empty).map(|v| text(v.to_string())));

    let (mut room, mut images) = (MAX_TEXT, MAX_IMAGES);
    for part in &mut parts {
        match part {
            McpPart::Text { text } => {
                *text = secrets.mask(text);
                if text.len() > room {
                    let cut = text.floor_char_boundary(room);
                    *text = format!("{}\n[后面还有 {} 字节，太长了没有给出]", &text[..cut], text.len() - cut);
                }
                room = room.saturating_sub(text.len());
            }
            McpPart::Image { media, .. } if media.len() > MAX_MEDIA => {
                *part = text("[图片的类型不对，没有给出]".into())
            }
            McpPart::Image { media, data: Bytes(data) } => match images.checked_sub(data.len()) {
                Some(left) => images = left,
                None => *part = text(format!("[图片（{media}，{} 字节）太大了没有给出]", data.len())),
            },
        }
    }
    parts.extend((more > 0).then(|| text(format!("[后面还有 {more} 段，太多了没有给出]"))));
    McpSaid { parts, is_error: result.is_error.unwrap_or(false) }
}

fn image(data: &str, media: String) -> McpPart {
    match BASE64_STANDARD.decode(data) {
        Ok(data) => McpPart::Image { media, data: Bytes(data) },
        Err(_) => McpPart::Text { text: format!("[图片（{media}）读不出来]") },
    }
}

// ---- 配置里引用 secret ----

const OPEN: &str = "${vault:";

/// 一段配置拆开：原文和引用的名字交替。写得不对就说为什么。
fn split(text: &str) -> Result<Vec<(&str, Option<&str>)>, String> {
    let (mut rest, mut parts) = (text, Vec::new());
    while let Some((before, after)) = rest.split_once(OPEN) {
        let Some((name, after)) = after.split_once('}') else { return Err(format!("{OPEN} 后面没有 }}")) };
        parts.push((before, Some(name)));
        rest = after;
    }
    parts.push((rest, None));
    Ok(parts)
}

/// 这些配置里用到了哪些 secret，写作 `${vault:名字}`。
pub fn secrets_in<'a>(texts: impl IntoIterator<Item = &'a str>) -> Result<BTreeSet<String>, String> {
    let mut all = BTreeSet::new();
    for text in texts {
        all.extend(split(text)?.into_iter().filter_map(|(_, name)| name).map(String::from));
    }
    Ok(all)
}

/// 把引用换成值。
pub fn fill(text: &str, secrets: &Secrets) -> Result<String, String> {
    let value = |(before, name): (&str, Option<&str>)| match name {
        None => Ok(before.to_string()),
        Some(name) => match secrets.0.get(name) {
            Some(value) => Ok(format!("{before}{value}")),
            None => Err(format!("没有给出 secret {name}")),
        },
    };
    split(text)?.into_iter().map(value).collect()
}

#[cfg(test)]
mod tests {
    use muliao_protocol::MAX_MESSAGE;

    use super::*;

    fn size(value: &McpSaid) -> usize {
        serde_json::to_string(value).unwrap().len()
    }

    #[test]
    fn many_small_parts_become_one_note() {
        let many = |block: ContentBlock| said(CallToolResult::success(vec![block; 300_000]), &Secrets::default());
        let empty = many(ContentBlock::text(""));
        assert_eq!(empty.parts.len(), MAX_PARTS + 1);
        let Some(McpPart::Text { text }) = empty.parts.last() else { panic!("a note comes last") };
        assert!(text.contains("299800 段"), "{text}");
        // 最占地方的：都要转义
        for block in [ContentBlock::text("\u{1}".repeat(1000)), ContentBlock::image("AAAA", "x".repeat(1000))] {
            assert!(size(&many(block)) < MAX_MESSAGE / 4);
        }
        let few = said(CallToolResult::success(vec![ContentBlock::text("好")]), &Secrets::default());
        assert_eq!(few.parts, [McpPart::Text { text: "好".into() }]);
    }

    #[test]
    fn a_list_is_bounded_by_names_and_number_too() {
        let tools = |count: usize, name: usize| {
            let tool = |_| rmcp::model::Tool::new("a".repeat(name), "", Map::new());
            tools_of((0..count).map(tool).collect(), &Secrets::default())
        };
        assert_eq!(tools(MAX_COUNT, 10).unwrap().len(), MAX_COUNT);
        assert!(tools(MAX_COUNT + 1, 10).unwrap_err().contains("太多"));
        assert!(tools(2, MAX_TOOLS).unwrap_err().contains("太长"));
    }
}
