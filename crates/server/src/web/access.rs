//! 一份权限实际给了什么，凭哪条规则。

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::Transaction;
use serde::Serialize;
use ts_rs::TS;

use super::view::{self, Who};
use crate::agents::access::{Action, Asset, Cause, Grant, Item, Kind, Permissions, Verdict};
use crate::agents::{self, AgentId};
use crate::roster::{self, Roster};

#[derive(Debug, Serialize, TS)]
pub struct Access {
    pub usable: Vec<Usable>,
    /// 有规则禁止的
    pub denied: Vec<Denied>,
}

#[derive(Debug, Serialize, TS)]
pub struct Usable {
    pub item: AccessItem,
    pub via: Via,
    pub reach: Reach,
}

#[derive(Debug, Clone, Copy, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    Use,
    /// 只有改的规则，没有用的
    Write,
    Both,
}

#[derive(Debug, Serialize, TS)]
pub struct Denied {
    pub item: AccessItem,
    pub by: RuleSource,
}

/// 权限管的一样东西，写进规则就是 `动作:kind:name`。
#[derive(Debug, Serialize, TS)]
pub struct AccessItem {
    pub kind: AccessKind,
    pub name: String,
}

#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    Tool,
    Skill,
    Secret,
    Memory,
    Mcp,
}

/// 凭什么能用。
#[derive(Debug, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Via {
    Owner,
    /// 人人都可以
    Everyone,
    Rule(RuleSource),
    /// 只因为是 admin
    Admin,
}

#[derive(Debug, Serialize, TS)]
pub struct RuleSource {
    /// 哪个角色的；没有就是它自己额外的
    pub role: Option<String>,
    pub rule: String,
}

/// 能用某样资源的一个 agent。
#[derive(Debug, Serialize, TS)]
pub struct AccessUser {
    pub agent: Who,
    pub via: Via,
    pub reach: Reach,
}

impl From<Item<'_>> for AccessItem {
    fn from(item: Item) -> Self {
        let (kind, name) = match item {
            Item::Tool { name, .. } => (AccessKind::Tool, name),
            Item::Asset { kind: Kind::Skill, name, .. } => (AccessKind::Skill, name),
            Item::Asset { kind: Kind::Secret, name, .. } => (AccessKind::Secret, name),
            Item::Asset { kind: Kind::Memory, name, .. } => (AccessKind::Memory, name),
            Item::Asset { kind: Kind::Mcp, name, .. } => (AccessKind::Mcp, name),
        };
        Self { kind, name: name.into() }
    }
}

impl From<Cause<'_>> for RuleSource {
    fn from(Cause { role, rule }: Cause) -> Self {
        Self { role: role.map(Into::into), rule: rule.text().into() }
    }
}

impl From<Grant<'_>> for Via {
    fn from(grant: Grant) -> Self {
        match grant {
            Grant::Owner => Self::Owner,
            Grant::Everyone => Self::Everyone,
            Grant::Rule(cause) => Self::Rule(cause.into()),
            Grant::Admin => Self::Admin,
        }
    }
}

/// 能用或能改时，凭什么；都能就说用的。
fn granted(who: &Permissions, item: &Item) -> Option<(Via, Reach)> {
    match (who.judge(Action::Use, item), who.judge(Action::Write, item)) {
        (Verdict::Granted(via), Verdict::Granted(_)) => Some((via.into(), Reach::Both)),
        (Verdict::Granted(via), Verdict::Denied(_) | Verdict::Nothing) => Some((via.into(), Reach::Use)),
        (Verdict::Denied(_) | Verdict::Nothing, Verdict::Granted(via)) => Some((via.into(), Reach::Write)),
        (Verdict::Denied(_) | Verdict::Nothing, Verdict::Denied(_) | Verdict::Nothing) => None,
    }
}

/// 全部工具和资源逐个核对。
pub fn access(tx: &Transaction, roster: &Roster, who: &Permissions) -> Result<Access> {
    let assets = roster::assets(tx)?;
    let mut access = Access { usable: Vec::new(), denied: Vec::new() };
    let mut judge = |item: Item| {
        if let Verdict::Denied(cause) = who.judge(Action::Use, &item) {
            access.denied.push(Denied { item: item.into(), by: cause.into() });
        }
        if let Some((via, reach)) = granted(who, &item) {
            access.usable.push(Usable { item: item.into(), via, reach });
        }
    };
    roster.tools().for_each(&mut judge);
    assets.iter().map(Asset::item).for_each(judge);
    Ok(access)
}

/// 每个 agent 能不能用，用来说一样资源被谁使用。
pub struct Users {
    names: HashMap<AgentId, String>,
    all: Vec<Permissions>,
}

impl Users {
    pub fn load(tx: &Transaction) -> Result<Self> {
        Ok(Self { names: agents::names(tx)?, all: agents::permissions_of_all(tx)? })
    }

    pub fn of(&self, asset: &Asset) -> Vec<AccessUser> {
        let user = |who: &Permissions| {
            let (via, reach) = granted(who, &asset.item())?;
            Some(AccessUser { agent: self.who(who.agent()), via, reach })
        };
        self.all.iter().filter_map(user).collect()
    }

    pub fn who(&self, agent: AgentId) -> Who {
        view::who(agent, self.names.get(&agent).cloned().unwrap_or_default())
    }
}
