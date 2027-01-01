//! 照看启用着的触发器：每个一个任务，改过就换一个新的。

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use rusqlite::Transaction;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::{ARCHIVED, How, Occasion, Phase, Trigger, TriggerId, Triggers, blocked, store};
use crate::agents::{self, Agent};
use crate::db::now;
use crate::refused;

/// 一次最多睡多久：机器休眠、改了时间之后，到期时刻要重新对。
const NAP: Duration = Duration::from_secs(20);
/// 平台自己出了错，过多久再来。
const AGAIN: Duration = Duration::from_secs(10);

/// 照看到一半。
pub enum Next {
    Go,
    /// 它被改过、停用或删掉了
    Over,
}

impl Triggers {
    pub(super) async fn supervise(self) {
        let mut tasks: HashMap<TriggerId, (i64, JoinHandle<()>)> = HashMap::new();
        loop {
            // 先登记再查，查的时候来的改动才不会漏
            let changed = self.0.changed.notified();
            match self.0.db.read(store::all).await {
                Ok(all) => {
                    let on = |t: &Trigger| matches!(t.phase, Phase::On { .. });
                    let on: HashMap<_, _> = all.iter().filter(|t| on(t)).map(|t| (t.id, t)).collect();
                    tasks.retain(|id, (revision, task)| {
                        let same = on.get(id).is_some_and(|t| t.revision == *revision);
                        if !same {
                            // 每一步都是一个事务，中途丢掉没关系
                            task.abort();
                        }
                        same
                    });
                    for (id, trigger) in on {
                        let revision = trigger.revision;
                        let tend = || match trigger.how {
                            How::Schedule { .. } | How::Once { .. } => tokio::spawn(self.clone().tend(id, revision)),
                            How::Stream { .. } => tokio::spawn(self.clone().follow(id, revision)),
                        };
                        tasks.entry(id).or_insert_with(|| (revision, tend()));
                    }
                }
                Err(e) => {
                    tracing::error!("read the triggers: {e:#}");
                    sleep(AGAIN).await;
                    continue;
                }
            }
            changed.await;
        }
    }

    async fn tend(self, id: TriggerId, revision: i64) {
        loop {
            match self.step(id, revision).await {
                Ok(Next::Go) => {}
                Ok(Next::Over) => return,
                Err(e) => {
                    tracing::error!(%id, "a trigger failed: {e:#}");
                    sleep(AGAIN).await;
                }
            }
        }
    }

    /// 现在的样子，连同它的 agent；被改过、停用或删掉了就是 None。
    pub(super) async fn current(&self, id: TriggerId, revision: i64) -> Result<Option<(Trigger, Agent, bool)>> {
        let look = move |tx: &Transaction| {
            let Some(trigger) = store::find(tx, id)?.filter(|t| t.revision == revision) else { return Ok(None) };
            if !matches!(trigger.phase, Phase::On { .. }) {
                return Ok(None);
            }
            let (agent, blocked) = (agents::get(tx, trigger.agent)?, blocked(tx, &trigger)?.is_some());
            Ok(Some((trigger, agent, blocked)))
        };
        self.0.db.read(look).await
    }

    async fn step(&self, id: TriggerId, revision: i64) -> Result<Next> {
        let Some((trigger, agent, blocked)) = self.current(id, revision).await? else { return Ok(Next::Over) };
        let Phase::On { next: Some(due) } = trigger.phase else { return Ok(Next::Over) };
        if let Ok(left @ 1..) = u64::try_from(due - now()) {
            sleep(Duration::from_millis(left).min(NAP)).await;
            return Ok(Next::Go);
        }
        if agent.archived {
            self.pass(id, revision, due, Some(ARCHIVED)).await?;
        } else if blocked {
            match (&trigger.how, trigger.last_session) {
                (How::Once { .. }, Some(last)) => self.0.sessions.rested(last).await?,
                (How::Once { .. } | How::Schedule { .. } | How::Stream { .. }, _) => {
                    self.pass(id, revision, due, None).await?;
                }
            }
        } else {
            let verdict = self.verdict(&trigger, &agent).await?;
            let me = self.clone();
            let conclude = move |tx: &Transaction| me.conclude(tx, &trigger, Occasion::Due, verdict);
            refused::sort(self.0.db.write_after(conclude).await)??;
        }
        Ok(Next::Go)
    }

    /// 到期的这次不做了：agent 归档了（`missed`），或上一次还没做完，记一次跳过。
    async fn pass(&self, id: TriggerId, revision: i64, due: i64, missed: Option<&'static str>) -> Result<()> {
        let me = self.clone();
        let pass = move |tx: &Transaction| {
            let unchanged = |t: &Trigger| t.revision == revision && t.phase == Phase::On { next: Some(due) };
            let Some(mut trigger) = store::find(tx, id)?.filter(unchanged) else { return Ok(()) };
            trigger.phase = me.advanced(&trigger.how, missed.map(Into::into))?;
            if missed.is_none() {
                trigger.skipped += 1;
            }
            store::save(tx, &trigger)
        };
        self.0.db.write(pass).await
    }
}
