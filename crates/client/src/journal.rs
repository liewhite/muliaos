//! 执行记录：哪些编号接过、各自的结局。是「至多执行一次」和「结局不丢」的依据，所以每次改动都落盘。
//!
//! ```text
//! <state_dir>/lock                 同一份记录只许一个进程用
//! <state_dir>/journal              这份记录的编号
//! <state_dir>/epoch                见过的最大任期
//! <state_dir>/last                 记下过的最大派发序号
//! <state_dir>/attempt              最近一次连接的编号
//! <state_dir>/calls/<编号>.started  动手之前建
//! <state_dir>/calls/<编号>.json     结局
//! ```

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use muliao_protocol::{Attempt, CallId, Epoch, JournalId, Outcome, Seq};

use crate::disk::{self, Target};

pub struct Journal {
    dir: PathBuf,
    id: JournalId,
    attempt: Mutex<Attempt>,
    last: Mutex<Seq>,
    _lock: File,
}

impl Journal {
    /// 打开（没有就新建）并交出上次留下的执行：没有结局的，是上个进程没做完的。
    pub fn open(dir: &Path) -> Result<(Self, Vec<(CallId, Outcome)>)> {
        fs::create_dir_all(dir.join("calls")).with_context(|| format!("create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let lock = File::create(dir.join("lock"))?;
        if lock.try_lock().is_err() {
            bail!("another muliao-client is using {}", dir.display());
        }
        let id_file = dir.join("journal");
        let id = match fs::read_to_string(&id_file) {
            Ok(s) => s.trim().parse().with_context(|| format!("bad journal id in {}", id_file.display()))?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let id = JournalId::new();
                disk::replace(&id_file, id.to_string().as_bytes(), Target::Any, None)?;
                id
            }
            Err(e) => return Err(e.into()),
        };
        // 先确认这个文件系统能让目录项落盘，不能就不干活：「先记下再动手」全靠它
        disk::sync_dir(&dir.join("calls")).context("state_dir must be on a disk that can sync directories")?;
        let last = Mutex::new(Seq(number(&dir.join("last"))?));
        let attempt = Mutex::new(Attempt(number(&dir.join("attempt"))?));
        let journal = Self { dir: dir.to_path_buf(), id, attempt, last, _lock: lock };
        let left = journal.load()?;
        Ok((journal, left))
    }

    pub fn id(&self) -> JournalId {
        self.id
    }

    fn started(&self, call: CallId) -> PathBuf {
        self.dir.join("calls").join(format!("{call}.started"))
    }

    fn outcome(&self, call: CallId) -> PathBuf {
        self.dir.join("calls").join(format!("{call}.json"))
    }

    fn load(&self) -> Result<Vec<(CallId, Outcome)>> {
        let mut calls = std::collections::HashMap::new();
        for entry in fs::read_dir(self.dir.join("calls"))? {
            let path = entry?.path();
            let call = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<CallId>().ok());
            match (call, path.extension().and_then(|e| e.to_str())) {
                (Some(call), Some("started")) => {
                    calls.entry(call).or_insert(Outcome::Interrupted);
                }
                (Some(call), Some("json")) => {
                    let text = fs::read(&path)?;
                    // 读不懂（换过客户端版本）：做没做成不知道，不能因此整个客户端起不来
                    let outcome = serde_json::from_slice(&text).unwrap_or_else(|e| {
                        tracing::error!(%call, "unreadable outcome, reporting it as interrupted: {e}");
                        Outcome::Interrupted
                    });
                    calls.insert(call, outcome);
                }
                // 写结局时留下的临时文件
                _ => disk::remove_if_exists(&path)?,
            }
        }
        Ok(calls.into_iter().collect())
    }

    /// 又要连接了，给出编号。取当前时间与上次加一中较大的：时钟倒退、整台机器回到快照之后，也比服务端见过的大。
    pub fn attempt(&self) -> Attempt {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let mut latest = self.attempt.lock().expect("no code panics while holding the attempt");
        *latest = Attempt(now.max(latest.0 + 1));
        // 存不下也照样连：只有时钟随后又倒退、并且重启过，才用得上它
        if let Err(e) = disk::replace(&self.dir.join("attempt"), latest.0.to_string().as_bytes(), Target::Any, None) {
            tracing::warn!("could not save the connection number: {e}");
        }
        *latest
    }

