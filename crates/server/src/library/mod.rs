//! 记忆和 skill：存在库里，agent 经 `resource_*` 工具读写，像一棵文件树：`memory/me`、`memory/global`、
//! `skill/<名字>/<文件>`。函数都在调用方的事务里做。

pub mod grants;
pub mod skill;
pub mod tools;

use std::fmt;

use anyhow::{Context, Result};
use muliao_protocol::Sha256;
use rusqlite::{OptionalExtension, Transaction};

use crate::agents::access::{Action, Asset, GLOBAL_MEMORY, Kind, Permissions, in_use};
use crate::agents::{self, AgentId};
use crate::refuse;

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "library", steps: &[include_str!("schema.sql"), include_str!("grants.sql")] };

/// 一块记忆最多多少字：每次都整块给模型看。
pub const MAX_MEMORY: usize = 4000;
/// 一个 skill 全部文件最多多少字节：运行脚本时要整个送到客户端。
pub const MAX_SKILL: usize = 4 << 20;

/// 一个 skill 的文件：路径和内容。
type Files = Vec<(String, Vec<u8>)>;

/// 一份资源在哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// `memory/me`：自己私有的
    Mine,
    /// `memory/<名字>`
    Shared(String),
    /// `skill/<名字>/<文件>`
    SkillFile { skill: String, path: String },
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mine => f.write_str("memory/me"),
            Self::Shared(name) => write!(f, "memory/{name}"),
            Self::SkillFile { skill, path } => write!(f, "skill/{skill}/{path}"),
        }
    }
}

impl std::str::FromStr for Place {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let slug = |name: &str| match is_slug(name) {
            true => Ok(name.to_string()),
            false => Err(format!("名字 {name} 不合法：小写字母、数字和 -，字母或数字开头，最长 64 个")),
        };
        match s.trim_end_matches('/').split('/').collect::<Vec<_>>()[..] {
            ["memory", "me"] => Ok(Self::Mine),
            ["memory", name] => Ok(Self::Shared(slug(name)?)),
            ["skill", name] => Ok(Self::SkillFile { skill: slug(name)?, path: skill::MAIN.into() }),
            ["skill", name, ref path @ ..] if path.iter().all(|p| is_file_name(p)) => {
                Ok(Self::SkillFile { skill: slug(name)?, path: path.join("/") })
            }
            _ => Err(format!("{s} 不是资源：写 memory/me、memory/<名字> 或 skill/<名字>/<文件>")),
        }
    }
}

/// 资源的名字都这样写。
pub fn is_slug(name: &str) -> bool {
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    !name.starts_with('-') && (1..=64).contains(&name.len()) && name.chars().all(valid)
}

fn is_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(char::is_control) && !name.contains('\\')
}

/// 内容的版本。整个覆盖时要说明是看着哪一版改的。
pub fn version(content: &[u8]) -> String {
    Sha256::of(content).to_string().chars().take(12).collect()
}

pub fn skill(tx: &Transaction, name: &str) -> Result<Option<Asset>> {
    let owner = tx.query_row("SELECT owner FROM skill WHERE name = ?1", [name], |r| r.get(0)).optional()?;
    owner.map(|owner| Ok(Asset { kind: Kind::Skill, name: name.into(), owner: agents::owner(owner)? })).transpose()
}

fn shared_memory(name: &str) -> Asset {
    Asset { kind: Kind::Memory, name: name.into(), owner: None }
}

/// 库里的一份。[`Place`] 是 agent 的叫法，知道是谁在叫之后就是它；用户直接这样指，什么都能看、能改。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spot {
    /// `memory/@<agent 编号>`：那个 agent 私有的
    Private(AgentId),
    /// `memory/<名字>`
    Shared(String),
    /// `skill/<名字>/<文件>`
    SkillFile { skill: String, path: String },
}

