//! 按关键字找会话：搜用户发的消息、回复的正文和工具调用的参数，不搜工具结果。

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::Transaction;
use serde_json::Value;

use super::{Body, Line, Mail, SessionId, Sessions, Source, store};
use crate::db::json;
use crate::models::{Part, ToolCall};
use crate::search::{excerpt, indexed, query};
use crate::tools::shown_args;

/// 找到的一个会话。
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub line: Line,
    /// 最近一次提到的地方
    pub excerpt: String,
}

/// 补索引时一个事务里做多少条。
const BATCH: usize = 2000;

impl Sessions {
    /// 最近提到的在前，最多 `limit` 个。几个关键字要出现在同一条里；没有能查的字就什么都找不到。
    pub async fn search(&self, text: String, limit: usize) -> Result<Vec<Found>> {
        self.0.db.read(move |tx| search(tx, &text, limit)).await
    }

    /// 有索引之前存下的条目，补进索引。平时看一眼就完。
    pub(super) async fn index_old_entries(&self) -> Result<()> {
        while self.0.db.read(|tx| Ok(!unindexed(tx, 1)?.is_empty())).await? {
            let batch = |tx: &Transaction| {
                let old = unindexed(tx, BATCH)?;
                // 读不出来的当作没有可搜的：一条坏了不能让服务端起不来
                let text = |body: &str| json(body).map_or_else(|_| String::new(), |body| searchable(&body));
                old.iter().try_for_each(|(id, body)| insert(tx, *id, &text(body)))?;
                Ok(old.len())
            };
            let done = self.0.db.write(batch).await?;
            tracing::info!("indexed {done} entries for search");
        }
        Ok(())
    }
}

fn unindexed(tx: &Transaction, limit: usize) -> Result<Vec<(i64, String)>> {
    let last = "SELECT coalesce((SELECT rowid FROM entry_text ORDER BY rowid DESC LIMIT 1), 0)";
    let last: i64 = tx.query_row(last, [], |r| r.get(0))?;
    let mut stmt = tx.prepare("SELECT id, body FROM entry WHERE id > ?1 ORDER BY id LIMIT ?2")?;
    let rows = stmt.query_map((last, limit), |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// 在存下这一条的事务里。
pub fn index(tx: &Transaction, entry: i64, body: &Body) -> Result<()> {
    insert(tx, entry, &searchable(body))
}

fn insert(tx: &Transaction, entry: i64, text: &str) -> Result<()> {
    tx.prepare_cached("INSERT INTO entry_text (rowid, text) VALUES (?1, ?2)")?.execute((entry, indexed(text)))?;
    Ok(())
}

fn searchable(body: &Body) -> String {
    match body {
        Body::Mail(Mail { source: Source::User, text, .. }) => text.clone(),
        Body::Reply(reply) => {
            let parts = reply.turn.parts.iter().filter_map(|part| match part {
                Part::Text { text, .. } => Some(text.clone()),
                Part::ToolCall(ToolCall { name, args, .. }) => Some(arguments(&shown_args(name, args.clone()))),
                Part::Opaque { .. } => None,
            });
            parts.collect::<Vec<_>>().join("\n")
        }
        Body::Mail(Mail { source: Source::Other { .. }, .. })
        | Body::Context { .. }
        | Body::Summary { .. }
        | Body::Notice { .. } => String::new(),
    }
}

/// 参数里的各个值，去掉 JSON 的转义；不是合法 JSON 就照原文。
fn arguments(args: &str) -> String {
    fn values(value: &Value, into: &mut Vec<String>) {
        match value {
            Value::Null | Value::Bool(_) => {}
            Value::Number(n) => into.push(n.to_string()),
            Value::String(text) => into.push(text.clone()),
            Value::Array(all) => all.iter().for_each(|v| values(v, into)),
            Value::Object(fields) => fields.values().for_each(|v| values(v, into)),
        }
    }
    match serde_json::from_str(args) {
        Ok(value) => {
            let mut all = Vec::new();
            values(&value, &mut all);
            all.join("\n")
        }
        Err(_) => args.into(),
    }
}

fn search(tx: &Transaction, text: &str, limit: usize) -> Result<Vec<Found>> {
    let Some(query) = query(text) else { return Ok(Vec::new()) };
    // 从新往旧看，够了就停：常见的词命中再多也不用全看
    let mut stmt = tx.prepare(
        "SELECT rowid, (SELECT session_id FROM entry WHERE id = entry_text.rowid)
         FROM entry_text WHERE entry_text MATCH ?1 ORDER BY rowid DESC",
    )?;
    let mut rows = stmt.query([query])?;
    let (mut seen, mut found) = (HashSet::new(), Vec::new());
    while found.len() < limit
        && let Some(row) = rows.next()?
    {
        let (entry, session): (i64, String) = (row.get(0)?, row.get(1)?);
        let session: SessionId = session.parse()?;
        if seen.insert(session) {
            let body = "SELECT body FROM entry WHERE id = ?1";
            let body: Body = json(&tx.query_row(body, [entry], |r| r.get::<_, String>(0))?)?;
            found.push(Found { line: store::line(tx, session)?, excerpt: excerpt(&searchable(&body), text) });
        }
    }
    Ok(found)
}
