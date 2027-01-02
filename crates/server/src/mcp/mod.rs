//! MCP server：配置存在库里，和 skill 一样有归属、按规则给谁用。
//!
//! 两种连法：HTTP 的由服务端直接连；本地进程跑在 agent 工作目录所在的客户端上，每次调用是一次执行，
//! 所以断线、服务端重启都和命令一样。连着的留着接着用，各 agent 各用各的。

mod http;
pub mod login;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use anyhow::Result;
use futures_util::future::join_all;
use muliao_mcp::{Pool, secrets_in};
use muliao_protocol::{McpCall, McpList, McpProcess, McpTool, Secrets};
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::time::timeout;
use ts_rs::TS;

use crate::agents::access::{Action, Asset, Kind, Permissions, Rule, in_use};
use crate::agents::{self, Agent, AgentId, Workspace};
use crate::db::Db;
use crate::execution::{Execution, RevealError, SecretRef, SecretSource, Settled, SubmitError};
use crate::library::is_slug;
use crate::refuse;
use crate::refused::{self, Refused};
use crate::tools::{self, Once, Order, Plan, Problem, Tool, rejected};
use crate::vault::{Purpose, Vault};

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "mcp", steps: &[include_str!("schema.sql"), include_str!("2-login.sql")] };

/// 一次运行开始时最多等多久：再慢的就先不带上。
const START: Duration = Duration::from_secs(15);
/// 列工具最多等多久。比两边自己的时限长一点，好拿到它们说的原因。
const PATIENCE: Duration = Duration::from_secs(40);
/// 一次调用最多多久。
const CALL: Duration = Duration::from_secs(10 * 60);
/// 模型服务商收的工具名最多多长。
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    /// 没有就是平台的
    pub owner: Option<AgentId>,
    pub enabled: bool,
    pub transport: Transport,
}

/// 怎么连。参数、环境变量、地址、请求头的值里可以写 `${vault:名字}` 引用 secret。存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[ts(rename = "McpTransport")]
pub enum Transport {
    /// 在 agent 的工作目录里起一个进程
    Stdio { command: String, args: Vec<String>, env: BTreeMap<String, String> },
    /// Streamable HTTP
    Http { url: String, headers: BTreeMap<String, String> },
}

impl Transport {
    /// HTTP 的地址。
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Http { url, .. } => Some(url),
            Self::Stdio { .. } => None,
        }
    }
}

impl Transport {
    /// 用到的 secret。写得不对是拒绝。
    fn secrets(&self) -> Result<Vec<String>> {
        let names = match self {
            Self::Stdio { args, env, .. } => secrets_in(args.iter().chain(env.values()).map(String::as_str)),
            Self::Http { url, headers } => secrets_in(std::iter::once(url).chain(headers.values()).map(String::as_str)),
        };
        match names {
            Ok(names) => Ok(names.into_iter().collect()),
            Err(why) => refuse!("引用 secret 的写法不对：{why}"),
        }
    }

    fn check(&self) -> Result<()> {
        self.secrets()?;
        match self {
            Self::Stdio { command, .. } if command.trim().is_empty() => refuse!("要写明跑什么命令"),
            Self::Stdio { command, .. } if command.contains("${vault:") => {
                refuse!("命令本身不能引用 secret，放到参数里")
            }
            Self::Stdio { env, .. } if env.keys().any(|k| k.is_empty() || k.contains(['=', '\0'])) => {
                refuse!("环境变量名不能为空，也不能有等号")
            }
            Self::Http { url, .. } if !url.starts_with("http://") && !url.starts_with("https://") => {
                refuse!("地址要以 http:// 或 https:// 开头")
            }
            Self::Stdio { .. } | Self::Http { .. } => Ok(()),
        }
    }
}

// ---- 配置 ----

fn server(row: (String, Option<String>, bool, String)) -> Result<Server> {
    let (name, owner, enabled, transport) = row;
    Ok(Server { name, owner: agents::owner(owner)?, enabled, transport: serde_json::from_str(&transport)? })
}

