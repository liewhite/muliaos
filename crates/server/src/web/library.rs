//! AI 资源页的接口：记忆、skill、secret。

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Json, Router, routing::get, routing::post};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::access::{AccessUser, Users};
use super::raw::{self, Source};
use super::view::Who;
use super::{ApiError, Body, Web, agent_id};
use crate::agents::access::{Asset, GLOBAL_MEMORY};
use crate::agents::{self, AgentId};
use crate::library::grants::{self, Grant, Script};
use crate::library::{self, MAX_MEMORY, MAX_SKILL, Spot, Stale, skill};
use crate::refuse;
use crate::signing::{Identity, Row};
use crate::vault::{self, Lock, Locked, PasskeyBox, Secret, Usage, Value};

#[derive(Debug, Serialize, TS)]
pub struct Resources {
    /// 共享的在前，然后是各个 agent 私有的
    pub memories: Vec<Memory>,
    pub skills: Vec<Skill>,
    pub secrets: Vec<SecretAbout>,
    /// 一块记忆最多多少字
    pub max_memory: usize,
}

#[derive(Debug, Serialize, TS)]
pub struct Memory {
    /// 读写时指着它：`memory/<名字>` 或 `memory/@<agent 编号>`
    pub at: String,
    /// 私有的是哪个 agent 的
    pub owner: Option<Who>,
    /// 共享的叫什么
    pub name: Option<String>,
    /// 一直在、不能删
    pub permanent: bool,
    /// 多少字
    pub length: usize,
    pub users: Vec<AccessUser>,
}

#[derive(Debug, Serialize, TS)]
pub struct Skill {
    pub name: String,
    /// 什么时候该用它
    pub description: String,
    /// 没有就是平台的
    pub owner: Option<Who>,
    pub users: Vec<AccessUser>,
}

#[derive(Debug, Serialize, TS)]
pub struct SkillDetail {
    pub skill: Skill,
    pub files: Vec<SkillFile>,
    pub grants: Vec<ScriptGrant>,
}

#[derive(Debug, Serialize, TS)]
pub struct SkillFile {
    pub path: String,
    pub size: usize,
    /// 覆盖它时要给
    pub version: String,
    /// 能当文字看和改
    pub text: bool,
}

/// 锁 secret 用过的一把 passkey。
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, TS)]
pub struct Passkey {
    /// 绑在哪个域名上
    pub rp: String,
    pub credential: String,
}

/// 用户说过「以后都同意」的一种执行。
#[derive(Debug, Serialize, TS)]
pub struct ScriptGrant {
    #[ts(type = "number")]
    pub id: i64,
    pub agent: Who,
    pub skill: String,
    pub script: String,
    pub args: Vec<String>,
    pub secrets: Vec<String>,
    /// 脚本没改过，还管用
    pub current: bool,
    /// 什么时候说的，Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
}

/// 一个 secret 保密的值以外的部分。
#[derive(Debug, Serialize, TS)]
pub struct SecretAbout {
    pub name: String,
    pub description: String,
    pub usage: Usage,
    pub lock: Lock,
    /// 密钥对的公开身份
    pub identity: Option<Identity>,
    /// 它给人看的写法
    pub rows: Vec<Row>,
    /// 没有就是平台的
    pub owner: Option<Who>,
    pub users: Vec<AccessUser>,
    /// 用户准许了谁在一段时间里随时用它
    pub lent: Vec<SecretLent>,
}

#[derive(Debug, Serialize, TS)]
pub struct SecretLent {
    pub id: String,
    pub agent: Who,
    /// Unix 毫秒
    #[ts(type = "number")]
    pub until: i64,
}

