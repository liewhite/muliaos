//! 会话和它们的时间线。

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use rusqlite::{Connection, Transaction};

use super::old::{self, Content, Letter, Old, Shared, ToolResult, uuid};
use super::people::Present;
use super::report::{Report, Section};
use super::{Models, Uploads, rows};
use crate::files::File;
use crate::models::{ModelRef, Part, Stop, ToolCall, Turn, Usage};
use crate::sessions::import::{self as sessions, Past, PastEntry};
use crate::sessions::{Body, End, Mail, Reply, SessionId};
use crate::tools::{Ending, Output};

const LOST: &str = "[搬到新系统时这个调用还没做完，没有重新执行；它的副作用可能已经发生，先核实再决定要不要重做。]";
const UNSTARTED: &str = "[没有执行：这条回复没有写完就断了，参数可能不完整。需要的话重新调用。]";

pub fn import(
    old: &Old,
    tx: &Transaction,
    present: &Present,
    models: &Models,
    uploads: &Uploads,
    report: &mut Report,
) -> Result<()> {
    let sessions = sessions(old, tx, present, models, report)?;
    let moved = moved(&old.db)?;
    let mut stmt = old.db.prepare("SELECT id, session_id, body, finished_at FROM entry ORDER BY id")?;
    let mut rows = stmt.query([])?;
    let mut last = 0;
    while let Some(row) = rows.next()? {
        let (id, session, body, at): (i64, String, String, i64) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        let (session, model) = sessions.get(&session).with_context(|| format!("entry {id} has no session"))?;
        let entry = Converter { old, uploads, models, model, report };
        let (body, outputs) = entry.convert(id, *session, &body).with_context(|| format!("entry {id}"))?;
        let id = moved.get(&id).copied().unwrap_or(id);
        sessions::entry(tx, PastEntry { id, session: *session, at, body, outputs })?;
        last = last.max(id);
        if last % 50_000 == 0 {
            tracing::info!("{last} entries");
        }
    }
    unfinished(old, tx, &sessions, uploads, last, report)
}

/// 旧编号 → 新编号，和它的回复没写明模型时算哪个的。
type Sessions = HashMap<String, (SessionId, ModelRef)>;

fn sessions(old: &Old, tx: &Transaction, present: &Present, models: &Models, report: &mut Report) -> Result<Sessions> {
    type Row = (String, String, String, Option<String>, Option<String>, Option<String>, i64, i64);
    let query = "SELECT id, agent_id, origin, origin_ref, parent_id, model, created_at, updated_at FROM session
                 ORDER BY created_at, id";
    let all: Vec<Row> = rows(&old.db, query, |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
    })?;
    let mut sessions = Sessions::new();
    for (id, agent, _, _, _, model, created_at, active_at) in &all {
        let agent = *present.get(agent).with_context(|| format!("session {id} has no agent"))?;
        // 以前的回复是哪个写的照原名记
        let spoken = model.as_ref().map_or_else(|| Ok(models.default.clone()), |m| models.named(m))?;
        let model = match model {
            Some(m) => models.usable(m, "会话", report)?,
            None => None,
        };
        let new: SessionId = uuid(id)?.parse()?;
        sessions::session(tx, &Past { id: new, agent, model, created_at: *created_at, active_at: *active_at })?;
        sessions.insert(id.clone(), (new, spoken));
    }
    for (id, _, origin, name, parent, ..) in &all {
        if origin != "thread" {
            continue;
        }
        let parent = parent.as_ref().and_then(|parent| sessions.get(parent));
        match (parent, name) {
            (Some((parent, _)), Some(name)) => sessions::set_thread(tx, sessions[id].0, *parent, name)?,
            _ => report.note(Section::Changed, "委派开出的会话，发起它的已经不在：成为独立的会话"),
        }
    }
    Ok(sessions)
}

// ---- 压缩点 ----

