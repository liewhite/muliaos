//! skill 里列在 `approval` 的脚本，每次执行前要用户批准；用户可以说以后一样的都同意。

use anyhow::Result;
use muliao_protocol::Sha256;
use rusqlite::{OptionalExtension, Transaction};

use super::skill::MAIN;
use crate::agents::AgentId;
use crate::db::{json, now};
use crate::refuse;

/// 一次执行的全部：样样相同才算同一件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub agent: AgentId,
    pub skill: String,
    pub script: String,
    pub args: Vec<String>,
    /// 排好序的
    pub secrets: Vec<String>,
    /// [`fingerprint`]
    pub files_hash: String,
}

pub struct Grant {
    pub id: i64,
    pub script: Script,
    pub at: i64,
}

/// 除 SKILL.md 以外全部文件的 [`digest`]。
pub fn fingerprint(files: &[(String, Vec<u8>)]) -> String {
    digest(files.iter().filter(|(path, _)| path != MAIN)).to_string()
}

/// 一组文件的摘要，与顺序无关。路径和内容各自先取摘要：直接拼起来的话，内容里能伪造出分界。
pub fn digest<'a>(files: impl IntoIterator<Item = &'a (String, Vec<u8>)>) -> Sha256 {
    let mut files: Vec<_> = files.into_iter().collect();
    files.sort();
    let each = files.into_iter().flat_map(|(path, content)| [Sha256::of(path.as_bytes()), Sha256::of(content)]);
    Sha256::of(each.map(|hash| hash.to_string()).collect::<String>().as_bytes())
}

pub fn exists(tx: &Transaction, script: &Script) -> Result<bool> {
    let Script { agent, skill, script, args, secrets, files_hash } = script;
    let key =
        (agent.to_string(), skill, script, serde_json::to_string(args)?, serde_json::to_string(secrets)?, files_hash);
    let query = "SELECT 1 FROM script_grant
                 WHERE agent = ?1 AND skill = ?2 AND script = ?3 AND args = ?4 AND secrets = ?5 AND files_hash = ?6";
    Ok(tx.query_row(query, key, |_| Ok(())).optional()?.is_some())
}

/// 记过的再记一次也没关系。
pub fn add(tx: &Transaction, script: &Script) -> Result<()> {
    let Script { agent, skill, script, args, secrets, files_hash } = script;
    tx.execute(
        "INSERT OR IGNORE INTO script_grant (agent, skill, script, args, secrets, files_hash, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        (
            agent.to_string(),
            skill,
            script,
            serde_json::to_string(args)?,
            serde_json::to_string(secrets)?,
            files_hash,
            now(),
        ),
    )?;
    Ok(())
}

pub fn of_skill(tx: &Transaction, skill: &str) -> Result<Vec<Grant>> {
    select(tx, "WHERE skill = ?1 ORDER BY id", [skill])
}

/// 全部，按 skill、先后排。
pub fn all(tx: &Transaction) -> Result<Vec<Grant>> {
    select(tx, "ORDER BY skill, id", [])
}

fn select(tx: &Transaction, which: &str, params: impl rusqlite::Params) -> Result<Vec<Grant>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT id, agent, skill, script, args, secrets, files_hash, created_at FROM script_grant {which}"
    ))?;
    let rows = stmt.query_map(params, |r| {
        let text = |i| r.get::<_, String>(i);
        Ok((r.get(0)?, text(1)?, text(2)?, text(3)?, text(4)?, text(5)?, text(6)?, r.get(7)?))
    })?;
    rows.map(|row| {
        let (id, agent, skill, script, args, secrets, files_hash, at) = row?;
        let (agent, args, secrets) = (agent.parse()?, json(&args)?, json(&secrets)?);
        Ok(Grant { id, script: Script { agent, skill, script, args, secrets, files_hash }, at })
    })
    .collect()
}

pub fn revoke(tx: &Transaction, id: i64) -> Result<()> {
    if tx.execute("DELETE FROM script_grant WHERE id = ?1", [id])? == 0 {
        refuse!("这条已经收回了");
    }
    Ok(())
}

pub fn forget_skill(tx: &Transaction, skill: &str) -> Result<()> {
    tx.execute("DELETE FROM script_grant WHERE skill = ?1", [skill])?;
    Ok(())
}

pub fn forget_agent(tx: &Transaction, agent: AgentId) -> Result<()> {
    tx.execute("DELETE FROM script_grant WHERE agent = ?1", [agent.to_string()])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_cannot_imitate_a_boundary() {
        let files = |all: &[(&str, &str)]| -> Vec<(String, Vec<u8>)> {
            all.iter().map(|(path, text)| (path.to_string(), text.as_bytes().to_vec())).collect()
        };
        let good = files(&[("a", "1\0go.sh\0evil"), ("go.sh", "good")]);
        let evil = files(&[("a", "1"), ("go.sh", "evil\0go.sh\0good")]);
        assert_ne!(fingerprint(&good), fingerprint(&evil));
        let reordered: Vec<_> = good.iter().rev().cloned().chain(files(&[(MAIN, "说明")])).collect();
        assert_eq!(fingerprint(&good), fingerprint(&reordered), "neither the order nor SKILL.md counts");
    }
}
