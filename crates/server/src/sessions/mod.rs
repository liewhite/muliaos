//! 会话：收消息，让 agent 干活，直到它说完。设计见 docs/rewrite.md「会话与 agent 循环」。
//!
//! 别处用 [`Sessions`] 的方法；要和别的领域一起改库的，用这里在事务里做的函数。

pub mod activity;
mod driver;
pub mod import;
mod prompt;
mod search;
mod store;
mod timeline;
pub mod tools;
mod waits;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result, ensure};
use jiff::tz::TimeZone;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use store::Stored;
use tokio::sync::{Notify, broadcast, oneshot};
use tokio::task::AbortHandle;
use ts_rs::TS;
use uuid::Uuid;

use crate::agents::{self, AgentId};
use crate::db::{After, Db, Schema};
use crate::execution::Execution;
use crate::files::{File, Files};
use crate::mcp::Mcp;
use crate::models::{ModelRef, Models, Part, Stop, Turn, Usage};
use crate::refuse;
use crate::refused::Refused;
use crate::tools::{Answer, Ask, Card, CardReply, Output, Running, Tool};

pub use waits::{Thread, Wait, What};

pub use search::Found;

pub const SCHEMA: Schema = store::SCHEMA;

/// 配置文件的 `[sessions]`。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// 上下文超过多少 token 就压缩
    pub compact_above: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { compact_above: 700_000 }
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

// ---- 会话里有什么 ----

/// 收到的一条消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    pub source: Source,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<File>,
}

impl Mail {
    /// 用户发来的一句话。
    pub fn user(text: impl Into<String>) -> Self {
        Self { source: Source::User, text: text.into(), attachments: Vec::new() }
    }

    /// 别的来源，`label` 是给模型看的名字。
    pub fn other(origin: Origin, label: impl Into<String>, text: impl Into<String>) -> Self {
        Self { source: Source::Other { origin, label: label.into() }, text: text.into(), attachments: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// 用户亲手发的。压缩时原样保留
    User,
    /// 别的来源，写明给模型看的名字
    Other { origin: Origin, label: String },
}

/// 别的来源是哪一类：页面按它显示标签、把平台事件折起来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Trigger,
    Issue,
    /// 别的 agent 委派来的
    Agent,
    /// 后台任务结束了
    Job,
    /// 委派出去的 thread 回来了
    Thread,
    /// 约好的唤醒
    Wake,
    /// 定时检查后台任务或 thread
    Check,
    /// 服务端命令行
    Cli,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "error", rename_all = "snake_case")]
pub enum State {
    Idle,
    /// 有事在做：下一步由时间线决定，见 [`timeline::next`]
    Running,
    /// 手里的活没完，在等答复、后台命令、委派出去的 thread 或约好的时间
    Waiting,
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
    /// 在等答复
    Asking {
        ask: Ask,
    },
    /// 等到了，还没接着做；也还没有副作用
    Answered {
        answer: Answer,
    },
    Acting {
        running: Running,
    },
    Done {
        output: Output,
    },
}

impl Progress {
    /// 0 做完了，1 轮到平台做，2 在等别人答复。
    fn open(&self) -> u8 {
        match self {
            Self::Done { .. } => 0,
            Self::Waiting | Self::Answered { .. } | Self::Acting { .. } => 1,
            Self::Asking { .. } => 2,
        }
    }
}

/// 在等答复的一次调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub session: SessionId,
    pub agent: AgentId,
    /// 时间线上的哪条回复、里面的第几个调用
    pub entry: i64,
    pub position: usize,
    pub ask: Ask,
    /// 什么时候问的，Unix 毫秒
    pub at: i64,
}

/// 一个会话的全部内容。
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub agent: AgentId,
    pub model: Option<ModelRef>,
    pub state: State,
    pub entries: Vec<Entry>,
    pub queued: Vec<Mail>,
    /// 时间线上最后一条的编号，没有就是 0
    pub last: i64,
    /// 在等的事；在等的答复在时间线里
    pub waits: Vec<Wait>,
    /// 委派开出的会话
    pub threads: Vec<Thread>,
    /// 它自己是谁委派开出的
    pub parent: Option<SessionId>,
    /// 模型现在看到的上下文多少 token；压缩后还没回复过是 None
    pub context: Option<u64>,
    /// 到现在一共用了多少
    pub used: Usage,
}

