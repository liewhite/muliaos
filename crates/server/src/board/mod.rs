//! 看板：issue 的状态、指派、依赖和时间线，以及把新动态投给处理它的 agent。设计见 docs/rewrite.md「看板」。
//!
//! 每个 issue、每个处理它的 agent 有一个专门的会话。改动、时间线和投信在同一个事务里：记下了就一定投了。
//! [`Board`] 的方法都在调用方的事务里做，交回的 [`After`] 要在提交之后做；请求不成立时返回
//! [`Refused`](crate::refused::Refused)。

mod render;
mod rules;
mod store;
pub mod tools;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

use anyhow::{Context, Result, bail};
use jiff::tz::TimeZone;
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::agents::{self, AgentId};
use crate::db::{After, Db};
use crate::files::File;
use crate::notices::{self, Actions, Notice, Notices, Target};
use crate::refuse;
use crate::sessions::{self, Ended, Mail, Origin, SessionError, SessionId, Sessions, State, Watcher};
use render::Reader;
pub use render::Render;
pub use rules::Handling;
pub use store::{SCHEMA, Worker, restore, restore_event, restore_last_id, restore_worker};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct IssueId(i64);

impl fmt::Display for IssueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

impl From<i64> for IssueId {
    fn from(id: i64) -> Self {
        Self(id)
    }
}

impl From<IssueId> for i64 {
    fn from(IssueId(id): IssueId) -> Self {
        id
    }
}

/// 第一个名字存库、给模型和接口用，第二个给页面上的人看。
macro_rules! labels {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $label:literal $name_zh:literal),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ts_rs::TS)]
        pub enum $name { $($(#[$vdoc])* #[serde(rename = $label)] $variant),* }

        impl $name {
            pub fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),* }
            }

            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $name_zh),* }
            }
        }

        impl std::str::FromStr for $name {
            type Err = anyhow::Error;
            fn from_str(s: &str) -> Result<Self> {
                match s { $($label => Ok(Self::$variant),)* _ => bail!("unknown {}: {s}", stringify!($name)) }
            }
        }
    };
}

labels!(Status {
    /// 以后做
    Backlog = "backlog" "以后做",
    /// 在做，或上游一结束就做
    InProgress = "in_progress" "进行中",
    /// 做完了，等审核
    InReview = "in_review" "待审核",
    /// 卡住了
    Blocked = "blocked" "卡住了",
    Done = "done" "已完成",
    Cancelled = "cancelled" "已取消",
});

labels!(Priority { None = "none" "无", Low = "low" "低", Medium = "medium" "中", High = "high" "高", Urgent = "urgent" "紧急" });

impl Status {
    /// 下游不用再等它。
    pub fn is_finished(self) -> bool {
        match self {
            Self::Done | Self::Cancelled => true,
            Self::Backlog | Self::InProgress | Self::InReview | Self::Blocked => false,
        }
    }

    /// 在用户手上时要他做什么。
    fn for_user(self) -> ForUser {
        match self {
            Self::InReview => ForUser::Now(Wanted::Review),
            Self::Blocked | Self::InProgress => ForUser::Now(Wanted::Handle),
            Self::Backlog => ForUser::Later,
            Self::Done | Self::Cancelled => ForUser::Nothing,
        }
    }
}

/// 在用户手上的 issue 要他做什么。
enum ForUser {
    /// 在等他：列在待处理里
    Now(Wanted),
    /// 留给他以后定：只告诉他一声
    Later,
    Nothing,
}

/// 等用户现在做的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// 审核，通过或打回
    Review,
    /// 照交接的话去处理
    Handle,
}

/// 交给用户、在等他处理的一个 issue。
#[derive(Debug, Clone)]
pub struct Pending {
    pub issue: Issue,
    pub wanted: Wanted,
    /// 最近一次交给他的：谁、什么时候、要他做什么；用户自己指派给自己的没有
    pub handed: Option<(Actor, i64, String)>,
}

