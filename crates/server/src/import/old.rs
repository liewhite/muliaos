//! 旧系统（Scala）存的样子：数据库里的 JSON、资源目录里的文件。字段都写全、多一个就报错，免得有什么没搬到还不知道。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;
use uuid::Uuid;

use crate::sessions::Origin;

/// 旧系统的目录，只读。
pub struct Old {
    /// 一个读事务开着，所以看到的是同一刻
    pub db: Connection,
    pub home: PathBuf,
    /// 各 agent 的工作目录在哪里
    pub workspaces: PathBuf,
}

#[derive(Deserialize)]
struct Settings {
    general: General,
}

#[derive(Deserialize)]
struct General {
    data_dir: PathBuf,
}

impl Old {
    pub fn open(home: &Path) -> Result<Self> {
        let settings: Settings = toml_file(&home.join("config.toml"))?;
        let path = home.join("data/muliao.db");
        // 没有 -wal 就是没人在用，也不许 SQLite 为了读它去建
        let mode = if path.with_extension("db-wal").exists() { "mode=ro" } else { "immutable=1" };
        let text = path.to_str().context("the path is not UTF-8")?;
        ensure!(!text.contains(['?', '#', '%']), "{text} cannot be written as a URI");
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let db = Connection::open_with_flags(format!("file:{text}?{mode}"), flags)
            .with_context(|| format!("open {text}"))?;
        db.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -262144; BEGIN")?;
        Ok(Self { db, home: home.into(), workspaces: settings.general.data_dir.join("workspaces") })
    }

    pub fn count(&self, query: &str) -> Result<i64> {
        self.db.query_row(query, [], |r| r.get(0)).with_context(|| query.to_string())
    }
}

/// 读 TOML；报错里不带内容，里面可能有密钥。
pub fn toml_file<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    toml::from_str(&text).map_err(|e| {
        let why = crate::text::expected(e.message()).map(|what| format!("expected {what}"));
        anyhow::anyhow!("{}: {}", path.display(), why.unwrap_or_else(|| e.message().into()))
    })
}

/// 读 JSON；报错里只有位置。
pub fn json<T: DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text)
        .map_err(|e| anyhow::anyhow!("unreadable JSON: {:?} at column {}", e.classify(), e.column()))
}

/// 旧编号是 12 或 16 位十六进制，或已经是 uuid；短的在后面补零，开头不变。
pub fn uuid(id: &str) -> Result<String> {
    if id.len() == 36 {
        return Ok(id.parse::<Uuid>().with_context(|| format!("odd id {id}"))?.to_string());
    }
    ensure!(matches!(id.len(), 12 | 16) && id.bytes().all(|b| b.is_ascii_hexdigit()), "odd id {id}");
    Ok(format!("{id:0<32}").parse::<Uuid>()?.to_string())
}

