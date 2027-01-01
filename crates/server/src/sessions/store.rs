//! 会话领域的表，只有本领域读写。

use anyhow::{Context, Result, ensure};
use rusqlite::Transaction;

use super::{Body, End, Entry, Line, Mail, Progress, Reply, SessionId, Snapshot, State, search};
use crate::agents::AgentId;
use crate::db::{json, now};
use crate::models::{ModelRef, Usage};
use crate::usage;

pub const SCHEMA: crate::db::Schema = crate::db::Schema {
    domain: "sessions",
    steps: &[include_str!("schema.sql"), include_str!("search.sql"), include_str!("past_usage.sql")],
};

pub fn create(tx: &Transaction, id: SessionId, agent: AgentId, model: Option<&ModelRef>) -> Result<()> {
    tx.execute(
        "INSERT INTO session (id, agent, model, state, created_at) VALUES (?1, ?2, ?3, 'idle', ?4)",
        (id.to_string(), agent.to_string(), model.map(ModelRef::to_string), now()),
    )?;
    Ok(())
}

pub fn exists(tx: &Transaction, id: SessionId) -> Result<bool> {
    Ok(tx.query_row("SELECT EXISTS (SELECT 1 FROM session WHERE id = ?1)", [id.to_string()], |r| r.get(0))?)
}

/// 还有事要做的会话。失败的不算：要等用户重试，或者来了新消息。
pub fn unfinished(tx: &Transaction) -> Result<Vec<SessionId>> {
    let mut stmt = tx.prepare(
        "SELECT id FROM session WHERE state = 'running'
           OR (state = 'idle' AND EXISTS (SELECT 1 FROM mail WHERE session_id = session.id))",
    )?;
    stmt.query_map([], |r| r.get::<_, String>(0))?.map(|id| Ok(id?.parse()?)).collect()
}

pub fn set_state(tx: &Transaction, id: SessionId, state: &State) -> Result<()> {
    let (state, error) = match state {
        State::Idle => ("idle", None),
        State::Running => ("running", None),
        State::Failed(error) => ("failed", Some(error)),
    };
    let n = tx.execute("UPDATE session SET state = ?2, error = ?3 WHERE id = ?1", (id.to_string(), state, error))?;
    ensure!(n == 1, "no session {id}");
    Ok(())
}

fn head(tx: &Transaction, id: SessionId) -> Result<(AgentId, Option<ModelRef>, State)> {
    type Row = (String, Option<String>, String, Option<String>);
    let (agent, model, state, error): Row = tx
        .query_row("SELECT agent, model, state, error FROM session WHERE id = ?1", [id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .with_context(|| format!("session {id}"))?;
    let state = match (state.as_str(), error) {
        ("idle", None) => State::Idle,
        ("running", None) => State::Running,
        ("failed", Some(error)) => State::Failed(error),
        (other, error) => anyhow::bail!("session {id} is in an impossible state: {other} {error:?}"),
    };
    let model = model.map(|m| m.parse().map_err(anyhow::Error::msg)).transpose()?;
    Ok((agent.parse()?, model, state))
}

pub fn agent(tx: &Transaction, id: SessionId) -> Result<AgentId> {
    Ok(head(tx, id)?.0)
}

/// 开始一次运行。
pub fn begin(tx: &Transaction, id: SessionId, system: &str) -> Result<()> {
    tx.execute("UPDATE session SET system = ?2 WHERE id = ?1", (id.to_string(), system))?;
    set_state(tx, id, &State::Running)
}

const LINES: &str = "SELECT id, coalesce(
   (SELECT body ->> '$.text' FROM entry WHERE session_id = session.id AND body ->> '$.kind' = 'mail' ORDER BY id LIMIT 1),
   (SELECT mail ->> '$.text' FROM mail WHERE session_id = session.id ORDER BY id LIMIT 1), ''),
   max(created_at,
     coalesce((SELECT created_at FROM entry WHERE session_id = session.id ORDER BY id DESC LIMIT 1), 0),
     coalesce((SELECT created_at FROM mail WHERE session_id = session.id ORDER BY id DESC LIMIT 1), 0)) AS at
 FROM session";

/// 最近有动静的在前。
pub fn recent(tx: &Transaction, limit: usize) -> Result<Vec<Line>> {
    lines(tx, "ORDER BY at DESC, id LIMIT ?1", [limit])
}

pub fn line(tx: &Transaction, id: SessionId) -> Result<Line> {
    lines(tx, "WHERE id = ?1", [id.to_string()])?.pop().with_context(|| format!("session {id}"))
}

fn lines(tx: &Transaction, which: &str, params: impl rusqlite::Params) -> Result<Vec<Line>> {
    let mut stmt = tx.prepare(&format!("{LINES} {which}"))?;
    let rows = stmt.query_map(params, |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))?;
    rows.map(|row| {
        let (id, first, at) = row?;
        let id = id.parse()?;
        let (agent, _, state) = head(tx, id)?;
        Ok(Line { id, agent, state, first, at })
    })
    .collect()
}

