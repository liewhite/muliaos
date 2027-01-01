//! 给活动回顾用的：一段时间里有哪些会话在动，各做了什么。在调用方的事务里做。

use std::collections::BTreeMap;
use std::ops::Range;

use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction};

use super::{Entry, Mail, SessionId, Source, State, state, store};
use crate::agents::AgentId;
use crate::db::json;
use crate::refuse;

/// 一个会话在这段时间里。时刻是 Unix 毫秒。
#[derive(Debug, Clone, PartialEq)]
pub struct Active {
    pub id: SessionId,
    pub agent: AgentId,
    /// 现在怎么样
    pub state: State,
    /// 开出它的那条消息
    pub opened_by: Option<Mail>,
    pub first: i64,
    pub last: i64,
    /// 开始了几次运行
    pub runs: usize,
    /// 收到几条消息，含用户的
    pub mails: usize,
    /// 用户亲手发的
    pub said: Vec<(i64, String)>,
}

/// 先动的在前。`agent` 不给就是全部。
pub fn active(tx: &Transaction, agent: Option<AgentId>, span: Range<i64>) -> Result<Vec<Active>> {
    let mut stmt = tx.prepare(
        "SELECT session_id, entry.created_at, body ->> '$.kind' AS kind, iif(body ->> '$.kind' = 'mail', body, NULL)
         FROM entry JOIN session ON session.id = session_id
         WHERE entry.created_at >= ?1 AND entry.created_at < ?2 AND (?3 IS NULL OR agent = ?3) ORDER BY entry.id",
    )?;
    type Row = (String, i64, String, Option<String>);
    let rows = stmt.query_map((span.start, span.end, agent.map(|a| a.to_string())), |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    let (mut order, mut all) = (Vec::new(), BTreeMap::<String, Active>::new());
    for row in rows {
        let (session, at, kind, mail): Row = row?;
        if !all.contains_key(&session) {
            let id = session.parse()?;
            let (agent, opened_by) = (store::agent(tx, id)?, opened_by(tx, id)?);
            let state = state(tx, id)?.unwrap_or(State::Idle);
            let new = Active { id, agent, state, opened_by, first: at, last: at, runs: 0, mails: 0, said: Vec::new() };
            all.insert(session.clone(), new);
            order.push(session.clone());
        }
        let active = all.get_mut(&session).expect("it was just put there");
        active.last = at;
        active.runs += usize::from(kind == "context");
        if let Some(mail) = mail {
            active.mails += 1;
            // 谁发的只看记下的来源，不看内容怎么自称
            match json::<Mail>(&mail)? {
                Mail { source: Source::User, text, .. } => active.said.push((at, text)),
                Mail { source: Source::Other { .. }, .. } => {}
            }
        }
    }
    Ok(order.iter().filter_map(|id| all.remove(id)).collect())
}

pub fn opened_by(tx: &Transaction, id: SessionId) -> Result<Option<Mail>> {
    let first = "SELECT body FROM entry WHERE session_id = ?1 AND body ->> '$.kind' = 'mail' ORDER BY id LIMIT 1";
    let first: Option<String> = tx.query_row(first, [id.to_string()], |r| r.get(0)).optional()?;
    first.map(|body| json(&body)).transpose()
}

pub fn agent(tx: &Transaction, id: SessionId) -> Result<AgentId> {
    store::agent(tx, id)
}

/// 整条时间线，包括压缩掉的。
pub fn entries(tx: &Transaction, id: SessionId) -> Result<Vec<Entry>> {
    Ok(store::snapshot(tx, id, 0)?.entries)
}

/// 按编号或它唯一的开头找。
pub fn find(tx: &Transaction, prefix: &str) -> Result<SessionId> {
    let prefix = dashed(&prefix.trim().to_lowercase());
    if prefix.len() < 4 || !prefix.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        refuse!("session 要写会话编号，或它的开头（至少 4 位）");
    }
    // 编号里的字符都排在 g 前面
    let mut stmt = tx.prepare("SELECT id FROM session WHERE id >= ?1 AND id < ?1 || 'g' LIMIT 2")?;
    let found = stmt.query_map([&prefix], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    match &found[..] {
        [] => refuse!("没有编号以 {prefix} 开头的会话，可能已经删除"),
        [one] => Ok(one.parse()?),
        [..] => refuse!("编号以 {prefix} 开头的会话不止一个，多写几位"),
    }
}

/// 旧系统的编号没有横线，别处的文字里还这样写；照现在的写法补上。
fn dashed(prefix: &str) -> String {
    if prefix.len() <= 8 || prefix.contains('-') || !prefix.is_ascii() {
        return prefix.into();
    }
    let (mut text, mut rest) = (String::new(), prefix);
    for size in [8, 4, 4, 4] {
        let (group, after) = rest.split_at(size.min(rest.len()));
        text += group;
        rest = after;
        if rest.is_empty() {
            return text;
        }
        text.push('-');
    }
    text + rest
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_id_may_be_written_without_dashes() {
        let whole = "0007bdb17d4002b100000000000000ff";
        assert_eq!(super::dashed(whole), "0007bdb1-7d40-02b1-0000-0000000000ff");
        for (prefix, dashed) in
            [("0007", "0007"), ("0007bdb17d4002b1", "0007bdb1-7d40-02b1"), ("0007bdb1-7d", "0007bdb1-7d")]
        {
            assert_eq!(super::dashed(prefix), dashed);
        }
    }
}
