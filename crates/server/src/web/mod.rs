//! 对网页的 HTTP 接口。只做转换：登录、取数据、发消息、推变化；事情都由各领域做。

mod access;
mod agents;
mod clients;
mod feed;
mod files;
mod history;
mod issues;
mod library;
mod login;
mod mcp;
mod models;
mod notices;
mod raw;
mod sites;
mod transcribe;
mod triggers;
mod view;
mod workspace;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router, middleware};
use base64::prelude::{BASE64_STANDARD, Engine};
use rusqlite::Transaction;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::Platform;
use crate::agents::{self as crew, AgentId};
use crate::board::{Board, Pending};
use crate::db::Db;
use crate::execution::Execution;
use crate::files::Files;
use crate::history::History;
use crate::mcp::Mcp;
use crate::models::Models;
use crate::notices::Notices;
use crate::refuse;
use crate::refused::Refused;
use crate::roster::Roster;
use crate::sessions::{self, Asked, Mail, SessionError, SessionId, Sessions};
use crate::sites::Sites;
use crate::text::title;
use crate::tools::{Ask, Card, CardReply};
use crate::transcribe::{self as speech, Transcriber};
use crate::triggers::Triggers;
use crate::vault::{self, Vault};
use view::{Agent, AnswerCard, Created, Line, NewSession, Overview, Reply, Say, ToSign};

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
    files: Files,
    notices: Notices,
    history: History,
    models: Models,
    mcp: Mcp,
    roster: Roster,
    vault: Vault,
    execution: Execution,
    sites: Sites,
    transcriber: Option<Transcriber>,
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
        transcription: Option<speech::Settings>,
    ) -> Result<Self> {
        ensure!(!password.is_empty(), "web.password must not be empty");
        if let Some(dir) = &dir {
            ensure!(dir.join("index.html").is_file(), "web.dir has no index.html: {}", dir.display());
        }
        let Platform { sessions, board, triggers, notices, history, files, models, mcp, roster, vault, .. } = platform;
        let inner = Inner {
            sites: Sites::new(db.clone(), execution.clone()),
            db,
            sessions: sessions.clone(),
            board: board.clone(),
            triggers: triggers.clone(),
            files: files.clone(),
            notices: notices.clone(),
            history: history.clone(),
            models: models.clone(),
            mcp: mcp.clone(),
            roster: roster.clone(),
            vault: vault.clone(),
            execution: execution.clone(),
            transcriber: transcription.map(Transcriber::new).transpose()?,
            logins: login::Logins::new(password, proxies),
            dir,
        };
        Ok(Self(Arc::new(inner)))
    }

    pub fn router(self) -> Router {
        let api = Router::new()
            .route("/overview", get(overview))
            .route("/sessions", post(create))
            .route("/sessions/{id}/messages", post(send))
            .route("/sessions/{id}/stop", post(stop))
            .route("/sessions/{id}/retry", post(retry))
            .route("/sessions/{id}/answer", post(answer))
            .route("/sessions/{id}/to_sign", get(to_sign))
            .route("/sessions/{id}/compact", post(compact))
            .route("/sessions/{id}", delete(remove))
            .merge(files::routes())
            .merge(issues::routes())
            .merge(triggers::routes())
            .merge(notices::routes())
            .merge(history::routes())
            .merge(models::routes())
            .merge(mcp::routes())
            .merge(transcribe::routes(self.0.transcriber.as_ref().map_or(0, Transcriber::max_bytes)))
            .merge(agents::routes())
            .merge(library::routes())
            .merge(workspace::routes())
            .merge(sites::routes())
            .merge(clients::routes())
            .route("/events", get(events))
            .route_layer(middleware::from_fn_with_state(self.clone(), login::require))
            .route("/login", post(login::login))
            .route("/logout", post(login::logout))
            .layer(middleware::from_fn(login::same_origin))
            .fallback(async || ApiError::new(StatusCode::NOT_FOUND, "没有这个接口"))
            .layer(SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, HeaderValue::from_static("no-store")));
        // 原样给出的文件有自己的内容安全策略，也不压缩：要能只取一段
        let raw = Router::new()
            .merge(workspace::raw_routes())
            .merge(library::raw_routes())
            .route_layer(middleware::from_fn_with_state(self.clone(), login::require))
            .layer(middleware::from_fn(login::same_origin))
            .merge(mcp::back_routes().route_layer(middleware::from_fn_with_state(self.clone(), login::require)))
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
            SessionError::Busy => Self::new(StatusCode::CONFLICT, "它还在做事，先停止再删除"),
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
    let Inner { db, sessions, notices, models, board, .. } = &*web.0;
    let default_model = models.default_model();
    let (notices, board) = (notices.clone(), board.clone());
    let look = move |tx: &Transaction| {
        let crew = (crew::all(tx)?, crew::default_agent(tx)?);
        Ok((crew, sessions::cards(tx)?, board.pending(tx)?, notices.badge(tx)?, notices.unread(tx)?))
    };
    let ((all, default), cards, pending, badge, unread) = db.read(look).await?;
    let names: HashMap<_, _> = all.iter().map(|a| (a.id, a.config.name.clone())).collect();
    let sessions = sessions.recent(LISTED).await?.into_iter().map(|l| line(&all, l)).collect();
    let agents = all.into_iter().filter(|a| !a.archived).map(|crew::Agent { id, config, .. }| Agent {
        id: id.to_string(),
        name: config.name,
        description: config.description,
        team: config.team,
        default: default == Some(id),
        model: config.model.as_ref().unwrap_or(default_model).to_string(),
    });
    let todo = |(Asked { session, agent, entry, position, at, .. }, card): (Asked, Card)| view::Todo {
        session: SessionId::to_string(&session),
        agent_name: names.get(&agent).cloned().unwrap_or_default(),
        item: entry,
        position,
        mark: card.mark(),
        card,
        at,
    };
    let todos = cards.into_iter().map(todo).collect();
    let handed = |Pending { issue, wanted, handed }: Pending| {
        let (by, at, said) = match handed {
            Some((actor, at, said)) => (actor.agent().and_then(|a| names.get(&a).cloned()), at, Some(said)),
            None => (None, issue.updated_at, None),
        };
        view::Handed { id: issue.id.into(), title: issue.title, wanted: wanted.into(), by, said, at }
    };
    let handed = pending.into_iter().map(handed).collect();
    Ok(Json(Overview { agents: agents.collect(), sessions, todos, handed, badge, unread }))
}