/// 交给用户、在等他处理的有几个。
pub fn count_pending(tx: &Transaction) -> Result<usize> {
    Ok(store::with_user(tx)?.iter().filter(|i| matches!(i.status.for_user(), ForUser::Now(_))).count())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Assignee {
    User,
    Agent(AgentId),
}

impl Assignee {
    pub fn agent(self) -> Option<AgentId> {
        match self {
            Self::User => None,
            Self::Agent(id) => Some(id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub id: IssueId,
    pub title: String,
    pub description: String,
    pub status: Status,
    pub priority: Priority,
    /// 负责这个项目的，不随指派变；那个 agent 删了就没有
    pub owner: Option<AgentId>,
    pub assignee: Option<Assignee>,
    /// 等它们结束才开始，按编号排，没有重复
    pub upstream: Vec<IssueId>,
    /// Unix 毫秒
    pub created_at: i64,
    pub updated_at: i64,
}

/// 谁做的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Actor {
    User,
    Platform,
    Agent {
        agent: AgentId,
        /// 在哪个会话里做的；旧系统搬来的有的没记
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
    },
}

impl Actor {
    pub fn agent(&self) -> Option<AgentId> {
        match self {
            Self::User | Self::Platform => None,
            Self::Agent { agent, .. } => Some(*agent),
        }
    }
}

/// 时间线上的一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: i64,
    pub at: i64,
    pub actor: Actor,
    pub what: Activity,
}

/// 发生了什么。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Activity {
    Created,
    Commented {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<File>,
    },
    /// 交给用户，要他做什么
    HandedOver {
        text: String,
    },
    Retitled {
        from: String,
        to: String,
    },
    Redescribed,
    Status {
        from: Status,
        to: Status,
    },
    Priority {
        from: Priority,
        to: Priority,
    },
    Owner {
        from: Option<AgentId>,
        to: Option<AgentId>,
    },
    Assignee {
        from: Option<Assignee>,
        to: Option<Assignee>,
    },
    Upstream {
        from: Vec<IssueId>,
        to: Vec<IssueId>,
    },
    /// 一个上游结束了，或又重新打开
    UpstreamMoved {
        issue: IssueId,
        from: Status,
        to: Status,
    },
    UpstreamDeleted {
        issue: IssueId,
    },
    /// 停掉了处理它的会话
    Stopped,
    /// 换掉了一个 agent 处理它的会话
    SessionReplaced {
        agent: AgentId,
        old: SessionId,
    },
    /// 处理它的会话失败停下了，不自动重来
    SessionFailed {
        agent: AgentId,
        error: String,
    },
    DeliveryFailed {
        agent: AgentId,
        why: String,
    },
}

impl Activity {
    /// 随它附上的文件。
    pub fn files(&self) -> &[File] {
        if let Self::Commented { files, .. } = self { files } else { &[] }
    }
}

/// 要新建的。一批里可以互相依赖。
#[derive(Debug, Clone)]
pub struct Draft {
    /// 在这一批里叫什么，给别的项引用
    pub key: Option<String>,
    pub title: String,
    pub description: String,
    pub status: Status,
    pub priority: Priority,
    pub owner: AgentId,
    pub assignee: Option<Assignee>,
    pub upstream: Vec<IssueId>,
    /// 依赖这一批里叫这些的
    pub upstream_keys: Vec<String>,
}

/// 只改给出的。
#[derive(Debug, Clone, Default)]
pub struct Patch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    pub owner: Option<AgentId>,
    /// `Some(None)`：不指派
    pub assignee: Option<Option<Assignee>>,
    /// 全部上游
    pub upstream: Option<Vec<IssueId>>,
}

/// 叫停：停下会话之后改成什么，附一句什么。
#[derive(Debug, Clone)]
pub struct Halt {
    status: Status,
    message: Option<String>,
}

impl Halt {
    pub fn new(status: Status, message: Option<String>) -> Result<Self> {
        let message = message.filter(|m| !m.trim().is_empty());
        match status {
            Status::Backlog | Status::Blocked | Status::Cancelled => {}
            Status::InProgress if message.is_some() => {}
            Status::InProgress => refuse!("叫停后还是 in_progress 就是要它改做别的，在 message 里写清接下来做什么"),
            Status::InReview | Status::Done => refuse!("停下不是做完，叫停后不能是 {}", status.label()),
        }
        Ok(Self { status, message })
    }
}

/// 一次改动之后怎么样了，说给改的人。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub reach: Reach,
    /// 状态变了影响到的下游
    pub downstream: Vec<Reach>,
}

/// 一个 issue 现在由谁处理，这次的动态投给了谁。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    pub issue: IssueId,
    pub handling: Handling,
    /// None：什么都没变，没有动态
    pub sent: Option<Vec<(AgentId, Result<(), String>)>>,
}

/// 列表里的一行。
#[derive(Debug, Clone)]
pub struct Row {
    pub issue: Issue,
    pub handling: Handling,
    /// 指派的 agent 处理它的会话
    pub session: Option<(SessionId, State)>,
}

