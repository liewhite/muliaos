//! 看 agent 的工作目录。

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Json, Router, routing::get};
use muliao_protocol::{DirEntry, EntryKind, Listing};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::raw::{self, Source};
use super::{ApiError, Web, agent_id};
use crate::workspace::browse::{BrowseError, Tree};

#[derive(Debug, Serialize, TS)]
pub struct Folder {
    /// 目录在前，各按名字
    pub entries: Vec<FolderEntry>,
    /// 太多了，还有多少没列
    #[ts(type = "number")]
    pub omitted: u64,
}

#[derive(Debug, Serialize, TS)]
pub struct FolderEntry {
    pub name: String,
    pub kind: FolderEntryKind,
    /// Unix 毫秒
    #[ts(type = "number | null")]
    pub modified: Option<i64>,
}

#[derive(Debug, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FolderEntryKind {
    Dir,
    File {
        #[ts(type = "number")]
        size: u64,
    },
    /// 打不开的
    Other,
}

impl From<DirEntry> for FolderEntry {
    fn from(DirEntry { name, kind, modified }: DirEntry) -> Self {
        let kind = match kind {
            EntryKind::Dir => FolderEntryKind::Dir,
            EntryKind::File { size } => FolderEntryKind::File { size },
            EntryKind::Other => FolderEntryKind::Other,
        };
        Self { name, kind, modified }
    }
}

impl From<BrowseError> for ApiError {
    fn from(e: BrowseError) -> Self {
        match e {
            BrowseError::Offline(_) => Self::new(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
            BrowseError::Refused(why) => Self::new(StatusCode::NOT_FOUND, format!("打不开：{why}")),
            BrowseError::Internal(e) => e.into(),
        }
    }
}

pub fn routes() -> Router<Web> {
    Router::new().route("/agents/{id}/files", get(list))
}

/// 原样给文件的，头由它自己定。
pub fn raw_routes() -> Router<Web> {
    Router::new().route("/api/agents/{id}/file", get(file))
}

/// 工作目录里的哪个；空的是工作目录自己。
#[derive(Deserialize)]
struct At {
    #[serde(default)]
    path: String,
    #[serde(default)]
    download: bool,
}

async fn tree(web: &Web, id: &str) -> Result<Tree, ApiError> {
    Ok(Tree::open(&web.0.db, &web.0.execution, agent_id(id)?, String::new()).await?)
}

async fn list(
    State(web): State<Web>,
    Path(id): Path<String>,
    Query(At { path, .. }): Query<At>,
) -> Result<Json<Folder>, ApiError> {
    match tree(&web, &id).await?.list(&path).await? {
        Some(Listing { entries, omitted }) => {
            Ok(Json(Folder { entries: entries.into_iter().map(Into::into).collect(), omitted }))
        }
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "没有这个目录")),
    }
}

async fn file(
    State(web): State<Web>,
    Path(id): Path<String>,
    Query(At { path, download }): Query<At>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let about = raw::untrusted(&path, download);
    Ok(raw::send(Source::Remote { tree: tree(&web, &id).await?, path }, &headers, about).await?)
}
