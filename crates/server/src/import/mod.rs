//! 把旧系统（Scala）的全部数据搬进一个新的数据目录。设计见 docs/rewrite.md「从旧系统搬数据」。
//!
//! 只读旧系统，离线做一次：库在一个事务里写完，中途出错就什么都没写。每一行都经各领域自己的类型写进去，
//! 所以写不出新系统读不懂的。搬完什么都不会自己跑起来。

mod check;
mod old;
mod people;
mod report;
mod rest;
mod talk;
mod work;

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, bail, ensure};
use muliao_protocol::Sha256;
use rusqlite::{Connection, Row};
use sha2::Digest;

use crate::execution::{self, ClientId};
use crate::files::{File, Files};
use crate::models::ModelRef;
use crate::{Config, SCHEMAS, Timezone, agents, db};
pub use check::check;
use old::Old;
use report::{Report, Section};

/// 客户端还没登记过时叫什么。
const CLIENT: &str = "mac";

/// 搬完的结果。
pub struct Done {
    pub report: String,
    /// 新登记的客户端的令牌；原来就有它的话是 None
    pub token: Option<String>,
}

/// 旧系统的服务商在新配置里叫什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    old: String,
    new: String,
}

impl FromStr for Renamed {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        match text.split_once('=') {
            Some((old, new)) if !old.is_empty() && !new.is_empty() => Ok(Self { old: old.into(), new: new.into() }),
            _ => bail!("write a provider as <old name>=<new name>, not {text}"),
        }
    }
}

/// `home`：旧系统的目录。`client`：那些工作目录所在的客户端。新的数据目录里不能已经有 agent。
pub fn import(config: &Config, home: &Path, client: ClientId, providers: &[Renamed]) -> Result<Done> {
    let models = Models::new(config, providers)?;
    let Some(_lock) = config.lock()? else { bail!("a muliao-server is using {}", config.data_dir.display()) };
    let old = Old::open(home)?;
    let (files, mut report) = (config.open_files()?, Report::default());
    copy_files(&home.join("data/files"), &files)?;
    let uploads = Uploads::read(&old, files)?;
    let Timezone(timezone) = &config.timezone;
    let token = db::fill(&config.db_path(), &SCHEMAS, |tx| {
        ensure!(agents::all(tx)?.is_empty(), "{} already has agents", config.data_dir.display());
        let token = execution::adopt_client(tx, client, CLIENT)?;
        let present = people::import(&old, tx, client, &models, &mut report)?;
        talk::import(&old, tx, &present, &models, &uploads, &mut report)?;
        work::import(&old, tx, &present, &uploads, &mut report)?;
        rest::triggers(&old, tx, &present, timezone, &mut report)?;
        rest::notices(&old, tx, &mut report)?;
        rest::history(&old, tx)?;
        rest::usage(&old, tx, &models, &mut report)?;
        count(&old, tx, &uploads, &mut report)?;
        Ok(token)
    })?;
    Ok(Done { report: report.to_string(), token })
}

fn rows<T>(db: &Connection, query: &str, read: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
    Ok(db.prepare(query)?.query_map([], read)?.collect::<rusqlite::Result<_>>()?)
}