impl Row {
    /// 该有人处理，却没人在处理。
    pub fn is_stalled(&self) -> bool {
        let working = matches!(self.session, Some((_, State::Running | State::Waiting)));
        self.handling.worker().is_some() && !working
    }

    /// 还没结束的上游。
    pub fn waiting_for(&self) -> Vec<IssueId> {
        match &self.handling {
            Handling::Waiting(_, upstream) => upstream.iter().map(|(id, _)| *id).collect(),
            Handling::Closed(_)
            | Handling::Worked(_)
            | Handling::Parked(..)
            | Handling::WithUser
            | Handling::Unassigned => vec![],
        }
    }
}

/// 一个 issue 的全部。
#[derive(Debug, Clone)]
pub struct Detail {
    pub row: Row,
    pub upstream: Vec<(IssueId, Status)>,
    pub downstream: Vec<(IssueId, Status)>,
    pub events: Vec<Event>,
    /// 处理过它的会话，新的在前
    pub workers: Vec<Working>,
}

#[derive(Debug, Clone)]
pub struct Working {
    pub session: SessionId,
    pub agent: AgentId,
    /// 动态投给它；换下的不再投
    pub current: bool,
    pub state: State,
}

/// 一行标题最多多少字。
const TITLE: usize = 200;

#[derive(Clone)]
pub struct Board {
    db: Db,
    sessions: Sessions,
    notices: Notices,
    timezone: TimeZone,
}

impl Board {
    pub fn new(db: Db, sessions: Sessions, notices: Notices, timezone: TimeZone) -> Self {
        Self { db, sessions, notices, timezone }
    }

    pub fn render(&self, tx: &Transaction) -> Result<Render> {
        Ok(Render::new(agents::names(tx)?, self.timezone.clone(), Reader::Model))
    }

    /// 写给页面上的人看的。
    pub fn render_for_page(&self, tx: &Transaction) -> Result<Render> {
        Ok(Render::new(agents::names(tx)?, self.timezone.clone(), Reader::Person))
    }

    // ---- 看 ----

    /// 全部，最近有动静的在前。
    pub fn all(&self, tx: &Transaction) -> Result<Vec<Row>> {
        let all = store::all(tx)?;
        let upstream = |issue: &Issue| {
            let status = |id: &IssueId| all.get(id).map(|up| (*id, up.status));
            issue.upstream.iter().filter_map(status).collect()
        };
        let mut rows = all.values().map(|issue| row(tx, issue.clone(), upstream(issue))).collect::<Result<Vec<_>>>()?;
        rows.sort_by_key(|r| std::cmp::Reverse((r.issue.updated_at, r.issue.id)));
        Ok(rows)
    }

    /// 交给用户、在等他处理的，早交的在前。
    pub fn pending(&self, tx: &Transaction) -> Result<Vec<Pending>> {
        let mut all = Vec::new();
        for issue in store::with_user(tx)? {
            let ForUser::Now(wanted) = issue.status.for_user() else { continue };
            let handed = history(tx, issue.id)?.into_iter().rev().find_map(|Event { at, actor, what, .. }| {
                let Activity::HandedOver { text } = what else { return None };
                Some((actor, at, text))
            });
            all.push(Pending { issue, wanted, handed });
        }
        all.sort_by_key(|p| p.handed.as_ref().map_or(p.issue.updated_at, |(_, at, _)| *at));
        Ok(all)
    }

    /// 这个会话是为哪个 issue 开的；不是 issue 的会话是 None。
    pub fn issue_of(&self, tx: &Transaction, session: SessionId) -> Result<Option<IssueId>> {
        store::issue_of(tx, session)
    }

    pub fn exists(&self, tx: &Transaction, id: IssueId) -> Result<bool> {
        Ok(store::find(tx, id)?.is_some())
    }

    pub fn detail(&self, tx: &Transaction, id: IssueId) -> Result<Detail> {
        let (issue, upstream) = (store::get(tx, id)?, store::upstream(tx, id)?);
        let working = |w: store::Worker| {
            let state = sessions::state(tx, w.session)?.context("a worker without its session")?;
            Ok(Working { session: w.session, agent: w.agent, current: w.current, state })
        };
        Ok(Detail {
            row: row(tx, issue, upstream.clone())?,
            upstream,
            downstream: store::downstream(tx, id)?,
            events: store::history(tx, id)?,
            workers: store::workers(tx, id)?.into_iter().map(working).collect::<Result<_>>()?,
        })
    }

