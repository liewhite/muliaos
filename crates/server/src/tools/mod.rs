//! 工具：agent 能调用什么，怎么做。
//!
//! 一次调用分两步。**准备**读文件、核对参数，没有副作用，随时可以重来；**动手**（[`Action`]）是唯一有副作用的一步，
//! 提交给执行领域的同一个事务里，会话存下 [`Running`]。所以服务端在任何时候重启，都能接着等原来那次的结局，
//! 不会再做一遍。各个工具由它所属的领域定义。

mod ask;

use std::borrow::Cow;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use muliao_protocol::{
    CallId, Effect, Failure, McpCall, McpPart, McpSaid, Output as Collected, Primitive, Shell, ShellDone, ShellEnd,
    WriteFiles,
};
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agents::access::Item;
use crate::agents::{AgentId, Workspace};
use crate::db::After;
use crate::execution::{self, Call, Execution, Notice, Request, Settled, SubmitError, WhyNot, WhyUnknown};
use crate::files::{self, File, Files};
use crate::refused::Refused;
use crate::sessions::SessionId;
use crate::text::expected;

pub use ask::{Answer, Ask, Card, CardReply, Choice, Question, Replaced};

/// 参数里带着保密的值，只有模型看得到。
pub const VAULT_SET: &str = "vault_set";

/// 一次调用的参数，给人看、给搜索用的：里面保密的值去掉。
pub fn shown_args(name: &str, args: String) -> String {
    if name != VAULT_SET {
        return args;
    }
    // 还没写完、读不懂的，整个不给看
    let mut args: Map<String, Value> = serde_json::from_str(&args).unwrap_or_default();
    // 只放行认得的：键名写错的里面也可能是值
    args.retain(|key, _| ["key", "description", "usage", "plain"].contains(&key.as_str()));
    args.insert("value".into(), "***".into());
    Value::Object(args).to_string()
}

/// 准备时用得到的。
#[derive(Clone)]
pub struct Context {
    /// 在哪个会话里调用的
    pub session: SessionId,
    pub agent: AgentId,
    pub workspace: Workspace,
    pub execution: Execution,
    pub files: Files,
    /// 上次准备时 [`Plan::Ask`] 了，这是等到的答复
    pub answer: Option<Answer>,
}

impl Context {
    /// 准备时要工作目录那边做的事，重来多少次都一样的。没做成就是拒绝。
    pub async fn repeat<P: Primitive + Clone>(&self, operation: P) -> Result<P::Done, Problem> {
        // 客户端或服务端中途重启过就再来，但它要是总在这件事上出错，不能没完没了
        let mut last = String::new();
        for _ in 0..ATTEMPTS {
            let request = self.workspace.request(operation.clone(), Default::default());
            return match self.execution.repeatable(request).await {
                Ok(Settled::Done(done)) => Ok(done),
                Ok(Settled::Failed(failure)) => Err(rejected(failure.message)),
                Ok(unsettled @ (Settled::NotExecuted(_) | Settled::Unknown(_))) => {
                    last = done(unsettled).err().map(|o| o.text).unwrap_or_default();
                    continue;
                }
                Err(SubmitError::NoSuchClient) => Err(rejected(NO_CLIENT)),
                Err(SubmitError::TooLarge(size)) => Err(rejected(format!("内容太大（编码后 {size} 字节）"))),
                Err(SubmitError::Internal(e)) => Err(Problem::Internal(e)),
            };
        }
        Err(rejected(format!("试了 {ATTEMPTS} 次都没做完，最后一次：{last}")))
    }
}

const ATTEMPTS: usize = 5;

/// 同一条回复里的几个调用怎么排。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// 可以和相邻的同类一起做
    Concurrent,
    /// 与其他调用保持先后
    InTurn,
}

/// 准备好之后怎么办。
pub enum Plan {
    /// 已经有答案
    Answer(String),
    /// 同上，不只是文字
    Done(Output),
    /// 要先等别人答复，等到了带着它再准备一遍
    Ask(Opening),
    /// 改平台自己的库，和存下结果在同一个事务里，所以恰好做一次
    Commit(Change),
    /// 要工作目录那边动手
    Act(Action),
    /// 命令交给工作目录那边就算完，结束时结果另投给会话
    Background(Background),
}

pub struct Background {
    pub request: Request<Shell>,
    /// 是什么，给人看的
    pub label: String,
    /// 每隔多少秒投一次检查
    pub heartbeat_seconds: Option<f64>,
}

/// 返回 [`Refused`] 就撤回它写下的，把原因告诉模型。
pub type Change = Box<dyn FnOnce(&Transaction) -> Result<(Output, After)> + Send>;

