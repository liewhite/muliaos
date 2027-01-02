//! 会话领域的表，只有本领域读写。

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Transaction};
use serde::Deserialize;

use super::{
    Asked, Body, End, Entry, Line, Mail, Origin, Progress, Reply, SessionId, Snapshot, Source, State, search, waits,
};
use crate::agents::AgentId;
use crate::db::{json, now};
use crate::mcp::Offer;
use crate::models::{ModelRef, Usage};
use crate::tools::Output;
use crate::usage;

pub const SCHEMA: crate::db::Schema = crate::db::Schema {
    domain: "sessions",
    steps: &[
        include_str!("schema.sql"),
        include_str!("2-waits.sql"),
        include_str!("search.sql"),
        include_str!("past_usage.sql"),
        include_str!("mcp.sql"),
        include_str!("origin.sql"),
        include_str!("ending.sql"),
    ],
};

/// 存着的状态。看起来怎样见 [`state`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    Idle,
    /// 一次运行开始了、还没结束
    Running,
    Failed(String),
}

pub fn create(tx: &Transaction, id: SessionId, agent: AgentId, model: Option<&ModelRef>) -> Result<()> {
    tx.execute(
        "INSERT INTO session (id, agent, model, state, created_at, active_at) VALUES (?1, ?2, ?3, 'idle', ?4, ?4)",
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
        "SELECT id FROM session WHERE stopping OR state = 'running'
           OR (state = 'idle' AND (compact OR EXISTS (SELECT 1 FROM mail WHERE session_id = session.id)))",
    )?;
    stmt.query_map([], |r| r.get::<_, String>(0))?.map(|id| Ok(id?.parse()?)).collect()
}

pub fn set_state(tx: &Transaction, id: SessionId, state: &Stored) -> Result<()> {
    let (state, error) = match state {
        Stored::Idle => ("idle", None),
        Stored::Running => ("running", None),
        Stored::Failed(error) => ("failed", Some(error)),
    };
    let n = tx.execute("UPDATE session SET state = ?2, error = ?3 WHERE id = ?1", (id.to_string(), state, error))?;
    ensure!(n == 1, "no session {id}");
    Ok(())
}

