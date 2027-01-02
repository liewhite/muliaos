//! 触发器：到点、到时刻或有了事件，就给 agent 开一个新会话。设计见 docs/rewrite.md「触发器」。
//!
//! 每个启用着的触发器有一个任务照看（[`runner`]、[`stream`]）。任务手里不留要紧的东西：到期时刻、常驻命令读到哪里、
//! 攒着的事件都在库里，开会话和推进它们在同一个事务，所以重启之后接着来，不会漏也不会重。

mod check;
mod how;
mod runner;
mod store;
mod stream;
pub mod tools;

use std::fmt;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, ensure};
use jiff::tz::TimeZone;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use ts_rs::TS;
use uuid::Uuid;

use crate::agents::{self, Agent, AgentId};
use crate::db::{After, Db, now};
use crate::execution::Execution;
use crate::notices::{self, Notice, Notices, Target};
use crate::refuse;
use crate::sessions::{self, Mail, Origin, SessionError, SessionId, Sessions};
use crate::vault::{self, Purpose, Vault};
use check::Verdict;
pub use how::{Check, FireWhen, How};
pub use store::SCHEMA;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TriggerId(Uuid);

impl From<i64> for TriggerId {
    /// 旧系统的编号。
    fn from(id: i64) -> Self {
        Self(Uuid::from_u128(id as u128))
    }
}

impl fmt::Display for TriggerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for TriggerId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub id: TriggerId,
    pub name: String,
    /// 给谁开会话，检查和常驻命令也以它的身份、在它的工作目录里跑
    pub agent: AgentId,
    pub prompt: String,
    pub how: How,
    pub phase: Phase,
    /// 有人改过几次
    revision: i64,
    /// 上一次开的会话没做完，连续跳过了几次
    pub skipped: i64,
    pub last_session: Option<SessionId>,
    /// Unix 毫秒
    pub last_fired: Option<i64>,
    /// 前置检查上一次的输出，只有「变了才触发」的有
    baseline: Option<String>,
    pub fault: Option<Fault>,
    stream: stream::Progress,
    /// 已经为哪个挡路的会话告诉过用户
    warned: Option<SessionId>,
}

/// 从旧系统搬来的。没有「启用着」这一种：搬来的都要用户再打开。
pub struct Past {
    pub id: TriggerId,
    pub name: String,
    pub agent: AgentId,
    pub prompt: String,
    pub how: How,
    /// 已经过去了的一次性触发器：什么时候结束的，没触发的话是为什么
    pub finished: Option<(i64, Option<String>)>,
    pub skipped: i64,
    pub last_session: Option<SessionId>,
    pub last_fired: Option<i64>,
    pub baseline: Option<String>,
    pub fault: Option<Fault>,
}

pub fn restore(tx: &Transaction, past: Past) -> Result<()> {
    let Past { id, name, agent, prompt, how, finished, skipped, last_session, last_fired, baseline, fault } = past;
    let phase = finished.map_or(Phase::Off, |(at, missed)| Phase::Finished { at, missed });
    let (revision, stream, warned) = (0, stream::Progress::default(), None);
    let trigger = Trigger {
        id,
        name,
        agent,
        prompt,
        how,
        phase,
        revision,
        skipped,
        last_session,
        last_fired,
        baseline,
        fault,
        stream,
        warned,
    };
    store::save(tx, &trigger)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Phase {
    Off,
    On {
        /// 什么时候到期，Unix 毫秒；常驻流没有
        #[ts(type = "number | null")]
        next: Option<i64>,
    },
    /// 只触发一次的，已经过去了。`missed`：没有触发，为什么
    Finished {
        #[ts(type = "number")]
        at: i64,
        missed: Option<String>,
    },
}

/// 前置检查或常驻命令出了错，恢复正常就清掉。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Fault {
    pub error: String,
    /// 从什么时候起，Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
}

pub struct New {
    pub name: String,
    pub agent: AgentId,
    pub prompt: String,
    pub how: How,
    pub enabled: bool,
}

/// 只改给出的。
#[derive(Default)]
pub struct Patch {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub how: Option<How>,
    pub enabled: Option<bool>,
}

/// 触发一次的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fired {
    Started(SessionId),
    /// 检查说没事
    Quiet(&'static str),
    /// 该触发却没成，为什么
    Missed(String),
}

