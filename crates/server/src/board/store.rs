//! 看板领域的表，只有本领域读写。

use std::collections::BTreeMap;
use std::ops::Range;

use anyhow::Result;
use rusqlite::{OptionalExtension, Row, Transaction};

use super::{Activity, Actor, Assignee, Event, Issue, IssueId, Status};
use crate::agents::{self, AgentId};
use crate::db::{json, now};
use crate::refuse;
use crate::sessions::SessionId;

pub const SCHEMA: crate::db::Schema = crate::db::Schema {
    domain: "board",
    // 按天回顾时用
    steps: &[include_str!("schema.sql"), "CREATE INDEX activity_at ON activity (at)"],
};

const COLUMNS: &str = "id, title, description, status, priority, owner, assignee, created_at, updated_at,
   (SELECT json_group_array(upstream ORDER BY upstream) FROM upstream WHERE issue = issue.id)";

fn issue(r: &Row) -> rusqlite::Result<Result<Issue>> {
    let (id, title, description) = (IssueId(r.get(0)?), r.get(1)?, r.get(2)?);
    let (status, priority): (String, String) = (r.get(3)?, r.get(4)?);
    let (owner, assignee): (Option<String>, Option<String>) = (r.get(5)?, r.get(6)?);
    let (created_at, updated_at, upstream): (_, _, String) = (r.get(7)?, r.get(8)?, r.get(9)?);
    Ok((|| {
        let assignee = match assignee.as_deref() {
            None => None,
            Some(USER) => Some(Assignee::User),
            Some(id) => Some(Assignee::Agent(id.parse()?)),
        };
        Ok(Issue {
            id,
            title,
            description,
            status: status.parse()?,
            priority: priority.parse()?,
            owner: agents::owner(owner)?,
            assignee,
            upstream: json(&upstream)?,
            created_at,
            updated_at,
        })
    })())
}

const USER: &str = "user";

fn assignee(assignee: Option<Assignee>) -> Option<String> {
    assignee.map(|a| match a {
        Assignee::User => USER.into(),
        Assignee::Agent(id) => id.to_string(),
    })
}

pub fn all(tx: &Transaction) -> Result<BTreeMap<IssueId, Issue>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM issue"))?;
    let issues = stmt.query_map([], issue)?.map(|i| i?.map(|i| (i.id, i)));
    issues.collect()
}

/// 指派给用户的。
pub fn with_user(tx: &Transaction) -> Result<Vec<Issue>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM issue WHERE assignee = ?1"))?;
    stmt.query_map([USER], issue)?.map(|i| i?).collect()
}

pub fn find(tx: &Transaction, id: IssueId) -> Result<Option<Issue>> {
    tx.query_row(&format!("SELECT {COLUMNS} FROM issue WHERE id = ?1"), [id.0], issue).optional()?.transpose()
}

pub fn get(tx: &Transaction, id: IssueId) -> Result<Issue> {
    match find(tx, id)? {
        Some(issue) => Ok(issue),
        None => refuse!("没有 issue {id}，可能已经删除"),
    }
}

/// 新建时编号还没有，传什么都行；返回真的编号。上游另用 [`set_upstream`] 存。
pub fn insert(tx: &Transaction, issue: &Issue) -> Result<IssueId> {
    tx.execute(
        "INSERT INTO issue (title, description, status, priority, owner, assignee, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        (
            &issue.title,
            &issue.description,
            issue.status.label(),
            issue.priority.label(),
            issue.owner.map(|a| a.to_string()),
            assignee(issue.assignee),
            now(),
        ),
    )?;
    Ok(IssueId(tx.last_insert_rowid()))
}

pub fn save(tx: &Transaction, issue: &Issue) -> Result<()> {
    tx.execute(
        "UPDATE issue SET title = ?2, description = ?3, status = ?4, priority = ?5, owner = ?6, assignee = ?7 WHERE id = ?1",
        (
            issue.id.0,
            &issue.title,
            &issue.description,
            issue.status.label(),
            issue.priority.label(),
            issue.owner.map(|a| a.to_string()),
            assignee(issue.assignee),
        ),
    )?;
    set_upstream(tx, issue.id, &issue.upstream)
}