fn head(tx: &Transaction, id: SessionId) -> Result<(AgentId, Option<ModelRef>, Stored)> {
    type Row = (String, Option<String>, String, Option<String>);
    let (agent, model, state, error): Row = tx
        .query_row("SELECT agent, model, state, error FROM session WHERE id = ?1", [id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .with_context(|| format!("session {id}"))?;
    let state = match (state.as_str(), error) {
        ("idle", None) => Stored::Idle,
        ("running", None) => Stored::Running,
        ("failed", Some(error)) => Stored::Failed(error),
        (other, error) => anyhow::bail!("session {id} is in an impossible state: {other} {error:?}"),
    };
    let model = model.map(|m| m.parse().map_err(anyhow::Error::msg)).transpose()?;
    Ok((agent.parse()?, model, state))
}

pub fn agent(tx: &Transaction, id: SessionId) -> Result<AgentId> {
    Ok(head(tx, id)?.0)
}

pub fn model(tx: &Transaction, id: SessionId) -> Result<Option<ModelRef>> {
    Ok(head(tx, id)?.1)
}

/// 开始一次运行。
pub fn begin(tx: &Transaction, id: SessionId, system: &str, mcp_tools: &[Offer]) -> Result<()> {
    let offers = serde_json::to_string(mcp_tools)?;
    tx.execute("UPDATE session SET system = ?2, mcp_tools = ?3 WHERE id = ?1", (id.to_string(), system, offers))?;
    set_state(tx, id, &Stored::Running)
}

/// 它现在怎么样。
pub fn state(tx: &Transaction, id: SessionId) -> Result<State> {
    let Situation { state, asking, queued, compact, .. } = situation(tx, id)?;
    Ok(match state {
        Stored::Running if asking => State::Waiting,
        Stored::Running => State::Running,
        Stored::Idle if queued || compact => State::Running,
        Stored::Idle if !waits::of(tx, id)?.is_empty() => State::Waiting,
        Stored::Idle => State::Idle,
        // 还有消息在排队：这一次连开始都没开始成（如记忆读不出来），没有人在做。别的时候来了新消息，失败就翻篇了
        Stored::Failed(error) => State::Failed(error),
    })
}

// ---- 委派开出的会话 ----

pub fn set_thread(tx: &Transaction, id: SessionId, parent: SessionId, name: &str) -> Result<()> {
    let set = "UPDATE session SET parent = ?2, thread = ?3 WHERE id = ?1";
    tx.execute(set, (id.to_string(), parent.to_string(), name))?;
    Ok(())
}

pub fn thread(tx: &Transaction, parent: SessionId, agent: AgentId, name: &str) -> Result<Option<SessionId>> {
    let find = "SELECT id FROM session WHERE parent = ?1 AND agent = ?2 AND thread = ?3";
    let args = (parent.to_string(), agent.to_string(), name);
    tx.query_row(find, args, |r| r.get::<_, String>(0)).optional()?.map(|id| Ok(id.parse()?)).transpose()
}

pub fn parent(tx: &Transaction, id: SessionId) -> Result<Option<SessionId>> {
    let found: Option<String> =
        tx.query_row("SELECT parent FROM session WHERE id = ?1", [id.to_string()], |r| r.get(0))?;
    Ok(found.map(|id| id.parse()).transpose()?)
}

/// 编号和名字，先开的在前。
pub fn threads(tx: &Transaction, parent: SessionId) -> Result<Vec<(SessionId, String)>> {
    let mut stmt = tx.prepare("SELECT id, thread FROM session WHERE parent = ?1 ORDER BY created_at, id")?;
    let rows = stmt.query_map([parent.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
    rows.map(|row| row.map_err(Into::into).and_then(|(id, name)| Ok((id.parse()?, name)))).collect()
}

/// 它最近说完的一条回复里的文字。
pub fn last_answer(tx: &Transaction, id: SessionId) -> Result<Option<String>> {
    let last = "SELECT body FROM entry WHERE session_id = ?1 AND body ->> '$.kind' = 'reply' ORDER BY id DESC LIMIT 1";
    let body: Option<String> = tx.query_row(last, [id.to_string()], |r| r.get(0)).optional()?;
    Ok(match body.map(|b| json(&b)).transpose()? {
        Some(Body::Reply(Reply { turn, .. })) => Some(super::said(&turn.parts)),
        Some(Body::Context { .. } | Body::Mail(_) | Body::Summary { .. } | Body::Notice { .. }) | None => None,
    })
}

// ---- 记号 ----

/// 有没有用户在等它做完。
pub fn is_awaited(tx: &Transaction, id: SessionId) -> Result<bool> {
    Ok(tx.query_row("SELECT awaited FROM session WHERE id = ?1", [id.to_string()], |r| r.get(0))?)
}

pub fn set_awaited(tx: &Transaction, id: SessionId, awaited: bool) -> Result<()> {
    tx.execute("UPDATE session SET awaited = ?2 WHERE id = ?1", (id.to_string(), awaited))?;
    Ok(())
}

/// 用户要不要它压缩。
pub fn set_compact(tx: &Transaction, id: SessionId, compact: bool) -> Result<()> {
    tx.execute("UPDATE session SET compact = ?2 WHERE id = ?1", (id.to_string(), compact))?;
    Ok(())
}

/// 要不要它停下。
pub fn set_stopping(tx: &Transaction, id: SessionId, stopping: bool) -> Result<()> {
    tx.execute("UPDATE session SET stopping = ?2 WHERE id = ?1", (id.to_string(), stopping))?;
    Ok(())
}

// ---- 在等答复的调用 ----

/// `id`：只看这个会话的。早问的在前。
pub fn asks(tx: &Transaction, id: Option<SessionId>) -> Result<Vec<Asked>> {
    let mut stmt = tx.prepare(
        "SELECT entry.session_id, entry_id, position, progress, entry.created_at, agent
         FROM tool_call CROSS JOIN entry ON entry.id = entry_id JOIN session ON session.id = entry.session_id
         WHERE open = 2 AND (?1 IS NULL OR entry.session_id = ?1) ORDER BY entry_id, position",
    )?;
    let rows = stmt.query_map([id.map(|id| id.to_string())], |r| {
        Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?, r.get(4)?, r.get::<_, String>(5)?))
    })?;
    rows.map(|row| {
        let (session, entry, position, progress, at, agent) = row?;
        match json(&progress)? {
            Progress::Asking { ask } => {
                Ok(Asked { session: session.parse()?, agent: agent.parse()?, entry, position, ask, at })
            }
            Progress::Waiting | Progress::Answered { .. } | Progress::Acting { .. } | Progress::Done { .. } => {
                anyhow::bail!("tool call {position} of entry {entry} is not asking")
            }
        }
    })
    .collect()
}

/// 第一条消息：进了时间线的（条目里多一个 kind，读成 [`Mail`] 时不管它），还没有就是排着队的。
const FIRST_MAIL: &str = "coalesce(
   (SELECT body FROM entry WHERE session_id = session.id AND body ->> '$.kind' = 'mail' ORDER BY id LIMIT 1),
   (SELECT mail FROM mail WHERE session_id = session.id ORDER BY id LIMIT 1))";

/// 最近有动静的在前；委派开出的在发起它的会话里看，不在这里。
pub fn recent(tx: &Transaction, limit: usize) -> Result<Vec<Line>> {
    let which = "WHERE id IN (SELECT id FROM session WHERE parent IS NULL ORDER BY active_at DESC, id LIMIT ?1)
                 ORDER BY active_at DESC, id";
    lines(tx, which, [limit])
}

pub fn line(tx: &Transaction, id: SessionId) -> Result<Line> {
    lines(tx, "WHERE id = ?1", [id.to_string()])?.pop().with_context(|| format!("session {id}"))
}

fn lines(tx: &Transaction, which: &str, params: impl rusqlite::Params) -> Result<Vec<Line>> {
    let mut stmt = tx.prepare(&format!("SELECT id, {FIRST_MAIL}, active_at, model FROM session {which}"))?;
    let rows = stmt.query_map(params, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get(2)?, r.get::<_, Option<String>>(3)?))
    })?;
    rows.map(|row| {
        let (id, first, at, model) = row?;
        let id = id.parse()?;
        let model = model.map(|m| m.parse().map_err(anyhow::Error::msg)).transpose()?;
        let (first, from) = first_of(first.as_deref());
        Ok(Line { id, agent: agent(tx, id)?, state: state(tx, id)?, first, from, model, at })
    })
    .collect()
}