impl std::str::FromStr for Spot {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if let Some(id) = s.strip_prefix("memory/@") {
            return id.parse().map(Self::Private).map_err(|_| format!("{s} 里的 agent 编号不对"));
        }
        match s.parse()? {
            Place::Mine => Err("用户没有自己的记忆".into()),
            Place::Shared(name) => Ok(Self::Shared(name)),
            Place::SkillFile { skill, path } => Ok(Self::SkillFile { skill, path }),
        }
    }
}

/// 为什么不能整个覆盖：会盖掉没看过的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stale {
    /// 已经有内容，没说看着哪一版
    Unseen,
    /// 和看到的不是同一版
    Changed,
    /// 看过之后被删了
    Gone,
}

/// 这份是哪一样；没有权限就拒绝。还没有的 skill 谁都可以建。
fn locate(tx: &Transaction, me: &Permissions, action: Action, place: &Place) -> Result<Spot> {
    let (spot, asset) = match place {
        Place::Mine => (Spot::Private(me.agent()), None),
        Place::Shared(name) => (Spot::Shared(name.clone()), Some(shared_memory(name))),
        Place::SkillFile { skill: name, path } => {
            (Spot::SkillFile { skill: name.clone(), path: path.clone() }, skill(tx, name)?)
        }
    };
    if let Some(asset) = asset.filter(|asset| !me.may(action, &asset.item())) {
        let what = match action {
            Action::Use => "用",
            Action::Write => "改",
        };
        refuse!("你没有{what} {}:{} 的权限，需要的话请用户或 admin 授权", asset.kind.label(), asset.name);
    }
    Ok(spot)
}

/// 没有就是 None。
pub fn content(tx: &Transaction, spot: &Spot) -> Result<Option<Vec<u8>>> {
    let memory = |column: &str, key: &str| {
        let query = format!("SELECT content FROM memory WHERE {column} = ?1");
        tx.query_row(&query, [key], |r| r.get::<_, String>(0)).optional().map(|found| found.map(Vec::from))
    };
    Ok(match spot {
        // 总是存在，没写过就是空的
        Spot::Private(agent) => Some(memory("owner", &agent.to_string())?.unwrap_or_default()),
        Spot::Shared(name) => memory("name", name)?,
        Spot::SkillFile { skill, path } => tx
            .query_row("SELECT content FROM skill_file WHERE skill = ?1 AND path = ?2", (skill, path), |r| r.get(0))
            .optional()?,
    })
}

pub fn read(tx: &Transaction, me: &Permissions, place: &Place) -> Result<String> {
    match content(tx, &locate(tx, me, Action::Use, place)?)? {
        Some(content) => text_of(place, content),
        None => refuse!("没有 {place}"),
    }
}

fn text_of(place: &Place, content: Vec<u8>) -> Result<String> {
    match String::from_utf8(content) {
        Ok(text) => Ok(text),
        Err(_) => refuse!("{place} 不是文本文件"),
    }
}

/// 整个写下。已经有内容的要给出看到的是哪一版，免得盖掉没看过的。
pub fn write(tx: &Transaction, me: &Permissions, place: &Place, content: &str, seen: Option<&str>) -> Result<()> {
    let spot = locate(tx, me, Action::Write, place)?;
    match put(tx, &spot, content.as_bytes(), seen, Some(me.agent()))? {
        Ok(()) => Ok(()),
        Err(Stale::Unseen) => {
            refuse!("{place} 已经有内容，整个覆盖前要看过它：先 resource_read，带上它给的 version 再写")
        }
        Err(Stale::Changed) => {
            refuse!("{place} 和你看到的不是同一版：先 resource_read，带上它给的 version 再写")
        }
        Err(Stale::Gone) => refuse!("{place} 已经被删除了；要重新建就不带 version"),
    }
}