    /// 一段时间里对 issue 做过什么，按 issue 分开。给了 `agent` 就只要它做的，和用户在它负责、指派给它的 issue
    /// 上做的。平台自己记的不算。
    pub fn activity(
        &self,
        tx: &Transaction,
        agent: Option<AgentId>,
        span: Range<i64>,
    ) -> Result<Vec<(Issue, Vec<Event>)>> {
        let mut all = BTreeMap::<IssueId, Vec<Event>>::new();
        for (id, event) in store::between(tx, span)? {
            all.entry(id).or_default().push(event);
        }
        let mut done = Vec::new();
        for (id, mut events) in all {
            let issue = store::get(tx, id)?;
            let its = |agent: AgentId| issue.owner == Some(agent) || issue.assignee == Some(Assignee::Agent(agent));
            events.retain(|event| match &event.actor {
                Actor::Platform => false,
                Actor::User => agent.is_none_or(its),
                Actor::Agent { agent: by, .. } => agent.is_none_or(|agent| agent == *by),
            });
            if !events.is_empty() {
                done.push((issue, events));
            }
        }
        Ok(done)
    }

    // ---- 改 ----

    /// 有一个不成立就全都不建；全建好才投递。
    pub fn create(&self, tx: &Transaction, actor: &Actor, drafts: Vec<Draft>) -> Result<(Vec<Outcome>, After)> {
        if drafts.is_empty() {
            refuse!("至少要有一个 issue");
        }
        let within = links(&drafts)?;
        // 先全都看一遍：写成编号的只能是原来就有的，不能猜中这一批里还没建的
        for up in drafts.iter().flat_map(|d| &d.upstream) {
            store::get(tx, *up)?;
        }
        let mut issues = Vec::new();
        for Draft { title, description, status, priority, owner, assignee, upstream, .. } in drafts {
            let owner = Some(owner);
            let (id, created_at, updated_at) = (IssueId(0), 0, 0);
            let mut issue =
                Issue { title, description, status, priority, owner, assignee, upstream, id, created_at, updated_at };
            check(tx, None, &mut issue)?;
            issue.id = store::insert(tx, &issue)?;
            issues.push(issue);
        }
        let ids: Vec<IssueId> = issues.iter().map(|i| i.id).collect();
        let mut events = Vec::new();
        for (issue, within) in issues.iter_mut().zip(within) {
            issue.upstream.extend(within.into_iter().map(|index| ids[index]));
            issue.upstream.sort();
            issue.upstream.dedup();
            store::set_upstream(tx, issue.id, &issue.upstream)?;
            // 描述已经在 issue 上，只有交接才另记一条：它说的是要用户做什么
            let handed = rules::remark(None, issue, actor, Some(issue.description.clone()))?;
            let handed = handed.filter(|what| matches!(what, Activity::HandedOver { .. }));
            let new = [Some(Activity::Created), handed].into_iter().flatten();
            events.push(new.map(|what| store::append(tx, issue.id, actor, what)).collect::<Result<Vec<_>>>()?);
        }
        let mut outcomes = Vec::new();
        let mut after = After::default();
        for (issue, new) in issues.iter().zip(events) {
            let (reach, wake) = self.dispatch(tx, issue, actor, new)?;
            outcomes.push(Outcome { reach, downstream: vec![] });
            after = after.and(wake);
        }
        Ok((outcomes, after))
    }

    /// `said`：附一句话，和改动一起记下。
    pub fn update(
        &self,
        tx: &Transaction,
        actor: &Actor,
        id: IssueId,
        patch: Patch,
        said: Option<String>,
    ) -> Result<(Outcome, After)> {
        self.change(tx, actor, id, None, patch, said)
    }

    pub fn comment(
        &self,
        tx: &Transaction,
        actor: &Actor,
        id: IssueId,
        text: String,
        files: Vec<File>,
    ) -> Result<(Outcome, After)> {
        if text.trim().is_empty() && files.is_empty() {
            refuse!("评论不能为空");
        }
        let issue = store::get(tx, id)?;
        let new = vec![store::append(tx, id, actor, Activity::Commented { text, files })?];
        let (reach, after) = self.dispatch(tx, &issue, actor, new)?;
        Ok((Outcome { reach, downstream: vec![] }, after))
    }

    /// 用户审核通过：只有待审核的能通过，别的在用户手上的是等他拍板或办事，不是做完了。
    pub fn approve(&self, tx: &Transaction, id: IssueId) -> Result<(Outcome, After)> {
        let issue = store::get(tx, id)?;
        if with_user(&issue)? != Status::InReview {
            refuse!("{id} 不是待审核，没有可通过的");
        }
        let patch = Patch { status: Some(Status::Done), ..Patch::default() };
        self.change(tx, &Actor::User, id, None, patch, None)
    }

