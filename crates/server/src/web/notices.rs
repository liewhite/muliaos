//! 通知页、推送订阅的接口。

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router, routing::get, routing::post};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{ApiError, Body, Web, login};
use crate::db::After;
use crate::notices::{self, Device, Received, Target};

/// 通知页最多列多少条。
const LISTED: usize = 100;

#[derive(Debug, Serialize, TS)]
pub struct Notice {
    #[ts(type = "number")]
    pub id: i64,
    /// Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
    pub title: String,
    pub body: String,
    pub target: Target,
    pub unread: bool,
}

/// 哪些看过了。
#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadNotices {
    /// 打开了这个页面
    Opened { target: Target },
    /// 编号不大于它的全部
    Through {
        #[ts(type = "number")]
        id: i64,
    },
}

#[derive(Debug, Serialize, TS)]
pub struct PushKey {
    /// 浏览器订阅时要的；服务端没配置推送就没有
    pub key: Option<String>,
}

pub fn routes() -> Router<Web> {
    Router::new()
        .route("/notices", get(list))
        .route("/notices/read", post(read))
        .route("/push/key", get(key))
        .route("/push/devices", post(register))
        .route("/push/test", post(test))
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<Notice>>, ApiError> {
    let notices = web.0.notices.clone();
    let line = |Received { id, at, unread, notice: notices::Notice { title, body, target, review: _ } }| Notice {
        id,
        at,
        title,
        body,
        target,
        unread,
    };
    let list = web.0.db.read(move |tx| notices.recent(tx, LISTED)).await?;
    Ok(Json(list.into_iter().map(line).collect()))
}

/// 回的是现在角标上的数。
async fn read(State(web): State<Web>, Body(which): Body<ReadNotices>) -> Result<Json<i64>, ApiError> {
    let notices = web.0.notices.clone();
    let read = move |tx: &Transaction| {
        match which {
            ReadNotices::Opened { target } => notices.read(tx, &target)?,
            ReadNotices::Through { id } => notices.read_through(tx, id)?,
        }
        notices.badge(tx)
    };
    Ok(Json(web.0.db.write(read).await?))
}

async fn key(State(web): State<Web>) -> Result<Json<PushKey>, ApiError> {
    Ok(Json(PushKey { key: web.0.notices.push_key().await? }))
}

async fn register(
    State(web): State<Web>,
    headers: HeaderMap,
    Body(device): Body<Device>,
) -> Result<StatusCode, ApiError> {
    let login = login::current(&headers).ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "没有登录"))?;
    let notices = web.0.notices.clone();
    web.0.db.write(move |tx| notices.register(tx, device, &login)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn test(State(web): State<Web>) -> Result<StatusCode, ApiError> {
    let notices = web.0.notices.clone();
    let notice = notices::Notice {
        title: "测试通知".into(),
        body: "设备上看得到这条，推送就通了。".into(),
        target: Target::Inbox,
        review: false,
    };
    let send = move |tx: &Transaction| -> anyhow::Result<((), After)> { Ok(((), notices.send(tx, notice)?)) };
    web.0.db.write_after(send).await?;
    Ok(StatusCode::NO_CONTENT)
}
