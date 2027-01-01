//! 本地的 MCP server：起进程，经标准输入输出说话。进程留着接着用，客户端退出时全部结束。
//!
//! 客户端崩溃时来不及结束它们，但它们的标准输入随之关上，照约定会自己退出。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muliao_mcp::{Pool, Session, chain, fill};
use muliao_protocol::{
    Done, Effect, Failure, McpCall, McpList, McpProcess, McpSaid, McpTool, Outcome, Secrets, Sha256,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

use crate::output::Masker;
use crate::shell::{GRACE, Signal, Stop, WORKSPACE, signal, stopped};

/// 标准错误留最后多少字节，连不上时附在原因后面。
const LAST_WORDS: usize = 2000;

pub struct Servers {
    pool: Pool,
    /// 每个进程一个，看着它直到结束
    keepers: Arc<Mutex<JoinSet<()>>>,
}

impl Servers {
    /// 要在 tokio 里调用。
    pub fn new() -> Self {
        Self { pool: Pool::new(), keepers: Arc::default() }
    }

    pub async fn list(&self, McpList { process }: McpList, cwd: PathBuf, secrets: Secrets, stop: Stopped) -> Outcome {
        let connect = || self.connect(&process, &cwd, &secrets);
        let list = self.pool.list(key(&process, &cwd, &secrets), &secrets, connect);
        until(stop, list, |tools: Vec<McpTool>| Done::McpList(tools)).await
    }

    pub async fn call(&self, op: McpCall, cwd: PathBuf, secrets: Secrets, stop: Stopped) -> Outcome {
        let McpCall { process, tool, arguments, timeout_ms } = op;
        let connect = || self.connect(&process, &cwd, &secrets);
        let (key, patience) = (key(&process, &cwd, &secrets), Duration::from_millis(timeout_ms));
        let call = self.pool.call(key, &secrets, connect, tool, arguments, patience);
        until(stop, call, |said: McpSaid| Done::McpCall(said)).await
    }

    /// 结束全部进程，等它们走了才回来。在跑的调用要先停好。
    pub async fn close(&self) {
        self.pool.clear();
        let mut keepers = std::mem::take(&mut *self.keepers());
        while keepers.join_next().await.is_some() {}
    }

    fn keepers(&self) -> std::sync::MutexGuard<'_, JoinSet<()>> {
        self.keepers.lock().expect("no code panics while holding the keepers")
    }

    async fn connect(&self, process: &McpProcess, cwd: &Path, secrets: &Secrets) -> Result<Session, String> {
        let McpProcess { command, args, env, .. } = process;
        let args = args.iter().map(|a| fill(a, secrets)).collect::<Result<Vec<_>, _>>()?;
        let env = env.iter().map(|(k, v)| Ok((k, fill(v, secrets)?))).collect::<Result<BTreeMap<_, _>, String>>()?;
        let mut child = Command::new(command)
            .args(args)
            .envs(env)
            .env(WORKSPACE, cwd)
            .current_dir(cwd)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("起不来 {command}：{e}"))?;
        let (stdin, stdout) = (child.stdin.take().expect("it is piped"), child.stdout.take().expect("it is piped"));
        let mut words = tokio::spawn(last_words(child.stderr.take().expect("it is piped"), Masker::new(secrets)));
        // 连接放掉时 keep 跟着放掉，进程就该结束了
        let (keep, unused) = oneshot::channel::<()>();
        let (gone, exited) = oneshot::channel::<()>();
        {
            let mut keepers = self.keepers();
            while keepers.try_join_next().is_some() {}
            keepers.spawn(async move {
                look_after(child, unused).await;
                drop(gone);
            });
        }
        match Session::open((stdout, stdin), keep).await {
            Ok(session) => {
                // 进程没了，可它的子进程还占着输出时，读不到头
                let closer = session.closer();
                tokio::spawn(async move {
                    let _ = exited.await;
                    closer.cancel();
                });
                Ok(session)
            }
            Err(e) => {
                let why = chain(&*e);
                // 进程正在结束，它说的话马上就收齐
                let words = timeout(GRACE * 2, &mut words).await.ok().and_then(Result::ok).unwrap_or_default();
                let words = words.trim();
                Err(if words.is_empty() { why } else { format!("{why}。它的标准错误：\n{words}") })
            }
        }
    }
}

type Stopped = watch::Receiver<Option<Stop>>;

/// 做到有结果，或者要停。
async fn until<T>(mut stop: Stopped, work: impl Future<Output = Result<T, Failure>>, done: fn(T) -> Done) -> Outcome {
    tokio::select! {
        result = work => match result {
            Ok(value) => Outcome::Done(done(value)),
            Err(failure) => Outcome::Failed(failure),
        },
        why = stopped(&mut stop) => match why {
            Stop::Shutdown => Outcome::Interrupted,
            Stop::Canceled => Outcome::Failed(Failure { effect: Effect::Unknown, message: "被取消了".into() }),
        },
    }
}

/// 配置、工作目录、secret 的值都一样才是同一个进程。
fn key(process: &McpProcess, cwd: &Path, secrets: &Secrets) -> Sha256 {
    Sha256::of(&serde_json::to_vec(&(process, cwd.to_string_lossy(), secrets)).expect("strings always encode"))
}

/// 等它退出，或者没人要用了就结束它。组里剩下的一并结束。
async fn look_after(mut child: Child, unused: oneshot::Receiver<()>) {
    let group = child.id().expect("a child that has not been waited for has an id");
    tokio::select! {
        _ = child.wait() => {}
        _ = unused => {
            signal(group, Signal::Terminate);
            tokio::select! {
                _ = child.wait() => {}
                () = sleep(GRACE) => {}
            }
        }
    }
    signal(group, Signal::Kill);
    let _ = child.wait().await;
}

/// 一直读，不然它写满了会卡住。返回最后一点：先打码再截，不然截断处的半个 secret 就认不出来了。
async fn last_words(mut stderr: impl AsyncRead + Unpin, mut masker: Masker) -> String {
    let (mut last, mut buffer) = (Vec::new(), [0; 4096]);
    let mut keep = |more: Vec<u8>| {
        last.extend(more);
        last.drain(..last.len().saturating_sub(LAST_WORDS));
    };
    while let Ok(n @ 1..) = stderr.read(&mut buffer).await {
        keep(masker.push(&buffer[..n]));
    }
    keep(masker.finish());
    String::from_utf8_lossy(&last).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_secret_at_the_cut_does_not_leak() {
        let secret = "hunter2-hunter3";
        let secrets = Secrets([("KEY".to_string(), secret.to_string())].into());
        for after in LAST_WORDS - secret.len()..=LAST_WORDS {
            let said = format!("{}{secret}{}", "x".repeat(5000), "y".repeat(after));
            let last = last_words(said.as_bytes(), Masker::new(&secrets)).await;
            assert!(!last.contains("hunter") && last.len() <= LAST_WORDS && last.ends_with("yy"), "{last}");
        }
    }
}