/// 这次为什么触发。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Occasion {
    /// 到期了：做成没做成，都要推进到下一次
    Due,
    /// 有人点了立即运行：不动到期时刻，出错只告诉这个人
    Manual,
}

#[derive(Clone)]
pub struct Triggers(Arc<Inner>);

struct Inner {
    db: Db,
    sessions: Sessions,
    notices: Notices,
    vault: Vault,
    timezone: TimeZone,
    /// [`Triggers::start`] 之后才有
    execution: OnceLock<Execution>,
    /// 有触发器改过
    changed: Notify,
    /// 写线程上也要能开任务
    runtime: tokio::runtime::Handle,
}

impl Triggers {
    /// 还没开始触发，要等 [`Self::start`]。要在 tokio 里调。
    pub fn new(db: Db, sessions: Sessions, notices: Notices, vault: Vault, timezone: TimeZone) -> Self {
        let (execution, changed) = (OnceLock::new(), Notify::new());
        let runtime = tokio::runtime::Handle::current();
        Self(Arc::new(Inner { db, sessions, notices, vault, timezone, execution, changed, runtime }))
    }

    /// 开始照看，先补上停机期间到期的。只能一次。
    pub fn start(&self, execution: Execution) -> Result<()> {
        ensure!(self.0.execution.set(execution).is_ok(), "the triggers have already started");
        tokio::spawn(self.clone().supervise());
        Ok(())
    }

    fn execution(&self) -> &Execution {
        self.0.execution.get().expect("triggers only run after they start")
    }

    pub fn timezone(&self) -> &TimeZone {
        &self.0.timezone
    }

    // ---- 看和改，都在调用方的事务里 ----

    pub fn all(&self, tx: &Transaction) -> Result<Vec<Trigger>> {
        store::all(tx)
    }

    pub fn named(&self, tx: &Transaction, name: &str) -> Result<Trigger> {
        match store::named(tx, name)? {
            Some(trigger) => Ok(trigger),
            None => {
                let names: Vec<_> = store::all(tx)?.into_iter().map(|t| t.name).collect();
                refuse!("没有叫 {name} 的触发器。现有：{}", names.join("、"))
            }
        }
    }

    pub fn get(&self, tx: &Transaction, id: TriggerId) -> Result<Trigger> {
        match store::find(tx, id)? {
            Some(trigger) => Ok(trigger),
            None => refuse!("这个触发器已经删除"),
        }
    }

    pub fn create(&self, tx: &Transaction, New { name, agent, prompt, how, enabled }: New) -> Result<(Trigger, After)> {
        let Agent { archived, config, .. } = agents::get(tx, agent)?;
        if archived {
            refuse!("{} 已经归档，不接新活", config.name);
        }
        let how = self.check(tx, agent, how)?;
        let trigger = Trigger {
            id: TriggerId(Uuid::new_v4()),
            name: name.trim().into(),
            agent,
            prompt,
            phase: if enabled { self.armed(&how)? } else { Phase::Off },
            how,
            revision: 0,
            skipped: 0,
            last_session: None,
            last_fired: None,
            baseline: None,
            fault: None,
            stream: Default::default(),
            warned: None,
        };
        self.save(tx, &trigger)?;
        Ok((trigger, self.wake()))
    }

    /// 改了怎么触发、或者停用：常驻命令结束，攒着的事件丢掉。
    pub fn update(&self, tx: &Transaction, id: TriggerId, patch: Patch) -> Result<(Trigger, After)> {
        let mut trigger = self.get(tx, id)?;
        if let Phase::Finished { .. } = trigger.phase {
            refuse!("{} 已经结束，要再做就新建一个", trigger.name);
        }
        trigger.revision += 1;
        trigger.name = patch.name.map_or(trigger.name, |name| name.trim().into());
        trigger.prompt = patch.prompt.unwrap_or(trigger.prompt);
        // 一直是启用的，不改怎么触发就不动到期时刻
        let how =
            patch.how.filter(|how| *how != trigger.how).map(|how| self.check(tx, trigger.agent, how)).transpose()?;
        let (was_on, rewired) = (trigger.phase != Phase::Off, how.is_some());
        let on = patch.enabled.unwrap_or(was_on);
        let mut after = self.wake();
        if let Some(how) = how {
            (trigger.how, trigger.baseline, trigger.fault) = (how, None, None);
        }
        if on != was_on || rewired {
            trigger.phase = if on { self.armed(&trigger.how)? } else { Phase::Off };
            trigger.skipped = 0;
            after = after.and(trigger.stream.end(tx, self.execution())?);
        }
        self.save(tx, &trigger)?;
        Ok((trigger, after))
    }

