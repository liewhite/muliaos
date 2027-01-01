//! 手里的全部执行。连接断不断与它无关：连接只来取进度和结局。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use muliao_protocol::{
    CallId, Done, Effect, Epoch, Failure, Hello, MAX_MESSAGE, Machine, Operation, Outcome, Secrets, Seq, ToServer,
    VERSION,
};
use serde::Serialize;
use tokio::sync::{Notify, watch};

use crate::files;
use crate::journal::Journal;
use crate::mcp::Servers;
use crate::output::Live;
use crate::shell::{self, Stop};

enum Held {
    Running { stop: watch::Sender<Option<Stop>>, live: Arc<Mutex<Live>> },
    Finished(Outcome),
}

pub struct Runner {
    journal: Journal,
    home: PathBuf,
    servers: Servers,
    calls: Mutex<HashMap<CallId, Held>>,
    /// 有了新结局
    finished: Notify,
}

impl Runner {
    pub fn new(journal: Journal, left: Vec<(CallId, Outcome)>, home: PathBuf) -> Arc<Self> {
        let calls = left.into_iter().map(|(id, outcome)| (id, Held::Finished(outcome))).collect();
        Arc::new(Self { journal, home, servers: Servers::new(), calls: Mutex::new(calls), finished: Notify::new() })
    }

    fn calls(&self) -> MutexGuard<'_, HashMap<CallId, Held>> {
        self.calls.lock().expect("no code panics while holding the calls")
    }

    pub fn accept(&self, epoch: Epoch) -> Result<()> {
        self.journal.accept(epoch)
    }

    /// 又连上了，说第一句。
    pub fn hello(&self, machine: Machine) -> Hello {
        Hello {
            version: VERSION,
            journal: self.journal.id(),
            attempt: self.journal.attempt(),
            machine,
            held: self.calls().keys().copied().collect(),
            last: self.journal.last(),
        }
    }

    /// 开始执行；认识的编号忽略。
    pub fn start(self: &Arc<Self>, call: CallId, seq: Seq, cwd: String, secrets: Secrets, operation: Operation) {
        let (stop, stopped) = watch::channel(None);
        let live = Arc::new(Mutex::new(Live::default()));
        {
            let mut calls = self.calls();
            if calls.contains_key(&call) {
                return;
            }
            calls.insert(call, Held::Running { stop, live: live.clone() });
        }
        let me = self.clone();
        tokio::spawn(async move {
            let worker = tokio::spawn(me.clone().execute(call, seq, cwd, secrets, operation, stopped, live));
            let outcome = worker.await.unwrap_or_else(|e| {
                tracing::error!(%call, "the execution panicked: {e}");
                Outcome::Failed(Failure {
                    effect: Effect::Unknown,
                    message: "the client crashed while doing it".into(),
                })
            });
            let keeper = me.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                // 存不下也照样上报；只有在确认之前又退出，才会变成「被中断」
                if let Err(e) = keeper.journal.finish(call, &outcome) {
                    tracing::error!(%call, "could not save the outcome: {e:#}");
                }
                outcome
            })
            .await
            .expect("saving an outcome does not panic");
            me.calls().insert(call, Held::Finished(outcome));
            me.finished.notify_one();
        });
    }

    #[allow(clippy::too_many_arguments)] // 就是一条 Start 的内容，加上两个与外面相连的句柄
    async fn execute(
        self: Arc<Self>,
        call: CallId,
        seq: Seq,
        cwd: String,
        secrets: Secrets,
        operation: Operation,
        stop: watch::Receiver<Option<Stop>>,
        live: Arc<Mutex<Live>>,
    ) -> Outcome {
        let me = self.clone();
        let prepared = blocking(move || -> Result<PathBuf> {
            me.journal.begin(call, seq).context("could not record it before starting")?;
            let cwd = files::resolve(&me.home, &me.home, &cwd);
            std::fs::create_dir_all(&cwd).with_context(|| format!("create {}", cwd.display()))?;
            Ok(cwd)
        });
        let cwd = match prepared.await {
            Ok(cwd) => cwd,
            Err(e) => return bounded(call, Outcome::Failed(nothing_done(e))),
        };
        let home = self.home.clone();
        let outcome = match operation {
            Operation::Shell(op) => {
                let show = |bytes: &[u8]| lock(&live).push(bytes);
                shell::run(&op, &cwd, &home, &secrets, stop, show).await
            }
            Operation::ReadFile(op) => match blocking(move || files::read(&cwd, &home, &op)).await {
                Ok(chunk) => Outcome::Done(Done::ReadFile(chunk)),
                Err(e) => Outcome::Failed(nothing_done(e)),
            },
            Operation::WriteFiles(op) => match blocking(move || files::write(&cwd, &home, &op)).await {
                Ok(()) => Outcome::Done(Done::WriteFiles),
                Err(failure) => Outcome::Failed(failure),
            },
            Operation::McpList(op) => self.servers.list(op, cwd, secrets, stop).await,
            Operation::McpCall(op) => self.servers.call(op, cwd, secrets, stop).await,
            Operation::ListDir(op) => match blocking(move || files::list(&cwd, &op)).await {
                Ok(listing) => Outcome::Done(Done::ListDir(listing)),
                Err(e) => Outcome::Failed(nothing_done(e)),
            },
        };
        bounded(call, outcome)
    }

    pub fn cancel(&self, call: CallId) {
        match self.calls().get(&call) {
            Some(Held::Running { stop, .. }) => request(stop, Stop::Canceled),
            Some(Held::Finished(_)) | None => {}
        }
    }

    /// 服务端存好了结局。
    pub fn forget(&self, call: CallId) {
        {
            let mut calls = self.calls();
            match calls.get(&call) {
                Some(Held::Finished(_)) => calls.remove(&call),
                Some(Held::Running { .. }) | None => return,
            };
        }
        if let Err(e) = self.journal.forget(call) {
            tracing::warn!(%call, "could not clean up the journal: {e:#}");
        }
    }

    /// 等到有新结局。
    pub async fn finished(&self) {
        self.finished.notified().await;
    }

    /// 换了连接：展示过的输出再给一遍。
    pub fn rewind(&self) {
        for held in self.calls().values_mut() {
            match held {
                Held::Running { live, .. } => lock(live).rewind(),
                Held::Finished(_) => {}
            }
        }
    }

    /// 取在跑的命令的新输出。
    pub fn progress(&self) -> Vec<ToServer> {
        let mut calls = self.calls();
        let new = calls.iter_mut().filter_map(|(call, held)| match held {
            Held::Running { live, .. } => {
                lock(live).take().map(|p| ToServer::Progress { call: *call, from: p.from, to: p.to, text: p.text })
            }
            Held::Finished(_) => None,
        });
        new.collect()
    }

    /// 取一个不在 `reported` 的结局，并加进去。一次一个：结局可能很大，不同时复制。
    pub fn outcome(&self, reported: &mut HashSet<CallId>) -> Option<ToServer> {
        let calls = self.calls();
        reported.retain(|call| calls.contains_key(call));
        calls.iter().find_map(|(call, held)| match held {
            Held::Finished(outcome) if reported.insert(*call) => {
                Some(ToServer::Finished { call: *call, outcome: outcome.clone() })
            }
            Held::Finished(_) | Held::Running { .. } => None,
        })
    }

    /// 退出之前：结束在跑的命令，等它们的结局（被中断）落盘。
    pub async fn shutdown(&self) {
        loop {
            let running = {
                let calls = self.calls();
                let running = calls.values().filter_map(|held| match held {
                    Held::Running { stop, .. } => Some(stop),
                    Held::Finished(_) => None,
                });
                running.inspect(|stop| request(stop, Stop::Shutdown)).count()
            };
            if running == 0 {
                return self.servers.close().await;
            }
            self.finished.notified().await;
        }
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        // 让外层按「执行途中出错」报告
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

fn lock(live: &Mutex<Live>) -> MutexGuard<'_, Live> {
    live.lock().expect("no code panics while holding the output")
}

