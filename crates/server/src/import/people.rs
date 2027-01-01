//! agent、角色和资源目录里的东西。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::Transaction;

use super::old::{AccessFile, AgentFile, Grants, McpFile, Old, SecretFile, toml_file, uuid};
use super::report::{Report, Section};
use super::{Models, rows};
use crate::agents::access::{Rule, Rules};
use crate::agents::{self, Agent, AgentId, Config, Role, Workspace};
use crate::execution::ClientId;
use crate::library::{self, Spot};
use crate::mcp::{self, Server, Transport};
use crate::signing::Identity;

/// 旧系统里的一个 agent，从名册读出来的。
struct Row {
    id: String,
    name: String,
    /// 改名后资源目录还没挪完时的旧名
    renamed_from: Option<String>,
    state: String,
    is_default: bool,
    created_at: i64,
    sessions: i64,
}

/// 搬到哪里。
enum Fate {
    Active,
    Archived,
    /// 只留名字：别处的记录还提到它
    Departed,
}

/// 搬过来的 agent，旧编号 → 新编号。删掉了的不在里面。
pub type Present = HashMap<String, AgentId>;

pub fn import(old: &Old, tx: &Transaction, client: ClientId, models: &Models, report: &mut Report) -> Result<Present> {
    let access: AccessFile = toml_file(&old.home.join("assets/platform/access.toml"))?;
    for (name, grants) in &access.roles {
        let rules = rules(grants, &format!("角色 {name}"), report)?;
        agents::set_role(tx, &Role { name: name.clone(), description: grants.description.clone(), rules })?;
    }
    resources(tx, &old.home.join("assets/platform"), None, report)?;

    let none = Grants::default();
    let mut present = Present::new();
    for row in roster(old)? {
        let id: AgentId = uuid(&row.id)?.parse()?;
        let fate = match (row.state.as_str(), row.sessions) {
            ("active", _) => Fate::Active,
            ("archived", _) => Fate::Archived,
            ("deleting" | "deleted", 0) => Fate::Departed,
            ("deleting" | "deleted", _) => Fate::Archived,
            (state, _) => bail!("agent {} is in an unknown state: {state}", row.id),
        };
        let archived = match fate {
            Fate::Departed => {
                agents::restore_departed(tx, id, &row.name)?;
                report.note(Section::Agents, format!("{}（{}）：{}，只留名字", row.name, row.id, row.state));
                continue;
            }
            Fate::Archived => true,
            Fate::Active => false,
        };
        let assets = old.home.join("assets");
        let dir = [Some(&row.name), row.renamed_from.as_ref()].into_iter().flatten().map(|name| assets.join(name));
        let dir = dir.into_iter().find(|dir| dir.join("agent.toml").exists());
        let gone = || AgentFile { description: "（旧系统里已经删除）".into(), model: None, group: None };
        let AgentFile { description, model, group } = match &dir {
            Some(dir) => toml_file(&dir.join("agent.toml"))?,
            None if row.state.starts_with("delet") => gone(),
            None => bail!("agent {} has no agent.toml", row.name),
        };
        let grants = access.agents.get(&row.id).unwrap_or(&none);
        let config = Config {
            description,
            model: match model {
                Some(m) => models.usable(&m, &format!("agent {}", row.name), report)?,
                None => None,
            },
            team: group.filter(|g| !g.trim().is_empty()),
            workspace: Workspace { client, path: path_of(&old.workspaces.join(&row.id))? },
            roles: grants.roles.clone(),
            rules: rules(grants, &format!("agent {}", row.name), report)?,
            name: row.name.clone(),
        };
        agents::restore(tx, &Agent { id, archived, config }, row.created_at)
            .with_context(|| format!("agent {}", row.name))?;
        if row.is_default && !archived {
            agents::set_default(tx, Some(id))?;
        }
        if archived {
            report.note(Section::Agents, format!("{}（{}）：{}，归档", row.name, row.id, row.state));
        }
        if let Some(dir) = dir {
            resources(tx, &dir, Some(id), report).with_context(|| format!("agent {}", row.name))?;
        }
        present.insert(row.id, id);
    }
    for id in access.agents.keys().filter(|id| !present.contains_key(*id)) {
        report.note(Section::Skipped, format!("权限：{id} 已经不在，它的规则"));
    }
    strangers(old, tx, report)?;
    Ok(present)
}