pub fn set_upstream(tx: &Transaction, id: IssueId, upstream: &[IssueId]) -> Result<()> {
    tx.execute("DELETE FROM upstream WHERE issue = ?1", [id.0])?;
    for up in upstream {
        tx.execute("INSERT INTO upstream (issue, upstream) VALUES (?1, ?2)", (id.0, up.0))?;
    }
    Ok(())
}

pub fn upstream(tx: &Transaction, id: IssueId) -> Result<Vec<(IssueId, Status)>> {
    links(tx, id, "SELECT id, status FROM upstream JOIN issue ON id = upstream WHERE issue = ?1 ORDER BY id")
}

pub fn downstream(tx: &Transaction, id: IssueId) -> Result<Vec<(IssueId, Status)>> {
    links(tx, id, "SELECT id, status FROM upstream JOIN issue ON id = issue WHERE upstream = ?1 ORDER BY id")
}

fn links(tx: &Transaction, id: IssueId, query: &str) -> Result<Vec<(IssueId, Status)>> {
    let mut stmt = tx.prepare(query)?;
    let rows = stmt.query_map([id.0], |r| Ok((IssueId(r.get(0)?), r.get::<_, String>(1)?)))?;
    rows.map(|row| row.map_err(Into::into).and_then(|(id, status)| Ok((id, status.parse()?)))).collect()
}

/// 连同时间线。它处理过的会话留着，只是不再属于哪个 issue。
pub fn remove(tx: &Transaction, id: IssueId) -> Result<()> {
    for delete in [
        "DELETE FROM upstream WHERE issue = ?1 OR upstream = ?1",
        "DELETE FROM activity WHERE issue = ?1",
        "DELETE FROM worker WHERE issue = ?1",
        "DELETE FROM issue WHERE id = ?1",
    ] {
        tx.execute(delete, [id.0])?;
    }
    Ok(())
}

/// 从旧系统搬来的，编号和时间照旧；上游和它们的先后无关。
pub fn restore(tx: &Transaction, issue: &Issue) -> Result<()> {
    tx.execute(
        "INSERT INTO issue (id, title, description, status, priority, created_at, updated_at)
         VALUES (?1, '', '', '', '', ?2, ?3)",
        (issue.id.0, issue.created_at, issue.updated_at),
    )?;
    save(tx, issue)
}

/// 新的编号从 `last` 之后起：用过又删掉的不再用。
pub fn restore_last_id(tx: &Transaction, last: i64) -> Result<()> {
    tx.execute("UPDATE sqlite_sequence SET seq = max(seq, ?1) WHERE name = 'issue'", [last])?;
    Ok(())
}

pub fn restore_event(tx: &Transaction, issue: IssueId, Event { id, at, actor, what }: &Event) -> Result<()> {
    tx.execute(
        "INSERT INTO activity (id, issue, actor, what, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        (id, issue.0, serde_json::to_string(actor)?, serde_json::to_string(what)?, at),
    )?;
    Ok(())
}

// ---- 时间线 ----

pub fn append(tx: &Transaction, id: IssueId, actor: &Actor, what: Activity) -> Result<Event> {
    let at = now();
    tx.execute(
        "INSERT INTO activity (issue, actor, what, at) VALUES (?1, ?2, ?3, ?4)",
        (id.0, serde_json::to_string(actor)?, serde_json::to_string(&what)?, at),
    )?;
    let event = tx.last_insert_rowid();
    tx.execute("UPDATE issue SET updated_at = ?2 WHERE id = ?1", (id.0, at))?;
    Ok(Event { id: event, at, actor: actor.clone(), what })
}

pub fn history(tx: &Transaction, id: IssueId) -> Result<Vec<Event>> {
    let events = events(tx, "issue = ?1", [id.0])?;
    Ok(events.into_iter().map(|(_, event)| event).collect())
}

/// 一段时间里全部 issue 的动态。
pub fn between(tx: &Transaction, span: Range<i64>) -> Result<Vec<(IssueId, Event)>> {
    events(tx, "at >= ?1 AND at < ?2", [span.start, span.end])
}