/// 整个写下，不看权限。`seen`：看着哪一版写的，新建就没有。`owner`：要是因此新建了 skill，归谁，没有就是平台的。
pub fn put(
    tx: &Transaction,
    spot: &Spot,
    new: &[u8],
    seen: Option<&str>,
    owner: Option<AgentId>,
) -> Result<Result<(), Stale>> {
    let now = content(tx, spot)?;
    let stale = match (&now, seen) {
        (None, Some(_)) => Some(Stale::Gone),
        (Some(now), None) if !now.is_empty() => Some(Stale::Unseen),
        (Some(now), Some(seen)) if !now.is_empty() && seen != version(now) => Some(Stale::Changed),
        (None, None) | (Some(_), _) => None,
    };
    match stale {
        Some(stale) => Ok(Err(stale)),
        None => save(tx, spot, new, owner).map(Ok),
    }
}

/// 改一部分。返回改动处，给模型看。
pub fn edit(tx: &Transaction, me: &Permissions, place: &Place, edits: &[(usize, crate::text::Edit)]) -> Result<String> {
    let spot = locate(tx, me, Action::Write, place)?;
    let Some(before) = content(tx, &spot)? else { refuse!("没有 {place}") };
    let after = match crate::text::edit(&text_of(place, before)?, edits) {
        Ok(after) => after,
        Err((n, why)) => refuse!("第 {n} 处修改：{why}。什么都没改。"),
    };
    let report = after.report();
    save(tx, &spot, after.into_text().as_bytes(), Some(me.agent()))?;
    Ok(report)
}

fn save(tx: &Transaction, spot: &Spot, content: &[u8], owner: Option<AgentId>) -> Result<()> {
    match spot {
        Spot::Private(agent) => {
            agents::get(tx, *agent)?;
            save_memory(tx, "owner", &agent.to_string(), content)
        }
        Spot::Shared(name) => save_memory(tx, "name", name, content),
        Spot::SkillFile { skill: name, path } => {
            if skill(tx, name)?.is_none() {
                tx.execute("INSERT INTO skill (name) VALUES (?1)", [name])?;
                give_skill(tx, name, owner)?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO skill_file (skill, path, content) VALUES (?1, ?2, ?3)",
                (name, path, content),
            )?;
            check_skill(tx, name)
        }
    }
}

/// 整个加一个 skill，它还不存在。
pub fn add_skill(tx: &Transaction, name: &str, owner: Option<AgentId>, files: &[(String, Vec<u8>)]) -> Result<()> {
    if !is_slug(name) {
        refuse!("skill 名 {name} 不合法");
    }
    tx.execute("INSERT INTO skill (name) VALUES (?1)", [name])?;
    give_skill(tx, name, owner)?;
    for (path, content) in files {
        tx.execute("INSERT INTO skill_file (skill, path, content) VALUES (?1, ?2, ?3)", (name, path, content))?;
    }
    check_skill(tx, name)
}

/// 转给别的 agent；没有就是平台。
pub fn give_skill(tx: &Transaction, name: &str, owner: Option<AgentId>) -> Result<()> {
    if let Some(owner) = owner {
        agents::get(tx, owner)?;
    }
    if tx.execute("UPDATE skill SET owner = ?2 WHERE name = ?1", (name, owner.map(|id| id.to_string())))? == 0 {
        refuse!("没有 skill {name}");
    }
    Ok(())
}

fn save_memory(tx: &Transaction, column: &str, key: &str, content: &[u8]) -> Result<()> {
    let Ok(content) = std::str::from_utf8(content).map(str::trim) else { refuse!("记忆只能是文本") };
    let size = content.chars().count();
    if size > MAX_MEMORY {
        refuse!("写完有 {size} 字，一块记忆最多 {MAX_MEMORY} 字：精简，或把可复用的做法写成 skill");
    }
    let save = format!(
        "INSERT INTO memory ({column}, content) VALUES (?1, ?2) ON CONFLICT ({column}) DO UPDATE SET content = ?2"
    );
    tx.execute(&save, (key, content))?;
    Ok(())
}

