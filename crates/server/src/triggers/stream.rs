//! 常驻流：平台一直跑着一条命令，它输出的每一行是一个事件。
//!
//! 命令的标准输出由客户端完整写进一个文件，这里按偏移去读。读到的先攒在库里（[`Progress::pending`]），和偏移一起存；
//! 开会话和清掉攒着的在同一个事务里。所以命令、服务端、网络哪个断了，事件都不漏不重。

use std::time::Duration;

use anyhow::Result;
use muliao_protocol::{CallId, Effect, Limit, ReadFile, Shell, ShellDone, Streams};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};

use super::runner::Next;
use super::{How, Trigger, TriggerId, Triggers, Way, blocked, store};
use crate::agents::{AgentId, Workspace};
use crate::db::After;
use crate::execution::{self, Call, ClientId, Execution, Settled, SubmitError, WhyUnknown};
use crate::refused;
use crate::tools;
use crate::vault::Purpose;

/// 多久看一次有没有新输出：只看内存，不打扰客户端。
const TICK: Duration = Duration::from_millis(500);
/// 实时进度可能丢，隔这么久总要真去读一次。
const REREAD: Duration = Duration::from_secs(60);
/// 读不到输出时，隔多久再试；一直不行就算丢了，到 [`STABLE`] 为止。
const RETRY: Duration = Duration::from_secs(5);
/// 一次读多少字节。
const CHUNK: usize = 64 << 10;
/// 最多攒多少字节，满了就先不读：留在客户端的文件里。
const PENDING: usize = 100 << 10;
/// 跑了这么久算正常。
const STABLE: Duration = Duration::from_secs(60);
/// 连着几次没跑到 [`STABLE`] 就退出，算出了故障。
const FAILURES: u32 = 3;
const LONGEST_PAUSE: Duration = Duration::from_secs(5 * 60);
/// agent 归档着，多久看一次。
const ARCHIVED: Duration = Duration::from_secs(20);

/// 做到了哪里。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// 在跑的命令，或跑完了但输出还没读完的
    pub call: Option<CallId>,
    /// 上一次的命令，它的输出文件等下次起命令时删
    old: Option<CallId>,
    /// 输出读到了第几个字节
    offset: u64,
    /// 读到了、还没触发的
    pending: String,
}

impl Progress {
    /// 结束命令，攒着的不要了。
    pub fn end(&mut self, tx: &Transaction, execution: &Execution) -> Result<After> {
        let Some(call) = self.call.take() else {
            *self = Self { old: self.old, ..Self::default() };
            return Ok(After::default());
        };
        *self = Self { old: Some(call), ..Self::default() };
        Ok(execution.abandon(tx, call)?.1.into())
    }
}

/// 只在内存里的：重启后重新算就是。
struct Watch {
    /// 连着几次很快就退出了
    failures: u32,
    /// 从什么时候起看着它在跑；客户端不在线时不算
    running: Instant,
    /// 在这之前不起命令
    rest_until: Instant,
    /// 上次去读是什么时候；None：马上就读
    read: Option<Instant>,
    /// 上次读的时候输出一共有多少字节
    seen: u64,
    /// 从什么时候起一直读不到输出
    unreadable: Option<Instant>,
    /// 从什么时候开始攒
    since: Option<Instant>,
}

/// 去读一次输出的结果。
enum Read {
    /// 又有了完整的行。`offset`：读到了哪里；`size`：输出一共多长
    Lines { text: String, offset: u64, size: u64 },
    /// 没有新的完整的行了
    Nothing { size: u64 },
    /// 读不了，为什么
    Failed(String),
    /// 客户端已经移除，再也读不到了
    Gone,
}

impl Triggers {
    pub(super) async fn follow(self, id: TriggerId, revision: i64) {
        let now = Instant::now();
        let (running, rest_until) = (now, now);
        let mut watch = Watch { failures: 0, running, rest_until, read: None, seen: 0, unreadable: None, since: None };
        loop {
            match self.advance(id, revision, &mut watch).await {
                Ok(Next::Go) => {}
                Ok(Next::Over) => return,
                Err(e) => {
                    tracing::error!(%id, "a stream failed: {e:#}");
                    sleep(REREAD).await;
                }
            }
        }
    }

