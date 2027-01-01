//! 执行领域的表，只有本领域读写。

use std::collections::{BTreeSet, HashSet};

use anyhow::{Context, Result, bail, ensure};
use muliao_protocol::{CallId, Epoch, JournalId, Machine, Operation, Seq};
use rusqlite::{OptionalExtension, Transaction};
use serde::de::DeserializeOwned;

use super::{ClientId, Request, Settled};

pub const SCHEMA: crate::db::Schema = crate::db::Schema { domain: "execution", steps: &[include_str!("schema.sql")] };

fn now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.expect("the clock is past 1970").as_millis() as i64
}

fn json<T: DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).context("unreadable JSON in the database")
}

/// 开始新的任期。取当前时间与上一任加一中较大的：从备份恢复了旧库，任期也不会倒退到客户端见过的以下。
pub fn next_epoch(tx: &Transaction) -> Result<Epoch> {
    let value: i64 = tx.query_row(
        "INSERT INTO epoch VALUES (1, ?1) ON CONFLICT DO UPDATE SET value = max(value + 1, excluded.value) RETURNING value",
        [now()],
        |r| r.get(0),
    )?;
    Ok(Epoch(value as u64))
}

// ---- 客户端 ----

pub fn add_client(tx: &Transaction, id: ClientId, name: &str, token_hash: &str) -> Result<()> {
    let taken = tx
        .query_row("SELECT 1 FROM client WHERE name = ?1 AND token_hash IS NOT NULL", [name], |_| Ok(()))
        .optional()?;
    ensure!(taken.is_none(), "there is already a client named {name}");
    tx.execute(
        "INSERT INTO client (id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        (id.to_string(), name, token_hash, now()),
    )?;
    Ok(())
}

/// 移除：不能再连，没结局的执行都有了结局，返回它们。
pub fn remove_client(tx: &Transaction, id: ClientId) -> Result<Vec<CallId>> {
    let n =
        tx.execute("UPDATE client SET token_hash = NULL WHERE id = ?1 AND token_hash IS NOT NULL", [id.to_string()])?;
    ensure!(n == 1, "no such client");
    let open = open(tx, id)?;
    for call in &open {
        let why = match call.stage {
            Stage::Sent { .. } => Settled::Lost,
            Stage::Waiting => Settled::Canceled,
        };
        settle(tx, id, call.id, &why)?;
    }
    Ok(open.into_iter().map(|call| call.id).collect())
}

pub fn client_by_token(tx: &Transaction, token_hash: &str) -> Result<Option<ClientId>> {
    let id: Option<String> =
        tx.query_row("SELECT id FROM client WHERE token_hash = ?1", [token_hash], |r| r.get(0)).optional()?;
    id.map(|s| s.parse().context("bad client id")).transpose()
}

/// 连上了：记下它所在的机器。已被移除就是错误。
pub fn connected(tx: &Transaction, id: ClientId, machine: &Machine) -> Result<()> {
    let n = tx.execute(
        "UPDATE client SET machine = ?2 WHERE id = ?1 AND token_hash IS NOT NULL",
        (id.to_string(), serde_json::to_string(machine)?),
    )?;
    ensure!(n == 1, "the client was removed");
    Ok(())
}

// ---- 执行 ----

pub fn insert(tx: &Transaction, id: CallId, r: &Request) -> Result<()> {
    let usable = tx
        .query_row("SELECT 1 FROM client WHERE id = ?1 AND token_hash IS NOT NULL", [r.client.to_string()], |_| Ok(()))
        .optional()?;
    ensure!(usable.is_some(), "no such client");
    tx.execute(
        "INSERT INTO execution (id, client_id, cwd, secrets, operation, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (
            id.to_string(),
            r.client.to_string(),
            &r.cwd,
            serde_json::to_string(&r.secrets)?,
            serde_json::to_string(&r.operation)?,
            now(),
        ),
    )?;
    Ok(())
}

/// 一次还没结局的执行。
pub struct Open {
    pub id: CallId,
    pub stage: Stage,
}

pub enum Stage {
    /// 没派发过。此时一取消就有结局，所以没有「没派发却已取消」
    Waiting,
    /// 派发给了 `journal`
    Sent { journal: JournalId, seq: Seq, canceled: bool },
}

/// 这个客户端还没结局的执行，先来的在前。
pub fn open(tx: &Transaction, client: ClientId) -> Result<Vec<Open>> {
    let mut stmt = tx.prepare(
        "SELECT id, journal, seq, canceled FROM execution WHERE client_id = ?1 AND settled IS NULL ORDER BY created_at, rowid",
    )?;
    let rows = stmt.query_map([client.to_string()], |r| {
        let sent = (r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, bool>(3)?);
        Ok((r.get::<_, String>(0)?, sent))
    })?;
    rows.map(|row| {
        let (id, sent) = row?;
        let stage = match sent {
            (None, None, false) => Stage::Waiting,
            (Some(journal), Some(seq), canceled) => {
                Stage::Sent { journal: journal.parse()?, seq: Seq(seq as u64), canceled }
            }
            bad => bail!("execution {id} is in an impossible state: {bad:?}"),
        };
        Ok(Open { id: id.parse()?, stage })
    })
    .collect()
}

