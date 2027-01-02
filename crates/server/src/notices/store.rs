//! 通知领域的表，只有本领域读写。

use anyhow::Result;
use rusqlite::{OptionalExtension, Row, Transaction};

use super::push::Device;
use super::{Actions, Notice, Received, Target};
use crate::db::{json, now};

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "notices", steps: &[include_str!("schema.sql"), include_str!("2-pending.sql")] };

fn key(target: &Target) -> Result<String> {
    Ok(serde_json::to_string(target)?)
}

pub fn insert(tx: &Transaction, Notice { title, body, target }: &Notice) -> Result<i64> {
    tx.execute(
        "INSERT INTO notice (title, body, target, unread, created_at) VALUES (?1, ?2, ?3, TRUE, ?4)",
        (title, body, key(target)?, now()),
    )?;
    Ok(tx.last_insert_rowid())
}

/// 从旧系统搬来的，编号照旧，不往设备上推。
pub fn restore(tx: &Transaction, Received { id, at, unread, notice }: &Received) -> Result<()> {
    let Notice { title, body, target } = notice;
    tx.execute(
        "INSERT INTO notice (id, title, body, target, unread, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (id, title, body, key(target)?, unread, at),
    )?;
    Ok(())
}

const COLUMNS: &str = "id, created_at, unread, title, body, target";

fn received(r: &Row) -> rusqlite::Result<Result<Received>> {
    let (id, at, unread, target) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(5)?);
    let (title, body) = (r.get(3)?, r.get(4)?);
    Ok(json(&target).map(|target| Received { id, at, unread, notice: Notice { title, body, target } }))
}

pub fn recent(tx: &Transaction, limit: usize) -> Result<Vec<Received>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM notice ORDER BY id DESC LIMIT ?1"))?;
    stmt.query_map([limit], received)?.map(|n| n?).collect()
}

pub fn unread(tx: &Transaction) -> Result<Vec<Target>> {
    let mut stmt = tx.prepare("SELECT DISTINCT target FROM notice WHERE unread")?;
    stmt.query_map([], |r| r.get::<_, String>(0))?.map(|target| json(&target?)).collect()
}

pub fn count_unread(tx: &Transaction) -> Result<i64> {
    Ok(tx.query_row("SELECT count(*) FROM notice WHERE unread", [], |r| r.get(0))?)
}

pub fn read(tx: &Transaction, target: &Target) -> Result<()> {
    let target = key(target)?;
    tx.execute("UPDATE notice SET unread = FALSE WHERE target = ?1 AND unread", [&target])?;
    tx.execute("DELETE FROM push_delivery WHERE target = ?1", [&target])?;
    Ok(())
}

pub fn read_through(tx: &Transaction, id: i64) -> Result<()> {
    tx.execute("UPDATE notice SET unread = FALSE WHERE id <= ?1 AND unread", [id])?;
    tx.execute("DELETE FROM push_delivery WHERE notice <= ?1", [id])?;
    Ok(())
}

pub fn forget(tx: &Transaction, target: &Target) -> Result<()> {
    tx.execute("DELETE FROM notice WHERE target = ?1", [key(target)?])?;
    Ok(())
}

// ---- 推送 ----

/// 平台的推送私钥；还没有就存下 `new`。
pub fn push_key(tx: &Transaction, new: &[u8]) -> Result<Vec<u8>> {
    tx.execute("INSERT OR IGNORE INTO push_key (only_one, secret) VALUES (1, ?1)", [new])?;
    Ok(tx.query_row("SELECT secret FROM push_key", [], |r| r.get(0))?)
}

/// 登记一台设备；登记过的换成现在的登录和密钥。
pub fn register(tx: &Transaction, Device { endpoint, p256dh, auth }: &Device, login: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO push_device (endpoint, p256dh, auth, login) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (endpoint) DO UPDATE SET p256dh = ?2, auth = ?3, login = ?4",
        (endpoint, p256dh, auth, login),
    )?;
    Ok(())
}

