//! 看板。

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use rusqlite::Transaction;

use super::old::{self, Old, uuid};
use super::people::Present;
use super::report::{Report, Section};
use super::{Uploads, rows};
use crate::agents::AgentId;
use crate::board::{self, Activity, Actor, Assignee, Event, Issue, IssueId, Worker};
use crate::sessions::SessionId;

pub fn import(old: &Old, tx: &Transaction, present: &Present, uploads: &Uploads, report: &mut Report) -> Result<()> {
    let events = events(old)?;
    let mut upstream = HashMap::<i64, Vec<IssueId>>::new();
    let links = "SELECT issue_id, upstream_id FROM issue_dep ORDER BY 1, 2";
    for (issue, up) in rows(&old.db, links, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
        upstream.entry(issue).or_default().push(up.into());
    }
    // 建的时候带的附件算描述的
    let mut attached = HashMap::<i64, Vec<String>>::new();
    for OldEvent { issue, what, .. } in &events {
        if let old::Activity::Created { files } = what {
            attached.entry(*issue).or_default().extend(files.iter().cloned());
        }
    }

    type Row = (i64, String, String, String, String, Option<String>, Option<String>, i64, i64);
    let query = "SELECT id, title, description, status, priority, owner_id, assignee, created_at, updated_at
                 FROM issue ORDER BY id";
    let all: Vec<Row> = rows(&old.db, query, |r| {
        let (id, title, description, status, priority) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        Ok((id, title, description, status, priority, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
    })?;
    for (id, title, description, status, priority, owner, assignee, created_at, updated_at) in all {
        let files = attached.remove(&id).unwrap_or_default();
        let description = with_files(description, &files, uploads, report);
        // 删掉了的 agent 不再负责什么，和在新系统里删它一样
        let mut here = |agent: &str, what: &str| {
            let found = present.get(agent).copied();
            if found.is_none() {
                report.note(Section::Changed, format!("issue #{id} 的{what}已经删除：空着"));
            }
            found
        };
        let owner = owner.and_then(|owner| here(&owner, " owner "));
        let assignee = match assignee.as_deref() {
            None => None,
            Some(USER) => Some(Assignee::User),
            Some(agent) => here(agent, "指派").map(Assignee::Agent),
        };
        let issue = Issue {
            id: id.into(),
            title,
            description,
            status: status.parse()?,
            priority: priority.parse()?,
            owner,
            assignee,
            upstream: upstream.remove(&id).unwrap_or_default(),
            created_at,
            updated_at,
        };
        board::restore(tx, &issue).with_context(|| format!("issue #{id}"))?;
    }
    let last = old.count("SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'issue'), 0)")?;
    board::restore_last_id(tx, last)?;

    let workers = session_agents(old)?;
    for event in events {
        let (id, issue) = (event.id, event.issue);
        let new = convert(event, &workers, uploads, report).with_context(|| format!("issue event {id}"))?;
        board::restore_event(tx, issue.into(), &new)?;
    }
    handlers(old, tx, report)
}

const USER: &str = "user";

/// 旧时间线上的一条。
struct OldEvent {
    id: i64,
    issue: i64,
    at: i64,
    actor: String,
    session: Option<String>,
    what: old::Activity,
}

fn events(old: &Old) -> Result<Vec<OldEvent>> {
    let query = "SELECT id, issue_id, at, actor, session_id, activity FROM issue_event ORDER BY id";
    let all =
        rows(&old.db, query, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, String>(5)?)))?;
    let read = |(id, issue, at, actor, session, what): (i64, _, _, _, _, String)| {
        let what = old::json(&what).with_context(|| format!("issue event {id}"))?;
        Ok(OldEvent { id, issue, at, actor, session, what })
    };
    all.into_iter().map(read).collect()
}