    /// 它开过的会话留着。
    pub fn remove(&self, tx: &Transaction, id: TriggerId) -> Result<After> {
        let mut trigger = self.get(tx, id)?;
        self.forget(tx, &mut trigger)
    }

    /// agent 要删除了：它的触发器全部删掉。
    pub fn release_agent(&self, tx: &Transaction, agent: AgentId) -> Result<After> {
        store::of_agent(tx, agent)?.iter_mut().map(|trigger| self.forget(tx, trigger)).collect()
    }

    fn forget(&self, tx: &Transaction, trigger: &mut Trigger) -> Result<After> {
        let ended = trigger.stream.end(tx, self.execution())?;
        store::remove(tx, trigger.id)?;
        notices::forget(tx, &Target::Trigger(trigger.id.0))?;
        Ok(self.wake().and(ended).and(self.sweep(tx, trigger)?))
    }

    fn check(&self, tx: &Transaction, agent: AgentId, how: How) -> Result<How> {
        let how = how.checked(now(), &self.0.timezone)?;
        vault::check(tx, agent, how.secrets(), Purpose::Command)?;
        Ok(how)
    }

    /// 从现在起等下一次：停用期间错过的不补。
    fn armed(&self, how: &How) -> Result<Phase> {
        let next = how.next(now(), &self.0.timezone)?;
        if next.is_some_and(|at| at <= now()) {
            refuse!("它的时刻已经过去了，先改到将来");
        }
        Ok(Phase::On { next })
    }

    fn save(&self, tx: &Transaction, trigger: &Trigger) -> Result<()> {
        let name = &trigger.name;
        if name.is_empty() || name.chars().count() > 64 || name.contains(char::is_control) {
            refuse!("触发器名要有 1 到 64 个字");
        }
        if trigger.prompt.trim().is_empty() {
            refuse!("prompt 不能为空：每次触发都是一个新会话，它只看得到这段话");
        }
        store::save(tx, trigger)
    }

    fn wake(&self) -> After {
        let me = self.clone();
        After::new(move || me.0.changed.notify_one())
    }

    // ---- 触发 ----

    pub async fn find(&self, name: String) -> Result<TriggerId> {
        let me = self.clone();
        self.0.db.read(move |tx| Ok(me.named(tx, &name)?.id)).await
    }

    /// 立即运行的第一步：能不能跑、检查怎么说。没有副作用，之后在事务里 [`Self::run`]。
    pub async fn try_now(&self, id: TriggerId) -> Result<Attempt> {
        let me = self.clone();
        let look = move |tx: &Transaction| {
            let trigger = me.get(tx, id)?;
            if let Phase::Finished { .. } = trigger.phase {
                refuse!("{} 已经结束，要再做就新建一个", trigger.name);
            }
            if let Some(why) = blocked(tx, &trigger)? {
                refuse!("{why}");
            }
            let agent = agents::get(tx, trigger.agent)?;
            if agent.archived {
                refuse!("{ARCHIVED}");
            }
            Ok((trigger, agent))
        };
        let (trigger, agent) = self.0.db.read(look).await?;
        if trigger.how.check().is_some() && !self.execution().is_online(agent.config.workspace.client) {
            refuse!("它的工作目录所在的客户端不在线，前置检查跑不了");
        }
        let verdict = self.verdict(&trigger, &agent).await?;
        Ok(Attempt { trigger, verdict })
    }

    pub fn run(&self, tx: &Transaction, Attempt { trigger, verdict }: Attempt) -> Result<(Fired, After)> {
        self.conclude(tx, &trigger, Occasion::Manual, verdict)
    }

    async fn verdict(&self, trigger: &Trigger, agent: &Agent) -> Result<Verdict> {
        let Some(check) = trigger.how.check() else { return Ok(Verdict::ALWAYS) };
        let (execution, vault) = (self.execution(), &self.0.vault);
        check::run(execution, vault, agent.id, &agent.config.workspace, check, trigger.baseline.as_deref()).await
    }

