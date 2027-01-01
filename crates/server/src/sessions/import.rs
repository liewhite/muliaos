//! 从旧系统搬会话进来。只有 [`crate::import`] 用。
//!
//! 搬来的都歇着：工具调用只收结果，所以写不出没做完的；也不碰排队的消息和在等的事。

use anyhow::{Result, ensure};
use rusqlite::Transaction;

use super::store;
use super::{Body, SessionId, prompt, search, timeline};
use crate::agents::{self, AgentId, access::Action};
use crate::models::{ModelRef, Request};
use crate::tools::{Output, Tool};

pub use super::prompt::summary;
pub use super::store::set_thread;

pub struct Past {
    pub id: SessionId,
    pub agent: AgentId,
    pub model: Option<ModelRef>,
    /// Unix 毫秒
    pub created_at: i64,
    pub active_at: i64,
}

pub struct PastEntry {
    pub id: i64,
    pub session: SessionId,
    pub at: i64,
    pub body: Body,
    /// `body` 是回复时，里面每个工具调用的结果，顺序相同
    pub outputs: Vec<Output>,
}

pub fn session(tx: &Transaction, Past { id, agent, model, created_at, active_at }: &Past) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO session (id, agent, model, state, created_at, active_at) VALUES (?1, ?2, ?3, 'idle', ?4, ?5)",
    )?
    .execute((
        id.to_string(),
        agent.to_string(),
        model.as_ref().map(ModelRef::to_string),
        created_at,
        active_at,
    ))?;
    Ok(())
}

/// 用量另外搬，这里不记。
pub fn entry(tx: &Transaction, PastEntry { id, session, at, body, outputs }: PastEntry) -> Result<()> {
    let calls = match &body {
        Body::Reply(reply) => timeline::calls(reply).count(),
        Body::Context { .. } | Body::Mail(_) | Body::Summary { .. } | Body::Notice { .. } => 0,
    };
    ensure!(calls == outputs.len(), "entry {id} has {calls} tool calls and {} results", outputs.len());
    store::restore(tx, id, session, at, &body, outputs)?;
    search::index(tx, id, &body)
}

/// 全部会话，和各自的 agent、指定的模型。
pub fn all(tx: &Transaction) -> Result<Vec<(SessionId, AgentId, Option<ModelRef>)>> {
    let mut stmt = tx.prepare("SELECT id, agent, model FROM session ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.map(|row| {
        let (id, agent, model): (String, String, Option<String>) = row?;
        Ok((id.parse()?, agent.parse()?, model.map(|m| m.parse().map_err(anyhow::Error::msg)).transpose()?))
    })
    .collect()
}

/// 读出整个会话，写好接着做时会发给模型的请求（不带图片），不发。
pub fn rehearse(tx: &Transaction, id: SessionId, tools: &[Tool]) -> Result<Request> {
    store::snapshot(tx, id, 0)?;
    let agent = agents::get(tx, store::agent(tx, id)?)?;
    let may = agents::permissions(tx, agent.id)?;
    let tools = tools.iter().filter(|t| may.may(Action::Use, &t.item()));
    Ok(prompt::request(id, prompt::system(tx, &agent)?, tools, &store::visible(tx, id)?, &Default::default()))
}