/// 名目、在旧库里怎么数、在新库里怎么数。
const COUNTS: [(&str, &str, &str); 27] = [
    ("agent", "SELECT count(*) FROM agent", "SELECT count(*) FROM agent"),
    ("其中归档的", "SELECT count(*) FROM agent WHERE state = 'archived'", "SELECT count(*) FROM agent WHERE archived"),
    ("会话", "SELECT count(*) FROM session", "SELECT count(*) FROM session"),
    (
        "委派开出、挂在上级下面的会话",
        "SELECT count(*) FROM session WHERE origin = 'thread'",
        "SELECT count(*) FROM session WHERE parent IS NOT NULL",
    ),
    ("时间线条目", "SELECT count(*) FROM entry", "SELECT count(*) FROM entry"),
    (
        "回复",
        "SELECT count(*) FROM entry WHERE kind = 'reply'",
        "SELECT count(*) FROM entry WHERE body ->> '$.kind' = 'reply'",
    ),
    (
        "收到的消息",
        "SELECT count(*) FROM entry WHERE kind = 'letter'",
        "SELECT count(*) FROM entry WHERE body ->> '$.kind' = 'mail'",
    ),
    ("压缩点", "SELECT count(*) FROM entry WHERE kind = 'compaction'", "SELECT count(*) FROM entry WHERE summary"),
    ("工具调用", "SELECT count(*) FROM tool_call", "SELECT count(*) FROM tool_call"),
    ("排队的消息（搬进时间线）", "SELECT count(*) FROM inbox", "SELECT count(*) FROM mail"),
    ("在等的事", "SELECT count(*) FROM wait", "SELECT count(*) FROM wait"),
    (
        "没做完的运行",
        "SELECT count(*) FROM run WHERE state NOT IN ('finished', 'failed', 'stopped')",
        "SELECT count(*) FROM session WHERE state <> 'idle'",
    ),
    ("失败的运行", "SELECT count(*) FROM run WHERE state = 'failed'", "SELECT count(*) FROM failure"),
    ("委派记录（新系统不另存，在会话里看）", "SELECT count(*) FROM delegation", "SELECT 0"),
    ("后台任务记录（新系统不另存，在会话里看）", "SELECT count(*) FROM job", "SELECT 0"),
    ("脚本的长期批准", "SELECT count(*) FROM script_grant", "SELECT count(*) FROM script_grant"),
    ("issue", "SELECT count(*) FROM issue", "SELECT count(*) FROM issue"),
    ("issue 的依赖", "SELECT count(*) FROM issue_dep", "SELECT count(*) FROM upstream"),
    ("issue 的动态", "SELECT count(*) FROM issue_event", "SELECT count(*) FROM activity"),
    (
        "处理 issue 的会话",
        "SELECT count(*) FROM session WHERE origin IN ('issue', 'replaced_issue')",
        "SELECT count(*) FROM worker",
    ),
    ("触发器", "SELECT count(*) FROM trigger_def", "SELECT count(*) FROM trigger_def"),
    (
        "其中启用着的",
        "SELECT count(*) FROM trigger_def WHERE enabled AND finished_at IS NULL",
        "SELECT count(*) FROM trigger_def WHERE phase ->> '$.kind' = 'on'",
    ),
    ("通知", "SELECT count(*) FROM notification", "SELECT count(*) FROM notice"),
    ("其中未读的", "SELECT count(*) FROM notification WHERE unread", "SELECT count(*) FROM notice WHERE unread"),
    ("推送订阅", "SELECT count(*) FROM push_subscription", "SELECT count(*) FROM push_device"),
    ("工作历史", "SELECT count(*) FROM history_entry", "SELECT count(*) FROM history"),
    ("用量", "SELECT count(*) FROM usage", "SELECT count(*) FROM usage"),
];

fn count(old: &Old, new: &Connection, uploads: &Uploads, report: &mut Report) -> Result<()> {
    let found = |query: &str| -> Result<i64> { Ok(new.query_row(query, [], |r| r.get(0))?) };
    for (what, before, after) in COUNTS {
        report.counts.push((what, old.count(before)?, found(after)?));
    }
    // 资源原来是文件，按目录数
    let assets = old.home.join("assets");
    let holders: Vec<_> = std::fs::read_dir(&assets)?.map(|e| Ok(e?.path())).collect::<Result<_>>()?;
    let holders = || holders.iter().filter(|dir| dir.is_dir());
    let inside = |kind: &str, extension: Option<&str>| -> Result<i64> {
        let mut total = 0;
        for dir in holders().map(|dir| dir.join(kind)).filter(|dir| dir.exists()) {
            for entry in std::fs::read_dir(dir)? {
                total += i64::from(entry?.path().extension().and_then(|e| e.to_str()) == extension);
            }
        }
        Ok(total)
    };
    let private = holders().filter(|dir| dir.join("memory.md").exists()).count() as i64;
    let memories = found("SELECT count(*) FROM memory")?;
    report.counts.extend([
        ("skill", inside("skills", None)?, found("SELECT count(*) FROM skill")?),
        ("记忆", private + inside("memory", Some("md"))?, memories),
        ("secret", inside("secrets", Some("toml"))?, found("SELECT count(*) FROM secret")?),
        ("MCP server", inside("mcp", Some("json"))?, found("SELECT count(*) FROM mcp_server")?),
        ("上传记录（新系统记在引用它的消息里）", old.count("SELECT count(*) FROM upload")?, uploads.by_id.len() as i64),
    ]);
    for _ in 0..old.count("SELECT count(*) FROM script_grant")? {
        report.note(Section::Skipped, "脚本的长期批准：认 skill 内容的指纹换了算法，旧的对不上；下次运行时会重新问");
    }
    Ok(())
}

// ---- 模型 ----

