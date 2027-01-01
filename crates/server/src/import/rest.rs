//! 触发器、通知、工作历史和用量。

use anyhow::{Context, Result};
use base64::Engine;
use jiff::tz::TimeZone;
use rusqlite::Transaction;

use super::old::{self, Old, Precheck, TriggerConfig, uuid};
use super::people::Present;
use super::report::{Report, Section};
use super::{Models, rows};
use crate::history::{self, Failure, Importance, New};
use crate::models::Usage;
use crate::notices::{self, Notice, Received, Target};
use crate::triggers::{self, Check, Fault, How, Past};
use crate::usage;

/// 旧系统里前置检查的时限，写死的。
const CHECK_SECONDS: u32 = 60;

/// 一律停用。
pub fn triggers(
    old: &Old,
    tx: &Transaction,
    present: &Present,
    timezone: &TimeZone,
    report: &mut Report,
) -> Result<()> {
    struct Row {
        id: i64,
        name: String,
        agent: String,
        prompt: String,
        config: String,
        enabled: bool,
        precheck: Option<String>,
        skipped: i64,
        last_session: Option<String>,
        last_fired: Option<i64>,
        baseline: Option<String>,
        finished_at: Option<i64>,
    }
    let query = "SELECT id, name, agent_id, prompt, config, enabled, precheck, skipped, last_session_id, last_fired_at,
                        baseline, finished_at FROM trigger_def ORDER BY id";
    let all = rows(&old.db, query, |r| {
        Ok(Row {
            id: r.get(0)?,
            name: r.get(1)?,
            agent: r.get(2)?,
            prompt: r.get(3)?,
            config: r.get(4)?,
            enabled: r.get(5)?,
            precheck: r.get(6)?,
            skipped: r.get(7)?,
            last_session: r.get(8)?,
            last_fired: r.get(9)?,
            baseline: r.get(10)?,
            finished_at: r.get(11)?,
        })
    })?;
    let now = crate::db::now();
    for row in all {
        let Some(agent) = present.get(&row.agent).copied() else {
            report.note(Section::Skipped, format!("触发器 {}（{}）：它的 agent 已经删除", row.name, row.id));
            continue;
        };
        let how = how(&row.config, row.precheck.as_deref()).with_context(|| format!("trigger {}", row.id))?;
        if row.finished_at.is_none() {
            if let Err(why) = how.next(now, timezone) {
                report.note(
                    Section::Changed,
                    format!("触发器 {}（{}）：新系统里要改了才能启用：{why:#}", row.name, row.id),
                );
            }
            if row.enabled {
                report.note(Section::Enabled, format!("{}（{}）", row.name, row.id));
            }
        }
        let faults = "SELECT error, at FROM trigger_fault WHERE trigger_id = ?1 ORDER BY at DESC LIMIT 1";
        let mut faults = old.db.prepare_cached(faults)?;
        let fault =
            faults.query_map([row.id], |r| Ok(Fault { error: r.get(0)?, at: r.get(1)? }))?.next().transpose()?;
        let missed = || {
            let why = fault.as_ref().map_or("旧系统没有写明原因", |f| f.error.as_str());
            format!("没有触发：{why}")
        };
        let finished = row.finished_at.map(|at| (at, row.last_fired.is_none().then(missed)));
        let past = Past {
            id: row.id.into(),
            name: row.name,
            agent,
            prompt: row.prompt,
            how,
            finished,
            skipped: row.skipped,
            last_session: row.last_session.map(|id| anyhow::Ok(uuid(&id)?.parse()?)).transpose()?,
            last_fired: row.last_fired,
            baseline: row.baseline,
            fault,
        };
        triggers::restore(tx, past).with_context(|| format!("trigger {}", row.id))?;
    }
    Ok(())
}

fn how(config: &str, precheck: Option<&str>) -> Result<How> {
    let precheck: Option<Precheck> = precheck.map(old::json).transpose()?;
    let check = precheck.map(|Precheck { command, fire_when, secrets }| Check {
        command,
        fire_when,
        secrets,
        timeout_seconds: CHECK_SECONDS,
    });
    Ok(match old::json(config)? {
        TriggerConfig::Schedule { cron } => {
            How::Schedule { cron: cron.split_whitespace().collect::<Vec<_>>().join(" "), check }
        }
        TriggerConfig::Once { at } => How::Once { at, check },
        TriggerConfig::Stream { command, secrets, debounce_seconds } => {
            How::Stream { command, secrets, debounce_seconds: debounce_seconds.ceil() as u32 }
        }
    })
}

