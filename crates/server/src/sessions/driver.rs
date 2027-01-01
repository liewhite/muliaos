//! 一个会话的驱动：反复看库里的情况，做下一步。
//!
//! 有事做的会话恰好有一个驱动，它独占这个会话的推进；停止也是交给它做的。每一步的结果在一个事务里存好，
//! 所以步骤中途可以随时丢掉：交出去的事务照样做完，没交出去的当没发生，重启后从库里的情况接着做。

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures_util::FutureExt;
use futures_util::future::join_all;
use rusqlite::Transaction;
use tokio::sync::{Notify, oneshot};
use tokio::time::{Instant, sleep};

use super::timeline::{self, Open, Step};
use super::{
    Body, Changed, Doing, End, Ended, Entry, Live, Progress, Reply, SessionId, Sessions, State, is_working, prompt,
    store,
};
use crate::agents::access::{Action, Permissions};
use crate::agents::{self, Agent};
use crate::db::After;
use crate::mcp::Offers;
use crate::models::{self, ModelError, ModelRef, Part, Stop, ToolCall, Turn};
use crate::refused::{self, Refused};
use crate::tools::{Context, Order, Output, Plan, Problem, Submitted, Tool};

/// 一时的失败，第一次等多久再试，以后翻倍。
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);
/// 一直不行，多久后算失败。
const GIVE_UP: Duration = Duration::from_secs(30 * 60);

/// 一个会话的驱动。
#[derive(Default)]
pub struct Slot {
    /// 又有了新情况：停手之前要再看一眼库
    again: bool,
    /// 等着它停下的人
    stops: Vec<oneshot::Sender<Result<()>>>,
    halt: Arc<Notify>,
}

/// 做完一步之后。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Did {
    Something,
    Nothing,
}

/// 一步没做成。
struct Trouble {
    error: anyhow::Error,
    /// 记下失败之后。请求模型、执行工具失败了，期间来的消息还要处理；连开始都开始不了的，再看一眼也一样，
    /// 歇下等新情况，不然会一直空转
    then: Did,
}

/// 库里没有，只在这一步里要用的。
struct Ready {
    agent: Agent,
    permissions: Permissions,
    model: ModelRef,
    system: String,
    /// 固定的那些之外，这次运行开始时定下的
    mcp_tools: Vec<Tool>,
    visible: Vec<Entry>,
}

impl Sessions {
    /// 库里有了新情况。
    pub(super) fn kick(&self, id: SessionId) {
        self.drive(id, |_| ());
    }

    /// 让驱动停下手里的，停好后回话。
    pub(super) fn halt(&self, id: SessionId, reply: oneshot::Sender<Result<()>>) {
        self.drive(id, |slot| {
            slot.stops.push(reply);
            slot.halt.notify_one();
        });
    }

    /// 还没 [`Self::start`] 就先不管：开始时会把有事做的都叫醒。
    fn drive(&self, id: SessionId, tell: impl FnOnce(&mut Slot)) {
        if self.0.engine.get().is_none() {
            return;
        }
        self.drivers(|drivers| {
            let new = !drivers.contains_key(&id);
            let slot = drivers.entry(id).or_default();
            slot.again = true;
            tell(slot);
            if new {
                self.0.runtime.spawn(self.clone().run(id, slot.halt.clone()));
            }
        });
    }

    fn drivers<T>(&self, with: impl FnOnce(&mut std::collections::HashMap<SessionId, Slot>) -> T) -> T {
        with(&mut self.0.drivers.lock().expect("no code panics while holding the drivers"))
    }

