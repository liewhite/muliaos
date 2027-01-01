//! 会话：收消息，让 agent 干活，直到它说完。设计见 docs/rewrite.md「会话与 agent 循环」。
//!
//! 别处用 [`Sessions`] 的方法；要和别的领域一起改库的，用这里在事务里做的函数。

mod driver;
mod prompt;
mod store;
mod timeline;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result, ensure};
use jiff::tz::TimeZone;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};
use uuid::Uuid;

use crate::agents::{self, AgentId};
use crate::db::{After, Db, Schema};
use crate::execution::Execution;
use crate::models::{ModelRef, Models, Part, Stop, Turn, Usage};
use crate::refuse;
use crate::tools::{Output, Running, Tool};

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
    pub agent: AgentId,
    pub model: Option<ModelRef>,
    pub state: State,
    pub entries: Vec<Entry>,
    pub queued: Vec<Mail>,
    /// 时间线上最后一条的编号，没有就是 0
    pub last: i64,
}

/// 列表里的一行。
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub id: SessionId,
    pub agent: AgentId,
    pub state: State,
    /// 收到的第一条消息；还没有就是空的
    pub first: String,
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
    pub tools: Vec<Tool>,
    pub watchers: Vec<Box<dyn Watcher>>,
}

/// 想知道会话什么时候做完的领域，登记在 [`Engine::watchers`]。
pub trait Watcher: Send + Sync {
    /// 一次运行结束了，没有别的消息在排队。在存下结束的那个事务里，所以不会漏也不会重。被停掉的不算。
    fn ended(&self, tx: &Transaction, session: SessionId, end: &Ended) -> Result<After>;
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
            news: broadcast::channel(1024).0,
        }))
    }

    /// 开始干活，接着做上次没做完的。只能一次。
    pub async fn start(&self, engine: Engine) -> Result<()> {
        ensure!(self.0.engine.set(engine).is_ok(), "the sessions have already started");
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
        store::enqueue(tx, id, &mail)?;
        Ok(self.wake(id))
    }

    /// 失败的会话从停下的地方接着做。
    pub async fn retry(&self, id: SessionId) -> Result<(), SessionError> {
        let me = self.clone();
        let retry = move |tx: &Transaction| {
            let archived = !works(tx, id)?;
            let store::Situation { state, queued, .. } = store::situation(tx, id)?;
            match state {
                State::Idle | State::Running => return Err(SessionError::NotFailed),
                State::Failed(_) if archived => return Err(SessionError::Archived),
                // 还有消息没收下：重新开始这一次运行
                State::Failed(_) if queued => store::set_state(tx, id, &State::Idle)?,
                State::Failed(_) => store::set_state(tx, id, &State::Running)?,
            }
            Ok(((), me.wake(id)))
        };
        self.change(retry).await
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

    /// 正在跑的那次调用最近的输出，只用于展示。
    pub fn recent_output(&self, running: &Running) -> Option<String> {
        running.recent_output(&self.engine().execution)
    }

    /// 正在生成的回复等；没有就是 None。
    pub fn live(&self, id: SessionId) -> Option<Live> {
        self.lives().get(&id).cloned()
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

/// 它手里有没有活：在运行，或有消息在排队。已经删掉的没有。
pub fn is_working(tx: &Transaction, id: SessionId) -> Result<bool> {
    if !store::exists(tx, id)? {
        return Ok(false);
    }
    let store::Situation { state, queued, .. } = store::situation(tx, id)?;
    Ok(working(&state, queued))
}

/// 失败了还有消息在排队：这一次连开始都没开始成（如记忆读不出来），没有人在做。别的时候来了新消息，失败就翻篇了，
/// 见 [`store::enqueue`]。
fn working(state: &State, queued: bool) -> bool {
    match state {
        State::Running => true,
        State::Idle => queued,
        State::Failed(_) => false,
    }
}

/// 它现在怎么样；已经删掉的是 None。
pub fn state(tx: &Transaction, id: SessionId) -> Result<Option<State>> {
    if !store::exists(tx, id)? {
        return Ok(None);
    }
    let store::Situation { state, queued, .. } = store::situation(tx, id)?;
    Ok(Some(if working(&state, queued) { State::Running } else { state }))
}

/// 最近一次运行，说给用户听要用的。
pub struct LastRun {
    pub agent: AgentId,
    /// 会话收到的第一条消息
    pub first: String,
    /// 收下过用户亲手发的消息，所以他在等回答
    pub asked_by_user: bool,
    /// 最后一条回复里的文字
    pub answer: String,
}

pub fn last_run(tx: &Transaction, id: SessionId) -> Result<LastRun> {
    let answer = match store::last_reply(tx, id)? {
        Some(Body::Reply(reply)) => driver::said(&reply.turn.parts),
        Some(Body::Context { .. } | Body::Mail(_) | Body::Summary { .. } | Body::Notice { .. }) | None => String::new(),
    };
    Ok(LastRun {
        agent: store::agent(tx, id)?,
        first: store::first_mail(tx, id)?,
        asked_by_user: store::asked_by_user(tx, id)?,
        answer,
    })
}

/// 最近一次存下东西是什么时候，Unix 毫秒。
pub fn last_active(tx: &Transaction, id: SessionId) -> Result<i64> {
    store::last_active(tx, id)
}

/// 它的全部会话。
pub fn of_agent(tx: &Transaction, agent: AgentId) -> Result<Vec<SessionId>> {
    store::of_agent(tx, agent)
}

// ---- 随 agent 一起改的 ----

/// 有会话还有事没做完就拒绝。
pub fn require_idle(tx: &Transaction, agent: AgentId) -> Result<()> {
    if store::is_busy(tx, agent)? {
        refuse!("它还有会话没做完（在运行，或有命令没收尾），等它做完，或请用户先停掉");
    }
    Ok(())
}

/// agent 要删除了：它的会话全部删掉。要先 [`require_idle`]。
pub fn release_agent(tx: &Transaction, agent: AgentId) -> Result<()> {
    store::remove_all(tx, agent)
}
