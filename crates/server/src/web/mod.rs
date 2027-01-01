//! 对网页的 HTTP 接口。只做转换：登录、取数据、发消息、推变化；事情都由各领域做。

mod access;
mod agents;
mod clients;
mod feed;
mod files;
mod issues;
mod library;
mod login;
mod raw;
mod sites;
mod triggers;
mod view;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::Platform;
use crate::agents::{self as crew, AgentId};
use crate::board::Board;
use crate::db::Db;
use crate::execution::Execution;
use crate::refused::Refused;
use crate::roster::Roster;
use crate::sessions::{Mail, SessionError, SessionId, Sessions, Source};
use crate::sites::Sites;
use crate::triggers::Triggers;
use crate::vault::Vault;
use view::{Agent, Created, Line, NewSession, Overview, Say};

pub const SCHEMA: crate::db::Schema = crate::db::Schema { domain: "web", steps: &[include_str!("schema.sql")] };

/// 配置文件的 `[web]`。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// 登录密码；改了它，登录着的设备全部失效
    password: String,
    /// 构建好的前端在哪个目录；不给就只有接口
    dir: Option<PathBuf>,
    /// 反向代理的地址或网段：只有它们写的 `X-Forwarded-For` 才信
    #[serde(default)]
    proxies: Vec<login::Network>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings").field("dir", &self.dir).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct Web(Arc<Inner>);

struct Inner {
    db: Db,
    sessions: Sessions,
    board: Board,
    triggers: Triggers,
    roster: Roster,
    vault: Vault,
    execution: Execution,
    sites: Sites,
    logins: login::Logins,
    dir: Option<PathBuf>,
}

/// 列表里最多多少个会话。
const LISTED: usize = 200;
/// 一条消息最多多少字节。
const MAX_MESSAGE: usize = 1 << 20;

/// 页面只能加载自己的东西：回复里的图片地址之类带不出数据。
const POLICY: &str = "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; \
                      object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

impl Web {
    pub fn new(
        db: Db,
        platform: &Platform,
        execution: &Execution,
        Settings { password, dir, proxies }: Settings,
    ) -> Result<Self> {
        ensure!(!password.is_empty(), "web.password must not be empty");
        if let Some(dir) = &dir {
            ensure!(dir.join("index.html").is_file(), "web.dir has no index.html: {}", dir.display());
        }
        let Platform { sessions, board, triggers, roster, vault, .. } = platform;
        let (sessions, board, triggers) = (sessions.clone(), board.clone(), triggers.clone());
        let (roster, vault, execution) = (roster.clone(), vault.clone(), execution.clone());
        let sites = Sites::new(db.clone(), execution.clone());
        let logins = login::Logins::new(password, proxies);
        Ok(Self(Arc::new(Inner { db, sessions, board, triggers, roster, vault, execution, sites, logins, dir })))
    }

    pub fn router(self) -> Router {
        let api = Router::new()
            .route("/overview", get(overview))
            .route("/sessions", post(create))
            .route("/sessions/{id}/messages", post(send))
            .route("/sessions/{id}/stop", post(stop))
            .route("/sessions/{id}/retry", post(retry))
            .merge(issues::routes())
            .merge(triggers::routes())
            .merge(agents::routes())
            .merge(library::routes())
            .merge(files::routes())
            .merge(sites::routes())
            .merge(clients::routes())
            .route("/events", get(events))
            .route_layer(middleware::from_fn_with_state(self.clone(), login::require))
            .route("/login", post(login::login))
            .route("/logout", post(login::logout))
            .layer(middleware::from_fn(login::same_origin))
            .fallback(async || ApiError::new(StatusCode::NOT_FOUND, "没有这个接口"))
            .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-store")));
        // 原样给出的文件有自己的内容安全策略，也不压缩：要能只取一段
        let raw = Router::new()
            .merge(files::raw_routes())
            .merge(library::raw_routes())
            .route_layer(middleware::from_fn_with_state(self.clone(), login::require))
            .layer(middleware::from_fn(login::same_origin))
            .merge(sites::raw_routes());
        let pages = Router::new().nest("/api", api);
        let pages = match &self.0.dir {
            // 前端自己分页面，认不得的地址都给它
            Some(dir) => pages.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")))),
            None => pages,
        };
        pages
            .layer(DefaultBodyLimit::max(MAX_MESSAGE))
            .layer(CompressionLayer::new())
            // 页面更新后马上用新的；没变时只是一次 304
            .layer(SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, HeaderValue::from_static("no-cache")))
            .layer(SetResponseHeaderLayer::overriding(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(POLICY),
            ))
            .layer(SetResponseHeaderLayer::overriding(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ))
            .merge(raw)
            .with_state(self)
    }
}

