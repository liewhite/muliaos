//! 会话在等的事：后台命令、委派出去的 thread、约好的唤醒。等到了，结果作为一条消息投给它，它接着做。

use anyhow::Result;
use muliao_protocol::{CallId, Limit, Shell, Streams};
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::MutexGuard;
use tokio::task::AbortHandle;
use tokio::time::{Duration, sleep};

use super::{Asked, Mail, Origin, Progress, SessionId, Sessions, State, store};
use crate::agents;
use crate::db::{After, json, now};
use crate::execution::{self, Call, Request, SubmitError};
use crate::refuse;
use crate::tools::{self, Answer, Ask, Output};

/// 在等什么。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum What {
    /// 后台命令
    Job { call: CallId, command: String, log: String },
    /// 委派的 thread 做完，把回答交回来
    Thread { session: SessionId, agent: String, name: String },
    /// 到时间
    Wake { note: String },
}

/// 编号在一份数据里唯一，后台命令的编号就是它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub id: i64,
    pub session: SessionId,
    pub what: What,
    /// 从什么时候起，Unix 毫秒
    pub since: i64,
    /// 什么时候唤醒，或投下一次检查
    pub due: Option<i64>,
    every: Option<i64>,
}

const COLUMNS: &str = "id, session_id, what, created_at, due, every FROM wait";

fn select(tx: &Transaction, clause: &str, args: impl rusqlite::Params) -> Result<Vec<Wait>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} {clause}"))?;
    let rows = stmt.query_map(args, |r| {
        Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
    })?;
    rows.map(|row| {
        let (id, session, what, since, due, every) = row?;
        Ok(Wait { id, session: session.parse()?, what: json(&what)?, since, due, every })
    })
    .collect()
}

fn insert(tx: &Transaction, session: SessionId, what: &What, due: Option<i64>, every: Option<i64>) -> Result<i64> {
    let on = match what {
        What::Thread { session, .. } => Some(session.to_string()),
        What::Job { .. } | What::Wake { .. } => None,
    };
    tx.execute(
        "INSERT INTO wait (session_id, what, on_session, every, due, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (session.to_string(), serde_json::to_string(what)?, on, every, due, now()),
    )?;
    Ok(tx.last_insert_rowid())
}

/// 不等了；本来就没在等是 false。
fn remove(tx: &Transaction, id: i64) -> Result<bool> {
    Ok(tx.execute("DELETE FROM wait WHERE id = ?1", [id])? == 1)
}

/// 它在等的。
pub fn of(tx: &Transaction, session: SessionId) -> Result<Vec<Wait>> {
    select(tx, "WHERE session_id = ?1 ORDER BY id", [session.to_string()])
}

pub fn find(tx: &Transaction, id: i64) -> Result<Option<Wait>> {
    Ok(select(tx, "WHERE id = ?1", [id])?.pop())
}

/// 隔多久投一次检查，从现在起。
#[derive(Debug, Clone, Copy)]
pub struct Beat(i64);

impl Beat {
    /// 秒；太密的当作 10 秒。
    pub fn every(seconds: f64) -> Self {
        Self((seconds.clamp(10.0, 30.0 * 86_400.0) * 1000.0) as i64)
    }
}

/// 后台命令的结果里最多带多少字节的输出；全部的在日志里。
const ENDING: usize = 4000;
/// 检查里最多带多少字最近的输出。
const RECENT: usize = 1500;
/// 读不了库、提交不了时隔多久再来。
const AGAIN: Duration = Duration::from_secs(10);

impl Sessions {
    /// 在后台跑一条命令，返回告诉模型的话。命令写在 `request` 里，怎么收输出由这里定。
    pub fn start_job(
        &self,
        tx: &Transaction,
        session: SessionId,
        request: Request<Shell>,
        label: &str,
        beat: Option<Beat>,
    ) -> Result<(Output, After)> {
        let call = Call::new();
        let log = log(call.id());
        let what = What::Job { call: call.id(), command: first_line(label), log: log.clone() };
        let id = insert(tx, session, &what, beat.map(|Beat(every)| now() + every), beat.map(|b| b.0))?;
        let operation = Shell {
            timeout_ms: None,
            output_limit: Limit::try_from(ENDING).expect("well below the protocol limit"),
            streams: Streams::Logged { output: log.clone(), errors: None },
            ..request.operation
        };
        let notice = match self.engine().execution.submit(tx, call, Request { operation, ..request }) {
            Ok(notice) => notice,
            Err(SubmitError::NoSuchClient) => refuse!("工作目录所在的客户端已经被移除"),
            Err(SubmitError::TooLarge(_)) => refuse!("命令太长"),
            Err(SubmitError::Internal(e)) => return Err(e),
        };
        let me = self.clone();
        let text = format!(
            "已在后台运行，任务号 {id}；输出写进 {log}。结束时退出码和最后的输出会作为消息回到这里，\
             期间这个会话处于等待中，可以先结束这一轮回答。"
        );
        let after = After::new(move || {
            me.follow(id, call);
            me.0.clock.notify_one();
        });
        Ok((Output::ok(text), after.and(notice.into())))
    }

