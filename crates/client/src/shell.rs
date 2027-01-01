//! 跑一条命令：自成进程组，到时、被取消或客户端退出时整组结束。

use std::fs::{self, File};
use std::io::{PipeWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use muliao_protocol::{Done, Effect, Failure, Outcome, Secrets, Shell, ShellDone, ShellEnd, Streams};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};

use crate::files::resolve;
use crate::output::{Capture, Masker};

/// 主进程退出后最多再等多久读完输出：留在后台的子进程可能一直占着输出，不等也不杀它。
const DRAIN: Duration = Duration::from_secs(2);

/// TERM 之后多久 KILL。
pub const GRACE: Duration = Duration::from_secs(3);

/// 命令环境里工作目录的路径：先 cd 到别处的命令也找得到它。
pub const WORKSPACE: &str = "MULIAO_WORKSPACE";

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
    /// 完整的输出写不进文件了，再跑下去就丢了
    Unlogged,
}

/// 一段输出。
enum Chunk {
    Output(Vec<u8>),
    Errors(Vec<u8>),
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

/// 标准错误的文件到这么大就轮换，留一份旧的。
const ERRORS: u64 = 1 << 20;

/// `show` 收到打过码的输出；两路分开收的，只有标准输出。
pub async fn run(
    op: &Shell,
    cwd: &Path,
    home: &Path,
    secrets: &Secrets,
    mut stop: watch::Receiver<Option<Stop>>,
    show: impl Fn(&[u8]),
) -> Outcome {
    let limit = op.output_limit.get();
    let started = open(&op.streams, cwd, home, secrets, limit).and_then(|sinks| Ok((sinks, spawn(op, cwd, secrets)?)));
    let ((mut sink, mut errors), (mut child, mut chunks)) = match started {
        Ok(started) => started,
        Err(e) => return Outcome::Failed(Failure { effect: Effect::Nothing, message: format!("{e:#}") }),
    };
    // 返回 false：标准输出写不进文件
    let mut push = |chunk| match chunk {
        Chunk::Output(bytes) => sink.push(&bytes, &show).is_ok(),
        Chunk::Errors(bytes) => {
            // 丢几行标准错误不要紧
            let _ = errors.as_mut().unwrap_or(&mut sink).push(&bytes, |_| ());
            true
        }
    };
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
                chunk = output(&mut chunks) => match push(chunk) {
                    true => Ok(Phase::Running),
                    false => Ok(stopping(Cause::Unlogged)),
                },
                status = child.wait() => draining(None, status),
                why = stopped(&mut stop) => Ok(stopping(Cause::Stop(why))),
                () = at(deadline) => Ok(stopping(Cause::Timeout)),
            },
            Phase::Stopping { cause, kill_at } => tokio::select! {
                chunk = output(&mut chunks) => { push(chunk); Ok(Phase::Stopping { cause, kill_at }) }
                status = child.wait() => draining(Some(cause), status),
                () = at(kill_at) => {
                    signal(group, Signal::Kill);
                    Ok(Phase::Stopping { cause, kill_at: None })
                }
            },
            Phase::Draining { cause, status, until } => tokio::select! {
                chunk = chunks.recv() => match chunk {
                    Some(chunk) => {
                        let cause = if push(chunk) { cause } else { cause.or(Some(Cause::Unlogged)) };
                        Ok(Phase::Draining { cause, status, until })
                    }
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
    let (output, logged) = sink.finish(&show);
    let errors = errors.map(|errors| errors.finish(|_| ()).0);
    let cause = cause.or((!logged).then_some(Cause::Unlogged));
    let end = match cause {
        Some(Cause::Unlogged) => {
            let message = "the command was ended, because its output could not be written to the log".into();
            return Outcome::Failed(Failure { effect: Effect::Unknown, message });
        }
        Some(Cause::Stop(Stop::Shutdown)) => return Outcome::Interrupted,
        Some(Cause::Stop(Stop::Canceled)) => ShellEnd::Canceled,
        Some(Cause::Timeout) => ShellEnd::TimedOut,
        None => end_of(status),
    };
    Outcome::Done(Done::Shell(ShellDone { end, output, errors }))
}

/// 下一段输出；都关了就一直等，由别的事件往下走。
async fn output(chunks: &mut mpsc::Receiver<Chunk>) -> Chunk {
    match chunks.recv().await {
        Some(chunk) => chunk,
        None => std::future::pending().await,
    }
}

pub async fn stopped(stop: &mut watch::Receiver<Option<Stop>>) -> Stop {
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

/// 收标准输出的，和单独收标准错误的。
fn open(streams: &Streams, cwd: &Path, home: &Path, secrets: &Secrets, limit: usize) -> Result<(Sink, Option<Sink>)> {
    let file = |path: &str, most: Option<u64>| -> Result<File> {
        let path = resolve(cwd, home, path);
        fs::create_dir_all(path.parent().context("the log has no parent directory")?)?;
        if most.is_some_and(|most| fs::metadata(&path).is_ok_and(|m| m.len() > most)) {
            fs::rename(&path, old(&path))?;
        }
        let file = File::options().create(true).append(true).open(&path);
        file.with_context(|| format!("open log {}", path.display()))
    };
    let sink = |log| Sink { masker: Masker::new(secrets), capture: Capture::new(limit), log };
    Ok(match streams {
        Streams::Merged => (sink(Log::None), None),
        Streams::Apart => (sink(Log::None), Some(sink(Log::None))),
        Streams::Logged { output, errors } => {
            let output = sink(Log::Whole(file(output, None)?));
            let Some(errors) = errors else { return Ok((output, None)) };
            let errors_file = file(errors, Some(ERRORS))?;
            let size = errors_file.metadata()?.len();
            let errors = Log::Rotated { path: resolve(cwd, home, errors), file: errors_file, size };
            (output, Some(sink(errors)))
        }
    })
}

/// 轮换下来的那一份。
fn old(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    name.into()
}

/// 输出另写到哪里。
enum Log {
    None,
    Whole(File),
    Rotated { path: PathBuf, file: File, size: u64 },
}

impl Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Self::None => Ok(()),
            Self::Whole(file) => file.write_all(bytes),
            Self::Rotated { path, file, size } => {
                if *size > ERRORS {
                    fs::rename(&*path, old(path))?;
                    (*file, *size) = (File::options().create(true).append(true).open(&*path)?, 0);
                }
                *size += bytes.len() as u64;
                file.write_all(bytes)
            }
        }
    }
}

