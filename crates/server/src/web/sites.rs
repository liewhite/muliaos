//! agent 写的网页：列出、给链接，和凭链接打开。

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::raw::{self, Source};
use super::view::{self, Who};
use super::{ApiError, Body, Web, agent_id};
use crate::db::now;
use crate::sites::{self, Ticket, Until};
use crate::workspace::browse::BrowseError;

/// 一个 agent 的页面。一个都没有的不列。
#[derive(Debug, Serialize, TS)]
pub struct AgentSites {
    pub agent: Who,
    /// 最近改过的在前
    pub sites: Vec<Site>,
    /// 为什么现在看不到它有哪些
    pub error: Option<String>,
}

#[derive(Debug, Serialize, TS)]
pub struct Site {
    pub name: String,
    /// Unix 毫秒
    #[ts(type = "number | null")]
    pub modified: Option<i64>,
}

/// 要一个链接。
#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SiteShare {
    pub agent: String,
    pub site: String,
    pub lasts: SiteLasts,
}

/// 链接多久有效。
#[derive(Debug, Clone, Copy, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SiteLasts {
    Hour,
    Day,
    Month,
    Forever,
}

impl SiteLasts {
    fn until(self) -> Until {
        let hours = match self {
            Self::Hour => 1,
            Self::Day => 24,
            Self::Month => 30 * 24,
            Self::Forever => return Until::Forever,
        };
        Until::At(now() / 1000 + hours * 3600)
    }
}

#[derive(Debug, Serialize, TS)]
pub struct SiteLink {
    /// 从 `/` 开始，前面接上本站的地址
    pub url: String,
}

pub fn routes() -> Router<Web> {
    Router::new().route("/sites", get(list)).route("/sites/link", post(link))
}

/// 不要登录，凭签名。
pub fn raw_routes() -> Router<Web> {
    Router::new().route("/site/{agent}/{site}/{ticket}/{*file}", get(open))
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<AgentSites>>, ApiError> {
    let mut all = Vec::new();
    for (agent, found) in web.0.sites.all().await? {
        let (mut found, error) = match found {
            Ok(found) => (found, None),
            Err(e @ (BrowseError::Offline(_) | BrowseError::Refused(_))) => (Vec::new(), Some(e.to_string())),
            Err(BrowseError::Internal(e)) => return Err(e.into()),
        };
        if found.is_empty() && error.is_none() {
            continue;
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.modified));
        let site = |f: sites::Found| Site { name: f.site.name().into(), modified: f.modified };
        let agent = view::who(agent.id, agent.config.name);
        all.push(AgentSites { agent, sites: found.into_iter().map(site).collect(), error });
    }
    Ok(Json(all))
}

async fn link(
    State(web): State<Web>,
    Body(SiteShare { agent, site, lasts }): Body<SiteShare>,
) -> Result<Json<SiteLink>, ApiError> {
    let Some(site) = sites::Site::new(agent_id(&agent)?, site) else {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "页面名不对"));
    };
    let Ticket(ticket) = web.0.sites.sign(&site, lasts.until()).await?;
    let name = raw::escape(site.name());
    Ok(Json(SiteLink { url: format!("/site/{}/{name}/{ticket}/index.html", site.agent()) }))
}

async fn open(
    State(web): State<Web>,
    Path((agent, site, ticket, file)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let gone = || say(StatusCode::NOT_FOUND, "页面不存在，或者链接已经过期");
    let Some(site) = agent.parse().ok().and_then(|agent| sites::Site::new(agent, site)) else { return gone() };
    let sent = async {
        let Some(tree) = web.0.sites.open(&site, &Ticket(ticket)).await? else { return Ok(None) };
        let about = raw::site(&file);
        raw::send(Source::Remote { tree, path: file }, &headers, about).await.map(Some)
    };
    match sent.await {
        Ok(Some(response)) => response,
        // 看得到的人不一定是用户，不说里面的情况
        Ok(None) | Err(BrowseError::Refused(_)) => gone(),
        Err(BrowseError::Offline(_)) => say(StatusCode::SERVICE_UNAVAILABLE, "页面所在的机器现在不在线，稍后再试"),
        Err(BrowseError::Internal(e)) => {
            tracing::error!("could not open a page: {e:#}");
            say(StatusCode::INTERNAL_SERVER_ERROR, "平台内部出错，详情见日志")
        }
    }
}

fn say(status: StatusCode, text: &'static str) -> Response {
    (status, raw::site(".txt"), text).into_response()
}