/// 问出去：和存下「在等」在同一个事务里。拒绝同 [`Change`]。
pub type Opening = Box<dyn FnOnce(&Transaction) -> Result<(Ask, After)> + Send>;

impl Plan {
    pub fn commit(change: impl FnOnce(&Transaction) -> Result<Output> + Send + 'static) -> Self {
        Self::commit_after(|tx| Ok((change(tx)?, After::default())))
    }

    /// 同 [`Self::commit`]，提交之后还要叫醒谁。
    pub fn commit_after(change: impl FnOnce(&Transaction) -> Result<(Output, After)> + Send + 'static) -> Self {
        Self::Commit(Box::new(change))
    }
}

impl Plan {
    /// 请用户处理。
    pub fn ask_user(card: Card) -> Self {
        Self::Ask(Box::new(|_| Ok((Ask::User { card }, After::default()))))
    }
}

#[derive(Debug)]
pub enum Problem {
    /// 参数不对、文件不存在等：告诉模型，由它改了再来
    Rejected(String),
    /// 用户没同意：告诉模型，不要绕过去
    Declined(String),
    /// 平台自己出了错：运行失败，让用户看见
    Internal(anyhow::Error),
}

pub fn rejected(why: impl Into<String>) -> Problem {
    Problem::Rejected(why.into())
}

impl Problem {
    /// 拒绝的话，说明在做什么。
    pub fn during(self, doing: impl std::fmt::Display) -> Self {
        match self {
            Self::Rejected(why) => Self::Rejected(format!("{doing}：{why}")),
            Self::Declined(why) => Self::Declined(format!("{doing}：{why}")),
            Self::Internal(e) => Self::Internal(e),
        }
    }
}

impl From<anyhow::Error> for Problem {
    fn from(e: anyhow::Error) -> Self {
        e.downcast().map_or_else(Self::Internal, |Refused(why)| Self::Rejected(why))
    }
}

type Prepared = Pin<Box<dyn Future<Output = Result<Plan, Problem>> + Send>>;

type Prepare = Box<dyn Fn(&str, Context) -> Prepared + Send + Sync>;

pub struct Tool {
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    /// 参数的 JSON Schema，由参数类型生成
    pub parameters: Value,
    pub order: Order,
    /// 管理类的，要专门给
    pub admin: bool,
    prepare: Prepare,
}

impl Tool {
    pub fn new<A, F>(
        name: &'static str,
        description: &'static str,
        order: Order,
        prepare: impl Fn(A, Context) -> F + Send + Sync + 'static,
    ) -> Self
    where
        A: DeserializeOwned + JsonSchema,
        F: Future<Output = Result<Plan, Problem>> + Send + 'static,
    {
        let prepare = move |args: &str, context| -> Prepared {
            match parse::<A>(args) {
                Ok(args) => Box::pin(prepare(args, context)),
                Err(why) => Box::pin(async { Err(Problem::Rejected(why)) }),
            }
        };
        let (name, description) = (name.into(), description.into());
        Self { name, description, parameters: schema::<A>(), order, admin: false, prepare: Box::new(prepare) }
    }

    /// 别人定义的工具，参数照它的说明原样转交。
    pub fn foreign<F>(
        name: String,
        description: String,
        parameters: Value,
        order: Order,
        prepare: impl Fn(Map<String, Value>, Context) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<Plan, Problem>> + Send + 'static,
    {
        let prepare = move |args: &str, context| -> Prepared {
            match serde_json::from_str(args) {
                Ok(args) => Box::pin(prepare(args, context)),
                Err(_) => Box::pin(async { Err(rejected(NOT_JSON)) }),
            }
        };
        let (name, description) = (name.into(), description.into());
        Self { name, description, parameters, order, admin: false, prepare: Box::new(prepare) }
    }

    pub fn admin(self) -> Self {
        Self { admin: true, ..self }
    }

    pub fn item(&self) -> Item<'_> {
        Item::Tool { name: &self.name, admin: self.admin }
    }

    /// 准备一次调用。没有副作用，可以重来。
    pub async fn prepare(&self, args: &str, context: Context) -> Result<Plan, Problem> {
        (self.prepare)(args, context).await
    }
}

fn schema<A: JsonSchema>() -> Value {
    let settings = schemars::generate::SchemaSettings::draft2020_12().with(|s| s.inline_subschemas = true);
    let mut schema = settings.into_generator().into_root_schema_for::<A>().to_value();
    if let Some(fields) = schema.as_object_mut() {
        fields.retain(|key, _| key != "$schema" && key != "title");
    }
    schema
}

