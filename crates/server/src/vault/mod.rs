//! secret：加密存在库里，派发命令的那一刻才解开，作为环境变量交给客户端。
//!
//! 值只从 [`Secret::value`] 进、从 [`SecretSource::reveal`] 出，不进日志和报错。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use fernet::Fernet;
use muliao_protocol::Secrets;
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agents::access::{Action, Asset, Kind, Permissions, in_use};
use crate::agents::{self, AgentId};
use crate::db::Db;
use crate::execution::{Reveal, RevealError, SecretRef, SecretSource};
use crate::refuse;
use crate::refused::{self, Refused};

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "vault", steps: &[include_str!("schema.sql"), include_str!("2-locks.sql")] };

/// 配置文件的 `[vault]`。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// 主密钥：URL-safe base64 的 32 字节（Fernet 密钥）
    key: String,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Settings(***)")
    }
}

/// 新生成一个主密钥。
pub fn new_key() -> String {
    Fernet::generate_key()
}

/// 能注入到哪里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename = "SecretUsage")]
pub enum Usage {
    /// 任意命令
    Shell,
    /// 只给 skill 脚本和 MCP server，不能注入 agent 自己写的命令
    Scripts,
}

impl Usage {
    fn label(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Scripts => "scripts",
        }
    }
}

impl std::str::FromStr for Usage {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "shell" => Ok(Self::Shell),
            "scripts" => Ok(Self::Scripts),
            _ => Err(format!("the usage is shell or scripts, not {s}")),
        }
    }
}

/// 这次拿去干什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// agent 自己写的命令
    Command,
    /// skill 里的脚本
    Script,
    /// 连 MCP server
    Mcp,
}

/// 要存的一个 secret。
pub struct Secret {
    /// 也是注入时的环境变量名
    pub name: String,
    /// 新建时归谁；没有就是平台的
    pub owner: Option<AgentId>,
    pub description: String,
    pub usage: Usage,
    pub value: String,
}

/// [`SecretRef`] 里写的：准许谁、为了什么、用哪个。
#[derive(Serialize, Deserialize)]
struct Ticket {
    agent: AgentId,
    purpose: Purpose,
    name: String,
}

#[derive(Clone)]
pub struct Vault {
    db: Db,
    key: Arc<Fernet>,
}

impl Vault {
    /// 主密钥不对就是错误：已有的一个都解不开。
    pub async fn open(db: Db, Settings { key }: Settings) -> Result<Self> {
        let key =
            Arc::new(Fernet::new(&key).context("vault.key is not a Fernet key; make one with `muliao-server key`")?);
        let all = |tx: &Transaction| {
            let mut stmt = tx.prepare("SELECT sealed FROM secret")?;
            Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
        };
        let all = db.read(all).await?;
        ensure!(
            all.is_empty() || all.iter().any(|sealed| key.decrypt(sealed).is_ok()),
            "vault.key is wrong: it opens none of the {} secrets",
            all.len()
        );
        Ok(Self { db, key })
    }

    /// 新建，或换掉已有的（归属不变）。
    pub async fn put(&self, secret: Secret) -> Result<()> {
        let me = self.clone();
        self.db.write(move |tx| me.save(tx, secret)).await
    }

    /// 同 [`Self::put`]，在调用方的事务里。
    pub fn save(&self, tx: &Transaction, Secret { name, owner, description, usage, value }: Secret) -> Result<()> {
        let valid = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
        if !name.starts_with(|c: char| c.is_ascii_uppercase()) || name.len() > 128 || !name.chars().all(valid) {
            refuse!("secret 名 {name} 不合法：大写字母开头，只用大写字母、数字和下划线");
        }
        if value.is_empty() || value.contains('\0') {
            refuse!("secret 的值不能为空，也不能含空字符");
        }
        let sealed = self.key.encrypt(value.as_bytes());
        if let Some(owner) = owner {
            agents::get(tx, owner)?;
        }
        tx.execute(
            "INSERT INTO secret (name, owner, description, usage, sealed) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (name) DO UPDATE SET description = ?3, usage = ?4, sealed = ?5",
            (name, owner.map(|id| id.to_string()), description.trim(), usage.label(), sealed),
        )?;
        Ok(())
    }

    /// 签发一组引用，键是环境变量名。现在就用不了的当场拒绝；派发时还会再核对一次。
    pub async fn issue(
        &self,
        agent: AgentId,
        names: Vec<String>,
        purpose: Purpose,
    ) -> Result<BTreeMap<String, SecretRef>> {
        self.db.read(move |tx| issue(tx, agent, names, purpose)).await
    }

    fn open_ticket(&self, tx: &Transaction, SecretRef(ticket): &SecretRef) -> Result<String> {
        let Ticket { agent, purpose, name } = serde_json::from_str(ticket).context("unreadable secret reference")?;
        let sealed = sealed(tx, &agents::permissions(tx, agent)?, &name, purpose)?;
        let value = self.key.decrypt(&sealed).ok().and_then(|value| String::from_utf8(value).ok());
        match value {
            Some(value) => Ok(value),
            None => refuse!("secret {name} 解不开，请用户重新存一次它的值"),
        }
    }
}

