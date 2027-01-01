//! 通知领域的表，只有本领域读写。

use anyhow::Result;
use rusqlite::{OptionalExtension, Row, Transaction};

use super::push::Device;
use super::{Notice, Received, Target};
use crate::db::{json, now};

pub const SCHEMA: crate::db::Schema = crate::db::Schema { domain: "notices", steps: &[include_str!("schema.sql")] };

fn key(target: &Target) -> Result<String> {
    Ok(serde_json::to_string(target)?)
}

pub fn insert(tx: &Transaction, Notice { title, body, target, review }: &Notice) -> Result<i64> {
    tx.execute(
        "INSERT INTO notice (title, body, target, review, unread, created_at) VALUES (?1, ?2, ?3, ?4, TRUE, ?5)",
        (title, body, key(target)?, review, now()),
    )?;
    Ok(tx.last_insert_rowid())
}

/// 从旧系统搬来的，编号照旧，不往设备上推。
pub fn restore(tx: &Transaction, Received { id, at, unread, notice }: &Received) -> Result<()> {
    let Notice { title, body, target, review } = notice;
    tx.execute(
        "INSERT INTO notice (id, title, body, target, review, unread, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        (id, title, body, key(target)?, review, unread, at),
    )?;
    Ok(())
}

const COLUMNS: &str = "id, created_at, unread, title, body, target, review";

fn received(r: &Row) -> rusqlite::Result<Result<Received>> {
    let (id, at, unread, target) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(5)?);
    let (title, body, review) = (r.get(3)?, r.get(4)?, r.get(6)?);
    Ok(json(&target).map(|target| Received { id, at, unread, notice: Notice { title, body, target, review } }))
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
    tx.execute("UPDATE notice SET unread = FALSE WHERE target = ?1 AND unread", [key(target)?])?;
    drop_read(tx)
}

pub fn read_through(tx: &Transaction, id: i64) -> Result<()> {
    tx.execute("UPDATE notice SET unread = FALSE WHERE id <= ?1 AND unread", [id])?;
    drop_read(tx)
}

fn drop_read(tx: &Transaction) -> Result<()> {
    // 从排着队的查起：通知一直留着，越攒越多
    let read = "SELECT NOT unread FROM notice WHERE id = push_delivery.notice";
    tx.execute(&format!("DELETE FROM push_delivery WHERE ({read})"), [])?;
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

/// 一条通知要送到一台设备。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Delivery {
    pub notice: i64,
    /// 设备的 endpoint
    pub device: String,
}

/// 排给现在的每台设备。
pub fn enqueue(tx: &Transaction, notice: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO push_delivery (notice, device, failures, next_at) SELECT ?1, endpoint, 0, 0 FROM push_device",
        [notice],
    )?;
    Ok(())
}

/// 还没送到的，各自什么时候该试。
pub fn queue(tx: &Transaction) -> Result<Vec<(Delivery, i64)>> {
    let mut stmt = tx.prepare("SELECT notice, device, next_at FROM push_delivery ORDER BY notice")?;
    let rows = stmt.query_map([], |r| Ok((Delivery { notice: r.get(0)?, device: r.get(1)? }, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// 送一次要用的。
pub struct Parcel {
    pub notice: Received,
    pub device: Device,
    pub failures: u32,
}

/// 已经看过、或设备没有了的是 None。
pub fn parcel(tx: &Transaction, Delivery { notice, device }: &Delivery) -> Result<Option<Parcel>> {
    let query = "SELECT p256dh, auth, failures FROM push_delivery JOIN push_device ON endpoint = device
                 WHERE notice = ?1 AND device = ?2";
    let row =
        |r: &Row| Ok((Device { endpoint: device.clone(), p256dh: r.get(0)?, auth: r.get(1)? }, r.get::<_, u32>(2)?));
    let Some((device, failures)) = tx.query_row(query, (notice, device), row).optional()? else { return Ok(None) };
    let notice = tx.query_row(&format!("SELECT {COLUMNS} FROM notice WHERE id = ?1"), [notice], received)??;
    Ok(Some(Parcel { notice, device, failures }))
}

/// 送到了，或者不送了。
pub fn finish(tx: &Transaction, Delivery { notice, device }: &Delivery) -> Result<()> {
    tx.execute("DELETE FROM push_delivery WHERE notice = ?1 AND device = ?2", (notice, device))?;
    Ok(())
}

pub fn postpone(tx: &Transaction, Delivery { notice, device }: &Delivery, next_at: i64) -> Result<()> {
    tx.execute(
        "UPDATE push_delivery SET failures = failures + 1, next_at = ?3 WHERE notice = ?1 AND device = ?2",
        (notice, device, next_at),
    )?;
    Ok(())
}
