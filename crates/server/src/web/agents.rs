//! 管理 agent 和角色的接口。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::access::{self, Access, AccessItem};
use super::view::{self, Created, Who};
use super::{ApiError, Body, Web, agent_id};
use crate::agents::access::{Rule, Rules};
use crate::agents::{self, AgentId, Role};
use crate::db::After;
use crate::execution;
use crate::library::{self, Stale};
use crate::models::ModelRef;
use crate::refuse;
use crate::roster::{self, NewAgent, Patch};

/// 管理页上的一个 agent，归档的也在。
#[derive(Debug, Serialize, TS)]
pub struct AgentSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub team: Option<String>,
    pub archived: bool,
    /// 新会话默认选它
    pub default: bool,
    /// 用的模型 `<服务商>:<模型名>`，没配就是平台默认的
    pub model: String,
}

#[derive(Debug, Serialize, TS)]
pub struct AgentDetail {
    pub summary: AgentSummary,
    /// 没有就用默认的
    pub model: Option<String>,
    /// 工作目录在哪个客户端上；没有就是已经移除了
    pub client: Option<String>,
    pub workspace: String,
    /// base 之外的
    pub roles: Vec<String>,
    /// 自己额外的规则
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// 配置是哪一版，改的时候带上
    pub version: String,
    /// 最终能用什么
    pub access: Access,
}

/// 填表时能选什么。
#[derive(Debug, Serialize, TS)]
pub struct AgentChoices {
    pub clients: Vec<String>,
    /// base 之外的
    pub roles: Vec<String>,
    pub default_model: String,
    /// 规则可以指着的全部工具和资源
    pub items: Vec<AccessItem>,
}

/// 要是这样配置，最终能用什么。
#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AccessDraft {
    /// 改哪个 agent；新建的没有
    pub agent: Option<String>,
    pub roles: Vec<String>,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentAction {
    Edit {
        /// 看着哪一版改的
        version: String,
        change: Box<Patch>,
    },
    Archive {
        archived: bool,
    },
    /// 是不是新会话默认选的
    Default {
        default: bool,
    },
    Delete,
}

