//! 附件：上传、看、下载。

use axum::Json;
use axum::Router;
use axum::body::Body as Content;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::view::{Attached, File};
use super::{ApiError, Web};
use crate::files::{self, parse_hash};

pub fn routes() -> Router<Web> {
    // 多大由文件领域管，边收边写盘
    let upload = post(upload).layer(DefaultBodyLimit::disable());
    Router::new().route("/files", upload).route("/files/{hash}", get(download))
}

#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

async fn upload(
    State(web): State<Web>,
    Query(Named { name }): Query<Named>,
    content: Content,
) -> Result<Json<File>, ApiError> {
    Ok(Json(web.0.files.put(&name, content.into_data_stream()).await?.into()))
}

async fn download(
    State(web): State<Web>,
    Path(hash): Path<String>,
    Query(Named { name }): Query<Named>,
    request: Request,
) -> Result<Response, ApiError> {
    let file = web.0.files.find(parse_hash(&hash)?, &name).await?;
    // 内容不可信：只有这几种在页面里直接显示，其余只给下载
    let shown = file.is_image()
        || ["video/", "audio/"].iter().any(|kind| file.mime.starts_with(kind))
        || file.mime == "application/pdf";
    let (mime, how) = if shown { (file.mime.as_str(), "inline") } else { ("application/octet-stream", "attachment") };
    let mime = mime.parse().map_err(anyhow::Error::from)?;
    // 支持分段取：iOS 放视频要
    let served = ServeFile::new_with_mime(web.0.files.path(file.hash), &mime).oneshot(request).await;
    let mut response = served.map_err(|e| ApiError::from(anyhow::Error::from(e)))?.into_response();
    let named = format!("{how}; filename*=UTF-8''{}", percent(&file.name));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&named).map_err(anyhow::Error::from)?);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable"));
    Ok(response)
}

fn percent(name: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._".contains(&b);
    name.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

/// 页面说的附件，在这里核对。
pub async fn attachments(web: &Web, sent: Vec<Attached>) -> Result<Vec<files::File>, ApiError> {
    if sent.len() > MOST {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("一次最多 {MOST} 个附件")));
    }
    let mut all = Vec::new();
    for Attached { hash, name } in sent {
        all.push(web.0.files.find(parse_hash(&hash)?, &name).await?);
    }
    Ok(all)
}

const MOST: usize = 20;