#[derive(Debug, Serialize, TS)]
pub struct ResourceText {
    /// 不是文本就没有
    pub text: Option<String>,
    pub version: String,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceAction {
    Write {
        /// `memory/<名字>`、`memory/@<agent 编号>` 或 `skill/<名字>/<文件>`
        at: String,
        text: String,
        /// 看着哪一版改的；新建就没有
        version: Option<String>,
        /// 要是新建 skill，归哪个 agent；没有就是平台的
        owner: Option<String>,
    },
    /// 删 `skill/<名字>/SKILL.md` 就是删整个 skill
    Delete { at: String },
    /// 把 skill 转给别的 agent，没有就是平台
    GiveSkill { skill: String, owner: Option<String> },
    /// 收回一条「以后都同意」
    RevokeGrant {
        #[ts(type = "number")]
        id: i64,
    },
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewSecret {
    pub name: String,
    pub description: String,
    pub usage: Usage,
    pub value: Value,
    /// 没有就是平台的
    pub owner: Option<String>,
}

#[derive(Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SecretAction {
    /// 换掉值
    Set {
        usage: Usage,
        value: Value,
    },
    /// 先解开，让这个 agent 在一段时间里随时能用
    Lend {
        agent: String,
        /// 解开的是哪一份密文
        sealed: PasskeyBox,
        value: String,
        minutes: u32,
    },
    /// 收回一份准许
    TakeBack {
        id: String,
    },
    Edit(SecretEdit),
    /// 转给别的 agent，没有就是平台
    Give {
        owner: Option<String>,
    },
    Delete,
}

/// 只改给出的。
#[derive(Debug, Deserialize, TS)]
#[ts(optional_fields)]
pub struct SecretEdit {
    description: Option<String>,
    usage: Option<Usage>,
}

pub fn routes() -> Router<Web> {
    Router::new()
        .route("/resources", get(list))
        .route("/resource", get(read).post(act))
        .route("/resource/upload", post(upload).layer(DefaultBodyLimit::max(MAX_SKILL)))
        .route("/skills/{name}", get(detail))
        .route("/grants", get(all_grants))
        .route("/passkeys", get(passkeys))
        .route("/secrets", post(create_secret))
        .route("/secrets/{name}", post(act_on_secret))
}

/// 原样给文件的，头由它自己定。
pub fn raw_routes() -> Router<Web> {
    Router::new().route("/api/resource/raw", get(download))
}

fn spot(at: &str) -> Result<Spot, ApiError> {
    at.parse().map_err(|why| ApiError::new(StatusCode::BAD_REQUEST, why))
}

fn owner_id(owner: Option<String>) -> Result<Option<AgentId>, ApiError> {
    owner.map(|id| agent_id(&id)).transpose()
}

impl From<Stale> for ApiError {
    fn from(stale: Stale) -> Self {
        let why = match stale {
            Stale::Unseen => "已经有这一份了：打开它来改，或者换个名字",
            Stale::Changed => "你打开之后它被别处改过了，没有保存。复制好你的改动，重新打开再改",
            Stale::Gone => "你打开之后它被删除了，没有保存",
        };
        Self::new(StatusCode::CONFLICT, why)
    }
}

async fn list(State(web): State<Web>) -> Result<Json<Resources>, ApiError> {
    let lent = web.0.vault.lent();
    let list = move |tx: &Transaction| {
        let users = Users::load(tx)?;
        let length = |spot| {
            let content = library::content(tx, &spot)?.unwrap_or_default();
            anyhow::Ok(String::from_utf8_lossy(&content).chars().count())
        };
        let shared = library::memories(tx)?.into_iter().map(|asset| {
            Ok(Memory {
                at: format!("memory/{}", asset.name),
                owner: None,
                permanent: asset.name == GLOBAL_MEMORY,
                length: length(Spot::Shared(asset.name.clone()))?,
                users: users.of(&asset),
                name: Some(asset.name),
            })
        });
        let private = agents::all(tx)?.into_iter().map(|agent| {
            Ok(Memory {
                at: format!("memory/@{}", agent.id),
                owner: Some(users.who(agent.id)),
                name: None,
                permanent: true,
                length: length(Spot::Private(agent.id))?,
                users: Vec::new(),
            })
        });
        let secret = |vault::About { asset, description, usage, lock, identity }| SecretAbout {
            description,
            usage,
            lock,
            rows: identity.as_ref().map(Identity::rows).unwrap_or_default(),
            identity,
            owner: asset.owner.map(|id| users.who(id)),
            users: users.of(&asset),
            lent: lent
                .iter()
                .filter(|l| l.name == asset.name)
                .map(|l| SecretLent { id: l.id.to_string(), agent: users.who(l.agent), until: l.until })
                .collect(),
            name: asset.name,
        };
        Ok(Resources {
            memories: shared.chain(private).collect::<anyhow::Result<_>>()?,
            skills: library::skills(tx)?.into_iter().map(|a| about(tx, &users, a)).collect::<anyhow::Result<_>>()?,
            secrets: vault::list(tx)?.into_iter().map(secret).collect(),
            max_memory: MAX_MEMORY,
        })
    };
    Ok(Json(web.0.db.read(list).await?))
}

fn about(tx: &Transaction, users: &Users, asset: Asset) -> anyhow::Result<Skill> {
    let main = Spot::SkillFile { skill: asset.name.clone(), path: skill::MAIN.into() };
    let main = library::content(tx, &main)?.unwrap_or_default();
    // 读不懂的也要列出来，好让用户打开来修
    let head = skill::parse(&String::from_utf8_lossy(&main), &asset.name, |_| true);
    Ok(Skill {
        description: head.map_or_else(|why| format!("SKILL.md 有问题：{why}"), |head| head.description),
        owner: asset.owner.map(|id| users.who(id)),
        users: users.of(&asset),
        name: asset.name,
    })
}

async fn detail(State(web): State<Web>, Path(name): Path<String>) -> Result<Json<SkillDetail>, ApiError> {
    let detail =
        move |tx: &Transaction| {
            let Some(asset) = library::skill(tx, &name)? else { return Ok(None) };
            let file = |(path, content): (String, Vec<u8>)| SkillFile {
                path,
                size: content.len(),
                version: library::version(&content),
                text: text(content).is_some(),
            };
            let (files, users) = (library::skill_files(tx, &name)?, Users::load(tx)?);
            let now = grants::fingerprint(&files);
            let grants = grants::of_skill(tx, &name)?.into_iter().map(|g| shown(&users, g, &now)).collect();
            let files = files.into_iter().map(file).collect();
            Ok(Some(SkillDetail { skill: about(tx, &users, asset)?, files, grants }))
        };
    let gone = || ApiError::new(StatusCode::NOT_FOUND, "没有这个 skill，可能已经删除了");
    web.0.db.read(detail).await?.map(Json).ok_or_else(gone)
}

/// `now`：这个 skill 现在的 [`grants::fingerprint`]。
fn shown(users: &Users, Grant { id, script, at }: Grant, now: &str) -> ScriptGrant {
    let Script { agent, skill, script, args, secrets, files_hash } = script;
    ScriptGrant { id, agent: users.who(agent), skill, script, args, secrets, current: files_hash == now, at }
}

/// 全部「以后都同意」的，设置页上列着好收回。
async fn all_grants(State(web): State<Web>) -> Result<Json<Vec<ScriptGrant>>, ApiError> {
    let list = |tx: &Transaction| {
        let (users, all) = (Users::load(tx)?, grants::all(tx)?);
        let skills: BTreeSet<&str> = all.iter().map(|g| g.script.skill.as_str()).collect();
        let now = |skill: &str| Ok((skill.to_string(), grants::fingerprint(&library::skill_files(tx, skill)?)));
        let prints: BTreeMap<String, String> = skills.into_iter().map(now).collect::<anyhow::Result<_>>()?;
        let show = |g: Grant| {
            let now = prints[&g.script.skill].as_str();
            shown(&users, g, now)
        };
        Ok(all.into_iter().map(show).collect())
    };
    Ok(Json(web.0.db.read(list).await?))
}

fn text(content: Vec<u8>) -> Option<String> {
    String::from_utf8(content).ok().filter(|text| !text.contains('\0'))
}

#[derive(Deserialize)]
struct At {
    at: String,
}

async fn content(web: &Web, at: &str) -> Result<Vec<u8>, ApiError> {
    let spot = spot(at)?;
    let found = web.0.db.read(move |tx| library::content(tx, &spot)).await?;
    found.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "没有这一份，可能已经删除了"))
}

