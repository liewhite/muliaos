//! 用一份很小的假旧数据整个搬一遍。

use std::fs;

use rusqlite::Connection;

use super::*;
use crate::library::{self, Spot};
use crate::models::Part;
use crate::sessions::{self, Body, Progress, SessionId, Source};
use crate::tools::Ending;

const CLIENT: &str = "11111111-2222-4333-8444-555555555555";
/// 旧系统的表，只留搬的时候要读的列。
const SCHEMA: &str = "
CREATE TABLE agent (id, name, state, is_default, renamed_from, created_at);
CREATE TABLE session (id, agent_id, origin, origin_ref, parent_id, model, created_at, updated_at);
CREATE TABLE inbox (id INTEGER PRIMARY KEY, session_id, letter);
CREATE TABLE run (id INTEGER PRIMARY KEY, session_id, state, error, started_at, finished_at);
CREATE TABLE entry (id INTEGER PRIMARY KEY, session_id, kind, body, finished_at);
CREATE TABLE tool_call (entry_id, call_id, state, result);
CREATE TABLE wait (id INTEGER PRIMARY KEY, session_id);
CREATE TABLE delegation (id); CREATE TABLE job (id); CREATE TABLE script_grant (id);
CREATE TABLE upload (id, sha256, name);
CREATE TABLE usage (id INTEGER PRIMARY KEY, at, agent_id, session_id, model, input, output, cache_read, cache_write);
CREATE TABLE notification (id INTEGER PRIMARY KEY, title, body, session_id, url, unread, created_at);
CREATE TABLE push_subscription (endpoint);
CREATE TABLE issue (id INTEGER PRIMARY KEY AUTOINCREMENT, title, description, status, priority, owner_id, assignee, created_at, updated_at);
CREATE TABLE issue_dep (issue_id, upstream_id);
CREATE TABLE issue_event (id INTEGER PRIMARY KEY, issue_id, at, actor, session_id, activity);
CREATE TABLE issue_nudge (issue_id, agent_id);
CREATE TABLE trigger_def (id INTEGER PRIMARY KEY, name, agent_id, prompt, config, enabled, precheck, skipped, last_session_id, last_fired_at, baseline, finished_at);
CREATE TABLE trigger_fault (trigger_id, error, at);
CREATE TABLE history_entry (id INTEGER PRIMARY KEY, agent_id, day, title, summary, refs, importance, session_id, created_at);
";

/// a 在用，b 归档，c 删掉了；会话 1 做到一半，2 是它委派 b 开出的。
const DATA: &str = r##"
INSERT INTO agent VALUES ('aaaaaaaaaaaa', 'a', 'active', 1, NULL, 1), ('bbbbbbbbbbbb', 'b', 'archived', 0, NULL, 2), ('cccccccccccc', 'c', 'deleted', 0, NULL, 3);
INSERT INTO session VALUES ('0000000000000001', 'aaaaaaaaaaaa', 'issue', '7', NULL, NULL, 5, 90),
  ('0000000000000002', 'bbbbbbbbbbbb', 'thread', '查一下', '0000000000000001', 'claude-x', 6, 80);
INSERT INTO inbox VALUES (1, '0000000000000001', '{"source":{"User":{}},"text":"还在吗","checkIn":false}');
INSERT INTO run VALUES (1, '0000000000000001', 'running', NULL, 1, NULL), (2, '0000000000000002', 'failed', '断了', 1, 9);
INSERT INTO entry VALUES
 (1, '0000000000000001', 'letter', '{"Mail":{"letter":{"source":{"User":{}},"text":"开始","files":["up"],"checkIn":false}}}', 10),
 (2, '0000000000000001', 'reply', '{"Reply":{"parts":[{"Reasoning":{"block":{"protocol":"anthropic","data":{"type":"thinking","thinking":"想想","signature":"s"}}}},{"Reasoning":{"block":{"protocol":"anthropic","data":{"type":"thinking","thinking":"","signature":"s"}}}},{"ToolCall":{"id":"c1","name":"mcp:x","args":"{}"}}],"model":"claude-x","usage":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0},"stopReason":"completed","interrupted":false}}', 20),
 (3, '0000000000000001', 'compaction', '{"Compaction":{"summary":"做了一半","from":2}}', 30),
 (4, '0000000000000001', 'reply', '{"Reply":{"parts":[{"Text":{"text":""}},{"ToolCall":{"id":"c2","name":"run_shell","args":"{}"}},{"ToolCall":{"id":"c3","name":"run_shell","args":"{"}}],"model":"","usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"interrupted":true}}', 40),
 (5, '0000000000000002', 'letter', '{"Mail":{"letter":{"source":{"Delegation":{"from":"0000000000000001","agent":"a"}},"text":"查","replyTo":{"x":1},"checkIn":true}}}', 50);
