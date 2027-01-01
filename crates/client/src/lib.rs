//! muliao 客户端：连到服务端，替 agent 在这台机器上跑命令、读写文件。设计见 docs/rewrite.md。

mod disk;
mod files;
mod journal;
mod link;
mod mcp;
mod output;
mod runner;
mod shell;

use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use muliao_protocol::Machine;
use serde::Deserialize;

/// 配置文件（TOML）。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 服务端地址：`wss://host`。`ws://` 只许连本机，除非 `allow_plaintext`。
    pub server: String,
    /// `muliao-server client add` 给的。
    pub token: String,
    /// 执行记录放哪。一台机器一份，不要复制到别的机器。
    pub state_dir: PathBuf,
    /// 网络本身已加密（如 Tailscale）时才打开：令牌与 secret 会经这条连接传。
    #[serde(default)]
    pub allow_plaintext: bool,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let config: Self = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> Result<()> {
        let host = self.server.strip_prefix("ws://").map(|rest| rest.split(['/', ':']).next().unwrap_or(rest));
        ensure!(
            self.server.starts_with("wss://")
                || host.is_some_and(|h| self.allow_plaintext || h == "127.0.0.1" || h == "localhost"),
            "server must be a wss:// address (ws:// only for this machine, or with allow_plaintext = true)"
        );
        ensure!(self.state_dir.is_absolute(), "state_dir must be an absolute path");
        Ok(())
    }

    fn endpoint(&self) -> String {
        format!("{}{}", self.server.trim_end_matches('/'), muliao_protocol::PATH)
    }
}

/// 一直运行到 `shutdown` 完成；那时结束在跑的命令、记下结局再返回。
pub async fn run(config: Config, shutdown: impl Future<Output = ()>) -> Result<()> {
    config.check()?;
    // 依赖里可能带进不止一个加密库，rustls 自己选不出来；已经选过的（同进程第二次调用）保持不变
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let home = std::env::home_dir().context("this user has no home directory")?;
    let (journal, left) = journal::Journal::open(&config.state_dir)?;
    let runner = runner::Runner::new(journal, left, home.clone());
    let machine = Machine {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        home: home.to_string_lossy().into_owned(),
    };
    tokio::select! {
        () = link::keep(&config, &runner, &machine) => unreachable!("the link is kept forever"),
        () = shutdown => {}
    }
    runner.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plaintext_needs_consent() {
        let config = |server: &str, allow_plaintext| Config {
            server: server.into(),
            token: "t".into(),
            state_dir: "/tmp/x".into(),
            allow_plaintext,
        };
        for ok in [config("wss://a.b", false), config("ws://127.0.0.1:1", false), config("ws://a.b:1", true)] {
            ok.check().unwrap();
        }
        for bad in [config("ws://a.b", false), config("http://a.b", true), config("ws://localhost.evil", false)] {
            assert!(bad.check().is_err());
        }
    }
}
