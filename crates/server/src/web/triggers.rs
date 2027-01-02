//! 触发器页的接口。

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::post};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::view::{self, Who};
use super::{ApiError, Body, Web, agent_id};
use crate::agents;
use crate::triggers::{self, Fault, Fired, How, New, Patch, Phase, TriggerId};

#[derive(Debug, Serialize, TS)]
pub struct Trigger {
    pub id: String,
    pub name: String,
    pub agent: Who,
    pub prompt: String,
    pub how: How,
    pub phase: Phase,
    /// 上一次开的会话还没做完：定时的到点跳过，一次性的等它，常驻流的事件攒着
    pub held: bool,
    pub last_session: Option<String>,
    /// Unix 毫秒
    #[ts(type = "number | null")]
    pub last_fired: Option<i64>,
    pub fault: Option<Fault>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewTrigger {
    pub name: String,
    pub agent: String,
    pub prompt: String,
    pub how: How,
    pub enabled: bool,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerAction {
    Edit(TriggerEdit),
    /// 立即运行一次
    Run,
    Delete,
}

/// 只改给出的。
#[derive(Debug, Deserialize, TS)]
#[ts(optional_fields)]
pub struct TriggerEdit {
    name: Option<String>,
    prompt: Option<String>,
    how: Option<How>,
    enabled: Option<bool>,
}

/// 做完之后。
#[derive(Debug, Default, Serialize, TS)]
pub struct TriggerDone {
    /// 立即运行开的会话
    pub session: Option<String>,
    /// 立即运行了却没开会话，为什么
    pub quiet: Option<String>,
}

pub fn routes() -> Router<Web> {
    Router::new().route("/triggers", get(list).post(create)).route("/triggers/{id}", post(act))
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<Trigger>>, ApiError> {
    let triggers = web.0.triggers.clone();
    let list = move |tx: &Transaction| {
        let names = agents::names(tx)?;
        let line = |t: triggers::Trigger| -> anyhow::Result<Trigger> {
            Ok(Trigger {
                held: triggers::held(tx, &t)?,
                id: t.id.to_string(),
                name: t.name,
                agent: view::who(t.agent, names.get(&t.agent).cloned().unwrap_or_default()),
                prompt: t.prompt,
                how: t.how,
                phase: t.phase,
                last_session: t.last_session.map(|id| id.to_string()),
                last_fired: t.last_fired,
                fault: t.fault,
            })
        };
        triggers.all(tx)?.into_iter().map(line).collect()
    };
    Ok(Json(web.0.db.read(list).await?))
}

async fn create(State(web): State<Web>, Body(new): Body<NewTrigger>) -> Result<Json<TriggerDone>, ApiError> {
    let NewTrigger { name, agent, prompt, how, enabled } = new;
    let (triggers, agent) = (web.0.triggers.clone(), agent_id(&agent)?);
    let create = move |tx: &Transaction| triggers.create(tx, New { name, agent, prompt, how, enabled });
    web.0.db.write_after(create).await?;
    Ok(Json(TriggerDone::default()))
}

async fn act(
    State(web): State<Web>,
    Path(id): Path<String>,
    Body(action): Body<TriggerAction>,
) -> Result<Json<TriggerDone>, ApiError> {
    let gone = |_| ApiError::new(axum::http::StatusCode::NOT_FOUND, "没有这个触发器");
    let (triggers, id) = (web.0.triggers.clone(), id.parse::<TriggerId>().map_err(gone)?);
    Ok(Json(match action {
        TriggerAction::Edit(TriggerEdit { name, prompt, how, enabled }) => {
            let patch = Patch { name, prompt, how, enabled };
            web.0.db.write_after(move |tx| triggers.update(tx, id, patch)).await?;
            TriggerDone::default()
        }
        TriggerAction::Run => {
            let attempt = triggers.try_now(id).await?;
            match web.0.db.write_after(move |tx| triggers.run(tx, attempt)).await? {
                Fired::Started(session) => TriggerDone { session: Some(session.to_string()), quiet: None },
                Fired::Quiet(why) => TriggerDone { session: None, quiet: Some(why.into()) },
                Fired::Missed(why) => return Err(ApiError::new(axum::http::StatusCode::CONFLICT, why)),
            }
        }
        TriggerAction::Delete => {
            web.0.db.write_after(move |tx| Ok(((), triggers.remove(tx, id)?))).await?;
            TriggerDone::default()
        }
    }))
}
