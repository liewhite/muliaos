//! 管理客户端机器的接口。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::view::{self, Who};
use super::{ApiError, Body, Web};
use crate::{agents, execution};

#[derive(Debug, Serialize, TS)]
pub struct ClientMachine {
    pub id: String,
    pub name: String,
    pub online: bool,
    /// 什么系统；没连上过就不知道
    pub system: Option<String>,
    /// 最近一次连上的时间，Unix 毫秒；没连上过就没有
    #[ts(type = "number | null")]
    pub connected_at: Option<i64>,
    /// 工作目录在这里的 agent
    pub agents: Vec<Who>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewClient {
    pub name: String,
}

#[derive(Debug, Serialize, TS)]
pub struct ClientToken {
    /// 只在这里出现一次，库里只存哈希
    pub token: String,
}

pub fn routes() -> Router<Web> {
    Router::new().route("/clients", get(list).post(create)).route("/clients/{id}/remove", post(remove))
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<ClientMachine>>, ApiError> {
    let load = |tx: &Transaction| Ok((execution::clients(tx)?, agents::all(tx)?));
    let (clients, agents) = web.0.db.read(load).await?;
    let client = |c: execution::Client| ClientMachine {
        online: web.0.execution.is_online(c.id),
        system: c.machine.map(|m| format!("{} {}", m.os, m.arch)),
        connected_at: c.connected_at,
        agents: agents
            .iter()
            .filter(|a| a.config.workspace.client == c.id)
            .map(|a| view::who(a.id, a.config.name.clone()))
            .collect(),
        id: c.id.to_string(),
        name: c.name,
    };
    Ok(Json(clients.into_iter().map(client).collect()))
}

async fn create(
    State(web): State<Web>,
    Body(NewClient { name }): Body<NewClient>,
) -> Result<Json<ClientToken>, ApiError> {
    let (_, token) = execution::add_client(&web.0.db, &name).await?;
    Ok(Json(ClientToken { token }))
}

async fn remove(State(web): State<Web>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    let gone = |_| ApiError::new(StatusCode::NOT_FOUND, "没有这个客户端");
    web.0.execution.remove_client(id.parse().map_err(gone)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