fn roster(old: &Old) -> Result<Vec<Row>> {
    let query = "SELECT id, name, renamed_from, state, is_default, created_at,
                        (SELECT count(*) FROM session WHERE agent_id = agent.id)
                 FROM agent ORDER BY created_at, id";
    rows(&old.db, query, |r| {
        Ok(Row {
            id: r.get(0)?,
            name: r.get(1)?,
            renamed_from: r.get(2)?,
            state: r.get(3)?,
            is_default: r.get(4)?,
            created_at: r.get(5)?,
            sessions: r.get(6)?,
        })
    })
}

/// 用量和工作历史里提到、名册上却没有的：名字已经不知道了，用旧编号当名字。
fn strangers(old: &Old, tx: &Transaction, report: &mut Report) -> Result<()> {
    let query = "SELECT agent_id FROM (SELECT agent_id FROM usage UNION SELECT agent_id FROM history_entry)
                 WHERE agent_id NOT IN (SELECT id FROM agent)";
    for id in rows(&old.db, query, |r| r.get::<_, String>(0))? {
        agents::restore_departed(tx, uuid(&id)?.parse()?, &id)?;
        report.note(Section::Agents, format!("{id}：只在用量或工作历史里提到，以编号为名"));
    }
    Ok(())
}

pub fn path_of(path: &Path) -> Result<String> {
    Ok(path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))?.into())
}

/// 原来记忆、skill 就是文件，禁了这个工具也就改不了它们；新系统里有专门的工具，要一起禁，不然权限就变宽了。
const WRITES: &str = "use:tool:write_file";
const ALSO_WRITE: [&str; 4] =
    ["use:tool:resource_write", "use:tool:resource_edit", "use:tool:resource_delete", "use:tool:save_attachment"];

/// 两边的写法和工具名都一样，只是新系统没有 `path` 这一种：改文件的权限不再归平台管。
fn rules(grants: &Grants, whose: &str, report: &mut Report) -> Result<Rules> {
    let mut convert = |kind: &str, rules: &[String]| -> Result<Vec<Rule>> {
        let mut kept = Vec::new();
        for rule in rules {
            if rule.split(':').nth(1) == Some("path") {
                report.note(Section::Rules, format!("{whose}：{kind} {rule}"));
            } else {
                kept.push(Rule::try_from(rule.clone()).map_err(|why| anyhow!("{whose}: {why}"))?);
            }
        }
        Ok(kept)
    };
    let mut deny = grants.deny.clone();
    if deny.iter().any(|rule| rule == WRITES) {
        deny.extend(ALSO_WRITE.map(String::from));
    }
    Ok(Rules { allow: convert("允许", &grants.allow)?, deny: convert("禁止", &deny)? })
}

// ---- 资源 ----

/// 一个目录里的记忆、skill、secret 和 MCP server。`owner` 没有就是平台的。
fn resources(tx: &Transaction, dir: &Path, owner: Option<AgentId>, report: &mut Report) -> Result<()> {
    if let Some(owner) = owner {
        let memory = dir.join("memory.md");
        if memory.exists() {
            remember(tx, &Spot::Private(owner), &memory)?;
        }
    }
    for path in children(&dir.join("memory"))? {
        remember(tx, &Spot::Shared(stem(&path, "md")?), &path)?;
    }
    for path in children(&dir.join("skills"))? {
        let name = path_of(Path::new(path.file_name().context("a skill has a name")?))?;
        let mut files = BTreeMap::new();
        collect(&path, "", &mut files, report)?;
        let files: Vec<_> = files.into_iter().collect();
        library::add_skill(tx, &name, owner, &files).with_context(|| format!("skill {name}"))?;
    }
    for path in children(&dir.join("secrets"))? {
        secret(tx, &stem(&path, "toml")?, owner, toml_file(&path)?)?;
    }
    for path in children(&dir.join("mcp"))? {
        let name = stem(&path, "json")?;
        let file: McpFile =
            super::old::json(&std::fs::read_to_string(&path)?).with_context(|| format!("mcp {name}"))?;
        mcp::create(tx, &server(name, owner, file)?)?;
    }
    Ok(())
}

