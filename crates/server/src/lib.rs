//! muliao 服务端。设计见 docs/rewrite.md。

pub mod agents;
pub mod board;
pub mod db;
pub mod execution;
pub mod library;
pub mod mcp;
pub mod models;
pub mod refused;
pub mod roster;
pub mod sessions;
mod text;
pub mod tools;
pub mod transcribe;
pub mod triggers;
pub mod vault;
pub mod web;
pub mod web_tools;
mod workspace;

use std::fs::{self, File, TryLockError};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use jiff::tz::TimeZone;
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
    /// 有它才有网页搜索和抓取
    pub web_tools: Option<web_tools::Settings>,
    /// 有它才有语音输入
    pub transcription: Option<transcribe::Settings>,
    /// 定时和显示时间用的时区，如 `Asia/Shanghai`；不给就用这台机器的
    #[serde(default)]
    pub timezone: Timezone,
}

/// 配置里写的时区，读配置时就认出来。
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct Timezone(pub TimeZone);

impl TryFrom<String> for Timezone {
    type Error = String;
    fn try_from(name: String) -> Result<Self, String> {
        TimeZone::get(&name).map(Self).map_err(|_| format!("there is no time zone {name}"))
    }
}

impl Default for Timezone {
    fn default() -> Self {
        Self(TimeZone::system())
    }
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
const SCHEMAS: [db::Schema; 9] = [
    execution::SCHEMA,
    agents::SCHEMA,
    library::SCHEMA,
    vault::SCHEMA,
    sessions::SCHEMA,
    board::SCHEMA,
    triggers::SCHEMA,
    mcp::SCHEMA,
    web::SCHEMA,
];

/// 装配好的各领域。[`Self::start`] 之前什么都不会自己动。
pub struct Platform {
    pub sessions: sessions::Sessions,
    pub board: board::Board,
    pub triggers: triggers::Triggers,
    pub roster: roster::Roster,
    mcp: mcp::Mcp,
    models: models::Models,
    tools: Vec<tools::Tool>,
}

impl Platform {
    /// 要在 tokio 里调用。
    pub fn new(
        db: &db::Db,
        vault: &vault::Vault,
        models: models::Settings,
        settings: sessions::Settings,
        Timezone(timezone): Timezone,
        web_tools: Option<web_tools::Settings>,
    ) -> Result<Self> {
        // cron 的库按名字认时区
        ensure!(timezone.iana_name().is_some(), "this machine's time zone has no name; set `timezone` in the config");
        let models = models::Models::new(models)?;
        let sessions = sessions::Sessions::new(db.clone(), settings, timezone.clone());
        let board = board::Board::new(db.clone(), sessions.clone(), timezone.clone());
        let triggers = triggers::Triggers::new(db.clone(), sessions.clone(), vault.clone(), timezone);
        let tools = workspace::tools(vault)
            .into_iter()
            .chain(library::tools::all(db, vault))
            .chain(board::tools::all(&board))
            .chain(triggers::tools::all(&triggers))
            .chain(web_tools.map(web_tools::all).transpose()?.unwrap_or_default());
        let (roster, tools) = roster::with_tools(tools.collect(), models.clone(), triggers.clone());
        let mcp = mcp::Mcp::new(db.clone(), vault.clone());
        Ok(Self { sessions, board, triggers, roster, mcp, models, tools })
    }

    /// 开始干活，接着做上次没做完的。只能一次。
    pub async fn start(&mut self, execution: &execution::Execution) -> Result<()> {
        // 会话一跑起来就可能用到触发器的工具，所以触发器先开始
        self.triggers.start(execution.clone())?;
        let engine = sessions::Engine {
            execution: execution.clone(),
            models: self.models.clone(),
            tools: std::mem::take(&mut self.tools),
            mcp: self.mcp.clone(),
            watchers: vec![Box::new(self.board.clone())],
        };
        self.sessions.start(engine).await
    }
}

/// 占着一份数据：一份数据只许一个服务端。丢弃或进程退出时释放。
pub struct DataLock(#[allow(dead_code)] File);

/// 一直对外服务，客户端和网页从这时起连得上。
pub async fn serve(listener: tokio::net::TcpListener, execution: &execution::Execution, web: web::Web) -> Result<()> {
    let router = execution.router().merge(web.router());
    Ok(axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await?)
}