/// 它收到的第一条消息；还没有就是空的。
pub fn first_mail(tx: &Transaction, id: SessionId) -> Result<String> {
    let first = format!("SELECT {FIRST_MAIL} FROM session WHERE id = ?1");
    let first: Option<String> = tx.query_row(&first, [id.to_string()], |r| r.get(0))?;
    Ok(first_of(first.as_deref()).0)
}

/// 第一条消息的文字和来源。读不懂的消息（坏了的行）也要能列出、能记下失败，所以各自读不出就空着。
fn first_of(mail: Option<&str>) -> (String, Option<Origin>) {
    #[derive(Default, Deserialize)]
    struct Head {
        #[serde(default, deserialize_with = "lenient")]
        source: Option<Source>,
        #[serde(default, deserialize_with = "lenient")]
        text: String,
    }
    let Head { source, text } = mail.and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
    let from = match source {
        Some(Source::Other { origin, .. }) => Some(origin),
        Some(Source::User) | None => None,
    };
    (text, from)
}

fn lenient<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(serde_json::Value::deserialize(d).ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

/// 还有事要做、在等什么，或者有命令没收尾。失败了的也可能有。
const BUSY: &str = "(stopping OR state = 'running'
   OR (state = 'idle' AND (compact OR EXISTS (SELECT 1 FROM mail WHERE session_id = session.id)))
   OR EXISTS (SELECT 1 FROM wait WHERE session_id = session.id)
   OR EXISTS (SELECT 1 FROM tool_call CROSS JOIN entry ON entry.id = entry_id WHERE session_id = session.id AND open))";

