//! 异地备份好不好。备份和恢复由外面的程序做（见 deploy/server/backup.yaml），这里只认结果：
//! 先在库里留个记号（[`mark`]），外面从异地恢复出一份，里面有这个记号才算数（[`verify`]）。
//! 很久没有成功就告诉用户（[`Backups::watch`]）：不管是坏了还是根本没跑，都看得出来。设计见 docs/rewrite.md「备份」。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction};

use crate::db::{After, Db, Schema, now};
use crate::notices::{Notice, Notices, Target};

pub const SCHEMA: Schema = Schema { domain: "backups", steps: &[include_str!("schema.sql")] };

/// 每天验证一次：错过一次不说，连着两次才说。
const OVERDUE: i64 = 50 * HOUR;
/// 还没好就每天再说一次。
const REMIND: i64 = 24 * HOUR;
const HOUR: i64 = 3_600_000;
const LOOK: Duration = Duration::from_secs(3600);

/// 开始一次验证：之后恢复出来的副本要有这个记号。
pub async fn mark(db: &Db) -> Result<()> {
    db.write(|tx| put_mark(tx, now())).await
}

fn put_mark(tx: &Transaction, at: i64) -> Result<()> {
    // 比上一个大，时钟往回拨了也不会把旧副本当成新的
    tx.execute(
        "INSERT INTO backup (one, started, mark) VALUES (1, ?1, ?1)
         ON CONFLICT DO UPDATE SET mark = max(mark + 1, excluded.mark)",
        [at],
    )?;
    Ok(())
}

/// `copy`：从异地恢复出来的库。完整、有最近的记号，就记下这次成功。
pub async fn verify(db: &Db, copy: &Path) -> Result<()> {
    let found = {
        let copy = copy.to_path_buf();
        tokio::task::spawn_blocking(move || inspect(&copy)).await?.context("the restored copy is unusable")?
    };
    db.write(move |tx| {
        let marked: i64 = tx.query_row("SELECT mark FROM backup", [], |r| r.get(0)).context("`backup mark` first")?;
        ensure!(found == marked, "the restored copy is old: its mark is {found}, the latest is {marked}");
        tx.execute("UPDATE backup SET verified = ?1, warned = NULL", [now()])?;
        Ok(())
    })
    .await
}

/// 不再备份了，别再提醒。
pub async fn forget(db: &Db) -> Result<()> {
    db.write(|tx| Ok(tx.execute("DELETE FROM backup", []).map(|_| ())?)).await
}

fn inspect(copy: &Path) -> Result<i64> {
    let conn = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let health: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    ensure!(health == "ok", "{health}");
    conn.query_row("SELECT mark FROM backup", [], |r| r.get(0)).context("it has no mark")
}

#[derive(Clone)]
pub struct Backups {
    db: Db,
    notices: Notices,
}

impl Backups {
    pub fn new(db: Db, notices: Notices) -> Self {
        Self { db, notices }
    }

    /// 一直看着。从没验证过的不管：那是没配异地备份。
    pub async fn watch(self) {
        loop {
            let me = self.clone();
            if let Err(e) = self.db.write_after(move |tx| Ok(((), me.look(tx, now())?))).await {
                tracing::error!("look at the backups: {e:#}");
            }
            tokio::time::sleep(LOOK).await;
        }
    }

    fn look(&self, tx: &Transaction, now: i64) -> Result<After> {
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        let found: Option<(i64, Option<i64>, Option<i64>)> =
            tx.query_row("SELECT started, verified, warned FROM backup", [], row).optional()?;
        let Some((started, verified, warned)) = found else { return Ok(After::default()) };
        let quiet = now - verified.unwrap_or(started);
        if quiet < OVERDUE || warned.is_some_and(|at| now - at < REMIND) {
            return Ok(After::default());
        }
        tx.execute("UPDATE backup SET warned = ?1", [now])?;
        let hours = quiet / HOUR;
        let body = match verified {
            Some(_) => format!("上一次从异地恢复成功是 {hours} 小时前。这之后的数据可能没有备份，去看看备份任务。"),
            None => format!("开始备份 {hours} 小时了，还没有一次从异地恢复成功。去看看备份任务。"),
        };
        let notice = Notice { title: "异地备份出问题了".into(), body, target: Target::Inbox, review: false };
        self.notices.send(tx, notice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notices;

    async fn db(dir: &Path) -> Db {
        let db = Db::migrate(&dir.join("live.db"), &[notices::SCHEMA, SCHEMA]).unwrap();
        mark(&db).await.unwrap();
        db
    }

    #[tokio::test]
    async fn only_a_fresh_whole_copy_counts() {
        let dir = tempfile::tempdir().unwrap();
        let db = db(dir.path()).await;
        let copy = db.backup(&dir.path().join("copies"), 9).await.unwrap();
        verify(&db, &copy).await.unwrap();

        mark(&db).await.unwrap();
        assert!(verify(&db, &copy).await.unwrap_err().to_string().contains("is old"));
        assert!(verify(&db, &dir.path().join("none.db")).await.is_err());
        let torn = dir.path().join("torn.db");
        std::fs::write(&torn, &std::fs::read(&copy).unwrap()[..8192]).unwrap();
        assert!(verify(&db, &torn).await.is_err());
    }

    #[tokio::test]
    async fn says_so_once_a_day_until_it_works_again() {
        let dir = tempfile::tempdir().unwrap();
        let empty = Db::migrate(&dir.path().join("empty.db"), &[notices::SCHEMA, SCHEMA]).unwrap();
        assert_eq!(told(&empty, 9 * OVERDUE).await, 0, "no backups were ever set up");

        let db = db(dir.path()).await;
        assert_eq!(told(&db, OVERDUE - HOUR).await, 0);
        assert_eq!(told(&db, OVERDUE + HOUR).await, 1);
        assert_eq!(told(&db, OVERDUE + 2 * HOUR).await, 1);
        assert_eq!(told(&db, OVERDUE + HOUR + REMIND).await, 2);

        let copy = db.backup(&dir.path().join("copies"), 9).await.unwrap();
        verify(&db, &copy).await.unwrap();
        assert_eq!(told(&db, OVERDUE - HOUR).await, 2);
        assert_eq!(told(&db, OVERDUE + HOUR).await, 3);
        forget(&db).await.unwrap();
        assert_eq!(told(&db, 9 * OVERDUE).await, 3);
    }

    /// 过了 `later` 再看一眼，一共告诉过用户几次。
    async fn told(db: &Db, later: i64) -> usize {
        let notices = Notices::new(db.clone(), None, reqwest::Client::new(), |_| Ok(vec![]));
        let backups = Backups::new(db.clone(), notices.clone());
        db.write_after(move |tx| Ok(((), backups.look(tx, now() + later)?))).await.unwrap();
        db.read(move |tx| Ok(notices.recent(tx, 99)?.len())).await.unwrap()
    }
}
