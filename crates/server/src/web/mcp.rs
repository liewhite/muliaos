//! MCP server 的接口：配置、启停、试连。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::view::{self, Who};
use super::{ApiError, Body, Web, agent_id};
use crate::agents::{self, AgentId};
use crate::mcp::{self, Offers, Server, Transport};
use crate::refused::Refused;

#[derive(Debug, Serialize, TS)]
pub struct McpServer {
    pub name: String,
    /// 没有就是平台的，按规则给谁用
    pub owner: Option<Who>,
    pub enabled: bool,
    pub transport: Transport,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewMcpServer {
    pub name: String,
    /// agent 编号；null 是平台的
    pub owner: Option<String>,
    pub enabled: bool,
    pub transport: Transport,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpAction {
    Edit(McpEdit),
    Delete,
}

/// 只改给出的。
#[derive(Debug, Deserialize, TS)]
#[ts(optional_fields)]
pub struct McpEdit {
    /// agent 编号；空的是平台的
    owner: Option<String>,
    enabled: Option<bool>,
    transport: Option<Transport>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct McpTry {
    /// 以哪个 agent 的身份：用它的工作目录和它能用的 secret
    pub agent: String,
}

/// 连上了看到的。
#[derive(Debug, Serialize, TS)]
pub struct McpFound {
    pub tools: Vec<McpToolLine>,
    /// 哪些工具用不了、为什么
    pub problems: Vec<String>,
}

#[derive(Debug, Serialize, TS)]
pub struct McpToolLine {
    pub name: String,
    pub description: String,
}

pub fn routes() -> Router<Web> {
    Router::new()
        .route("/mcp", get(list).post(create))
        .route("/mcp/{name}", post(act))
        .route("/mcp/{name}/try", post(try_out))
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<McpServer>>, ApiError> {
    let list = |tx: &Transaction| {
        let names = agents::names(tx)?;
        let who = |id: AgentId| view::who(id, names.get(&id).cloned().unwrap_or_default());
        let line =
            |Server { name, owner, enabled, transport }| McpServer { name, owner: owner.map(who), enabled, transport };
        Ok(mcp::all(tx)?.into_iter().map(line).collect())
    };
    Ok(Json(web.0.db.read(list).await?))
}

async fn create(State(web): State<Web>, Body(new): Body<NewMcpServer>) -> Result<StatusCode, ApiError> {
    let NewMcpServer { name, owner, enabled, transport } = new;
    let server = Server { name, owner: owner.as_deref().map(agent_id).transpose()?, enabled, transport };
    web.0.db.write(move |tx| mcp::create(tx, &server)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn act(
    State(web): State<Web>,
    Path(name): Path<String>,
    Body(action): Body<McpAction>,
) -> Result<StatusCode, ApiError> {
    match action {
        McpAction::Edit(McpEdit { owner, enabled, transport }) => {
            let owner = match owner.as_deref() {
                None => None,
                Some("") => Some(None),
                Some(id) => Some(Some(agent_id(id)?)),
            };
            let edit = move |tx: &Transaction| {
                let before = mcp::get(tx, &name)?;
                let server = Server {
                    owner: owner.unwrap_or(before.owner),
                    enabled: enabled.unwrap_or(before.enabled),
                    transport: transport.unwrap_or(before.transport),
                    name,
                };
                mcp::update(tx, &server)
            };
            web.0.db.write(edit).await?;
        }
        McpAction::Delete => web.0.db.write(move |tx| mcp::remove(tx, &name)).await?,
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 停用着也能试。
async fn try_out(
    State(web): State<Web>,
    Path(name): Path<String>,
    Body(McpTry { agent }): Body<McpTry>,
) -> Result<Json<McpFound>, ApiError> {
    match web.0.mcp.look(agent_id(&agent)?, &name, &web.0.execution).await? {
        Ok(Offers { tools, problems }) => {
            let line = |o: mcp::Offer| McpToolLine { name: o.tool.name, description: o.tool.description };
            Ok(Json(McpFound { tools: tools.into_iter().map(line).collect(), problems }))
        }
        Err(Refused(why)) => Err(ApiError::new(StatusCode::BAD_REQUEST, why)),
    }
}