impl SecretSource for Vault {
    fn reveal(&self, refs: BTreeMap<String, SecretRef>) -> Reveal {
        let me = self.clone();
        Box::pin(async move {
            let open = {
                let me = me.clone();
                move |tx: &Transaction| {
                    refs.into_iter().map(|(variable, r)| Ok((variable, me.open_ticket(tx, &r)?))).collect::<Result<_>>()
                }
            };
            match refused::sort(me.db.read(open).await) {
                Ok(Ok(values)) => Ok(Secrets(values)),
                Ok(Err(Refused(why))) => Err(RevealError::Denied(why)),
                Err(e) => Err(RevealError::Unavailable(format!("{e:#}"))),
            }
        })
    }
}

/// 同 [`Vault::issue`]，在调用方的事务里。
pub fn issue(
    tx: &Transaction,
    agent: AgentId,
    names: Vec<String>,
    purpose: Purpose,
) -> Result<BTreeMap<String, SecretRef>> {
    let me = agents::permissions(tx, agent)?;
    let ticket = |name: String| {
        sealed(tx, &me, &name, purpose)?;
        Ok((name.clone(), SecretRef(serde_json::to_string(&Ticket { agent, purpose, name })?)))
    };
    names.into_iter().map(ticket).collect()
}

/// 找到这个 agent 为这件事能用的那个，还没解开。
fn sealed(tx: &Transaction, me: &Permissions, name: &str, purpose: Purpose) -> Result<String> {
    let row = tx.query_row("SELECT owner, usage, sealed FROM secret WHERE name = ?1", [name], |r| {
        Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?))
    });
    let Some((owner, usage, sealed)) = row.optional()? else { refuse!("没有 secret {name}") };
    let asset = Asset { kind: Kind::Secret, name: name.into(), owner: agents::owner(owner)? };
    if !me.may(Action::Use, &asset.item()) {
        refuse!("你没有用 secret {name} 的权限，需要的话请用户或 admin 授权");
    }
    match (usage.parse().map_err(anyhow::Error::msg)?, purpose) {
        (Usage::Scripts, Purpose::Command) => {
            refuse!("secret {name} 只给 skill 脚本（skill_run）和 MCP server 用，不能注入自己写的命令")
        }
        (Usage::Scripts, Purpose::Script | Purpose::Mcp)
        | (Usage::Shell, Purpose::Command | Purpose::Script | Purpose::Mcp) => Ok(sealed),
    }
}

/// 全部 secret，按名字。
pub fn all(tx: &Transaction) -> Result<Vec<Asset>> {
    let mut stmt = tx.prepare("SELECT name, owner FROM secret ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.map(|row| {
        let (name, owner) = row?;
        Ok(Asset { kind: Kind::Secret, name, owner: agents::owner(owner)? })
    })
    .collect()
}

/// 一个 secret 值以外的部分。
#[derive(Debug, Clone)]
pub struct About {
    pub asset: Asset,
    pub description: String,
    pub usage: Usage,
}

/// 全部的说明，按名字。
pub fn list(tx: &Transaction) -> Result<Vec<About>> {
    let mut stmt = tx.prepare("SELECT name, owner, description, usage FROM secret ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?)))?;
    rows.map(|row| {
        let (name, owner, description, usage) = row?;
        let asset = Asset { kind: Kind::Secret, name, owner: agents::owner(owner)? };
        Ok(About { asset, description, usage: usage.parse().map_err(anyhow::Error::msg)? })
    })
    .collect()
}

/// 改说明和能注入到哪里，值不变。
pub fn describe(tx: &Transaction, name: &str, description: &str, usage: Usage) -> Result<()> {
    let change = "UPDATE secret SET description = ?2, usage = ?3 WHERE name = ?1";
    found(name, tx.execute(change, (name, description.trim(), usage.label()))?)
}

/// 转给别的 agent；没有就是平台。
pub fn give(tx: &Transaction, name: &str, owner: Option<AgentId>) -> Result<()> {
    if let Some(owner) = owner {
        agents::get(tx, owner)?;
    }
    found(name, tx.execute("UPDATE secret SET owner = ?2 WHERE name = ?1", (name, owner.map(|id| id.to_string())))?)
}

pub fn remove(tx: &Transaction, name: &str) -> Result<()> {
    found(name, tx.execute("DELETE FROM secret WHERE name = ?1", [name])?)
}

fn found(name: &str, changed: usize) -> Result<()> {
    if changed == 0 {
        refuse!("没有 secret {name}，可能已经删除了");
    }
    Ok(())
}

/// agent 要删除了，`others` 是其余各个的权限：它的 secret 还有别人用的转给平台，其余删掉。
pub fn release_agent(tx: &Transaction, id: AgentId, others: &[Permissions]) -> Result<()> {
    for asset in all(tx)?.into_iter().filter(|a| a.owner == Some(id)) {
        let end = match in_use(others, &asset) {
            true => "UPDATE secret SET owner = NULL WHERE name = ?1",
            false => "DELETE FROM secret WHERE name = ?1",
        };
        tx.execute(end, [asset.name])?;
    }
    Ok(())
}
