//! agent 的建、改、删，和管理它们的工具。这些事牵涉各个领域，所以放在它们上面：各领域只管自己的那部分，
//! 全部在一个事务里做完，中途不会留下一半。

use anyhow::Result;
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use ts_rs::TS;

use crate::agents::access::{Action, Asset, Item, Rule, Rules};
use crate::agents::{self, Agent, AgentId, Config, Role, Workspace};
use crate::db::After;
use crate::execution::{self, ClientId};
use crate::models::{ModelRef, Models};
use crate::notices::{self, Target};
use crate::refuse;
use crate::tools::{Order, Output, Plan, Tool};
use crate::triggers::Triggers;
use crate::{board, library, mcp, sessions, vault};

/// 建和改 agent 时要对照的：有哪些工具、哪些模型能用。
#[derive(Clone)]
pub struct Roster {
    models: Models,
    triggers: Triggers,
    /// 名字，是不是管理类的
    tools: Vec<(Cow<'static, str>, bool)>,
}

/// 新 agent 的资料。
#[derive(Debug, Deserialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct NewAgent {
    /// 名字，唯一（不分大小写），不能叫 user
    pub name: String,
    /// 它是干什么的；它自己看得到，别的 agent 按它决定把活交给谁
    pub description: String,
    /// `<服务商>:<模型>`；省略就用默认模型
    pub model: Option<String>,
    /// 分组，如同一批做同类事的 agent
    pub team: Option<String>,
    /// 工作目录在哪个客户端上；省略就和你的在同一个
    pub client: Option<String>,
    /// 工作目录，绝对路径或 `~/` 开头；省略就新建一个
    pub workspace: Option<String>,
    /// base 之外的角色（get_agent 列出全部角色）
    #[serde(default)]
    pub roles: Vec<String>,
    /// 额外允许的规则 `动作:种类:名字`，如 `use:skill:relay-host`、`use:secret:RELAY_*`
    #[serde(default)]
    pub allow: Vec<String>,
    /// 禁止的规则，优先于一切允许，如 `use:tool:run_shell`
    #[serde(default)]
    pub deny: Vec<String>,
}

/// 怎么改一个 agent 的配置，只改给出的。
#[derive(Debug, Default, Deserialize, TS)]
#[serde(default, deny_unknown_fields)]
#[ts(rename = "AgentEdit", optional_fields)]
pub struct Patch {
    pub name: Option<String>,
    pub description: Option<String>,
    /// `<服务商>:<模型>`；空的表示用默认模型
    pub model: Option<String>,
    /// 空的表示不分组
    pub team: Option<String>,
    /// 工作目录在哪个客户端上（名字）。空闲时才能换工作目录，里面的文件不会跟着搬
    pub client: Option<String>,
    pub workspace: Option<String>,
    /// base 之外的全部角色
    pub roles: Option<Vec<String>>,
    pub allow: Option<Vec<String>>,
    pub deny: Option<Vec<String>>,
}