pub fn notices(old: &Old, tx: &Transaction, report: &mut Report) -> Result<()> {
    type Row = (i64, String, String, Option<String>, Option<String>, bool, i64);
    let query = "SELECT id, title, body, session_id, url, unread, created_at FROM notification ORDER BY id";
    let all: Vec<Row> =
        rows(&old.db, query, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?;
    let exists = |query: &str, id: &str| -> Result<bool> { Ok(old.db.prepare_cached(query)?.exists([id])?) };
    for (id, title, body, session, url, unread, at) in all {
        let issue = url.as_deref().and_then(|url| url.strip_prefix("/issues/")?.parse::<i64>().ok());
        let linked = url.as_deref().and_then(|url| url.strip_prefix("/sessions/"));
        let session = session.as_deref().or(linked);
        let target = match (issue, session) {
            (Some(issue), _) if exists("SELECT 1 FROM issue WHERE id = ?1", &issue.to_string())? => {
                Target::Issue(issue)
            }
            (_, Some(session)) if exists("SELECT 1 FROM session WHERE id = ?1", session)? => {
                Target::Session(uuid(session)?.parse()?)
            }
            (None, None) if url.is_none() => Target::Inbox,
            _ => {
                report.note(Section::Changed, "通知原来指向的页面没有了：点开是通知页");
                Target::Inbox
            }
        };
        let notice = Notice { title, body, target, review: false };
        notices::restore(tx, &Received { id, at, unread, notice })?;
    }
    for _ in 0..old.count("SELECT count(*) FROM push_subscription")? {
        report.note(Section::Skipped, "推送订阅：要跟着一次登录，在新系统里登录后重新打开推送");
    }
    let key = old.home.join("data/vapid_private.pem");
    if key.exists() {
        notices::restore_key(tx, &private_key(&std::fs::read_to_string(key)?)?)?;
    }
    Ok(())
}

/// PKCS#8 里的 P-256 私钥。
fn private_key(pem: &str) -> Result<Vec<u8>> {
    let text: String = pem.lines().filter(|line| !line.starts_with("-----")).map(str::trim).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(text).ok().context("vapid_private.pem is not PEM")?;
    // ECPrivateKey：version 1，接着是 32 字节的私钥
    let mark = [0x02, 0x01, 0x01, 0x04, 0x20];
    let at = der.windows(mark.len()).position(|here| here == mark).context("vapid_private.pem is not an EC key")?;
    let key = der.get(at + mark.len()..at + mark.len() + 32).context("vapid_private.pem is cut short")?;
    Ok(key.to_vec())
}

pub fn history(old: &Old, tx: &Transaction) -> Result<()> {
    type Row = (i64, String, String, String, String, String, i64, Option<String>, i64);
    let query = "SELECT id, agent_id, day, title, summary, refs, importance, session_id, created_at
                 FROM history_entry ORDER BY id";
    let all: Vec<Row> = rows(&old.db, query, |r| {
        let (id, agent, day, title, summary) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        Ok((id, agent, day, title, summary, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
    })?;
    for (id, agent, day, title, summary, refs, importance, session, at) in all {
        let new =
            New { day: day.parse()?, title, summary, refs: old::json(&refs)?, importance: Importance::of(importance)? };
        let session = session.map(|id| anyhow::Ok(uuid(&id)?.parse()?)).transpose()?;
        history::restore(tx, &history::Entry { id, agent: uuid(&agent)?.parse()?, new, session, at })?;
    }
    let failed = "SELECT agent_id, session_id, error, coalesce(finished_at, started_at)
                  FROM run JOIN session ON session.id = session_id WHERE state = 'failed' ORDER BY run.id";
    for (agent, session, error, at) in rows(&old.db, failed, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get(3)?))
    })? {
        let (agent, session) = (uuid(&agent)?.parse()?, uuid(&session)?.parse()?);
        history::add_failure(tx, &Failure { agent, session, error: error.unwrap_or_default(), at })?;
    }
    Ok(())
}

pub fn usage(old: &Old, tx: &Transaction, models: &Models, report: &mut Report) -> Result<()> {
    let query = "SELECT agent_id, session_id, model, input, output, cache_read, cache_write, at FROM usage ORDER BY id";
    let mut stmt = old.db.prepare(query)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (agent, session): (String, String) = (r.get(0)?, r.get(1)?);
        let used = Usage { input: r.get(3)?, output: r.get(4)?, cache_read: r.get(5)?, cache_write: r.get(6)? };
        let model = models.named(&r.get::<_, String>(2)?)?;
        let session = if session.is_empty() {
            report.note(Section::Changed, "用量没有记是哪个会话的：记成全零的编号，合计不受影响");
            uuid::Uuid::nil().to_string()
        } else {
            uuid(&session)?
        };
        usage::record_at(tx, uuid(&agent)?.parse()?, session.parse()?, &model, &used, r.get(7)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::triggers::FireWhen;

    #[test]
    fn triggers_keep_how_they_fire() {
        let check = r#"{"command":"ls","fireWhen":"changed","secrets":["A"]}"#;
        let How::Schedule { cron, check: Some(check) } =
            how(r#"{"kind":"Schedule","cron":"0  9 * * 1"}"#, Some(check)).unwrap()
        else {
            panic!()
        };
        assert_eq!((cron.as_str(), check.fire_when, check.secrets), ("0 9 * * 1", FireWhen::Changed, vec!["A".into()]));
        let stream = r#"{"kind":"Stream","command":"tail","secrets":[],"debounceSeconds":0.5}"#;
        assert!(matches!(how(stream, None).unwrap(), How::Stream { debounce_seconds: 1, .. }));
    }

    #[test]
    fn finds_the_key_inside_the_pem() {
        let mut der = vec![0x30, 0x41, 0x02, 0x01, 0x00, 0x04, 0x27, 0x30, 0x25, 0x02, 0x01, 0x01, 0x04, 0x20];
        der.extend([7; 32]);
        let text = base64::engine::general_purpose::STANDARD.encode(&der);
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{text}\n-----END PRIVATE KEY-----\n");
        assert_eq!(private_key(&pem).unwrap(), [7; 32]);
        assert!(private_key("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----").is_err());
    }
}