/// 一路输出：打码，再分给结局、文件和展示。
struct Sink {
    masker: Masker,
    capture: Capture,
    log: Log,
}

impl Sink {
    /// 返回错误：没写进文件，别处照样收到了。
    fn push(&mut self, raw: &[u8], show: impl Fn(&[u8])) -> std::io::Result<()> {
        let bytes = self.masker.push(raw);
        self.emit(&bytes, show)
    }

    fn emit(&mut self, bytes: &[u8], show: impl Fn(&[u8])) -> std::io::Result<()> {
        self.capture.push(bytes);
        show(bytes);
        self.log.write(bytes)
    }

    /// 收到的，和留着的最后一点写进文件没有。
    fn finish(mut self, show: impl Fn(&[u8])) -> (muliao_protocol::Output, bool) {
        let rest = self.masker.finish();
        let logged = self.emit(&rest, show).is_ok();
        (self.capture.finish(), logged)
    }
}

fn spawn(op: &Shell, cwd: &Path, secrets: &Secrets) -> Result<(tokio::process::Child, mpsc::Receiver<Chunk>)> {
    let (tx, rx) = mpsc::channel(16);
    // 专用线程：读管道是阻塞的。一直读到没人再写：不收了也要读掉，否则留在后台的进程再输出就会被 SIGPIPE 杀掉。
    // 先于命令起好：命令起来之后就不该再有「没跑起来」
    let pipe = |chunk: fn(Vec<u8>) -> Chunk| -> Result<PipeWriter> {
        let (mut reader, writer) = std::io::pipe()?;
        let tx = tx.clone();
        std::thread::Builder::new().name("command-output".into()).spawn(move || {
            let mut buf = vec![0; 32 << 10];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                let _ = tx.blocking_send(chunk(buf[..n].to_vec()));
            }
        })?;
        Ok(writer)
    };
    let stdout = pipe(Chunk::Output)?;
    let stderr = match op.streams {
        // 写同一根管道，先后才对得上
        Streams::Merged | Streams::Logged { errors: None, .. } => stdout.try_clone()?,
        Streams::Apart | Streams::Logged { errors: Some(_), .. } => pipe(Chunk::Errors)?,
    };
    let mut command = shell_command(&op.command);
    command.current_dir(cwd).envs(&secrets.0).env(WORKSPACE, cwd).stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    // command 还拿着管道的写端，随返回放掉，不然永远读不到头
    Ok((command.spawn().context("start the command")?, rx))
}

pub enum Signal {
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
pub fn signal(group: u32, signal: Signal) {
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
            streams: Streams::Merged,
        };
        let secrets = secrets.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let secrets = Secrets(secrets);
        let (_stop, rx) = watch::channel(None);
        match run(&op, dir.path(), dir.path(), &secrets, rx, |_| ()).await {
            Outcome::Done(Done::Shell(ShellDone { end, output, errors: None })) => {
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
    async fn separate_streams_are_both_masked_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let op = Shell {
            command: "echo out $TOKEN; echo err $TOKEN >&2; printf %s $TOKEN".into(),
            timeout_ms: None,
            output_limit: 1000.try_into().unwrap(),
            streams: Streams::Logged { output: "logs/1.log".into(), errors: Some("logs/e.log".into()) },
        };
        let secrets = Secrets([("TOKEN".to_string(), "hunter2".to_string())].into_iter().collect());
        fs::create_dir(dir.path().join("logs")).unwrap();
        fs::write(dir.path().join("logs/e.log"), vec![b'x'; ERRORS as usize + 1]).unwrap();
        let (_stop, rx) = watch::channel(None);
        let shown = std::sync::Mutex::new(Vec::new());
        let show = |bytes: &[u8]| shown.lock().unwrap().extend_from_slice(bytes);
        let done = run(&op, dir.path(), dir.path(), &secrets, rx, show).await;
        let Outcome::Done(Done::Shell(ShellDone { output, errors: Some(errors), .. })) = done else {
            panic!("{done:?}")
        };
        let read = |name: &str| fs::read_to_string(dir.path().join("logs").join(name)).unwrap();
        assert_eq!(read("1.log"), "out [secret:TOKEN]\n[secret:TOKEN]");
        assert_eq!(read("e.log"), "err [secret:TOKEN]\n");
        assert_eq!(read("e.log.1").len(), ERRORS as usize + 1);
        assert_eq!((output.head.0, errors.head.0), (read("1.log").into_bytes(), read("e.log").into_bytes()));
        assert_eq!(shown.into_inner().unwrap(), read("1.log").into_bytes());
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