/// 只改给出的。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentPatch {
    /// 改哪个 agent
    agent: String,
    /// 新名字
    name: Option<String>,
    description: Option<String>,
    /// `<服务商>:<模型>`；空的表示用默认模型
    model: Option<String>,
    /// 空的表示不分组
    team: Option<String>,
    /// base 之外的全部角色
    roles: Option<Vec<String>>,
    /// 全部额外允许的规则
    allow: Option<Vec<String>>,
    /// 全部禁止的规则
    deny: Option<Vec<String>>,
    /// 归档的不接新活，要它空闲时才能归档
    archived: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RoleArgs {
    /// 角色名；已有的整个换掉。给内置的 base 加规则就是给每个 agent
    name: String,
    /// 给谁用、管什么
    description: String,
    /// 允许的规则，写法同 create_agent
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentName {
    /// agent 名
    agent: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RoleName {
    /// 角色名
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

/// 里面可能写了模型。空的表示用默认模型。
pub trait NamesModel {
    fn model(&self) -> Option<&str>;
}

impl NamesModel for NewAgent {
    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
}

impl NamesModel for Patch {
    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
}

/// 写下的模型核对过了，只有 [`Roster::vet`] 给得出。
pub struct Vetted<T> {
    asked: T,
    model: Option<ModelRef>,
}

/// 在 `others` 之外加上管理 agent 的工具。
pub fn with_tools(others: Vec<Tool>, models: Models, triggers: Triggers) -> (Roster, Vec<Tool>) {
    let build = |roster: &Roster| {
        vec![
            list_agents(),
            get_agent(roster.clone()),
            create_agent(roster.clone()),
            update_agent(roster.clone()),
            delete_agent(roster.clone()),
            set_role(roster.clone()),
            delete_role(),
        ]
    };
    let names = |tools: &[Tool]| tools.iter().map(|t| (t.name.clone(), t.admin)).collect::<Vec<_>>();
    // 规则也能指着这几个工具自己，所以先建一遍取名字
    let mut roster = Roster { models, triggers, tools: Vec::new() };
    roster.tools = [names(&others), names(&build(&roster))].concat();
    let tools = others.into_iter().chain(build(&roster)).collect();
    (roster, tools)
}

impl Roster {
    /// 核对写下的模型。会等网络，所以在写库之前。
    pub async fn vet<T: NamesModel>(&self, asked: T) -> Result<Vetted<T>> {
        let model = match asked.model().filter(|m| !m.is_empty()) {
            Some(text) => Some(self.models.check(text).await?),
            None => None,
        };
        Ok(Vetted { asked, model })
    }

    /// `near`：没写客户端时用哪个。
    pub fn create(&self, tx: &Transaction, new: Vetted<NewAgent>, near: Option<ClientId>) -> Result<Agent> {
        let Vetted { asked, model } = new;
        let NewAgent { name, description, model: _, team, client, workspace, roles, allow, deny } = asked;
        let id = AgentId::new();
        let client = match (client, near) {
            (Some(name), _) => client_named(tx, &name)?,
            (None, Some(near)) => near,
            (None, None) => refuse!("要写明工作目录在哪个客户端上（client）"),
        };
        let path = workspace.unwrap_or_else(|| format!("~/.muliao/workspaces/{id}"));
        let config = Config {
            name,
            description,
            model,
            team,
            workspace: Workspace { client, path },
            roles,
            rules: self.rules(tx, &allow, &deny, &Rules::default())?,
        };
        agents::create(tx, id, config)
    }

    /// 改配置。换了工作目录，它的常驻命令跟着换过去。
    pub fn update(&self, tx: &Transaction, id: AgentId, patch: Vetted<Patch>) -> Result<(Agent, After)> {
        let Vetted { asked, model } = patch;
        let Patch { name, description, model: changed, team, client, workspace, roles, allow, deny } = asked;
        let before = agents::get(tx, id)?.config;
        let workspace = Workspace {
            client: client.map(|name| client_named(tx, &name)).transpose()?.unwrap_or(before.workspace.client),
            path: workspace.unwrap_or(before.workspace.path.clone()),
        };
        let moved = if workspace != before.workspace {
            sessions::require_idle(tx, id)?;
            self.triggers.relocate(tx, id, workspace.client != before.workspace.client)?
        } else {
            After::default()
        };
        let texts = |rules: &[Rule]| rules.iter().map(|r| r.text().to_string()).collect();
        let (allow, deny) =
            (allow.unwrap_or_else(|| texts(&before.rules.allow)), deny.unwrap_or_else(|| texts(&before.rules.deny)));
        let config = Config {
            rules: self.rules(tx, &allow, &deny, &before.rules)?,
            name: name.unwrap_or(before.name),
            description: description.unwrap_or(before.description),
            model: if changed.is_some() { model } else { before.model },
            team: team.or(before.team).filter(|t| !t.is_empty()),
            workspace,
            roles: roles.unwrap_or(before.roles),
        };
        Ok((agents::update(tx, id, config)?, moved))
    }

    /// 归档的不接新活；空闲时才能归档。
    pub fn set_archived(&self, tx: &Transaction, id: AgentId, archived: bool) -> Result<()> {
        agents::get(tx, id)?;
        if archived {
            sessions::require_idle(tx, id)?;
        }
        agents::set_archived(tx, id, archived)
    }

    /// 新建角色，或换掉已有的。
    pub fn set_role(&self, tx: &Transaction, name: String, description: String, rules: [Vec<String>; 2]) -> Result<()> {
        let [allow, deny] = rules;
        let before = agents::roles(tx)?.into_iter().find(|r| r.name == name).map(|r| r.rules);
        let rules = self.rules(tx, &allow, &deny, &before.unwrap_or_default())?;
        agents::set_role(tx, &Role { name, description, rules })
    }

    /// 没写模型的 agent 用哪个。
    pub fn default_model(&self) -> &ModelRef {
        self.models.default_model()
    }

    /// 权限管的全部工具。
    pub fn tools(&self) -> impl Iterator<Item = Item<'_>> {
        self.tools.iter().map(|(name, admin)| Item::Tool { name, admin: *admin })
    }

    /// 新加的规则要指得到已有的工具或资源，免得写错了名字却以为生效；原来就有的不再查。
    pub fn rules(&self, tx: &Transaction, allow: &[String], deny: &[String], before: &Rules) -> Result<Rules> {
        let assets = assets(tx)?;
        let parse = |texts: &[String], before: &[Rule]| -> Result<Vec<Rule>> {
            let rule = |text: &String| {
                let rule = match Rule::try_from(text.clone()) {
                    Ok(rule) => rule,
                    Err(why) => refuse!("{why}"),
                };
                let found = || {
                    self.tools().any(|t| rule.names(&t))
                        || assets.iter().any(|a| rule.names(&a.item()) || mcp::is_tool_rule(&rule, a))
                };
                if !before.contains(&rule) && !found() {
                    refuse!("规则 `{text}` 现在指不到任何东西：名字写错就改正，还没建的先建好再加规则");
                }
                Ok(rule)
            };
            texts.iter().map(rule).collect()
        };
        Ok(Rules { allow: parse(allow, &before.allow)?, deny: parse(deny, &before.deny)? })
    }

    /// 连同它的会话和资源；忙着就拒绝。工作目录可能是用户自己的项目，留着不动。
    pub fn delete(&self, tx: &Transaction, id: AgentId) -> Result<After> {
        sessions::require_idle(tx, id)?;
        let after = self.triggers.release_agent(tx, id)?;
        board::release_agent(tx, id)?;
        for session in sessions::of_agent(tx, id)? {
            notices::forget(tx, &Target::Session(session))?;
        }
        sessions::release_agent(tx, id)?;
        let mut others = agents::permissions_of_all(tx)?;
        others.retain(|p| p.agent() != id);
        library::release_agent(tx, id, &others)?;
        vault::release_agent(tx, id, &others)?;
        mcp::release_agent(tx, id, &others)?;
        agents::remove(tx, id)?;
        Ok(after)
    }

    fn view(&self, tx: &Transaction, Agent { id, archived, config }: Agent) -> Result<Value> {
        let permissions = agents::permissions(tx, id)?;
        let may = |item: &Item| permissions.may(Action::Use, item);
        let tools = self.tools.iter().filter(|(name, admin)| may(&Item::Tool { name, admin: *admin }));
        let assets = assets(tx)?.into_iter().filter(|a| may(&a.item()));
        let texts = |rules: &[Rule]| rules.iter().map(|r| r.text().to_string()).collect::<Vec<_>>();
        let client = execution::clients(tx)?.into_iter().find(|c| c.id == config.workspace.client);
        let role = |r: Role| json!({ "name": r.name, "description": r.description, "allow": texts(&r.rules.allow), "deny": texts(&r.rules.deny) });
        Ok(json!({
            "name": config.name,
            "description": config.description,
            "model": config.model.as_ref().unwrap_or(self.models.default_model()).to_string(),
            "team": config.team,
            "archived": archived,
            "client": client.map(|c| c.name),
            "workspace": config.workspace.path,
            "roles": config.roles,
            "allow": texts(&config.rules.allow),
            "deny": texts(&config.rules.deny),
            "usable_tools": tools.map(|(name, _)| name).collect::<Vec<_>>(),
            "usable_resources": assets.map(|a| format!("{}:{}", a.kind.label(), a.name)).collect::<Vec<_>>(),
            "all_roles": agents::roles(tx)?.into_iter().map(role).collect::<Vec<_>>(),
            "all_tools": self.tools.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        }))
    }
}

fn client_named(tx: &Transaction, name: &str) -> Result<ClientId> {
    let clients = execution::clients(tx)?;
    match clients.iter().find(|c| c.name == name) {
        Some(found) => Ok(found.id),
        None => {
            let names: Vec<_> = clients.iter().map(|c| &*c.name).collect();
            refuse!("没有叫 {name} 的客户端。现有：{}", names.join("、"))
        }
    }
}

/// 权限管的全部资源。
pub fn assets(tx: &Transaction) -> Result<Vec<Asset>> {
    Ok([library::memories(tx)?, library::skills(tx)?, vault::all(tx)?, mcp::assets(tx)?].concat())
}

fn pretty(value: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)?)
}