fn events(tx: &Transaction, which: &str, params: impl rusqlite::Params) -> Result<Vec<(IssueId, Event)>> {
    let mut stmt = tx.prepare(&format!("SELECT id, at, actor, what, issue FROM activity WHERE {which} ORDER BY id"))?;
    let rows = stmt.query_map(params, |r| {
        Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, IssueId(r.get(4)?)))
    })?;
    rows.map(|row| {
        let (id, at, actor, what, issue) = row?;
        Ok((issue, Event { id, at, actor: json(&actor)?, what: json(&what)? }))
    })
    .collect()
}

// ---- 处理它的会话 ----

pub struct Worker {
    pub session: SessionId,
    pub issue: IssueId,
    pub agent: AgentId,
    /// 动态投给它；换下的不再投
    pub current: bool,
    pub nudged: bool,
}

fn worker(r: &Row) -> rusqlite::Result<Result<Worker>> {
    let (session, issue, agent): (String, _, String) = (r.get(0)?, IssueId(r.get(1)?), r.get(2)?);
    let (current, nudged) = (r.get(3)?, r.get(4)?);
    Ok((|| Ok(Worker { session: session.parse()?, issue, agent: agent.parse()?, current, nudged }))())
}

/// 处理过这个 issue 的全部会话，新的在前。
pub fn workers(tx: &Transaction, id: IssueId) -> Result<Vec<Worker>> {
    let query = "SELECT session, issue, agent, current, nudged FROM worker WHERE issue = ?1 ORDER BY rowid DESC";
    tx.prepare(query)?.query_map([id.0], worker)?.map(|w| w?).collect()
}

/// 这个 agent 现在用哪个会话处理它。
pub fn current(tx: &Transaction, id: IssueId, agent: AgentId) -> Result<Option<SessionId>> {
    let query = "SELECT session FROM worker WHERE issue = ?1 AND agent = ?2 AND current";
    let found = tx.query_row(query, (id.0, agent.to_string()), |r| r.get::<_, String>(0)).optional()?;
    Ok(found.map(|session| session.parse()).transpose()?)
}

/// 这个会话正处理着哪个。
pub fn work_of(tx: &Transaction, session: SessionId) -> Result<Option<Worker>> {
    let query = "SELECT session, issue, agent, current, nudged FROM worker WHERE session = ?1 AND current";
    tx.query_row(query, [session.to_string()], worker).optional()?.transpose()
}

/// 这个会话是为哪个开的，换下来的也算。
pub fn issue_of(tx: &Transaction, session: SessionId) -> Result<Option<IssueId>> {
    let query = "SELECT issue FROM worker WHERE session = ?1";
    Ok(tx.query_row(query, [session.to_string()], |r| r.get(0)).optional()?.map(IssueId))
}

pub fn add_worker(tx: &Transaction, id: IssueId, agent: AgentId, session: SessionId) -> Result<()> {
    tx.execute(
        "INSERT INTO worker (session, issue, agent, current, nudged) VALUES (?1, ?2, ?3, TRUE, FALSE)",
        (session.to_string(), id.0, agent.to_string()),
    )?;
    Ok(())
}

pub fn restore_worker(tx: &Transaction, worker: &Worker) -> Result<()> {
    let Worker { session, issue, agent, current, nudged } = worker;
    tx.execute(
        "INSERT INTO worker (session, issue, agent, current, nudged) VALUES (?1, ?2, ?3, ?4, ?5)",
        (session.to_string(), issue.0, agent.to_string(), current, nudged),
    )?;
    Ok(())
}

pub fn retire(tx: &Transaction, session: SessionId) -> Result<()> {
    tx.execute("UPDATE worker SET current = FALSE WHERE session = ?1", [session.to_string()])?;
    Ok(())
}

pub fn forget(tx: &Transaction, session: SessionId) -> Result<()> {
    tx.execute("DELETE FROM worker WHERE session = ?1", [session.to_string()])?;
    Ok(())
}

pub fn set_nudged(tx: &Transaction, session: SessionId, nudged: bool) -> Result<()> {
    tx.execute("UPDATE worker SET nudged = ?2 WHERE session = ?1", (session.to_string(), nudged))?;
    Ok(())
}

pub fn forget_worker(tx: &Transaction, agent: AgentId) -> Result<()> {
    tx.execute("DELETE FROM worker WHERE agent = ?1", [agent.to_string()])?;
    Ok(())
}
