//! SQLite。写都在一个线程上按顺序做，每次一个事务；读用只读连接，与写互不挡。
//!
//! 事务内容是同步闭包，所以里面等不了网络；调用方不再等时，已交出去的事务照样做完。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use tokio::sync::oneshot;

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// 一个领域的表结构：按顺序的 SQL。发布过的不改不删，只往后加。
pub struct Schema {
    pub domain: &'static str,
    pub steps: &'static [&'static str],
}

#[derive(Clone)]
pub struct Db {
    writer: mpsc::Sender<Job>,
    path: Arc<PathBuf>,
    readers: Arc<Mutex<Vec<Connection>>>,
}

impl Db {
    /// 打开并把各领域的表结构升到最新（一个事务，失败整个回滚）。
    pub fn open(path: &Path, schemas: &[Schema]) -> Result<Self> {
        let mut conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        configure(&conn)?;
        let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
        ensure!(mode == "wal", "the database cannot use WAL (journal_mode is {mode})");
        // 提交返回时必须已经落盘：执行协议先提交再确认，丢了提交就会丢结局或重复执行
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "fullfsync", true)?;
        migrate(&mut conn, schemas)?;

        let (writer, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new().name("db-writer".into()).spawn(move || {
            for job in jobs {
                job(&mut conn);
            }
        })?;
        Ok(Self { writer, path: Arc::new(path.to_path_buf()), readers: Arc::default() })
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
        let job: Job = Box::new(move |conn| {
            let run = std::panic::AssertUnwindSafe(|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let value = work(&tx)?;
                tx.commit()?;
                committed(&value);
                Ok(value)
            });
            // 一个闭包 panic 不能带走写线程；调用方那边收不到回复就会报错
            if let Ok(done) = std::panic::catch_unwind(run) {
                let _ = reply.send(done);
            }
        });
        self.writer.send(job).map_err(|_| anyhow!("the database writer is gone"))?;
        result.await.context("the transaction panicked and was rolled back")?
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

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

fn migrate(conn: &mut Connection, schemas: &[Schema]) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (domain TEXT PRIMARY KEY, version INTEGER NOT NULL)")?;
    for s in schemas {
        let found: Option<usize> = tx
            .query_row("SELECT version FROM schema_version WHERE domain = ?1", [s.domain], |r| r.get(0))
            .optional()?;
        let found = found.unwrap_or(0);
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
        Db::open(&path, &[ONE]).unwrap();
        assert!(Db::open(&path, &[TWO, BROKEN]).is_err());
        let db = Db::open(&path, &[ONE]).unwrap();
        db.write(|tx| Ok(tx.execute("INSERT INTO a VALUES (1)", [])?)).await.unwrap();
        Db::open(&path, &[TWO]).unwrap();
        Db::open(&path, &[TWO]).unwrap();
        assert!(Db::open(&path, &[ONE]).is_err(), "the database is newer");
    }

    #[tokio::test]
    async fn failed_and_panicked_writes_leave_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db"), &[ONE]).unwrap();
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