/// 目录里的各项，按名字；没有这个目录就是空的。访达留下的 `.DS_Store` 不算。
fn children(dir: &Path) -> Result<BTreeSet<std::path::PathBuf>> {
    if !dir.exists() {
        return Ok(BTreeSet::new());
    }
    let all = std::fs::read_dir(dir)?.map(|entry| Ok(entry?.path()));
    let all = all.collect::<Result<BTreeSet<_>>>()?;
    Ok(all.into_iter().filter(|path| path.file_name().is_some_and(|name| name != ".DS_Store")).collect())
}

fn stem(path: &Path, extension: &str) -> Result<String> {
    ensure!(path.extension().is_some_and(|e| e == extension), "{} is not a .{extension} file", path.display());
    path_of(Path::new(path.file_stem().context("a file has a name")?))
}

fn remember(tx: &Transaction, spot: &Spot, path: &Path) -> Result<()> {
    let put = library::put(tx, spot, &std::fs::read(path)?, None, None);
    put.with_context(|| format!("{}", path.display()))?.map_err(|stale| anyhow!("{}: {stale:?}", path.display()))
}

/// 一个 skill 的全部文件。Python 的字节码缓存是跑的时候生成的，不带。
fn collect(dir: &Path, prefix: &str, into: &mut BTreeMap<String, Vec<u8>>, report: &mut Report) -> Result<()> {
    for path in children(dir)? {
        let name = path_of(Path::new(path.file_name().context("a file has a name")?))?;
        if name == "__pycache__" {
            report.note(Section::Skipped, "skill 里的 __pycache__ 目录");
        } else if path.is_dir() {
            collect(&path, &format!("{prefix}{name}/"), into, report)?;
        } else {
            into.insert(format!("{prefix}{name}"), std::fs::read(&path)?);
        }
    }
    Ok(())
}

/// 密文照搬：两边用同一把主密钥，passkey 锁着的连服务端也解不开。
fn secret(tx: &Transaction, name: &str, owner: Option<AgentId>, file: SecretFile) -> Result<()> {
    let SecretFile { description, usage, ciphertext, passkey, value, keypair, address } = file;
    let (lock, sealed) = match (ciphertext, passkey, value) {
        (Some(ciphertext), None, None) => ("server", ciphertext),
        (None, Some(sealed), None) => ("passkey", serde_json::to_string(&sealed)?),
        (None, None, Some(value)) => ("plain", value),
        _ => bail!("secret {name} must be stored in exactly one way"),
    };
    if let (Some(algorithm), Some(address)) = (&keypair, &address) {
        let parsed = algorithm.parse().and_then(|algorithm| Identity::parse(algorithm, address));
        parsed.map_err(|why| anyhow!("secret {name}: {why}"))?;
    }
    tx.execute(
        "INSERT INTO secret (name, owner, description, usage, lock, sealed, algorithm, address)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        (
            name,
            owner.map(|id| id.to_string()),
            description.trim(),
            usage.as_deref().unwrap_or("shell"),
            lock,
            sealed,
            keypair,
            address,
        ),
    )
    .with_context(|| format!("secret {name}"))?;
    Ok(())
}

fn server(name: String, owner: Option<AgentId>, file: McpFile) -> Result<Server> {
    let McpFile { transport, command, args, env, url, headers, enabled } = file;
    let transport = match (transport.as_str(), command, url) {
        ("stdio", Some(command), _) => Transport::Stdio { command, args, env },
        ("http", _, Some(url)) => Transport::Http { url, headers },
        _ => bail!("MCP server {name} has an unknown transport"),
    };
    Ok(Server { name, owner, enabled, transport })
}