#[derive(Debug, Serialize, TS)]
pub struct RoleDetail {
    pub name: String,
    pub description: String,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// 是哪一版，改的时候带上
    pub version: String,
    /// 内置的不能删
    pub builtin: bool,
    /// 有这个角色的 agent；base 人人都有，不列
    pub users: Vec<Who>,
    /// 它给了什么
    pub access: Access,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewRole {
    pub name: String,
    pub description: String,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoleAction {
    Edit {
        /// 看着哪一版改的
        version: String,
        change: RoleEdit,
    },
    Delete,
}

/// 只改给出的。
#[derive(Debug, Deserialize, TS)]
#[ts(optional_fields)]
pub struct RoleEdit {
    description: Option<String>,
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
}

pub fn routes() -> Router<Web> {
    Router::new()
        .route("/agents", get(list).post(create))
        .route("/agents/choices", get(choices))
        .route("/agents/preview", post(preview))
        .route("/agents/{id}", get(detail).post(act))
        .route("/roles", get(roles).post(create_role))
        .route("/roles/preview", post(preview_role))
        .route("/roles/{name}", post(act_on_role))
}

/// 角色和规则是整个换掉的，所以要看着最新的改，不然会悄悄盖掉别处刚加的禁止。
fn version(config: &impl Serialize) -> anyhow::Result<String> {
    Ok(library::version(&serde_json::to_vec(config)?))
}

fn check(config: &impl Serialize, seen: &str) -> anyhow::Result<Result<(), Stale>> {
    Ok(if version(config)? == seen { Ok(()) } else { Err(Stale::Changed) })
}

fn texts(rules: &[Rule]) -> Vec<String> {
    rules.iter().map(|r| r.text().to_string()).collect()
}

fn summary(
    agents::Agent { id, archived, config }: &agents::Agent,
    default: Option<AgentId>,
    default_model: &ModelRef,
) -> AgentSummary {
    AgentSummary {
        model: config.model.as_ref().unwrap_or(default_model).to_string(),
        id: id.to_string(),
        name: config.name.clone(),
        description: config.description.clone(),
        team: config.team.clone(),
        archived: *archived,
        default: default == Some(*id),
    }
}

async fn list(State(web): State<Web>) -> Result<Json<Vec<AgentSummary>>, ApiError> {
    let default_model = web.0.models.default_model().clone();
    let list = move |tx: &Transaction| {
        let default = agents::default_agent(tx)?;
        Ok(agents::all(tx)?.iter().map(|agent| summary(agent, default, &default_model)).collect())
    };
    Ok(Json(web.0.db.read(list).await?))
}

async fn detail(State(web): State<Web>, Path(id): Path<String>) -> Result<Json<AgentDetail>, ApiError> {
    let gone = || ApiError::new(StatusCode::NOT_FOUND, "没有这个 agent，可能已经删除了");
    let id: AgentId = id.parse().map_err(|_| gone())?;
    let (roster, default_model) = (web.0.roster.clone(), web.0.models.default_model().clone());
    let detail = move |tx: &Transaction| {
        let Some(agent) = agents::find(tx, id)? else { return Ok(None) };
        let access = access::access(tx, &roster, &agents::permissions(tx, id)?)?;
        let summary = summary(&agent, agents::default_agent(tx)?, &default_model);
        let version = version(&agent.config)?;
        let agents::Config { model, workspace, roles, rules, .. } = agent.config;
        let client = execution::clients(tx)?.into_iter().find(|c| c.id == workspace.client);
        Ok(Some(AgentDetail {
            summary,
            model: model.map(|m| m.to_string()),
            client: client.map(|c| c.name),
            workspace: workspace.path,
            roles,
            allow: texts(&rules.allow),
            deny: texts(&rules.deny),
            version,
            access,
        }))
    };
    web.0.db.read(detail).await?.map(Json).ok_or_else(gone)
}

async fn choices(State(web): State<Web>) -> Result<Json<AgentChoices>, ApiError> {
    let roster = web.0.roster.clone();
    let choices = move |tx: &Transaction| {
        let roles = agents::roles(tx)?.into_iter().map(|r| r.name).filter(|name| name != agents::BASE);
        let assets = roster::assets(tx)?;
        Ok(AgentChoices {
            clients: execution::clients(tx)?.into_iter().map(|c| c.name).collect(),
            roles: roles.collect(),
            default_model: roster.default_model().to_string(),
            items: roster.tools().map(Into::into).chain(assets.iter().map(|a| a.item().into())).collect(),
        })
    };
    Ok(Json(web.0.db.read(choices).await?))
}

async fn create(State(web): State<Web>, Body(new): Body<NewAgent>) -> Result<Json<Created>, ApiError> {
    let roster = web.0.roster.clone();
    let new = roster.vet(new).await?;
    let agent = web.0.db.write(move |tx| roster.create(tx, new, None)).await?;
    Ok(Json(Created { id: agent.id.to_string() }))
}

async fn preview(
    State(web): State<Web>,
    Body(AccessDraft { agent, roles, allow, deny }): Body<AccessDraft>,
) -> Result<Json<Access>, ApiError> {
    let agent = agent.map(|id| agent_id(&id)).transpose()?;
    let roster = web.0.roster.clone();
    let preview = move |tx: &Transaction| {
        let before = agent.map(|id| agents::get(tx, id)).transpose()?.map(|a| a.config.rules).unwrap_or_default();
        let rules = roster.rules(tx, &allow, &deny, &before)?;
        let who = agents::permissions_if(tx, agent.unwrap_or_else(AgentId::new), &roles, rules)?;
        access::access(tx, &roster, &who)
    };
    Ok(Json(web.0.db.read(preview).await?))
}

async fn act(
    State(web): State<Web>,
    Path(id): Path<String>,
    Body(action): Body<AgentAction>,
) -> Result<StatusCode, ApiError> {
    let (id, roster) = (agent_id(&id)?, web.0.roster.clone());
    type Act = Box<dyn FnOnce(&Transaction) -> anyhow::Result<Result<After, Stale>> + Send>;
    let act: Act = match action {
        AgentAction::Edit { version, change } => {
            let change = roster.vet(*change).await?;
            Box::new(move |tx| {
                if let Err(stale) = check(&agents::get(tx, id)?.config, &version)? {
                    return Ok(Err(stale));
                }
                let (_, after) = roster.update(tx, id, change)?;
                Ok(Ok(after))
            })
        }
        AgentAction::Archive { archived } => {
            Box::new(move |tx| roster.set_archived(tx, id, archived).map(|()| Ok(After::default())))
        }
        AgentAction::Default { default } => Box::new(move |tx| {
            // 取消的只能是它自己：页面上看到的可能已经换成别的了
            if default || agents::default_agent(tx)? == Some(id) {
                agents::set_default(tx, default.then_some(id))?;
            }
            Ok(Ok(After::default()))
        }),
        AgentAction::Delete => Box::new(move |tx| {
            agents::get(tx, id)?;
            roster.delete(tx, id).map(Ok)
        }),
    };
    let act = move |tx: &Transaction| {
        Ok(match act(tx)? {
            Ok(after) => (Ok(()), after),
            Err(stale) => (Err(stale), After::default()),
        })
    };
    web.0.db.write_after(act).await??;
    Ok(StatusCode::NO_CONTENT)
}

// ---- 角色 ----

/// 一个角色给了什么。人人都有的只算在 base 头上。
fn role_access(tx: &Transaction, roster: &roster::Roster, name: &str, rules: Rules) -> anyhow::Result<Access> {
    let mut access = access::access(tx, roster, &agents::permissions_of_role(name, rules))?;
    if name != agents::BASE {
        access.usable.retain(|u| !matches!(u.via, access::Via::Everyone));
    }
    Ok(access)
}

async fn roles(State(web): State<Web>) -> Result<Json<Vec<RoleDetail>>, ApiError> {
    let roster = web.0.roster.clone();
    let list = move |tx: &Transaction| {
        let agents = agents::all(tx)?;
        let role = |role: Role| {
            let version = version(&role)?;
            let Role { name, description, rules } = role;
            let users = agents.iter().filter(|a| a.config.roles.contains(&name));
            Ok(RoleDetail {
                description,
                allow: texts(&rules.allow),
                deny: texts(&rules.deny),
                version,
                builtin: agents::is_builtin(&name),
                users: users.map(|a| view::who(a.id, a.config.name.clone())).collect(),
                access: role_access(tx, &roster, &name, rules)?,
                name,
            })
        };
        agents::roles(tx)?.into_iter().map(role).collect()
    };
    Ok(Json(web.0.db.read(list).await?))
}

async fn preview_role(
    State(web): State<Web>,
    Body(NewRole { name, allow, deny, .. }): Body<NewRole>,
) -> Result<Json<Access>, ApiError> {
    let roster = web.0.roster.clone();
    let preview = move |tx: &Transaction| {
        let before = agents::roles(tx)?.into_iter().find(|r| r.name == name).map(|r| r.rules);
        let rules = roster.rules(tx, &allow, &deny, &before.unwrap_or_default())?;
        role_access(tx, &roster, &name, rules)
    };
    Ok(Json(web.0.db.read(preview).await?))
}

async fn create_role(
    State(web): State<Web>,
    Body(NewRole { name, description, allow, deny }): Body<NewRole>,
) -> Result<StatusCode, ApiError> {
    let roster = web.0.roster.clone();
    let create = move |tx: &Transaction| {
        if agents::roles(tx)?.iter().any(|r| r.name == name) {
            refuse!("已经有角色 {name}");
        }
        roster.set_role(tx, name, description, [allow, deny])
    };
    web.0.db.write(create).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn act_on_role(
    State(web): State<Web>,
    Path(name): Path<String>,
    Body(action): Body<RoleAction>,
) -> Result<StatusCode, ApiError> {
    let roster = web.0.roster.clone();
    let act = move |tx: &Transaction| match action {
        RoleAction::Edit { version, change: RoleEdit { description, allow, deny } } => {
            let Some(before) = agents::roles(tx)?.into_iter().find(|r| r.name == name) else {
                refuse!("没有角色 {name}，可能已经删除了")
            };
            if let Err(stale) = check(&before, &version)? {
                return Ok(Err(stale));
            }
            let (description, rules) = (description.unwrap_or(before.description), before.rules);
            let rules = [allow.unwrap_or_else(|| texts(&rules.allow)), deny.unwrap_or_else(|| texts(&rules.deny))];
            roster.set_role(tx, name, description, rules).map(Ok)
        }
        RoleAction::Delete => agents::remove_role(tx, &name).map(Ok),
    };
    web.0.db.write(act).await??;
    Ok(StatusCode::NO_CONTENT)
}