    async fn run(self, id: SessionId, halt: Arc<Notify>) {
        loop {
            let stops = self.drivers(|d| {
                let slot = d.get_mut(&id).expect("only the driver removes its slot");
                slot.again = false;
                std::mem::take(&mut slot.stops)
            });
            if !stops.is_empty() {
                let stopped = self.stopped(id).await.map_err(|e| format!("{e:#}"));
                for reply in stops {
                    let _ = reply.send(stopped.clone().map_err(anyhow::Error::msg));
                }
            }
            let step = tokio::select! {
                biased;
                () = halt.notified() => continue,
                step = AssertUnwindSafe(self.step(id)).catch_unwind() => step,
            };
            let did = match step.unwrap_or_else(|_| Err(panicked())) {
                Ok(did) => did,
                Err(trouble) => self.failed(id, trouble).await,
            };
            let rest = self.drivers(|d| match did {
                Did::Something => false,
                Did::Nothing if d[&id].again || !d[&id].stops.is_empty() => false,
                Did::Nothing => {
                    d.remove(&id);
                    true
                }
            });
            if rest {
                return;
            }
        }
    }

    /// 出错停下。连这都存不进库就只能放手：库里还是运行中，重启后接着做。
    async fn failed(&self, id: SessionId, Trouble { error, then }: Trouble) -> Did {
        tracing::warn!(%id, "the session failed: {error:#}");
        let error = format!("{error:#}");
        let me = self.clone();
        let fail = move |tx: &Transaction| {
            // 期间来了新消息，马上开始下一次：这次的失败只留在时间线上
            if then == Did::Something && store::situation(tx, id)?.queued {
                store::append(tx, id, &Body::Notice { text: format!("上一次运行失败了：{error}") }, &[])?;
                store::set_state(tx, id, &State::Idle)?;
                return Ok(After::default());
            }
            store::set_state(tx, id, &State::Failed(error.clone()))?;
            me.ended(tx, id, Ended::Failed(error))
        };
        match self.settle(id, fail).await {
            Ok(()) => then,
            Err(e) => {
                tracing::error!(%id, "record the failure: {e:#}");
                Did::Nothing
            }
        }
    }

    async fn step(&self, id: SessionId) -> Result<Did, Trouble> {
        let stuck = |error| Trouble { error, then: Did::Nothing };
        let go_on = |error| Trouble { error, then: Did::Something };
        let situation = self.0.db.read(move |tx| store::situation(tx, id)).await.map_err(stuck)?;
        match timeline::next(&situation) {
            Step::Rest => return Ok(Did::Nothing),
            Step::Begin => self.begin(id).await.map_err(stuck)?,
            Step::Call => self.call_tools(id).await.map_err(go_on)?,
            Step::Ask => self.ask(id).await.map_err(go_on)?,
        }
        Ok(Did::Something)
    }

    async fn begin(&self, id: SessionId) -> Result<()> {
        let agent = self.0.db.read(move |tx| store::agent(tx, id)).await?;
        let Offers { tools, problems } = self.engine().mcp.offers(agent, &self.engine().execution).await?;
        let now = jiff::ZonedDateTime::now().with_time_zone(self.0.timezone.clone());
        let context = prompt::context(&now, &problems);
        let begin = move |tx: &Transaction| {
            let system = prompt::system(tx, &agents::get(tx, store::agent(tx, id)?)?)?;
            store::append(tx, id, &Body::Context { text: context }, &[])?;
            store::take_mail(tx, id)?;
            store::begin(tx, id, &system, &tools)
        };
        self.save(id, begin).await
    }

    /// agent 的配置和权限每次都重新看，所以改动马上生效。
    fn ready(&self, tx: &Transaction, id: SessionId) -> Result<Ready> {
        let store::Work { agent, model, system, mcp_tools, visible } = store::work(tx, id)?;
        let (agent, permissions) = (agents::get(tx, agent)?, agents::permissions(tx, agent)?);
        let model = model.or_else(|| agent.config.model.clone());
        let model = model.unwrap_or_else(|| self.engine().models.default_model().clone());
        let mcp_tools = mcp_tools.into_iter().map(|offer| self.engine().mcp.tool(offer)).collect();
        Ok(Ready { agent, permissions, model, system, mcp_tools, visible })
    }