/// 列表里的一行。
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub id: SessionId,
    pub agent: AgentId,
    pub state: State,
    /// 收到的第一条消息；还没有就是空的
    pub first: String,
    /// 第一条消息从哪来；用户发的、还没有消息的是 None
    pub from: Option<Origin>,
    /// 建会话时指定的模型；None 是跟着 agent
    pub model: Option<ModelRef>,
    /// 最近一次有动静，Unix 毫秒
    pub at: i64,
}

/// 哪个会话有了变化。随 agent 一起删掉的会话不逐个说。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct News {
    pub session: SessionId,
    pub what: Changed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// 存下了什么
    Saved,
    /// 只是 [`Live`] 有进展
    Live,
}

/// 没落库、只用于展示的进展。
#[derive(Debug, Clone)]
pub struct Live {
    /// 接在时间线的哪一条后面
    pub after: i64,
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
    #[error("the agent is archived")]
    Archived,
    #[error("the session is still working")]
    Busy,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

// ---- 会话领域 ----

#[derive(Clone)]
pub struct Sessions(Arc<Inner>);

/// 会话要用的其余各方。它们有的反过来要用会话（看板的工具要投信），所以晚一步给，见 [`Sessions::start`]。
pub struct Engine {
    pub execution: Execution,
    pub models: Models,
    pub files: Files,
    /// 固定的，人人一样的那些
    pub tools: Vec<Tool>,
    pub mcp: Mcp,
    pub watchers: Vec<Box<dyn Watcher>>,
}

/// 想知道会话什么时候做完的领域，登记在 [`Engine::watchers`]。
pub trait Watcher: Send + Sync {
    /// 手里的活都做完了，也没在等什么（失败的总会说）。在存下结束的那个事务里，所以不会漏也不会重。被停掉的不算。
    /// 有没有用户在等它，问 [`is_awaited`]。
    fn ended(&self, tx: &Transaction, session: SessionId, end: &Ended) -> Result<After>;

    /// 它要被删掉了。随 agent 一起删的不说。
    fn removed(&self, _: &Transaction, _: SessionId) -> Result<()> {
        Ok(())
    }

    /// 它出了一张卡等用户处理，在存下它的那个事务里。
    fn asked(&self, _: &Transaction, _: SessionId, _: &Card) -> Result<After> {
        Ok(After::default())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Finished,
    Failed(String),
}

struct Inner {
    db: Db,
    engine: OnceLock<Engine>,
    compact_above: u64,
    timezone: TimeZone,
    /// 驱动在哪里跑：写线程上也要能开
    runtime: tokio::runtime::Handle,
    drivers: Mutex<HashMap<SessionId, driver::Slot>>,
    live: Mutex<HashMap<SessionId, Live>>,
    /// 在等结局的后台命令，按 [`Wait::id`]
    following: Mutex<HashMap<i64, AbortHandle>>,
    /// 约好的时间有了变化
    clock: Notify,
    news: broadcast::Sender<News>,
}

impl Sessions {
    /// 还没开始干活：可以收消息，[`Self::start`] 之后才做。要在 tokio 里调。
    pub fn new(db: Db, Settings { compact_above }: Settings, timezone: TimeZone) -> Self {
        Self(Arc::new(Inner {
            db,
            engine: OnceLock::new(),
            compact_above,
            timezone,
            runtime: tokio::runtime::Handle::current(),
            drivers: Mutex::default(),
            live: Mutex::default(),
            following: Mutex::default(),
            clock: Notify::new(),
            news: broadcast::channel(1024).0,
        }))
    }

    /// 开始干活，接着做上次没做完的。只能一次。
    pub async fn start(&self, engine: Engine) -> Result<()> {
        self.index_old_entries().await?;
        ensure!(self.0.engine.set(engine).is_ok(), "the sessions have already started");
        self.resume_waits().await?;
        self.0.db.read(store::unfinished).await?.into_iter().for_each(|id| self.kick(id));
        Ok(())
    }

    fn engine(&self) -> &Engine {
        self.0.engine.get().expect("sessions are only driven after they start")
    }

    /// 新建，带着第一条消息开始。`model` 只用于这个会话，以后不变；不给就跟着 agent。
    pub async fn create(&self, agent: AgentId, model: Option<ModelRef>, mail: Mail) -> Result<SessionId, SessionError> {
        let me = self.clone();
        self.change(move |tx| me.open(tx, agent, model, mail)).await
    }

    /// 同 [`Self::create`]，在调用方的事务里。返回错误时什么也没写。
    pub fn open(
        &self,
        tx: &Transaction,
        agent: AgentId,
        model: Option<ModelRef>,
        mail: Mail,
    ) -> Result<(SessionId, After), SessionError> {
        if agents::get(tx, agent)?.archived {
            return Err(SessionError::Archived);
        }
        let id = SessionId(Uuid::new_v4());
        store::create(tx, id, agent, model.as_ref())?;
        store::enqueue(tx, id, &mail)?;
        Ok((id, self.wake(id)))
    }