const NOT_JSON: &str = "参数不是一个合法的 JSON 对象，改好了再调用。";

/// 解参数。说明哪个字段、应该是什么，但不回显值：里面可能有密钥。
fn parse<A: DeserializeOwned>(args: &str) -> Result<A, String> {
    let mut json = serde_json::Deserializer::from_str(args);
    let args = serde_path_to_error::deserialize(&mut json).map_err(|e| {
        let (field, why) = (e.path().to_string(), e.inner());
        if !why.is_data() {
            return NOT_JSON.to_string();
        }
        let why = why.to_string();
        let why = expected(&why).map(|what| format!("应当是 {what}")).unwrap_or(why);
        format!("参数不对，字段 {field}：{why}")
    })?;
    json.end().map_err(|_| NOT_JSON.to_string())?;
    Ok(args)
}

// ---- 动手 ----

/// 有副作用的那一步，还没做。
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Shell(Request<Shell>),
    Write {
        request: Request<WriteFiles>,
        /// 写成之后告诉模型什么
        done: String,
    },
    /// 调用客户端那边的 MCP server
    Mcp(Box<Request<McpCall>>),
    /// 由服务端自己做
    Once(Once),
}

/// 已经交给执行领域的那一步。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Running {
    Shell {
        call: CallId,
    },
    Write {
        call: CallId,
        done: String,
    },
    Mcp {
        call: CallId,
    },
    /// 服务端自己在做的。库里只记得动过手：读回来的没有 `work`，服务端重启过，做成没有不知道
    Once {
        #[serde(skip)]
        work: Once,
    },
}

type Work = Pin<Box<dyn Future<Output = Settled<McpSaid>> + Send>>;

/// 服务端自己做的一步，只做一次，存下「已经动手」之后才开始。丢掉就不做了。
#[derive(Clone, Default)]
pub struct Once(Arc<Mutex<Option<Work>>>);

impl Once {
    pub fn new(work: impl Future<Output = Settled<McpSaid>> + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::pin(work)))))
    }

    async fn run(&self) -> Settled<McpSaid> {
        let work = self.0.lock().expect("no code panics while holding the work").take();
        match work {
            Some(work) => work.await,
            None => Settled::Unknown(WhyUnknown::ServerRestarted),
        }
    }
}

impl std::fmt::Debug for Once {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Once")
    }
}

impl PartialEq for Once {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Once {}

pub enum Submitted {
    /// 存下 [`Running`]；提交事务之后送出通知
    Running(Running, Notice),
    /// 收不下，肯定没执行，就拿这个当结果
    Refused(Output),
}

/// 一次调用怎么结束的。存库，改写法时要加一步迁移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// 做完了
    Done,
    /// 工具说不行：参数不对、没有权限、做不成
    Refused,
    /// 没做完就被打断：停止、重启、客户端中途退出、回复没写完
    Interrupted,
    /// 用户没同意
    Declined,
}

impl Ending {
    /// 对模型来说是不是出错。
    pub fn is_error(self) -> bool {
        match self {
            Self::Done => false,
            Self::Refused | Self::Interrupted | Self::Declined => true,
        }
    }
}

/// 给模型的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub text: String,
    pub ending: Ending,
    /// 模型和用户都看的图片
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<File>,
    /// 发给用户的文件，模型只看得到文字里说的
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<File>,
}

impl Output {
    pub fn ok(text: impl Into<String>) -> Self {
        Self::ended(Ending::Done, text)
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::ended(Ending::Refused, text)
    }

    pub fn interrupted(text: impl Into<String>) -> Self {
        Self::ended(Ending::Interrupted, text)
    }

    pub fn ended(ending: Ending, text: impl Into<String>) -> Self {
        Self { text: text.into(), ending, pictures: vec![], shared: vec![] }
    }
}

impl Action {
    /// 在存下 [`Running`] 的那个事务里提交。
    pub fn submit(self, execution: &Execution, tx: &Transaction) -> Result<Submitted> {
        fn submit<P: Primitive>(
            execution: &Execution,
            tx: &Transaction,
            request: Request<P>,
            running: impl FnOnce(CallId) -> Running,
        ) -> Result<Submitted> {
            let call = Call::new();
            match execution.submit(tx, call, request) {
                Ok(notice) => Ok(Submitted::Running(running(call.id()), notice)),
                Err(SubmitError::TooLarge(size)) => Ok(Submitted::Refused(Output::error(format!(
                    "[没有执行：内容太大（编码后 {size} 字节），分几次做。]"
                )))),
                Err(SubmitError::NoSuchClient) => {
                    Ok(Submitted::Refused(Output::error(format!("[没有执行：{NO_CLIENT}]"))))
                }
                Err(SubmitError::Internal(e)) => Err(e),
            }
        }
        match self {
            Self::Shell(request) => submit(execution, tx, request, |call| Running::Shell { call }),
            Self::Write { request, done } => submit(execution, tx, request, |call| Running::Write { call, done }),
            Self::Mcp(request) => submit(execution, tx, *request, |call| Running::Mcp { call }),
            Self::Once(work) => Ok(Submitted::Running(Running::Once { work }, execution.nothing_to_tell())),
        }
    }
}