/// 全部，按名字。
pub fn all(tx: &Transaction) -> Result<Vec<Server>> {
    let mut stmt = tx.prepare("SELECT name, owner, enabled, transport FROM mcp_server ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    rows.map(|row| server(row?)).collect()
}

pub fn get(tx: &Transaction, name: &str) -> Result<Server> {
    let query = "SELECT name, owner, enabled, transport FROM mcp_server WHERE name = ?1";
    match tx.query_row(query, [name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()? {
        Some(row) => server(row),
        None => refuse!("没有 MCP server {name}"),
    }
}

/// 权限管的那些。
pub fn assets(tx: &Transaction) -> Result<Vec<Asset>> {
    Ok(all(tx)?.iter().map(Server::asset).collect())
}

pub fn create(tx: &Transaction, server: &Server) -> Result<()> {
    let name = &server.name;
    if !is_slug(name) {
        refuse!("名字 {name} 不合法：小写字母、数字和 -，字母或数字开头，最长 64 个");
    }
    if all(tx)?.iter().any(|s| &s.name == name) {
        refuse!("已经有叫 {name} 的 MCP server 了");
    }
    tx.execute("INSERT INTO mcp_server (name, enabled, transport) VALUES (?1, 0, '')", [name])?;
    update(tx, server)
}

/// 换掉同名的那个。地址变了，之前的登录就不算数了。
pub fn update(tx: &Transaction, server: &Server) -> Result<()> {
    let Server { name, owner, enabled, transport } = server;
    transport.check()?;
    let before: String = tx.query_row("SELECT transport FROM mcp_server WHERE name = ?1", [name], |r| r.get(0))?;
    let before = serde_json::from_str::<Transport>(&before).ok();
    if before.as_ref().and_then(Transport::url) != transport.url() {
        login::forget(tx, name)?;
    }
    if let Some(owner) = owner {
        agents::get(tx, *owner)?;
    }
    tx.execute(
        "UPDATE mcp_server SET owner = ?2, enabled = ?3, transport = ?4 WHERE name = ?1",
        (name, owner.map(|id| id.to_string()), enabled, serde_json::to_string(transport)?),
    )?;
    Ok(())
}

pub fn remove(tx: &Transaction, name: &str) -> Result<()> {
    login::forget(tx, name)?;
    tx.execute("DELETE FROM mcp_server WHERE name = ?1", [name])?;
    Ok(())
}

/// agent 要删除了，`others` 是其余各个的权限：它的还有别人用的转给平台，其余删掉。
pub fn release_agent(tx: &Transaction, id: AgentId, others: &[Permissions]) -> Result<()> {
    for server in all(tx)?.into_iter().filter(|s| s.owner == Some(id)) {
        if in_use(others, &server.asset()) {
            tx.execute("UPDATE mcp_server SET owner = NULL WHERE name = ?1", [server.name])?;
        } else {
            remove(tx, &server.name)?;
        }
    }
    Ok(())
}

impl Server {
    fn asset(&self) -> Asset {
        Asset { kind: Kind::Mcp, name: self.name.clone(), owner: self.owner }
    }
}

// ---- 用 ----

/// 一次运行里给模型的一个 MCP 工具。开始时定下并存库，这次运行里不变。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub server: String,
    pub tool: McpTool,
}

impl Offer {
    /// 给模型看的名字。server 名里没有下划线，所以不会认错。
    fn name(&self) -> String {
        format!("mcp__{}__{}", self.server, self.tool.name)
    }
}

/// 规则说的是不是这个 server 的工具。它有哪些工具要连上才知道，所以只看是谁的。
pub fn is_tool_rule(rule: &Rule, asset: &Asset) -> bool {
    asset.kind == Kind::Mcp && rule.text().contains(&format!(":tool:mcp__{}__", asset.name))
}

/// 一次运行开始时有哪些 MCP 工具，和哪些 server 没连上、为什么。
#[derive(Debug, Default)]
pub struct Offers {
    pub tools: Vec<Offer>,
    pub problems: Vec<String>,
}

/// 连上一个 server 要的：核对过权限，secret 还没解开。
struct Route {
    agent: AgentId,
    server: String,
    workspace: Workspace,
    transport: Transport,
    secrets: BTreeMap<String, SecretRef>,
    logged_in: bool,
}

#[derive(Clone)]
pub struct Mcp {
    db: Db,
    vault: Vault,
    /// 服务端直接连着的
    pool: Pool,
    pub logins: login::Logins,
}

impl Mcp {
    /// 要在 tokio 里调用。
    pub fn new(db: Db, vault: Vault) -> Self {
        Self { logins: login::Logins::new(db.clone(), vault.clone()), db, vault, pool: Pool::new() }
    }

    /// 这个 agent 现在能用的。连不上的只说原因，不耽误运行。
    pub async fn offers(&self, agent: AgentId, execution: &Execution) -> Result<Offers> {
        let usable = move |tx: &Transaction| {
            let me = agents::permissions(tx, agent)?;
            let usable = all(tx)?.into_iter().filter(|s| s.enabled && me.may(Action::Use, &s.asset().item()));
            Ok(usable.map(|s| s.name).collect::<Vec<_>>())
        };
        let listed = self.db.read(usable).await?.into_iter().map(async |name: String| {
            let (me, server, execution) = (self.clone(), name.clone(), execution.clone());
            // 不等了也让它接着连：第一次起来可能要先下载，下次运行就用得上
            let look = tokio::spawn(async move { me.look(agent, &server, &execution).await });
            let found = match timeout(START, look).await {
                Ok(found) => found??,
                Err(_) => Err(Refused(format!("{} 秒还没连上，接着在连，下次运行再看", START.as_secs()))),
            };
            anyhow::Ok((name, found))
        });
        let mut offers = Offers::default();
        for listed in join_all(listed).await {
            match listed? {
                (_, Ok(Offers { tools, problems })) => {
                    offers.tools.extend(tools);
                    offers.problems.extend(problems);
                }
                (server, Err(Refused(why))) => {
                    offers.problems.push(format!("MCP server {server} 这次不可用，它的工具没有加载：{why}"));
                }
            }
        }
        Ok(offers)
    }

    /// 以这个 agent 的身份连上，看它有哪些工具。没连上是拒绝。
    pub async fn look(&self, agent: AgentId, name: &str, execution: &Execution) -> Result<Result<Offers, Refused>> {
        let route = match refused::sort(self.route(agent, name).await)? {
            Ok(route) => route,
            Err(refused) => return Ok(Err(refused)),
        };
        let Route { workspace, transport, secrets, agent, server, logged_in } = route;
        let listed = match transport {
            Transport::Http { url, headers } => match self.reveal(secrets).await {
                Ok(secrets) => {
                    let login = logged_in.then_some(&self.logins);
                    let target =
                        http::Target { agent, server: &server, url: &url, headers: &headers, secrets: &secrets, login };
                    http::list(&self.pool, &target).await.map_err(|f| f.message)
                }
                Err(why) => Err(why),
            },
            Transport::Stdio { .. } if !execution.is_online(workspace.client) => {
                Err("工作目录所在的客户端不在线".to_string())
            }
            Transport::Stdio { command, args, env } => {
                let process = McpProcess { user: agent.to_string(), command, args, env };
                let request = workspace.request(McpList { process }, secrets);
                match timeout(PATIENCE, execution.repeatable(request)).await {
                    Err(_) => Err("客户端一直没有答复".to_string()),
                    Ok(Ok(settled)) => tools::done(settled).map_err(|not| not.text),
                    Ok(Err(SubmitError::Internal(e))) => return Err(e),
                    Ok(Err(SubmitError::NoSuchClient)) => Err("工作目录所在的客户端已经被移除".to_string()),
                    Ok(Err(SubmitError::TooLarge(size))) => Err(format!("配置太大（编码后 {size} 字节）")),
                }
            }
        };
        Ok(listed.map(|tools| sift(name, tools)).map_err(Refused))
    }

    /// 怎么连，以这个 agent 的身份。它不能用某个 secret 就是拒绝。
    async fn route(&self, agent: AgentId, name: &str) -> Result<Route> {
        let (name, vault) = (name.to_string(), self.vault.clone());
        let route = move |tx: &Transaction| {
            let Agent { config, .. } = agents::get(tx, agent)?;
            let Server { transport, .. } = get(tx, &name)?;
            let secrets = vault.issue_in(tx, agent, transport.secrets()?, Purpose::Mcp)?;
            let logged_in = login::is_logged_in(tx, &name)?;
            Ok(Route { agent, server: name, workspace: config.workspace, transport, secrets, logged_in })
        };
        self.db.read(route).await
    }

    /// 解开，准备由服务端自己用。用不了就说明原因。
    async fn reveal(&self, secrets: BTreeMap<String, SecretRef>) -> Result<Secrets, String> {
        self.vault.reveal(secrets).await.map_err(|(RevealError::Denied(why) | RevealError::Unavailable(why))| why)
    }

    /// 存下的一个工具，变回能调用的。每次调用都重新看配置和权限，收回、停用马上生效。
    pub fn tool(&self, offer: Offer) -> Tool {
        let (name, me) = (offer.name(), self.clone());
        let Offer { server, tool: McpTool { name: tool, description, parameters } } = offer;
        let prepare = move |arguments: Map<String, Value>, context: tools::Context| {
            let (me, server, tool) = (me.clone(), server.clone(), tool.clone());
            async move { me.prepare(context.agent, server, tool, arguments).await }
        };
        Tool::foreign(name, description, parameters, Order::InTurn, prepare)
    }

    async fn prepare(
        &self,
        agent: AgentId,
        server: String,
        tool: String,
        arguments: Map<String, Value>,
    ) -> Result<Plan, Problem> {
        let name = server.clone();
        let allowed = move |tx: &Transaction| {
            let server = get(tx, &name)?;
            Ok(server.enabled && agents::permissions(tx, agent)?.may(Action::Use, &server.asset().item()))
        };
        if !self.db.read(allowed).await? {
            return Err(rejected(format!("MCP server {server} 已经停用，或者你不能再用它")));
        }
        let Route { workspace, transport, secrets, logged_in, .. } = self.route(agent, &server).await?;
        Ok(Plan::Act(match transport {
            Transport::Stdio { command, args, env } => {
                let process = McpProcess { user: agent.to_string(), command, args, env };
                let call = McpCall { process, tool, arguments, timeout_ms: CALL.as_millis() as u64 };
                tools::Action::Mcp(Box::new(workspace.request(call, secrets)))
            }
            Transport::Http { url, headers } => {
                let secrets = self.reveal(secrets).await.map_err(rejected)?;
                let (pool, logins) = (self.pool.clone(), self.logins.clone());
                tools::Action::Once(Once::new(async move {
                    let login = logged_in.then_some(&logins);
                    let target =
                        http::Target { agent, server: &server, url: &url, headers: &headers, secrets: &secrets, login };
                    match http::call(&pool, &target, tool, arguments, CALL).await {
                        Ok(said) => Settled::Done(said),
                        Err(failure) => Settled::Failed(failure),
                    }
                }))
            }
        }))
    }
}

/// 模型服务商收不收这样的参数说明。只要有一个工具不收，整个请求都会被拒绝。
fn fits(parameters: &Value) -> Result<(), String> {
    if parameters["type"] != "object" {
        return Err("参数说明的最外层要是 type: object".into());
    }
    match ["oneOf", "anyOf", "allOf"].into_iter().find(|key| parameters.get(key).is_some()) {
        Some(key) => Err(format!("参数说明的最外层不能有 {key}")),
        None => Ok(()),
    }
}

/// 模型收得下的，按名字排好；收不下的说明原因。
fn sift(server: &str, tools: Vec<McpTool>) -> Offers {
    let (mut good, mut bad, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for tool in tools {
        let offer = Offer { server: server.into(), tool };
        let name = offer.name();
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if name.len() > MAX_NAME || !name.chars().all(valid) {
            bad.push(format!("MCP 工具 {name} 没有加载：名字只能用字母、数字、_ 和 -，连前缀最长 {MAX_NAME} 个"));
        } else if !seen.insert(name.clone()) {
            bad.push(format!("MCP 工具 {name} 重名，只加载了第一个"));
        } else if let Err(why) = fits(&offer.tool.parameters) {
            bad.push(format!("MCP 工具 {name} 没有加载：{why}"));
        } else {
            good.push(offer);
        }
    }
    good.sort_by_key(Offer::name);
    Offers { tools: good, problems: bad }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_schemas_the_model_accepts_are_offered() {
        let object = json!({ "type": "object", "properties": { "a": { "anyOf": [] } } });
        let any = json!({ "type": "object", "anyOf": [{ "required": ["a"] }] });
        let all = [("good", object), ("any", any), ("text", json!({ "type": "string" })), ("empty", json!({}))];
        let tool =
            |(name, parameters): (&str, _)| McpTool { name: name.into(), description: String::new(), parameters };
        let Offers { tools, problems } = sift("x", all.map(tool).into());
        assert_eq!(tools.iter().map(Offer::name).collect::<Vec<_>>(), ["mcp__x__good"]);
        assert!(problems.len() == 3 && problems[0].contains("mcp__x__any") && problems[0].contains("anyOf"));
    }

    #[test]
    fn only_names_the_model_accepts_are_offered() {
        let parameters = json!({ "type": "object" });
        let tool =
            |name: &str| McpTool { name: name.into(), description: String::new(), parameters: parameters.clone() };
        let Offers { tools: good, problems: bad } =
            sift("x", vec![tool("b"), tool("a"), tool("b"), tool("a.b"), tool(&"长".repeat(3))]);
        assert_eq!(good.iter().map(Offer::name).collect::<Vec<_>>(), ["mcp__x__a", "mcp__x__b"]);
        assert!(bad.len() == 3 && bad[0].contains("重名"), "{bad:?}");
    }

    #[test]
    fn secrets_are_found_where_they_may_be_used() {
        let stdio = |command: &str, arg: &str| Transport::Stdio {
            command: command.into(),
            args: vec![arg.into()],
            env: [("TOKEN".into(), "a${vault:B}c${vault:A}".into())].into(),
        };
        let good = stdio("npx", "${vault:C}");
        good.check().unwrap();
        assert_eq!(good.secrets().unwrap(), ["A", "B", "C"]);
        for (bad, why) in [
            (stdio("${vault:A}", ""), "命令本身"),
            (stdio("npx", "${vault:A"), "写法不对"),
            (stdio(" ", ""), "什么命令"),
        ] {
            assert!(bad.check().unwrap_err().to_string().contains(why));
        }
        let http = Transport::Http { url: "ftp://a".into(), headers: BTreeMap::new() };
        assert!(http.check().is_err());
    }
}
