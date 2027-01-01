//! 替用户看工作目录里有什么。文件在客户端机器上，每次都现读；出不了目录由客户端把关（它才知道符号链接指到哪）。

use std::time::Duration;

use muliao_protocol::{FileChunk, Limit, ListDir, Listing, Primitive, ReadFile};
use rusqlite::Transaction;
use tokio::time::timeout;

use crate::agents::{self, AgentId, Workspace};
use crate::db::Db;
use crate::execution::{self, Execution, Settled, SubmitError};
use crate::refused::Refused;

/// 客户端多久没有回应就不等了。
const PATIENCE: Duration = Duration::from_secs(30);

/// 为什么看不到。
#[derive(Debug, thiserror::Error)]
pub enum BrowseError {
    #[error("客户端 {0} 不在线或没有回应，等它连上才看得到那里的文件")]
    Offline(String),
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for BrowseError {
    fn from(e: anyhow::Error) -> Self {
        e.downcast().map_or_else(Self::Internal, |Refused(why)| Self::Refused(why))
    }
}

/// 一个 agent 工作目录里的一个目录，只看得到它里面的。
#[derive(Clone)]
pub struct Tree {
    execution: Execution,
    workspace: Workspace,
    /// 客户端的名字
    client: String,
    within: String,
}

impl Tree {
    /// `within`：工作目录里的哪个目录，空的是它自己。
    pub async fn open(db: &Db, execution: &Execution, agent: AgentId, within: String) -> Result<Self, BrowseError> {
        let find = move |tx: &Transaction| {
            let workspace = agents::get(tx, agent)?.config.workspace;
            let client = execution::clients(tx)?.into_iter().find(|c| c.id == workspace.client);
            Ok((workspace, client.map(|c| c.name)))
        };
        let (workspace, client) = db.read(find).await?;
        let client = client.ok_or_else(removed)?;
        Ok(Self { execution: execution.clone(), workspace, client, within })
    }

    /// 没有这个目录就是 None。
    pub async fn list(&self, path: &str) -> Result<Option<Listing>, BrowseError> {
        self.ask(ListDir { within: self.within.clone(), path: path.into() }).await
    }

    pub async fn read(&self, path: &str, offset: u64, limit: Limit) -> Result<FileChunk, BrowseError> {
        self.ask(ReadFile { path: path.into(), within: Some(self.within.clone()), offset, limit }).await
    }

    async fn ask<P: Primitive>(&self, operation: P) -> Result<P::Done, BrowseError> {
        let offline = || BrowseError::Offline(self.client.clone());
        // 执行领域会一直等到客户端连上，用户不会
        if !self.execution.is_online(self.workspace.client) {
            return Err(offline());
        }
        let request = self.workspace.request(operation, Default::default());
        match timeout(PATIENCE, self.execution.repeatable(request)).await {
            Ok(Ok(Settled::Done(done))) => Ok(done),
            Ok(Ok(Settled::Failed(failure))) => Err(BrowseError::Refused(failure.message)),
            // 客户端中途断了或重启了，再打开一次就行
            Ok(Ok(Settled::NotExecuted(_) | Settled::Unknown(_))) | Err(_) => Err(offline()),
            Ok(Err(SubmitError::NoSuchClient)) => Err(removed()),
            Ok(Err(e @ SubmitError::TooLarge(_))) => Err(BrowseError::Refused(e.to_string())),
            Ok(Err(SubmitError::Internal(e))) => Err(BrowseError::Internal(e)),
        }
    }
}

fn removed() -> BrowseError {
    BrowseError::Refused("工作目录所在的客户端已经移除，先给 agent 换一个工作目录".into())
}
