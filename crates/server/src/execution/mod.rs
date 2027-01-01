//! 执行领域：把要在客户端上做的事存库、派发、收结局。协议与不变量见 docs/rewrite.md「执行协议」。
//!
//! 别的领域只管 [`Execution::submit`] 之后 [`Execution::wait`]；断线、重连、服务端重启都在里面。

mod link;
mod store;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Result, ensure};
use muliao_protocol::{Attempt, CallId, Epoch, JournalId, MAX_CONTENT, MAX_REQUEST, Operation, Outcome};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::db::{Db, Schema};

pub const SCHEMA: Schema = store::SCHEMA;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClientId(Uuid);

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for ClientId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

/// 要做的一件事。
#[derive(Debug, Clone)]
pub struct Request {
    pub client: ClientId,
    /// 工作目录，不存在就建
    pub cwd: String,
    /// 作为环境变量注入的 secret 的名字
    pub secrets: BTreeSet<String>,
    pub operation: Operation,
}

/// 一次执行最后怎么样了。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Settled {
    /// 客户端报上来的
    Finished(Outcome),
    /// 还没开始就取消了，肯定没执行
    Canceled,
    /// 派发之前就失败了，肯定没执行
    NotStarted(String),
    /// 派发过，但结局不得而知（客户端重装、被移除，或这边的数据库从备份恢复过）：可能已经生效
    Lost,
}

/// 派发那一刻按名字取 secret 的值。应当很快：同一客户端后面的派发等着它。
pub trait SecretSource: Send + Sync {
    fn reveal(&self, names: &BTreeSet<String>) -> Result<BTreeMap<String, String>>;
}

/// 一个客户端正连着的那条连接。
struct Online {
    journal: JournalId,
    /// 库里有了要它处理的变化
    wake: Arc<Notify>,
    /// 让它让位或断开
    kick: Arc<Notify>,
}

#[derive(Default)]
struct Slot {
    online: Option<Online>,
    /// 最近一次连接
    latest: Option<(JournalId, Attempt)>,
    /// 谁拿着它谁处理这个客户端：新连接要等旧连接彻底停手
    turn: Arc<tokio::sync::Mutex<()>>,
}

/// 在跑的命令最近的输出。
struct Live {
    end: u64,
    text: String,
}

struct Inner {
    db: Db,
    epoch: Epoch,
    secrets: Arc<dyn SecretSource>,
    clients: Mutex<HashMap<ClientId, Slot>>,
    live: Mutex<HashMap<CallId, Live>>,
    settled: Notify,
}

#[derive(Clone)]
pub struct Execution(Arc<Inner>);

impl Execution {
    /// 开始新的任期。
    pub async fn start(db: Db, secrets: Arc<dyn SecretSource>) -> Result<Self> {
        let epoch = db.write(store::next_epoch).await?;
        Ok(Self(Arc::new(Inner {
            db,
            epoch,
            secrets,
            clients: Mutex::default(),
            live: Mutex::default(),
            settled: Notify::new(),
        })))
    }

    /// 客户端连进来的路由。
    pub fn router(&self) -> axum::Router {
        link::router(self.clone())
    }

    /// 移除客户端并断开它：没派发过的执行取消，派发过的记为 [`Settled::Lost`]。它机器上在跑的命令不受影响，接着跑完。
    pub async fn remove_client(&self, id: ClientId) -> Result<()> {
        let committed = move |me: &Self, settled: &Vec<CallId>| {
            if let Some(online) = me.clients().get_mut(&id).and_then(|s| s.online.take()) {
                online.kick.notify_one();
            }
            settled.iter().for_each(|call| me.announce(*call));
        };
        self.change(move |tx| store::remove_client(tx, id), committed).await?;
        Ok(())
    }

    pub fn is_online(&self, id: ClientId) -> bool {
        self.clients().get(&id).is_some_and(|s| s.online.is_some())
    }

    /// 存下来并尽快派发；客户端不在线就等它连上。返回时已经落盘。
    pub async fn submit(&self, request: Request) -> Result<CallId> {
        let size = serde_json::to_string(&request.operation)?.len() + serde_json::to_string(&request.cwd)?.len();
        ensure!(size <= MAX_REQUEST, "too large for one execution: {size} bytes encoded, at most {MAX_REQUEST}");
        let back = match &request.operation {
            Operation::Shell(op) => op.output_limit,
            Operation::ReadFile(op) => op.limit,
            Operation::WriteFiles(_) => 0,
        };
        ensure!(back <= MAX_CONTENT, "one execution returns at most {MAX_CONTENT} bytes, not {back}");
        let (id, client) = (CallId::new(), request.client);
        self.change(move |tx| store::insert(tx, id, &request), move |me, ()| me.wake(client)).await?;
        Ok(id)
    }

    /// 要求结束。已经有结局的不变。
    pub async fn cancel(&self, id: CallId) -> Result<()> {
        let committed = move |me: &Self, client: &ClientId| {
            me.0.settled.notify_waiters();
            me.wake(*client);
        };
        self.change(move |tx| store::cancel(tx, id), committed).await?;
        Ok(())
    }

    /// 等到有结局。不再等不影响执行。
    pub async fn wait(&self, id: CallId) -> Result<Settled> {
        loop {
            let mut changed = std::pin::pin!(self.0.settled.notified());
            // 先登记再查，查完到开始等之间的变化才不会漏
            changed.as_mut().enable();
            if let Some(settled) = self.0.db.read(move |tx| store::settled(tx, id)).await? {
                return Ok(settled);
            }
            changed.await;
        }
    }

    /// 在跑的命令最近的输出，只用于展示。
    pub fn recent_output(&self, id: CallId) -> Option<String> {
        self.live().get(&id).map(|l| l.text.clone())
    }

    async fn settle(&self, client: ClientId, id: CallId, settled: Settled) -> Result<()> {
        self.change(move |tx| store::settle(tx, client, id, &settled), move |me, ()| me.announce(id)).await
    }

    /// 改库，提交后一定做 `committed`，即使调用方中途不等了。
    async fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
        committed: impl FnOnce(&Self, &T) + Send + 'static,
    ) -> Result<T> {
        let me = self.clone();
        self.0.db.write_then(work, move |value| committed(&me, value)).await
    }

    /// 这个执行有了结局。
    fn announce(&self, id: CallId) {
        self.live().remove(&id);
        self.0.settled.notify_waiters();
    }

    fn wake(&self, client: ClientId) {
        if let Some(online) = self.clients().get(&client).and_then(|s| s.online.as_ref()) {
            online.wake.notify_one();
        }
    }

    fn clients(&self) -> MutexGuard<'_, HashMap<ClientId, Slot>> {
        self.0.clients.lock().expect("no code panics while holding the clients")
    }

    fn live(&self) -> MutexGuard<'_, HashMap<CallId, Live>> {
        self.0.live.lock().expect("no code panics while holding the output")
    }
}

/// 登记一个客户端，返回它的令牌。库里只存哈希，令牌只在这里出现一次。服务在跑时也可以从别的进程调。
pub async fn add_client(db: &Db, name: &str) -> Result<(ClientId, String)> {
    let name = name.trim().to_string();
    ensure!(!name.is_empty(), "the client needs a name");
    let (id, token) = (ClientId(Uuid::new_v4()), format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()));
    let hash = token_hash(&token);
    db.write(move |tx| store::add_client(tx, id, &name, &hash)).await?;
    Ok((id, token))
}

fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token))
}