    /// 照检查的结论开会话、记下结果，并推进到下一次：全在一个事务里，所以一次到期正好算一次。
    /// `seen`：检查时看到的触发器，此后有人改过的话这次就作废。
    fn conclude(
        &self,
        tx: &Transaction,
        seen: &Trigger,
        occasion: Occasion,
        verdict: Verdict,
    ) -> Result<(Fired, After)> {
        let Some(mut trigger) = store::find(tx, seen.id)?.filter(|t| t.revision == seen.revision) else {
            return Ok((Fired::Missed("这期间它被改过或删掉了，这次不算".into()), After::default()));
        };
        // 检查期间别处已经触发了一次（立即运行）：到期的这次照「上一次没做完」处理，由照看它的任务再看一遍
        if let Some(why) = blocked(tx, &trigger)? {
            return Ok((Fired::Missed(why), After::default()));
        }
        // 检查期间别处已经做完一次：结论是拿旧的输出比出来的
        if (&trigger.baseline, trigger.last_session) != (&seen.baseline, seen.last_session) {
            return Ok((Fired::Missed("这期间它已经检查或触发过一次，这次不算".into()), After::default()));
        }
        trigger.skipped = 0;
        let mut after = After::default();
        let fired = match verdict {
            Verdict::Quiet => Fired::Quiet("检查说没事"),
            Verdict::Baseline(output) => {
                trigger.baseline = Some(output);
                Fired::Quiet("第一次检查，只记下了输出")
            }
            Verdict::Fire { event, baseline } => {
                let (fired, wake) = self.open(tx, &mut trigger, event.as_deref())?;
                // 没开成的，下次还算变了
                if let Fired::Started(_) = fired {
                    trigger.baseline = baseline.or(trigger.baseline);
                }
                after = wake;
                fired
            }
            Verdict::Broken(why) => {
                if occasion == Occasion::Due && matches!(trigger.how, How::Schedule { .. }) {
                    after = self.broke(tx, &mut trigger, &why)?;
                }
                Fired::Missed(format!("前置检查出错：{why}"))
            }
        };
        // 常驻流的故障说的是它的命令，和这次运行无关
        if trigger.how.check().is_some() && !matches!(fired, Fired::Missed(_)) {
            trigger.fault = None;
        }
        if occasion == Occasion::Due {
            let missed = match &fired {
                Fired::Missed(why) => Some(why.clone()),
                Fired::Quiet(why) => Some(why.to_string()),
                Fired::Started(_) => None,
            };
            trigger.phase = self.advanced(&trigger.how, missed)?;
            if let Fired::Missed(why) = &fired {
                after = after.and(self.missed(tx, &trigger, why)?);
            }
        }
        store::save(tx, &trigger)?;
        Ok((fired, after))
    }

    /// 到期的这次过去了。
    fn advanced(&self, how: &How, missed: Option<String>) -> Result<Phase> {
        Ok(match how {
            How::Once { .. } => Phase::Finished { at: now(), missed },
            How::Schedule { .. } | How::Stream { .. } => Phase::On { next: how.next(now(), &self.0.timezone)? },
        })
    }

    /// 到期了却没做成。只触发一次的不会再来，告诉用户；别的下次还有。
    fn missed(&self, tx: &Transaction, trigger: &Trigger, why: &str) -> Result<After> {
        match trigger.how {
            How::Once { .. } => {
                let title = format!("触发器「{}」到点了，但没做", trigger.name);
                self.tell_user(tx, title, format!("{why}。它只触发一次，不会再补。"), page(trigger))
            }
            How::Schedule { .. } | How::Stream { .. } => Ok(After::default()),
        }
    }

    /// 挡路的会话停在那里不动了，告诉用户去看看，只说一次（由调用方存）。
    fn warn(&self, tx: &Transaction, trigger: &mut Trigger) -> Result<After> {
        let (Way::Stuck, Some(last)) = (way(tx, trigger)?, trigger.last_session) else { return Ok(After::default()) };
        trigger.warned = Some(last);
        let then = match trigger.how {
            How::Schedule { .. } => "它做完之前，到点的都会跳过",
            How::Once { .. } => "它做完之后才会触发",
            How::Stream { .. } => "它做完之前，新的事件都攒着",
        };
        let title = format!("触发器「{}」被挡住了", trigger.name);
        self.tell_user(tx, title, format!("上一次开的会话很久没有进展，也没做完。{then}。"), Target::Session(last))
    }