pub fn unregister(tx: &Transaction, endpoint: &str) -> Result<()> {
    tx.execute("DELETE FROM push_device WHERE endpoint = ?1", [endpoint])?;
    Ok(())
}

pub fn unregister_login(tx: &Transaction, login: &str) -> Result<()> {
    tx.execute("DELETE FROM push_device WHERE login = ?1", [login])?;
    Ok(())
}

/// 一次推送要送到一台设备：`push_delivery` 的一行。
pub type Delivery = i64;

/// 排给现在的每台设备。`record`：记下的那条通知。
pub fn enqueue(tx: &Transaction, notice: &Notice, actions: Actions, record: Option<i64>) -> Result<()> {
    let Notice { title, body, target } = notice;
    tx.execute(
        "INSERT INTO push_delivery (device, notice, title, body, target, review, created_at, failures, next_at)
         SELECT endpoint, ?1, ?2, ?3, ?4, ?5, ?6, 0, 0 FROM push_device",
        (record, title, body, key(target)?, actions.review(), now()),
    )?;
    Ok(())
}

/// 还没送到的，各自什么时候该试。
pub fn queue(tx: &Transaction) -> Result<Vec<(Delivery, i64)>> {
    let mut stmt = tx.prepare("SELECT id, next_at FROM push_delivery ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// 送一次要用的。
pub struct Parcel {
    pub notice: Notice,
    pub actions: Actions,
    /// 什么时候要推的，Unix 毫秒
    pub at: i64,
    pub device: Device,
    pub failures: u32,
}

/// 已经看过、或设备没有了的是 None。
pub fn parcel(tx: &Transaction, delivery: Delivery) -> Result<Option<Parcel>> {
    let query = "SELECT title, body, target, review, created_at, failures, device, p256dh, auth
                 FROM push_delivery JOIN push_device ON endpoint = device WHERE id = ?1";
    let row = |r: &Row| {
        let (title, body, target, review): (_, _, String, bool) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let (at, failures) = (r.get(4)?, r.get(5)?);
        let device = Device { endpoint: r.get(6)?, p256dh: r.get(7)?, auth: r.get(8)? };
        let actions = if review { Actions::Review } else { Actions::Open };
        Ok(json(&target).map(|target| Parcel { notice: Notice { title, body, target }, actions, at, device, failures }))
    };
    tx.query_row(query, [delivery], row).optional()?.transpose()
}

/// 送到了，或者不送了。
pub fn finish(tx: &Transaction, delivery: Delivery) -> Result<()> {
    tx.execute("DELETE FROM push_delivery WHERE id = ?1", [delivery])?;
    Ok(())
}

pub fn postpone(tx: &Transaction, delivery: Delivery, next_at: i64) -> Result<()> {
    tx.execute("UPDATE push_delivery SET failures = failures + 1, next_at = ?2 WHERE id = ?1", (delivery, next_at))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Db, Schema};

    #[tokio::test]
    async fn what_waited_for_the_user_is_no_longer_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.db");
        let before = Schema { domain: SCHEMA.domain, steps: &SCHEMA.steps[..1] };
        let old = Db::migrate(&path, &[before]).unwrap();
        let fill = |tx: &Transaction| {
            let add = "INSERT INTO notice (title, body, target, review, unread, created_at) VALUES (?1, '', '\"x\"', ?2, TRUE, 0)";
            for (title, review) in [
                ("工人 在等你", false),
                ("待你审核 · #1 甲", true),
                ("等你处理 · #2 乙", false),
                ("工人 · 几点", false),
            ] {
                tx.execute(add, (title, review))?;
            }
            Ok(())
        };
        old.write(fill).await.unwrap();
        drop(old);
        let db = Db::migrate(&path, &[SCHEMA]).unwrap();
        let titles = |tx: &Transaction| {
            let mut stmt = tx.prepare("SELECT title FROM notice")?;
            Ok(stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        };
        assert_eq!(db.read(titles).await.unwrap(), ["工人 · 几点"]);
    }
}
