//! 会话：收消息，让 agent 干活，直到它说完。设计见 docs/rewrite.md「会话与 agent 循环」。
//!
//! 别处只用 [`Sessions`] 的方法；agent 是什么样由 [`Agents`] 提供。

mod driver;
mod prompt;
mod store;
mod timeline;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::db::{Db, Schema};
use crate::execution::Execution;
use crate::models::{ModelRef, Models, Part, Stop, Turn, Usage};
use crate::tools::{Output, Running, Tool, Workspace};

pub const SCHEMA: Schema = store::SCHEMA;

/// 配置文件的 `[sessions]`。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// 上下文超过多少 token 就压缩
    pub compact_above: u64,
    /// 告诉 agent 的时间用哪个时区，如 `Asia/Shanghai`；不给就用这台机器的
    pub timezone: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { compact_above: 700_000, timezone: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(Uuid);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for SessionId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

// ---- 端口 ----

/// 一个 agent 现在的样子。
#[derive(Debug, Clone)]
pub struct Profile {
    pub name: String,
    pub description: String,
    /// 不给就用全局默认的
    pub model: Option<ModelRef>,
    pub workspace: Workspace,
}

pub type ProfileOf = Pin<Box<dyn Future<Output = Result<Profile>> + Send>>;

/// agent 从哪里来。每次请求模型和执行工具之前都取一次，所以改动马上生效。
pub trait Agents: Send + Sync {
    /// 没有这个 agent 是错误。
    fn profile(&self, name: &str) -> ProfileOf;
}

// ---- 会话里有什么 ----

/// 收到的一条消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    pub source: Source,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// 用户亲手发的。压缩时原样保留
    User,
    /// 别的来源，写明给模型看的名字
    Other { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "error", rename_all = "snake_case")]
pub enum State {
    Idle,
    /// 有事在做：下一步由时间线决定，见 [`timeline::next`]
    Running,
    /// 出了错停下。重试或来了新消息就从停下的地方接着做
    Failed(String),
}

/// 时间线上的一条。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub id: i64,
    /// Unix 毫秒
    pub at: i64,
    pub body: Body,
    /// `body` 是回复时，里面每个工具调用到了哪一步，顺序相同
    pub calls: Vec<Progress>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    /// 这次运行的情况（时间等），平台写给模型的
    Context {
        text: String,
    },
    Mail(Mail),
    Reply(Reply),
    /// 压缩点：此后模型只看得到它和它后面的
    Summary {
        text: String,
        model: ModelRef,
        usage: Usage,
    },
    /// 平台告诉用户和模型的一件事
    Notice {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub turn: Turn,
    pub model: ModelRef,
    pub end: End,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum End {
    /// 模型那边结束的
    Model { stop: Stop, usage: Usage },
    /// 用户停掉的，用量不知道
    Halted,
}

/// 一个工具调用到了哪一步。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Progress {
    /// 什么副作用都还没有
    Waiting,
    Acting {
        running: Running,
    },
    Done {
        output: Output,
    },
}

impl Progress {
    fn is_open(&self) -> bool {
        match self {
            Self::Waiting | Self::Acting { .. } => true,
            Self::Done { .. } => false,
        }
    }
}

/// 一个会话的全部内容。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub agent: String,
    pub model: Option<ModelRef>,
    pub state: State,
    pub entries: Vec<Entry>,
    pub queued: Vec<Mail>,
}

