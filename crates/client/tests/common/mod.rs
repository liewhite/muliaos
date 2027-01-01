//! 真的服务端（自己的 tokio 运行时，停掉就像进程死了）。
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use muliao_protocol::{CallId, Operation, Shell};
use muliao_server::Config;
use muliao_server::execution::{self, ClientId, Execution, Request, SecretSource, Settled};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

pub struct TestVault;

impl SecretSource for TestVault {
    fn reveal(&self, names: &BTreeSet<String>) -> anyhow::Result<BTreeMap<String, String>> {
        anyhow::ensure!(!names.contains("MISSING"), "no secret MISSING");
        Ok(names
            .iter()
            .map(|n| (n.clone(), if n == "HUGE" { "x".repeat(2 << 20) } else { format!("value-of-{n}") }))
            .collect())
    }
}

pub struct Server {
    runtime: Runtime,
    pub execution: Execution,
    pub address: SocketAddr,
}

impl Server {
    pub fn start(data: &Path, address: Option<SocketAddr>) -> Self {
        let listener = TcpListener::bind(address.unwrap_or("127.0.0.1:0".parse().unwrap())).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = Runtime::new().unwrap();
        let config = Config { data_dir: data.to_path_buf(), listen: address };
        let execution = runtime.block_on(async {
            let execution = Execution::start(config.open_db().unwrap(), Arc::new(TestVault)).await.unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::spawn(axum_serve(listener, execution.clone()));
            execution
        });
        Self { runtime, execution, address }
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

    pub fn submit(&self, client: ClientId, cwd: &Path, operation: Operation) -> CallId {
        self.submit_with(client, cwd, operation, &[])
    }

    pub fn submit_with(&self, client: ClientId, cwd: &Path, operation: Operation, secrets: &[&str]) -> CallId {
        let request = Request {
            client,
            cwd: cwd.to_str().unwrap().into(),
            secrets: secrets.iter().map(|s| s.to_string()).collect(),
            operation,
        };
        self.block(self.execution.submit(request)).unwrap()
    }

    pub fn wait(&self, call: CallId) -> Settled {
        self.block(self.execution.wait(call)).unwrap()
    }
}

async fn axum_serve(listener: tokio::net::TcpListener, execution: Execution) {
    muliao_server::serve(listener, &execution).await.unwrap();
}

pub fn shell(command: &str) -> Operation {
    Operation::Shell(Shell { command: command.into(), timeout_ms: Some(30_000), output_limit: 10_000, log: None })
}

pub fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let begun = std::time::Instant::now();
    while !ready() {
        assert!(begun.elapsed() < Duration::from_secs(20), "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