pub fn is_busy(tx: &Transaction, id: SessionId) -> Result<bool> {
    let busy = format!("SELECT EXISTS (SELECT 1 FROM session WHERE id = ?1 AND {BUSY})");
    Ok(tx.query_row(&busy, [id.to_string()], |r| r.get(0))?)
}

/// 它的哪个会话 [`is_busy`]。
pub fn any_busy(tx: &Transaction, agent: AgentId) -> Result<bool> {
    let busy = format!("SELECT EXISTS (SELECT 1 FROM session WHERE agent = ?1 AND {BUSY})");
    Ok(tx.query_row(&busy, [agent.to_string()], |r| r.get(0))?)
}

/// 它的全部会话；它委派别人开出的留着，成为独立的会话。
pub fn of_agent(tx: &Transaction, agent: AgentId) -> Result<Vec<SessionId>> {
    let mut stmt = tx.prepare("SELECT id FROM session WHERE agent = ?1")?;
    stmt.query_map([agent.to_string()], |r| r.get::<_, String>(0))?.map(|id| Ok(id?.parse()?)).collect()
}

pub fn remove(tx: &Transaction, id: SessionId) -> Result<()> {
    for delete in [
        "DELETE FROM entry_text WHERE rowid IN (SELECT id FROM entry WHERE session_id = ?1)",
        "DELETE FROM tool_call WHERE entry_id IN (SELECT id FROM entry WHERE session_id = ?1)",
        "DELETE FROM entry WHERE session_id = ?1",
        "DELETE FROM mail WHERE session_id = ?1",
        "DELETE FROM wait WHERE session_id = ?1",
        "UPDATE session SET parent = NULL, thread = NULL WHERE parent = ?1",
        "DELETE FROM session WHERE id = ?1",
    ] {
        tx.execute(delete, [id.to_string()])?;
    }
    Ok(())
}

/// 决定下一步要看的。
pub struct Situation {
    pub state: Stored,
    /// 有轮到平台做的工具调用
    pub open_calls: bool,
    /// 有工具调用在等别人答复
    pub asking: bool,
    pub queued: bool,
    /// 用户要求压缩
    pub compact: bool,
    pub stopping: bool,
}

pub fn situation(tx: &Transaction, id: SessionId) -> Result<Situation> {
    let (_, _, state) = head(tx, id)?;
    // 没做完的调用只会有几个，从它们找起：CROSS JOIN 就是让 SQLite 照写的先后查，不从会话的全部条目找起
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM tool_call CROSS JOIN entry ON entry.id = entry_id WHERE open AND open = 1 AND session_id = ?1),
                EXISTS (SELECT 1 FROM tool_call CROSS JOIN entry ON entry.id = entry_id WHERE open = 2 AND session_id = ?1),
                EXISTS (SELECT 1 FROM mail WHERE session_id = ?1),
                compact, stopping
         FROM session WHERE id = ?1",
        [id.to_string()],
        |r| {
            Ok(Situation {
                state,
                open_calls: r.get(0)?,
                asking: r.get(1)?,
                queued: r.get(2)?,
                compact: r.get(3)?,
                stopping: r.get(4)?,
            })
        },
    )?)
}

// ---- 消息 ----

