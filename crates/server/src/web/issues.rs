//! 看板页的接口。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::files::attachments;
use super::view::{self, Who};
use super::{ApiError, Body, Web, agent_id, session_id};
use crate::board::{
    Activity, Actor, Assignee, Board, Detail, Draft, Event, Halt, Handling, IssueId, Patch, Priority, Render, Row,
    Status,
};
use crate::db::After;
use crate::sessions::SessionId;

/// 列表里最多多少个已经结束的。
const FINISHED: usize = 200;

#[derive(Debug, Serialize, TS)]
pub struct Issues {
    /// 最近有动静的在前；已经结束的只给最近一批
    pub issues: Vec<Issue>,
    /// 还有多少个结束的没给
    pub omitted: usize,
}

#[derive(Debug, Serialize, TS)]
pub struct Issue {
    #[ts(type = "number")]
    pub id: i64,
    pub title: String,
    pub status: Status,
    pub priority: Priority,
    pub owner: Option<Who>,
    pub assignee: Option<Who>,
    #[ts(type = "Array<number>")]
    pub upstream: Vec<i64>,
    pub standing: Standing,
    /// 指派的 agent 处理它的会话
    pub session: Option<String>,
    /// Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
}

/// 现在怎么样。
#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Closed,
    /// 等用户处理
    WithUser,
    Working,
    /// 该有人做，却没人在做
    Stalled,
    /// 等上游
    Waiting,
    /// 没开始，或没指派
    Parked,
}

#[derive(Debug, Serialize, TS)]
pub struct IssueDetail {
    pub issue: Issue,
    pub description: String,
    /// 谁在处理、在等什么
    pub handling: String,
    pub upstream: Vec<IssueLink>,
    pub downstream: Vec<IssueLink>,
    pub events: Vec<IssueEvent>,
    pub workers: Vec<IssueWorker>,
}

#[derive(Debug, Serialize, TS)]
pub struct IssueLink {
    #[ts(type = "number")]
    pub id: i64,
    pub status: Status,
}

#[derive(Debug, Serialize, TS)]
pub struct IssueEvent {
    #[ts(type = "number")]
    pub id: i64,
    /// Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
    pub who: String,
    pub what: String,
    /// 评论、错误等的正文
    pub body: Option<String>,
    pub files: Vec<view::File>,
    /// 说的话，而不是改动
    pub said: bool,
    /// 在哪个会话里做的
    pub session: Option<String>,
}

#[derive(Debug, Serialize, TS)]
pub struct IssueWorker {
    pub session: String,
    pub agent: String,
    /// 新的动态投给它
    pub current: bool,
    pub state: view::State,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewIssue {
    pub title: String,
    pub description: String,
    pub status: Status,
    pub priority: Priority,
    pub owner: String,
    pub assignee: AssignTo,
    #[ts(type = "Array<number>")]
    pub upstream: Vec<i64>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssignTo {
    Nobody,
    User,
    Agent { id: String },
}

#[derive(Debug, Serialize, TS)]
pub struct IssueCreated {
    #[ts(type = "number")]
    pub id: i64,
}

/// 对一个 issue 做什么。
#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueAction {
    Comment {
        text: String,
        #[serde(default)]
        files: Vec<view::Attached>,
    },
    Edit(IssueEdit),
    Approve,
    SendBack {
        reason: String,
    },
    /// 让它开始
    Start,
    /// 停下处理它的会话，再改成这个状态
    Stop {
        status: Status,
        message: Option<String>,
    },
    /// 换一个新会话来处理
    ReplaceSession {
        session: String,
    },
    Delete,
}

/// 只改给出的。
#[derive(Debug, Deserialize, TS)]
#[ts(optional_fields)]
pub struct IssueEdit {
    title: Option<String>,
    description: Option<String>,
    status: Option<Status>,
    priority: Option<Priority>,
    owner: Option<String>,
    assignee: Option<AssignTo>,
    #[ts(optional, type = "Array<number>")]
    upstream: Option<Vec<i64>>,
}

pub fn routes() -> Router<Web> {
    Router::new().route("/issues", get(list).post(create)).route("/issues/{id}", get(detail).post(act))
}

impl Issue {
    fn new(row: &Row, render: &Render) -> Self {
        let Row { issue, handling, session } = row;
        let standing = match handling {
            Handling::Closed(_) => Standing::Closed,
            Handling::WithUser => Standing::WithUser,
            Handling::Worked(_) if row.is_stalled() => Standing::Stalled,
            Handling::Worked(_) => Standing::Working,
            Handling::Waiting(..) => Standing::Waiting,
            Handling::Parked(..) | Handling::Unassigned => Standing::Parked,
        };
        Self {
            id: issue.id.into(),
            title: issue.title.clone(),
            status: issue.status,
            priority: issue.priority,
            owner: issue.owner.map(|id| view::who(id, render.agent(id))),
            assignee: issue.assignee.map(|assignee| match assignee {
                Assignee::User => Who { agent: None, name: render.assignee(Some(assignee)) },
                Assignee::Agent(id) => view::who(id, render.agent(id)),
            }),
            upstream: issue.upstream.iter().map(|id| (*id).into()).collect(),
            standing,
            session: session.as_ref().map(|(id, _)| id.to_string()),
            at: issue.updated_at,
        }
    }
}

async fn list(State(web): State<Web>) -> Result<Json<Issues>, ApiError> {
    let board = web.0.board.clone();
    let list = move |tx: &Transaction| {
        let (render, rows) = (board.render_for_page(tx)?, board.all(tx)?);
        let finished = rows.iter().filter(|r| r.issue.status.is_finished()).count();
        let mut left = FINISHED;
        let shown = rows.iter().filter(|r| {
            let shown = !r.issue.status.is_finished() || left > 0;
            if shown && r.issue.status.is_finished() {
                left -= 1;
            }
            shown
        });
        let issues = shown.map(|r| Issue::new(r, &render)).collect();
        Ok(Issues { issues, omitted: finished.saturating_sub(FINISHED) })
    };
    Ok(Json(web.0.db.read(list).await?))
}

async fn detail(State(web): State<Web>, Path(id): Path<i64>) -> Result<Json<IssueDetail>, ApiError> {
    let board = web.0.board.clone();
    let detail = move |tx: &Transaction| {
        if !board.exists(tx, id.into())? {
            return Ok(None);
        }
        let render = board.render_for_page(tx)?;
        let Detail { row, upstream, downstream, events, workers } = board.detail(tx, id.into())?;
        let links = |links: Vec<(IssueId, Status)>| {
            links.into_iter().map(|(id, status)| IssueLink { id: id.into(), status }).collect()
        };
        let event = |event: Event| {
            let (what, body) = render.activity(&event.what);
            IssueEvent {
                id: event.id,
                at: event.at,
                who: render.actor(&event.actor),
                what,
                body,
                files: event.what.files().iter().cloned().map(Into::into).collect(),
                said: matches!(event.what, Activity::Commented { .. } | Activity::HandedOver { .. }),
                session: match event.actor {
                    Actor::Agent { session, .. } => session.map(|id| id.to_string()),
                    Actor::User | Actor::Platform => None,
                },
            }
        };
        let worker = |w: crate::board::Working| IssueWorker {
            session: w.session.to_string(),
            agent: render.agent(w.agent),
            current: w.current,
            state: w.state.into(),
        };
        Ok(Some(IssueDetail {
            issue: Issue::new(&row, &render),
            handling: render.handling(&row.handling),
            description: row.issue.description,
            upstream: links(upstream),
            downstream: links(downstream),
            events: events.into_iter().map(event).collect(),
            workers: workers.into_iter().map(worker).collect(),
        }))
    };
    let found = web.0.db.read(detail).await?;
    found.map(Json).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "没有这个 issue，可能已经删除了"))
}

