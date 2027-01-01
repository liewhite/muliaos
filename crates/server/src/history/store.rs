//! 工作历史领域的表，只有本领域读写。

use std::ops::Range;

use anyhow::Result;
use rusqlite::{Row, Transaction, params};

use super::{Entry, Failure, Importance, New, Query};
use crate::agents::AgentId;
use crate::db::{json, now};
use crate::search;
use crate::sessions::SessionId;

pub const SCHEMA: crate::db::Schema = crate::db::Schema { domain: "history", steps: &[include_str!("schema.sql")] };

pub fn append(tx: &Transaction, agent: AgentId, session: SessionId, new: &New) -> Result<i64> {
    insert(tx, None, agent, Some(session), new, now())
}

/// 从旧系统搬来的，编号照旧。
pub fn restore(tx: &Transaction, Entry { id, agent, new, session, at }: &Entry) -> Result<()> {
    insert(tx, Some(*id), *agent, *session, new, *at).map(drop)
}

/// `id` 不给就取下一个。
fn insert(
    tx: &Transaction,
    id: Option<i64>,
    agent: AgentId,
    session: Option<SessionId>,
    new: &New,
    at: i64,
) -> Result<i64> {
    let New { day, title, summary, refs, importance } = new;
    tx.execute(
        "INSERT INTO history (id, agent, day, title, summary, refs, importance, session, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            agent.to_string(),
            day.to_string(),
            title,
            summary,
            serde_json::to_string(refs)?,
            importance.level(),
            session.map(|id| id.to_string()),
            at
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO history_text (rowid, title, summary, refs) VALUES (?1, ?2, ?3, ?4)",
        (id, search::indexed(title), search::indexed(summary), search::indexed(&refs.join(" "))),
    )?;
    Ok(id)
}

const COLUMNS: &str = "id, agent, day, title, summary, refs, importance, session, created_at";
const WANTED: &str =
    "(?1 IS NULL OR agent = ?1) AND (?2 IS NULL OR day >= ?2) AND (?3 IS NULL OR day <= ?3) AND importance >= ?4";

pub fn search(tx: &Transaction, query: &Query) -> Result<Vec<Entry>> {
    let Query { text, agent, since, until, importance, limit } = query;
    let words = match text.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        None => None,
        Some(text) => match search::query(text) {
            Some(words) => Some(words),
            None => return Ok(Vec::new()),
        },
    };
    let (agent, since, until) =
        (agent.map(|a| a.to_string()), since.map(|d| d.to_string()), until.map(|d| d.to_string()));
    let (importance, limit) = (importance.level(), *limit);
    match words {
        None => {
            let query = format!("SELECT {COLUMNS} FROM history WHERE {WANTED} ORDER BY day DESC, id DESC LIMIT ?5");
            tx.prepare(&query)?.query_map(params![agent, since, until, importance, limit], entry)?.map(|e| e?).collect()
        }
        // 标题和引用里出现的更相关
        Some(words) => {
            let query = format!(
                "SELECT {COLUMNS} FROM history JOIN (
                   SELECT rowid AS hit, bm25(history_text, 3.0, 1.0, 3.0) AS distance FROM history_text WHERE history_text MATCH ?6
                 ) ON id = hit
                 WHERE {WANTED} ORDER BY distance, importance DESC, day DESC, id DESC LIMIT ?5"
            );
            let params = params![agent, since, until, importance, limit, words];
            tx.prepare(&query)?.query_map(params, entry)?.map(|e| e?).collect()
        }
    }
}

fn entry(r: &Row) -> rusqlite::Result<Result<Entry>> {
    let (id, agent, day): (_, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
    let (title, summary, refs): (_, _, String) = (r.get(3)?, r.get(4)?, r.get(5)?);
    let (importance, session, at): (_, Option<String>, _) = (r.get(6)?, r.get(7)?, r.get(8)?);
    Ok((|| {
        Ok(Entry {
            id,
            agent: agent.parse()?,
            new: New { day: day.parse()?, title, summary, refs: json(&refs)?, importance: Importance::of(importance)? },
            session: session.map(|id| id.parse()).transpose()?,
            at,
        })
    })())
}

/// 记过历史的全部 agent，包括已经删除的。
pub fn agents(tx: &Transaction) -> Result<Vec<AgentId>> {
    let mut stmt = tx.prepare("SELECT DISTINCT agent FROM history")?;
    stmt.query_map([], |r| r.get::<_, String>(0))?.map(|id| Ok(id?.parse()?)).collect()
}

pub fn add_failure(tx: &Transaction, Failure { agent, session, error, at }: &Failure) -> Result<()> {
    tx.execute(
        "INSERT INTO failure (agent, session, error, at) VALUES (?1, ?2, ?3, ?4)",
        (agent.to_string(), session.to_string(), error, at),
    )?;
    Ok(())
}

pub fn failures(tx: &Transaction, agent: Option<AgentId>, span: Range<i64>) -> Result<Vec<Failure>> {
    let mut stmt = tx.prepare(
        "SELECT agent, session, error, at FROM failure
         WHERE at >= ?1 AND at < ?2 AND (?3 IS NULL OR agent = ?3) ORDER BY id",
    )?;
    let rows = stmt.query_map((span.start, span.end, agent.map(|a| a.to_string())), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?))
    })?;
    rows.map(|row| {
        let (agent, session, error, at) = row?;
        Ok(Failure { agent: agent.parse()?, session: session.parse()?, error, at })
    })
    .collect()
}
