//! HTTP server 的 OAuth 登录：用户在网页上点「登录」，到对方的授权页同意，回调落回平台，换来的凭据存下，
//! 此后连它时带上、到期自动续。协议（发现授权服务器、注册客户端、PKCE、resource 参数、续期）全由 rmcp 按 MCP 授权规范做，
//! 这里只管凭据存在哪里、回调对上哪一次登录。
//!
//! 凭据每个 server 一份，能用这个 server 的 agent 都用它；用主密钥加密存在 `mcp_login`，不是 secret，agent 拿不到。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use reqwest_mcp::Url;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialRefreshGuard,
    CredentialStore, StoredCredentials,
};
use rusqlite::{OptionalExtension, Transaction};

use crate::db::Db;
use crate::refuse;
use crate::vault::Vault;

/// 回调在平台上的路径。
pub const BACK: &str = "/api/mcp/login/back";
/// 去授权页之后多久内回来算数。
const PENDING: Duration = Duration::from_secs(15 * 60);
/// 动态注册时报的客户端名。
const CLIENT_NAME: &str = "muliao";

/// 已经登录的 server。
pub fn logged_in(tx: &Transaction) -> Result<HashSet<String>> {
    let mut stmt = tx.prepare("SELECT server FROM mcp_login")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn is_logged_in(tx: &Transaction, server: &str) -> Result<bool> {
    Ok(tx.query_row("SELECT EXISTS (SELECT 1 FROM mcp_login WHERE server = ?1)", [server], |r| r.get(0))?)
}

/// 退出登录；server 删了、地址改了也要调。
pub fn forget(tx: &Transaction, server: &str) -> Result<()> {
    tx.execute("DELETE FROM mcp_login WHERE server = ?1", [server])?;
    Ok(())
}

/// 走到一半的登录：等着用户从授权页回来。
struct Pending {
    server: String,
    session: AuthorizationSession,
    since: Instant,
}

#[derive(Clone)]
pub struct Logins {
    db: Db,
    vault: Vault,
    /// 键是发给授权页的 `state`。服务端重启就没了，用户重新点一次登录
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    /// 续期一次只一个：对方换发新的 refresh token 时，同时续的那个会被拒
    refreshing: Arc<tokio::sync::Mutex<()>>,
}

impl Logins {
    pub fn new(db: Db, vault: Vault) -> Self {
        Self { db, vault, pending: Arc::default(), refreshing: Arc::default() }
    }

    /// 开始登录：返回要让用户打开的授权页。`origin` 是用户打开平台网页用的地址，回调回到那里。
    pub async fn begin(&self, server: &str, url: &str, origin: &str) -> Result<String> {
        if url.contains("${vault:") {
            refuse!("地址里引用了 secret 的 server 不支持登录");
        }
        let back = match Url::parse(origin).ok().filter(|o| matches!(o.scheme(), "http" | "https")) {
            Some(origin) => origin.join(BACK)?.to_string(),
            None => refuse!("看不出平台网页的地址，回调没处落"),
        };
        let not_found = |e| refusal("找不到它的授权服务器", e);
        let mut manager = self.manager(server, url).await.map_err(not_found)?;
        manager.set_metadata(manager.resolve_metadata().await.map_err(not_found)?.metadata);
        let request = AuthorizationRequest::new(&back).with_client_name(CLIENT_NAME).with_application_type("web");
        let session = match AuthorizationSession::new(manager, request).await {
            Ok(session) => session,
            Err((_, e)) => return Err(refusal("没能向它的授权服务器登记", e)),
        };
        let page = session.get_authorization_url().to_string();
        let Some(state) = Url::parse(&page)?.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.into_owned())
        else {
            anyhow::bail!("rmcp made an authorization URL without state");
        };
        let mut pending = self.pending.lock().expect("never poisoned");
        pending.retain(|_, p| p.since.elapsed() < PENDING);
        pending.insert(state, Pending { server: server.to_string(), session, since: Instant::now() });
        Ok(page)
    }

    /// 用户从授权页回来了：换来凭据存下，返回是哪个 server。对不上、对方拒绝都是拒绝。
    pub async fn finish(&self, state: &str, code: &str, issuer: Option<&str>) -> Result<String> {
        let found = self.pending.lock().expect("never poisoned").remove(state);
        let Some(Pending { server, session, since }) = found.filter(|p| p.since.elapsed() < PENDING) else {
            refuse!("这次登录已经过期或用过了，回到 MCP 页面重新点登录");
        };
        // 凭据由 rmcp 经 [`Store`] 存下
        match session.handle_callback_with_issuer(code, state, issuer).await {
            Ok(_) => Ok(server),
            Err(e) => {
                tracing::info!("MCP server {server} login started {:?} ago failed: {e}", since.elapsed());
                Err(refusal("换取登录凭据失败", e))
            }
        }
    }

    /// 以存下的凭据连它用的；凭据没了或不是这个授权服务器发的，是 `Err`，要重新登录。
    pub async fn authorized(&self, server: &str, url: &str) -> Result<AuthorizationManager, String> {
        let mut manager = self.manager(server, url).await.map_err(|e| e.to_string())?;
        match manager.initialize_from_store().await {
            Ok(true) => Ok(manager),
            Ok(false) => Err(RELOGIN.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }

    async fn manager(&self, server: &str, url: &str) -> Result<AuthorizationManager, AuthError> {
        // 配置只有用户能改，内网的 server 是正常用法
        let mut manager = AuthorizationManager::new_allowing_private_addresses(url).await?;
        let store = Store {
            db: self.db.clone(),
            vault: self.vault.clone(),
            server: server.to_string(),
            refreshing: self.refreshing.clone(),
        };
        manager.set_credential_store(store);
        Ok(manager)
    }
}

pub const RELOGIN: &str = "登录已失效，要用户在「AI 资产 → MCP」里重新点它的「登录」";

fn refusal(what: &str, e: AuthError) -> anyhow::Error {
    crate::refused::Refused(format!("{what}：{e}")).into()
}

/// 凭据存在库里，一个 server 一份。
struct Store {
    db: Db,
    vault: Vault,
    server: String,
    refreshing: Arc<tokio::sync::Mutex<()>>,
}

fn broken(e: impl std::fmt::Display) -> AuthError {
    AuthError::CredentialStoreError(e.to_string())
}

impl Store {
    fn open(&self, sealed: Option<String>) -> Result<Option<StoredCredentials>, AuthError> {
        let Some(sealed) = sealed else { return Ok(None) };
        match self.vault.unseal(&sealed) {
            // 主密钥换过：当作没登录
            None => Ok(None),
            Some(plain) => serde_json::from_slice(&plain).map(Some).map_err(broken),
        }
    }

    async fn sealed(&self) -> Result<Option<String>, AuthError> {
        let server = self.server.clone();
        let query = move |tx: &Transaction| {
            let sealed = tx.query_row("SELECT sealed FROM mcp_login WHERE server = ?1", [server], |r| r.get(0));
            Ok(sealed.optional()?)
        };
        self.db.read(query).await.map_err(broken)
    }
}

#[async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let sealed = self.sealed().await?;
        self.open(sealed)
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let sealed = self.vault.seal(&serde_json::to_vec(&credentials).map_err(broken)?);
        let server = self.server.clone();
        let save = move |tx: &Transaction| {
            // server 刚被删掉就不存了
            tx.execute(
                "INSERT INTO mcp_login (server, sealed) SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM mcp_server WHERE name = ?1)
                 ON CONFLICT (server) DO UPDATE SET sealed = ?2",
                (server, sealed),
            )?;
            Ok(())
        };
        self.db.write(save).await.map_err(broken)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        let server = self.server.clone();
        self.db.write(move |tx| forget(tx, &server)).await.map_err(broken)
    }

    /// 对方明确不认这个 refresh token 了：还是这一份就删掉，页面上显示成没登录。
    async fn on_refresh_token_rejected(&self, rejected: &StoredCredentials) -> Result<(), AuthError> {
        let same = |now: &StoredCredentials| {
            serde_json::to_value(&now.token_response).ok() == serde_json::to_value(&rejected.token_response).ok()
        };
        if self.load().await?.is_some_and(|now| same(&now)) {
            self.clear().await?;
        }
        Ok(())
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        Ok(Some(CredentialRefreshGuard::new(self.refreshing.clone().lock_owned().await)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::{Form, State};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::{Value, json};

    use super::*;
    use crate::vault;

    /// 一个要 OAuth 的 server 和它的授权服务器，只答登录要用的几处。第几次发令牌就在令牌后面带第几。
    async fn provider() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (me, issued) = (base.clone(), Arc::new(AtomicUsize::new(0)));
        let resource = json!({ "resource": format!("{me}/mcp"), "authorization_servers": [me] });
        let server = json!({
            "issuer": me,
            "authorization_endpoint": format!("{me}/authorize"),
            "token_endpoint": format!("{me}/token"),
            "registration_endpoint": format!("{me}/register"),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
        });
        let token = async |State(issued): State<Arc<AtomicUsize>>, Form(form): Form<HashMap<String, String>>| {
            let n = issued.fetch_add(1, Ordering::SeqCst) + 1;
            let good = match form["grant_type"].as_str() {
                "authorization_code" => form["code"] == "the-code" && form.contains_key("code_verifier"),
                "refresh_token" => form["refresh_token"] == format!("r{}", n - 1),
                _ => false,
            };
            match good {
                // 第一次发的马上就到期，好试续期
                true => Ok(Json(json!({
                    "access_token": format!("a{n}"), "token_type": "Bearer",
                    "expires_in": if n == 1 { 0 } else { 3600 }, "refresh_token": format!("r{n}"),
                }))),
                false => Err((axum::http::StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_grant" })))),
            }
        };
        let register = async |Json(asked): Json<Value>| {
            Json(json!({ "client_id": "c1", "redirect_uris": asked["redirect_uris"] }))
        };
        let app = Router::new()
            .route("/.well-known/oauth-protected-resource/mcp", get(async move || Json(resource.clone())))
            .route("/.well-known/oauth-authorization-server", get(async move || Json(server.clone())))
            .route("/register", post(register))
            .route("/token", post(token))
            .with_state(issued);
        tokio::spawn(async move { axum::serve(listener, app).await });
        base
    }

    async fn logins() -> (Logins, Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::migrate(&dir.path().join("t.db"), &[vault::SCHEMA, super::super::SCHEMA]).unwrap();
        let settings = serde_json::from_value(json!({ "key": vault::new_key() })).unwrap();
        let vault = Vault::open(db.clone(), settings).await.unwrap();
        db.write(|tx| {
            tx.execute("INSERT INTO mcp_server (name, enabled, transport) VALUES ('x', 1, '')", [])?;
            Ok(())
        })
        .await
        .unwrap();
        (Logins::new(db.clone(), vault), db, dir)
    }

    #[tokio::test]
    async fn a_login_is_kept_and_renewed() {
        let (base, (logins, db, _dir)) = (provider().await, logins().await);
        let url = format!("{base}/mcp");
        assert!(logins.authorized("x", &url).await.is_err(), "not logged in yet");

        let page = Url::parse(&logins.begin("x", &url, "https://muliao.example").await.unwrap()).unwrap();
        let asked: HashMap<_, _> = page.query_pairs().into_owned().collect();
        assert!(page.as_str().starts_with(&format!("{base}/authorize")), "{page}");
        assert_eq!(asked["redirect_uri"], "https://muliao.example/api/mcp/login/back");
        assert_eq!((asked["client_id"].as_str(), asked["code_challenge_method"].as_str()), ("c1", "S256"));
        assert_eq!(asked["resource"], url);

        let state = &asked["state"];
        let wrong = logins.finish("not-the-state", "the-code", None).await.unwrap_err();
        assert!(wrong.to_string().contains("过期"), "{wrong}");
        assert_eq!(logins.finish(state, "the-code", None).await.unwrap(), "x");
        assert!(logins.finish(state, "the-code", None).await.is_err(), "a login is finished only once");
        assert!(db.read(|tx| is_logged_in(tx, "x")).await.unwrap());

        // 第一份已经到期：用它时自动续，续来的存下，下次接着用
        let manager = logins.authorized("x", &url).await.unwrap();
        assert_eq!(manager.get_access_token().await.unwrap(), "a2");
        let again = logins.authorized("x", &url).await.unwrap();
        assert_eq!(again.get_access_token().await.unwrap(), "a2");

        db.write(|tx| forget(tx, "x")).await.unwrap();
        assert!(logins.authorized("x", &url).await.is_err(), "logged out");
    }

    #[tokio::test]
    async fn a_login_needs_a_server_without_secrets_in_its_address_and_a_known_origin() {
        let (logins, _db, _dir) = logins().await;
        let secret = logins.begin("x", "https://a.example/mcp?k=${vault:K}", "https://m.example").await;
        assert!(secret.unwrap_err().to_string().contains("secret"));
        let origin = logins.begin("x", "https://a.example/mcp", "null").await;
        assert!(origin.unwrap_err().to_string().contains("回调"));
    }
}
