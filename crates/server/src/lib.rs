//! muliao 服务端。设计见 docs/rewrite.md。

pub mod db;
pub mod execution;

use std::fs::{self, File};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// 配置文件（TOML）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 数据目录：要高可用就放在带副本的卷上。
    pub data_dir: PathBuf,
    /// 监听地址。TLS 由前面的反向代理做。
    pub listen: SocketAddr,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let config: Self = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        ensure!(config.data_dir.is_absolute(), "data_dir must be an absolute path");
        Ok(config)
    }

    pub fn open_db(&self) -> Result<db::Db> {
        fs::create_dir_all(&self.data_dir)?;
        db::Db::open(&self.data_dir.join("muliao.db"), &[execution::SCHEMA])
    }

    /// 一份数据只许一个服务端。进程退出时系统自动释放。
    pub fn lock(&self) -> Result<File> {
        fs::create_dir_all(&self.data_dir)?;
        let lock = File::create(self.data_dir.join("server.lock"))?;
        if lock.try_lock().is_err() {
            bail!("another muliao-server is using {}", self.data_dir.display());
        }
        Ok(lock)
    }
}

/// 一直对外服务。
pub async fn serve(listener: tokio::net::TcpListener, execution: &execution::Execution) -> Result<()> {
    Ok(axum::serve(listener, execution.router()).await?)
}
