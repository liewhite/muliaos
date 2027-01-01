//! agent：有哪些、各自的配置、角色与权限。函数都在调用方的事务里做；请求不成立时返回 [`Refused`](crate::refused::Refused)。

pub mod access;

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::{json, now};
use crate::execution::{self, ClientId, Request, SecretRef};
use crate::models::ModelRef;
use crate::refuse;
use access::{Layer, Permissions, Rules};

pub const SCHEMA: crate::db::Schema = crate::db::Schema {
    domain: "agents",
    steps: &[include_str!("schema.sql"), include_str!("departed.sql"), include_str!("default.sql")],
};

/// 一个 agent 不变的编号，改名也不变。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(Uuid);

impl AgentId {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for AgentId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

/// 一个 agent 的工作目录在哪里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workspace {
    pub client: ClientId,
    pub path: String,
}

impl Workspace {
    /// 在这里做一件事。
    pub fn request<P>(&self, operation: P, secrets: BTreeMap<String, SecretRef>) -> Request<P> {
        Request { client: self.client, cwd: self.path.clone(), secrets, operation }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub id: AgentId,
    /// 归档的不接新活
    pub archived: bool,
    pub config: Config,
}

/// 可以改的部分。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Config {
    pub name: String,
    /// 它是干什么的；别的 agent 按它决定找谁
    pub description: String,
    /// 没有就用全局默认的
    pub model: Option<ModelRef>,
    pub team: Option<String>,
    pub workspace: Workspace,
    /// base 之外的角色
    pub roles: Vec<String>,
    /// 自己额外的规则
    pub rules: Rules,
}

const COLUMNS: &str = "id, archived, name, description, model, team, client_id, path, roles, allow, deny";

fn agent(row: &Row) -> rusqlite::Result<Result<Agent>> {
    let text = |i| row.get::<_, String>(i);
    let (id, archived, name, description, model) = (text(0)?, row.get(1)?, text(2)?, text(3)?, row.get(4)?);
    let (team, client, path, roles, allow, deny) = (row.get(5)?, text(6)?, text(7)?, text(8)?, text(9)?, text(10)?);
    let model: Option<String> = model;
    Ok((|| {
        let config = Config {
            name,
            description,
            model: model.map(|m| m.parse().map_err(anyhow::Error::msg)).transpose()?,
            team,
            workspace: Workspace { client: client.parse()?, path },
            roles: json(&roles)?,
            rules: Rules { allow: json(&allow)?, deny: json(&deny)? },
        };
        Ok(Agent { id: id.parse()?, archived, config })
    })())
}

/// 全部，按创建时间。
pub fn all(tx: &Transaction) -> Result<Vec<Agent>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM agent ORDER BY created_at, id"))?;
    stmt.query_map([], agent)?.map(|a| a?).collect()
}

pub fn find(tx: &Transaction, id: AgentId) -> Result<Option<Agent>> {
    let query = format!("SELECT {COLUMNS} FROM agent WHERE id = ?1");
    tx.query_row(&query, [id.to_string()], agent).optional()?.transpose()
}

pub fn get(tx: &Transaction, id: AgentId) -> Result<Agent> {
    match find(tx, id)? {
        Some(agent) => Ok(agent),
        None => refuse!("这个 agent 已经删除"),
    }
}

/// 按名字找，不分大小写。
pub fn named(tx: &Transaction, name: &str) -> Result<Agent> {
    let query = format!("SELECT {COLUMNS} FROM agent WHERE key = ?1");
    match tx.query_row(&query, [key(name)], agent).optional()? {
        Some(agent) => agent,
        None => {
            let names: Vec<String> = all(tx)?.into_iter().map(|a| a.config.name).collect();
            refuse!("没有叫 {name} 的 agent。现有：{}", names.join("、"))
        }
    }
}

fn key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 编号由调用方定：它可能要写进工作目录的路径。
pub fn create(tx: &Transaction, id: AgentId, config: Config) -> Result<Agent> {
    check_workspace(tx, &config.workspace)?;
    let agent = Agent { id, archived: false, config };
    save(tx, &agent)?;
    Ok(agent)
}

/// 从旧系统搬来的，原来什么时候建的、归没归档照旧。
pub fn restore(tx: &Transaction, agent: &Agent, created_at: i64) -> Result<()> {
    check_workspace(tx, &agent.config.workspace)?;
    save(tx, agent)?;
    let keep = "UPDATE agent SET archived = ?2, created_at = ?3 WHERE id = ?1";
    tx.execute(keep, (agent.id.to_string(), agent.archived, created_at))?;
    Ok(())
}

