//! 执行领域：把要在客户端上做的事存库、派发、收结局。协议与不变量见 docs/rewrite.md「执行协议」。
//!
//! 别的领域和它在同一个库里，所以把自己的改动和对它的调用放进**同一个写事务**，中途在哪里退出都不会重复执行、也不会
//! 丢结局：
//! 1. 记下编号，同时 [`Execution::submit`]；
//! 2. [`Execution::wait`] 等结局（重启后接着等就是）；
//! 3. 存好结局，同时 [`release`]。中途不要了就 [`Execution::abandon`]，也和自己的改动一起。
//!
//! 提交后要让它马上知道的，由返回的 [`Notice`] 在事务提交之后送出。
//! 读文件没有副作用，用 [`Execution::read`]，不必存编号。

mod link;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use muliao_protocol::{Attempt, CallId, Done, Epoch, Failure, JournalId, MAX_REQUEST, Machine, Primitive, Secrets};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::db::{After, Db, Schema};
use crate::refuse;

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

/// 一次执行的编号，带着它是哪种操作。
#[derive(Debug)]
pub struct Call<P>(CallId, PhantomData<fn() -> P>);

impl<P> Call<P> {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self::restore(CallId::new())
    }

    /// 从自己存下的编号恢复。种类说错了，等结局时会报错。
    pub fn restore(id: CallId) -> Self {
        Self(id, PhantomData)
    }

    pub fn id(self) -> CallId {
        self.0
    }
}

impl<P> Clone for Call<P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P> Copy for Call<P> {}

/// 要做的一件事。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request<P> {
    pub client: ClientId,
    /// 工作目录，不存在就建
    pub cwd: String,
    /// 环境变量名 → 注入哪个 secret
    pub secrets: BTreeMap<String, SecretRef>,
    pub operation: P,
}

/// 没能提交。
#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    #[error("too large for one execution: {0} bytes encoded, at most {MAX_REQUEST}")]
    TooLarge(usize),
    #[error("no such client")]
    NoSuchClient,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