// ---- 出错 ----

/// 回给页面的错误：`{"error": "…"}`。
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(serde_json::json!({ "error": self.message }))).into_response()
    }
}

/// 拒绝的说原因；平台自己的错误记日志，页面上不说细节。
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast() {
            Ok(Refused(why)) => Self::new(StatusCode::BAD_REQUEST, why),
            Err(e) => {
                tracing::error!("a request failed: {e:#}");
                Self::new(StatusCode::INTERNAL_SERVER_ERROR, "平台内部出错，详情见日志")
            }
        }
    }
}

impl From<SessionError> for ApiError {
    fn from(e: SessionError) -> Self {
        match e {
            SessionError::NoSuchSession => Self::new(StatusCode::NOT_FOUND, "没有这个会话"),
            SessionError::NotFailed => Self::new(StatusCode::CONFLICT, "会话没有停在失败上，不用重试"),
            SessionError::Archived => Self::new(StatusCode::CONFLICT, "这个 agent 已经归档，不接新活"),
            SessionError::Internal(e) => e.into(),
        }
    }
}

/// 请求体的 JSON；读不了也照 [`ApiError`] 的样子说原因。
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match Json::from_request(request, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(ApiError::new(e.status(), "内容太长了，最多 1 MB"))
            }
            Err(e) => Err(ApiError::new(e.status(), e.body_text())),
        }
    }
}

// ---- 接口 ----

async fn overview(State(web): State<Web>) -> Result<Json<Overview>, ApiError> {
    let Inner { db, sessions, .. } = &*web.0;
    let load = |tx: &rusqlite::Transaction| Ok((crew::all(tx)?, crew::default_agent(tx)?));
    let (all, default) = db.read(load).await?;
    let line = |line: crate::sessions::Line| Line {
        id: line.id.to_string(),
        agent: line.agent.to_string(),
        agent_name: all.iter().find(|a| a.id == line.agent).map(|a| a.config.name.clone()).unwrap_or_default(),
        title: title(&line.first),
        state: line.state.into(),
        at: line.at,
    };
    let sessions = sessions.recent(LISTED).await?.into_iter().map(line).collect();
    let agents = all.into_iter().filter(|a| !a.archived).map(|crew::Agent { id, config, .. }| Agent {
        id: id.to_string(),
        name: config.name,
        description: config.description,
        team: config.team,
        default: default == Some(id),
    });
    Ok(Json(Overview { agents: agents.collect(), sessions }))
}

/// 第一行有字的，截短。
fn title(first: &str) -> String {
    let line = first.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("（空）");
    line.chars().take(80).collect()
}

fn mail(text: String) -> Result<Mail, ApiError> {
    if text.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "消息不能为空"));
    }
    Ok(Mail { source: Source::User, text })
}

async fn create(
    State(web): State<Web>,
    Body(NewSession { agent, text }): Body<NewSession>,
) -> Result<Json<Created>, ApiError> {
    let id = web.0.sessions.create(agent_id(&agent)?, None, mail(text)?).await?;
    Ok(Json(Created { id: id.to_string() }))
}

fn agent_id(id: &str) -> Result<AgentId, ApiError> {
    id.parse().map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "agent 的编号不对"))
}

fn session_id(id: &str) -> Result<SessionId, ApiError> {
    id.parse().map_err(|_| SessionError::NoSuchSession.into())
}

async fn send(
    State(web): State<Web>,
    Path(id): Path<String>,
    Body(Say { text }): Body<Say>,
) -> Result<StatusCode, ApiError> {
    web.0.sessions.send(session_id(&id)?, mail(text)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop(State(web): State<Web>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    web.0.sessions.stop(session_id(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn retry(State(web): State<Web>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    web.0.sessions.retry(session_id(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Watch {
    /// 在看哪个会话；连上就先推它的全部
    session: Option<String>,
}

async fn events(
    State(web): State<Web>,
    Query(Watch { session }): Query<Watch>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // 断线重连时浏览器自己带上的
    let from = headers.get("last-event-id").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
    let watch = session.map(|id| session_id(&id)).transpose()?.map(|id| (id, from));
    let (page, events) = mpsc::channel(8);
    tokio::spawn(async move {
        tokio::select! {
            () = feed::run(web.0.sessions.clone(), web.0.db.commits(), watch, page) => {}
            () = login::ended(&web, &headers) => {}
        }
    });
    let keep_alive = KeepAlive::new().interval(Duration::from_secs(15));
    // 有的反向代理会攒着不发
    Ok(([("x-accel-buffering", "no")], Sse::new(ReceiverStream::new(events)).keep_alive(keep_alive)).into_response())
}
