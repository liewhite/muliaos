//! 真的服务端（自己的 tokio 运行时，停掉就像进程死了）。
#![allow(dead_code)]

pub mod model;
pub mod page;
pub mod world;

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use muliao_protocol::{CallId, Primitive, Secrets, Shell, Streams};
use muliao_server::agents::AgentId;
use muliao_server::db::Db;
use muliao_server::execution::{
    self, Call, ClientId, Execution, Request, Reveal, RevealError, SecretRef, SecretSource, Settled, SubmitError,
};
use muliao_server::roster::NewAgent;
use muliao_server::sessions::Sessions;
use muliao_server::vault::Vault;
use muliao_server::web::Web;
use muliao_server::{Config, DataLock, Platform};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

/// 向 [`TestVault`] 要过几次永远等不到的。只有一个测试要它。
pub static STUCK: AtomicUsize = AtomicUsize::new(0);

/// 引用写什么就得什么，除了几个特别的。
#[derive(Default)]
pub struct TestVault {
    asked: AtomicUsize,
}

impl SecretSource for TestVault {
    fn reveal(&self, refs: BTreeMap<String, SecretRef>) -> Reveal {
        if refs.values().any(|SecretRef(name)| name == "STUCK") {
            STUCK.fetch_add(1, Ordering::SeqCst);
            return Box::pin(std::future::pending());
        }
        let first = self.asked.fetch_add(1, Ordering::SeqCst) == 0;
        let value = move |SecretRef(name): SecretRef| match name.as_str() {
            "MISSING" => Err(RevealError::Denied("no secret MISSING".into())),
            "FLAKY" if first => Err(RevealError::Unavailable("the vault is busy".into())),
            "HUGE" => Ok("x".repeat(2 << 20)),
            _ => Ok(format!("value-of-{name}")),
        };
        let secrets = refs.into_iter().map(|(variable, r)| Ok((variable, value(r)?))).collect::<Result<_, _>>();
        Box::pin(async { secrets.map(Secrets) })
    }
}

pub struct Server {
    runtime: Runtime,
    pub db: Db,
    pub execution: Execution,
    pub sessions: Sessions,
    pub vault: Vault,
    pub platform: Platform,
    models: SocketAddr,
    pub address: SocketAddr,
    _lock: DataLock,
}

impl Server {
    pub fn start(data: &Path, address: Option<SocketAddr>) -> Self {
        // 没人监听的端口
        Self::start_with(data, address, "127.0.0.1:9".parse().unwrap(), |_| Arc::new(TestVault::default()))
    }

    /// `models`：假的模型服务商在哪里。用真的 vault。
    pub fn with_models(data: &Path, address: Option<SocketAddr>, models: SocketAddr) -> Self {
        Self::start_with(data, address, models, |vault| Arc::new(vault.clone()))
    }

    fn start_with(
        data: &Path,
        address: Option<SocketAddr>,
        models: SocketAddr,
        secrets: impl FnOnce(&Vault) -> Arc<dyn SecretSource>,
    ) -> Self {
        // 原地重起时，那个端口可能正被别的测试的连接临时占着
        let mut listener = None;
        until("the address is free", || {
            listener = TcpListener::bind(address.unwrap_or("127.0.0.1:0".parse().unwrap())).ok();
            listener.is_some()
        });
        let listener = listener.unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = Runtime::new().unwrap();
        let config = config(data, address, models);
        let lock = config.lock().unwrap().expect("no other server uses this data");
        let (db, execution, vault, platform) = runtime.block_on(async {
            let db = config.migrate_db(&lock).unwrap();
            let files = config.open_files().unwrap();
            let vault = Vault::open(db.clone(), config.vault.clone()).await.unwrap();
            let execution = Execution::start(db.clone(), secrets(&vault)).await.unwrap();
            let mut platform = Platform::new(&db, &vault, files, &config).unwrap();
            platform.start(&execution).await.unwrap();
            let web = Web::new(db.clone(), &platform, &execution, config.web, config.transcription).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::spawn(axum_serve(listener, execution.clone(), web));
            (db, execution, vault, platform)
        });
        let sessions = platform.sessions.clone();
        Self { runtime, db, execution, sessions, vault, platform, models, address, _lock: lock }
    }

    /// 像进程被杀一样停下，返回地址以便原地重起。
    pub fn kill(self) -> SocketAddr {
        self.runtime.shutdown_timeout(Duration::from_secs(5));
        self.address
    }