/// 有会话还有事要做，或者有命令没收尾。
pub fn is_busy(tx: &Transaction, agent: AgentId) -> Result<bool> {
    let busy = "SELECT EXISTS (
        SELECT 1 FROM session WHERE agent = ?1 AND (
          state = 'running'
          OR (state = 'idle' AND EXISTS (SELECT 1 FROM mail WHERE session_id = session.id))
          OR EXISTS (SELECT 1 FROM tool_call JOIN entry ON entry.id = entry_id WHERE session_id = session.id AND open)))";
    Ok(tx.query_row(busy, [agent.to_string()], |r| r.get(0))?)
}

pub fn remove_all(tx: &Transaction, agent: AgentId) -> Result<()> {
    const ITS: &str = "session_id IN (SELECT id FROM session WHERE agent = ?1)";
    for delete in [
        format!("DELETE FROM entry_text WHERE rowid IN (SELECT id FROM entry WHERE {ITS})"),
        format!("DELETE FROM tool_call WHERE entry_id IN (SELECT id FROM entry WHERE {ITS})"),
        format!("DELETE FROM entry WHERE {ITS}"),
        format!("DELETE FROM mail WHERE {ITS}"),
        "DELETE FROM session WHERE agent = ?1".into(),
    ] {
        tx.execute(&delete, [agent.to_string()])?;
    }
    Ok(())
}

/// 决定下一步要看的。
pub struct Situation {
    pub state: State,
    /// 有没做完的工具调用
    pub open_calls: bool,
    pub queued: bool,
}

pub fn situation(tx: &Transaction, id: SessionId) -> Result<Situation> {
    let (_, _, state) = head(tx, id)?;
    let (open_calls, queued) = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM tool_call JOIN entry ON entry.id = entry_id WHERE session_id = ?1 AND open),
                EXISTS (SELECT 1 FROM mail WHERE session_id = ?1)",
        [id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(Situation { state, open_calls, queued })
}

// ---- 消息 ----

/// 排上一条消息。之前失败了的就此翻篇：马上会开始新的一次运行。
pub fn enqueue(tx: &Transaction, id: SessionId, mail: &Mail) -> Result<()> {
    if let (.., State::Failed(_)) = head(tx, id)? {
        set_state(tx, id, &State::Idle)?;
    }
    tx.execute(
        "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, ?2, ?3)",
        (id.to_string(), serde_json::to_string(mail)?, now()),
    )?;
    Ok(())
}

fn queued(tx: &Transaction, id: SessionId) -> Result<Vec<Mail>> {
    let mut stmt = tx.prepare("SELECT mail FROM mail WHERE session_id = ?1 ORDER BY id")?;
    stmt.query_map([id.to_string()], |r| r.get::<_, String>(0))?.map(|mail| json(&mail?)).collect()
}

/// 把排着队的消息移进时间线。
pub fn take_mail(tx: &Transaction, id: SessionId) -> Result<()> {
    for mail in queued(tx, id)? {
        append(tx, id, &Body::Mail(mail), &[])?;
    }
    tx.execute("DELETE FROM mail WHERE session_id = ?1", [id.to_string()])?;
    Ok(())
}

// ---- 时间线 ----

/// 在末尾加一条；`calls` 是回复里各个工具调用现在的情况。
pub fn append(tx: &Transaction, id: SessionId, body: &Body, calls: &[Progress]) -> Result<()> {
    tx.execute(
        "INSERT INTO entry (session_id, body, summary, created_at) VALUES (?1, ?2, ?3, ?4)",
        (id.to_string(), serde_json::to_string(body)?, matches!(body, Body::Summary { .. }), now()),
    )?;
    let entry = tx.last_insert_rowid();
    search::index(tx, entry, body)?;
    if let Some((model, used)) = used(body) {
        usage::record(tx, agent(tx, id)?, id, model, used)?;
    }
    for (position, progress) in calls.iter().enumerate() {
        tx.execute(
            "INSERT INTO tool_call (entry_id, position, progress, open) VALUES (?1, ?2, ?3, ?4)",
            (entry, position, serde_json::to_string(progress)?, progress.is_open()),
        )?;
    }
    Ok(())
}

/// 这一条是请求模型得来的话，用了多少。停掉的不知道。
fn used(body: &Body) -> Option<(&ModelRef, &Usage)> {
    match body {
        Body::Reply(Reply { model, end: End::Model { usage, .. }, .. }) | Body::Summary { model, usage, .. } => {
            Some((model, usage))
        }
        Body::Reply(Reply { end: End::Halted, .. }) | Body::Context { .. } | Body::Mail(_) | Body::Notice { .. } => {
            None
        }
    }
}