    fn tell_user(&self, tx: &Transaction, title: String, body: String, target: Target) -> Result<After> {
        self.0.notices.send(tx, Notice { title, body, target, review: false })
    }

    /// 开一个新会话，记在触发器上（由调用方存）。
    fn open(&self, tx: &Transaction, trigger: &mut Trigger, event: Option<&str>) -> Result<(Fired, After)> {
        let text = match event {
            Some(event) => format!("{}\n\n<event>\n{event}\n</event>", trigger.prompt),
            None => trigger.prompt.clone(),
        };
        match self.0.sessions.open(tx, trigger.agent, None, mail(trigger, text)) {
            Ok((session, after)) => {
                (trigger.last_session, trigger.last_fired) = (Some(session), Some(now()));
                Ok((Fired::Started(session), after))
            }
            Err(SessionError::Archived) => Ok((Fired::Missed(ARCHIVED.into()), After::default())),
            Err(e @ (SessionError::NoSuchSession | SessionError::NotFailed | SessionError::Busy)) => Err(e.into()),
            Err(SessionError::Internal(e)) => Err(e),
        }
    }

    /// 记下它的脚本出了错（由调用方存）。从正常变成出错时开一个会话让 agent 去修，只开一次。
    fn broke(&self, tx: &Transaction, trigger: &mut Trigger, error: &str) -> Result<After> {
        let since = trigger.fault.as_ref().map(|fault| fault.at);
        trigger.fault = Some(Fault { error: error.into(), at: since.unwrap_or_else(now) });
        if since.is_some() {
            return Ok(After::default());
        }
        let what = match trigger.how {
            How::Schedule { .. } | How::Once { .. } => "前置检查出错了。修好后可以用 trigger_run 试一次",
            How::Stream { .. } => {
                "常驻命令一直退出，平台会接着重起它。改了它用到的脚本后不用管，改命令用 trigger_update"
            }
        };
        let text = format!(
            "触发器「{}」的{what}。恢复正常后这个故障会自动清掉。\n\n{error}\n\n请查明原因并修好。",
            trigger.name
        );
        match self.0.sessions.open(tx, trigger.agent, None, mail(trigger, text)) {
            Ok((_, after)) => Ok(after),
            // 没有 agent 能修，只能告诉用户
            Err(SessionError::Archived) => {
                let title = format!("触发器「{}」出了故障", trigger.name);
                self.tell_user(tx, title, format!("{ARCHIVED}，没有人去修。\n{error}"), page(trigger))
            }
            Err(e @ (SessionError::NoSuchSession | SessionError::NotFailed | SessionError::Busy)) => Err(e.into()),
            Err(SessionError::Internal(e)) => Err(e),
        }
    }
}

/// 立即运行走到一半：检查完了，还没开会话。
pub struct Attempt {
    trigger: Trigger,
    verdict: Verdict,
}

const ARCHIVED: &str = "它的 agent 已经归档";

fn page(trigger: &Trigger) -> Target {
    Target::Trigger(trigger.id.0)
}

fn mail(trigger: &Trigger, text: String) -> Mail {
    Mail::other(Origin::Trigger, format!("触发器 {}", trigger.name), text)
}

/// 上一次开的会话还没做完，不能再开。
fn blocked(tx: &Transaction, trigger: &Trigger) -> Result<Option<String>> {
    Ok(match way(tx, trigger)? {
        Way::Blocked | Way::Stuck => Some("上一次开的会话还没做完".into()),
        Way::Clear => None,
    })
}

/// 能不能开下一个会话。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Clear,
    /// 上一次开的还没做完
    Blocked,
    /// 不但没做完，还半天没动静，而且没告诉过用户
    Stuck,
}

/// 挡路的会话多久没有存下东西，就当它在等什么，而不是在干活。
const QUIET: i64 = 10 * 60 * 1000;

fn way(tx: &Transaction, trigger: &Trigger) -> Result<Way> {
    Ok(match trigger.last_session {
        Some(last) if sessions::is_busy(tx, last)? => {
            let quiet = now() - sessions::last_active(tx, last)? >= QUIET;
            if quiet && trigger.warned != Some(last) { Way::Stuck } else { Way::Blocked }
        }
        Some(_) | None => Way::Clear,
    })
}
