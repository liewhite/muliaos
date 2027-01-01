//! muliao 服务端。设计见 docs/rewrite.md。

pub mod db;
pub mod execution;
pub mod models;
pub mod sessions;
pub mod tools;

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
    #[serde(default)]
    pub sessions: sessions::Settings,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let config: Self = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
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
const SCHEMAS: [db::Schema; 2] = [execution::SCHEMA, sessions::SCHEMA];

/// 占着一份数据：一份数据只许一个服务端。丢弃或进程退出时释放。
pub struct DataLock(#[allow(dead_code)] File);

/// 一直对外服务，客户端从这时起连得上。
pub async fn serve(listener: tokio::net::TcpListener, execution: &execution::Execution) -> Result<()> {
    Ok(axum::serve(listener, execution.router()).await?)
}