    async fn advance(&self, id: TriggerId, revision: i64, watch: &mut Watch) -> Result<Next> {
        let Some((trigger, agent, way)) = self.current(id, revision).await? else { return Ok(Next::Over) };
        let How::Stream { debounce_seconds, .. } = trigger.how else { return Ok(Next::Over) };
        if agent.archived {
            self.change(&trigger, |me, tx, trigger| trigger.stream.end(tx, me.execution())).await?;
            sleep(ARCHIVED).await;
            return Ok(Next::Go);
        }

        let Progress { pending, call, offset, .. } = &trigger.stream;
        if pending.is_empty() {
            watch.since = None;
        } else {
            let waited = watch.since.get_or_insert_with(Instant::now).elapsed();
            if way == Way::Stuck {
                self.change(&trigger, |me, tx, trigger| me.warn(tx, trigger)).await?;
                return Ok(Next::Go);
            }
            if way == Way::Clear && waited >= Duration::from_secs(debounce_seconds.into()) {
                self.change(&trigger, |me, tx, trigger| me.fire(tx, trigger)).await?;
                return Ok(Next::Go);
            }
        }

        let Some(call) = *call else {
            if Instant::now() < watch.rest_until {
                sleep(TICK).await;
                return Ok(Next::Go);
            }
            self.change(&trigger, |me, tx, trigger| me.launch(tx, trigger)).await?;
            // 起不来的隔一会儿再试
            let now = Instant::now();
            (watch.running, watch.rest_until) = (now, now + STABLE);
            (watch.read, watch.seen, watch.unreadable) = (None, 0, None);
            return Ok(Next::Go);
        };
        let ended = self.execution().settled(Call::<Shell>::restore(call)).await?;
        let workspace = &agent.config.workspace;
        let online = self.execution().is_online(workspace.client);
        if !online {
            watch.running = Instant::now();
        }
        let grown = self.execution().produced(call).is_some_and(|end| end > watch.seen);
        let due = ended.is_some() || grown || watch.read.is_none_or(|at| at.elapsed() >= REREAD);
        // 命令有了结局而客户端不在线：可能是移除了，去读一下才知道
        let reachable = online || (ended.is_some() && !self.has_client(workspace.client).await?);
        let rest = match watch.unreadable {
            Some(_) => watch.read.is_some_and(|at| at.elapsed() < RETRY),
            None => false,
        };
        if due && !rest && pending.len() < PENDING && reachable {
            watch.read = Some(Instant::now());
            let read = self.read(workspace, call, *offset, ended.is_some()).await?;
            if let Read::Lines { size, .. } | Read::Nothing { size } = read {
                (watch.seen, watch.unreadable) = (size, None);
            }
            match (read, ended) {
                (Read::Lines { text, offset, size }, _) => {
                    if offset < size {
                        // 一次没读完，接着读
                        watch.read = None;
                    }
                    self.change(&trigger, move |_, _, trigger| {
                        trigger.stream.pending += &text;
                        trigger.stream.offset = offset;
                        Ok(After::default())
                    })
                    .await?;
                    return Ok(Next::Go);
                }
                (Read::Nothing { .. }, Some(ended)) => return self.exited(&trigger, call, ended, None, watch).await,
                (Read::Nothing { .. }, None) => {}
                // 没跑起来就没有输出
                (Read::Failed(_), Some(ended)) if never_ran(&ended) => {
                    return self.exited(&trigger, call, ended, None, watch).await;
                }
                (Read::Failed(why), ended) => {
                    let since = *watch.unreadable.get_or_insert_with(Instant::now);
                    if since.elapsed() >= STABLE {
                        let lost = Some(why);
                        let ended = ended.unwrap_or(Settled::Unknown(WhyUnknown::Abandoned));
                        return self.exited(&trigger, call, ended, lost, watch).await;
                    }
                }
                (Read::Gone, ended) => {
                    let ended = ended.unwrap_or(Settled::Unknown(WhyUnknown::Lost));
                    return self.exited(&trigger, call, ended, None, watch).await;
                }
            }
        } else if online && ended.is_none() && watch.running.elapsed() >= STABLE && watch.unreadable.is_none() {
            watch.failures = 0;
            if trigger.fault.is_some() {
                self.change(&trigger, |_, _, trigger| {
                    trigger.fault = None;
                    Ok(After::default())
                })
                .await?;
            }
        }
        sleep(TICK).await;
        Ok(Next::Go)
    }