    /// 用户交回（打回、同意开始、办完了接着做），由把它交出来的 agent 接着做。只有打回待审核的要写理由。
    pub fn send_back(&self, tx: &Transaction, id: IssueId, reason: String) -> Result<(Outcome, After)> {
        let issue = store::get(tx, id)?;
        let said = Some(reason.trim()).filter(|r| !r.is_empty()).map(str::to_string);
        if with_user(&issue)? == Status::InReview && said.is_none() {
            refuse!("打回要写明理由");
        }
        let Some(agent) = rules::answers(&issue, &history(tx, id)?) else {
            refuse!("{id} 没有 owner，也不是哪个 agent 交给你的，先指派给谁");
        };
        let assignee = Some(Some(Assignee::Agent(agent)));
        let patch = Patch { status: Some(Status::InProgress), assignee, ..Patch::default() };
        self.change(tx, &Actor::User, id, None, patch, said)
    }

    /// 用户让它开始。没指派给 agent 的交给 owner。
    pub fn start(&self, tx: &Transaction, id: IssueId) -> Result<(Outcome, After)> {
        let issue = store::get(tx, id)?;
        let Some(agent) = issue.assignee.and_then(Assignee::agent).or(issue.owner) else {
            refuse!("{id} 没有 owner，先指派给谁");
        };
        let assignee = Some(Some(Assignee::Agent(agent)));
        let patch = Patch { status: Some(Status::InProgress), assignee, ..Patch::default() };
        self.change(tx, &Actor::User, id, None, patch, None)
    }