impl TryFrom<AssignTo> for Option<Assignee> {
    type Error = ApiError;
    fn try_from(to: AssignTo) -> Result<Self, ApiError> {
        Ok(match to {
            AssignTo::Nobody => None,
            AssignTo::User => Some(Assignee::User),
            AssignTo::Agent { id } => Some(Assignee::Agent(agent_id(&id)?)),
        })
    }
}

fn ids(ids: Vec<i64>) -> Vec<IssueId> {
    ids.into_iter().map(Into::into).collect()
}

async fn create(State(web): State<Web>, Body(new): Body<NewIssue>) -> Result<Json<IssueCreated>, ApiError> {
    let draft = Draft {
        key: None,
        title: new.title,
        description: new.description,
        status: new.status,
        priority: new.priority,
        owner: agent_id(&new.owner)?,
        assignee: new.assignee.try_into()?,
        upstream: ids(new.upstream),
        upstream_keys: vec![],
    };
    let board = web.0.board.clone();
    let create = move |tx: &Transaction| {
        let (outcomes, after) = board.create(tx, &Actor::User, vec![draft])?;
        Ok((outcomes[0].reach.issue, after))
    };
    let id = web.0.db.write_after(create).await?;
    Ok(Json(IssueCreated { id: id.into() }))
}

async fn act(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Body(action): Body<IssueAction>,
) -> Result<StatusCode, ApiError> {
    let id = IssueId::from(id);
    let after = |(_, after)| after;
    match action {
        IssueAction::Comment { text, files } => {
            let files = attachments(&web, files).await?;
            web.change(move |board, tx| board.comment(tx, &Actor::User, id, text, files).map(after)).await
        }
        IssueAction::Edit(edit) => {
            let patch = Patch {
                title: edit.title,
                description: edit.description,
                status: edit.status,
                priority: edit.priority,
                owner: edit.owner.map(|id| agent_id(&id)).transpose()?,
                assignee: edit.assignee.map(TryInto::try_into).transpose()?,
                upstream: edit.upstream.map(ids),
            };
            web.change(move |board, tx| board.update(tx, &Actor::User, id, patch, None).map(after)).await
        }
        IssueAction::Approve => web.change(move |board, tx| board.approve(tx, id).map(after)).await,
        IssueAction::SendBack { reason } => {
            web.change(move |board, tx| board.send_back(tx, id, reason).map(after)).await
        }
        IssueAction::Start => web.change(move |board, tx| board.start(tx, id).map(after)).await,
        IssueAction::Stop { status, message } => {
            let halt = Halt::new(status, message)?;
            let halted = web.0.board.halt(&Actor::User, id).await?;
            web.change(move |board, tx| board.halted(tx, &Actor::User, halted, halt).map(after)).await
        }
        IssueAction::ReplaceSession { session } => {
            let old: SessionId = session_id(&session)?;
            web.change(move |board, tx| board.replace_session(tx, id, old)).await
        }
        IssueAction::Delete => web.change(move |board, tx| board.remove(tx, id)).await,
    }
}

impl Web {
    async fn change(
        &self,
        work: impl FnOnce(&Board, &Transaction) -> anyhow::Result<After> + Send + 'static,
    ) -> Result<StatusCode, ApiError> {
        let board = self.0.board.clone();
        self.0.db.write_after(move |tx| Ok(((), work(&board, tx)?))).await?;
        Ok(StatusCode::NO_CONTENT)
    }
}
