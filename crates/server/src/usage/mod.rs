//! 用量：每次模型请求用了多少 token。会话存下回复的那个事务里记一笔，所以不漏也不重。

use std::ops::Range;

use anyhow::Result;
use rusqlite::Transaction;

use crate::agents::AgentId;
use crate::db::now;
use crate::models::{ModelRef, Usage};
use crate::sessions::SessionId;

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "usage", steps: &[include_str!("schema.sql"), include_str!("by_session.sql")] };

pub fn record(tx: &Transaction, agent: AgentId, session: SessionId, model: &ModelRef, used: &Usage) -> Result<()> {
    record_at(tx, agent, session, model, used, now())
}

/// `at`：什么时候用的，Unix 毫秒。
pub fn record_at(
    tx: &Transaction,
    agent: AgentId,
    session: SessionId,
    model: &ModelRef,
    used: &Usage,
    at: i64,
) -> Result<()> {
    let Usage { input, output, cache_read, cache_write } = *used;
    tx.prepare_cached(
        "INSERT INTO usage (agent, session, model, input, output, cache_read, cache_write, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute((
        agent.to_string(),
        session.to_string(),
        model.to_string(),
        input,
        output,
        cache_read,
        cache_write,
        at,
    ))?;
    Ok(())
}

/// 一个会话到现在的合计。
pub fn of_session(tx: &Transaction, session: SessionId) -> Result<Usage> {
    let query = "SELECT coalesce(sum(input), 0), coalesce(sum(output), 0), coalesce(sum(cache_read), 0),
                        coalesce(sum(cache_write), 0)
                 FROM usage WHERE session = ?1";
    Ok(tx.query_row(query, [session.to_string()], |r| {
        Ok(Usage { input: r.get(0)?, output: r.get(1)?, cache_read: r.get(2)?, cache_write: r.get(3)? })
    })?)
}

/// 一段时间里，一个 agent 用一个模型的合计。
#[derive(Debug, Clone, PartialEq)]
pub struct Total {
    pub agent: AgentId,
    pub model: String,
    pub requests: u64,
    pub used: Usage,
}

pub fn totals(tx: &Transaction, span: Range<i64>) -> Result<Vec<Total>> {
    let mut stmt = tx.prepare_cached(
        "SELECT agent, model, count(*), sum(input), sum(output), sum(cache_read), sum(cache_write)
         FROM usage WHERE at >= ?1 AND at < ?2 GROUP BY agent, model ORDER BY agent, model",
    )?;
    let rows = stmt.query_map([span.start, span.end], |r| {
        let used = Usage { input: r.get(3)?, output: r.get(4)?, cache_read: r.get(5)?, cache_write: r.get(6)? };
        Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, used))
    })?;
    rows.map(|row| {
        let (agent, model, requests, used) = row?;
        Ok(Total { agent: agent.parse()?, model, requests, used })
    })
    .collect()
}