    /// 停掉正在处理它的全部会话。之后在事务里用 [`Self::halted`] 改状态。停过的再停一次没有影响。
    pub async fn halt(&self, actor: &Actor, id: IssueId) -> Result<Halted> {
        let actor = actor.clone();
        let working = move |tx: &Transaction| {
            store::get(tx, id)?;
            if inside(tx, &actor)? == Some(id) {
                refuse!("这就是处理 {id} 的会话，不能停自己；要改它的状态用 issue_update");
            }
            let workers = store::workers(tx, id)?.into_iter().filter(|w| w.current).map(|w| w.session);
            let mut working = Vec::new();
            for session in workers {
                if sessions::is_busy(tx, session)? {
                    working.push(session);
                }
            }
            Ok(working)
        };
        let working = self.db.read(working).await?;
        for session in &working {
            match self.sessions.stop(*session).await {
                Ok(()) | Err(SessionError::NoSuchSession) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Halted { issue: id, sessions: working.len() })
    }

    pub fn halted(
        &self,
        tx: &Transaction,
        actor: &Actor,
        Halted { issue: id, .. }: Halted,
        Halt { status, message }: Halt,
    ) -> Result<(Outcome, After)> {
        let patch = Patch { status: Some(status), ..Patch::default() };
        self.change(tx, actor, id, Some(Activity::Stopped), patch, message)
    }

    /// 用户让一个 agent 换一个新会话来处理它，旧的留着，还能接着聊。
    pub fn replace_session(&self, tx: &Transaction, id: IssueId, old: SessionId) -> Result<After> {
        let issue = store::get(tx, id)?;
        let Some(worker) = store::work_of(tx, old)?.filter(|w| w.issue == id) else {
            refuse!("这个会话现在不在处理 {id}，可能已经换过了");
        };
        if sessions::is_busy(tx, old)? {
            refuse!("它还在做，先停下来再换");
        }
        store::retire(tx, old)?;
        let replaced = Activity::SessionReplaced { agent: worker.agent, old };
        let new = vec![store::append(tx, id, &Actor::User, replaced)?];
        // 正由它处理就当场开新会话，否则等下一条投给它的动态
        Ok(self.dispatch(tx, &issue, &Actor::User, new)?.1)
    }

    /// 用户删除。处理过它的会话留着。
    pub fn remove(&self, tx: &Transaction, id: IssueId) -> Result<After> {
        store::get(tx, id)?;
        for worker in store::workers(tx, id)?.into_iter().filter(|w| w.current) {
            if sessions::is_busy(tx, worker.session)? {
                refuse!("{id} 还有 agent 在做，先停下来再删");
            }
        }
        let downstream = store::downstream(tx, id)?;
        store::remove(tx, id)?;
        notices::forget(tx, &Target::Issue(id.0))?;
        let mut after = After::default();
        for (down, _) in downstream {
            let new = vec![store::append(tx, down, &Actor::User, Activity::UpstreamDeleted { issue: id })?];
            after = after.and(self.dispatch(tx, &store::get(tx, down)?, &Actor::User, new)?.1);
        }
        Ok(after)
    }

    fn change(
        &self,
        tx: &Transaction,
        actor: &Actor,
        id: IssueId,
        first: Option<Activity>,
        patch: Patch,
        said: Option<String>,
    ) -> Result<(Outcome, After)> {
        let before = store::get(tx, id)?;
        let mut after = patch.onto(&before);
        check(tx, Some(&before), &mut after)?;
        let said = rules::remark(Some(&before), &after, actor, said)?;
        let new: Vec<_> = first.into_iter().chain(rules::changes(&before, &after)).chain(said).collect();
        if new.is_empty() {
            let handling = Handling::of(&after, store::upstream(tx, id)?);
            let reach = Reach { issue: id, handling, sent: None };
            return Ok((Outcome { reach, downstream: vec![] }, After::default()));
        }
        store::save(tx, &after)?;
        let new = new.into_iter().map(|what| store::append(tx, id, actor, what)).collect::<Result<_>>()?;
        let (reach, mut wake) = self.dispatch(tx, &after, actor, new)?;

        let mut downstream = Vec::new();
        if before.status.is_finished() != after.status.is_finished() {
            let moved = Activity::UpstreamMoved { issue: id, from: before.status, to: after.status };
            for (down, _) in store::downstream(tx, id)? {
                let new = vec![store::append(tx, down, actor, moved.clone())?];
                let (reach, more) = self.dispatch(tx, &store::get(tx, down)?, actor, new)?;
                downstream.push(reach);
                wake = wake.and(more);
            }
        }
        Ok((Outcome { reach, downstream }, wake))
    }

    // ---- 投递 ----

    /// 把刚记下的动态投给该收到的。投不进的记在时间线上，改动照样算数。
    fn dispatch(&self, tx: &Transaction, issue: &Issue, actor: &Actor, new: Vec<Event>) -> Result<(Reach, After)> {
        let handling = Handling::of(issue, store::upstream(tx, issue.id)?);
        let what: Vec<_> = new.iter().map(|e| e.what.clone()).collect();
        let by = rules::By { actor, inside: inside(tx, actor)? };
        let to = rules::recipients(&handling, issue, &by, &what, &history(tx, issue.id)?);
        let (mut sent, mut after) = (Vec::new(), self.tell_user(tx, issue, &what)?);
        if !to.is_empty() {
            let label = format!("issue {}", issue.id);
            let letter = self.render(tx)?.letter(issue, &handling, &new);
            let attachments = what.iter().flat_map(Activity::files).cloned().collect();
            let letter = Mail { attachments, ..Mail::other(Origin::Issue, label, letter) };
            for agent in to {
                match self.deliver(tx, issue.id, agent, letter.clone())? {
                    Ok(wake) => {
                        after = after.and(wake);
                        sent.push((agent, Ok(())));
                    }
                    Err(why) => {
                        let failed = Activity::DeliveryFailed { agent, why: why.clone() };
                        store::append(tx, issue.id, &Actor::Platform, failed)?;
                        sent.push((agent, Err(why)));
                    }
                }
            }
        }
        Ok((Reach { issue: issue.id, handling, sent: Some(sent) }, after))
    }

    /// 刚交给用户的：要他现在做的进了待处理，推一条提醒；留给他以后定的记成通知。
    fn tell_user(&self, tx: &Transaction, issue: &Issue, new: &[Activity]) -> Result<After> {
        let handed = new.iter().find_map(|what| match what {
            Activity::HandedOver { text } => Some(text.clone()),
            Activity::Created
            | Activity::Commented { .. }
            | Activity::Retitled { .. }
            | Activity::Redescribed
            | Activity::Status { .. }
            | Activity::Priority { .. }
            | Activity::Owner { .. }
            | Activity::Assignee { .. }
            | Activity::Upstream { .. }
            | Activity::UpstreamMoved { .. }
            | Activity::UpstreamDeleted { .. }
            | Activity::Stopped
            | Activity::SessionReplaced { .. }
            | Activity::SessionFailed { .. }
            | Activity::DeliveryFailed { .. } => None,
        });
        let Some(body) = handed else { return Ok(After::default()) };
        let notice = |what| Notice {
            title: format!("{what} · {} {}", issue.id, issue.title),
            body,
            target: Target::Issue(issue.id.0),
        };
        match issue.status.for_user() {
            ForUser::Now(Wanted::Review) => self.notices.remind(tx, notice("待你审核"), Actions::Review),
            ForUser::Now(Wanted::Handle) => self.notices.remind(tx, notice("等你处理"), Actions::Open),
            ForUser::Later => self.notices.send(tx, notice("留给你以后定")),
            // 交接只发生在没结束的上
            ForUser::Nothing => Ok(After::default()),
        }
    }

    /// 投进这个 agent 处理这个 issue 的会话，没有就开一个。
    fn deliver(&self, tx: &Transaction, id: IssueId, agent: AgentId, mail: Mail) -> Result<Result<After, String>> {
        let posted = match store::current(tx, id, agent)? {
            Some(session) => {
                store::set_nudged(tx, session, false)?;
                self.sessions.post(tx, session, mail)
            }
            None => match self.sessions.open(tx, agent, None, mail) {
                Ok((session, wake)) => store::add_worker(tx, id, agent, session).map(|()| wake).map_err(Into::into),
                Err(e) => Err(e),
            },
        };
        match posted {
            Ok(wake) => Ok(Ok(wake)),
            Err(SessionError::Archived) => Ok(Err("它已经归档，不接新活".into())),
            Err(e @ (SessionError::NoSuchSession | SessionError::NotFailed | SessionError::Busy)) => Err(e.into()),
            Err(SessionError::Internal(e)) => Err(e),
        }
    }
}

/// 处理一个 issue 的会话都停下了，状态还没改。
pub struct Halted {
    issue: IssueId,
    /// 停了几个
    pub sessions: usize,
}

impl Watcher for Board {
    /// 处理过的记录跟着没有了；以后的动态会另开会话。
    fn removed(&self, tx: &Transaction, session: SessionId) -> Result<()> {
        store::forget(tx, session)
    }

