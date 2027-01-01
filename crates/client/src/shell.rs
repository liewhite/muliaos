//! 跑一条命令：自成进程组，到时、被取消或客户端退出时整组结束。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use muliao_protocol::{Done, Effect, Failure, Outcome, Secrets, Shell, ShellDone, ShellEnd};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};

use crate::files::resolve;
use crate::output::{Capture, Masker};

/// 主进程退出后最多再等多久读完输出：留在后台的子进程可能一直占着输出，不等也不杀它。
const DRAIN: Duration = Duration::from_secs(2);

/// TERM 之后多久 KILL。
const GRACE: Duration = Duration::from_secs(3);

/// 命令环境里工作目录的路径：先 cd 到别处的命令也找得到它。
const WORKSPACE: &str = "MULIAO_WORKSPACE";

/// 为什么要提前结束。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Canceled,
    /// 客户端要退出
    Shutdown,
}

#[derive(Clone, Copy)]
enum Cause {
    Stop(Stop),
    Timeout,
}

/// 跑到哪一步了。
enum Phase {
    Running,
    /// 已经要它结束；到 `kill_at` 还没走就强杀，强杀过了是 None
    Stopping {
        cause: Cause,
        kill_at: Option<Instant>,
    },
    /// 主进程走了，再收一会儿输出
    Draining {
        cause: Option<Cause>,
        status: ExitStatus,
        until: Instant,
    },
}

/// `show` 收到打过码的输出。
pub async fn run(
    op: &Shell,
    cwd: &Path,
    home: &Path,
    secrets: &Secrets,
    mut stop: watch::Receiver<Option<Stop>>,
    show: impl Fn(&[u8]),
) -> Outcome {
    let started = open_log(op, cwd, home).and_then(|log| Ok((log, spawn(op, cwd, secrets)?)));
    let (log, (mut child, mut chunks)) = match started {
        Ok(started) => started,
        Err(e) => return Outcome::Failed(Failure { effect: Effect::Nothing, message: format!("{e:#}") }),
    };
    let mut sink = Sink { masker: Masker::new(secrets), capture: Capture::new(op.output_limit.get()), log, show };
    let group = child.id().expect("a child that has not been waited for has an id");
    let deadline = op.timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let stopping = |cause| {
        signal(group, Signal::Terminate);
        Phase::Stopping { cause, kill_at: Some(Instant::now() + GRACE) }
    };
    let draining = |cause: Option<Cause>, status: std::io::Result<ExitStatus>| {
        // 要它结束的：主进程走了，组里可能还有别的
        if cause.is_some() || status.is_err() {
            signal(group, Signal::Kill);
        }
        status.map(|status| Phase::Draining { cause, status, until: Instant::now() + DRAIN })
    };

    let mut phase = Phase::Running;
    let (cause, status) = loop {
        let next = match phase {
            Phase::Running => tokio::select! {
                bytes = output(&mut chunks) => { sink.push(&bytes); Ok(Phase::Running) }
                status = child.wait() => draining(None, status),
                why = stopped(&mut stop) => Ok(stopping(Cause::Stop(why))),
                () = at(deadline) => Ok(stopping(Cause::Timeout)),
            },
            Phase::Stopping { cause, kill_at } => tokio::select! {
                bytes = output(&mut chunks) => { sink.push(&bytes); Ok(Phase::Stopping { cause, kill_at }) }
                status = child.wait() => draining(Some(cause), status),
                () = at(kill_at) => {
                    signal(group, Signal::Kill);
                    Ok(Phase::Stopping { cause, kill_at: None })
                }
            },
            Phase::Draining { cause, status, until } => tokio::select! {
                chunk = chunks.recv() => match chunk {
                    Some(bytes) => { sink.push(&bytes); Ok(Phase::Draining { cause, status, until }) }
                    None => break (cause, status),
                },
                () = sleep_until(until) => break (cause, status),
            },
        };
        phase = match next {
            Ok(phase) => phase,
            Err(e) => {
                let message = format!("the command was running and was killed, because waiting for it failed: {e}");
                return Outcome::Failed(Failure { effect: Effect::Unknown, message });
            }
        };
    };
    let output = sink.finish();
    let end = match cause {
        Some(Cause::Stop(Stop::Shutdown)) => return Outcome::Interrupted,
        Some(Cause::Stop(Stop::Canceled)) => ShellEnd::Canceled,
        Some(Cause::Timeout) => ShellEnd::TimedOut,
        None => end_of(status),
    };
    Outcome::Done(Done::Shell(ShellDone { end, output }))
}

