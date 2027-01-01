//! 工具：agent 能调用什么，怎么做。
//!
//! 一次调用分两步。**准备**读文件、核对参数，没有副作用，随时可以重来；**动手**（[`Action`]）是唯一有副作用的一步，
//! 提交给执行领域的同一个事务里，会话存下 [`Running`]。所以服务端在任何时候重启，都能接着等原来那次的结局，
//! 不会再做一遍。

mod files;
mod shell;
mod text;

use std::pin::Pin;

use anyhow::Result;
use muliao_protocol::{CallId, Effect, Failure, Primitive, Shell, ShellDone, WriteFiles};
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::execution::{self, Call, ClientId, Execution, Notice, Request, Settled, SubmitError, WhyNot, WhyUnknown};

/// 平台自带的工具。
pub fn builtin() -> Vec<Tool> {
    vec![shell::run_shell(), files::read_file(), files::write_file(), files::edit_file()]
}

/// 一个 agent 的工作目录在哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub client: ClientId,
    pub path: String,
}

impl Workspace {
    fn request<P>(&self, operation: P) -> Request<P> {
        Request { client: self.client, cwd: self.path.clone(), secrets: Default::default(), operation }
    }
}

/// 准备时用得到的。
#[derive(Clone)]
pub struct Context {
    pub workspace: Workspace,
    pub execution: Execution,
}

/// 同一条回复里的几个调用怎么排。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// 可以和相邻的同类一起做
    Concurrent,
    /// 与其他调用保持先后
    InTurn,
}

/// 准备好之后怎么办。
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// 已经有答案
    Answer(String),
    /// 还要动手
    Act(Action),
}

#[derive(Debug)]
pub enum Problem {
    /// 参数不对、文件不存在等：告诉模型，由它改了再来
    Rejected(String),
    /// 平台自己出了错：运行失败，让用户看见
    Internal(anyhow::Error),
}

type Prepared = Pin<Box<dyn Future<Output = Result<Plan, Problem>> + Send>>;

type Prepare = Box<dyn Fn(&str, Context) -> Prepared + Send + Sync>;

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// 参数的 JSON Schema，由参数类型生成
    pub parameters: Value,
    pub order: Order,
    prepare: Prepare,
}

impl Tool {
    fn new<A, F>(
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
        Self { name, description, parameters: schema::<A>(), order, prepare: Box::new(prepare) }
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
        // 「invalid type: 值, expected 什么」只留后半句
        let why = match why.rsplit_once(", expected ") {
            Some((head, expected)) if head.starts_with("invalid ") => format!("应当是 {expected}"),
            Some(_) | None => why,
        };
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
}

/// 已经交给执行领域的那一步。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Running {
    Shell { call: CallId },
    Write { call: CallId, done: String },
}

pub enum Submitted {
    /// 存下 [`Running`]；提交事务之后送出通知
    Running(Running, Notice),
    /// 收不下，肯定没执行，就拿这个当结果
    Refused(Output),
}

/// 给模型的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub text: String,
    pub is_error: bool,
}

impl Output {
    pub fn ok(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: false }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: true }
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
        }
    }
}

impl Running {
    /// 等它的结果。存好之后 [`Self::release`]。
    pub async fn wait(&self, execution: &Execution) -> Result<Output> {
        Ok(match self {
            Self::Shell { call } => shell_output(execution.wait(Call::<Shell>::restore(*call)).await?),
            Self::Write { call, done } => write_output(execution.wait(Call::<WriteFiles>::restore(*call)).await?, done),
        })
    }

    /// 在存下结果的那个事务里：执行领域可以忘掉它了。
    pub fn release(&self, tx: &Transaction) -> Result<()> {
        execution::release(tx, self.call())
    }

    /// 不等了，结束它，就拿现在知道的当结果。提交事务之后送出通知。
    pub fn abandon(&self, execution: &Execution, tx: &Transaction) -> Result<(Output, Notice)> {
        let so_far = execution.recent_output(self.call()).filter(|text| !text.is_empty());
        let (settled, notice) = execution.abandon(tx, self.call())?;
        let unsettled = matches!(settled, Settled::Unknown(WhyUnknown::Abandoned));
        let mut output = match self {
            Self::Shell { .. } => shell_output(settled.of::<Shell>()?),
            Self::Write { done, .. } => write_output(settled.of::<WriteFiles>()?, done),
        };
        if let Some(text) = so_far.filter(|_| unsettled) {
            output.text += &format!("\n最近的输出：\n{text}");
        }
        Ok((output, notice))
    }

    fn call(&self) -> CallId {
        match self {
            Self::Shell { call } | Self::Write { call, .. } => *call,
        }
    }
}

const NO_CLIENT: &str = "工作目录所在的客户端已经被移除";

fn shell_output(settled: Settled<ShellDone>) -> Output {
    done(settled).map_or_else(|not| not, |ran| Output::ok(shell::describe(&ran)))
}

fn write_output(settled: Settled<<WriteFiles as Primitive>::Done>, text: &str) -> Output {
    done(settled).map_or_else(|not| not, |()| Output::ok(text))
}

/// 做成了的结果；没做成的给出说法。
fn done<T>(settled: Settled<T>) -> Result<T, Output> {
    let why = match settled {
        Settled::Done(value) => return Ok(value),
        Settled::Failed(Failure { effect, message }) => match effect {
            Effect::Nothing => format!("没有做，什么都没改：{message}"),
            Effect::Wrote(files) => format!("只写好了 {}，其余没动：{message}", files.join("、")),
            Effect::Unknown => format!("已经动手但没做完，改了什么不知道，先核实：{message}"),
        },
        Settled::NotExecuted(why) => match why {
            WhyNot::Canceled => "没有执行：开始之前就取消了。".into(),
            WhyNot::SecretDenied(why) => format!("没有执行：{why}"),
            WhyNot::Unreadable(why) => format!("没有执行：存下的请求读不出来（{why}）。需要的话重新调用。"),
        },
        Settled::Unknown(why) => {
            let why = match why {
                WhyUnknown::Interrupted => "执行它的客户端中途退出过",
                WhyUnknown::Lost => "执行它的客户端被重装或移除，或者平台的数据恢复过",
                WhyUnknown::Mismatched => "客户端报回来的不是它的结果",
                WhyUnknown::Abandoned => "已经要求结束，没有等它的结果",
            };
            format!("不知道做成了没有：{why}。没有重新执行；它可能已经生效，甚至还在跑，先核实再决定要不要重做。")
        }
    };
    Err(Output::error(format!("[{why}]")))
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
        for tool in builtin() {
            assert_eq!(tool.parameters["type"], "object", "{}", tool.name);
        }
    }
}