    async fn has_client(&self, id: ClientId) -> Result<bool> {
        self.0.db.read(move |tx| execution::has_client(tx, id)).await
    }

    /// 从 `offset` 起读出完整的行。命令已经退出的，最后半行也算一行。
    async fn read(&self, workspace: &Workspace, call: CallId, offset: u64, ended: bool) -> Result<Read> {
        let limit = Limit::try_from(CHUNK).expect("well below the protocol limit");
        let request = workspace.request(ReadFile { path: log(call), within: None, offset, limit }, Default::default());
        let chunk = match self.execution().repeatable(request).await {
            Ok(Settled::Done(chunk)) => chunk,
            Ok(Settled::Failed(failure)) => return Ok(Read::Failed(failure.message)),
            Ok(Settled::NotExecuted(_) | Settled::Unknown(_)) => return Ok(Read::Failed("读到一半被打断".into())),
            Err(SubmitError::NoSuchClient) => return Ok(Read::Gone),
            Err(e @ SubmitError::TooLarge(_)) => return Err(e.into()),
            Err(SubmitError::Internal(e)) => return Err(e),
        };
        let size = chunk.size;
        if size < offset {
            return Ok(Read::Failed("输出文件被截短或换掉了".into()));
        }
        Ok(match lines(&chunk.content.0, offset + chunk.content.0.len() as u64 >= size, ended) {
            (_, 0) => Read::Nothing { size },
            (text, taken) => Read::Lines { text, offset: offset + taken as u64, size },
        })
    }

    /// 命令退出了，输出也读完了，或者再也读不到了（`lost`：为什么）：记下，过一会儿重起。
    async fn exited(
        &self,
        trigger: &Trigger,
        call: CallId,
        ended: Settled<ShellDone>,
        lost: Option<String>,
        watch: &mut Watch,
    ) -> Result<Next> {
        watch.failures = if watch.running.elapsed() < STABLE { watch.failures + 1 } else { 0 };
        let lost = match &ended {
            // 客户端半路结束了它，如磁盘满了、输出写不进去
            Settled::Failed(failure) if !never_ran(&ended) => Some(failure.message.clone()),
            Settled::Done(_) | Settled::Failed(_) | Settled::NotExecuted(_) | Settled::Unknown(_) => lost,
        };
        let end = tools::shell_output(ended).text;
        let fault = match lost {
            Some(why) => Some(format!("它的输出没有收全，可能丢了事件：{why}\n命令：{end}")),
            None => (watch.failures >= FAILURES).then(|| {
                let errors = errors(trigger.id);
                format!("连着 {} 次很快就退出。全部标准错误在 {errors}\n最近一次：{end}", watch.failures)
            }),
        };
        let record = move |me: &Self, tx: &Transaction, trigger: &mut Trigger| {
            let (_, notice) = me.execution().abandon(tx, call)?;
            (trigger.stream.call, trigger.stream.old, trigger.stream.offset) = (None, Some(call), 0);
            let broke = fault.map_or(Ok(After::default()), |why| me.broke(tx, trigger, &why))?;
            Ok(broke.and(notice.into()))
        };
        self.change(trigger, record).await?;
        let pause = Duration::from_secs(1) * 2u32.saturating_pow(watch.failures.saturating_sub(1));
        watch.rest_until = Instant::now() + pause.min(LONGEST_PAUSE);
        Ok(Next::Go)
    }