impl Running {
    /// 等它的结果。存好之后 [`Self::release`]。
    pub async fn wait(&self, execution: &Execution, files: &Files) -> Result<Output> {
        Ok(match self {
            Self::Shell { call } => shell_output(execution.wait(Call::<Shell>::restore(*call)).await?),
            Self::Write { call, done } => write_output(execution.wait(Call::<WriteFiles>::restore(*call)).await?, done),
            Self::Mcp { call } => {
                mcp_output(execution.wait(Call::<McpCall>::restore(*call)).await?).keep(files).await?
            }
            Self::Once { work } => mcp_output(work.run().await).keep(files).await?,
        })
    }

    /// 到现在为止的输出，只用于展示。
    pub fn recent_output(&self, execution: &Execution) -> Option<String> {
        execution.recent_output(self.call()?).filter(|text| !text.is_empty())
    }

    /// 在存下结果的那个事务里：执行领域可以忘掉它了。
    pub fn release(&self, tx: &Transaction) -> Result<()> {
        self.call().map_or(Ok(()), |call| execution::release(tx, call))
    }

    /// 不等了，结束它，就拿现在知道的当结果。提交事务之后送出通知。
    pub fn abandon(&self, execution: &Execution, tx: &Transaction) -> Result<(Output, Notice)> {
        let Some(call) = self.call() else {
            return Ok((
                mcp_output(Settled::Unknown(WhyUnknown::Abandoned)).drop_pictures(),
                execution.nothing_to_tell(),
            ));
        };
        let so_far = self.recent_output(execution);
        let (settled, notice) = execution.abandon(tx, call)?;
        let unsettled = matches!(settled, Settled::Unknown(WhyUnknown::Abandoned));
        let mut output = match self {
            Self::Shell { .. } => shell_output(settled.of::<Shell>()?),
            Self::Write { done, .. } => write_output(settled.of::<WriteFiles>()?, done),
            Self::Mcp { .. } | Self::Once { .. } => mcp_output(settled.of::<McpCall>()?).drop_pictures(),
        };
        if let Some(text) = so_far.filter(|_| unsettled) {
            output.text += &format!("\n最近的输出：\n{text}");
        }
        Ok((output, notice))
    }

    /// 在执行领域的编号；服务端自己做的没有。
    fn call(&self) -> Option<CallId> {
        match self {
            Self::Shell { call } | Self::Write { call, .. } | Self::Mcp { call } => Some(*call),
            Self::Once { .. } => None,
        }
    }
}

const NO_CLIENT: &str = "工作目录所在的客户端已经被移除";

/// 跑过了的命令怎么说给模型。
fn describe(ShellDone { end, output, errors }: &ShellDone) -> String {
    let end = match end {
        ShellEnd::Exited { code } => format!("exit_code: {code}"),
        ShellEnd::Signaled { signal } => format!("killed by signal {signal}"),
        ShellEnd::TimedOut => "killed after timeout".into(),
        ShellEnd::Canceled => "killed: canceled".into(),
    };
    let all: Vec<_> = [Some(output), errors.as_ref()].into_iter().flatten().map(printed).collect();
    format!("{end}\n{}", all.join("\n")).trim_end().to_string()
}

/// 收到的输出；太长的中间省略了。
pub fn printed(Collected { head, omitted, tail }: &Collected) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    match omitted {
        0 => text(&head.0),
        n => format!("{}\n[这里省略了 {n} 字节]\n{}", text(&head.0), text(&tail.0)),
    }
}

/// 一条命令的结局怎么说给模型。
pub fn shell_output(settled: Settled<ShellDone>) -> Output {
    let ran = |ran: ShellDone| {
        let ending = match ran.end {
            ShellEnd::Exited { .. } | ShellEnd::Signaled { .. } | ShellEnd::TimedOut => Ending::Done,
            ShellEnd::Canceled => Ending::Interrupted,
        };
        Output::ended(ending, describe(&ran))
    };
    done(settled).map_or_else(|not| not, ran)
}

