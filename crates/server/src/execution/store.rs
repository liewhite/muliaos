//! 执行领域的表，只有本领域读写。

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result, bail, ensure};
use muliao_protocol::{CallId, Epoch, JournalId, Machine, Operation, Outcome, Seq};
use rusqlite::{OptionalExtension, Transaction};

use super::{Client, ClientId, SecretRef, Settled, WhyNot, WhyUnknown};
use crate::db::{json, now};
use crate::refuse;

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "execution", steps: &[include_str!("schema.sql"), include_str!("connected.sql")] };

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
    if taken.is_some() {
        refuse!("已经有叫 {name} 的客户端");
    }
    tx.execute(
        "INSERT INTO client (id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        (id.to_string(), name, token_hash, now()),
    )?;
    Ok(())
}

pub fn clients(tx: &Transaction) -> Result<Vec<Client>> {
    let mut stmt =
        tx.prepare("SELECT id, name, machine, connected_at FROM client WHERE token_hash IS NOT NULL ORDER BY name")?;
    let rows =
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?, r.get(3)?)))?;
    rows.map(|row| {
        let (id, name, machine, connected_at) = row?;
        Ok(Client { id: id.parse()?, name, machine: machine.map(|m| json(&m)).transpose()?, connected_at })
    })
    .collect()
}