/// 一个工具调用有了进展。
pub fn advance(tx: &Transaction, entry: i64, position: usize, progress: &Progress) -> Result<()> {
    let n = tx.execute(
        "UPDATE tool_call SET progress = ?3, open = ?4 WHERE entry_id = ?1 AND position = ?2 AND open",
        (entry, position, serde_json::to_string(progress)?, progress.is_open()),
    )?;
    ensure!(n == 1, "tool call {position} of entry {entry} is already done");
    Ok(())
}

/// 从第几条起模型还看得到：最近的压缩点，没压缩过就是开头。
fn visible_from(tx: &Transaction, id: SessionId) -> Result<i64> {
    let last = "SELECT coalesce(max(id), 0) FROM entry WHERE session_id = ?1 AND summary";
    Ok(tx.query_row(last, [id.to_string()], |r| r.get(0))?)
}

fn entries(tx: &Transaction, id: SessionId, from: i64) -> Result<Vec<Entry>> {
    let mut entries =
        tx.prepare("SELECT id, created_at, body FROM entry WHERE session_id = ?1 AND id >= ?2 ORDER BY id")?;
    let mut calls = tx.prepare("SELECT progress FROM tool_call WHERE entry_id = ?1 ORDER BY position")?;
    let rows = entries.query_map((id.to_string(), from), |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))?;
    rows.map(|row| {
        let (id, at, body) = row?;
        let calls = calls.query_map([id], |r| r.get::<_, String>(0))?.map(|p| json(&p?)).collect::<Result<_>>()?;
        Ok(Entry { id, at, body: json(&body)?, calls })
    })
    .collect()
}

pub fn snapshot(tx: &Transaction, id: SessionId, from: i64) -> Result<Snapshot> {
    let (agent, model, state) = head(tx, id)?;
    let last = "SELECT coalesce(max(id), 0) FROM entry WHERE session_id = ?1";
    let last = tx.query_row(last, [id.to_string()], |r| r.get(0))?;
    Ok(Snapshot { agent, model, state, entries: entries(tx, id, from)?, queued: queued(tx, id)?, last })
}

/// 模型看得到的时间线。
pub fn visible(tx: &Transaction, id: SessionId) -> Result<Vec<Entry>> {
    entries(tx, id, visible_from(tx, id)?)
}

/// 做下一步要用的。
pub struct Work {
    pub agent: AgentId,
    /// 这个会话指定的
    pub model: Option<ModelRef>,
    /// 这次运行的固定说明
    pub system: String,
    /// 模型看得到的时间线
    pub visible: Vec<Entry>,
}

pub fn work(tx: &Transaction, id: SessionId) -> Result<Work> {
    let (agent, model, _) = head(tx, id)?;
    let system: Option<String> =
        tx.query_row("SELECT system FROM session WHERE id = ?1", [id.to_string()], |r| r.get(0))?;
    let system = system.with_context(|| format!("session {id} has never run"))?;
    Ok(Work { agent, model, system, visible: visible(tx, id)? })
}

/// 用户亲手发的全部消息，从新到旧。
pub fn user_messages(tx: &Transaction, id: SessionId) -> Result<Vec<String>> {
    let mut stmt = tx.prepare(
        "SELECT body ->> '$.text' FROM entry
         WHERE session_id = ?1 AND body ->> '$.kind' = 'mail' AND body ->> '$.source.kind' = 'user' ORDER BY id DESC",
    )?;
    Ok(stmt.query_map([id.to_string()], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Db, Schema};
    use crate::models::{Stop, Turn};

    #[tokio::test]
    async fn an_old_database_keeps_its_usage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let old = Db::migrate(&path, &[Schema { domain: "sessions", steps: &SCHEMA.steps[..1] }]).unwrap();
        let (agent, id) = (AgentId::new(), "6b0e6a0e-5b0a-4f0e-8a55-9f8f0e1f2a3b".parse::<SessionId>().unwrap());
        let model: ModelRef = "a:b".parse().unwrap();
        let reply = |end| Body::Reply(Reply { turn: Turn { parts: vec![], sealed: None }, model: model.clone(), end });
        let usage = |input| Usage { input, output: 1, cache_read: 2, cache_write: 3 };
        let bodies = [
            reply(End::Model { stop: Stop::Finished, usage: usage(10) }),
            reply(End::Halted),
            Body::Summary { text: "s".into(), model: model.clone(), usage: usage(20) },
            Body::Notice { text: "n".into() },
        ];
        old.write(move |tx| {
            create(tx, id, agent, None)?;
            for body in bodies {
                let row = (id.to_string(), serde_json::to_string(&body)?);
                tx.execute("INSERT INTO entry (session_id, body, summary, created_at) VALUES (?1, ?2, FALSE, 7)", row)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        drop(old);
        let new = Db::migrate(&path, &[usage::SCHEMA, SCHEMA]).unwrap();
        let totals = new.read(|tx| usage::totals(tx, 7..8)).await.unwrap();
        let used = Usage { input: 30, output: 2, cache_read: 4, cache_write: 6 };
        assert_eq!(totals, [usage::Total { agent, model: "a:b".into(), requests: 2, used }]);
    }
}