/// 下一段输出；都关了就一直等，由别的事件往下走。
async fn output(chunks: &mut mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    match chunks.recv().await {
        Some(bytes) => bytes,
        None => std::future::pending().await,
    }
}

async fn stopped(stop: &mut watch::Receiver<Option<Stop>>) -> Stop {
    let why = stop.wait_for(Option::is_some).await.ok().and_then(|why| *why);
    match why {
        Some(why) => why,
        // 没有人能再要它停了
        None => std::future::pending().await,
    }
}

async fn at(time: Option<Instant>) {
    match time {
        Some(t) => sleep_until(t).await,
        None => std::future::pending().await,
    }
}

fn open_log(op: &Shell, cwd: &Path, home: &Path) -> Result<Option<File>> {
    let Some(path) = op.log.as_deref().map(|log| resolve(cwd, home, log)) else { return Ok(None) };
    fs::create_dir_all(path.parent().context("the log has no parent directory")?)?;
    let log = File::options().create(true).append(true).open(&path);
    Ok(Some(log.with_context(|| format!("open log {}", path.display()))?))
}

struct Sink<F> {
    masker: Masker,
    capture: Capture,
    log: Option<File>,
    show: F,
}

impl<F: Fn(&[u8])> Sink<F> {
    fn push(&mut self, raw: &[u8]) {
        let bytes = self.masker.push(raw);
        self.emit(&bytes);
    }

    fn emit(&mut self, bytes: &[u8]) {
        self.capture.push(bytes);
        (self.show)(bytes);
        if let Some(Err(e)) = self.log.as_mut().map(|f| f.write_all(bytes)) {
            self.log = None;
            self.emit(format!("\n[muliao] the log is incomplete from here: {e}\n").as_bytes());
        }
    }

    fn finish(mut self) -> muliao_protocol::Output {
        let rest = self.masker.finish();
        self.emit(&rest);
        self.capture.finish()
    }
}

fn spawn(op: &Shell, cwd: &Path, secrets: &Secrets) -> Result<(tokio::process::Child, mpsc::Receiver<Vec<u8>>)> {
    // 两路输出写同一根管道，先后才对得上
    let (mut reader, writer) = std::io::pipe()?;
    let (tx, rx) = mpsc::channel(16);
    // 专用线程：读管道是阻塞的。一直读到没人再写：不收了也要读掉，否则留在后台的进程再输出就会被 SIGPIPE 杀掉。
    // 先于命令起好：命令起来之后就不该再有「没跑起来」
    std::thread::Builder::new().name("command-output".into()).spawn(move || {
        let mut buf = vec![0; 32 << 10];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            let _ = tx.blocking_send(buf[..n].to_vec());
        }
    })?;
    let mut command = shell_command(&op.command);
    command
        .current_dir(cwd)
        .envs(&secrets.0)
        .env(WORKSPACE, cwd)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    // command 还拿着管道的写端，随返回放掉，不然永远读不到头
    Ok((command.spawn().context("start the command")?, rx))
}

enum Signal {
    Terminate,
    Kill,
}

#[cfg(unix)]
fn shell_command(script: &str) -> Command {
    let mut c = Command::new("/bin/bash");
    c.arg("-c").arg(script).process_group(0);
    c
}

