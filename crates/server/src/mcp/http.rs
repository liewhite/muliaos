//! 服务端直接连的 server（Streamable HTTP）。

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::time::Duration;

use muliao_mcp::{Pool, Session, chain, fill};
use muliao_protocol::{Failure, McpSaid, McpTool, Secrets, Sha256};
use reqwest_mcp::Url;
use reqwest_mcp::header::{HeaderName, HeaderValue};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::{StreamableHttpClientTransportConfig, StreamableHttpError};
use serde_json::{Map, Value};

use rmcp::transport::auth::AuthClient;

use super::login::{self, Logins};
use crate::agents::AgentId;

type Headers = BTreeMap<String, String>;

/// 以哪个 agent 的身份连哪里。
pub struct Target<'a> {
    pub agent: AgentId,
    pub server: &'a str,
    pub url: &'a str,
    pub headers: &'a Headers,
    pub secrets: &'a Secrets,
    /// 登录过就带上它的凭据
    pub login: Option<&'a Logins>,
}

pub async fn list(pool: &Pool, target: &Target<'_>) -> Result<Vec<McpTool>, Failure> {
    let listed = pool.list(key(target), target.secrets, || connect(target)).await;
    listed.map_err(|failure| hide(target, failure))
}

pub async fn call(
    pool: &Pool,
    target: &Target<'_>,
    tool: String,
    arguments: Map<String, Value>,
    patience: Duration,
) -> Result<McpSaid, Failure> {
    let said = pool.call(key(target), target.secrets, || connect(target), tool, arguments, patience).await;
    said.map_err(|failure| hide(target, failure))
}

/// 登录、退出登录之后换一个连接。
fn key(Target { agent, url, headers, secrets, login, .. }: &Target) -> Sha256 {
    let identity = (agent.to_string(), url, headers, secrets, login.is_some());
    Sha256::of(&serde_json::to_vec(&identity).expect("strings always encode"))
}

/// 出错的说明里带着完整的地址，其中的 secret 可能已经转义过、认不出来了：换回配置里的写法。
fn hide(&Target { url, secrets, .. }: &Target, failure: Failure) -> Failure {
    let full = fill(url, secrets).ok().and_then(|url| Url::parse(&url).ok());
    let message = match full {
        Some(full) => failure.message.replace(&secrets.mask(full.as_str()), url),
        None => failure.message,
    };
    Failure { message, ..failure }
}

/// 连不上的原因，说到最里面那层，如证书不对、没人监听；要登录的说怎么登录。
fn why(e: &(dyn Error + 'static), logged_in: bool) -> String {
    let transport = std::iter::successors(Some(e), |&e| e.source())
        .find_map(|e| e.downcast_ref::<StreamableHttpError<reqwest_mcp::Error>>());
    match transport {
        Some(StreamableHttpError::AuthRequired(_)) if logged_in => login::RELOGIN.to_string(),
        Some(StreamableHttpError::AuthRequired(_)) => {
            "它要求登录：在请求头里配好令牌，或由用户在「AI 资产 → MCP」里点它的「登录」".to_string()
        }
        Some(StreamableHttpError::Client(e)) => chain(e),
        Some(_) | None => chain(e),
    }
}

async fn connect(&Target { server, url, headers, secrets, login, .. }: &Target<'_>) -> Result<Session, String> {
    let header = |(name, value): (&String, &String)| {
        let bad = |what: &str| format!("请求头 {name} 的{what}不合法");
        let mut filled = HeaderValue::from_str(&fill(value, secrets)?).map_err(|_| bad("值"))?;
        filled.set_sensitive(true);
        Ok((HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad("名字"))?, filled))
    };
    let headers = headers.iter().map(header).collect::<Result<HashMap<_, _>, String>>()?;
    let config = StreamableHttpClientTransportConfig::with_uri(fill(url, secrets)?).custom_headers(headers);
    // 不跟着重定向走：请求头里可能有密钥
    let http = reqwest_mcp::Client::builder()
        .no_proxy()
        .redirect(reqwest_mcp::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let opened = match login {
        None => Session::open(StreamableHttpClientTransport::with_client(http, config), ()).await,
        Some(logins) => {
            let client = AuthClient::new(http, logins.authorized(server, url).await?);
            Session::open(StreamableHttpClientTransport::with_client(client, config), ()).await
        }
    };
    opened.map_err(|e| why(&*e, login.is_some()))
}

#[cfg(test)]
mod tests {
    use muliao_protocol::Effect;

    use super::*;

    #[tokio::test]
    async fn says_why_it_cannot_connect_without_giving_secrets_away() {
        let secrets = Secrets([("KEY".to_string(), "a b\"c".to_string())].into());
        let url = "http://127.0.0.1:9/mcp?key=${vault:KEY}";
        let headers = Headers::new();
        let target =
            Target { agent: AgentId::new(), server: "x", url, headers: &headers, secrets: &secrets, login: None };
        let failure = list(&Pool::default(), &target).await.unwrap_err();
        let Failure { effect, message } = failure;
        assert!(effect == Effect::Nothing && message.contains("refused") && message.contains(url), "{message}");
        assert!(!message.contains("a%20b") && !message.contains("a b"), "{message}");
    }
}
