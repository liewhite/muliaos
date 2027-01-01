//! muliao 服务端。设计见 docs/rewrite.md。

pub mod agents;
pub mod db;
pub mod execution;
pub mod library;
pub mod models;
pub mod refused;
pub mod roster;
pub mod sessions;
mod text;
pub mod tools;
pub mod vault;
pub mod web;
mod workspace;

use std::fs::{self, File, TryLockError};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// 配置文件（TOML）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 数据目录：要高可用就放在带副本的卷上。
    pub data_dir: PathBuf,
    /// 监听地址。TLS 由前面的反向代理做。
    pub listen: SocketAddr,
    pub models: models::Settings,
    pub vault: vault::Settings,
    pub web: web::Settings,
    #[serde(default)]
    pub sessions: sessions::Settings,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let config: Self = toml::from_str(&text).map_err(|e| {
            // 它自己的写法会带上原文那一行，里面可能有密钥
            let line = e.span().map_or(0, |at| text[..at.start].matches('\n').count() + 1);
            let why = text::expected(e.message()).map(|what| format!("expected {what}"));
            anyhow::anyhow!("{}, line {line}: {}", path.display(), why.unwrap_or_else(|| e.message().into()))
        })?;
        ensure!(config.data_dir.is_absolute(), "data_dir must be an absolute path");
        Ok(config)
    }

    /// 占住这份数据；已经有服务端在用就是 None。
    pub fn lock(&self) -> Result<Option<DataLock>> {
        fs::create_dir_all(&self.data_dir)?;
        let file = File::create(self.data_dir.join("server.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(DataLock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e).context("lock the data directory"),
        }
    }

    /// 打开数据库并升级表结构。只有占住了数据才能升。
    pub fn migrate_db(&self, _: &DataLock) -> Result<db::Db> {
        db::Db::migrate(&self.db_path(), &SCHEMAS)
    }

    /// 打开正被服务端用着的数据库。
    pub fn open_db(&self) -> Result<db::Db> {
        db::Db::open(&self.db_path(), &SCHEMAS)
    }

    fn db_path(&self) -> PathBuf {
        self.data_dir.join("muliao.db")
    }
}

/// 各领域的表。
const SCHEMAS: [db::Schema; 6] =
    [execution::SCHEMA, agents::SCHEMA, library::SCHEMA, vault::SCHEMA, sessions::SCHEMA, web::SCHEMA];

/// 平台自带的全部工具，和照着它们建 agent 的 [`roster::Roster`]。
pub fn tools(db: &db::Db, vault: &vault::Vault, models: models::Models) -> (roster::Roster, Vec<tools::Tool>) {
    let tools = workspace::tools(vault).into_iter().chain(library::tools::all(db, vault));
    roster::with_tools(tools.collect(), models)
}

/// 占着一份数据：一份数据只许一个服务端。丢弃或进程退出时释放。
pub struct DataLock(#[allow(dead_code)] File);

/// 一直对外服务，客户端和网页从这时起连得上。
pub async fn serve(listener: tokio::net::TcpListener, execution: &execution::Execution, web: web::Web) -> Result<()> {
    let router = execution.router().merge(web.router());
    Ok(axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await?)
}