    /// 处理某个 issue 的会话歇下了：失败就记一条；做完了 issue 却还挂在它名下，就问它一次。
    fn ended(&self, tx: &Transaction, session: SessionId, end: &Ended) -> Result<After> {
        let Some(worker) = store::work_of(tx, session)? else { return Ok(After::default()) };
        match end {
            Ended::Failed(error) => {
                let failed = Activity::SessionFailed { agent: worker.agent, error: error.clone() };
                store::append(tx, worker.issue, &Actor::Platform, failed)?;
                Ok(After::default())
            }
            Ended::Finished => {
                let issue = store::get(tx, worker.issue)?;
                let handling = Handling::of(&issue, store::upstream(tx, worker.issue)?);
                if worker.nudged || handling.worker() != Some(worker.agent) {
                    return Ok(After::default());
                }
                store::set_nudged(tx, session, true)?;
                let label = format!("issue {}", worker.issue);
                match self.sessions.post(tx, session, Mail::other(Origin::Issue, label, render::nudge(&issue))) {
                    Ok(wake) => Ok(wake),
                    // 归档的不催，看板上会显示没人在处理
                    Err(SessionError::Archived) => Ok(After::default()),
                    Err(e @ (SessionError::NoSuchSession | SessionError::NotFailed | SessionError::Busy)) => {
                        Err(e.into())
                    }
                    Err(SessionError::Internal(e)) => Err(e),
                }
            }
        }
    }
}

impl Patch {
    fn onto(self, issue: &Issue) -> Issue {
        let issue = issue.clone();
        Issue {
            title: self.title.unwrap_or(issue.title),
            description: self.description.unwrap_or(issue.description),
            status: self.status.unwrap_or(issue.status),
            priority: self.priority.unwrap_or(issue.priority),
            owner: self.owner.or(issue.owner),
            assignee: self.assignee.unwrap_or(issue.assignee),
            upstream: self.upstream.unwrap_or(issue.upstream),
            ..issue
        }
    }
}

fn row(tx: &Transaction, issue: Issue, upstream: Vec<(IssueId, Status)>) -> Result<Row> {
    let session = match issue.assignee.and_then(Assignee::agent) {
        Some(agent) => store::current(tx, issue.id, agent)?,
        None => None,
    };
    let session = match session {
        Some(id) => sessions::state(tx, id)?.map(|state| (id, state)),
        None => None,
    };
    Ok(Row { handling: Handling::of(&issue, upstream), issue, session })
}

/// 时间线，不含已经删除的 agent 做的：要从里面找该回话的人。
fn history(tx: &Transaction, id: IssueId) -> Result<Vec<Event>> {
    let mut events = store::history(tx, id)?;
    let here: Vec<_> = agents::all(tx)?.into_iter().map(|a| a.id).collect();
    events.retain(|e| e.actor.agent().is_none_or(|agent| here.contains(&agent)));
    Ok(events)
}

/// 它正在处理哪个 issue 的会话里。
fn inside(tx: &Transaction, actor: &Actor) -> Result<Option<IssueId>> {
    match actor {
        Actor::User | Actor::Platform | Actor::Agent { session: None, .. } => Ok(None),
        Actor::Agent { session: Some(session), .. } => Ok(store::work_of(tx, *session)?.map(|w| w.issue)),
    }
}

/// 审核、交回只对现在还在用户手上的有效：页面上看到的可能已经过时。给出它现在的状态。
fn with_user(issue: &Issue) -> Result<Status> {
    if issue.assignee != Some(Assignee::User) || issue.status.is_finished() {
        refuse!("{} 现在不在等你处理，可能已经处理过了", issue.id);
    }
    Ok(issue.status)
}

/// 要存的成不成立；顺手理好写法。只查变了的：别的字段可能是后来才失效的。
fn check(tx: &Transaction, before: Option<&Issue>, issue: &mut Issue) -> Result<()> {
    issue.title = issue.title.trim().to_string();
    if issue.title.is_empty() || issue.title.chars().count() > TITLE || issue.title.contains(char::is_control) {
        refuse!("标题要有 1 到 {TITLE} 个字，写成一行");
    }
    let assigned = issue.assignee.filter(|_| before.is_none_or(|b| b.assignee != issue.assignee));
    let owner = issue.owner.filter(|_| before.is_none_or(|b| b.owner != issue.owner));
    for agent in assigned.and_then(Assignee::agent).into_iter().chain(owner) {
        let agent = agents::get(tx, agent)?;
        if agent.archived {
            refuse!("{} 已经归档，不接新活", agent.config.name);
        }
    }
    issue.upstream = issue.upstream.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    if before.is_some_and(|b| b.upstream == issue.upstream) {
        return Ok(());
    }
    for up in &issue.upstream {
        store::get(tx, *up)?;
    }
    if before.is_some() {
        let mut edges: BTreeMap<_, _> = store::all(tx)?.into_iter().map(|(id, i)| (id, i.upstream)).collect();
        edges.insert(issue.id, issue.upstream.clone());
        if let Some(cycle) = rules::cycle(&edges) {
            refuse!("依赖成环了：{}", chain(cycle.iter().map(IssueId::to_string)));
        }
    }
    Ok(())
}

/// 每一项依赖这一批里的第几项。
fn links(drafts: &[Draft]) -> Result<Vec<Vec<usize>>> {
    let mut keys = BTreeMap::new();
    for (index, draft) in drafts.iter().enumerate() {
        if let Some(key) = &draft.key
            && keys.insert(key.as_str(), index).is_some()
        {
            refuse!("这一批里有两个 {key}");
        }
    }
    let mut edges = BTreeMap::new();
    for (index, draft) in drafts.iter().enumerate() {
        let mut within = BTreeSet::new();
        for key in &draft.upstream_keys {
            match keys.get(key.as_str()) {
                Some(index) => within.insert(*index),
                None => refuse!("depends_on_keys 里的 {key} 不在这一批里"),
            };
        }
        edges.insert(index, within.into_iter().collect::<Vec<_>>());
    }
    if let Some(cycle) = rules::cycle(&edges) {
        let name = |index: &usize| drafts[*index].key.clone().unwrap_or_default();
        refuse!("依赖成环了：{}", chain(cycle.iter().map(name)));
    }
    Ok(edges.into_values().collect())
}

fn chain(path: impl Iterator<Item = String>) -> String {
    path.collect::<Vec<_>>().join(" → ")
}

/// agent 要删除了：它名下的不再有 owner 和指派，时间线留着。要先确认它的会话都歇着。
pub fn release_agent(tx: &Transaction, agent: AgentId) -> Result<()> {
    store::forget_worker(tx, agent)?;
    for issue in store::all(tx)?.into_values() {
        let assigned = issue.assignee == Some(Assignee::Agent(agent));
        let owned = issue.owner == Some(agent);
        if !assigned && !owned {
            continue;
        }
        let after = Issue {
            assignee: issue.assignee.filter(|_| !assigned),
            owner: issue.owner.filter(|_| !owned),
            ..issue.clone()
        };
        store::save(tx, &after)?;
        if owned {
            store::append(tx, issue.id, &Actor::Platform, Activity::Owner { from: issue.owner, to: None })?;
        }
        if assigned {
            store::append(tx, issue.id, &Actor::Platform, Activity::Assignee { from: issue.assignee, to: None })?;
        }
    }
    Ok(())
}