/// 一次执行最后怎么样了。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Settled<T = Done> {
    Done(T),
    /// 没做成；改动了什么看 [`Failure::effect`]
    Failed(Failure),
    /// 肯定没执行
    NotExecuted(WhyNot),
    /// 说不准：可能已经生效，先核实再决定要不要重做
    Unknown(WhyUnknown),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum WhyNot {
    /// 还没开始就取消了
    Canceled,
    /// 不让用要的 secret
    SecretDenied(String),
    /// 存下的请求读不出来
    Unreadable(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhyUnknown {
    /// 客户端中途退出过，命令甚至可能还在跑
    Interrupted,
    /// 派发过，但客户端重装、被移除，或这边的数据库从备份恢复过
    Lost,
    /// 客户端报上来的是另一种操作的结果
    Mismatched,
    /// 已要求结束，没等它的结局
    Abandoned,
    /// 服务端自己在做，中途重启了
    ServerRestarted,
}

impl Settled {
    /// 认定是这种操作的结局；不是就是错误。
    pub fn of<P: Primitive>(self) -> Result<Settled<P::Done>> {
        Ok(match self {
            Self::Done(done) => Settled::Done(P::done(done).context("this execution is of another kind")?),
            Self::Failed(failure) => Settled::Failed(failure),
            Self::NotExecuted(why) => Settled::NotExecuted(why),
            Self::Unknown(why) => Settled::Unknown(why),
        })
    }
}

/// 指着 vault 里的一个 secret，连同谁被准许用它。由 vault 签发和解释，这里只存。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretRef(pub String);

/// 派发那一刻取 secret 的值：客户端可能离线很久，准不准用以那时为准。
pub trait SecretSource: Send + Sync {
    /// 环境变量名 → 引用，换成环境变量名 → 值。同一客户端后面的派发等着它，等几秒还没有就当作一时取不到。
    fn reveal(&self, refs: BTreeMap<String, SecretRef>) -> Reveal;
}

pub type Reveal = Pin<Box<dyn Future<Output = Result<Secrets, RevealError>> + Send>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevealError {
    /// 没有、没授权：这次执行就此作罢
    Denied(String),
    /// 一时取不到：留着，稍后再试
    Unavailable(String),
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
        let begin = |tx: &Transaction| {
            store::abandon_orphans(tx)?;
            store::next_epoch(tx)
        };
        let epoch = db.write(begin).await?;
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

    /// 移除客户端并断开它：没派发过的执行取消，派发过的记为 [`WhyUnknown::Lost`]。它机器上在跑的命令不受影响，接着跑完。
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

    /// 在调用方的写事务里提交：存下来，提交后尽快派发；客户端不在线就等它连上。返回错误时什么也没写。
    pub fn submit<P: Primitive>(
        &self,
        tx: &Transaction,
        call: Call<P>,
        request: Request<P>,
    ) -> Result<Notice, SubmitError> {
        self.insert(tx, call, request, store::WantedBy::Owner)
    }

    fn insert<P: Primitive>(
        &self,
        tx: &Transaction,
        call: Call<P>,
        request: Request<P>,
        wanted_by: store::WantedBy,
    ) -> Result<Notice, SubmitError> {
        let Request { client, cwd, secrets, operation } = request;
        let entry = store::Entry::new(client, cwd, &secrets, &operation.into())?;
        let size = entry.size();
        if size > MAX_REQUEST {
            return Err(SubmitError::TooLarge(size));
        }
        if !store::is_usable(tx, client)? {
            return Err(SubmitError::NoSuchClient);
        }
        store::insert(tx, call.id(), &entry, wanted_by)?;
        Ok(Notice { execution: self.clone(), client: Some(client) })
    }

    /// 做一件重来多少次都一样的事并等到结果，比如读文件。编号不用存：中途不等了或者重启，它就作废，再做一次就是。
    pub async fn repeatable<P: Primitive>(&self, request: Request<P>) -> Result<Settled<P::Done>, SubmitError> {
        let (me, call) = (self.clone(), Call::new());
        let (mut reply, result) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let work = async {
                let insert = {
                    let me = me.clone();
                    move |tx: &Transaction| Ok(me.insert(tx, call, request, store::WantedBy::Process))
                };
                me.0.db.write(insert).await??.send();
                Ok(me.wait(call).await?)
            };
            let done = tokio::select! {
                done = work => Some(done),
                () = reply.closed() => None,
            };
            let forget = {
                let me = me.clone();
                move |tx: &Transaction| me.abandon(tx, call.id())
            };
            match me.0.db.write(forget).await {
                Ok((_, notice)) => notice.send(),
                Err(e) => tracing::error!("forget a repeatable execution: {e:#}"),
            }
            if let Some(done) = done {
                let _ = reply.send(done);
            }
        });
        result.await.context("the execution panicked")?
    }

    /// 在调用方的写事务里说不要了，不论走到哪一步：要求结束，以后有了结局自动忘掉。返回现在知道的：已经有的结局，
    /// 肯定没执行，或说不准。
    pub fn abandon(&self, tx: &Transaction, id: CallId) -> Result<(Settled, Notice)> {
        let (settled, client) = store::abandon(tx, id)?;
        Ok((settled, Notice { execution: self.clone(), client }))
    }

    /// 没有要告诉谁的。
    pub fn nothing_to_tell(&self) -> Notice {
        Notice { execution: self.clone(), client: None }
    }

    /// 要求结束，结局照样等得到。已经有结局的不变。
    pub async fn cancel(&self, id: CallId) -> Result<()> {
        let committed = move |me: &Self, client: &ClientId| {
            me.0.settled.notify_waiters();
            me.wake(*client);
        };
        self.change(move |tx| store::cancel(tx, id), committed).await?;
        Ok(())
    }

    /// 等到有结局。不再等不影响执行。没提交过的编号是错误。
    pub async fn wait<P: Primitive>(&self, call: Call<P>) -> Result<Settled<P::Done>> {
        loop {
            let mut changed = std::pin::pin!(self.0.settled.notified());
            // 先登记再查，查完到开始等之间的变化才不会漏
            changed.as_mut().enable();
            if let Some(settled) = self.settled(call).await? {
                return Ok(settled);
            }
            changed.await;
        }
    }

    /// 有了结局没有，不等。没提交过的编号是错误。
    pub async fn settled<P: Primitive>(&self, call: Call<P>) -> Result<Option<Settled<P::Done>>> {
        let id = call.id();
        self.0.db.read(move |tx| store::settled(tx, id)).await?.map(Settled::of::<P>).transpose()
    }

    /// 在跑的命令最近的输出，只用于展示。
    pub fn recent_output(&self, id: CallId) -> Option<String> {
        self.live().get(&id).map(|l| l.text.clone())
    }

    /// 在跑的命令到现在输出了多少字节，可能偏少；不知道就是 None。
    pub fn produced(&self, id: CallId) -> Option<u64> {
        self.live().get(&id).map(|l| l.end)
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

/// 事务里改了执行，提交之后要告诉在等的和负责派发的。不送出去也不会错，只是要等客户端重连才处理。
#[must_use = "commit the transaction, then send it"]
pub struct Notice {
    execution: Execution,
    client: Option<ClientId>,
}

impl Notice {
    pub fn send(&self) {
        self.execution.0.settled.notify_waiters();
        if let Some(client) = self.client {
            self.execution.wake(client);
        }
    }
}

impl From<Notice> for After {
    fn from(notice: Notice) -> Self {
        Self::new(move || notice.send())
    }
}

/// 在调用方的写事务里：结局已经和自己的数据一起存好，忘掉它。还没有结局的不能忘；已经忘掉的什么也不做。
pub fn release(tx: &Transaction, id: CallId) -> Result<()> {
    store::release(tx, id)
}

/// 登记一个客户端，返回它的令牌。库里只存哈希，令牌只在这里出现一次。服务在跑时也可以从别的进程调。
pub async fn add_client(db: &Db, name: &str) -> Result<(ClientId, String)> {
    let name = name.trim().to_string();
    if name.is_empty() {
        refuse!("客户端要有名字");
    }
    let (id, token) = (ClientId(Uuid::new_v4()), new_token());
    let hash = token_hash(&token);
    db.write(move |tx| store::add_client(tx, id, &name, &hash)).await?;
    Ok((id, token))
}

/// 库里还没有这个编号的客户端就加上，返回它的令牌；已经有的不动。
pub fn adopt_client(tx: &Transaction, id: ClientId, name: &str) -> Result<Option<String>> {
    if store::clients(tx)?.iter().any(|c| c.id == id) {
        return Ok(None);
    }
    let token = new_token();
    store::add_client(tx, id, name, &token_hash(&token))?;
    Ok(Some(token))
}

fn new_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// 还在、没被移除的客户端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub id: ClientId,
    pub name: String,
    /// 连上过才知道
    pub machine: Option<Machine>,
    /// 最近一次连上的时间，Unix 毫秒
    pub connected_at: Option<i64>,
}

/// 它还在，没被移除。
pub fn has_client(tx: &Transaction, id: ClientId) -> Result<bool> {
    Ok(clients(tx)?.iter().any(|c| c.id == id))
}

pub fn clients(tx: &Transaction) -> Result<Vec<Client>> {
    store::clients(tx)
}

fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token))
}
