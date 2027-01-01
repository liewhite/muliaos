use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use muliao_server::Config;
use muliao_server::execution::{self, Execution, SecretSource};

const USAGE: &str = "usage: muliao-server serve <config.toml>
       muliao-server client add <config.toml> <name>";

/// vault 还没做：要 secret 的执行都不开始。
struct NoVault;

impl SecretSource for NoVault {
    fn reveal(&self, names: &BTreeSet<String>) -> Result<BTreeMap<String, String>> {
        ensure!(names.is_empty(), "this server has no secrets yet");
        Ok(BTreeMap::new())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["serve", config] => serve(Config::load(Path::new(config))?).await,
        ["client", "add", config, name] => {
            let (id, token) = execution::add_client(&Config::load(Path::new(config))?.open_db()?, name).await?;
            println!("client {id}\ntoken = \"{token}\"");
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

async fn serve(config: Config) -> Result<()> {
    let _lock = config.lock()?;
    let execution = Execution::start(config.open_db()?, Arc::new(NoVault)).await?;
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    // 直接退出就行：每一步都已落盘，在跑的命令归客户端
    muliao_server::serve(listener, &execution).await
}