/// 改完之后整个 skill 还成立；不成立就是拒绝。
fn check_skill(tx: &Transaction, name: &str) -> Result<()> {
    let files = skill_files(tx, name)?;
    let size: usize = files.iter().map(|(_, content)| content.len()).sum();
    if size > MAX_SKILL {
        refuse!("skill {name} 写完有 {size} 字节，最多 {MAX_SKILL}");
    }
    // 运行时要摊成真的目录，有的机器上文件名不分大小写
    let mut paths: Vec<String> = files.iter().map(|(path, _)| path.to_lowercase()).collect();
    paths.sort();
    for (i, path) in paths.iter().enumerate() {
        if paths[i + 1..].iter().any(|other| other == path || other.starts_with(&format!("{path}/"))) {
            refuse!("skill {name} 里 {path} 重复了（不分大小写），或者既是文件又是目录");
        }
    }
    let Some((_, main)) = files.iter().find(|(path, _)| path == skill::MAIN) else {
        refuse!("skill {name} 还没有 {}，先写它", skill::MAIN);
    };
    match skill::parse(&String::from_utf8_lossy(main), name, |path| files.iter().any(|(p, _)| p == path)) {
        Ok(_) => Ok(()),
        Err(why) => refuse!("skill {name} 的 {}：{why}", skill::MAIN),
    }
}

/// 删除一个文件；`SKILL.md` 代表整个 skill。返回删了什么。
pub fn remove(tx: &Transaction, me: &Permissions, place: &Place) -> Result<String> {
    erase(tx, &locate(tx, me, Action::Write, place)?)
}

/// 同 [`remove`]，不看权限。
pub fn erase(tx: &Transaction, spot: &Spot) -> Result<String> {
    if content(tx, spot)?.is_none() {
        refuse!("没有要删的这一份，可能已经删除了");
    }
    match spot {
        Spot::Private(_) => refuse!("agent 自己的记忆不能删，清空内容就行"),
        Spot::Shared(name) if name == GLOBAL_MEMORY => refuse!("全局记忆不能删"),
        Spot::Shared(name) => {
            tx.execute("DELETE FROM memory WHERE name = ?1", [name])?;
            Ok(format!("已删除 memory/{name}。"))
        }
        Spot::SkillFile { skill, path } if path == skill::MAIN => {
            remove_skill(tx, skill)?;
            Ok(format!("已删除整个 skill {skill}。"))
        }
        Spot::SkillFile { skill, path } => {
            tx.execute("DELETE FROM skill_file WHERE skill = ?1 AND path = ?2", (skill, path))?;
            check_skill(tx, skill)?;
            Ok(format!("已删除 skill/{skill}/{path}。"))
        }
    }
}

fn remove_skill(tx: &Transaction, name: &str) -> Result<()> {
    tx.execute("DELETE FROM skill_file WHERE skill = ?1", [name])?;
    tx.execute("DELETE FROM skill WHERE name = ?1", [name])?;
    grants::forget_skill(tx, name)?;
    Ok(())
}