    pub fn block<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(40), work).await.expect("the test took too long")
        })
    }

    pub fn spawn<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> JoinHandle<T> {
        self.runtime.spawn(work)
    }

    pub fn add_client(&self, data: &Path) -> (ClientId, String) {
        self.add_client_named(data, "test")
    }

    pub fn add_client_named(&self, data: &Path, name: &str) -> (ClientId, String) {
        let config = config(data, self.address, self.models);
        self.block(async { execution::add_client(&config.open_db().unwrap(), name).await.unwrap() })
    }

    /// 连上过，知道了它是什么机器。
    pub fn knows(&self, client: ClientId) -> bool {
        let clients = self.block(self.db.read(execution::clients)).unwrap();
        clients.iter().any(|c| c.id == client && c.machine.is_some())
    }

    /// 其余字段见 [`NewAgent`]。
    pub fn add_agent(&self, client: ClientId, new: serde_json::Value) -> AgentId {
        let (roster, new): (_, NewAgent) = (self.platform.roster.clone(), serde_json::from_value(new).unwrap());
        self.block(async {
            let new = roster.vet(new).await.unwrap();
            self.db.write(move |tx| Ok(roster.create(tx, new, Some(client))?.id)).await.unwrap()
        })
    }

    pub fn submit<P: Primitive>(&self, client: ClientId, cwd: &Path, operation: P) -> Call<P> {
        self.submit_with(client, cwd, operation, &[])
    }

    pub fn submit_with<P: Primitive>(&self, client: ClientId, cwd: &Path, operation: P, secrets: &[&str]) -> Call<P> {
        self.try_submit(request(client, cwd, operation, secrets)).unwrap()
    }

    pub fn try_submit<P: Primitive>(&self, request: Request<P>) -> Result<Call<P>, SubmitError> {
        let (call, execution) = (Call::new(), self.execution.clone());
        let notice = self.block(self.db.write(move |tx| Ok(execution.submit(tx, call, request)))).unwrap()?;
        notice.send();
        Ok(call)
    }

    pub fn release(&self, id: CallId) -> anyhow::Result<()> {
        self.block(self.db.write(move |tx| execution::release(tx, id)))
    }

    pub fn abandon(&self, id: CallId) -> Settled {
        let execution = self.execution.clone();
        let (settled, notice) = self.block(self.db.write(move |tx| execution.abandon(tx, id))).unwrap();
        notice.send();
        settled
    }

    /// 库里还有几次执行。
    pub fn executions(&self) -> i64 {
        let count = |tx: &rusqlite::Transaction| Ok(tx.query_row("SELECT count(*) FROM execution", [], |r| r.get(0))?);
        self.block(self.db.read(count)).unwrap()
    }

    pub fn wait<P: Primitive>(&self, call: Call<P>) -> Settled<P::Done> {
        self.block(self.execution.wait(call)).unwrap()
    }
}

fn config(data: &Path, listen: SocketAddr, models: SocketAddr) -> Config {
    let text = format!(
        r#"
        data_dir = "{}"
        listen = "{listen}"
        timezone = "Asia/Shanghai"
        [vault]
        key = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
        [web]
        password = "open sesame"
        [push]
        subject = "mailto:test@example.com"
        [sessions]
        compact_above = 10000
        [models]
        default = "fake:model"
        [models.providers.fake]
        protocol = "anthropic"
        base_url = "http://{models}"
        api_key = "key"
        [web_tools]
        api_key = "web key"
        base_url = "http://{models}/web"
        [transcription]
        api_key = "voice key"
        model = "listens"
        base_url = "http://{models}/voice"
        max_bytes = 2000000
        language_hints = ["zh"]
        "#,
        data.display()
    );
    toml::from_str(&text).unwrap()
}

/// 每个 secret 注入到与引用同名的环境变量。
pub fn request<P>(client: ClientId, cwd: &Path, operation: P, secrets: &[&str]) -> Request<P> {
    let secrets = secrets.iter().map(|s| (s.to_string(), SecretRef(s.to_string()))).collect();
    Request { client, cwd: cwd.to_str().unwrap().into(), secrets, operation }
}

async fn axum_serve(listener: tokio::net::TcpListener, execution: Execution, web: Web) {
    muliao_server::serve(listener, &execution, web).await.unwrap();
}

pub fn shell(command: &str) -> Shell {
    let output_limit = 10_000.try_into().unwrap();
    Shell { command: command.into(), timeout_ms: Some(30_000), output_limit, streams: Streams::Merged }
}

pub fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let begun = std::time::Instant::now();
    while !ready() {
        assert!(begun.elapsed() < Duration::from_secs(20), "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 真的客户端进程。
pub struct Client(Child);

impl Client {
    pub fn start(state: &Path, server: SocketAddr, token: &str) -> Self {
        let config = state.with_extension("toml");
        let text = format!("server = \"ws://{server}\"\ntoken = \"{token}\"\nstate_dir = \"{}\"\n", state.display());
        fs::write(&config, text).unwrap();
        // 不碰这台机器真的主目录
        let home = state.with_extension("home");
        fs::create_dir_all(&home).unwrap();
        Self(Command::new(env!("CARGO_BIN_EXE_muliao-client")).arg(&config).env("HOME", home).spawn().unwrap())
    }

    /// SIGKILL，像掉电或崩溃。
    pub fn crash(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }

    pub fn quit(mut self) {
        // SAFETY: 只发信号给自己起的子进程
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
