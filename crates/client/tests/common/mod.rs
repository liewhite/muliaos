//! 真的服务端（自己的 tokio 运行时，停掉就像进程死了）。
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use muliao_protocol::{Primitive, Secrets, Shell};
use muliao_server::execution::{
    self, Call, ClientId, Execution, Request, Reveal, RevealError, SecretRef, SecretSource, Settled,
};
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

pub struct Server {
    runtime: Runtime,
    pub execution: Execution,
    pub address: SocketAddr,
    _lock: DataLock,
}

impl Server {
    pub fn start(data: &Path, address: Option<SocketAddr>) -> Self {
        let listener = TcpListener::bind(address.unwrap_or("127.0.0.1:0".parse().unwrap())).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = Runtime::new().unwrap();
        let config = Config { data_dir: data.to_path_buf(), listen: address };
        let lock = config.lock().unwrap().expect("no other server uses this data");
        let execution = runtime.block_on(async {
            let db = config.migrate_db(&lock).unwrap();
            let execution = Execution::start(db, Arc::new(TestVault::default())).await.unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::spawn(axum_serve(listener, execution.clone()));
            execution
        });
        Self { runtime, execution, address, _lock: lock }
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
        let config = Config { data_dir: data.to_path_buf(), listen: self.address };
        self.block(async { execution::add_client(&config.open_db().unwrap(), "test").await.unwrap() })
    }

    pub fn submit<P: Primitive>(&self, client: ClientId, cwd: &Path, operation: P) -> Call<P> {
        self.submit_with(client, cwd, operation, &[])
    }

    pub fn submit_with<P: Primitive>(&self, client: ClientId, cwd: &Path, operation: P, secrets: &[&str]) -> Call<P> {
        let call = Call::new();
        self.block(self.execution.submit(call, request(client, cwd, operation, secrets))).unwrap();
        call
    }

    pub fn wait<P: Primitive>(&self, call: Call<P>) -> Settled<P::Done> {
        self.block(self.execution.wait(call)).unwrap()
    }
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
