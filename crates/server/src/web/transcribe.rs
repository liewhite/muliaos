//! 语音输入的接口。

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Json, Router, routing::get};
use serde::Serialize;
use ts_rs::TS;

use super::{ApiError, Web};

/// 能不能用语音输入。
#[derive(Debug, Serialize, TS)]
pub struct Voice {
    pub available: bool,
}

#[derive(Debug, Serialize, TS)]
pub struct Speech {
    pub text: String,
}

/// `max_bytes`：一段录音最多多大。
pub fn routes(max_bytes: usize) -> Router<Web> {
    Router::new().route("/transcribe", get(available).post(transcribe)).layer(DefaultBodyLimit::max(max_bytes))
}

async fn available(State(web): State<Web>) -> Json<Voice> {
    Json(Voice { available: web.0.transcriber.is_some() })
}

/// 请求体就是录音，content-type 说是什么格式。
async fn transcribe(
    State(web): State<Web>,
    headers: HeaderMap,
    audio: Result<Bytes, BytesRejection>,
) -> Result<Json<Speech>, ApiError> {
    let Some(transcriber) = &web.0.transcriber else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "没有配置语音转写"));
    };
    let audio = audio.map_err(|e| ApiError::new(e.status(), "录音太长，或者没传完"))?;
    let kind = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    Ok(Json(Speech { text: transcriber.transcribe(&audio, kind).await? }))
}