/// 排上一条消息。之前失败了的就此翻篇：马上会开始新的一次运行。
pub fn enqueue(tx: &Transaction, id: SessionId, mail: &Mail) -> Result<()> {
    if let (.., Stored::Failed(_)) = head(tx, id)? {
        set_state(tx, id, &Stored::Idle)?;
    }
    tx.execute(
        "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, ?2, ?3)",
        (id.to_string(), serde_json::to_string(mail)?, now()),
    )?;
    touch(tx, id)
}

/// 有没有这个来源的消息还在排队。
pub fn has_queued(tx: &Transaction, id: SessionId, label: &str) -> Result<bool> {
    Ok(queued(tx, id)?.iter().any(|m| matches!(&m.source, Source::Other { label: l, .. } if l == label)))
}

fn queued(tx: &Transaction, id: SessionId) -> Result<Vec<Mail>> {
    let mut stmt = tx.prepare("SELECT mail FROM mail WHERE session_id = ?1 ORDER BY id")?;
    stmt.query_map([id.to_string()], |r| r.get::<_, String>(0))?.map(|mail| json(&mail?)).collect()
}

/// 把排着队的消息移进时间线。
pub fn take_mail(tx: &Transaction, id: SessionId) -> Result<()> {
    for mail in queued(tx, id)? {
        if mail.source == Source::User {
            set_awaited(tx, id, true)?;
        }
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
            (entry, position, serde_json::to_string(progress)?, progress.open()),
        )?;
    }
    touch(tx, id)
}

/// 从旧系统搬来的一条，编号和时间照旧；里面的工具调用都做完了。
pub fn restore(
    tx: &Transaction,
    entry: i64,
    session: SessionId,
    at: i64,
    body: &Body,
    outputs: Vec<Output>,
) -> Result<()> {
    tx.prepare_cached("INSERT INTO entry (id, session_id, body, summary, created_at) VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute((
            entry,
            session.to_string(),
            serde_json::to_string(body)?,
            matches!(body, Body::Summary { .. }),
            at,
        ))?;
    for (position, output) in outputs.into_iter().enumerate() {
        let done = Progress::Done { output };
        tx.prepare_cached("INSERT INTO tool_call (entry_id, position, progress, open) VALUES (?1, ?2, ?3, ?4)")?
            .execute((entry, position, serde_json::to_string(&done)?, done.open()))?;
    }
    Ok(())
}

/// 最近一次有动静，Unix 毫秒。
pub fn active_at(tx: &Transaction, id: SessionId) -> Result<i64> {
    Ok(tx.query_row("SELECT active_at FROM session WHERE id = ?1", [id.to_string()], |r| r.get(0))?)
}

/// 它有了动静。
fn touch(tx: &Transaction, id: SessionId) -> Result<()> {
    tx.execute("UPDATE session SET active_at = ?2 WHERE id = ?1", (id.to_string(), now()))?;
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
        (entry, position, serde_json::to_string(progress)?, progress.open()),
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
    let (agent, model, _) = head(tx, id)?;
    let last = "SELECT coalesce(max(id), 0) FROM entry WHERE session_id = ?1";
    let last = tx.query_row(last, [id.to_string()], |r| r.get(0))?;
    Ok(Snapshot {
        agent,
        model,
        state: state(tx, id)?,
        entries: entries(tx, id, from)?,
        queued: queued(tx, id)?,
        last,
        waits: waits::of(tx, id)?,
        threads: waits::threads(tx, id)?,
        parent: parent(tx, id)?,
        context: context(tx, id)?,
        used: usage::of_session(tx, id)?,
    })
}