    /// 发一条消息。正在运行就在下一次请求模型时一起交给它，否则开始运行。
    pub async fn send(&self, id: SessionId, mail: Mail) -> Result<(), SessionError> {
        let me = self.clone();
        self.change(move |tx| Ok(((), me.post(tx, id, mail)?))).await
    }

    /// 同 [`Self::send`]，在调用方的事务里。返回错误时什么也没写。
    pub fn post(&self, tx: &Transaction, id: SessionId, mail: Mail) -> Result<After, SessionError> {
        if !works(tx, id)? {
            return Err(SessionError::Archived);
        }
        if mail.source == Source::User {
            decline_all(tx, id, "用户没有在卡上答，直接发来了消息，见后面")?;
        }
        store::enqueue(tx, id, &mail)?;
        Ok(self.wake(id))
    }

    /// 用户处理了一张卡。
    pub async fn answer(
        &self,
        id: SessionId,
        entry: i64,
        position: usize,
        reply: CardReply,
    ) -> Result<(), SessionError> {
        self.answer_with(id, entry, position, move |_, _| Ok(reply)).await
    }

    /// 同 [`Self::answer`]，答复在同一个事务里由 `reply` 定；它拒绝就当没答过。
    pub async fn answer_with(
        &self,
        id: SessionId,
        entry: i64,
        position: usize,
        reply: impl FnOnce(&Transaction, &Asked) -> Result<CardReply> + Send + 'static,
    ) -> Result<(), SessionError> {
        let me = self.clone();
        let settle = move |tx: &Transaction| {
            works(tx, id)?;
            let asked = asked(tx, id, entry, position)?;
            let reply = reply(tx, &asked)?;
            let Ask::User { card } = asked.ask else { return Err(SessionError::Internal(handled().into())) };
            card.check(&reply)?;
            store::advance(tx, entry, position, &Progress::Answered { answer: Answer::User { card, reply } })?;
            Ok(((), me.wake(id)))
        };
        self.change(settle).await
    }

    /// 压缩上下文：空闲就现在做，在运行就在下一次请求模型之前。
    pub async fn compact(&self, id: SessionId) -> Result<(), SessionError> {
        let me = self.clone();
        let compact = move |tx: &Transaction| {
            if !works(tx, id)? {
                return Err(SessionError::Archived);
            }
            if let State::Failed(_) = store::state(tx, id)? {
                return Err(SessionError::Internal(Refused("它停在失败上，先重试或发一条消息".into()).into()));
            }
            if !store::visible(tx, id)?.iter().any(|e| matches!(e.body, Body::Reply(_))) {
                return Err(SessionError::Internal(Refused("没有可以压缩的内容".into()).into()));
            }
            store::set_compact(tx, id, true)?;
            Ok(((), me.wake(id)))
        };
        self.change(compact).await
    }

    /// 删掉它和它委派开出的会话。有在做的不删。
    pub async fn delete(&self, id: SessionId) -> Result<(), SessionError> {
        let me = self.clone();
        let delete = move |tx: &Transaction| {
            works(tx, id)?;
            me.remove_tree(tx, id)?;
            Ok(((), After::default()))
        };
        self.change(delete).await
    }

    /// 失败的会话从停下的地方接着做。
    pub async fn retry(&self, id: SessionId) -> Result<(), SessionError> {
        let me = self.clone();
        let retry = move |tx: &Transaction| {
            let archived = !works(tx, id)?;
            let store::Situation { state, queued, .. } = store::situation(tx, id)?;
            match state {
                Stored::Idle | Stored::Running => return Err(SessionError::NotFailed),
                Stored::Failed(_) if archived => return Err(SessionError::Archived),
                // 还有消息没收下：重新开始这一次运行
                Stored::Failed(_) if queued => store::set_state(tx, id, &Stored::Idle)?,
                Stored::Failed(_) => store::set_state(tx, id, &Stored::Running)?,
            }
            // 亲手重试的，就在等它做完
            store::set_awaited(tx, id, true)?;
            Ok(((), me.wake(id)))
        };
        self.change(retry).await
    }