/// 发给整组。组已经空了会失败，正是想要的结果。
#[cfg(unix)]
fn signal(group: u32, signal: Signal) {
    let signal = match signal {
        Signal::Terminate => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: killpg 只接受两个整数，不碰内存
    unsafe { libc::killpg(group as libc::pid_t, signal) };
}

#[cfg(unix)]
fn end_of(status: ExitStatus) -> ShellEnd {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => ShellEnd::Exited { code },
        (None, Some(signal)) => ShellEnd::Signaled { signal },
        (None, None) => unreachable!("a finished process has a code or a signal"),
    }
}

#[cfg(windows)]
compile_error!("Windows needs job objects to end a whole process tree; not done yet, run the client in WSL2");

#[cfg(test)]
#[allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败
mod tests {
    use super::*;

    async fn sh(command: &str, timeout_ms: Option<u64>, secrets: &[(&str, &str)]) -> (ShellEnd, String) {
        let dir = tempfile::tempdir().unwrap();
        let op = Shell {
            command: command.into(),
            timeout_ms,
            output_limit: 1000.try_into().unwrap(),
            log: Some("jobs/1.log".into()),
        };
        let secrets = secrets.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let secrets = Secrets(secrets);
        let (_stop, rx) = watch::channel(None);
        match run(&op, dir.path(), dir.path(), &secrets, rx, |_| ()).await {
            Outcome::Done(Done::Shell(ShellDone { end, output })) => {
                assert_eq!(fs::read(dir.path().join("jobs/1.log")).unwrap(), output.head.0);
                (end, String::from_utf8(output.head.0).unwrap())
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn merges_output_in_order_and_masks_secrets() {
        let (end, out) = sh("echo 1; echo 2 >&2; echo $TOKEN; exit 3", None, &[("TOKEN", "hunter2")]).await;
        assert_eq!(end, ShellEnd::Exited { code: 3 });
        assert_eq!(out, "1\n2\n[secret:TOKEN]\n");
        assert_eq!(sh("kill -9 $$", None, &[]).await.0, ShellEnd::Signaled { signal: 9 });
    }

    #[tokio::test]
    async fn a_timeout_ends_the_whole_group_even_if_it_ignores_term() {
        let begun = Instant::now();
        let (end, out) = sh("trap '' TERM; (trap '' TERM; sleep 60) & echo $!; sleep 60", Some(300), &[]).await;
        assert_eq!(end, ShellEnd::TimedOut);
        assert!(begun.elapsed() < Duration::from_secs(10));
        let pid: i32 = out.trim().parse().unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        // SAFETY: 信号 0 只查进程在不在
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the grandchild is gone too");
    }

    #[tokio::test]
    async fn closing_its_output_early_does_not_end_a_command() {
        assert_eq!(sh("echo a; exec >&- 2>&-; sleep 0.3; exit 4", None, &[]).await.0, ShellEnd::Exited { code: 4 });
        assert_eq!(sh("exec >&- 2>&-; sleep 60", Some(200), &[]).await.0, ShellEnd::TimedOut);
    }

    #[tokio::test]
    async fn a_process_left_in_the_background_does_not_hold_up_the_result() {
        let begun = Instant::now();
        let (end, out) = sh("sleep 20 & echo done", None, &[]).await;
        assert_eq!((end, out.as_str()), (ShellEnd::Exited { code: 0 }, "done\n"));
        assert!(begun.elapsed() < Duration::from_secs(10));

        // 结局交了之后它还在输出，不能因此被杀
        let dir = tempfile::tempdir().unwrap();
        let survived = dir.path().join("survived");
        let script = format!("(sleep 2.5; echo a; echo b; sleep 0.2; echo c; touch {}) & echo up", survived.display());
        assert_eq!(sh(&script, None, &[]).await.1, "up\n");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(survived.exists());
    }
}