INSERT INTO tool_call VALUES (2, 'c1', 'done', '{"content":[{"Text":{"text":"好"}}],"isError":false}'), (4, 'c2', 'running', NULL);
INSERT INTO usage VALUES (1, 20, 'aaaaaaaaaaaa', '', 'claude:x', 1, 2, 0, 0), (2, 20, 'dddddddddddd', '0000000000000009', 'claude:x', 1, 2, 0, 0);
INSERT INTO notification VALUES (1, 't', 'b', NULL, '/issues/7', 1, 1), (2, 't', 'b', NULL, '/issues/99', 0, 1);
INSERT INTO push_subscription VALUES ('e');
INSERT INTO issue VALUES (7, 't', 'd', 'in_progress', 'high', 'aaaaaaaaaaaa', 'aaaaaaaaaaaa', 1, 9), (8, 't', '', 'backlog', 'none', 'cccccccccccc', 'user', 1, 9);
INSERT INTO issue VALUES (20, 'x', '', 'done', 'none', NULL, NULL, 1, 1);
DELETE FROM issue WHERE id = 20;
INSERT INTO issue_dep VALUES (7, 8);
INSERT INTO issue_event VALUES (1, 7, 1, 'user', NULL, '{"Created":{"files":["up"]}}'),
 (2, 7, 2, 'aaaaaaaaaaaa', NULL, '{"Commented":{"text":"看","files":["muliao-file:up/a.txt"]}}'),
 (3, 7, 3, 'system', '0000000000000001', '{"SessionFailed":{"error":"断"}}'),
 (4, 7, 4, 'user', NULL, '{"Approved":{}}');
INSERT INTO trigger_def VALUES (1, 'on', 'aaaaaaaaaaaa', 'p', '{"kind":"Schedule","cron":"0 9 * * *"}', 1, NULL, 0, NULL, NULL, NULL, NULL),
 (2, 'over', 'aaaaaaaaaaaa', 'p', '{"kind":"Once","at":"2026-01-01T00:00:00Z"}', 0, NULL, 0, NULL, NULL, NULL, 77),
 (3, 'orphan', 'cccccccccccc', 'p', '{"kind":"Schedule","cron":"0 9 * * *"}', 1, NULL, 0, NULL, NULL, NULL, NULL);
