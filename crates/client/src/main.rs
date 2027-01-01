use std::path::Path;

use anyhow::{Result, bail};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [config] = args.as_slice() else { bail!("usage: muliao-client <config.toml>") };
    tracing_subscriber::fmt()
        // rmcp 的日志会带上地址和对方说的话，里面可能有密钥；出了什么错我们自己会说
        .with_env_filter(tracing_subscriber::EnvFilter::new("info,rmcp=off"))
        .with_writer(std::io::stderr)
        .init();
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    muliao_client::run(muliao_client::Config::load(Path::new(config))?, async move {
        tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
    })
    .await
}