fn nothing_done(e: anyhow::Error) -> Failure {
    Failure { effect: Effect::Nothing, message: format!("{e:#}") }
}

/// 说明文字也要有界，结局才一定发得出去。
const MAX_REASON: usize = 16 << 10;

/// 各种操作自己都限制了大小，这里兜底：一条消息装不下的结局永远报不上去，连接会一直断了又连。
fn bounded(call: CallId, outcome: Outcome) -> Outcome {
    let cut = |Failure { effect, mut message }: Failure| {
        message.truncate(message.floor_char_boundary(MAX_REASON));
        Failure { effect, message }
    };
    let report = match outcome {
        Outcome::Failed(failure) => ToServer::Finished { call, outcome: Outcome::Failed(cut(failure)) },
        outcome @ (Outcome::Done(_) | Outcome::Interrupted) => ToServer::Finished { call, outcome },
    };
    let size = encoded(&report);
    let ToServer::Finished { outcome, .. } = report else { unreachable!("it was just built") };
    if size <= MAX_MESSAGE {
        return outcome;
    }
    let effect = match outcome {
        Outcome::Done(Done::ReadFile(_) | Done::ListDir(_) | Done::McpList(_)) => Effect::Nothing,
        Outcome::Done(Done::Shell(_) | Done::WriteFiles | Done::McpCall(_)) => Effect::Unknown,
        Outcome::Failed(_) | Outcome::Interrupted => Effect::Unknown,
    };
    let message = format!("结果太大（编码后 {size} 字节，最多 {MAX_MESSAGE}），送不回来");
    Outcome::Failed(Failure { effect, message })
}

/// 编码后多少字节。
fn encoded(message: &impl Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, message).expect("counting does not fail");
    count.0
}

/// 先来的理由算数。
fn request(stop: &watch::Sender<Option<Stop>>, why: Stop) {
    stop.send_if_modified(|current| {
        let first = current.is_none();
        current.get_or_insert(why);
        first
    });
}

#[cfg(test)]
mod tests {
    use muliao_protocol::{McpPart, McpSaid};

    use super::*;

    #[test]
    fn an_outcome_that_cannot_be_sent_becomes_a_failure() {
        let said = |parts| {
            let parts = vec![McpPart::Text { text: String::new() }; parts];
            bounded(CallId::new(), Outcome::Done(Done::McpCall(McpSaid { parts, is_error: false })))
        };
        assert!(matches!(said(1000), Outcome::Done(_)));
        let Outcome::Failed(Failure { effect, message }) = said(1_000_000) else { panic!("it is too large") };
        assert!(effect == Effect::Unknown && message.contains("太大"), "{message}");
        let long = Failure { effect: Effect::Nothing, message: "长".repeat(MAX_MESSAGE) };
        let Outcome::Failed(Failure { effect, message }) = bounded(CallId::new(), Outcome::Failed(long)) else {
            panic!("it failed")
        };
        assert!(effect == Effect::Nothing && message.len() <= MAX_REASON);
    }
}
