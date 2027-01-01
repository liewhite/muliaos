use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};
use muliao_server::execution::{self, Execution, Reveal, RevealError, SecretRef, SecretSource};
use muliao_server::models::Models;
use muliao_server::sessions::{Agents, ProfileOf, Sessions};
use muliao_server::{Config, tools};

const USAGE: &str = "usage: muliao-server serve <config.toml>
       muliao-server client add <config.toml> <name>";

/// vault 还没做：要 secret 的执行都不开始。
struct NoVault;

impl SecretSource for NoVault {
    fn reveal(&self, _: BTreeMap<String, SecretRef>) -> Reveal {
        Box::pin(async { Err(RevealError::Denied("this server has no secrets yet".into())) })
    }
}

/// agent 的资料还没做：建不了会话。
struct NoAgents;

impl Agents for NoAgents {
    fn profile(&self, name: &str) -> ProfileOf {
        let name = name.to_string();
        Box::pin(async move { bail!("this server has no agents yet, so no {name}") })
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
            let config = Config::load(Path::new(config))?;
            // 服务端在跑就用它的库，没在跑就自己占住
            let lock = config.lock()?;
            let db = match &lock {
                Some(lock) => config.migrate_db(lock)?,
                None => config.open_db()?,
            };
            let (id, token) = execution::add_client(&db, name).await?;
            println!("client {id}\ntoken = \"{token}\"");
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

async fn serve(config: Config) -> Result<()> {
    let Some(lock) = config.lock()? else { bail!("another muliao-server is using {}", config.data_dir.display()) };
    let db = config.migrate_db(&lock)?;
    let models = Models::new(config.models)?;
    let execution = Execution::start(db.clone(), Arc::new(NoVault)).await?;
    let _sessions =
        Sessions::start(db, execution.clone(), models, Arc::new(NoAgents), tools::builtin(), config.sessions).await?;
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    // 直接退出就行：每一步都已落盘，在跑的命令归客户端
    muliao_server::serve(listener, &execution).await
}
