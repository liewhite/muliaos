//! muliao 服务端。设计见 docs/rewrite.md。

pub mod agents;
pub mod backups;
pub mod board;
pub mod calendar;
pub mod db;
pub mod execution;
pub mod files;
pub mod history;
pub mod import;
pub mod library;
pub mod mcp;
pub mod models;
pub mod notices;
pub mod refused;
pub mod roster;
mod search;
pub mod sessions;
pub mod signing;
pub mod sites;
mod text;
pub mod tools;
pub mod transcribe;
pub mod triggers;
pub mod usage;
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
    #[serde(default)]
    pub files: files::Settings,
    /// 不给就不往设备上推，通知只在页面上看得到
    pub push: Option<notices::Settings>,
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

    pub fn open_files(&self) -> Result<files::Files> {
        files::Files::open(self.data_dir.join("files"), self.files.clone())
    }

    fn db_path(&self) -> PathBuf {
        self.data_dir.join("muliao.db")
    }
}

/// 各领域的表。
const SCHEMAS: [db::Schema; 14] = [
    execution::SCHEMA,
    agents::SCHEMA,
    library::SCHEMA,
    vault::SCHEMA,
    // 会话要往里记，升级时也要先有它
    usage::SCHEMA,
    sessions::SCHEMA,
    notices::SCHEMA,
    board::SCHEMA,
    triggers::SCHEMA,
    history::SCHEMA,
    mcp::SCHEMA,
    sites::SCHEMA,
    web::SCHEMA,
    backups::SCHEMA,
];

/// 装配好的各领域。[`Self::start`] 之前什么都不会自己动。
pub struct Platform {
    pub sessions: sessions::Sessions,
    pub notices: notices::Notices,
    pub board: board::Board,
    pub triggers: triggers::Triggers,
    pub history: history::History,
    pub roster: roster::Roster,
    backups: backups::Backups,
    pub files: files::Files,
    mcp: mcp::Mcp,
    pub vault: vault::Vault,
    models: models::Models,
    tools: Vec<tools::Tool>,
}

impl Platform {
    /// 要在 tokio 里调用。
    pub fn new(db: &db::Db, vault: &vault::Vault, files: files::Files, config: &Config) -> Result<Self> {
        let Timezone(timezone) = config.timezone.clone();
        // cron 的库按名字认时区
        ensure!(timezone.iana_name().is_some(), "this machine's time zone has no name; set `timezone` in the config");
        let models = models::Models::new(config.models.clone())?;
        let sessions = sessions::Sessions::new(db.clone(), config.sessions.clone(), timezone.clone());
        let notices = notices::Notices::new(db.clone(), config.push.clone(), models.http().clone(), |tx| {
            Ok(sessions::cards(tx)?.into_iter().map(|(asked, _)| notices::Target::Session(asked.session)).collect())
        });
        let board = board::Board::new(db.clone(), sessions.clone(), notices.clone(), timezone.clone());
        let triggers =
            triggers::Triggers::new(db.clone(), sessions.clone(), notices.clone(), vault.clone(), timezone.clone());
        let history = history::History::new(db.clone(), board.clone(), calendar::Calendar(timezone.clone()));
        let tools = workspace::tools(vault)
            .into_iter()
            .chain(sessions::tools::all(&sessions, &models, timezone.clone()))
            .chain(library::tools::all(db, vault))
            .chain(vault::tools::all(db, vault))
            .chain(board::tools::all(&board))
            .chain(triggers::tools::all(&triggers))
            .chain(history::tools::all(&history))
            .chain([notices::notify_user(&notices)])
            .chain(config.web_tools.clone().map(web_tools::all).transpose()?.unwrap_or_default());
        let (roster, tools) = roster::with_tools(tools.collect(), models.clone(), triggers.clone());
        let backups = backups::Backups::new(db.clone(), notices.clone());
        let (vault, mcp) = (vault.clone(), mcp::Mcp::new(db.clone(), vault.clone()));
        Ok(Self { sessions, notices, board, triggers, history, roster, backups, vault, files, mcp, models, tools })
    }

    /// 开始干活，接着做上次没做完的。只能一次。
    pub async fn start(&mut self, execution: &execution::Execution) -> Result<()> {
        self.notices.start();
        tokio::spawn(self.backups.clone().watch());
        // 会话一跑起来就可能用到触发器的工具，所以触发器先开始
        self.triggers.start(execution.clone())?;
        let engine = sessions::Engine {
            execution: execution.clone(),
            models: self.models.clone(),
            files: self.files.clone(),
            tools: std::mem::take(&mut self.tools),
            mcp: self.mcp.clone(),
            watchers: vec![
                Box::new(self.board.clone()),
                Box::new(self.notices.clone()),
                Box::new(self.history.clone()),
            ],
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