    // ---- 请求模型 ----

    async fn ask(&self, id: SessionId) -> Result<()> {
        // 中途来的消息这时一起交给它
        let me = self.clone();
        let work = move |tx: &Transaction| {
            store::take_mail(tx, id)?;
            me.ready(tx, id)
        };
        let Ready { permissions, model, system, mcp_tools, visible, .. } = self.save(id, work).await?;
        let after = visible.last().map_or(0, |e| e.id);
        let tools = self.engine().tools.iter().chain(&mcp_tools).filter(|t| permissions.may(Action::Use, &t.item()));
        let request = prompt::request(id, system, tools, &visible);
        if timeline::should_compact(&visible, self.0.compact_above) {
            return self.compact(id, after, model, prompt::compaction(request)).await;
        }
        let models::Reply { turn, stop, usage } = self
            .request(id, after, &model, &request, || Doing::Replying { model: model.clone(), parts: Vec::new() })
            .await?;

        let me = self.clone();
        let reply = Reply { turn, model, end: End::Model { stop: stop.clone(), usage } };
        let calls = timeline::first_progress(&reply);
        let save = move |tx: &Transaction| {
            let over = calls.is_empty();
            store::append(tx, id, &Body::Reply(reply), &calls)?;
            if let (Stop::Cut(reason), true) = (stop, over) {
                let text = format!("这条回复没说完就停了（{reason}）。");
                store::append(tx, id, &Body::Notice { text }, &[])?;
            }
            store::set_state(tx, id, if over { &State::Idle } else { &State::Running })?;
            if over { me.ended(tx, id, Ended::Finished) } else { Ok(After::default()) }
        };
        self.settle(id, save).await
    }

    async fn compact(&self, id: SessionId, after: i64, model: ModelRef, request: models::Request) -> Result<()> {
        let models::Reply { turn, stop, usage } =
            self.request(id, after, &model, &request, || Doing::Compacting).await?;
        let text = said(&turn.parts);
        match stop {
            Stop::Finished if !text.trim().is_empty() => {}
            Stop::Finished | Stop::ToolUse | Stop::Cut(_) => bail!("压缩上下文没有得到完整的摘要（{stop:?}）"),
        }
        let save = move |tx: &Transaction| {
            let text = prompt::summary(&text, &store::user_messages(tx, id)?);
            store::append(tx, id, &Body::Summary { text, model, usage }, &[])?;
            Ok(After::default())
        };
        self.settle(id, save).await
    }

    /// 请求到成功为止，或者再试也没用。
    async fn request(
        &self,
        id: SessionId,
        after: i64,
        model: &ModelRef,
        request: &models::Request,
        doing: impl Fn() -> Doing + Send,
    ) -> Result<models::Reply> {
        let show = |retrying| {
            self.lives().insert(id, Live { after, doing: doing(), retrying });
            self.tell(id, Changed::Live);
        };
        // 从第一次失败算起：一条回复本身就可能说上很久
        let (mut failing_since, mut pause) = (None, FIRST_RETRY);
        show(None);
        loop {
            let update = |update: models::Update| {
                if let Some(Live { doing, retrying, .. }) = self.lives().get_mut(&id) {
                    *retrying = None;
                    match doing {
                        Doing::Replying { parts, .. } => update.apply(parts),
                        Doing::Compacting => {}
                    }
                }
                self.tell(id, Changed::Live);
            };
            let (message, wait) = match self.engine().models.request(model, request, update).await {
                Ok(reply) => return Ok(reply),
                Err(ModelError::Permanent(why)) => bail!(why),
                Err(ModelError::Transient { message, retry_after }) => {
                    (message, retry_after.unwrap_or_default().max(pause))
                }
            };
            if failing_since.get_or_insert_with(Instant::now).elapsed() + wait > GIVE_UP {
                bail!("一直不行，不再重试：{message}");
            }
            tracing::info!(%id, "retrying in {wait:?}: {message}");
            show(Some(message));
            sleep(wait).await;
            pause = (pause * 2).min(LONGEST_RETRY);
        }
    }