/// 没落库、只用于展示的进展。
#[derive(Debug, Clone)]
pub struct Live {
    pub doing: Doing,
    /// 在等着重试，因为什么
    pub retrying: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Doing {
    /// 正在回复，`parts` 是说到了哪里
    Replying {
        model: ModelRef,
        parts: Vec<Part>,
    },
    Compacting,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("no such session")]
    NoSuchSession,
    #[error("only a failed session can be retried")]
    NotFailed,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

// ---- 会话领域 ----

#[derive(Clone)]
pub struct Sessions(Arc<Inner>);

struct Inner {
    db: Db,
    execution: Execution,
    models: Models,
    agents: Arc<dyn Agents>,
    tools: Vec<Tool>,
    compact_above: u64,
    timezone: jiff::tz::TimeZone,
    /// 驱动在哪里跑：写线程上也要能开
    runtime: tokio::runtime::Handle,
    drivers: Mutex<HashMap<SessionId, driver::Slot>>,
    live: Mutex<HashMap<SessionId, Live>>,
}

impl Sessions {
    /// 接着做上次没做完的。
    pub async fn start(
        db: Db,
        execution: Execution,
        models: Models,
        agents: Arc<dyn Agents>,
        tools: Vec<Tool>,
        settings: Settings,
    ) -> Result<Self> {
        let Settings { compact_above, timezone } = settings;
        let timezone = match timezone {
            Some(name) => jiff::tz::TimeZone::get(&name).context("sessions.timezone")?,
            None => jiff::tz::TimeZone::system(),
        };
        let unfinished = db.read(store::unfinished).await?;
        let me = Self(Arc::new(Inner {
            db,
            execution,
            models,
            agents,
            tools,
            compact_above,
            timezone,
            runtime: tokio::runtime::Handle::current(),
            drivers: Mutex::default(),
            live: Mutex::default(),
        }));
        unfinished.into_iter().for_each(|id| me.kick(id));
        Ok(me)
    }

    /// 新建。`model` 只用于这个会话，以后不变；不给就跟着 agent。
    pub async fn create(&self, agent: &str, model: Option<ModelRef>) -> Result<SessionId> {
        let profile = self.0.agents.profile(agent).await?;
        let id = SessionId(Uuid::new_v4());
        self.0.db.write(move |tx| store::create(tx, id, &profile.name, model.as_ref())).await?;
        Ok(id)
    }

    /// 发一条消息。正在运行就在下一次请求模型时一起交给它，否则开始运行。
    pub async fn send(&self, id: SessionId, mail: Mail) -> Result<(), SessionError> {
        self.change(id, move |tx| store::enqueue(tx, id, &mail).map(Ok)).await
    }

    /// 失败的会话从停下的地方接着做。
    pub async fn retry(&self, id: SessionId) -> Result<(), SessionError> {
        self.change(id, move |tx| match store::situation(tx, id)?.state {
            State::Failed(_) => store::set_state(tx, id, &State::Running).map(Ok),
            State::Idle | State::Running => Ok(Err(SessionError::NotFailed)),
        })
        .await
    }

    /// 停下，返回时已经停好。做到一半的都留下来；排着队的消息留在时间线里，不再处理。
    pub async fn stop(&self, id: SessionId) -> Result<(), SessionError> {
        if !self.0.db.read(move |tx| store::exists(tx, id)).await? {
            return Err(SessionError::NoSuchSession);
        }
        let (reply, stopped) = oneshot::channel();
        self.halt(id, reply);
        Ok(stopped.await.context("the session's driver is gone")??)
    }

    pub async fn snapshot(&self, id: SessionId) -> Result<Snapshot, SessionError> {
        let found =
            self.0.db.read(move |tx| if store::exists(tx, id)? { store::snapshot(tx, id).map(Some) } else { Ok(None) });
        found.await?.ok_or(SessionError::NoSuchSession)
    }

    /// 正在生成的回复等；没有就是 None。
    pub fn live(&self, id: SessionId) -> Option<Live> {
        self.lives().get(&id).cloned()
    }

    /// 改库，提交后一定叫醒驱动，即使调用方中途不等了。
    async fn change(
        &self,
        id: SessionId,
        work: impl FnOnce(&rusqlite::Transaction) -> Result<Result<(), SessionError>> + Send + 'static,
    ) -> Result<(), SessionError> {
        let me = self.clone();
        let work = move |tx: &rusqlite::Transaction| match store::exists(tx, id)? {
            true => work(tx),
            false => Ok(Err(SessionError::NoSuchSession)),
        };
        let committed = move |done: &Result<(), SessionError>| {
            if done.is_ok() {
                me.kick(id);
            }
        };
        self.0.db.write_then(work, committed).await?
    }

    fn lives(&self) -> MutexGuard<'_, HashMap<SessionId, Live>> {
        self.0.live.lock().expect("no code panics while holding the live state")
    }
}