    /// 记下过的最大序号。
    pub fn last(&self) -> Seq {
        *self.last.lock().expect("no code panics while holding the last seq")
    }

    /// 动手之前调用；失败就不能动手。
    pub fn begin(&self, call: CallId, seq: Seq) -> Result<()> {
        File::create_new(self.started(call))?.sync_all()?;
        disk::sync_dir(&self.dir.join("calls"))?;
        let mut last = self.last.lock().expect("no code panics while holding the last seq");
        if seq > *last {
            disk::replace(&self.dir.join("last"), seq.0.to_string().as_bytes(), Target::Any, None)?;
            *last = seq;
        }
        Ok(())
    }

    pub fn finish(&self, call: CallId, outcome: &Outcome) -> Result<()> {
        Ok(disk::replace(&self.outcome(call), &serde_json::to_vec(outcome)?, Target::Any, None)?)
    }

    /// 服务端已存好结局。删到一半掉电只会让它再报一次，服务端会再确认。
    pub fn forget(&self, call: CallId) -> Result<()> {
        disk::remove_if_exists(&self.started(call))?;
        disk::remove_if_exists(&self.outcome(call))?;
        Ok(())
    }

    /// 记下服务端的任期；比见过的小就拒绝。
    pub fn accept(&self, epoch: Epoch) -> Result<()> {
        let file = self.dir.join("epoch");
        let seen = number(&file)?;
        if epoch.0 < seen {
            bail!("the server is at epoch {}, but a newer one ({seen}) has already taken over", epoch.0);
        }
        if epoch.0 > seen {
            disk::replace(&file, epoch.0.to_string().as_bytes(), Target::Any, None)?;
        }
        Ok(())
    }
}

/// 文件里的一个数；没有这个文件是 0。
fn number(file: &Path) -> Result<u64> {
    match fs::read_to_string(file) {
        Ok(s) => s.trim().parse().with_context(|| format!("bad number in {}", file.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muliao_protocol::Done;

    const DONE: Outcome = Outcome::Done(Done::WriteFiles);

    #[test]
    fn an_unreadable_outcome_does_not_stop_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let (journal, _) = Journal::open(dir.path()).unwrap();
        let call = CallId::new();
        journal.begin(call, Seq(1)).unwrap();
        fs::write(journal.outcome(call), r#"{"kind":"from another version"}"#).unwrap();
        drop(journal);
        assert_eq!(Journal::open(dir.path()).unwrap().1, [(call, Outcome::Interrupted)]);
    }

    #[test]
    fn survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (CallId::new(), CallId::new(), CallId::new());
        let (journal, left) = Journal::open(dir.path()).unwrap();
        assert!(left.is_empty());
        assert!(Journal::open(dir.path()).is_err(), "one process at a time");
        for (call, seq) in [(a, 1), (b, 3), (c, 2)] {
            journal.begin(call, Seq(seq)).unwrap();
        }
        assert!(journal.begin(a, Seq(4)).is_err(), "a call begins once");
        journal.finish(b, &DONE).unwrap();
        journal.finish(c, &DONE).unwrap();
        journal.forget(c).unwrap();
        journal.accept(Epoch(5)).unwrap();
        let (id, attempt) = (journal.id(), journal.attempt());
        drop(journal);

        let (journal, mut left) = Journal::open(dir.path()).unwrap();
        left.sort_by_key(|(id, _)| *id != a);
        assert_eq!(left, [(a, Outcome::Interrupted), (b, DONE)]);
        assert_eq!((journal.id(), journal.last(), journal.attempt() > attempt), (id, Seq(3), true));
        assert!(journal.accept(Epoch(4)).is_err());
        journal.accept(Epoch(5)).unwrap();
    }
}