    // ---- 执行工具 ----

    /// 做接下来能一起做的几个调用。
    async fn call_tools(&self, id: SessionId) -> Result<()> {
        let me = self.clone();
        let Ready { agent, permissions, mcp_tools, visible, .. } = self.0.db.read(move |tx| me.ready(tx, id)).await?;
        let workspace = agent.config.workspace;
        let context = Context { session: id, agent: agent.id, workspace, execution: self.engine().execution.clone() };
        let batch =
            timeline::next_calls(&visible, |name| self.tool(&mcp_tools, name).map_or(Order::InTurn, |t| t.order));
        let call = |open: Open| {
            let tool = self.tool(&mcp_tools, &open.call.name).filter(|t| permissions.may(Action::Use, &t.item()));
            self.call_tool(id, open, context.clone(), tool)
        };
        let batch = batch.into_iter().map(call);
        // 一个出错，也等其余的做完
        join_all(batch).await.into_iter().collect()
    }

    fn tool<'a>(&'a self, mcp_tools: &'a [Tool], name: &str) -> Option<&'a Tool> {
        self.engine().tools.iter().chain(mcp_tools).find(|t| t.name == name)
    }

    /// `tool`：没有，或者不能用，就是 None。
    async fn call_tool(&self, id: SessionId, open: Open, context: Context, tool: Option<&Tool>) -> Result<()> {
        let Open { entry, position, call: ToolCall { name, args, .. }, progress } = open;
        let finish = move |tx: &Transaction, output| store::advance(tx, entry, position, &Progress::Done { output });
        let running = match progress {
            Progress::Done { .. } => return Ok(()),
            Progress::Acting { running } => running,
            Progress::Waiting => {
                let Some(tool) = tool else {
                    let output = Output::error(format!("没有叫 {name} 的工具，或者你不能用它"));
                    return self.save(id, move |tx| finish(tx, output)).await;
                };
                let action = match tool.prepare(&args, context).await {
                    Ok(Plan::Act(action)) => action,
                    Ok(Plan::Commit(change)) => {
                        let me = self.clone();
                        let commit = move |tx: &Transaction| {
                            let (output, after) = refused::attempt(tx, change)?
                                .unwrap_or_else(|Refused(why)| (Output::error(why), After::default()));
                            finish(tx, output)?;
                            Ok(((), After::new(move || me.tell(id, Changed::Saved)).and(after)))
                        };
                        return self.0.db.write_after(commit).await;
                    }
                    Ok(Plan::Answer(text)) => return self.save(id, move |tx| finish(tx, Output::ok(text))).await,
                    Err(Problem::Rejected(why)) => {
                        return self.save(id, move |tx| finish(tx, Output::error(why))).await;
                    }
                    Err(Problem::Internal(e)) => return Err(e.context(format!("工具 {name}"))),
                };
                let execution = self.engine().execution.clone();
                let submit = move |tx: &Transaction| {
                    Ok(match action.submit(&execution, tx)? {
                        Submitted::Running(running, notice) => {
                            store::advance(tx, entry, position, &Progress::Acting { running: running.clone() })?;
                            Some((running, notice))
                        }
                        Submitted::Refused(output) => {
                            finish(tx, output)?;
                            None
                        }
                    })
                };
                let me = self.clone();
                let submitted = self.0.db.write_then(submit, move |submitted| {
                    me.tell(id, Changed::Saved);
                    if let Some((_, notice)) = submitted {
                        notice.send();
                    }
                });
                match submitted.await? {
                    Some((running, _)) => running,
                    None => return Ok(()),
                }
            }
        };
        let output = running.wait(&self.engine().execution).await?;
        let save = move |tx: &Transaction| {
            running.release(tx)?;
            finish(tx, output)
        };
        self.save(id, save).await
    }