    /// 停下，返回时已经停好。做到一半的都留下来；排着队的消息留在时间线里，不再处理；在等的都放弃，委派出去的一起停。
    pub async fn stop(&self, id: SessionId) -> Result<(), SessionError> {
        if !self.0.db.read(move |tx| store::exists(tx, id)).await? {
            return Err(SessionError::NoSuchSession);
        }
        let (reply, stopped) = oneshot::channel();
        self.halt(id, reply);
        Ok(stopped.await.context("the session's driver is gone")??)
    }

    /// 等到它手里没有活：做完、失败或停下了，也没有消息在排队。已经删掉的也算。
    pub async fn rested(&self, id: SessionId) -> Result<()> {
        let mut commits = self.0.db.commits();
        loop {
            commits.mark_unchanged();
            if !self.0.db.read(move |tx| is_working(tx, id)).await? {
                return Ok(());
            }
            commits.changed().await.context("the database is gone")?;
        }
    }

    pub async fn snapshot(&self, id: SessionId) -> Result<Snapshot, SessionError> {
        self.since(id, 0).await
    }

    /// 同 [`Self::snapshot`]，但只要编号不小于 `from` 的条目。
    pub async fn since(&self, id: SessionId, from: i64) -> Result<Snapshot, SessionError> {
        let found = self.0.db.read(move |tx| match store::exists(tx, id)? {
            true => store::snapshot(tx, id, from).map(Some),
            false => Ok(None),
        });
        found.await?.ok_or(SessionError::NoSuchSession)
    }

    /// 同 [`Self::since`]，连同接在它后面的进展。
    pub async fn watch(&self, id: SessionId, from: i64) -> Result<(Snapshot, Option<Live>), SessionError> {
        loop {
            let before = self.live(id).map(|l| l.after);
            let snapshot = self.since(id, from).await?;
            let live = self.live(id);
            // 读的时候存下了一步，两边就对不上，重读
            let fits = live.as_ref().is_none_or(|l| l.after == snapshot.last);
            if fits && live.as_ref().map(|l| l.after) == before {
                return Ok((snapshot, live));
            }
        }
    }

    pub async fn exists(&self, id: SessionId) -> Result<bool> {
        self.0.db.read(move |tx| store::exists(tx, id)).await
    }

    /// 最近有动静的在前。
    pub async fn recent(&self, limit: usize) -> Result<Vec<Line>> {
        self.0.db.read(move |tx| store::recent(tx, limit)).await
    }

    /// 从现在起的变化。落后太多会丢，那就当作全都变了。
    pub fn news(&self) -> broadcast::Receiver<News> {
        self.0.news.subscribe()
    }

    /// 上下文超过多少 token 就压缩。
    pub fn compact_above(&self) -> u64 {
        self.0.compact_above
    }

    /// 正在跑的那次调用最近的输出，只用于展示。
    pub fn recent_output(&self, running: &Running) -> Option<String> {
        running.recent_output(&self.engine().execution)
    }

    /// 正在生成的回复等；没有就是 None。
    pub fn live(&self, id: SessionId) -> Option<Live> {
        self.lives().get(&id).cloned()
    }

    fn remove_tree(&self, tx: &Transaction, id: SessionId) -> Result<(), SessionError> {
        if store::is_busy(tx, id)? {
            return Err(SessionError::Busy);
        }
        for (thread, _) in store::threads(tx, id)? {
            self.remove_tree(tx, thread)?;
        }
        self.engine().watchers.iter().try_for_each(|w| w.removed(tx, id))?;
        Ok(store::remove(tx, id)?)
    }

    /// 改库，提交后一定接着做 [`After`]，即使调用方中途不等了。
    async fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> Result<(T, After), SessionError> + Send + 'static,
    ) -> Result<T, SessionError> {
        // 不成立的请求要连同已经写下的一起撤回，所以当作错误穿过事务，出来再认回去
        let work = move |tx: &Transaction| work(tx).map_err(anyhow::Error::from);
        self.0.db.write_after(work).await.map_err(|e| e.downcast().unwrap_or_else(SessionError::Internal))
    }

    /// 它有了新消息。
    fn wake(&self, id: SessionId) -> After {
        let me = self.clone();
        After::new(move || {
            me.tell(id, Changed::Saved);
            me.kick(id);
        })
    }

    /// 没人在听也没关系。
    fn tell(&self, session: SessionId, what: Changed) {
        let _ = self.0.news.send(News { session, what });
    }

    fn lives(&self) -> MutexGuard<'_, HashMap<SessionId, Live>> {
        self.0.live.lock().expect("no code panics while holding the live state")
    }
}

/// 这个会话的 agent 接不接活。
fn works(tx: &Transaction, id: SessionId) -> Result<bool, SessionError> {
    if !store::exists(tx, id)? {
        return Err(SessionError::NoSuchSession);
    }
    Ok(!agents::get(tx, store::agent(tx, id)?)?.archived)
}