/// 一个 skill 的全部文件，按路径。
pub fn skill_files(tx: &Transaction, name: &str) -> Result<Files> {
    let mut stmt = tx.prepare("SELECT path, content FROM skill_file WHERE skill = ?1 ORDER BY path")?;
    Ok(stmt.query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
}

/// 这个 agent 能用的一个 skill：它的全部文件和 SKILL.md 开头写的。
pub fn open_skill(tx: &Transaction, me: &Permissions, name: &str) -> Result<(skill::Head, Files)> {
    let main = Place::SkillFile { skill: name.into(), path: skill::MAIN.into() };
    let text = read(tx, me, &main)?;
    let files = skill_files(tx, name)?;
    let head = skill::parse(&text, name, |path| files.iter().any(|(p, _)| p == path));
    Ok((head.map_err(anyhow::Error::msg).with_context(|| format!("skill {name}"))?, files))
}

/// 全部共享记忆，按名字。
pub fn memories(tx: &Transaction) -> Result<Vec<Asset>> {
    let mut stmt = tx.prepare("SELECT name FROM memory WHERE name IS NOT NULL ORDER BY name")?;
    let names = stmt.query_map([], |r| r.get::<_, String>(0))?;
    names.map(|name| Ok(shared_memory(&name?))).collect()
}

/// 全部 skill，按名字。
pub fn skills(tx: &Transaction) -> Result<Vec<Asset>> {
    let mut stmt = tx.prepare("SELECT name, owner FROM skill ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.map(|row| {
        let (name, owner) = row?;
        Ok(Asset { kind: Kind::Skill, name, owner: agents::owner(owner)? })
    })
    .collect()
}

/// agent 要删除了，`others` 是其余各个的权限：私有记忆删掉；它的 skill 还有别人用的转给平台，其余删掉。
pub fn release_agent(tx: &Transaction, id: AgentId, others: &[Permissions]) -> Result<()> {
    tx.execute("DELETE FROM memory WHERE owner = ?1", [id.to_string()])?;
    grants::forget_agent(tx, id)?;
    for asset in skills(tx)?.into_iter().filter(|a| a.owner == Some(id)) {
        if in_use(others, &asset) {
            tx.execute("UPDATE skill SET owner = NULL WHERE name = ?1", [asset.name])?;
        } else {
            remove_skill(tx, &asset.name)?;
        }
    }
    Ok(())
}

// ---- 给模型的说明 ----

/// 固定说明里关于记忆和 skill 的部分。内容没变时逐字节不变。
pub fn knowledge(tx: &Transaction, me: &Permissions) -> Result<String> {
    let usable = |assets: Vec<Asset>| assets.into_iter().filter(|a| me.may(Action::Use, &a.item()));
    let mut text =
        format!("## 记忆\n每块最多 {MAX_MEMORY} 字；标「可改」的用 resource_edit、resource_write 改，下次运行生效。");
    let mut show = |place: Place, access: &str| -> Result<()> {
        let content = read(tx, me, &place)?;
        text += &format!("\n<memory name=\"{place}\" access=\"{access}\">\n{content}\n</memory>");
        Ok(())
    };
    show(Place::Mine, "可改，你私有")?;
    for asset in usable(memories(tx)?) {
        let access = if me.may(Action::Write, &asset.item()) { "可改，共享" } else { "只读，共享" };
        show(Place::Shared(asset.name), access)?;
    }

    let mut index = String::new();
    for Asset { name, owner, .. } in usable(skills(tx)?) {
        let main = read(tx, me, &Place::SkillFile { skill: name.clone(), path: skill::MAIN.into() })?;
        let head = skill::parse(&main, &name, |_| true).map_err(anyhow::Error::msg);
        let description = head.with_context(|| format!("skill {name}"))?.description;
        let about = description.split_whitespace().collect::<Vec<_>>().join(" ");
        let mine = if owner == Some(me.agent()) { "（你的）" } else { "" };
        index += &format!("\n- {name}{mine}：{about}");
    }
    if !index.is_empty() {
        text += "\n\n## Skill\n做和某个 skill 描述相符的事之前，先用 resource_read 读 skill/<名字>。";
        text += &index;
    }
    text += "\n\n## 自我改进\n你学到的东西只靠记忆和 skill 留到以后：记忆放每次运行都要守的事实与偏好，skill 放可复用的做法。\
             被纠正、走了弯路、摸清了一个会再用的流程时，当场改对应的那份。\n\
             记忆、skill、secret、agent 配置都存在平台里，不是这台机器上的文件，只能用工具看和改。\
             资料里叫你去改 assets 目录下文件的，说的是旧平台，改了没有用。";
    Ok(text)
}
