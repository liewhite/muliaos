//! SQLite。写都在一个线程上按顺序做，每次一个事务；读用只读连接，与写互不挡。
//!
//! 事务内容是同步闭包，所以里面等不了网络；调用方不再等时，已交出去的事务照样做完。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use serde::de::DeserializeOwned;
use tokio::sync::{oneshot, watch};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// 一个领域的表结构：按顺序的 SQL。发布过的不改不删，只往后加。
pub struct Schema {
    pub domain: &'static str,
    pub steps: &'static [&'static str],
}

/// 事务提交之后要做的：叫醒谁。应当很快。漏了不会错，只会晚：要做什么都已经在库里。
#[must_use = "return it from `Db::write_after`"]
#[derive(Default)]
pub struct After(Vec<Box<dyn FnOnce() + Send>>);

impl After {
    pub fn new(work: impl FnOnce() + Send + 'static) -> Self {
        Self(vec![Box::new(work)])
    }

    pub fn and(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    fn run(self) {
        self.0.into_iter().for_each(|work| work());
    }
}

impl FromIterator<After> for After {
    fn from_iter<I: IntoIterator<Item = After>>(all: I) -> Self {
        all.into_iter().fold(Self::default(), Self::and)
    }
}

#[derive(Clone)]
pub struct Db {
    writer: mpsc::Sender<Job>,
    /// 提交过几次
    commits: watch::Sender<u64>,
    path: Arc<PathBuf>,
    readers: Arc<Mutex<Vec<Connection>>>,
}

impl Db {
    /// 打开并把各领域的表结构升到最新（一个事务，失败整个回滚）。只有确定没有别的程序在用时才能升。
    pub fn migrate(path: &Path, schemas: &[Schema]) -> Result<Self> {
        Self::prepare(path, |conn| migrate(conn, schemas))
    }

    /// 打开一个可能正有别的程序在用的库：表结构必须正好是这个版本的，不去动它。
    pub fn open(path: &Path, schemas: &[Schema]) -> Result<Self> {
        Self::prepare(path, |conn| {
            schemas.iter().try_for_each(|s| {
                let (found, known) = (version(conn, s.domain)?, s.steps.len());
                ensure!(
                    found == known,
                    "the database is at version {found} of {}, this program at {known}; use the same version as the running server",
                    s.domain
                );
                Ok(())
            })
        })
    }

    fn prepare(path: &Path, schema: impl FnOnce(&mut Connection) -> Result<()>) -> Result<Self> {
        let mut conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        configure(&conn)?;
        let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
        ensure!(mode == "wal", "the database cannot use WAL (journal_mode is {mode})");
        // 提交返回时必须已经落盘：执行协议先提交再确认，丢了提交就会丢结局或重复执行
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "fullfsync", true)?;
        schema(&mut conn)?;

        let (writer, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new().name("db-writer".into()).spawn(move || {
            for job in jobs {
                // 一个闭包 panic 不能带走写线程；调用方那边收不到回复就会报错
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut conn)));
            }
        })?;
        Ok(Self { writer, commits: watch::channel(0).0, path: Arc::new(path.to_path_buf()), readers: Arc::default() })
    }

    /// 一个写事务：返回 `Ok` 就提交，`Err` 或 panic 就回滚。先查再改的，查和改放在同一个闭包里。
    /// 提交后要让别人知道的用 [`Self::write_then`]。
    pub async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write_then(work, |_| ()).await
    }

    /// 写事务，提交后马上在写线程上做 `committed`（应当很快）。调用方不再等也照样做，所以提交和通知不会脱节。
    pub async fn write_then<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
        committed: impl FnOnce(&T) + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        let commits = self.commits.clone();
        let job: Job = Box::new(move |conn| {
            let done = (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let value = work(&tx)?;
                tx.commit()?;
                Ok(value)
            })();
            if let Ok(value) = &done {
                committed(value);
                commits.send_modify(|n| *n += 1);
            }
            let _ = reply.send(done);
        });
        self.writer.send(job).map_err(|_| anyhow!("the database writer is gone"))?;
        result.await.context("the transaction panicked")?
    }

    /// 写事务，提交后接着做它交回来的 [`After`]，保证同 [`Self::write_then`]。
    pub async fn write_after<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> Result<(T, After)> + Send + 'static,
    ) -> Result<T> {
        let after = Arc::new(Mutex::new(After::default()));
        let keep = after.clone();
        let work = move |tx: &Transaction| {
            let (value, after) = work(tx)?;
            *keep.lock().expect("only this thread holds it") = after;
            Ok(value)
        };
        let committed = move |_: &T| std::mem::take(&mut *after.lock().expect("only this thread holds it")).run();
        self.write_then(work, committed).await
    }

    /// 在 `dir` 里存一份完整的副本，以时间命名，只留最近的 `keep` 份。库正在用着也行。
    pub async fn backup(&self, dir: &Path, keep: usize) -> Result<PathBuf> {
        let (dir, me) = (dir.to_path_buf(), self.path.clone());
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            let to = dir.join(format!("{}.db", now()));
            let partial = to.with_extension("partial");
            let _ = std::fs::remove_file(&partial);
            let from = Connection::open_with_flags(&*me, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            configure(&from)?;
            from.execute("VACUUM INTO ?1", [partial.to_str().context("the path is not UTF-8")?])?;
            std::fs::rename(&partial, &to)?;
            let files = std::fs::read_dir(&dir)?.map(|f| Ok(f?.path())).collect::<Result<Vec<_>>>()?;
            let mut all: Vec<_> = files.into_iter().filter(|f| f.extension().is_some_and(|e| e == "db")).collect();
            all.sort();
            all.iter().rev().skip(keep).try_for_each(std::fs::remove_file)?;
            Ok(to)
        })
        .await?
    }

    /// 每次提交都会变，给要跟着刷新的。
    pub fn commits(&self) -> watch::Receiver<u64> {
        self.commits.subscribe()
    }

    /// 只读；闭包里的全部查询看到同一个快照。
    pub async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            let pooled = me.readers.lock().expect("no code panics while holding the pool").pop();
            let mut conn = match pooled {
                Some(c) => c,
                None => {
                    let c = Connection::open_with_flags(&*me.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    configure(&c)?;
                    c
                }
            };
            let tx = conn.transaction()?;
            let result = work(&tx);
            tx.finish()?;
            me.readers.lock().expect("no code panics while holding the pool").push(conn);
            result
        })
        .await?
    }
}