async fn read(State(web): State<Web>, Query(At { at }): Query<At>) -> Result<Json<ResourceText>, ApiError> {
    let content = content(&web, &at).await?;
    Ok(Json(ResourceText { version: library::version(&content), text: text(content) }))
}

async fn download(
    State(web): State<Web>,
    Query(At { at }): Query<At>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let source = Source::Held(content(&web, &at).await?);
    Ok(raw::send(source, &headers, raw::untrusted(&at, false)).await?)
}

async fn put(
    web: &Web,
    at: &str,
    content: Vec<u8>,
    version: Option<String>,
    owner: Option<AgentId>,
) -> Result<StatusCode, ApiError> {
    let spot = spot(at)?;
    web.0.db.write(move |tx| library::put(tx, &spot, &content, version.as_deref(), owner)).await??;
    Ok(StatusCode::NO_CONTENT)
}

async fn act(State(web): State<Web>, Body(action): Body<ResourceAction>) -> Result<StatusCode, ApiError> {
    match action {
        ResourceAction::Write { at, text, version, owner } => {
            return put(&web, &at, text.into(), version, owner_id(owner)?).await;
        }
        ResourceAction::Delete { at } => {
            let spot = spot(&at)?;
            web.0.db.write(move |tx| library::erase(tx, &spot)).await?;
        }
        ResourceAction::GiveSkill { skill, owner } => {
            let owner = owner_id(owner)?;
            web.0.db.write(move |tx| library::give_skill(tx, &skill, owner)).await?;
        }
        ResourceAction::RevokeGrant { id } => web.0.db.write(move |tx| grants::revoke(tx, id)).await?,
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Upload {
    at: String,
    version: Option<String>,
}

/// 存一个附件，什么内容都行。
async fn upload(
    State(web): State<Web>,
    Query(Upload { at, version }): Query<Upload>,
    content: Bytes,
) -> Result<StatusCode, ApiError> {
    put(&web, &at, content.into(), version, None).await
}

// ---- secret ----

/// 锁 secret 用过的 passkey，新锁的接着用它。
async fn passkeys(State(web): State<Web>) -> Result<Json<BTreeSet<Passkey>>, ApiError> {
    let used = |tx: &Transaction| {
        let passkey = |about: vault::About| match about.lock {
            Lock::Passkey { sealed } => Some(Passkey { rp: sealed.rp, credential: sealed.credential }),
            Lock::Server | Lock::Plain { .. } => None,
        };
        Ok(vault::list(tx)?.into_iter().filter_map(passkey).collect())
    };
    Ok(Json(web.0.db.read(used).await?))
}

async fn create_secret(State(web): State<Web>, Body(new): Body<NewSecret>) -> Result<StatusCode, ApiError> {
    let NewSecret { name, description, usage, value, owner } = new;
    let (vault, owner) = (web.0.vault.clone(), owner_id(owner)?);
    let create = move |tx: &Transaction| {
        if vault::all(tx)?.iter().any(|a| a.name == name) {
            refuse!("已经有 secret {name}：打开它来换值");
        }
        vault.save(tx, Secret { name, owner, description, usage, value })
    };
    web.0.db.write(create).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn act_on_secret(
    State(web): State<Web>,
    Path(name): Path<String>,
    Body(action): Body<SecretAction>,
) -> Result<StatusCode, ApiError> {
    let vault = web.0.vault.clone();
    let owner = match &action {
        SecretAction::Give { owner } => owner_id(owner.clone())?,
        SecretAction::Lend { agent, .. } => owner_id(Some(agent.clone()))?,
        SecretAction::Set { .. } | SecretAction::TakeBack { .. } | SecretAction::Edit(_) | SecretAction::Delete => None,
    };
    let act = move |tx: &Transaction| {
        let about = vault::list(tx)?.into_iter().find(|a| a.asset.name == name);
        let Some(vault::About { asset, description, usage, .. }) = about else {
            refuse!("没有 secret {name}，可能已经删除了")
        };
        match action {
            SecretAction::Set { usage, value } => {
                vault.save(tx, Secret { name, owner: asset.owner, description, usage, value })
            }
            SecretAction::Edit(edit) => {
                let (description, usage) = (edit.description.unwrap_or(description), edit.usage.unwrap_or(usage));
                vault::describe(tx, &name, &description, usage)
            }
            SecretAction::Lend { sealed, value, minutes, .. } => {
                vault.lend(tx, owner.context("parsed above")?, Locked { name, sealed }, value, minutes)
            }
            SecretAction::TakeBack { id } => vault.take_back(id.parse().unwrap_or_default(), &name),
            SecretAction::Give { .. } => vault::give(tx, &name, owner),
            SecretAction::Delete => vault::remove(tx, &name),
        }
    };
    web.0.db.write(act).await?;
    Ok(StatusCode::NO_CONTENT)
}