/// 模型现在看到的上下文多大，量法同 [`super::timeline::should_compact`]：压缩点之后最后一次回复的输入加输出。
/// 压缩后还没回复过是 None。
fn context(tx: &Transaction, id: SessionId) -> Result<Option<u64>> {
    let last = "SELECT (body ->> '$.end.usage.input') + (body ->> '$.end.usage.output') FROM entry
                WHERE session_id = ?1 AND id >= ?2 AND body ->> '$.kind' = 'reply' AND body ->> '$.end.kind' = 'model'
                ORDER BY id DESC LIMIT 1";
    Ok(tx.query_row(last, (id.to_string(), visible_from(tx, id)?), |r| r.get(0)).optional()?)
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
    /// 这次运行的 MCP 工具
    pub mcp_tools: Vec<Offer>,
    /// 模型看得到的时间线
    pub visible: Vec<Entry>,
    /// 用户要求压缩
    pub compact: bool,
}

pub fn work(tx: &Transaction, id: SessionId) -> Result<Work> {
    let (agent, model, _) = head(tx, id)?;
    let query = "SELECT system, mcp_tools FROM session WHERE id = ?1";
    let (system, offers): (Option<String>, String) =
        tx.query_row(query, [id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let system = system.with_context(|| format!("session {id} has never run"))?;
    let (visible, compact) = (visible(tx, id)?, situation(tx, id)?.compact);
    Ok(Work { agent, model, system, mcp_tools: json(&offers)?, visible, compact })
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
    use crate::tools::{Answer, Ending};

    #[tokio::test]
    async fn the_size_counts_the_context_since_the_last_summary_and_all_usage() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::migrate(&dir.path().join("t.db"), &[usage::SCHEMA, SCHEMA]).unwrap();
        let (agent, id) = (AgentId::new(), SessionId(uuid::Uuid::new_v4()));
        let model: ModelRef = "a:b".parse().unwrap();
        let used = |input| Usage { input, output: 5, cache_read: input / 2, cache_write: 0 };
        let reply = |input| {
            Body::Reply(Reply {
                turn: Turn { parts: vec![], sealed: None },
                model: model.clone(),
                end: End::Model { stop: Stop::Finished, usage: used(input) },
            })
        };
        let summary = Body::Summary { text: "s".into(), model: model.clone(), usage: used(30) };
        let steps = [vec![reply(100)], vec![reply(200), summary], vec![reply(40), Body::Notice { text: "n".into() }]];
        let sizes = db
            .write(move |tx| {
                create(tx, id, agent, None)?;
                let mut sizes = vec![(context(tx, id)?, usage::of_session(tx, id)?.input)];
                for bodies in steps {
                    for body in bodies {
                        if let Body::Reply(Reply { end: End::Model { usage: u, .. }, .. })
                        | Body::Summary { usage: u, .. } = &body
                        {
                            usage::record(tx, agent, id, &model, u)?;
                        }
                        let summary = matches!(body, Body::Summary { .. });
                        let row = (id.to_string(), serde_json::to_string(&body)?, summary);
                        tx.execute(
                            "INSERT INTO entry (session_id, body, summary, created_at) VALUES (?1, ?2, ?3, 7)",
                            row,
                        )?;
                    }
                    sizes.push((context(tx, id)?, usage::of_session(tx, id)?.input));
                }
                Ok(sizes)
            })
            .await
            .unwrap();
        assert_eq!(sizes, [(None, 0), (Some(105), 100), (None, 330), (Some(45), 370)]);
    }

    #[tokio::test]
    async fn an_unknown_source_stops_the_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let steps = before(include_str!("origin.sql"));
        let old =
            Db::migrate(&path, &[usage::SCHEMA, Schema { domain: "sessions", steps: &SCHEMA.steps[..steps] }]).unwrap();
        let (agent, id) = (AgentId::new(), SessionId(uuid::Uuid::new_v4()));
        old.write(move |tx| {
            create(tx, id, agent, None)?;
            let mail = serde_json::json!({ "source": { "kind": "other", "label": "不认识" }, "text": "q" });
            tx.execute(
                "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, ?2, 7)",
                (id.to_string(), mail.to_string()),
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(old);
        assert!(Db::migrate(&path, &[usage::SCHEMA, SCHEMA]).is_err());
    }

    #[tokio::test]
    async fn old_mails_learn_where_they_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let steps = before(include_str!("origin.sql"));
        let old =
            Db::migrate(&path, &[usage::SCHEMA, Schema { domain: "sessions", steps: &SCHEMA.steps[..steps] }]).unwrap();
        let labels = [
            ("触发器 daily", Origin::Trigger),
            ("issue 12", Origin::Issue),
            ("issue #7", Origin::Issue),
            ("agent bob", Origin::Agent),
            ("后台任务 3", Origin::Job),
            ("后台任务", Origin::Job),
            ("委派给 bob 的 thread「x」", Origin::Thread),
            ("你委派的 thread", Origin::Thread),
            ("你约的唤醒", Origin::Wake),
            ("定时检查（委派给 bob 的 thread「x」）", Origin::Check),
            ("定时检查", Origin::Check),
            ("命令行", Origin::Cli),
        ];
        let (agent, id) = (AgentId::new(), SessionId(uuid::Uuid::new_v4()));
        old.write(move |tx| {
            create(tx, id, agent, None)?;
            for (label, _) in labels {
                let body =
                    serde_json::json!({ "kind": "mail", "source": { "kind": "other", "label": label }, "text": "t" });
                let row = (id.to_string(), body.to_string());
                tx.execute("INSERT INTO entry (session_id, body, summary, created_at) VALUES (?1, ?2, FALSE, 7)", row)?;
            }
            let mail = serde_json::json!({ "source": { "kind": "other", "label": "issue 3" }, "text": "q" });
            tx.execute(
                "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, ?2, 7)",
                (id.to_string(), mail.to_string()),
            )?;
            let user = serde_json::json!({ "source": { "kind": "user" }, "text": "u" });
            tx.execute(
                "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, ?2, 7)",
                (id.to_string(), user.to_string()),
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(old);
        let new = Db::migrate(&path, &[usage::SCHEMA, SCHEMA]).unwrap();
        let (entries, queued) = new.read(move |tx| Ok((entries(tx, id, 0)?, queued(tx, id)?))).await.unwrap();
        let origin = |source: &Source| match source {
            Source::Other { origin, .. } => Some(*origin),
            Source::User => None,
        };
        let seen: Vec<_> = entries
            .iter()
            .map(|e| match &e.body {
                Body::Mail(mail) => origin(&mail.source),
                Body::Context { .. } | Body::Reply(_) | Body::Summary { .. } | Body::Notice { .. } => None,
            })
            .collect();
        assert_eq!(seen, labels.map(|(_, o)| Some(o)));
        assert_eq!(queued.iter().map(|m| origin(&m.source)).collect::<Vec<_>>(), [Some(Origin::Issue), None]);
    }

    /// 这一步之前有几步。
    fn before(step: &str) -> usize {
        SCHEMA.steps.iter().position(|s| *s == step).unwrap()
    }

    #[tokio::test]
    async fn old_calls_learn_how_they_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let steps = before(include_str!("ending.sql"));
        let old =
            Db::migrate(&path, &[usage::SCHEMA, Schema { domain: "sessions", steps: &SCHEMA.steps[..steps] }]).unwrap();
        let said = [
            ("exit_code: 0", false, Ending::Done),
            ("killed: canceled\nx", false, Ending::Interrupted),
            ("没有这个文件", true, Ending::Refused),
            ("[没有执行：这次运行被停止了。]", true, Ending::Interrupted),
            ("[不知道做成了没有：平台中途重启过。]", true, Ending::Interrupted),
            ("[没有执行：这条回复没有写完就断了，参数可能不完整。]", true, Ending::Interrupted),
            ("跑脚本：用户没有同意，没有做：别", true, Ending::Declined),
        ];
        let (agent, id) = (AgentId::new(), SessionId(uuid::Uuid::new_v4()));
        old.write(move |tx| {
            create(tx, id, agent, None)?;
            let reply = serde_json::json!({ "kind": "notice", "text": "n" });
            tx.execute(
                "INSERT INTO entry (session_id, body, summary, created_at) VALUES (?1, ?2, FALSE, 7)",
                (id.to_string(), reply.to_string()),
            )?;
            let entry = tx.last_insert_rowid();
            for (position, (text, is_error, _)) in said.iter().enumerate() {
                let done = serde_json::json!({ "kind": "done", "output": { "text": text, "is_error": is_error } });
                tx.execute(
                    "INSERT INTO tool_call (entry_id, position, progress, open) VALUES (?1, ?2, ?3, 0)",
                    (entry, position, done.to_string()),
                )?;
            }
            let output = serde_json::json!({ "text": "它被停止了，没有做完。", "is_error": true });
            let answered = serde_json::json!({ "kind": "answered", "answer": { "kind": "thread", "output": output } });
            tx.execute(
                "INSERT INTO tool_call (entry_id, position, progress, open) VALUES (?1, ?2, ?3, 1)",
                (entry, said.len(), answered.to_string()),
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(old);
        let new = Db::migrate(&path, &[usage::SCHEMA, SCHEMA]).unwrap();
        let calls = new.read(move |tx| Ok(entries(tx, id, 0)?.remove(0).calls)).await.unwrap();
        let endings: Vec<_> = calls
            .iter()
            .map(|p| match p {
                Progress::Done { output } => output.ending,
                Progress::Answered { answer: Answer::Thread { output } } => output.ending,
                other @ (Progress::Waiting
                | Progress::Asking { .. }
                | Progress::Answered { .. }
                | Progress::Acting { .. }) => panic!("{other:?}"),
            })
            .collect();
        let expected: Vec<_> = said.iter().map(|(.., e)| *e).chain([Ending::Interrupted]).collect();
        assert_eq!(endings, expected);
    }

    #[tokio::test]
    async fn an_old_database_keeps_its_usage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let old = Db::migrate(&path, &[Schema { domain: "sessions", steps: &SCHEMA.steps[..3] }]).unwrap();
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

    #[tokio::test]
    async fn a_line_says_where_the_first_mail_came_from_and_the_chosen_model() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::migrate(&dir.path().join("t.db"), &[usage::SCHEMA, SCHEMA]).unwrap();
        let agent = AgentId::new();
        let new = || SessionId(uuid::Uuid::new_v4());
        let (mine, theirs, empty, queued) = (new(), new(), new(), new());
        let model: ModelRef = "a:b".parse().unwrap();
        let lines = db
            .write(move |tx| {
                create(tx, mine, agent, Some(&model))?;
                create(tx, theirs, agent, None)?;
                create(tx, empty, agent, None)?;
                create(tx, queued, agent, None)?;
                // 还在排队、没进时间线的
                let mail = serde_json::to_string(&Mail::other(Origin::Agent, "agent x", "queued"))?;
                tx.execute(
                    "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, ?2, 7)",
                    (queued.to_string(), mail),
                )?;
                let mails = [
                    (mine, Mail::user("hi")),
                    (theirs, Mail::other(Origin::Trigger, "触发器 daily", "go")),
                    (theirs, Mail::user("later")),
                ];
                for (id, mail) in mails {
                    let row = (id.to_string(), serde_json::to_string(&Body::Mail(mail))?);
                    tx.execute(
                        "INSERT INTO entry (session_id, body, summary, created_at) VALUES (?1, ?2, FALSE, 7)",
                        row,
                    )?;
                }
                Ok([line(tx, mine)?, line(tx, theirs)?, line(tx, empty)?, line(tx, queued)?])
            })
            .await
            .unwrap();
        let seen = lines.map(|l| (l.first, l.from, l.model.map(|m| m.to_string())));
        assert_eq!(
            seen,
            [
                ("hi".into(), None, Some("a:b".into())),
                ("go".into(), Some(Origin::Trigger), None),
                (String::new(), None, None),
                ("queued".into(), Some(Origin::Agent), None)
            ]
        );
    }
}