/// 对账的结果。
pub struct Reconciled {
    /// 这次有了结局的
    pub settled: Vec<CallId>,
    /// 客户端手里有、这边却不认为没结局的
    pub strangers: Vec<CallId>,
}

/// 客户端刚连上，按 docs/rewrite.md「断线之后」的表对账。必须在一个事务里做完：只做一半的话，下次对账会被它误导。
/// 做完之后，没结局的执行里派发过的都在客户端手里，其余的都没送到过。
pub fn reconcile(
    tx: &Transaction,
    client: ClientId,
    journal: JournalId,
    held: &HashSet<CallId>,
    last: Seq,
) -> Result<Reconciled> {
    // 客户端记下过的序号比库里用过的还大：这个库倒退过（从备份恢复）。从客户端的接着用
    let rolled_back =
        tx.execute("UPDATE client SET seq = ?2 WHERE id = ?1 AND seq < ?2", (client.to_string(), last.0 as i64))? == 1;
    if rolled_back {
        tracing::warn!(%client, "the database is older than what this client has seen; it was probably restored");
    }
    let open = open(tx, client)?;
    let strangers = held.iter().filter(|id| !open.iter().any(|call| call.id == **id)).copied().collect();
    let mut settled = Vec::new();
    for call in open {
        let why = match (held.contains(&call.id), call.stage) {
            (true, Stage::Sent { .. }) => continue,
            // 库倒退到了派发它之前
            (true, Stage::Waiting) => {
                tx.execute(
                    "UPDATE execution SET journal = ?2, seq = ?3 WHERE id = ?1",
                    (call.id.to_string(), journal.to_string(), last.0 as i64),
                )?;
                continue;
            }
            // 没送到。退回没派发过：留着旧序号的话，别的执行先送到、`last` 越过它，就会被当成送到过
            (false, Stage::Sent { journal: to, seq, canceled }) if to == journal && seq > last => {
                if !canceled {
                    tx.execute("UPDATE execution SET journal = NULL, seq = NULL WHERE id = ?1", [call.id.to_string()])?;
                    continue;
                }
                Settled::Canceled
            }
            // 换了执行记录，或者送到过、手里却没有了
            (false, Stage::Sent { .. }) => Settled::Lost,
            (false, Stage::Waiting) if rolled_back => Settled::Lost,
            (false, Stage::Waiting) => continue,
        };
        settle(tx, client, call.id, &why)?;
        settled.push(call.id);
    }
    Ok(Reconciled { settled, strangers })
}

/// 派发要用的内容。
pub struct Work {
    pub cwd: String,
    pub secrets: BTreeSet<String>,
    pub operation: Operation,
}

pub fn work(tx: &Transaction, id: CallId) -> Result<Work> {
    let (cwd, secrets, operation) =
        tx.query_row("SELECT cwd, secrets, operation FROM execution WHERE id = ?1", [id.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
    Ok(Work { cwd, secrets: json(&secrets)?, operation: json(&operation)? })
}

/// 记下要派发给 `journal`，返回这次的序号；已有结局或被取消了就是 None，不能再派发。
pub fn dispatch(tx: &Transaction, client: ClientId, id: CallId, journal: JournalId) -> Result<Option<Seq>> {
    let seq: i64 =
        tx.query_row("UPDATE client SET seq = seq + 1 WHERE id = ?1 RETURNING seq", [client.to_string()], |r| {
            r.get(0)
        })?;
    let n = tx.execute(
        "UPDATE execution SET journal = ?2, seq = ?3 WHERE id = ?1 AND settled IS NULL AND canceled = 0",
        (id.to_string(), journal.to_string(), seq),
    )?;
    Ok((n == 1).then_some(Seq(seq as u64)))
}

/// 要求取消，返回它归哪个客户端。从没派发过的当场就有结局。
pub fn cancel(tx: &Transaction, id: CallId) -> Result<ClientId> {
    let (client, dispatched): (String, bool) = tx
        .query_row("SELECT client_id, journal IS NOT NULL FROM execution WHERE id = ?1", [id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
        .context("no such execution")?;
    let client = client.parse()?;
    tx.execute("UPDATE execution SET canceled = 1 WHERE id = ?1 AND settled IS NULL", [id.to_string()])?;
    if !dispatched {
        settle(tx, client, id, &Settled::Canceled)?;
    }
    Ok(client)
}

/// 写结局；已经有了的、不是这个客户端的不动。
pub fn settle(tx: &Transaction, client: ClientId, id: CallId, settled: &Settled) -> Result<()> {
    tx.execute(
        "UPDATE execution SET settled = ?3, settled_at = ?4 WHERE id = ?1 AND client_id = ?2 AND settled IS NULL",
        (id.to_string(), client.to_string(), serde_json::to_string(settled)?, now()),
    )?;
    Ok(())
}

pub fn settled(tx: &Transaction, id: CallId) -> Result<Option<Settled>> {
    let text: Option<String> = tx
        .query_row("SELECT settled FROM execution WHERE id = ?1", [id.to_string()], |r| r.get(0))
        .optional()?
        .context("no such execution")?;
    text.as_deref().map(json).transpose()
}
