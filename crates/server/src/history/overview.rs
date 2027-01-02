//! 某一天做了什么：从会话、看板和工作历史里取来，写成几节。只列重点和编号，细节用别的工具翻。

use anyhow::Result;
use jiff::civil::Date;
use rusqlite::Transaction;

use super::page::clip;
use super::{Entry, Failure, History, Importance, New, Query, store};
use crate::agents::{self, AgentId};
use crate::sessions::activity::{self, Active};
use crate::sessions::{Mail, SessionId, Source, State};
use crate::text::{time, title};

/// 用户的一条消息、一条动态、一个错误最多列多少字。
const MESSAGE: usize = 4000;
const EVENT: usize = 1000;

impl History {
    /// 一项一项的，给分页用。`agent` 不给就是全部。
    pub(super) fn overview(&self, tx: &Transaction, agent: Option<AgentId>, day: Date) -> Result<Vec<String>> {
        let span = self.calendar.span(day)?;
        let names = agents::names(tx)?;
        let name = |id: AgentId| names.get(&id).cloned().unwrap_or_else(|| id.to_string());
        let clock = |at| time(at, &self.calendar.0)[11..].to_string();

        let sessions = activity::active(tx, agent, span.clone())?;
        let issues = self.board.activity(tx, agent, span.clone())?;
        let failures = store::failures(tx, agent, span)?;
        let query = Query { agent, since: Some(day), until: Some(day), limit: usize::MAX >> 1, ..Query::default() };
        let history = store::search(tx, &query)?;

        let whose = agent.map_or_else(|| "全部 agent".into(), name);
        let mut out = vec![format!("# {day} {whose} 的活动")];

        out.push(format!("\n## 活跃的会话（{}）", sessions.len()));
        for Active { id, agent, state, opened_by, first, last, runs, mails, .. } in &sessions {
            let (from, subject) = match opened_by {
                Some(Mail { source: Source::User, text, .. }) => ("用户", title(text)),
                Some(Mail { source: Source::Other { label, .. }, text, .. }) => (label.as_str(), title(text)),
                None => ("不明", "（空）".into()),
            };
            let failed = failures.iter().filter(|f| f.session == *id).count();
            let failed = if failed > 0 { format!("，失败 {failed} 次") } else { String::new() };
            let state = match state {
                State::Idle => "idle",
                State::Running => "running",
                State::Waiting => "waiting",
                State::Failed(_) => "failed",
            };
            out.push(format!(
                "- {} {} [{from}] {subject} | {state} | {}–{} | 收到 {mails} 条消息，运行 {runs} 次{failed}",
                short(*id),
                name(*agent),
                clock(*first),
                clock(*last),
            ));
        }

        let mut said: Vec<_> =
            sessions.iter().flat_map(|s| s.said.iter().map(move |(at, text)| (*at, s, text))).collect();
        said.sort_by_key(|(at, ..)| *at);
        out.push(format!("\n## 用户说的话（{}）", said.len()));
        for (at, Active { id, agent, .. }, text) in said {
            let text = clip(text, MESSAGE, "全文用 session_read");
            out.push(format!("- [{}] {} 对 {} 说：\n{}", clock(at), short(*id), name(*agent), indent(&text)));
        }

        let render = self.board.render(tx)?;
        out.push(format!("\n## 对 issue 的操作（{} 个）", issues.len()));
        for (issue, events) in &issues {
            out.push(format!("### {} {}（现在 {}）", issue.id, issue.title, issue.status.label()));
            out.extend(events.iter().map(|event| clip(&render.event(event), EVENT, "全文用 issue_show")));
        }

        out.push(format!("\n## 失败的运行（{}）", failures.len()));
        for Failure { agent, session, error, at } in &failures {
            let error = indent(&clip(error, EVENT, "后面省略"));
            out.push(format!("- [{}] {} {}\n{error}", clock(*at), short(*session), name(*agent)));
        }

        out.push(format!("\n## 当天的工作历史（{}）", history.len()));
        for Entry { id, agent, new: New { title, summary, importance, .. }, .. } in history.iter().rev() {
            let importance = match importance {
                Importance::Routine => "",
                Importance::Notable => "[值得注意] ",
                Importance::Major => "[重大] ",
            };
            out.push(format!("- {id} {} {importance}{title}\n{}", name(*agent), indent(summary)));
        }
        Ok(out)
    }
}

/// 编号的开头，够 session_read 找到它。
fn short(id: SessionId) -> String {
    id.to_string().chars().take(8).collect()
}

fn indent(text: &str) -> String {
    text.lines().map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n")
}
