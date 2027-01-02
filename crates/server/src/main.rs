use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use muliao_server::execution::{self, Execution};
use muliao_server::roster::NewAgent;
use muliao_server::sessions::{Mail, Origin};
use muliao_server::vault::{self, Secret, Vault};
use muliao_server::web::Web;
use muliao_server::{Config, DataLock, Platform, agents, backups, db::Db, import};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "usage: muliao-server serve <config.toml>
       muliao-server key                                      print a new vault.key
       muliao-server backup <config.toml>                     copies the database next to itself, keeps the last 2
       muliao-server backup mark <config.toml>                before restoring an off-site copy: what it must contain
       muliao-server backup verify <config.toml> <copy.db>    checks a restored copy, so nobody is told backups are broken
       muliao-server backup off <config.toml>                 backups were turned off on purpose, stop saying so
       muliao-server client add <config.toml> <name>
       muliao-server agent add <config.toml> <agent.toml>
       muliao-server session add <config.toml> <agent> <text>   the agent starts on it when the server next starts
       muliao-server secret set <config.toml> <NAME> <shell|scripts> <description>   reads the value from stdin
       muliao-server import <config.toml> <old home> --client <client id> [--provider <old>=<new>]...   moves the old system's data into an empty data_dir
       muliao-server import --check <config.toml>             checks the moved data, sends nothing";

/// 留最近几份备份。
const BACKUPS: usize = 2;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        // rmcp 的日志会带上地址和对方说的话，里面可能有密钥；出了什么错我们自己会说
        .with_env_filter(tracing_subscriber::EnvFilter::new("info,rmcp=off"))
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["serve", config] => serve(load(config)?).await,
        ["key"] => {
            println!("{}", vault::new_key());
            Ok(())
        }
        ["backup", config] => {
            let config = load(config)?;
            let (db, _lock) = open(&config)?;
            println!("{}", db.backup(&config.data_dir.join("backups"), BACKUPS).await?.display());
            Ok(())
        }
        // 服务端正在升级或没在跑时不去抢着升，等下一次
        ["backup", "mark", config] => backups::mark(&load(config)?.open_db()?).await,
        ["backup", "verify", config, copy] => backups::verify(&load(config)?.open_db()?, Path::new(copy)).await,
        ["backup", "off", config] => backups::forget(&load(config)?.open_db()?).await,
        ["client", "add", config, name] => {
            let (db, _lock) = open(&load(config)?)?;
            let (id, token) = execution::add_client(&db, name).await?;
            println!("client {id}\ntoken = \"{token}\"");
            Ok(())
        }
        ["agent", "add", config, agent] => {
            let config = load(config)?;
            let text = std::fs::read_to_string(agent).with_context(|| format!("read {agent}"))?;
            let new: NewAgent = toml::from_str(&text).with_context(|| format!("parse {agent}"))?;
            let (db, _lock) = open(&config)?;
            let files = config.open_files()?;
            let vault = Vault::open(db.clone(), config.vault.clone()).await?;
            let Platform { roster, .. } = Platform::new(&db, &vault, files, &config)?;
            let new = roster.vet(new).await?;
            let agents::Agent { id, config, .. } = db.write(move |tx| roster.create(tx, new, None)).await?;
            println!("agent {id} ({}), working in {}", config.name, config.workspace.path);
            Ok(())
        }
        ["session", "add", config, agent, text] => {
            let config = load(config)?;
            let (db, _lock) = open(&config)?;
            let files = config.open_files()?;
            let vault = Vault::open(db.clone(), config.vault.clone()).await?;
            let Platform { sessions, .. } = Platform::new(&db, &vault, files, &config)?;
            let (agent, mail) = (agent.to_string(), Mail::other(Origin::Cli, "命令行", *text));
            // 唤醒只在这个进程里有用，不要
            let id = db.write(move |tx| Ok(sessions.open(tx, agents::named(tx, &agent)?.id, None, mail)?.0)).await?;
            println!("session {id}");
            Ok(())
        }
        ["secret", "set", config, name, usage, description] => {
            let config = load(config)?;
            let usage = usage.parse().map_err(anyhow::Error::msg)?;
            let mut value = String::new();
            std::io::stdin().read_to_string(&mut value).context("read the value from stdin")?;
            // 多行的（如私钥）要留着中间的换行，只去掉 echo 加的那一个
            let value = value.strip_suffix('\n').unwrap_or(&value).to_string();
            let (db, _lock) = open(&config)?;
            let secret = Secret {
                name: name.to_string(),
                owner: None,
                description: description.to_string(),
                usage,
                value: vault::Value::text(value),
            };
            Vault::open(db, config.vault).await?.put(secret).await
        }
        ["import", "--check", config] => {
            print!("{}", import::check(Path::new(config)).await?);
            Ok(())
        }
        ["import", config, home, "--client", client, providers @ ..] => {
            let config = load(config)?;
            let import::Done { report, token } =
                import::import(&config, Path::new(home), client.parse()?, &renamed(providers)?)?;
            // 只在这时看得到，先说
            if let Some(token) = token {
                println!("client {client}\ntoken = \"{token}\"\n");
            }
            print!("{report}");
            let beside = config.data_dir.parent().context("data_dir is the root")?.join("import-report.md");
            std::fs::write(&beside, report).with_context(|| format!("write {}", beside.display()))?;
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

/// `--provider 旧名=新名`，可以有几个。
fn renamed(args: &[&str]) -> Result<Vec<import::Renamed>> {
    let pairs = args.chunks(2).map(|pair| match pair {
        ["--provider", renamed] => renamed.parse(),
        _ => bail!(USAGE),
    });
    pairs.collect()
}

fn load(path: &str) -> Result<Config> {
    Config::load(Path::new(path))
}

/// 服务端在跑就用它的库，没在跑就自己占住。
fn open(config: &Config) -> Result<(Db, Option<DataLock>)> {
    let lock = config.lock()?;
    let db = match &lock {
        Some(lock) => config.migrate_db(lock)?,
        None => config.open_db()?,
    };
    Ok((db, lock))
}

async fn serve(config: Config) -> Result<()> {
    let Some(lock) = config.lock()? else { bail!("another muliao-server is using {}", config.data_dir.display()) };
    let db = config.migrate_db(&lock)?;
    let files = config.open_files()?;
    let vault = Vault::open(db.clone(), config.vault.clone()).await?;
    let mut platform = Platform::new(&db, &vault, files, &config)?;
    let execution = Execution::start(db.clone(), Arc::new(vault)).await?;
    platform.start(&execution).await?;
    let web = Web::new(db, &platform, &execution, config.web, config.transcription)?;
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    // 直接退出就行：每一步都已落盘，在跑的命令归客户端。作为容器里的 1 号进程，不自己接信号就收不到
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        done = muliao_server::serve(listener, &execution, web) => done,
        _ = term.recv() => Ok(()),
    }
}