// ---- 工具 ----

fn list_agents() -> Tool {
    Tool::new(
        "list_agents",
        "列出全部 agent 和各自管什么。归档的不列。",
        Order::InTurn,
        |Nothing {}, _| async move {
            Ok(Plan::commit(|tx| {
                let active = agents::all(tx)?.into_iter().filter(|a| !a.archived).map(|a| a.config);
                let line = |c: Config| json!({ "name": c.name, "team": c.team, "description": c.description });
                Ok(Output::ok(pretty(&active.map(line).collect())?))
            }))
        },
    )
}

fn get_agent(roster: Roster) -> Tool {
    Tool::new(
        "get_agent",
        "看一个 agent 的配置、实际能用的工具和资源，以及全部角色和工具。看自己的用自己的名字。",
        Order::InTurn,
        move |AgentName { agent }, _| {
            let roster = roster.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let agent = agents::named(tx, &agent)?;
                    Ok(Output::ok(pretty(&roster.view(tx, agent)?)?))
                }))
            }
        },
    )
}

fn create_agent(roster: Roster) -> Tool {
    Tool::new(
        "create_agent",
        "新建一个长期存在的 agent，有自己的记忆、skill、工作目录。",
        Order::InTurn,
        move |new: NewAgent, context| {
            let roster = roster.clone();
            async move {
                let new = roster.vet(new).await?;
                Ok(Plan::commit(move |tx| {
                    let agent = roster.create(tx, new, Some(context.workspace.client))?;
                    Ok(Output::ok(pretty(&roster.view(tx, agent)?)?))
                }))
            }
        },
    )
    .admin()
}

