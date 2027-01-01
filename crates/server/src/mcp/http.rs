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

use crate::agents::AgentId;

type Headers = BTreeMap<String, String>;

pub async fn list(
    pool: &Pool,
    agent: AgentId,
    url: &str,
    headers: &Headers,
    secrets: &Secrets,
) -> Result<Vec<McpTool>, Failure> {
    let listed = pool.list(key(agent, url, headers, secrets), secrets, || connect(url, headers, secrets)).await;
    listed.map_err(|failure| hide(url, secrets, failure))
}

#[allow(clippy::too_many_arguments)] // 连哪里、做什么，各说各的
pub async fn call(
    pool: &Pool,
    agent: AgentId,
    url: &str,
    headers: &Headers,
    secrets: &Secrets,
    tool: String,
    arguments: Map<String, Value>,
    patience: Duration,
) -> Result<McpSaid, Failure> {
    let connect = || connect(url, headers, secrets);
    let said = pool.call(key(agent, url, headers, secrets), secrets, connect, tool, arguments, patience).await;
    said.map_err(|failure| hide(url, secrets, failure))
}

fn key(agent: AgentId, url: &str, headers: &Headers, secrets: &Secrets) -> Sha256 {
    Sha256::of(&serde_json::to_vec(&(agent.to_string(), url, headers, secrets)).expect("strings always encode"))
}

/// 出错的说明里带着完整的地址，其中的 secret 可能已经转义过、认不出来了：换回配置里的写法。
fn hide(url: &str, secrets: &Secrets, failure: Failure) -> Failure {
    let full = fill(url, secrets).ok().and_then(|url| Url::parse(&url).ok());
    let message = match full {
        Some(full) => failure.message.replace(&secrets.mask(full.as_str()), url),
        None => failure.message,
    };
    Failure { message, ..failure }
}

/// 连不上的原因，说到最里面那层，如证书不对、没人监听。
fn why(e: &(dyn Error + 'static)) -> String {
    match e.downcast_ref::<StreamableHttpError<reqwest_mcp::Error>>() {
        Some(StreamableHttpError::Client(e)) => chain(e),
        Some(_) | None => chain(e),
    }
}

async fn connect(url: &str, headers: &Headers, secrets: &Secrets) -> Result<Session, String> {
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
    Session::open(StreamableHttpClientTransport::with_client(http, config), ()).await.map_err(|e| why(&*e))
}

#[cfg(test)]
mod tests {
    use muliao_protocol::Effect;

    use super::*;

    #[tokio::test]
    async fn says_why_it_cannot_connect_without_giving_secrets_away() {
        let secrets = Secrets([("KEY".to_string(), "a b\"c".to_string())].into());
        let url = "http://127.0.0.1:9/mcp?key=${vault:KEY}";
        let failure = list(&Pool::default(), AgentId::new(), url, &Headers::new(), &secrets).await.unwrap_err();
        let Failure { effect, message } = failure;
        assert!(effect == Effect::Nothing && message.contains("refused") && message.contains(url), "{message}");
        assert!(!message.contains("a%20b") && !message.contains("a b"), "{message}");
    }
}