/// 只在旧系统的记录里提到、早已删掉的 agent 叫什么。
pub fn restore_departed(tx: &Transaction, id: AgentId, name: &str) -> Result<()> {
    tx.execute("INSERT INTO departed (id, name) VALUES (?1, ?2)", (id.to_string(), name))?;
    Ok(())
}

/// 换掉可以改的部分。
pub fn update(tx: &Transaction, id: AgentId, config: Config) -> Result<Agent> {
    let before = get(tx, id)?;
    // 没换就不查：客户端移除之后，agent 的其余配置还要能改
    if config.workspace != before.config.workspace {
        check_workspace(tx, &config.workspace)?;
    }
    let agent = Agent { config, ..before };
    save(tx, &agent)?;
    Ok(agent)
}

fn save(tx: &Transaction, agent: &Agent) -> Result<()> {
    let Agent { id, config, .. } = agent;
    let Config { name, description, model, team, workspace, roles, rules } = config;
    check_name(name)?;
    let taken = "SELECT EXISTS (SELECT 1 FROM agent WHERE key = ?1 AND id <> ?2)";
    if tx.query_row(taken, (key(name), id.to_string()), |r| r.get(0))? {
        refuse!("已经有叫 {name} 的 agent（不分大小写）");
    }
    if description.trim().is_empty() {
        refuse!("description 不能为空");
    }
    let known = self::roles(tx)?;
    if let Some(unknown) = roles.iter().find(|name| !known.iter().any(|r| r.name == **name)) {
        refuse!("没有角色 {unknown}。现有：{}", known.into_iter().map(|r| r.name).collect::<Vec<_>>().join("、"));
    }
    tx.execute(
        "INSERT INTO agent (id, name, key, description, model, team, client_id, path, roles, allow, deny, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (id) DO UPDATE SET name = ?2, key = ?3, description = ?4, model = ?5, team = ?6, client_id = ?7,
           path = ?8, roles = ?9, allow = ?10, deny = ?11",
        rusqlite::params![
            id.to_string(),
            name.trim(),
            key(name),
            description.trim(),
            model.as_ref().map(ModelRef::to_string),
            team,
            workspace.client.to_string(),
            workspace.path,
            serde_json::to_string(roles)?,
            serde_json::to_string(&rules.allow)?,
            serde_json::to_string(&rules.deny)?,
            now(),
        ],
    )?;
    Ok(())
}

fn check_workspace(tx: &Transaction, Workspace { client, path }: &Workspace) -> Result<()> {
    if !(path.starts_with('/') || path.starts_with("~/")) {
        refuse!("工作目录要写绝对路径，或 ~/ 开头的");
    }
    if !execution::clients(tx)?.iter().any(|c| c.id == *client) {
        refuse!("工作目录所在的客户端不存在或已经移除");
    }
    Ok(())
}

fn check_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        refuse!("agent 名要有 1 到 64 个字符");
    }
    if name.starts_with('.') || name.contains(['/', '\\', ':']) || name.contains(char::is_control) {
        refuse!("agent 名不能以 . 开头，不能含 / \\ : 和控制字符");
    }
    if ["user", "platform"].contains(&&*key(name)) {
        refuse!("{name} 是保留名，不能当 agent 名");
    }
    Ok(())
}

pub fn set_archived(tx: &Transaction, id: AgentId, archived: bool) -> Result<()> {
    tx.execute("UPDATE agent SET archived = ?2 WHERE id = ?1", (id.to_string(), archived))?;
    if archived && default_agent(tx)? == Some(id) {
        set_default(tx, None)?;
    }
    Ok(())
}

/// 新会话默认选哪个。
pub fn default_agent(tx: &Transaction) -> Result<Option<AgentId>> {
    let id: Option<String> = tx.query_row("SELECT agent FROM default_agent", [], |r| r.get(0)).optional()?;
    Ok(id.map(|id| id.parse()).transpose()?)
}

/// 换掉默认的那个；None 就是没有默认的。
pub fn set_default(tx: &Transaction, id: Option<AgentId>) -> Result<()> {
    tx.execute("DELETE FROM default_agent", [])?;
    if let Some(id) = id {
        if get(tx, id)?.archived {
            refuse!("归档的 agent 不接新会话，不能当默认的");
        }
        tx.execute("INSERT INTO default_agent (only, agent) VALUES (1, ?1)", [id.to_string()])?;
    }
    Ok(())
}

/// 全部的名字，包括已经删除的：别处的记录里还提到它们。
pub fn names(tx: &Transaction) -> Result<HashMap<AgentId, String>> {
    let mut stmt = tx.prepare("SELECT id, name FROM agent UNION ALL SELECT id, name || '（已删除）' FROM departed")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
    rows.map(|row| row.map_err(Into::into).and_then(|(id, name)| Ok((id.parse()?, name)))).collect()
}

