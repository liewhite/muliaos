//! 搬完之后核对：库是好的、什么都没在跑、每个会话都读得出来并写得出合乎协议的请求。不发任何请求。

use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::Transaction;
use serde_json::Value;

use crate::models::{ModelRef, Protocol, written};
use crate::sessions::import as sessions;
use crate::tools::Tool;
use crate::{Config, Platform, vault};

/// 返回核对了什么；有一处不对就是错误。
pub async fn check(path: &Path) -> Result<String> {
    let config = Config::load(path)?;
    let Some(lock) = config.lock()? else { anyhow::bail!("a muliao-server is using {}", config.data_dir.display()) };
    let db = config.migrate_db(&lock)?;
    let vault = vault::Vault::open(db.clone(), config.vault.clone()).await?;
    let Platform { tools, .. } = Platform::new(&db, &vault, config.open_files()?, &config)?;
    let opened = db
        .read({
            let key = key(path)?;
            move |tx| unlock(tx, &key)
        })
        .await?;
    let providers: HashSet<String> = config.models.providers.into_keys().collect();
    let report = db.read(move |tx| {
        sound(tx)?;
        still(tx)?;
        reachable(tx, &providers)?;
        Ok(format!(
            "the database is sound; nothing is running; every agent and session has a configured model\n{}",
            rehearse(tx, &tools)?
        ))
    });
    Ok(format!("{}{opened}", report.await?))
}

fn sound(tx: &Transaction) -> Result<()> {
    let integrity: String = tx.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(integrity == "ok", "integrity_check: {integrity}");
    ensure!(!tx.prepare("PRAGMA foreign_key_check")?.exists([])?, "foreign_key_check found dangling rows");
    Ok(())
}

/// 一启动就会自己动起来的，一样都没有。
fn still(tx: &Transaction) -> Result<()> {
    for (what, query) in [
        ("running sessions", "SELECT 1 FROM session WHERE state = 'running' OR compact OR stopping"),
        ("queued mail", "SELECT 1 FROM mail"),
        ("waits", "SELECT 1 FROM wait"),
        ("open tool calls", "SELECT 1 FROM tool_call WHERE open"),
        ("enabled triggers", "SELECT 1 FROM trigger_def WHERE phase ->> '$.kind' = 'on'"),
        ("executions", "SELECT 1 FROM execution"),
        ("undelivered pushes", "SELECT 1 FROM push_delivery"),
    ] {
        ensure!(!tx.prepare(query)?.exists([])?, "there are {what}");
    }
    Ok(())
}

/// 以后要拿来发请求的模型，服务商都在配置里。历史里的（回复、用量）照原名，不看。
fn reachable(tx: &Transaction, providers: &HashSet<String>) -> Result<()> {
    let query =
        "SELECT model FROM agent WHERE model IS NOT NULL UNION SELECT model FROM session WHERE model IS NOT NULL";
    for name in super::rows(tx, query, |r| r.get::<_, String>(0))? {
        let model: ModelRef = name.parse().map_err(anyhow::Error::msg)?;
        ensure!(providers.contains(&model.provider), "the provider of {model} is not in the config");
    }
    Ok(())
}

fn rehearse(tx: &Transaction, tools: &[Tool]) -> Result<String> {
    let (mut biggest, mut problems, all) = (0, Vec::new(), sessions::all(tx)?);
    for (id, ..) in &all {
        let request = sessions::rehearse(tx, *id, tools).with_context(|| format!("session {id}"))?;
        for (protocol, wrong) in
            [(Protocol::Anthropic, anthropic as fn(&Value) -> Result<(), String>), (Protocol::OpenaiResponses, openai)]
        {
            let body = written(protocol, &"check:check".parse().map_err(anyhow::Error::msg)?, &request);
            biggest = biggest.max(body.to_string().len());
            if let Err(why) = wrong(&body) {
                problems.push(format!("session {id}, {protocol:?}: {why}"));
            }
        }
    }
    ensure!(problems.is_empty(), "{} malformed requests:\n{}", problems.len(), problems.join("\n"));
    let mut text = String::new();
    writeln!(text, "{} sessions load and make well-formed requests, the biggest has {biggest} bytes", all.len())?;
    Ok(text)
}