fn line(agents: &[crew::Agent], line: crate::sessions::Line) -> Line {
    Line {
        id: line.id.to_string(),
        agent: line.agent.to_string(),
        agent_name: agents.iter().find(|a| a.id == line.agent).map(|a| a.config.name.clone()).unwrap_or_default(),
        title: title(&line.first),
        from: line.from,
        model: line.model.map(|m| m.to_string()),
        state: line.state.into(),
        at: line.at,
    }
}

async fn mail(web: &Web, text: String, sent: Vec<view::Attached>) -> Result<Mail, ApiError> {
    if text.trim().is_empty() && sent.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "消息不能为空"));
    }
    Ok(Mail { attachments: files::attachments(web, sent).await?, ..Mail::user(text) })
}

async fn create(
    State(web): State<Web>,
    Body(NewSession { agent, text, files, model }): Body<NewSession>,
) -> Result<Json<Created>, ApiError> {
    let (agent, mail) = (agent_id(&agent)?, mail(&web, text, files).await?);
    let model = match model {
        Some(model) => Some(web.0.models.check(&model).await.map_err(anyhow::Error::new)?),
        None => None,
    };
    let id = web.0.sessions.create(agent, model, mail).await?;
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
    Body(Say { text, files }): Body<Say>,
) -> Result<StatusCode, ApiError> {
    web.0.sessions.send(session_id(&id)?, mail(&web, text, files).await?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop(State(web): State<Web>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    web.0.sessions.stop(session_id(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn answer(
    State(web): State<Web>,
    Path(id): Path<String>,
    Body(AnswerCard { item, position, mark, reply }): Body<AnswerCard>,
) -> Result<StatusCode, ApiError> {
    let vault = web.0.vault.clone();
    let signature = match &reply {
        Reply::Signed { signature, .. } => BASE64_STANDARD.decode(signature).unwrap_or_default(),
        Reply::Chosen { .. }
        | Reply::Approved { .. }
        | Reply::Declined { .. }
        | Reply::Secret { .. }
        | Reply::Unlocked { .. } => Vec::new(),
    };
    let settle = move |tx: &Transaction, asked: &Asked| {
        seen(asked, &mark)?;
        Ok(match reply {
            Reply::Chosen { answers } => CardReply::Chosen { answers },
            Reply::Approved { always } => CardReply::Approved { always },
            Reply::Declined { reason } => CardReply::Declined { reason },
            Reply::Secret { value } => vault.fill(tx, asked, value)?,
            Reply::Unlocked { values, minutes } => vault.unlock(tx, asked, values, minutes)?,
            Reply::Signed { at, .. } => vault.signed(asked, at, &signature)?,
        })
    };
    web.0.sessions.answer_with(session_id(&id)?, item, position, settle).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 签名卡上的内容要签哪些字节，base64。
async fn to_sign(
    State(web): State<Web>,
    Path(id): Path<String>,
    Query(ToSign { item, position, mark, at }): Query<ToSign>,
) -> Result<Json<String>, ApiError> {
    let id = session_id(&id)?;
    let to_sign = move |tx: &Transaction| {
        let asked = sessions::asked(tx, id, item, position)?;
        seen(&asked, &mark)?;
        vault::to_sign(&asked, at)
    };
    Ok(Json(BASE64_STANDARD.encode(web.0.db.read(to_sign).await?)))
}

/// 用户看着答的是不是现在这张卡。
fn seen(asked: &Asked, mark: &str) -> anyhow::Result<()> {
    match &asked.ask {
        Ask::User { card } if card.mark() == mark => Ok(()),
        Ask::User { .. } | Ask::Thread { .. } => refuse!("这张卡已经换成另一张了，看过新的再答"),
    }
}

async fn compact(State(web): State<Web>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    web.0.sessions.compact(session_id(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(State(web): State<Web>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    web.0.sessions.delete(session_id(&id)?).await?;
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
            () = feed::run(web.0.sessions.clone(), web.0.board.clone(), web.0.db.clone(), web.0.db.commits(), watch, page) => {}
            () = login::ended(&web, &headers) => {}
        }
    });
    let keep_alive = KeepAlive::new().interval(Duration::from_secs(15));
    // 有的反向代理会攒着不发
    Ok(([("x-accel-buffering", "no")], Sse::new(ReceiverStream::new(events)).keep_alive(keep_alive)).into_response())
}
