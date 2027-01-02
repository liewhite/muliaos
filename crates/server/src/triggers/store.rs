//! 触发器领域的表，只有本领域读写。

use anyhow::Result;
use rusqlite::{OptionalExtension, Row, Transaction};
use serde::Serialize;

use super::{Trigger, TriggerId};
use crate::agents::AgentId;
use crate::db::json;
use crate::refuse;

pub const SCHEMA: crate::db::Schema = crate::db::Schema {
    domain: "triggers",
    steps: &[include_str!("schema.sql"), include_str!("warned.sql"), include_str!("held.sql")],
};

const COLUMNS: &str =
    "id, name, agent, prompt, how, phase, revision, last_session, last_fired, baseline, fault, stream, warned";

fn trigger(r: &Row) -> rusqlite::Result<Result<Trigger>> {
    let text = |i| r.get::<_, String>(i);
    let maybe = |i| r.get::<_, Option<String>>(i);
    let (id, name, agent, prompt) = (text(0)?, text(1)?, text(2)?, text(3)?);
    let (how, phase, revision) = (text(4)?, text(5)?, r.get(6)?);
    let (last_session, last_fired, baseline) = (maybe(7)?, r.get(8)?, maybe(9)?);
    let (fault, stream, warned) = (maybe(10)?, text(11)?, maybe(12)?);
    Ok((|| {
        Ok(Trigger {
            id: id.parse()?,
            name,
            agent: agent.parse()?,
            prompt,
            how: json(&how)?,
            phase: json(&phase)?,
            revision,
            last_session: last_session.map(|id| id.parse()).transpose()?,
            last_fired,
            baseline,
            fault: fault.map(|f| json(&f)).transpose()?,
            stream: json(&stream)?,
            warned: warned.map(|id| id.parse()).transpose()?,
        })
    })())
}

pub fn all(tx: &Transaction) -> Result<Vec<Trigger>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM trigger_def ORDER BY key"))?;
    stmt.query_map([], trigger)?.map(|t| t?).collect()
}

pub fn find(tx: &Transaction, id: TriggerId) -> Result<Option<Trigger>> {
    tx.query_row(&format!("SELECT {COLUMNS} FROM trigger_def WHERE id = ?1"), [id.to_string()], trigger)
        .optional()?
        .transpose()
}

pub fn named(tx: &Transaction, name: &str) -> Result<Option<Trigger>> {
    let query = format!("SELECT {COLUMNS} FROM trigger_def WHERE key = ?1");
    tx.query_row(&query, [key(name)], trigger).optional()?.transpose()
}

fn key(name: &str) -> String {
    name.trim().to_lowercase()
}

pub fn save(tx: &Transaction, t: &Trigger) -> Result<()> {
    if named(tx, &t.name)?.is_some_and(|other| other.id != t.id) {
        refuse!("已经有叫 {} 的触发器（不分大小写）", t.name);
    }
    fn text<T: Serialize>(value: &T) -> Result<String> {
        Ok(serde_json::to_string(value)?)
    }
    tx.execute(
        "INSERT INTO trigger_def (id, name, key, agent, prompt, how, phase, revision, last_session, last_fired,
           baseline, fault, stream, warned)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT (id) DO UPDATE SET name = ?2, key = ?3, agent = ?4, prompt = ?5, how = ?6, phase = ?7, revision = ?8,
           last_session = ?9, last_fired = ?10, baseline = ?11, fault = ?12, stream = ?13, warned = ?14",
        rusqlite::params![
            t.id.to_string(),
            t.name,
            key(&t.name),
            t.agent.to_string(),
            t.prompt,
            text(&t.how)?,
            text(&t.phase)?,
            t.revision,
            t.last_session.map(|s| s.to_string()),
            t.last_fired,
            t.baseline,
            t.fault.as_ref().map(text).transpose()?,
            text(&t.stream)?,
            t.warned.map(|s| s.to_string()),
        ],
    )?;
    Ok(())
}

pub fn remove(tx: &Transaction, id: TriggerId) -> Result<()> {
    tx.execute("DELETE FROM trigger_def WHERE id = ?1", [id.to_string()])?;
    Ok(())
}

pub fn of_agent(tx: &Transaction, agent: AgentId) -> Result<Vec<Trigger>> {
    Ok(all(tx)?.into_iter().filter(|t| t.agent == agent).collect())
}