/// 旧系统压缩后还原样留着最近的几条；新系统只看得到压缩点之后的。所以把压缩点挪到留着的那些之前，编号在它们之间轮换。
fn moved(db: &Connection) -> Result<HashMap<i64, i64>> {
    let with = "SELECT id, json_extract(body, '$.Compaction.from'), session_id FROM entry
                WHERE session_id IN (SELECT session_id FROM entry WHERE kind = 'compaction') ORDER BY id";
    let mut by_session = BTreeMap::<String, Vec<(i64, Option<i64>)>>::new();
    for (id, from, session) in rows(db, with, |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))? {
        by_session.entry(session).or_default().push((id, from));
    }
    Ok(by_session.values().flat_map(|entries| reorder(entries)).collect())
}

/// `entries`：各条的编号，是压缩点的话还有留着的从哪一条开始。返回换了编号的。
fn reorder(entries: &[(i64, Option<i64>)]) -> Vec<(i64, i64)> {
    let mut order: Vec<i64> = Vec::new();
    for (id, from) in entries {
        let at = from.and_then(|from| order.iter().position(|id| *id == from)).unwrap_or(order.len());
        order.insert(at, *id);
    }
    let ids = entries.iter().map(|(id, _)| *id);
    order.into_iter().zip(ids).filter(|(old, new)| old != new).collect()
}

