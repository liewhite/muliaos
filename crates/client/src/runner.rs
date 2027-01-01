//! 手里的全部执行。连接断不断与它无关：连接只来取进度和结局。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use muliao_protocol::{CallId, Epoch, Machine, Operation, Outcome, Seq, ToServer, VERSION};
use tokio::sync::{Notify, watch};

use crate::files;
use crate::journal::Journal;
use crate::output::Live;
use crate::shell::{self, Stop};

enum Held {
    Running { stop: watch::Sender<Option<Stop>>, live: Live },
    Finished(Outcome),
}

pub struct Runner {
    journal: Journal,
    home: PathBuf,
    calls: Mutex<HashMap<CallId, Held>>,
    /// 有了新结局
    finished: Notify,
}

impl Runner {
    pub fn new(journal: Journal, left: Vec<(CallId, Outcome)>, home: PathBuf) -> Arc<Self> {
        let calls = left.into_iter().map(|(id, outcome)| (id, Held::Finished(outcome))).collect();
        Arc::new(Self { journal, home, calls: Mutex::new(calls), finished: Notify::new() })
    }

    fn calls(&self) -> MutexGuard<'_, HashMap<CallId, Held>> {
        self.calls.lock().expect("no code panics while holding the calls")
    }

    pub fn accept(&self, epoch: Epoch) -> Result<()> {
        self.journal.accept(epoch)
    }

    /// 又连上了，说第一句。
    pub fn hello(&self, machine: Machine) -> ToServer {
        ToServer::Hello {
            version: VERSION,
            journal: self.journal.id(),
            attempt: self.journal.attempt(),
            machine,
            held: self.calls().keys().copied().collect(),
            last: self.journal.last(),
        }
    }

    /// 开始执行；认识的编号忽略。
    pub fn start(
        self: &Arc<Self>,
        call: CallId,
        seq: Seq,
        cwd: String,
        secrets: BTreeMap<String, String>,
        operation: Operation,
    ) {
        let (stop, stopped) = watch::channel(None);
        {
            let mut calls = self.calls();
            if calls.contains_key(&call) {
                return;
            }
            calls.insert(call, Held::Running { stop, live: Live::default() });
        }
        let me = self.clone();
        tokio::spawn(async move {
            let worker = tokio::spawn(me.clone().execute(call, seq, cwd, secrets, operation, stopped));
            let outcome = worker.await.unwrap_or_else(|e| {
                tracing::error!(%call, "the execution panicked: {e}");
                Outcome::Interrupted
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

    async fn execute(
        self: Arc<Self>,
        call: CallId,
        seq: Seq,
        cwd: String,
        secrets: BTreeMap<String, String>,
        operation: Operation,
        stop: watch::Receiver<Option<Stop>>,
    ) -> Outcome {
        let prepare = {
            let me = self.clone();
            tokio::task::spawn_blocking(move || -> Result<PathBuf> {
                me.journal.begin(call, seq).context("not executed, could not record it")?;
                let cwd = files::resolve(&me.home, &me.home, &cwd);
                std::fs::create_dir_all(&cwd).with_context(|| format!("create {}", cwd.display()))?;
                Ok(cwd)
            })
        };
        let result = match prepare.await.expect("preparing does not panic") {
            Err(e) => Err(e),
            Ok(cwd) => match operation {
                Operation::Shell(op) => {
                    shell::run(&op, &cwd, &self.home, &secrets, stop, |bytes| self.show(call, bytes)).await
                }
                Operation::ReadFile(op) => self.blocking(move |home| files::read(&cwd, home, &op)).await,
                Operation::WriteFiles(op) => self.blocking(move |home| files::write(&cwd, home, &op)).await,
            },
        };
        result.unwrap_or_else(|e| {
            let mut message = format!("{e:#}");
            // 说明文字也要有界，结局才一定发得出去
            message.truncate(message.floor_char_boundary(16 << 10));
            Outcome::Failed { message }
        })
    }

    async fn blocking(
        &self,
        work: impl FnOnce(&std::path::Path) -> Result<Outcome> + Send + 'static,
    ) -> Result<Outcome> {
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || work(&home)).await?
    }

    fn show(&self, call: CallId, bytes: &[u8]) {
        match self.calls().get_mut(&call) {
            Some(Held::Running { live, .. }) => live.push(bytes),
            Some(Held::Finished(_)) | None => unreachable!("a running call is held as running"),
        }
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
                Held::Running { live, .. } => live.rewind(),
                Held::Finished(_) => {}
            }
        }
    }

    /// 取在跑的命令的新输出。
    pub fn progress(&self) -> Vec<ToServer> {
        let mut calls = self.calls();
        let new = calls.iter_mut().filter_map(|(call, held)| match held {
            Held::Running { live, .. } => {
                live.take().map(|p| ToServer::Progress { call: *call, from: p.from, to: p.to, text: p.text })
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
                return;
            }
            self.finished.notified().await;
        }
    }
}

/// 先来的理由算数。
fn request(stop: &watch::Sender<Option<Stop>>, why: Stop) {
    stop.send_if_modified(|current| {
        let first = current.is_none();
        current.get_or_insert(why);
        first
    });
}
