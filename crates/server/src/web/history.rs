//! 工作历史、用量和会话搜索的接口。

use axum::extract::{Query, State};
use axum::{Json, Router, routing::get};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::view::{self, Line, Who};
use super::{ApiError, Web, agent_id, line};
use crate::agents;
use crate::calendar::day;
use crate::history::{self, Importance};
use crate::models;
use crate::sessions::Found;
use crate::usage;

#[derive(Debug, Serialize, TS)]
pub struct Histories {
    /// 有关键字按相关度，没有就按日期从新到旧
    pub entries: Vec<HistoryEntry>,
    /// 还有没列出来的
    pub more: bool,
    /// 记过历史的全部 agent，包括已经删除的
    pub agents: Vec<Who>,
}

#[derive(Debug, Serialize, TS)]
pub struct HistoryEntry {
    #[ts(type = "number")]
    pub id: i64,
    pub agent: Who,
    /// YYYY-MM-DD
    pub day: String,
    pub title: String,
    pub summary: String,
    pub refs: Vec<String>,
    pub importance: Importance,
}

/// 最近这些天的用量。
#[derive(Debug, Serialize, TS)]
pub struct UsageReport {
    /// 每一天，从早到晚，没用过的也在；按服务端的时区
    pub days: Vec<UsageDay>,
}

#[derive(Debug, Serialize, TS)]
pub struct UsageDay {
    /// YYYY-MM-DD
    pub day: String,
    pub totals: Vec<UsageTotal>,
}

/// 一个 agent 用一个模型的合计。`input` 含缓存读写的部分。
#[derive(Debug, Serialize, TS)]
pub struct UsageTotal {
    pub agent: Who,
    pub model: String,
    #[ts(type = "number")]
    pub requests: u64,
    #[ts(type = "number")]
    pub input: u64,
    #[ts(type = "number")]
    pub output: u64,
    #[ts(type = "number")]
    pub cache_read: u64,
    #[ts(type = "number")]
    pub cache_write: u64,
}

#[derive(Debug, Serialize, TS)]
pub struct FoundSessions {
    /// 最近提到的在前
    pub sessions: Vec<FoundSession>,
    /// 还有没列出来的
    pub more: bool,
}

#[derive(Debug, Serialize, TS)]
pub struct FoundSession {
    pub line: Line,
    /// 最近一次提到的地方
    pub excerpt: String,
}

pub fn routes() -> Router<Web> {
    Router::new().route("/history", get(list)).route("/usage", get(used)).route("/sessions", get(search))
}

#[derive(Deserialize)]
struct Wanted {
    q: Option<String>,
    agent: Option<String>,
    since: Option<String>,
    until: Option<String>,
    importance: Option<Importance>,
    limit: Option<usize>,
}

/// 一次最多列多少条历史。
const ENTRIES: usize = 1000;

async fn list(State(web): State<Web>, Query(wanted): Query<Wanted>) -> Result<Json<Histories>, ApiError> {
    let Wanted { q, agent, since, until, importance, limit } = wanted;
    let limit = limit.unwrap_or(50).clamp(1, ENTRIES);
    let query = history::Query {
        text: q,
        agent: agent.map(|id| agent_id(&id)).transpose()?,
        since: since.map(|d| day("since", &d)).transpose()?,
        until: until.map(|d| day("until", &d)).transpose()?,
        importance: importance.unwrap_or_default(),
        // 多要一条，看还有没有
        limit: limit + 1,
    };
    let history = web.0.history.clone();
    let list = move |tx: &Transaction| {
        let names = agents::names(tx)?;
        let who = |id| view::who(id, names.get(&id).cloned().unwrap_or_default());
        let mut found = history.search(tx, &query)?;
        let more = found.len() > limit;
        found.truncate(limit);
        let entry = |history::Entry { id, agent, new, .. }| {
            let history::New { day, title, summary, refs, importance } = new;
            HistoryEntry { id, agent: who(agent), day: day.to_string(), title, summary, refs, importance }
        };
        let mut agents: Vec<_> = history.agents(tx)?.into_iter().map(who).collect();
        agents.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Histories { entries: found.into_iter().map(entry).collect(), more, agents })
    };
    Ok(Json(web.0.db.read(list).await?))
}

#[derive(Deserialize)]
struct Period {
    days: u16,
}

/// 最多回看多少天。
const DAYS: u16 = 366;

async fn used(State(web): State<Web>, Query(Period { days }): Query<Period>) -> Result<Json<UsageReport>, ApiError> {
    let calendar = web.0.history.calendar.clone();
    let report = move |tx: &Transaction| {
        let names = agents::names(tx)?;
        let total = |usage::Total { agent, model, requests, used }| {
            let models::Usage { input, output, cache_read, cache_write } = used;
            let agent = view::who(agent, names.get(&agent).cloned().unwrap_or_default());
            UsageTotal { agent, model, requests, input, output, cache_read, cache_write }
        };
        let day = |day| {
            let totals = usage::totals(tx, calendar.span(day)?)?.into_iter().map(total).collect();
            Ok(UsageDay { day: day.to_string(), totals })
        };
        let days = calendar.last(days.clamp(1, DAYS))?.into_iter().map(day).collect::<anyhow::Result<_>>()?;
        Ok(UsageReport { days })
    };
    Ok(Json(web.0.db.read(report).await?))
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

/// 一次最多列出多少个会话。
const FOUND: usize = 50;

async fn search(State(web): State<Web>, Query(Search { q }): Query<Search>) -> Result<Json<FoundSessions>, ApiError> {
    let mut found = web.0.sessions.search(q, FOUND + 1).await?;
    let more = found.len() > FOUND;
    found.truncate(FOUND);
    let all = web.0.db.read(agents::all).await?;
    let found = found.into_iter().map(|Found { line: l, excerpt }| FoundSession { line: line(&all, l), excerpt });
    Ok(Json(FoundSessions { sessions: found.collect(), more }))
}