/// 压缩点之前用户亲手发的，从新到旧。
fn said_before(db: &Connection, entry: i64, from: i64) -> Result<Vec<String>> {
    let query = "SELECT json_extract(body, '$.Mail.letter.text') FROM entry
                 WHERE session_id = (SELECT session_id FROM entry WHERE id = ?1) AND id < ?2 AND kind = 'letter'
                   AND json_type(body, '$.Mail.letter.source.User') IS NOT NULL ORDER BY id DESC";
    let mut stmt = db.prepare(query)?;
    Ok(stmt.query_map((entry, from), |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

// ---- 一条 ----

struct Converter<'a> {
    old: &'a Old,
    uploads: &'a Uploads,
    models: &'a Models,
    /// 没写明模型的算它的
    model: &'a ModelRef,
    report: &'a mut Report,
}

/// 旧系统里的一次调用。
struct Call {
    state: String,
    result: Option<String>,
}

impl Converter<'_> {
    fn convert(mut self, id: i64, session: SessionId, body: &str) -> Result<(Body, Vec<Output>)> {
        let body = match old::json(body)? {
            old::Body::Context { text } => Body::Context { text },
            old::Body::Notice { text, .. } => Body::Notice { text },
            old::Body::Mail { letter } => Body::Mail(mail(letter, self.uploads, self.report)),
            old::Body::Compaction { summary, from } => {
                let text = sessions::summary(&summary, &said_before(&self.old.db, id, from)?);
                Body::Summary { text, model: self.model.clone(), usage: Usage::default() }
            }
            old::Body::Reply { parts, model, usage, stop_reason, interrupted } => {
                let model = match model.as_str() {
                    "" => self.model.clone(),
                    model => self.models.named(model)?,
                };
                let parts: Vec<Part> = parts.into_iter().filter_map(|part| self.part(part)).collect();
                let calls = parts.iter().filter_map(|part| match part {
                    Part::ToolCall(call) => Some(call.clone()),
                    Part::Text { .. } | Part::Opaque { .. } => None,
                });
                let calls: Vec<ToolCall> = calls.collect();
                let outputs = self.outputs(id, session, &calls)?;
                let end = match stop_reason {
                    Some(reason) if !interrupted => {
                        let old::Usage { input, output, cache_read, cache_write } = usage;
                        let usage = Usage { input, output, cache_read, cache_write };
                        End::Model { stop: stop(&reason, calls.is_empty()), usage }
                    }
                    Some(_) | None => End::Halted,
                };
                return Ok((Body::Reply(Reply { turn: Turn::imported(parts), model, end }), outputs));
            }
        };
        Ok((body, Vec::new()))
    }

    fn part(&mut self, part: old::Part) -> Option<Part> {
        match part {
            old::Part::Text { text, .. } => Some(Part::Text { text, seal: None }),
            old::Part::ToolCall { id, name, args, .. } => {
                Some(Part::ToolCall(ToolCall { id, name: self.tool_name(name), args, seal: None }))
            }
            old::Part::Reasoning { block } => {
                let thought = Part::imported_thought(block.data);
                if thought.is_none() {
                    self.report.note(Section::Skipped, "思考：只有服务商读得懂的密文，换了系统也传不回去");
                }
                thought
            }
        }
    }

    /// 模型编出来的工具名里会有服务商不收的字符，原样传回整个会话就请求不了。
    fn tool_name(&mut self, name: String) -> String {
        let fine = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if name.chars().all(fine) {
            return name;
        }
        let new: String = name.chars().map(|c| if fine(c) { c } else { '_' }).collect();
        self.report.note(Section::Changed, format!("调用过的工具名 {name} → {new}：服务商不收原来的"));
        new
    }

    fn outputs(&mut self, entry: i64, session: SessionId, calls: &[ToolCall]) -> Result<Vec<Output>> {
        let mut stmt =
            self.old.db.prepare_cached("SELECT call_id, state, result FROM tool_call WHERE entry_id = ?1")?;
        let rows =
            stmt.query_map([entry], |r| Ok((r.get::<_, String>(0)?, Call { state: r.get(1)?, result: r.get(2)? })))?;
        let found = rows.collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let strange = found.keys().filter(|id| !calls.iter().any(|call| &call.id == *id)).count();
        anyhow::ensure!(strange == 0, "{strange} tool calls are not in the reply");
        calls
            .iter()
            .map(|call| match found.get(&call.id) {
                Some(Call { result: Some(result), .. }) => self.output(&call.name, old::json(result)?),
                Some(Call { state, result: None }) => {
                    let what = format!("会话 {session}：工具调用 {}（{state}）没有做完", call.name);
                    self.report.note(Section::Stopped, what);
                    Ok(Output::interrupted(LOST))
                }
                None => Ok(Output::interrupted(UNSTARTED)),
            })
            .collect()
    }

    fn output(&mut self, tool: &str, ToolResult { content, is_error }: ToolResult) -> Result<Output> {
        let (mut texts, mut pictures) = (Vec::new(), Vec::new());
        for one in content {
            match one {
                Content::Text { text } => texts.push(text),
                Content::Image { sha256 } => {
                    let name = format!("图片 {}", pictures.len() + 1);
                    match self.uploads.picture(&sha256, &name) {
                        Some(file) => pictures.push(file),
                        None => self.report.note(Section::Skipped, "工具结果里的图片：文件已经不在"),
                    }
                }
            }
        }
        let text = texts.join("\n");
        let shared = match tool {
            "share_file" if !is_error => {
                let file = self.uploads.shared(&text);
                if file.is_none() {
                    self.report.note(Section::Skipped, "share_file 发出的文件：结果里没写是哪个，或已经没有记录");
                }
                file.into_iter().collect()
            }
            _ => Vec::new(),
        };
        let ending = if is_error { Ending::Refused } else { Ending::Done };
        Ok(Output { text, ending, pictures, shared })
    }
}

fn stop(reason: &str, no_calls: bool) -> Stop {
    match reason {
        _ if !no_calls => Stop::ToolUse,
        "end_turn" | "completed" | "stop_sequence" | "tool_use" => Stop::Finished,
        reason => Stop::Cut(reason.into()),
    }
}

fn mail(Letter { source, text, files, .. }: Letter, uploads: &Uploads, report: &mut Report) -> Mail {
    let found: Vec<Option<File>> = files.iter().map(|id| uploads.get(id)).collect();
    let lost = found.iter().filter(|file| file.is_none()).count();
    (0..lost).for_each(|_| report.note(Section::Skipped, "消息的附件：旧系统里已经没有记录"));
    let mail = match source.label() {
        None => Mail::user(text),
        Some((origin, label)) => Mail::other(origin, label, text),
    };
    Mail { attachments: found.into_iter().flatten().collect(), ..mail }
}

// ---- 没做完的 ----

/// 没做完的停在原处，在时间线末尾说清楚；排着队的消息先放进时间线。什么都不会自己接着跑。
fn unfinished(
    old: &Old,
    tx: &Transaction,
    sessions: &Sessions,
    uploads: &Uploads,
    mut last: i64,
    report: &mut Report,
) -> Result<()> {
    let mut left = BTreeMap::<String, (Vec<Letter>, Vec<&str>)>::new();
    let text = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
    for (session, letter) in rows(&old.db, "SELECT session_id, letter FROM inbox ORDER BY id", text)? {
        left.entry(session).or_default().0.push(old::json(&letter)?);
    }
    let running = "SELECT DISTINCT session_id FROM run WHERE state NOT IN ('finished', 'failed', 'stopped')";
    for session in rows(&old.db, running, |r| r.get::<_, String>(0))? {
        left.entry(session).or_default().1.push("一次运行还没做完");
    }
    for session in rows(&old.db, "SELECT DISTINCT session_id FROM wait", |r| r.get::<_, String>(0))? {
        left.entry(session).or_default().1.push("在等的后台任务、委派或唤醒不会再来");
    }
    let at = crate::db::now();
    for (id, (letters, mut why)) in left {
        let (session, _) = sessions.get(&id).with_context(|| format!("there is no session {id}"))?;
        if !letters.is_empty() {
            why.insert(0, "有消息还没处理");
        }
        let why = why.join("，");
        report.note(Section::Stopped, format!("会话 {session}：{why}"));
        let notice = Body::Notice {
            text: format!("搬到了新系统，停在这里：{why}。要接着做就发一条消息。")
        };
        let bodies = letters.into_iter().map(|letter| Body::Mail(mail(letter, uploads, report)));
        let bodies: Vec<_> = bodies.chain([notice]).collect();
        for body in bodies {
            last += 1;
            sessions::entry(tx, PastEntry { id: last, session: *session, at, body, outputs: Vec::new() })?;
        }
    }
    Ok(())
}

/// `share_file` 的结果里说的是哪个文件。
pub fn shared_id(text: &str) -> Option<String> {
    if let Ok(Shared { id }) = serde_json::from_str(text) {
        return Some(id);
    }
    let (_, rest) = text.split_once("/api/files/")?;
    Some(rest.split(['/', ')', '?']).next()?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compaction_moves_before_what_it_kept() {
        // 5 压缩，留着 3、4；8 再压缩，留着 4、6、7
        let entries = [(1, None), (3, None), (4, None), (5, Some(3)), (6, None), (7, None), (8, Some(4))];
        let new: HashMap<_, _> = reorder(&entries).into_iter().collect();
        let at = |old: i64| new.get(&old).copied().unwrap_or(old);
        let mut order = [1, 3, 4, 5, 6, 7, 8];
        order.sort_by_key(|id| at(*id));
        assert_eq!(order, [1, 5, 3, 8, 4, 6, 7]);
        let mut ids: Vec<_> = order.into_iter().map(at).collect();
        ids.sort();
        assert_eq!(ids, [1, 3, 4, 5, 6, 7, 8], "the ids are the same ones");
        assert_eq!(reorder(&[(1, None), (2, None)]), []);
        // 留着的已经找不到：压缩点就在原处
        assert_eq!(reorder(&[(1, None), (2, Some(0))]), []);
    }

    #[test]
    fn only_a_reply_with_calls_asks_for_tools() {
        assert_eq!(stop("completed", false), Stop::ToolUse);
        assert_eq!(stop("completed", true), Stop::Finished);
        assert_eq!(stop("refusal", true), Stop::Cut("refusal".into()));
    }

    #[test]
    fn finds_the_shared_file_in_both_forms() {
        assert_eq!(shared_id(r#"{"id":"ab","name":"x"}"#).as_deref(), Some("ab"));
        assert_eq!(shared_id("![x](/api/files/ab-1/x.png)").as_deref(), Some("ab-1"));
        assert_eq!(shared_id("没有"), None);
    }
}