// ---- 时间线 ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Body {
    Context {
        text: String,
    },
    Mail {
        letter: Letter,
    },
    #[serde(rename_all = "camelCase")]
    Reply {
        parts: Vec<Part>,
        model: String,
        usage: Usage,
        stop_reason: Option<String>,
        interrupted: bool,
    },
    /// 摘要，和原样留着的从哪一条开始
    Compaction {
        summary: String,
        from: i64,
    },
    Notice {
        #[serde(rename = "kind")]
        _kind: IgnoredAny,
        text: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Letter {
    pub source: Source,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
    /// 在等这条的答复；搬完没人等了
    #[serde(default, rename = "replyTo")]
    _reply_to: IgnoredAny,
    #[serde(default, rename = "checkIn")]
    _check_in: IgnoredAny,
}

#[derive(Deserialize)]
pub enum Source {
    User {},
    Trigger { name: String },
    Issue { id: i64 },
    Delegation { agent: String },
    Event { kind: EventKind },
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    Wake,
    CheckIn,
    Job,
    Delegation,
}

impl Source {
    /// 照新系统的叫法；用户的是 None。
    pub fn label(self) -> Option<(Origin, String)> {
        match self {
            Self::User {} => None,
            Self::Trigger { name } => Some((Origin::Trigger, format!("触发器 {name}"))),
            Self::Issue { id } => Some((Origin::Issue, format!("issue #{id}"))),
            Self::Delegation { agent } => Some((Origin::Agent, format!("agent {agent}"))),
            Self::Event { kind } => Some(match kind {
                EventKind::Wake => (Origin::Wake, "你约的唤醒".into()),
                EventKind::CheckIn => (Origin::Check, "定时检查".into()),
                EventKind::Job => (Origin::Job, "后台任务".into()),
                EventKind::Delegation => (Origin::Thread, "你委派的 thread".into()),
            }),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Part {
    Text {
        text: String,
        #[serde(default, rename = "seal")]
        _seal: IgnoredAny,
    },
    Reasoning {
        block: Seal,
    },
    ToolCall {
        id: String,
        name: String,
        args: String,
        #[serde(default, rename = "seal")]
        _seal: IgnoredAny,
    },
}

#[derive(Deserialize)]
pub struct Seal {
    pub data: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ToolResult {
    pub content: Vec<Content>,
    pub is_error: bool,
}

#[derive(Deserialize)]
pub enum Content {
    Text { text: String },
    Image { sha256: String },
}

/// `share_file` 的结果。更早的写成 Markdown 链接。
#[derive(Deserialize)]
pub struct Shared {
    pub id: String,
}

// ---- 看板 ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Activity {
    Created {
        #[serde(default)]
        files: Vec<String>,
    },
    Commented {
        text: String,
        #[serde(default)]
        files: Vec<String>,
    },
    HandedOver {
        note: String,
    },
    SentBack {
        reason: String,
    },
    Approved {},
    Started {},
    Stopped {},
    TitleChanged {
        from: String,
        to: String,
    },
    DescriptionChanged {},
    StatusChanged {
        from: String,
        to: String,
    },
    PriorityChanged {
        from: String,
        to: String,
    },
    OwnerChanged {
        from: Option<String>,
        to: Option<String>,
    },
    AssigneeChanged {
        from: Option<String>,
        to: Option<String>,
    },
    DependsChanged {
        from: Vec<i64>,
        to: Vec<i64>,
    },
    UpstreamChanged {
        upstream: i64,
        from: String,
        to: String,
    },
    SessionFailed {
        error: String,
    },
    SessionReplaced {
        agent: String,
        replaced: String,
    },
    DeliveryFailed {
        agent: String,
        reason: String,
    },
}

// ---- 触发器 ----

#[derive(Deserialize)]
#[serde(tag = "kind")]
pub enum TriggerConfig {
    Schedule {
        cron: String,
    },
    Once {
        at: String,
    },
    #[serde(rename_all = "camelCase")]
    Stream {
        command: String,
        #[serde(default)]
        secrets: Vec<String>,
        debounce_seconds: f64,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Precheck {
    pub command: String,
    pub fire_when: crate::triggers::FireWhen,
    #[serde(default)]
    pub secrets: Vec<String>,
}

// ---- 资源目录 ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentFile {
    pub description: String,
    pub model: Option<String>,
    pub group: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AccessFile {
    pub roles: std::collections::BTreeMap<String, Grants>,
    pub agents: std::collections::BTreeMap<String, Grants>,
}

/// 一个角色，或一个 agent 自己的。
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Grants {
    pub description: String,
    pub roles: Vec<String>,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

/// 三种存法，必有其一。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretFile {
    #[serde(default)]
    pub description: String,
    pub usage: Option<String>,
    pub ciphertext: Option<String>,
    pub passkey: Option<crate::vault::PasskeyBox>,
    pub value: Option<String>,
    pub keypair: Option<String>,
    pub address: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpFile {
    pub transport: String,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    pub url: Option<String>,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}