/// 只删这一行，记下它叫过什么；别的领域里它的东西由调用方先处理。
pub fn remove(tx: &Transaction, id: AgentId) -> Result<()> {
    tx.execute("INSERT INTO departed (id, name) SELECT id, name FROM agent WHERE id = ?1", [id.to_string()])?;
    tx.execute("DELETE FROM agent WHERE id = ?1", [id.to_string()])?;
    Ok(())
}

// ---- 角色与权限 ----

/// 一组规则。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Role {
    pub name: String,
    pub description: String,
    pub rules: Rules,
}

/// 每个 agent 都有的角色，和拥有一切的角色。
pub const BASE: &str = "base";
pub const ADMIN: &str = "admin";

const BUILTIN: [(&str, &str); 2] =
    [(BASE, "每个 agent 都有：全部非管理类工具、全局记忆，加上这里列出的"), (ADMIN, "全部工具，能用、能改全部资源")];

pub fn is_builtin(role: &str) -> bool {
    BUILTIN.iter().any(|(name, _)| *name == role)
}

/// 全部角色，含内置的。
pub fn roles(tx: &Transaction) -> Result<Vec<Role>> {
    let mut stmt = tx.prepare("SELECT name, description, allow, deny FROM role ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
    let mut roles = rows
        .map(|row| {
            let (name, description, allow, deny) = row?;
            Ok(Role { name, description, rules: Rules { allow: json(&allow)?, deny: json(&deny)? } })
        })
        .collect::<Result<Vec<_>>>()?;
    for (name, description) in BUILTIN {
        if !roles.iter().any(|r| r.name == name) {
            roles.push(Role { name: name.into(), description: description.into(), rules: Rules::default() });
        }
    }
    Ok(roles)
}

/// 新建或整个换掉。
pub fn set_role(tx: &Transaction, Role { name, description, rules }: &Role) -> Result<()> {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || name.len() > 64 || !name.chars().all(valid) {
        refuse!("角色名只能用字母、数字、- 和 _，最长 64 个");
    }
    tx.execute(
        "INSERT OR REPLACE INTO role (name, description, allow, deny) VALUES (?1, ?2, ?3, ?4)",
        (name, description, serde_json::to_string(&rules.allow)?, serde_json::to_string(&rules.deny)?),
    )?;
    Ok(())
}

pub fn remove_role(tx: &Transaction, name: &str) -> Result<()> {
    if is_builtin(name) {
        refuse!("{name} 是内置角色，不能删");
    }
    let users: Vec<String> =
        all(tx)?.into_iter().filter(|a| a.config.roles.iter().any(|r| r == name)).map(|a| a.config.name).collect();
    if !users.is_empty() {
        refuse!("还有 agent 用着角色 {name}：{}", users.join("、"));
    }
    if tx.execute("DELETE FROM role WHERE name = ?1", [name])? == 0 {
        refuse!("没有角色 {name}");
    }
    Ok(())
}

/// 最终权限。
pub fn permissions(tx: &Transaction, id: AgentId) -> Result<Permissions> {
    let Agent { config, .. } = get(tx, id)?;
    Ok(combine(id, &config.roles, config.rules, &roles(tx)?))
}

/// 每个 agent 的最终权限。
pub fn permissions_of_all(tx: &Transaction) -> Result<Vec<Permissions>> {
    let roles = roles(tx)?;
    Ok(all(tx)?.into_iter().map(|a| combine(a.id, &a.config.roles, a.config.rules, &roles)).collect())
}

/// 要是 `id` 有这些角色和规则，最终权限会是什么。不认得的角色不算。
pub fn permissions_if(tx: &Transaction, id: AgentId, roles: &[String], rules: Rules) -> Result<Permissions> {
    Ok(combine(id, roles, rules, &self::roles(tx)?))
}

fn combine(id: AgentId, granted: &[String], own: Rules, roles: &[Role]) -> Permissions {
    let has = |name: &str| name == BASE || granted.iter().any(|r| r == name);
    let from_roles = roles.iter().filter(|r| has(&r.name));
    let from_roles = from_roles.map(|r| Layer { role: Some(r.name.clone()), rules: r.rules.clone() });
    Permissions { agent: id, admin: has(ADMIN), rules: from_roles.chain([Layer { role: None, rules: own }]).collect() }
}

/// 只有这一个角色的规则时的权限，用来看它给了什么。
pub fn permissions_of_role(name: &str, rules: Rules) -> Permissions {
    let rules = vec![Layer { role: Some(name.into()), rules }];
    Permissions { agent: AgentId::new(), admin: name == ADMIN, rules }
}

/// 列里存的主人。
pub fn owner(text: Option<String>) -> Result<Option<AgentId>> {
    text.map(|id| id.parse().map_err(|e| anyhow!("unreadable owner: {e}"))).transpose()
}