/// 在一个事务里填满一个新库，别处不能开着它。出错就什么都不留下；做完才一次落盘，所以比 [`Db::write`] 快得多。
/// 引用可以先指向后面才存的行，提交时才核对。
pub fn fill<T>(path: &Path, schemas: &[Schema], work: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
    let mut conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    configure(&conn)?;
    // 新加的页不用记进回滚日志；WAL 则要把全部内容多写一遍
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))?;
    ensure!(mode == "delete", "the database is in use (journal_mode is {mode})");
    conn.pragma_update(None, "synchronous", "OFF")?;
    conn.pragma_update(None, "cache_size", -(256 << 10))?;
    migrate(&mut conn, schemas)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    let value = work(&tx)?;
    tx.commit()?;
    conn.close().map_err(|(_, e)| e)?;
    std::fs::File::open(path)?.sync_all()?;
    Ok(value)
}

/// 存库用的时间：Unix 毫秒。
pub fn now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.expect("the clock is past 1970").as_millis() as i64
}

/// 读存成 JSON 的列。
pub fn json<T: DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).context("unreadable JSON in the database")
}

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

/// 这个领域的表结构到了第几步；没有记录是 0。
fn version(conn: &Connection, domain: &str) -> Result<usize> {
    if !conn.table_exists(None, "schema_version")? {
        return Ok(0);
    }
    let found = conn.query_row("SELECT version FROM schema_version WHERE domain = ?1", [domain], |r| r.get(0));
    Ok(found.optional()?.unwrap_or(0))
}

fn migrate(conn: &mut Connection, schemas: &[Schema]) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (domain TEXT PRIMARY KEY, version INTEGER NOT NULL)")?;
    for s in schemas {
        let found = version(&tx, s.domain)?;
        let known = s.steps.len();
        ensure!(found <= known, "the database is newer than this program ({}: {found} > {known})", s.domain);
        for (i, step) in s.steps.iter().enumerate().skip(found) {
            tx.execute_batch(step).with_context(|| format!("migrate {} to version {}", s.domain, i + 1))?;
        }
        tx.execute("INSERT OR REPLACE INTO schema_version (domain, version) VALUES (?1, ?2)", (s.domain, known))?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Schema = Schema { domain: "a", steps: &["CREATE TABLE a (x INTEGER NOT NULL)"] };
    const TWO: Schema = Schema { domain: "a", steps: &[ONE.steps[0], "ALTER TABLE a ADD COLUMN y"] };
    const BROKEN: Schema = Schema { domain: "b", steps: &["CREATE TABLE b (x)", "NOT SQL"] };

    #[tokio::test]
    async fn migrations_apply_once_and_roll_back_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        Db::migrate(&path, &[ONE]).unwrap();
        assert!(Db::migrate(&path, &[TWO, BROKEN]).is_err());
        let db = Db::migrate(&path, &[ONE]).unwrap();
        db.write(|tx| Ok(tx.execute("INSERT INTO a VALUES (1)", [])?)).await.unwrap();
        Db::migrate(&path, &[TWO]).unwrap();
        Db::migrate(&path, &[TWO]).unwrap();
        assert!(Db::migrate(&path, &[ONE]).is_err(), "the database is newer");

        for _ in 0..3 {
            let copy = db.backup(&dir.path().join("b"), 2).await.unwrap();
            let count: i64 =
                Connection::open(copy).unwrap().query_row("SELECT count(*) FROM a", [], |r| r.get(0)).unwrap();
            assert_eq!(count, 1);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(std::fs::read_dir(dir.path().join("b")).unwrap().count(), 2, "only the last two are kept");

        assert!(Db::open(&path, &[TWO]).is_ok());
        assert!(Db::open(&path, &[ONE]).is_err() && Db::open(&path, &[TWO, BROKEN]).is_err(), "versions must match");
    }

    #[tokio::test]
    async fn failed_and_panicked_writes_leave_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::migrate(&dir.path().join("t.db"), &[ONE]).unwrap();
        let insert = |tx: &Transaction| tx.execute("INSERT INTO a VALUES (1)", []).map(|_| ());
        db.write(move |tx| insert(tx).map_err(Into::into)).await.unwrap();
        assert!(
            db.write(move |tx| -> Result<()> {
                insert(tx)?;
                anyhow::bail!("no")
            })
            .await
            .is_err()
        );
        assert!(
            db.write(move |tx| -> Result<()> {
                insert(tx)?;
                panic!("no")
            })
            .await
            .is_err()
        );
        let count = |tx: &Transaction| Ok(tx.query_row("SELECT count(*) FROM a", [], |r| r.get::<_, i64>(0))?);
        assert_eq!(db.read(count).await.unwrap(), 1);
        assert!(db.read(move |tx| Ok(insert(tx)?)).await.is_err(), "readers cannot write");
    }
}