/// 移除：不能再连，没结局的执行都有了结局，返回它们。
pub fn remove_client(tx: &Transaction, id: ClientId) -> Result<Vec<CallId>> {
    let n =
        tx.execute("UPDATE client SET token_hash = NULL WHERE id = ?1 AND token_hash IS NOT NULL", [id.to_string()])?;
    if n == 0 {
        refuse!("没有这个客户端，可能已经移除了");
    }
    let open = open(tx, id)?;
    for call in &open {
        let why = match call.stage {
            Stage::Sent { .. } => LOST,
            Stage::Waiting => CANCELED,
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
        "UPDATE client SET machine = ?2, connected_at = ?3 WHERE id = ?1 AND token_hash IS NOT NULL",
        (id.to_string(), serde_json::to_string(machine)?, now()),
    )?;
    ensure!(n == 1, "the client was removed");
    Ok(())
}

// ---- 执行 ----

/// 要存的请求，都已编码。
#[derive(PartialEq, Eq)]
pub struct Entry {
    client: String,
    cwd: String,
    secrets: String,
    kind: String,
    operation: String,
}

impl Entry {
    pub fn new(
        client: ClientId,
        cwd: String,
        secrets: &BTreeMap<String, SecretRef>,
        operation: &Operation,
    ) -> Result<Self> {
        Ok(Self {
            client: client.to_string(),
            cwd,
            secrets: serde_json::to_string(secrets)?,
            kind: serde_json::to_string(&operation.kind())?,
            operation: serde_json::to_string(operation)?,
        })
    }

    /// 派发时占多少字节。
    pub fn size(&self) -> usize {
        serde_json::Value::from(self.cwd.as_str()).to_string().len() + self.secrets.len() + self.operation.len()
    }
}

/// 谁要这次执行的结局。
#[derive(Debug, Clone, Copy)]
pub enum WantedBy {
    /// 提交的一方：存下了编号，重启后还会来要
    Owner,
    /// 只有这个进程
    Process,
}

/// 这个客户端还在，没被移除。
pub fn is_usable(tx: &Transaction, id: ClientId) -> Result<bool> {
    let usable = "SELECT EXISTS (SELECT 1 FROM client WHERE id = ?1 AND token_hash IS NOT NULL)";
    Ok(tx.query_row(usable, [id.to_string()], |r| r.get(0))?)
}

pub fn insert(tx: &Transaction, id: CallId, entry: &Entry, wanted_by: WantedBy) -> Result<()> {
    let wanted_by = match wanted_by {
        WantedBy::Owner => "owner",
        WantedBy::Process => "process",
    };
    tx.execute(
        "INSERT INTO execution (id, client_id, cwd, secrets, kind, operation, wanted_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        (id.to_string(), &entry.client, &entry.cwd, &entry.secrets, &entry.kind, &entry.operation, wanted_by, now()),
    )?;
    Ok(())
}

pub fn release(tx: &Transaction, id: CallId) -> Result<()> {
    let open = tx
        .query_row("SELECT 1 FROM execution WHERE id = ?1 AND settled IS NULL", [id.to_string()], |_| Ok(()))
        .optional()?;
    ensure!(open.is_none(), "execution {id} is not over yet");
    tx.execute("DELETE FROM execution WHERE id = ?1", [id.to_string()])?;
    Ok(())
}

/// 不要它的结局了：有了的话拿走，没有就要求结束、以后有了直接删。返回现在知道的，和它归哪个客户端。
pub fn abandon(tx: &Transaction, id: CallId) -> Result<(Settled, Option<ClientId>)> {
    let exists =
        tx.query_row("SELECT 1 FROM execution WHERE id = ?1", [id.to_string()], |_| Ok(())).optional()?.is_some();
    if !exists {
        // 编号还没来得及提交
        return Ok((CANCELED, None));
    }
    let client = cancel(tx, id)?;
    let known = match settled(tx, id)? {
        Some(settled) => {
            release(tx, id)?;
            settled
        }
        None => {
            tx.execute("UPDATE execution SET wanted_by = 'nobody' WHERE id = ?1", [id.to_string()])?;
            Settled::Unknown(WhyUnknown::Abandoned)
        }
    };
    Ok((known, Some(client)))
}

/// 上一个进程自己要的那些，没人要了。
pub fn abandon_orphans(tx: &Transaction) -> Result<()> {
    let mut stmt = tx.prepare("SELECT id FROM execution WHERE wanted_by = 'process'")?;
    let orphans: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for id in orphans {
        abandon(tx, id.parse()?)?;
    }
    Ok(())
}

const CANCELED: Settled = Settled::NotExecuted(WhyNot::Canceled);
const LOST: Settled = Settled::Unknown(WhyUnknown::Lost);

/// 一次还没结局的执行。
pub struct Open {
    pub id: CallId,
    pub stage: Stage,
}

#[derive(Debug, Clone, Copy)]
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

/// 客户端连上时报的情况。
pub struct Report {
    pub journal: JournalId,
    pub held: HashSet<CallId>,
    pub last: Seq,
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
pub fn reconcile(tx: &Transaction, client: ClientId, report: &Report) -> Result<Reconciled> {
    // 客户端记下过的序号比库里用过的还大：这个库倒退过（从备份恢复）。从客户端的接着用
    let last = report.last.0 as i64;
    let rolled_back =
        tx.execute("UPDATE client SET seq = ?2 WHERE id = ?1 AND seq < ?2", (client.to_string(), last))? == 1;
    if rolled_back {
        tracing::warn!(%client, "the database is older than what this client has seen; it was probably restored");
    }
    let open = open(tx, client)?;
    let strangers = report.held.iter().filter(|id| !open.iter().any(|call| call.id == **id)).copied().collect();
    let mut settled = Vec::new();
    for Open { id, stage } in open {
        match judge(stage, report.held.contains(&id), report, rolled_back) {
            Verdict::Keep => {}
            Verdict::Adopt => {
                tx.execute(
                    "UPDATE execution SET journal = ?2, seq = ?3 WHERE id = ?1",
                    (id.to_string(), report.journal.to_string(), last),
                )?;
            }
            Verdict::Requeue => {
                tx.execute("UPDATE execution SET journal = NULL, seq = NULL WHERE id = ?1", [id.to_string()])?;
            }
            Verdict::Settle(how) => {
                settle(tx, client, id, &how)?;
                settled.push(id);
            }
        }
    }
    Ok(Reconciled { settled, strangers })
}

/// 对账时怎么处理一个没结局的执行。
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Keep,
    /// 记成派发过
    Adopt,
    /// 退回没派发过
    Requeue,
    Settle(Settled),
}

/// docs/rewrite.md「断线之后」的表。
fn judge(stage: Stage, held: bool, report: &Report, rolled_back: bool) -> Verdict {
    match (stage, held) {
        (Stage::Sent { .. }, true) => Verdict::Keep,
        // 库倒退到了派发它之前
        (Stage::Waiting, true) => Verdict::Adopt,
        // 没送到。不能留着旧序号：别的执行先送到、`last` 越过它，就会被当成送到过
        (Stage::Sent { journal, seq, canceled }, false) if journal == report.journal && seq > report.last => {
            if canceled { Verdict::Settle(CANCELED) } else { Verdict::Requeue }
        }
        // 换了执行记录，或者送到过、手里却没有了
        (Stage::Sent { .. }, false) => Verdict::Settle(LOST),
        (Stage::Waiting, false) if rolled_back => Verdict::Settle(LOST),
        (Stage::Waiting, false) => Verdict::Keep,
    }
}

/// 派发要用的内容。
pub struct Work {
    pub cwd: String,
    pub secrets: BTreeMap<String, SecretRef>,
    pub operation: Operation,
}

/// 存下的内容读不出来是内层的错误：只耽误它自己。
pub fn work(tx: &Transaction, id: CallId) -> Result<Result<Work>> {
    let (cwd, secrets, operation) =
        tx.query_row("SELECT cwd, secrets, operation FROM execution WHERE id = ?1", [id.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
    Ok(json(&secrets).and_then(|secrets| Ok(Work { cwd, secrets, operation: json(&operation)? })))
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
        settle(tx, client, id, &CANCELED)?;
    }
    Ok(client)
}

/// 写客户端报上来的结局，先核对是不是它那种操作的。
pub fn report(tx: &Transaction, client: ClientId, id: CallId, outcome: Outcome) -> Result<()> {
    let asked: Option<String> =
        tx.query_row("SELECT kind FROM execution WHERE id = ?1", [id.to_string()], |r| r.get(0)).optional()?;
    let settled = match outcome {
        Outcome::Done(done) if asked == Some(serde_json::to_string(&done.kind())?) => Settled::Done(done),
        Outcome::Done(_) => Settled::Unknown(WhyUnknown::Mismatched),
        Outcome::Failed(failure) => Settled::Failed(failure),
        Outcome::Interrupted => Settled::Unknown(WhyUnknown::Interrupted),
    };
    settle(tx, client, id, &settled)
}

/// 写结局；已经有了的、不是这个客户端的不动。没人要的直接删。
pub fn settle(tx: &Transaction, client: ClientId, id: CallId, settled: &Settled) -> Result<()> {
    tx.execute(
        "DELETE FROM execution WHERE id = ?1 AND client_id = ?2 AND wanted_by = 'nobody'",
        (id.to_string(), client.to_string()),
    )?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 逐行核对 docs/rewrite.md「断线之后」的表。
    #[test]
    fn judges_by_the_table() {
        let (ours, other) = (JournalId::new(), JournalId::new());
        let report = Report { journal: ours, held: HashSet::new(), last: Seq(5) };
        let sent = |journal, seq, canceled| Stage::Sent { journal, seq: Seq(seq), canceled };
        for (stage, held, rolled_back, verdict) in [
            (Stage::Waiting, false, false, Verdict::Keep),
            (Stage::Waiting, false, true, Verdict::Settle(LOST)),
            (Stage::Waiting, true, true, Verdict::Adopt),
            (sent(ours, 3, false), true, false, Verdict::Keep),
            (sent(ours, 9, true), true, false, Verdict::Keep),
            (sent(ours, 6, false), false, false, Verdict::Requeue),
            (sent(ours, 6, true), false, false, Verdict::Settle(CANCELED)),
            (sent(ours, 5, false), false, false, Verdict::Settle(LOST)),
            (sent(ours, 5, true), false, false, Verdict::Settle(LOST)),
            (sent(other, 9, false), false, false, Verdict::Settle(LOST)),
        ] {
            assert_eq!(judge(stage, held, &report, rolled_back), verdict, "{stage:?} held={held}");
        }
    }
}