    /// 等后台命令的结局，投给会话。
    fn follow(&self, id: i64, call: Call<Shell>) {
        let me = self.clone();
        let following = self.0.runtime.spawn(async move {
            while let Err(e) = me.job_ended(id, call).await {
                tracing::error!(id, "follow a background job: {e:#}");
                sleep(AGAIN).await;
            }
            me.following().remove(&id);
        });
        self.following().insert(id, following.abort_handle());
    }

    fn following(&self) -> MutexGuard<'_, HashMap<i64, AbortHandle>> {
        self.0.following.lock().expect("no code panics while holding the followed jobs")
    }

    async fn job_ended(&self, id: i64, call: Call<Shell>) -> Result<()> {
        let text = match self.engine().execution.wait(call).await {
            Ok(settled) => tools::shell_output(settled).text,
            // 刚被停掉：执行领域已经忘了它
            Err(_) if self.0.db.read(move |tx| find(tx, id)).await?.is_none() => return Ok(()),
            Err(e) => return Err(e),
        };
        let me = self.clone();
        let end = move |tx: &Transaction| {
            let Some(Wait { session, what, .. }) = find(tx, id)? else { return Ok(((), After::default())) };
            execution::release(tx, call.id())?;
            let What::Job { command, log, .. } = what else { return Ok(((), After::default())) };
            let text = format!("后台任务 {id} 结束了（{command}）。\n{text}\n全部输出在 {log}");
            Ok(((), me.fulfil(tx, id, session, Mail::other(Origin::Job, job(id), text))?))
        };
        self.0.db.write_after(end).await
    }

    /// 等到了：不再等，结果投给它。
    fn fulfil(&self, tx: &Transaction, id: i64, session: SessionId, mail: Mail) -> Result<After> {
        match remove(tx, id)? {
            true => self.deliver(tx, session, &mail),
            false => Ok(After::default()),
        }
    }

    /// 结束一个后台命令；它的结局照常投给发起的会话。只能管自己会话里的。
    pub(super) async fn kill_job(&self, session: SessionId, id: i64) -> Result<Option<Wait>> {
        let found = self.0.db.read(move |tx| find(tx, id)).await?.filter(|w| w.session == session);
        let Some(Wait { what: What::Job { call, .. }, .. }) = &found else { return Ok(None) };
        match self.engine().execution.cancel(*call).await {
            Ok(()) => Ok(found),
            // 刚好自己结束了：执行领域已经忘了它
            Err(_) if self.0.db.read(move |tx| find(tx, id)).await?.is_none() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 约一个时间叫醒它；一个会话只有一个，再约就替换。None：取消。返回之前约的。
    pub(super) fn wake_at(
        &self,
        tx: &Transaction,
        session: SessionId,
        at: Option<(i64, String)>,
    ) -> Result<(bool, After)> {
        let old = of(tx, session)?.into_iter().find(|w| matches!(w.what, What::Wake { .. }));
        let had = old.map(|w| remove(tx, w.id)).transpose()?.is_some();
        if let Some((due, note)) = at {
            insert(tx, session, &What::Wake { note }, Some(due), None)?;
        }
        let me = self.clone();
        Ok((had, After::new(move || me.0.clock.notify_one())))
    }

    /// 等一个 thread 做完。
    pub(super) fn await_thread(
        &self,
        tx: &Transaction,
        session: SessionId,
        what: &What,
        beat: Option<Beat>,
    ) -> Result<After> {
        // 已经在等它的就接着等：它手里的都做完了才交回来
        if !of(tx, session)?.iter().any(|w| w.what == *what) {
            insert(tx, session, what, beat.map(|Beat(every)| now() + every), beat.map(|b| b.0))?;
        }
        let me = self.clone();
        Ok(After::new(move || me.0.clock.notify_one()))
    }

    /// 这个会话有了结局：交给在等它的。
    pub(super) fn answer_waiters(&self, tx: &Transaction, done: SessionId, output: &Output) -> Result<After> {
        let waiting = select(tx, "WHERE on_session = ?1 ORDER BY id", [done.to_string()])?;
        let asked = self.answer_askers(tx, done, output)?;
        let tell = |wait: Wait| match &wait.what {
            What::Thread { agent, name, .. } => {
                let text = match output.ending.is_error() {
                    true => format!("agent {agent} 的 thread「{name}」没有做完：{}", output.text),
                    false => format!("agent {agent} 的 thread「{name}」做完了，回答：\n{}", output.text),
                };
                self.fulfil(tx, wait.id, wait.session, Mail::other(Origin::Thread, thread(agent, name), text))
            }
            What::Job { .. } | What::Wake { .. } => Ok(After::default()),
        };
        Ok(asked.and(waiting.into_iter().map(tell).collect::<Result<After>>()?))
    }

    /// `ask_agent` 在等它的，答案就是那次调用的结果。
    fn answer_askers(&self, tx: &Transaction, done: SessionId, output: &Output) -> Result<After> {
        let asks = store::asks(tx, None)?.into_iter();
        let mine = asks.filter(|a| matches!(a.ask, Ask::Thread { session, .. } if session == done));
        mine.map(|Asked { session, entry, position, .. }| {
            let answer = Answer::Thread { output: output.clone() };
            store::advance(tx, entry, position, &Progress::Answered { answer })?;
            Ok(self.wake(session))
        })
        .collect()
    }

    /// 会话被停掉：它等的都放弃，后台命令结束。
    pub(super) fn abandon_waits(&self, tx: &Transaction, session: SessionId) -> Result<After> {
        let mut after = After::default();
        for Wait { id, what, .. } in of(tx, session)? {
            remove(tx, id)?;
            match what {
                What::Job { call, .. } => {
                    let (_, notice) = self.engine().execution.abandon(tx, call)?;
                    let me = self.clone();
                    let forget = After::new(move || {
                        if let Some(following) = me.following().remove(&id) {
                            following.abort();
                        }
                    });
                    after = after.and(notice.into()).and(forget);
                }
                What::Thread { .. } | What::Wake { .. } => {}
            }
        }
        Ok(after)
    }

    // ---- 到点 ----

    /// 接着等重启前在等的。
    pub(super) async fn resume_waits(&self) -> Result<()> {
        for wait in self.0.db.read(|tx| select(tx, "ORDER BY id", [])).await? {
            if let What::Job { call, .. } = wait.what {
                self.follow(wait.id, Call::restore(call));
            }
        }
        self.0.runtime.spawn(self.clone().keep_time());
        Ok(())
    }

    async fn keep_time(self) {
        loop {
            let me = self.clone();
            let next = match self.0.db.write_after(move |tx| me.due(tx)).await {
                Ok(next) => {
                    next.map_or(Duration::from_secs(3600), |at| Duration::from_millis((at - now()).max(0) as u64))
                }
                Err(e) => {
                    tracing::error!("wake the sessions that are due: {e:#}");
                    AGAIN
                }
            };
            tokio::select! {
                // 机器睡过之后单调时钟会慢，所以最多睡一分钟就再看一眼
                () = sleep(next.min(Duration::from_secs(60))) => {}
                () = self.0.clock.notified() => {}
            }
        }
    }

    /// 处理到点的，返回下一次什么时候。
    fn due(&self, tx: &Transaction) -> Result<(Option<i64>, After)> {
        let mut after = After::default();
        for wait in select(tx, "WHERE due <= ?1 ORDER BY due", [now()])? {
            if let What::Wake { note } = &wait.what {
                after = after.and(self.fulfil(
                    tx,
                    wait.id,
                    wait.session,
                    Mail::other(Origin::Wake, "你约的唤醒", note.clone()),
                )?);
                continue;
            }
            tx.execute("UPDATE wait SET due = ?2 WHERE id = ?1", (wait.id, wait.every.map(|every| now() + every)))?;
            let label = match &wait.what {
                What::Thread { agent, name, .. } => format!("定时检查（{}）", thread(agent, name)),
                What::Job { .. } | What::Wake { .. } => format!("定时检查（{}）", job(wait.id)),
            };
            // 上一次的还没看就不再投
            if !store::has_queued(tx, wait.session, &label)? {
                let text = format!("{}\n没有要做的就只回一句「{QUIET}」，不用别的话。", self.progress(tx, &wait)?);
                after = after.and(self.deliver(tx, wait.session, &Mail::other(Origin::Check, label, text))?);
            }
        }
        let next = tx.query_row("SELECT min(due) FROM wait", [], |r| r.get(0)).optional()?.flatten();
        Ok((next, after))
    }

    /// 在等的这件事到现在怎么样了。
    pub(super) fn progress(&self, tx: &Transaction, wait: &Wait) -> Result<String> {
        let minutes = (now() - wait.since) / 60_000;
        Ok(match &wait.what {
            What::Job { call, command, log } => {
                let recent = self.engine().execution.recent_output(*call).unwrap_or_default();
                let skip = recent.chars().count().saturating_sub(RECENT);
                let recent: String = recent.chars().skip(skip).collect();
                let id = wait.id;
                format!("后台任务 {id} 还在跑，{minutes} 分钟了（{command}）。全部输出在 {log}，最近的：\n{recent}")
            }
            What::Thread { session, agent, name } => {
                let now = match store::state(tx, *session)? {
                    State::Running => "在运行",
                    State::Waiting => "在等待",
                    State::Idle | State::Failed(_) => "已经停下",
                };
                let said = store::last_answer(tx, *session)?.unwrap_or_default();
                let said: String = said.chars().take(300).collect();
                format!("agent {agent} 的 thread「{name}」{now}，{minutes} 分钟了。它最近说：{said}")
            }
            What::Wake { note } => format!("约好的唤醒还没到：{note}"),
        })
    }

    /// 平台投给会话的：agent 归档了也投，它还有事没完。
    fn deliver(&self, tx: &Transaction, session: SessionId, mail: &Mail) -> Result<After> {
        store::enqueue(tx, session, mail)?;
        Ok(self.wake(session))
    }

    // ---- 委派 ----

    /// 把一件事交给 `agent` 的 thread，同名的接着聊。返回那个会话。
    pub(super) fn delegate(
        &self,
        tx: &Transaction,
        from: SessionId,
        to: &Errand,
        mail: Mail,
    ) -> Result<(SessionId, After)> {
        let Errand { agent, thread, model } = to;
        let found = store::thread(tx, from, *agent, thread)?;
        let result = match found {
            Some(session) => {
                if model.is_some() && store::model(tx, session)? != *model {
                    refuse!("thread「{thread}」已经用别的模型开过，换个名字再开");
                }
                self.post(tx, session, mail).map(|after| (session, after))
            }
            None if depth(tx, from)? >= DEEPEST => refuse!("委派已经有 {DEEPEST} 层了，这件事你自己做"),
            None => self.open(tx, *agent, model.clone(), mail),
        };
        let (session, after) = result.map_err(|e| match e {
            super::SessionError::Archived => crate::refused::Refused("这个 agent 已经归档，不接活".into()).into(),
            super::SessionError::NoSuchSession | super::SessionError::NotFailed | super::SessionError::Busy => e.into(),
            super::SessionError::Internal(e) => e,
        })?;
        if found.is_none() {
            store::set_thread(tx, session, from, thread)?;
        }
        Ok((session, after))
    }
}

/// 有没有谁用 `ask_agent` 在等 `thread`：它手里的都做完才交回，这时再问别的，两边拿到的会是同一个。
pub(super) fn is_asked(tx: &Transaction, thread: SessionId) -> Result<bool> {
    let fits = |a: &Asked| matches!(a.ask, Ask::Thread { session, .. } if session == thread);
    Ok(store::asks(tx, None)?.iter().any(fits))
}

/// 有没有会话等着它把结果投过去。
pub(super) fn is_followed(tx: &Transaction, thread: SessionId) -> Result<bool> {
    Ok(!select(tx, "WHERE on_session = ?1", [thread.to_string()])?.is_empty())
}

/// 这个会话开出的 thread。
pub fn threads(tx: &Transaction, parent: SessionId) -> Result<Vec<Thread>> {
    let line = |(session, name): (SessionId, String)| {
        let agent = agents::get(tx, store::agent(tx, session)?)?.config.name;
        let state = store::state(tx, session)?;
        Ok(Thread { session, name, agent, state })
    };
    store::threads(tx, parent)?.into_iter().map(line).collect()
}

/// 交给谁、哪个 thread。
pub(super) struct Errand {
    pub agent: agents::AgentId,
    pub thread: String,
    /// 只在新开时定
    pub model: Option<crate::models::ModelRef>,
}

/// 委派开出的一个会话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub session: SessionId,
    pub name: String,
    pub agent: String,
    pub state: State,
}

/// 委派最多套几层：防止互相委派个没完。
const DEEPEST: usize = 5;

fn depth(tx: &Transaction, mut session: SessionId) -> Result<usize> {
    let mut depth = 0;
    while let Some(parent) = store::parent(tx, session)? {
        (session, depth) = (parent, depth + 1);
    }
    Ok(depth)
}

/// 定时检查时没事可做就这么回，页面把它收起来。
pub const QUIET: &str = "继续等";

/// 不放在工作目录里，免得弄脏它。
fn log(call: CallId) -> String {
    format!("~/.cache/muliao/jobs/{call}.log")
}

fn job(id: i64) -> String {
    format!("后台任务 {id}")
}

fn thread(agent: &str, name: &str) -> String {
    format!("委派给 {agent} 的 thread「{name}」")
}

/// 第一行有字的，截短。
fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().chars().take(200).collect()
}