    // ---- 停止 ----

    /// 手里的一步已经丢掉，把它留下的收好。
    async fn stopped(&self, id: SessionId) -> Result<()> {
        let me = self.clone();
        let stop = move |tx: &Transaction| {
            let store::Situation { state, queued, .. } = store::situation(tx, id)?;
            if state == State::Idle && !queued {
                return Ok(Vec::new());
            }
            let mut notices = Vec::new();
            for Entry { id: entry, calls, .. } in &store::visible(tx, id)? {
                for (position, progress) in calls.iter().enumerate() {
                    let output = match progress {
                        Progress::Done { .. } => continue,
                        Progress::Waiting => Output::error("[没有执行：这次运行被停止了。]"),
                        Progress::Acting { running } => {
                            let (output, notice) = running.abandon(&me.engine().execution, tx)?;
                            notices.push(notice);
                            output
                        }
                    };
                    store::advance(tx, *entry, position, &Progress::Done { output })?;
                }
            }
            if let Some(reply) = me.unfinished_reply(id) {
                store::append(tx, id, &Body::Reply(reply), &[])?;
            }
            store::take_mail(tx, id)?;
            store::append(tx, id, &Body::Notice { text: "这次运行被停止了。".into() }, &[])?;
            store::set_state(tx, id, &State::Idle)?;
            Ok(notices)
        };
        let me = self.clone();
        let committed = move |notices: &Vec<crate::execution::Notice>| {
            me.lives().remove(&id);
            me.tell(id, Changed::Saved);
            notices.iter().for_each(|n| n.send());
        };
        self.0.db.write_then(stop, committed).await?;
        Ok(())
    }

    /// 生成到一半的回复，只留说出来的文字。
    fn unfinished_reply(&self, id: SessionId) -> Option<Reply> {
        let (model, text) = match &self.lives().get(&id)?.doing {
            Doing::Replying { model, parts } => (model.clone(), said(parts)),
            Doing::Compacting => return None,
        };
        let parts = vec![Part::Text { text: text.clone(), seal: None }];
        (!text.is_empty()).then(|| Reply { turn: Turn { parts, sealed: None }, model, end: End::Halted })
    }

    /// 存下一步的结果，同时收起只用于展示的进展。
    async fn settle(
        &self,
        id: SessionId,
        work: impl FnOnce(&Transaction) -> Result<After> + Send + 'static,
    ) -> Result<()> {
        let me = self.clone();
        let work = move |tx: &Transaction| {
            let after = work(tx)?;
            let settled = After::new(move || {
                me.lives().remove(&id);
                me.tell(id, Changed::Saved);
            });
            Ok(((), settled.and(after)))
        };
        self.0.db.write_after(work).await
    }

    /// 一次运行结束了，告诉登记过的各方。又有消息在排队、马上会开始下一次的，等那次。
    fn ended(&self, tx: &Transaction, id: SessionId, end: Ended) -> Result<After> {
        if is_working(tx, id)? {
            return Ok(After::default());
        }
        self.engine().watchers.iter().map(|w| w.ended(tx, id, &end)).collect()
    }

    /// 改这个会话，存好就告诉在看的人。
    async fn save<T: Send + 'static>(
        &self,
        id: SessionId,
        work: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let me = self.clone();
        self.0.db.write_then(work, move |_| me.tell(id, Changed::Saved)).await
    }
}

fn panicked() -> Trouble {
    Trouble { error: anyhow!("平台内部出错，详情见日志"), then: Did::Nothing }
}

/// 说出来的文字。
fn said(parts: &[Part]) -> String {
    let text = |part: &Part| match part {
        Part::Text { text, .. } => Some(text.clone()),
        Part::ToolCall(_) | Part::Opaque { .. } => None,
    };
    parts.iter().filter_map(text).collect()
}