fn update_agent(roster: Roster) -> Tool {
    Tool::new(
        "update_agent",
        "改一个 agent 的名字、说明、模型、分组、权限，或归档、取消归档。只改给出的字段；列表类的整个换掉。",
        Order::InTurn,
        move |patch: AgentPatch, _| {
            let roster = roster.clone();
            async move {
                let AgentPatch { agent, name, description, model, team, roles, allow, deny, archived } = patch;
                let patch = Patch { name, description, model, team, roles, allow, deny, ..Patch::default() };
                let patch = roster.vet(patch).await?;
                Ok(Plan::commit_after(move |tx| {
                    let Agent { id, .. } = agents::named(tx, &agent)?;
                    let (_, after) = roster.update(tx, id, patch)?;
                    if let Some(archived) = archived {
                        roster.set_archived(tx, id, archived)?;
                    }
                    Ok((Output::ok(pretty(&roster.view(tx, agents::get(tx, id)?)?)?), after))
                }))
            }
        },
    )
    .admin()
}

fn delete_agent(roster: Roster) -> Tool {
    Tool::new(
        "delete_agent",
        "删除另一个 agent，连同它的会话、触发器、记忆、别人没在用的 skill、secret 和 MCP server（有规则让别人用的转给平台），不可撤销。\
         它忙时拒绝。工作目录里的文件不动。",
        Order::InTurn,
        move |AgentName { agent }, context| {
            let roster = roster.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let Agent { id, config, .. } = agents::named(tx, &agent)?;
                    if id == context.agent {
                        refuse!("不能删除自己");
                    }
                    let after = roster.delete(tx, id)?;
                    let Config { name, workspace, .. } = config;
                    Ok((Output::ok(format!("已删除 agent {name}。它的工作目录 {} 还在。", workspace.path)), after))
                }))
            }
        },
    )
    .admin()
}

fn set_role(roster: Roster) -> Tool {
    Tool::new(
        "set_role",
        "新建或整个换掉一个角色。角色是一组规则，用 update_agent 给 agent。",
        Order::InTurn,
        move |RoleArgs { name, description, allow, deny }, _| {
            let roster = roster.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let done = Output::ok(format!("角色 {name} 已存好。"));
                    roster.set_role(tx, name, description, [allow, deny])?;
                    Ok(done)
                }))
            }
        },
    )
    .admin()
}

fn delete_role() -> Tool {
    Tool::new("delete_role", "删除一个没有 agent 在用的角色。", Order::InTurn, |RoleName { name }, _| async move {
        Ok(Plan::commit(move |tx| {
            agents::remove_role(tx, &name)?;
            Ok(Output::ok(format!("已删除角色 {name}。")))
        }))
    })
    .admin()
}