    /// agent 要换工作目录了，还没换：常驻命令和它的文件在原来的地方收好，启用着的到了新地方重新起。
    /// 已经读到的事件照样触发，还没读的不要了。`moved`：换到另一个客户端。
    pub fn relocate(&self, tx: &Transaction, agent: AgentId, moved: bool) -> Result<After> {
        let relocate = |mut trigger: Trigger| {
            let pending = std::mem::take(&mut trigger.stream.pending);
            let ended = trigger.stream.end(tx, self.execution())?;
            // 还在同一台机器上，新命令接着用那个标准错误文件，也由它清掉旧的输出：先后没有保证，不能在这里删
            let (swept, old) = match moved {
                true => (self.sweep(tx, &trigger)?, None),
                false => (After::default(), trigger.stream.old),
            };
            trigger.stream = Progress { pending, old, ..Progress::default() };
            // 换一个任务照看：现在的这个可能正读着原来的输出
            trigger.revision += 1;
            store::save(tx, &trigger)?;
            Ok(ended.and(swept))
        };
        let streams = store::of_agent(tx, agent)?.into_iter();
        let streams = streams.filter(|t| matches!(t.how, How::Stream { .. }) || t.stream != Progress::default());
        Ok(streams.map(relocate).collect::<Result<After>>()?.and(self.wake()))
    }

    /// 删掉触发器之后，它在客户端上的文件也删掉。没删成不要紧：只是占一点地方。
    pub(super) fn sweep(&self, tx: &Transaction, trigger: &Trigger) -> Result<After> {
        // 改成别的种类之前跑过的，也留着文件
        if !matches!(trigger.how, How::Stream { .. }) && trigger.stream.old.is_none() {
            return Ok(After::default());
        }
        let errors = errors(trigger.id);
        let old = trigger.stream.old.map(|old| format!(" {}", log(old))).unwrap_or_default();
        let shell = Shell {
            command: format!("rm -f {errors} {errors}.1{old}"),
            timeout_ms: Some(10_000),
            output_limit: Limit::try_from(1000).expect("well below the protocol limit"),
            streams: Streams::Merged,
        };
        let request = crate::agents::get(tx, trigger.agent)?.config.workspace.request(shell, Default::default());
        let execution = self.execution().clone();
        let runtime = self.0.runtime.clone();
        Ok(After::new(move || {
            runtime.spawn(async move { execution.repeatable(request).await });
        }))
    }

    /// 起命令。
    fn launch(&self, tx: &Transaction, trigger: &mut Trigger) -> Result<After> {
        let How::Stream { command, secrets, .. } = &trigger.how else { return Ok(After::default()) };
        let workspace = crate::agents::get(tx, trigger.agent)?.config.workspace;
        let secrets = match refused::sort(self.0.vault.issue_in(tx, trigger.agent, secrets.clone(), Purpose::Command))?
        {
            Ok(secrets) => secrets,
            Err(why) => return self.unlaunched(tx, trigger, &why.to_string()),
        };
        let call = Call::new();
        let sweep = trigger.stream.old.map(|old| format!("rm -f {}\n", log(old))).unwrap_or_default();
        let shell = Shell {
            command: format!("{sweep}{command}"),
            timeout_ms: None,
            output_limit: Limit::try_from(4000).expect("well below the protocol limit"),
            streams: Streams::Logged { output: log(call.id()), errors: Some(errors(trigger.id)) },
        };
        match self.execution().submit(tx, call, workspace.request(shell, secrets)) {
            Ok(notice) => {
                (trigger.stream.call, trigger.stream.old, trigger.stream.offset) = (Some(call.id()), None, 0);
                Ok(notice.into())
            }
            Err(SubmitError::NoSuchClient) => self.unlaunched(tx, trigger, "工作目录所在的客户端已经移除"),
            Err(SubmitError::TooLarge(_)) => self.unlaunched(tx, trigger, "命令太长"),
            Err(SubmitError::Internal(e)) => Err(e),
        }
    }

