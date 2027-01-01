//! 登录：一个密码，登录状态存在库里，可以单独退出；改了密码就全部失效。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ipnet::IpNet;
use rusqlite::Transaction;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{ApiError, Body, Web};
use crate::db::now;
use crate::notices;

const COOKIE: &str = "muliao_login";
const LASTS: Duration = Duration::from_secs(90 * 24 * 3600);

/// 一直开着的连接隔多久核对一次登录。
const RECHECK: Duration = Duration::from_secs(5);

/// 连错几次之后开始要等；等多久每次翻倍，最长这么久。
const FREE_TRIES: u32 = 5;
const LONGEST_WAIT: Duration = Duration::from_secs(15 * 60);
/// 最多记着多少个来源
const MAX_SOURCES: usize = 10_000;

/// 一个地址，或一段（`10.42.0.0/16`）。
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(try_from = "String")]
pub struct Network(IpNet);

impl TryFrom<String> for Network {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        let one = s.parse::<IpAddr>().map(IpNet::from);
        one.or_else(|_| s.parse()).map(Self).map_err(|_| format!("not an address or a network: {s}"))
    }
}

pub struct Logins {
    password: String,
    /// 信得过的反向代理
    proxies: Vec<Network>,
    failures: Mutex<HashMap<IpAddr, Failures>>,
}

#[derive(Clone, Copy)]
struct Failures {
    count: u32,
    last: Instant,
}

impl Failures {
    fn wait(self) -> Duration {
        let over = self.count.saturating_sub(FREE_TRIES);
        let wait = if over == 0 { Duration::ZERO } else { Duration::from_secs(1 << over.min(16)) };
        wait.min(LONGEST_WAIT)
    }
}

impl Logins {
    pub fn new(password: String, proxies: Vec<Network>) -> Self {
        Self { password, proxies, failures: Mutex::default() }
    }

    /// 核对密码。先记上一次失败再比，同时来的几个也各算各的。
    fn check(&self, source: IpAddr, password: &str, now: Instant) -> Result<(), ApiError> {
        let mut failures = self.failures.lock().expect("no code panics while holding the failures");
        let before = failures.get(&source).copied().unwrap_or(Failures { count: 0, last: now });
        let wait = before.wait().saturating_sub(now.duration_since(before.last));
        if !wait.is_zero() {
            let why = format!("连着输错太多次，{} 秒后再试", wait.as_secs() + 1);
            return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, why));
        }
        if hash(&[password]) == hash(&[&self.password]) {
            failures.remove(&source);
            return Ok(());
        }
        if failures.len() >= MAX_SOURCES && !failures.contains_key(&source) {
            // 记不下就忘掉最早的，新来的一定要记
            let oldest = failures.iter().min_by_key(|(_, f)| f.last).map(|(source, _)| *source);
            oldest.map(|source| failures.remove(&source));
        }
        failures.insert(source, Failures { count: before.count + 1, last: now });
        Err(ApiError::new(StatusCode::UNAUTHORIZED, "密码不对"))
    }

    fn proof(&self, token: &str) -> String {
        hash(&[token, &self.password])
    }
}

/// 各段先写长度，拼法不同就一定不同。
fn hash(parts: &[&str]) -> String {
    let mut all = Sha256::new();
    for part in parts {
        all.update((part.len() as u64).to_be_bytes());
        all.update(part);
    }
    format!("{:x}", all.finalize())
}

/// 从哪里来的。经配置里写明的代理时，取代理自己加上的最后一跳。
fn source(peer: SocketAddr, headers: &HeaderMap, proxies: &[Network]) -> IpAddr {
    let peer = peer.ip().to_canonical();
    let hops = headers.get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok());
    let last = hops.and_then(|v| v.rsplit(',').next()).and_then(|ip| ip.trim().parse().ok());
    let trusted = proxies.iter().any(|n| n.0.contains(&peer));
    if last.is_some() && !trusted {
        tracing::warn!("ignoring X-Forwarded-For from {peer}: if it is your proxy, add it to web.proxies");
    }
    let from = last.filter(|_| trusted).unwrap_or(peer);
    match from.to_canonical() {
        IpAddr::V4(ip) => ip.into(),
        // 一个用户分到的是一整段，里面的地址随便换
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64).into(),
    }
}

fn token(headers: &HeaderMap) -> Option<&str> {
    let cookies = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok());
    cookies.flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