INSERT INTO history_entry VALUES (4, 'aaaaaaaaaaaa', '2026-01-01', 't', 's', '["#7"]', 2, '0000000000000001', 5);
"##;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn old_home(home: &Path) {
    write(&home.join("config.toml"), "[general]\ndata_dir = \"/old/data\"\n[other]\nx = 1\n");
    let assets = home.join("assets");
    let access = "[roles.r]\ndescription = \"d\"\nallow = [\"use:skill:s\", \"write:path:~/x\"]\n
        [agents.aaaaaaaaaaaa]\nroles = [\"r\"]\ndeny = [\"use:tool:trigger_*\", \"use:tool:write_file\"]\n";
    write(&assets.join("platform/access.toml"), access);
    write(&assets.join("platform/memory/global.md"), "大家都知道\n");
    write(&assets.join("platform/skills/s/SKILL.md"), "---\ndescription: 干活\napproval: [run.sh]\n---\n");
    write(&assets.join("platform/skills/s/run.sh"), "ls");
    write(&assets.join("platform/skills/s/__pycache__/x.pyc"), "x");
    write(&assets.join("platform/mcp/m.json"), r#"{"transport":"stdio","command":"npx","args":["x"]}"#);
    write(&assets.join("a/agent.toml"), "description = \"甲\"\nmodel = \"gone:m\"\ngroup = \"组\"\n");
    write(&assets.join("a/memory.md"), "我的");
    write(&assets.join("a/secrets/A_KEY.toml"), "description = \"d\"\nciphertext = \"密文\"\n");
    let passkey = "description = \"d\"\nusage = \"sign\"\nkeypair = \"secp256k1\"
        address = \"0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf\"
        [passkey]\nrp = \"r\"\ncredential = \"c\"\niv = \"i\"\nciphertext = \"x\"\n";
    write(&assets.join("a/secrets/B_KEY.toml"), passkey);
    write(&assets.join("b/agent.toml"), "description = \"乙\"\n");
    let hash = Sha256::of(b"hello").to_string();
    write(&home.join("data/files").join(&hash[..2]).join(&hash), "hello");
    let db = Connection::open(home.join("data/muliao.db")).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(DATA).unwrap();
    db.execute("INSERT INTO upload VALUES ('up', ?1, 'a.txt')", [hash]).unwrap();
}

fn config(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("server.toml");
    let text = format!(
        "data_dir = {:?}\nlisten = \"127.0.0.1:0\"\ntimezone = \"Asia/Shanghai\"\n[web]\npassword = \"p\"\n[vault]\nkey = \"{}\"
         [models]\ndefault = \"strata:m\"\n[models.providers.strata]\nprotocol = \"anthropic\"\nbase_url = \"http://x\"\napi_key = \"k\"\n",
        dir.join("data"),
        crate::vault::new_key()
    );
    write(&path, &text);
    path
}

#[tokio::test]
async fn moves_everything_and_starts_nothing() {
    let (home, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    old_home(home.path());
    let path = config(new.path());
    let config = Config::load(&path).unwrap();
    let client = CLIENT.parse().unwrap();
    let to = |new: &str| [format!("claude={new}").parse::<Renamed>().unwrap()];
    assert!(import(&config, home.path(), client, &to("nobody")).is_err(), "the new name is not in the config");
    let renamed = to("strata");
    let Done { report, token } = import(&config, home.path(), client, &renamed).unwrap();
    assert!(token.is_some());
    for said in ["on（1）", "orphan（3）", "write:path:~/x", "gone:m：agent a", "c（cccccccccccc）", "__pycache__"]
    {
        assert!(report.contains(said), "{said} is missing in\n{report}");
    }
    assert!(import(&config, home.path(), client, &renamed).err().unwrap().to_string().contains("already has agents"));

    let db = config.open_db().unwrap();
    db.read(move |tx| {
        let a: agents::AgentId = "aaaaaaaa-aaaa-0000-0000-000000000000".parse()?;
        let agent = agents::get(tx, a)?;
        assert_eq!(agents::default_agent(tx)?, Some(a));
        assert_eq!(agent.config.workspace.path, "/old/data/workspaces/aaaaaaaaaaaa");
        assert_eq!((agent.config.roles.len(), agent.config.rules.deny.len()), (1, 6));
        assert!(agents::all(tx)?[1].archived);
        assert_eq!(agent.config.model, None, "its provider is gone: uses the default");
        let models = rows(tx, "SELECT model FROM session ORDER BY id", |r| r.get::<_, Option<String>>(0))?;
        assert_eq!(models, [None, Some("strata:claude-x".into())]);
        assert_eq!(library::content(tx, &Spot::Private(a))?.unwrap(), "我的".as_bytes());
        assert_eq!(library::skill_files(tx, "s")?.len(), 2);
        assert_eq!(crate::vault::list(tx)?.len(), 2);

        let (one, two): (SessionId, SessionId) =
            ("00000000-0000-0001-0000-000000000000".parse()?, "00000000-0000-0002-0000-000000000000".parse()?);
        let entries = sessions::activity::entries(tx, one)?;
        let kinds: Vec<_> = entries.iter().map(|e| (e.id, e.at)).collect();
        // 压缩点挪到了它留着的那条回复之前；最后是排着队的消息和一句说明
        assert_eq!(kinds[..4], [(1, 10), (2, 30), (3, 20), (4, 40)]);
        let Body::Mail(mail) = &entries[0].body else { panic!() };
        assert_eq!((&mail.source, mail.attachments.len()), (&Source::User, 1));
        assert!(matches!(&entries[1].body, Body::Summary { text, .. } if text.contains("做了一半") && text.contains("- 开始")));
        let Body::Reply(reply) = &entries[2].body else { panic!() };
        assert_eq!(reply.model.to_string(), "claude:claude-x", "history keeps the old name");
        assert!(matches!(&reply.turn.parts[..], [Part::Opaque { .. }, Part::ToolCall(call)] if call.name == "mcp_x"));
        let failed: Vec<_> = entries[3].calls.iter().map(|c| matches!(c, Progress::Done { output } if output.ending == Ending::Interrupted)).collect();
        assert_eq!(failed, [true, true], "one was running, one never began");
        assert!(matches!(&entries[4].body, Body::Mail(mail) if mail.text == "还在吗"));
        assert!(matches!(&entries[5].body, Body::Notice { .. }));
        assert_eq!(sessions::state(tx, one)?, Some(sessions::State::Idle));
        let parent: String = tx.query_row("SELECT parent FROM session WHERE thread = '查一下'", [], |r| r.get(0))?;
        assert_eq!((parent, sessions::state(tx, two)?), (one.to_string(), Some(sessions::State::Idle)));

        let whats = rows(tx, "SELECT what FROM activity ORDER BY id", |r| r.get::<_, String>(0))?;
        assert_eq!(whats.len(), 5);
        assert!(whats[1].contains(r#""text":"""#) && whats[1].contains("a.txt") && whats[2].contains("a.txt"));
        assert!(whats[3].contains("session_failed") && whats[3].contains("aaaaaaaa"));
        let owner: Option<String> = tx.query_row("SELECT owner FROM issue WHERE id = 8", [], |r| r.get(0))?;
        assert_eq!(owner, None, "a deleted agent owns nothing");
        let last: i64 = tx.query_row("SELECT seq FROM sqlite_sequence WHERE name = 'issue'", [], |r| r.get(0))?;
        assert_eq!(last, 20, "a number is never used again");
        let targets = rows(tx, "SELECT target FROM notice ORDER BY id", |r| r.get::<_, String>(0))?;
        assert_eq!(targets, [r#"{"kind":"issue","id":7}"#, r#"{"kind":"inbox"}"#]);
        let phases = rows(tx, "SELECT phase ->> '$.kind' FROM trigger_def ORDER BY id", |r| r.get::<_, String>(0))?;
        assert_eq!(phases, ["off", "finished"]);
        Ok(())
    })
    .await
    .unwrap();

    // 假的密文解不开；别的都对
    db.write(|tx| Ok(tx.execute("DELETE FROM secret WHERE lock = 'server'", [])?)).await.unwrap();
    drop(db);
    let found = check(&path).await.unwrap();
    assert!(found.contains("2 sessions load"), "{found}");
}
