//! MCP server 的接口：配置、启停、试连。

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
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
    /// 有没有 OAuth 登录过，所有 agent 共用这份登录
    pub logged_in: bool,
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
    /// 删掉 OAuth 登录得到的凭据
    Logout,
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

/// 去哪里登录：让用户打开它，同意后回到平台。
#[derive(Debug, Serialize, TS)]
pub struct McpLogin {
    pub url: String,
}

/// 授权页带回来的。
#[derive(Debug, Deserialize)]
pub struct Back {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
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
        .route("/mcp/{name}/login", post(login))
}

/// 授权页重定向回来的是别的网站发起的跳转，所以不在 `/api` 的同源检查里；靠登录 cookie（SameSite=Lax 照样带）和
/// 只发给了这次登录的 `state` 认人。
pub fn back_routes() -> Router<Web> {
    Router::new().route(mcp::login::BACK, get(back))
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<McpServer>>, ApiError> {
    let list = |tx: &Transaction| {
        let names = agents::names(tx)?;
        let who = |id: AgentId| view::who(id, names.get(&id).cloned().unwrap_or_default());
        let logged_in = mcp::login::logged_in(tx)?;
        let line = |Server { name, owner, enabled, transport }| McpServer {
            logged_in: logged_in.contains(&name),
            name,
            owner: owner.map(who),
            enabled,
            transport,
        };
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
        McpAction::Logout => web.0.db.write(move |tx| mcp::login::forget(tx, &name)).await?,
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

/// 开始 OAuth 登录。回调回到用户现在打开平台用的地址（浏览器发来的 `Origin`）。
async fn login(
    State(web): State<Web>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Json<McpLogin>, ApiError> {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()).map(str::to_string) else {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "请求没有带 Origin，看不出回调该回到哪里"));
    };
    let server = name.clone();
    let Server { transport, .. } = web.0.db.read(move |tx| mcp::get(tx, &server)).await?;
    let Some(url) = transport.url() else {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "只有 HTTP 的 server 能在这里登录，本地进程的自己管登录"));
    };
    let url = web.0.mcp.logins.begin(&name, url, &origin).await?;
    Ok(Json(McpLogin { url }))
}

/// 授权页带着结果回来：成了回到 MCP 页面，没成说原因。
async fn back(State(web): State<Web>, Query(back): Query<Back>) -> Response {
    let Back { code, state, iss, error, error_description } = back;
    let failed = |why: String| {
        let text = format!("MCP 登录没有成功：{why}\n\n回到平台的「AI 资产 → MCP」可以重新点登录。");
        (StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response()
    };
    let (code, state) = match (code, state, error) {
        (_, _, Some(error)) => {
            return failed(format!("授权服务器答复 {error} {}", error_description.unwrap_or_default()));
        }
        (Some(code), Some(state), None) => (code, state),
        (_, _, None) => return failed("回调缺 code 或 state".to_string()),
    };
    match web.0.mcp.logins.finish(&state, &code, iss.as_deref()).await {
        Ok(_) => Redirect::to("/manage/mcp").into_response(),
        Err(e) => match e.downcast::<Refused>() {
            Ok(Refused(why)) => failed(why),
            Err(e) => ApiError::from(e).into_response(),
        },
    }
}