struct Models {
    default: ModelRef,
    providers: Vec<String>,
    /// 旧名 → 新名
    renamed: HashMap<String, String>,
}

impl Models {
    fn new(config: &Config, renamed: &[Renamed]) -> Result<Self> {
        let providers: Vec<_> = config.models.providers.keys().cloned().collect();
        let mut names = HashMap::new();
        for Renamed { old, new } in renamed {
            ensure!(providers.contains(new), "provider {new} is not in the config");
            ensure!(names.insert(old.clone(), new.clone()).is_none(), "provider {old} is renamed twice");
        }
        Ok(Self { default: config.models.default.clone(), providers, renamed: names })
    }

    /// 记录里写的模型。早先不写服务商，那时每家的模型只有一个来处。
    fn named(&self, name: &str) -> Result<ModelRef> {
        let provider = match name {
            _ if name.contains(':') => return name.parse().map_err(anyhow::Error::msg),
            _ if name.starts_with("claude") => "claude",
            _ if name.starts_with("gpt") => "openai",
            _ if name.starts_with("deepseek") => "deepseek",
            _ => bail!("the provider of model {name} is unknown"),
        };
        Ok(ModelRef { provider: provider.into(), model: name.into() })
    }

    /// 以后还要拿来发请求的，换成新配置里的名字；新配置里没有它的服务商就是 None，不再指定，跟着上一级用。
    fn usable(&self, name: &str, whose: &str, report: &mut Report) -> Result<Option<ModelRef>> {
        let ModelRef { provider, model } = self.named(name)?;
        let provider = match self.renamed.get(&provider) {
            Some(new) => {
                report.note(Section::Changed, format!("agent、会话的模型改用的服务商：{provider} → {new}"));
                new.clone()
            }
            None => provider,
        };
        let found = ModelRef { provider, model };
        if self.providers.contains(&found.provider) {
            return Ok(Some(found));
        }
        report.note(Section::Models, format!("{found}：{whose}"));
        Ok(None)
    }
}

// ---- 文件 ----

/// 旧系统的文件也按内容的摘要存，照搬；内容和名字对不上就是坏了，不搬下去。
fn copy_files(from: &Path, to: &Files) -> Result<()> {
    for folder in std::fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let folder = folder?.path();
        for file in folder.is_dir().then(|| std::fs::read_dir(&folder)).transpose()?.into_iter().flatten() {
            let file = file?.path();
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let Ok(hash) = Sha256::try_from(name.to_string()) else { continue };
            let target = to.path(hash);
            if target.exists() {
                continue;
            }
            std::fs::create_dir_all(target.parent().context("it is in a directory")?)?;
            let partial = target.with_extension("partial");
            std::fs::copy(&file, &partial).with_context(|| format!("copy {}", file.display()))?;
            ensure!(digest(&partial)? == hash, "{} is damaged", file.display());
            std::fs::rename(&partial, &target)?;
        }
    }
    Ok(())
}

fn digest(path: &Path) -> Result<Sha256> {
    let (mut file, mut hash) = (std::fs::File::open(path)?, sha2::Sha256::new());
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(<[u8; 32]>::from(hash.finalize()).into()),
            n => hash.update(&buffer[..n]),
        }
    }
}

/// 旧系统上传过的文件，按它的编号找。
struct Uploads {
    files: Files,
    by_id: HashMap<String, File>,
}

impl Uploads {
    fn read(old: &Old, files: Files) -> Result<Self> {
        let all = rows(&old.db, "SELECT id, sha256, name FROM upload", |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        let mut by_id = HashMap::new();
        for (id, hash, name) in all {
            let hash = Sha256::try_from(hash).map_err(anyhow::Error::msg)?;
            by_id.insert(id, files.look(hash, &name)?);
        }
        Ok(Self { files, by_id })
    }

    /// 更早写作 `muliao-file:<编号>/<名字>`。
    fn get(&self, id: &str) -> Option<File> {
        let id = id.strip_prefix("muliao-file:").map_or(id, |rest| rest.split('/').next().unwrap_or(rest));
        self.by_id.get(id).cloned()
    }

    fn picture(&self, hash: &str, name: &str) -> Option<File> {
        self.files.look(Sha256::try_from(hash.to_string()).ok()?, name).ok()
    }

    /// `share_file` 发出去的。
    fn shared(&self, text: &str) -> Option<File> {
        self.get(&talk::shared_id(text)?)
    }
}

#[cfg(test)]
mod tests;
