//! 真的服务端（自己的 tokio 运行时，停掉就像进程死了）。
#![allow(dead_code)]

pub mod model;

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use muliao_protocol::{CallId, Primitive, Secrets, Shell};
use muliao_server::db::Db;
use muliao_server::execution::{
    self, Call, ClientId, Execution, Request, Reveal, RevealError, SecretRef, SecretSource, Settled, SubmitError,
};
use muliao_server::models::Models;
use muliao_server::sessions::{Agents, Profile, ProfileOf, Sessions};
use muliao_server::tools::{self, Workspace};
use muliao_server::{Config, DataLock};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

/// 引用写什么就得什么，除了几个特别的。
#[derive(Default)]
pub struct TestVault {
    asked: AtomicUsize,
}

impl SecretSource for TestVault {
    fn reveal(&self, refs: BTreeMap<String, SecretRef>) -> Reveal {
        if refs.values().any(|SecretRef(name)| name == "STUCK") {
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

/// agent 名就写明了它的工作目录：`<客户端>|<路径>`。
struct TestAgents;

impl Agents for TestAgents {
    fn profile(&self, name: &str) -> ProfileOf {
        let profile = name.split_once('|').map(|(client, path)| Profile {
            name: name.into(),
            description: "测试".into(),
            model: None,
            workspace: Workspace { client: client.parse().unwrap(), path: path.into() },
        });
        Box::pin(async { profile.ok_or_else(|| anyhow::anyhow!("no such agent")) })
    }
}

pub struct Server {
    runtime: Runtime,
    db: Db,
    pub execution: Execution,
    pub sessions: Sessions,
    models: SocketAddr,
    pub address: SocketAddr,
    _lock: DataLock,
}

impl Server {
    pub fn start(data: &Path, address: Option<SocketAddr>) -> Self {
        // 没人监听的端口
        Self::with_models(data, address, "127.0.0.1:9".parse().unwrap())
    }

    /// `models`：假的模型服务商在哪里。
    pub fn with_models(data: &Path, address: Option<SocketAddr>, models: SocketAddr) -> Self {
        let listener = TcpListener::bind(address.unwrap_or("127.0.0.1:0".parse().unwrap())).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = Runtime::new().unwrap();
        let config = config(data, address, models);
        let lock = config.lock().unwrap().expect("no other server uses this data");
        let (db, execution, sessions) = runtime.block_on(async {
            let db = config.migrate_db(&lock).unwrap();
            let execution = Execution::start(db.clone(), Arc::new(TestVault::default())).await.unwrap();
            let models = Models::new(config.models).unwrap();
            let (agents, tools) = (Arc::new(TestAgents), tools::builtin());
            let sessions = Sessions::start(db.clone(), execution.clone(), models, agents, tools, config.sessions);
            let sessions = sessions.await.unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::spawn(axum_serve(listener, execution.clone()));
            (db, execution, sessions)
        });
        Self { runtime, db, execution, sessions, models, address, _lock: lock }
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
        let config = config(data, self.address, self.models);
        self.block(async { execution::add_client(&config.open_db().unwrap(), "test").await.unwrap() })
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
        [sessions]
        compact_above = 10000
        [models]
        default = "fake:model"
        [models.providers.fake]
        protocol = "anthropic"
        base_url = "http://{models}"
        api_key = "key"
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

async fn axum_serve(listener: tokio::net::TcpListener, execution: Execution) {
    muliao_server::serve(listener, &execution).await.unwrap();
}

pub fn shell(command: &str) -> Shell {
    let output_limit = 10_000.try_into().unwrap();
    Shell { command: command.into(), timeout_ms: Some(30_000), output_limit, log: None }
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
        Self(Command::new(env!("CARGO_BIN_EXE_muliao-client")).arg(&config).spawn().unwrap())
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