/// 会话是哪个 agent 的。
fn session_agents(old: &Old) -> Result<HashMap<String, AgentId>> {
    let all = rows(&old.db, "SELECT id, agent_id FROM session", |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
    all.into_iter().map(|(id, agent)| Ok((id, agent_id(&agent)?))).collect()
}

fn agent_id(id: &str) -> Result<AgentId> {
    Ok(uuid(id)?.parse()?)
}

fn convert(
    OldEvent { id, at, actor, session, what, .. }: OldEvent,
    workers: &HashMap<String, AgentId>,
    uploads: &Uploads,
    report: &mut Report,
) -> Result<Event> {
    let assignee = |who: Option<String>| -> Result<Option<Assignee>> {
        who.map(|who| if who == USER { Ok(Assignee::User) } else { agent_id(&who).map(Assignee::Agent) }).transpose()
    };
    let agent = |id: Option<String>| id.map(|id| agent_id(&id)).transpose();
    let ids = |ids: Vec<i64>| ids.into_iter().map(IssueId::from).collect();
    let what = match what {
        old::Activity::Created { .. } => Activity::Created,
        old::Activity::Commented { text, files } => {
            Activity::Commented { text: with_files(text, &files, uploads, report) }
        }
        old::Activity::HandedOver { note } => Activity::HandedOver { text: note },
        // 新系统不另记这三件事，写成评论；改了什么后面照样有
        old::Activity::SentBack { reason } => Activity::Commented { text: format!("打回：{reason}") },
        old::Activity::Approved {} => Activity::Commented { text: "审核通过".into() },
        old::Activity::Started {} => Activity::Commented { text: "点了开始".into() },
        old::Activity::Stopped {} => Activity::Stopped,
        old::Activity::TitleChanged { from, to } => Activity::Retitled { from, to },
        old::Activity::DescriptionChanged {} => Activity::Redescribed,
        old::Activity::StatusChanged { from, to } => Activity::Status { from: from.parse()?, to: to.parse()? },
        old::Activity::PriorityChanged { from, to } => Activity::Priority { from: from.parse()?, to: to.parse()? },
        old::Activity::OwnerChanged { from, to } => Activity::Owner { from: agent(from)?, to: agent(to)? },
        old::Activity::AssigneeChanged { from, to } => Activity::Assignee { from: assignee(from)?, to: assignee(to)? },
        old::Activity::DependsChanged { from, to } => Activity::Upstream { from: ids(from), to: ids(to) },
        old::Activity::UpstreamChanged { upstream, from, to } => {
            Activity::UpstreamMoved { issue: upstream.into(), from: from.parse()?, to: to.parse()? }
        }
        // 旧的不写是谁的会话：看那个会话，没记会话就是记下它的 agent
        old::Activity::SessionFailed { error } => {
            match session.as_ref().and_then(|s| workers.get(s).copied()).or_else(|| agent_id(&actor).ok()) {
                Some(agent) => Activity::SessionFailed { agent, error },
                None => Activity::Commented { text: format!("处理它的会话失败停下了：{error}") },
            }
        }
        old::Activity::SessionReplaced { agent, replaced } => {
            Activity::SessionReplaced { agent: agent_id(&agent)?, old: uuid(&replaced)?.parse()? }
        }
        old::Activity::DeliveryFailed { agent, reason } => {
            Activity::DeliveryFailed { agent: agent_id(&agent)?, why: reason }
        }
    };
    let actor = match actor.as_str() {
        USER => Actor::User,
        "system" => Actor::Platform,
        agent => {
            let session = session.map(|id| anyhow::Ok(uuid(&id)?.parse::<SessionId>()?)).transpose()?;
            Actor::Agent { agent: agent_id(agent)?, session }
        }
    };
    Ok(Event { id, at, actor, what })
}

/// 新系统的描述和评论没有附件：在末尾写上链接。
fn with_files(mut text: String, files: &[String], uploads: &Uploads, report: &mut Report) -> String {
    let links: Vec<_> = files
        .iter()
        .filter_map(|id| {
            let file = uploads.get(id);
            match file {
                Some(_) => report.note(Section::Changed, "issue 描述和评论的附件：写成末尾的链接"),
                None => report.note(Section::Skipped, "issue 描述和评论的附件：旧系统里已经没有记录"),
            }
            file.map(|file| format!("[{}]({})", file.name.replace(['[', ']'], " "), super::address(&file)))
        })
        .collect();
    if !links.is_empty() {
        text = format!("{}\n\n附件：{}", text.trim_end(), links.join("、"));
    }
    text
}

/// 哪个会话处理哪个 issue，包括换下的。
fn handlers(old: &Old, tx: &Transaction, report: &mut Report) -> Result<()> {
    let nudged: HashSet<(i64, String)> =
        rows(&old.db, "SELECT issue_id, agent_id FROM issue_nudge", |r| Ok((r.get(0)?, r.get(1)?)))?
            .into_iter()
            .collect();
    let issues: HashSet<i64> = rows(&old.db, "SELECT id FROM issue", |r| r.get(0))?.into_iter().collect();
    let query = "SELECT id, agent_id, origin, origin_ref FROM session
                 WHERE origin IN ('issue', 'replaced_issue') ORDER BY created_at, id";
    for (session, agent, origin, issue) in rows(&old.db, query, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })? {
        let issue: i64 = issue.parse().with_context(|| format!("session {session} works on an odd issue"))?;
        if !issues.contains(&issue) {
            report.note(Section::Changed, "处理 issue 的会话，那个 issue 已经删除：成为独立的会话");
            continue;
        }
        let worker = Worker {
            session: uuid(&session)?.parse()?,
            issue: issue.into(),
            agent: agent_id(&agent)?,
            current: origin == "issue",
            nudged: nudged.contains(&(issue, agent)),
        };
        board::restore_worker(tx, &worker)?;
    }
    Ok(())
}
