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
    Body, Changed, Doing, End, Ended, Entry, Live, Progress, Reply, SessionId, Sessions, Stored, prompt, said, store,
    waits,
};
use crate::agents::access::{Action, Permissions};
use crate::agents::{self, Agent};
use crate::db::After;
use crate::mcp::Offers;
use crate::models::{self, ModelError, ModelRef, Part, Stop, ToolCall, Turn};
use crate::refused::{self, Refused};
use crate::tools::{Ask, Background, Context, Ending, Order, Output, Plan, Problem, Submitted, Tool};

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
    compact: bool,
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
                store::set_state(tx, id, &Stored::Idle)?;
                return Ok(After::default());
            }
            store::set_state(tx, id, &Stored::Failed(error.clone()))?;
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
            Step::Call => return self.call_tools(id).await.map_err(go_on),
            Step::Compact => self.only_compact(id).await.map_err(stuck)?,
            Step::Stop => self.stopped(id).await.map_err(stuck)?,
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
        let store::Work { agent, model, system, mcp_tools, visible, compact } = store::work(tx, id)?;
        let (agent, permissions) = (agents::get(tx, agent)?, agents::permissions(tx, agent)?);
        let model = model.or_else(|| agent.config.model.clone());
        let model = model.unwrap_or_else(|| self.engine().models.default_model().clone());
        let mcp_tools = mcp_tools.into_iter().map(|offer| self.engine().mcp.tool(offer)).collect();
        Ok(Ready { agent, permissions, model, system, mcp_tools, visible, compact })
    }

    // ---- 请求模型 ----

    async fn ask(&self, id: SessionId) -> Result<()> {
        // 中途来的消息这时一起交给它
        let me = self.clone();
        let work = move |tx: &Transaction| {
            store::take_mail(tx, id)?;
            me.ready(tx, id)
        };
        let ready = self.save(id, work).await?;
        if ready.compact {
            return self.try_compact(id, &ready).await;
        }
        let (request, heavy) = self.prepare(id, &ready).await?;
        if heavy {
            return self.summarize(id, &ready).await;
        }
        let Ready { model, visible, .. } = ready;
        let after = visible.last().map_or(0, |e| e.id);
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
            store::set_state(tx, id, if over { &Stored::Idle } else { &Stored::Running })?;
            if over { me.ended(tx, id, Ended::Finished) } else { Ok(After::default()) }
        };
        self.settle(id, save).await
    }

    /// 给模型看的工具。
    fn offered<'a>(&'a self, Ready { permissions, mcp_tools, .. }: &'a Ready) -> impl Iterator<Item = &'a Tool> {
        self.engine().tools.iter().chain(mcp_tools).filter(|t| permissions.may(Action::Use, &t.item()))
    }

    /// 照现在的情况写好请求；该不该先压缩。
    async fn prepare(&self, id: SessionId, ready: &Ready) -> Result<(models::Request, bool)> {
        let Ready { system, visible, .. } = ready;
        let pictures = self.engine().files.pictures(timeline::pictures(visible)).await?;
        let tools = self.offered(ready);
        let request = prompt::request(id, system.clone(), tools, visible, &pictures);
        Ok((request, timeline::should_compact(visible, &pictures, self.0.compact_above)))
    }

    async fn only_compact(&self, id: SessionId) -> Result<()> {
        let me = self.clone();
        let ready = self.0.db.read(move |tx| me.ready(tx, id)).await?;
        self.try_compact(id, &ready).await
    }

    /// 用户要求的。没做成只说一声，会话照旧。
    async fn try_compact(&self, id: SessionId, ready: &Ready) -> Result<()> {
        let Err(why) = self.summarize(id, ready).await else { return Ok(()) };
        let give_up = move |tx: &Transaction| {
            store::set_compact(tx, id, false)?;
            store::append(tx, id, &Body::Notice { text: format!("压缩没有做成：{why:#}") }, &[])?;
            Ok(After::default())
        };
        self.settle(id, give_up).await
    }

    async fn summarize(&self, id: SessionId, ready: &Ready) -> Result<()> {
        let Ready { system, visible, model, .. } = ready;
        let pictures = self.engine().files.pictures(timeline::pictures(visible)).await?;
        let tools = self.offered(ready);
        let request = match timeline::affordable(visible, pictures) {
            Some(pictures) => prompt::request(id, system.clone(), tools, visible, &pictures),
            None => {
                let request = prompt::request(id, system.clone(), tools, visible, &Default::default());
                prompt::without_pictures(request)
            }
        };
        let (request, model) = (prompt::compaction(request), model.clone());
        let after = visible.last().map_or(0, |e| e.id);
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
            store::set_compact(tx, id, false)?;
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
    async fn call_tools(&self, id: SessionId) -> Result<Did> {
        let me = self.clone();
        let Ready { agent, permissions, mcp_tools, visible, .. } = self.0.db.read(move |tx| me.ready(tx, id)).await?;
        let workspace = agent.config.workspace;
        let (execution, files) = (self.engine().execution.clone(), self.engine().files.clone());
        let context = Context { session: id, agent: agent.id, workspace, execution, files, answer: None };
        let batch =
            timeline::next_calls(&visible, |name| self.tool(&mcp_tools, name).map_or(Order::InTurn, |t| t.order));
        if batch.is_empty() {
            return Ok(Did::Nothing);
        }
        let call = |open: Open| {
            let tool = self.tool(&mcp_tools, &open.call.name).filter(|t| permissions.may(Action::Use, &t.item()));
            self.call_tool(id, open, context.clone(), tool)
        };
        let batch = batch.into_iter().map(call);
        // 一个出错，也等其余的做完
        join_all(batch).await.into_iter().collect::<Result<()>>()?;
        Ok(Did::Something)
    }

    fn tool<'a>(&'a self, mcp_tools: &'a [Tool], name: &str) -> Option<&'a Tool> {
        self.engine().tools.iter().chain(mcp_tools).find(|t| t.name == name)
    }

    /// `tool`：没有，或者不能用，就是 None。
    async fn call_tool(&self, id: SessionId, open: Open, context: Context, tool: Option<&Tool>) -> Result<()> {
        let Open { entry, position, call: ToolCall { name, args, .. }, progress } = open;
        let finish = move |tx: &Transaction, output| store::advance(tx, entry, position, &Progress::Done { output });
        let running = match (progress, context) {
            (Progress::Done { .. } | Progress::Asking { .. }, _) => return Ok(()),
            (Progress::Acting { running }, _) => running,
            (progress @ (Progress::Waiting | Progress::Answered { .. }), context) => {
                let answer = match progress {
                    Progress::Answered { answer } => Some(answer),
                    Progress::Waiting | Progress::Asking { .. } | Progress::Acting { .. } | Progress::Done { .. } => {
                        None
                    }
                };
                let context = Context { answer, ..context };
                let Some(tool) = tool else {
                    let output = Output::error(format!("没有叫 {name} 的工具，或者你不能用它"));
                    return self.save(id, move |tx| finish(tx, output)).await;
                };
                let action = match tool.prepare(&args, context).await {
                    Ok(Plan::Act(action)) => action,
                    Ok(Plan::Commit(change)) => {
                        return self.commit(id, entry, position, move |tx| change(tx).map(done)).await;
                    }
                    Ok(Plan::Ask(opening)) => {
                        let me = self.clone();
                        let ask = move |tx: &Transaction| {
                            let (ask, after) = opening(tx)?;
                            let told = match &ask {
                                Ask::User { card } => {
                                    let watchers = me.engine().watchers.iter();
                                    watchers.map(|w| w.asked(tx, id, card)).collect::<Result<After>>()?
                                }
                                Ask::Thread { .. } => After::default(),
                            };
                            Ok((Progress::Asking { ask }, after.and(told)))
                        };
                        return self.commit(id, entry, position, ask).await;
                    }
                    Ok(Plan::Background(Background { request, label, heartbeat_seconds })) => {
                        let (me, beat) = (self.clone(), heartbeat_seconds.map(waits::Beat::every));
                        let start = move |tx: &Transaction| me.start_job(tx, id, request, &label, beat).map(done);
                        return self.commit(id, entry, position, start).await;
                    }
                    Ok(Plan::Done(output)) => return self.save(id, move |tx| finish(tx, output)).await,
                    Ok(Plan::Answer(text)) => return self.save(id, move |tx| finish(tx, Output::ok(text))).await,
                    Err(Problem::Rejected(why)) => {
                        return self.save(id, move |tx| finish(tx, Output::error(why))).await;
                    }
                    Err(Problem::Declined(why)) => {
                        return self.save(id, move |tx| finish(tx, Output::ended(Ending::Declined, why))).await;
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
        let output = running.wait(&self.engine().execution, &self.engine().files).await?;
        let save = move |tx: &Transaction| {
            running.release(tx)?;
            finish(tx, output)
        };
        self.save(id, save).await
    }

    /// 在一个事务里改平台的库并记下进展；被拒绝的，原因就是结果。
    async fn commit(
        &self,
        id: SessionId,
        entry: i64,
        position: usize,
        change: impl FnOnce(&Transaction) -> Result<(Progress, After)> + Send + 'static,
    ) -> Result<()> {
        let me = self.clone();
        let commit = move |tx: &Transaction| {
            let (progress, after) = refused::attempt(tx, change)?
                .unwrap_or_else(|Refused(why)| (Progress::Done { output: Output::error(why) }, After::default()));
            store::advance(tx, entry, position, &progress)?;
            Ok(((), After::new(move || me.tell(id, Changed::Saved)).and(after)))
        };
        self.0.db.write_after(commit).await
    }

    // ---- 停止 ----

    /// 手里的一步已经丢掉，把它留下的收好。
    async fn stopped(&self, id: SessionId) -> Result<()> {
        let me = self.clone();
        let stop = move |tx: &Transaction| {
            // 收到停止之后可能已经被删了
            if !store::exists(tx, id)? {
                return Ok(((), After::default()));
            }
            let store::Situation { state, stopping: passed_down, .. } = store::situation(tx, id)?;
            store::set_stopping(tx, id, false)?;
            // 它开出的都停，不管在不在等；记在库里，重启了也会接着停
            let threads: Vec<_> = store::threads(tx, id)?.into_iter().map(|(thread, _)| thread).collect();
            threads.iter().try_for_each(|thread| store::set_stopping(tx, *thread, true))?;
            let others = me.clone();
            let stop_others =
                After::new(move || threads.into_iter().for_each(|t| others.halt(t, oneshot::channel().0)));
            // 没有要收尾的：失败的由用户亲手停才翻篇，上级传下来的不动它，留着失败的原因
            if !store::is_busy(tx, id)? && (passed_down || state == Stored::Idle) {
                return Ok(((), stop_others));
            }
            let mut after = me.abandon_waits(tx, id)?;
            for Entry { id: entry, calls, .. } in &store::visible(tx, id)? {
                for (position, progress) in calls.iter().enumerate() {
                    let output = match progress {
                        Progress::Done { .. } => continue,
                        Progress::Waiting | Progress::Answered { .. } => {
                            Output::interrupted("[没有执行：这次运行被停止了。]")
                        }
                        Progress::Asking { .. } => Output::interrupted("[没有等到答复：这次运行被停止了。]"),
                        Progress::Acting { running } => {
                            let (output, notice) = running.abandon(&me.engine().execution, tx)?;
                            after = after.and(notice.into());
                            output
                        }
                    };
                    store::advance(tx, *entry, position, &Progress::Done { output })?;
                }
            }
            let so_far = me.unfinished_reply(id);
            if let Some(reply) = so_far {
                store::append(tx, id, &Body::Reply(reply), &[])?;
            }
            store::take_mail(tx, id)?;
            store::append(tx, id, &Body::Notice { text: "这次运行被停止了。".into() }, &[])?;
            store::set_state(tx, id, &Stored::Idle)?;
            store::set_compact(tx, id, false)?;
            store::set_awaited(tx, id, false)?;
            let told = me.answer_waiters(tx, id, &Output::interrupted("它被停止了，没有做完。"))?;
            let settled = After::new(move || {
                me.lives().remove(&id);
                me.tell(id, Changed::Saved);
            });
            Ok(((), settled.and(after).and(told).and(stop_others)))
        };
        self.0.db.write_after(stop).await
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

    /// 一次运行结束了，告诉登记过的各方。又有消息在排队、或还在等什么的，等都做完那次；还要压缩的不用等。
    fn ended(&self, tx: &Transaction, id: SessionId, end: Ended) -> Result<After> {
        let more = || Ok::<_, anyhow::Error>(store::situation(tx, id)?.queued || !waits::of(tx, id)?.is_empty());
        if end == Ended::Finished && more()? {
            return Ok(After::default());
        }
        let output = match &end {
            Ended::Finished => match store::last_answer(tx, id)?.filter(|a| !a.trim().is_empty()) {
                Some(answer) => Output::ok(answer),
                None => Output::ok("（没有文字回答）"),
            },
            Ended::Failed(why) => Output::error(format!("它失败了，没有做完：{why}")),
        };
        // 先于交结果：它们要看得出还有谁在等
        let watchers: After = self.engine().watchers.iter().map(|w| w.ended(tx, id, &end)).collect::<Result<_>>()?;
        let told = self.answer_waiters(tx, id, &output)?;
        // 失败了还没答上，用户接着等：重试做成了要告诉他
        if end == Ended::Finished {
            store::set_awaited(tx, id, false)?;
        }
        Ok(watchers.and(told))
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

fn done((output, after): (Output, After)) -> (Progress, After) {
    (Progress::Done { output }, after)
}