    fn unlaunched(&self, tx: &Transaction, trigger: &mut Trigger, why: &str) -> Result<After> {
        self.broke(tx, trigger, &format!("常驻命令起不来：{why}"))
    }

    /// 攒着的一起触发一次。
    fn fire(&self, tx: &Transaction, trigger: &mut Trigger) -> Result<After> {
        if blocked(tx, trigger)?.is_some() {
            return Ok(After::default());
        }
        let pending = std::mem::take(&mut trigger.stream.pending);
        Ok(self.open(tx, trigger, Some(pending.trim_end()))?.1)
    }

    /// 改它并存好。`seen` 之后被别人改过就不做：有了新的任务照看它。
    pub(super) async fn change(
        &self,
        seen: &Trigger,
        work: impl FnOnce(&Self, &Transaction, &mut Trigger) -> Result<After> + Send + 'static,
    ) -> Result<()> {
        let (me, id, revision) = (self.clone(), seen.id, seen.revision);
        let change = move |tx: &Transaction| {
            let Some(mut trigger) = store::find(tx, id)?.filter(|t| t.revision == revision) else {
                return Ok(((), After::default()));
            };
            let before = trigger.clone();
            let after = work(&me, tx, &mut trigger)?;
            if trigger != before {
                store::save(tx, &trigger)?;
            }
            Ok(((), after))
        };
        self.0.db.write_after(change).await
    }
}

/// 在客户端的主目录下，不弄脏工作目录。
const DIR: &str = "~/.cache/muliao/triggers";

/// 命令的完整输出。每次起命令都是新文件，偏移才不会指错。
fn log(call: CallId) -> String {
    format!("{DIR}/{call}.log")
}

fn errors(id: TriggerId) -> String {
    format!("{DIR}/{id}.stderr.log")
}

/// 命令根本没跑起来。
fn never_ran(ended: &Settled<ShellDone>) -> bool {
    match ended {
        Settled::NotExecuted(_) => true,
        Settled::Failed(failure) => failure.effect == Effect::Nothing,
        Settled::Done(_) | Settled::Unknown(_) => false,
    }
}

/// 从读到的一段里取出完整的行，和它们一共几个字节。`to_end`：后面没有了；`ended`：也不会再有了。
fn lines(bytes: &[u8], to_end: bool, ended: bool) -> (String, usize) {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    match bytes.iter().rposition(|b| *b == b'\n') {
        // 最后半行补上换行，不然会和下一次运行的第一行连成一行
        _ if ended && to_end && bytes.last().is_some_and(|b| *b != b'\n') => (text(bytes) + "\n", bytes.len()),
        Some(last) => (text(&bytes[..=last]), last + 1),
        // 一行比一次能读的还长，就当它是几行，别切在一个字中间
        None if bytes.len() >= CHUNK => {
            let back = bytes.iter().rev().take(4).position(|b| !(0x80..0xc0).contains(b)).unwrap_or(0);
            let whole = std::str::from_utf8(&bytes[bytes.len() - back - 1..]).is_ok();
            let end = if whole { bytes.len() } else { bytes.len() - back - 1 };
            (text(&bytes[..end]), end)
        }
        None => (String::new(), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_whole_lines() {
        assert_eq!(lines("a\nb\nc".as_bytes(), true, false), ("a\nb\n".into(), 4));
        assert_eq!(lines(b"c", true, false), (String::new(), 0));
        assert_eq!(lines(b"b\nc", true, true), ("b\nc\n".into(), 3), "nothing will finish it");
        assert_eq!(lines(b"b\nc", false, true), ("b\n".into(), 2));
        assert_eq!(lines(b"", true, true), (String::new(), 0));
        let long = "字".repeat(CHUNK);
        let (text, taken) = lines(&long.as_bytes()[..CHUNK], false, false);
        assert!(!text.contains('\u{fffd}') && taken == text.len() && taken > CHUNK - 4);
    }
}