fn write_output(settled: Settled<<WriteFiles as Primitive>::Done>, text: &str) -> Output {
    done(settled).map_or_else(|not| not, |()| Output::ok(text))
}

/// MCP 工具的答复：话已经写好，图片还没存。
struct McpOutput {
    output: Output,
    pictures: Vec<Vec<u8>>,
}

impl McpOutput {
    async fn keep(self, files: &Files) -> Result<Output> {
        let Self { mut output, pictures } = self;
        for (i, picture) in pictures.into_iter().enumerate() {
            output.pictures.push(files.put_bytes(&format!("图片 {}", i + 1), picture).await?);
        }
        Ok(output)
    }

    fn drop_pictures(self) -> Output {
        let Self { mut output, pictures } = self;
        if !pictures.is_empty() {
            output.text += "\n（停止时没有留下图片。）";
        }
        output
    }
}

fn mcp_output(settled: Settled<McpSaid>) -> McpOutput {
    let McpSaid { parts, is_error } = match done(settled) {
        Ok(said) => said,
        Err(output) => return McpOutput { output, pictures: vec![] },
    };
    let (mut lines, mut pictures) = (Vec::new(), Vec::new());
    for part in parts {
        lines.push(match part {
            McpPart::Text { text } => text,
            McpPart::Image { data, .. } if files::is_picture(&data.0) => {
                pictures.push(data.0);
                format!("[图片 {}，附在后面]", pictures.len())
            }
            McpPart::Image { media, data } => format!("[图片（{media}，{} 字节），这种格式看不了]", data.0.len()),
        });
    }
    let ending = if is_error { Ending::Refused } else { Ending::Done };
    McpOutput { output: Output::ended(ending, lines.join("\n")), pictures }
}

/// 做成了的结果；没做成的给出说法。
pub fn done<T>(settled: Settled<T>) -> Result<T, Output> {
    let (ending, why) = match settled {
        Settled::Done(value) => return Ok(value),
        Settled::Failed(Failure { effect, message }) => (
            Ending::Refused,
            match effect {
                Effect::Nothing => format!("没有做，什么都没改：{message}"),
                Effect::Wrote(files) => format!("只写好了 {}，其余没动：{message}", files.join("、")),
                Effect::Unknown => format!("已经动手但没做完，改了什么不知道，先核实：{message}"),
            },
        ),
        Settled::NotExecuted(why) => match why {
            WhyNot::Canceled => (Ending::Interrupted, "没有执行：开始之前就取消了。".into()),
            WhyNot::SecretDenied(why) => (Ending::Refused, format!("没有执行：{why}")),
            WhyNot::Unreadable(why) => {
                (Ending::Refused, format!("没有执行：存下的请求读不出来（{why}）。需要的话重新调用。"))
            }
        },
        Settled::Unknown(why) => {
            let why = match why {
                WhyUnknown::Interrupted => "执行它的客户端中途退出过",
                WhyUnknown::Lost => "执行它的客户端被重装或移除，或者平台的数据恢复过",
                WhyUnknown::Mismatched => "客户端报回来的不是它的结果",
                WhyUnknown::ServerRestarted => "平台中途重启过",
                WhyUnknown::Abandoned => "已经要求结束，没有等它的结果",
            };
            let why =
                format!("不知道做成了没有：{why}。没有重新执行；它可能已经生效，甚至还在跑，先核实再决定要不要重做。");
            (Ending::Interrupted, why)
        }
    };
    Err(Output::ended(ending, format!("[{why}]")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Args {
        /// 名字
        name: String,
        items: Vec<Item>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[allow(dead_code)]
    struct Item {
        count: Option<u32>,
    }

    #[test]
    fn bad_arguments_name_the_field_but_not_the_value() {
        let why = |args: &str| parse::<Args>(args).unwrap_err();
        let bad = why(r#"{"name":"a","items":[{"count":1},{"count":"hunter2, expected x"}]}"#);
        assert!(bad.contains("items[1].count") && bad.contains("u32") && !bad.contains("hunter2"), "{bad}");
        assert!(why(r#"{"items":[]}"#).contains("`name`"));
        assert!(why(r#"{"name":"a","items":[],"nope":1}"#).contains("`nope`"));
        assert!(why("{\"name\":").contains("JSON"));
        assert!(why(r#"{"name":"a","items":[]}{"name":"b","items":[]}"#).contains("一个"));
    }

    #[test]
    fn schemas_are_self_contained_and_described() {
        let schema = schema::<Args>();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["name"]["description"], "名字");
        assert_eq!(schema["additionalProperties"], false);
        assert!(!schema.to_string().contains("$ref"));
    }
}