/// 两方轮流说、以用户开头，没有空的；每个调用的结果都在下一条里，而且排在最前面。
fn anthropic(body: &Value) -> Result<(), String> {
    let messages = body["messages"].as_array().ok_or("there are no messages")?;
    let mut calls: Vec<&str> = Vec::new();
    let mut seen = HashSet::new();
    for (i, message) in messages.iter().enumerate() {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        if message["role"] != role {
            return Err(format!("message {i} is not from the {role}"));
        }
        let content = message["content"].as_array().filter(|c| !c.is_empty()).ok_or(format!("message {i} is empty"))?;
        let kind = |block: &Value, kind: &str| block["type"] == kind;
        let results: Vec<_> = content.iter().take_while(|b| kind(b, "tool_result")).collect();
        let answered: Vec<_> = results.iter().filter_map(|b| b["tool_use_id"].as_str()).collect();
        if answered != calls || content.iter().filter(|b| kind(b, "tool_result")).count() != results.len() {
            return Err(format!("message {i} does not answer exactly the calls before it"));
        }
        if content.iter().any(|b| kind(b, "text") && b["text"].as_str().is_none_or(|t| t.trim().is_empty())) {
            return Err(format!("message {i} has blank text"));
        }
        calls.clear();
        for call in content.iter().filter(|b| kind(b, "tool_use")) {
            let id = call["id"].as_str().filter(|id| is_word(id)).ok_or(format!("message {i} has an odd call id"))?;
            call["name"].as_str().filter(|n| is_word(n)).ok_or(format!("message {i} has an odd tool name"))?;
            if !seen.insert(id) {
                return Err(format!("message {i} uses a call id again"));
            }
            calls.push(id);
        }
    }
    if calls.is_empty() { Ok(()) } else { Err("the last calls have no results".into()) }
}

fn is_word(text: &str) -> bool {
    (1..=128).contains(&text.len()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 每个调用正好有一个结果，在它后面。
fn openai(body: &Value) -> Result<(), String> {
    let mut open = HashSet::new();
    for (i, item) in body["input"].as_array().ok_or("there is no input")?.iter().enumerate() {
        let id = item["call_id"].as_str().unwrap_or_default();
        let fine = match item["type"].as_str() {
            Some("function_call") => item["name"].as_str().is_some_and(is_word) && open.insert(id),
            Some("function_call_output") => open.remove(id),
            Some("reasoning") => false,
            _ => match &item["content"] {
                Value::String(text) => !text.is_empty(),
                Value::Array(parts) => !parts.is_empty(),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => false,
            },
        };
        if !fine {
            return Err(format!("item {i} is not well-formed"));
        }
    }
    if open.is_empty() { Ok(()) } else { Err(format!("{} calls have no results", open.len())) }
}

/// vault 不把主密钥给别人，这里从配置里读。
fn key(path: &Path) -> Result<fernet::Fernet> {
    let config: toml::Table = toml::from_str(&std::fs::read_to_string(path)?).ok().context("unreadable config")?;
    let key = config.get("vault").and_then(|vault| vault.get("key")?.as_str());
    fernet::Fernet::new(key.context("there is no vault.key")?).context("vault.key is not a Fernet key")
}

fn unlock(tx: &Transaction, key: &fernet::Fernet) -> Result<String> {
    // 每一个都读得出来，包括 passkey 锁着的
    let all = vault::list(tx)?.len();
    let sealed = super::rows(tx, "SELECT sealed FROM secret WHERE lock = 'server'", |r| r.get::<_, String>(0))?;
    let opened = sealed.iter().filter(|sealed| key.decrypt(sealed).is_ok()).count();
    ensure!(opened == sealed.len(), "vault.key opens only {opened} of {} secrets", sealed.len());
    Ok(format!("vault.key opens all {opened} secrets locked by the server, {all} in total\n"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sees_what_a_provider_would_refuse() {
        let user = |content: Value| json!({ "role": "user", "content": content });
        let call = |id: &str| json!({ "role": "assistant", "content": [{ "type": "tool_use", "id": id, "name": "x", "input": {} }] });
        let result = |id: &str| user(json!([{ "type": "tool_result", "tool_use_id": id, "content": "" }]));
        let hello = || user(json!([{ "type": "text", "text": "x" }]));
        let check = |messages: Vec<Value>| anthropic(&json!({ "messages": messages }));
        assert_eq!(check(vec![hello(), call("a"), result("a")]), Ok(()));
        for wrong in [
            vec![call("a"), result("a")],
            vec![hello(), call("a")],
            vec![hello(), call("a"), result("b")],
            vec![hello(), call("a"), hello()],
            vec![hello(), call("a"), result("a"), call("a"), result("a")],
            vec![hello(), call("a:b"), result("a:b")],
            vec![user(json!([]))],
            vec![user(json!([{ "type": "text", "text": " " }]))],
        ] {
            assert!(check(wrong.clone()).is_err(), "{wrong:?}");
        }
        let call = json!({ "type": "function_call", "call_id": "a", "name": "x" });
        let output = json!({ "type": "function_call_output", "call_id": "a" });
        assert_eq!(openai(&json!({ "input": [call, output] })), Ok(()));
        assert!(openai(&json!({ "input": [output, call] })).is_err());
        assert!(openai(&json!({ "input": [call] })).is_err());
    }
}