/// 不带 `Secure` 时只用于 http 直连；经 HTTPS 代理的会带上。别的网站发来的 POST 不会带这个 cookie。
fn cookie(headers: &HeaderMap, value: &str, lasts: Duration) -> [(header::HeaderName, String); 1] {
    let https = headers.get("x-forwarded-proto").is_some_and(|v| v == "https");
    let secure = if https { "; Secure" } else { "" };
    let lasts = lasts.as_secs();
    [(header::SET_COOKIE, format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={lasts}{secure}"))]
}

#[derive(Deserialize)]
pub struct Password {
    password: String,
}

pub async fn login(
    State(web): State<Web>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Body(Password { password }): Body<Password>,
) -> Result<Response, ApiError> {
    let logins = &web.0.logins;
    logins.check(source(peer, &headers, &logins.proxies), &password, Instant::now())?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (token_hash, proof) = (hash(&[&token]), logins.proof(&token));
    let save = move |tx: &Transaction| {
        tx.execute("DELETE FROM login WHERE expires_at < ?1", [now()])?;
        let until = now() + LASTS.as_millis() as i64;
        tx.execute(
            "INSERT INTO login (token_hash, proof, expires_at) VALUES (?1, ?2, ?3)",
            (token_hash, proof, until),
        )?;
        Ok(())
    };
    web.0.db.write(save).await?;
    Ok((cookie(&headers, &token, LASTS), StatusCode::NO_CONTENT).into_response())
}

pub async fn logout(State(web): State<Web>, headers: HeaderMap) -> Result<Response, ApiError> {
    if let Some(token) = token(&headers) {
        let token_hash = hash(&[token]);
        let forget = move |tx: &Transaction| {
            notices::release_login(tx, &token_hash)?;
            Ok(tx.execute("DELETE FROM login WHERE token_hash = ?1", [token_hash])?)
        };
        web.0.db.write(forget).await?;
    }
    Ok((cookie(&headers, "", Duration::ZERO), StatusCode::NO_CONTENT).into_response())
}

/// 这是哪次登录。只用在要登录的接口里。
pub fn current(headers: &HeaderMap) -> Option<String> {
    token(headers).map(|token| hash(&[token]))
}

async fn valid(web: &Web, headers: &HeaderMap) -> Result<bool> {
    let Some(token) = token(headers) else { return Ok(false) };
    let (token_hash, proof) = (hash(&[token]), web.0.logins.proof(token));
    let find = "SELECT EXISTS (SELECT 1 FROM login WHERE token_hash = ?1 AND proof = ?2 AND expires_at >= ?3)";
    web.0.db.read(move |tx| Ok(tx.query_row(find, (token_hash, proof, now()), |r| r.get(0))?)).await
}

/// 等到登录失效：退出了，或者到期了。查不出来也当作失效，页面会重连，那时再核对。
pub async fn ended(web: &Web, headers: &HeaderMap) {
    loop {
        tokio::time::sleep(RECHECK).await;
        match valid(web, headers).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return tracing::error!("could not check a login: {e:#}"),
        }
    }
}

/// 别的网站（包括同一台机器上别的端口）的页面替用户发来的，不收。
/// 浏览器只在 HTTPS 和 localhost 上带这个头；没有它时靠 `SameSite`，挡得住别的网站，挡不住同一主机名的别的端口。
pub async fn same_origin(request: Request, next: Next) -> Result<Response, ApiError> {
    let site = request.headers().get("sec-fetch-site");
    if site.is_some_and(|site| site != "same-origin" && site != "none") {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "这个请求来自别的网站"));
    }
    Ok(next.run(request).await)
}

/// 没登录的一律 401。
pub async fn require(State(web): State<Web>, request: Request, next: Next) -> Result<Response, ApiError> {
    if !valid(&web, request.headers()).await? {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "没有登录"));
    }
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessing_gets_slower_for_that_source_only() {
        let logins = Logins::new("right".into(), vec![]);
        let (one, other) = ("1.1.1.1".parse().unwrap(), "2.2.2.2".parse().unwrap());
        let begun = Instant::now();
        let status = |source, password: &str, after: u64| {
            logins.check(source, password, begun + Duration::from_secs(after)).err().map(|e| e.status.as_u16())
        };
        for _ in 0..6 {
            assert_eq!(status(one, "wrong", 0), Some(401));
        }
        assert_eq!(status(one, "right", 1), Some(429), "even the right one has to wait");
        assert_eq!(status(other, "right", 1), None);
        assert_eq!(status(one, "wrong", 2), Some(401));
        assert_eq!(status(one, "right", 5), Some(429), "twice as long");
        assert_eq!(status(one, "right", 6), None);
        assert_eq!(status(one, "wrong", 6), Some(401), "a success starts over");
    }

    #[test]
    fn a_new_password_ends_every_login() {
        let proof = |password: &str| Logins::new(password.into(), vec![]).proof("token");
        assert_eq!(proof("old"), proof("old"));
        assert_ne!(proof("old"), proof("new"));
    }

    #[test]
    fn too_many_sources_do_not_lift_the_limit() {
        let (logins, now) = (Logins::new("right".into(), vec![]), Instant::now());
        for i in 0..MAX_SOURCES as u32 {
            let _ = logins.check(std::net::Ipv4Addr::from_bits(i).into(), "wrong", now);
        }
        let late = now + Duration::from_secs(1);
        let refused = (0..20).filter_map(|_| logins.check("9.9.9.9".parse().unwrap(), "wrong", late).err());
        assert_eq!(refused.filter(|e| e.status == StatusCode::TOO_MANY_REQUESTS).count(), 14);
        assert_eq!(logins.failures.lock().unwrap().len(), MAX_SOURCES);
    }

    #[test]
    fn only_a_configured_proxy_is_believed() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "9.9.9.9, 8.8.8.8".parse().unwrap());
        let from = |peer: &str| {
            source(peer.parse().unwrap(), &headers, &[Network::try_from("127.0.0.0/8".to_string()).unwrap()])
                .to_string()
        };
        assert_eq!(from("127.0.0.1:1"), "8.8.8.8");
        assert_eq!(from("[::ffff:127.0.0.1]:1"), "8.8.8.8");
        assert_eq!(from("192.168.1.2:1"), "192.168.1.2");
        assert_eq!(from("[2001:db8:1:2:3:4:5:6]:1"), "2001:db8:1:2::");
    }
}