/// 它手里有没有没收尾的：同 [`is_working`]，还算上失败时留下的后台命令和做到一半的调用。停掉它就没有了。
pub fn is_busy(tx: &Transaction, id: SessionId) -> Result<bool> {
    store::is_busy(tx, id)
}

/// 它手里有没有活：在运行、有消息在排队，或在等什么。已经删掉的没有。
pub fn is_working(tx: &Transaction, id: SessionId) -> Result<bool> {
    Ok(matches!(state(tx, id)?, Some(State::Running | State::Waiting)))
}

/// 它现在怎么样；已经删掉的是 None。
pub fn state(tx: &Transaction, id: SessionId) -> Result<Option<State>> {
    store::exists(tx, id)?.then(|| store::state(tx, id)).transpose()
}

/// 有没有用户在等它做完：上次做完以后，用户又亲手发过消息或重试过。失败不算做完。
pub fn is_awaited(tx: &Transaction, id: SessionId) -> Result<bool> {
    store::is_awaited(tx, id)
}

/// 全部在等用户处理的卡，早问的在前。
pub fn cards(tx: &Transaction) -> Result<Vec<(Asked, Card)>> {
    let card = |asked: Asked| match asked.ask.clone() {
        Ask::User { card } => Some((asked, card)),
        Ask::Thread { .. } => None,
    };
    Ok(store::asks(tx, None)?.into_iter().filter_map(card).collect())
}

/// 在等用户处理的这一张。
pub fn asked(tx: &Transaction, id: SessionId, entry: i64, position: usize) -> Result<Asked> {
    let fits = |a: &Asked| a.entry == entry && a.position == position && matches!(a.ask, Ask::User { .. });
    Ok(store::asks(tx, Some(id))?.into_iter().find(fits).ok_or_else(handled)?)
}

fn handled() -> Refused {
    Refused("这张卡已经处理过了".into())
}

/// 它在等的卡都当作用户不答。
fn decline_all(tx: &Transaction, id: SessionId, why: &str) -> Result<()> {
    for Asked { entry, position, ask, .. } in store::asks(tx, Some(id))? {
        if let Ask::User { card } = ask {
            let reply = CardReply::Declined { reason: why.into() };
            store::advance(tx, entry, position, &Progress::Answered { answer: Answer::User { card, reply } })?;
        }
    }
    Ok(())
}

/// 说出来的文字。
fn said(parts: &[Part]) -> String {
    let text = parts.iter().filter_map(|part| match part {
        Part::Text { text, .. } => Some(text.as_str()),
        Part::ToolCall(_) | Part::Opaque { .. } => None,
    });
    text.collect()
}

/// 最近一次运行，说给用户听要用的。
pub struct LastRun {
    pub agent: AgentId,
    /// 会话收到的第一条消息
    pub first: String,
    /// 用户在等回答
    pub awaited: bool,
    /// 有别的会话在等它，结局会交给它们
    pub reported: bool,
    /// 最后一条回复里的文字
    pub answer: String,
}

pub fn last_run(tx: &Transaction, id: SessionId) -> Result<LastRun> {
    Ok(LastRun {
        agent: store::agent(tx, id)?,
        first: store::first_mail(tx, id)?,
        awaited: store::is_awaited(tx, id)?,
        reported: waits::is_followed(tx, id)? || waits::is_asked(tx, id)?,
        answer: store::last_answer(tx, id)?.unwrap_or_default(),
    })
}

/// 最近一次存下东西是什么时候，Unix 毫秒。
pub fn last_active(tx: &Transaction, id: SessionId) -> Result<i64> {
    store::active_at(tx, id)
}

/// 它的全部会话。
pub fn of_agent(tx: &Transaction, agent: AgentId) -> Result<Vec<SessionId>> {
    store::of_agent(tx, agent)
}

// ---- 随 agent 一起改的 ----

/// 有会话还有事没做完就拒绝。
pub fn require_idle(tx: &Transaction, agent: AgentId) -> Result<()> {
    if store::any_busy(tx, agent)? {
        refuse!("它还有会话没做完（在运行、在等什么，或有命令没收尾），等它做完，或请用户先停掉");
    }
    Ok(())
}

/// agent 要删除了：它的会话全部删掉。要先 [`require_idle`]。
pub fn release_agent(tx: &Transaction, agent: AgentId) -> Result<()> {
    store::of_agent(tx, agent)?.into_iter().try_for_each(|id| store::remove(tx, id))
}
