//! 会话从头到尾：假的模型、真的服务端、真的客户端进程。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use std::fs;
use std::path::PathBuf;

use common::model::{Answer, FakeModel};
use common::{Client, Server, until};
use muliao_server::agents::AgentId;
use muliao_server::execution::{ClientId, RevealError, SecretSource};
use muliao_server::sessions::{Body, Mail, Progress, SessionError, SessionId, Snapshot, Source, State};
use muliao_server::vault::{Purpose, Secret, Usage};
use serde_json::{Value, json};

struct World {
    dir: tempfile::TempDir,
    model: FakeModel,
    server: Server,
    client: ClientId,
    agent: AgentId,
    _client: Client,
}

impl World {
    fn new(script: impl Fn(usize, &Value) -> Answer + Send + Sync + 'static) -> Self {
        let (dir, model) = (tempfile::tempdir().unwrap(), FakeModel::start(script));
        let data = dir.path().join("data");
        let server = Server::with_models(&data, None, model.address);
        let (id, token) = server.add_client(&data);
        let client = Client::start(&dir.path().join("state"), server.address, &token);
        fs::create_dir(dir.path().join("work")).unwrap();
        // 固定说明里写着是什么机器
        until("the client connects", || server.knows(id));
        let work = dir.path().join("work");
        let agent = server.add_agent(id, json!({ "name": "工人", "description": "测试", "workspace": work }));
        Self { dir, model, server, client: id, agent, _client: client }
    }

    fn restart_server(self) -> Self {
        let address = self.server.kill();
        let server = Server::with_models(&self.dir.path().join("data"), Some(address), self.model.address);
        Self { server, ..self }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("work").join(name)
    }

    /// 和同事共用工作目录的另一个 agent。
    fn add(&self, name: &str, mut more: Value) -> AgentId {
        more["name"] = name.into();
        more["description"] = format!("{name}的活").into();
        more["workspace"] = self.dir.path().join("work").to_str().unwrap().into();
        self.server.add_agent(self.client, more)
    }

    fn open(&self, text: &str) -> SessionId {
        self.open_with(self.agent, text)
    }

    fn open_with(&self, agent: AgentId, text: &str) -> SessionId {
        let id = self.server.block(self.server.sessions.create(agent, None)).unwrap();
        self.send(id, text);
        id
    }

    fn send(&self, id: SessionId, text: &str) {
        let mail = Mail { source: Source::User, text: text.into() };
        self.server.block(self.server.sessions.send(id, mail)).unwrap();
    }

    fn stop(&self, id: SessionId) {
        self.server.block(self.server.sessions.stop(id)).unwrap();
    }

    fn see(&self, id: SessionId) -> Snapshot {
        self.server.block(self.server.sessions.snapshot(id)).unwrap()
    }

    /// 等它不再运行。
    fn rest(&self, id: SessionId) -> Snapshot {
        until("the session rests", || {
            let now = self.see(id);
            now.state != State::Running && now.queued.is_empty()
        });
        self.see(id)
    }
}

/// 各个工具调用的结果。
fn outputs(snapshot: &Snapshot) -> Vec<(String, bool)> {
    let calls = snapshot.entries.iter().flat_map(|e| &e.calls);
    calls
        .map(|progress| match progress {
            Progress::Done { output } => (output.text.clone(), output.is_error),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn kinds(snapshot: &Snapshot) -> Vec<&'static str> {
    let kind = |body: &Body| match body {
        Body::Context { .. } => "context",
        Body::Mail(_) => "mail",
        Body::Reply(_) => "reply",
        Body::Summary { .. } => "summary",
        Body::Notice { .. } => "notice",
    };
    snapshot.entries.iter().map(|e| kind(&e.body)).collect()
}

fn shell(command: &str) -> (&'static str, Value) {
    ("run_shell", json!({ "command": command, "timeout": 60 }))
}

/// 去掉缓存断点，它每次都挪到最后。
fn messages(request: &Value) -> Vec<Value> {
    let mut messages = request["messages"].as_array().unwrap().clone();
    for block in messages.iter_mut().flat_map(|m| m["content"].as_array_mut().unwrap()) {
        block.as_object_mut().unwrap().remove("cache_control");
    }
    messages
}

#[test]
fn works_through_tools_until_it_is_done() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![
            ("write_file", json!({ "path": "a.txt", "content": "one\ntwo\nthree\n" })),
            ("edit_file", json!({ "edits": [{ "path": "a.txt", "old_text": "two", "new_text": "TWO" }] })),
            // 两个一起跑才跑得完
            shell("touch left; until [ -e right ]; do sleep 0.05; done; cat a.txt"),
            shell("touch right; until [ -e left ]; do sleep 0.05; done; exit 3"),
            ("read_file", json!({ "reads": [{ "path": "a.txt", "offset": 2, "limit": 1 }, { "path": "nope" }] })),
        ]),
        1 => Answer::Call(vec![
            (
                "edit_file",
                json!({ "edits": [
                { "path": "a.txt", "old_text": "one", "new_text": "1" },
                { "path": "a.txt", "old_text": "gone", "new_text": "" },
            ] }),
            ),
            ("write_file", json!({ "path": 5 })),
            ("no_such_tool", json!({})),
        ]),
        _ => Answer::Say("好了"),
    });
    let id = w.open("干活");
    let done = w.rest(id);
    assert_eq!(done.state, State::Idle);
    assert_eq!(fs::read_to_string(w.file("a.txt")).unwrap(), "one\nTWO\nthree\n", "a failed edit changes nothing");

    let out = outputs(&done);
    assert!(out[..5].iter().all(|(_, is_error)| !is_error) && out[5..].iter().all(|(_, e)| *e), "{out:?}");
    assert!(out[1].0.contains("     2\tTWO"));
    assert_eq!(out[2].0, "exit_code: 0\none\nTWO\nthree");
    assert_eq!(out[3].0, "exit_code: 3");
    assert!(
        out[4].0.starts_with("==> a.txt lines 2-2 of 3 <==\n     2\tTWO\n[还有 1 行；从 offset=3 继续读]"),
        "{}",
        out[4].0
    );
    assert!(out[5].0.contains("第 2 处") && out[6].0.contains("path") && out[7].0.contains("no_such_tool"));

    // 历史只往后加，思考块原样传回：前一次请求是后一次的开头
    let requests = w.model.requests();
    assert_eq!(requests.len(), 3);
    for pair in requests.windows(2) {
        assert!(pair[0]["system"] == pair[1]["system"] && pair[0]["tools"] == pair[1]["tools"]);
        assert!(messages(&pair[1]).starts_with(&messages(&pair[0])));
    }
    let last = requests[2].to_string();
    assert!(last.contains("signed_0") && last.contains("signed_1"));
    assert_eq!(messages(&requests[1]).len(), 3);
    assert_eq!(w.server.executions(), 0, "every outcome was released");
}

#[test]
fn a_restart_continues_the_same_command() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![shell("echo x >> ran; until [ -e go ]; do sleep 0.05; done; echo finished")]),
        _ => Answer::Say("好了"),
    });
    let id = w.open("跑");
    until("it runs", || w.file("ran").exists());
    let w = w.restart_server();
    fs::write(w.file("go"), "").unwrap();
    let done = w.rest(id);
    assert_eq!(outputs(&done), [("exit_code: 0\nfinished".to_string(), false)]);
    assert_eq!(fs::read_to_string(w.file("ran")).unwrap(), "x\n");
    assert_eq!(w.model.requests().len(), 2, "nothing already saved is asked again");
}

#[test]
fn a_restart_asks_an_unanswered_question_again() {
    let w = World::new(|n, _| if n == 0 { Answer::Stall("说到一") } else { Answer::Say("说完了") });
    let id = w.open("说");
    until("it is talking", || w.server.sessions.live(id).is_some() && w.model.requests().len() == 1);
    let w = w.restart_server();
    assert_eq!(kinds(&w.rest(id)), ["context", "mail", "reply"]);
    let requests = w.model.requests();
    assert_eq!(messages(&requests[0]), messages(&requests[1]));
}

#[test]
fn stopping_ends_the_command_and_keeps_what_is_known() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![
            ("write_file", json!({ "path": "a", "content": "" })),
            shell("echo half; echo $$ > pid; exec sleep 60"),
            ("write_file", json!({ "path": "never", "content": "" })),
        ]),
        _ => Answer::Say("好"),
    });
    let id = w.open("跑");
    until("it runs", || fs::read_to_string(w.file("pid")).is_ok_and(|s| !s.is_empty()));
    let half = || {
        w.see(id).entries.iter().flat_map(|e| &e.calls).any(|progress| {
            let call = serde_json::to_value(progress).unwrap()["running"]["call"].clone();
            let call = serde_json::from_value(call).ok().and_then(|id| w.server.execution.recent_output(id));
            call.is_some_and(|text| text.contains("half"))
        })
    };
    until("its output arrives", half);
    w.send(id, "排队的");
    w.stop(id);
    let stopped = w.see(id);
    assert_eq!(stopped.state, State::Idle);
    assert!(stopped.queued.is_empty());
    assert_eq!(kinds(&stopped), ["context", "mail", "reply", "mail", "notice"]);
    let out = outputs(&stopped);
    assert!(!out[0].1 && out[1].1 && out[1].0.contains("half") && out[2].0.contains("没有执行"), "{out:?}");
    let pid: i32 = fs::read_to_string(w.file("pid")).unwrap().trim().parse().unwrap();
    // SAFETY: 只查进程在不在
    until("the command is gone", || unsafe { libc::kill(pid, 0) } != 0);
    until("nothing is left", || w.server.executions() == 0);
    assert!(!w.file("never").exists());

    w.stop(id);
    assert_eq!(w.see(id).entries.len(), 5, "stopping an idle session does nothing");
    w.send(id, "接着");
    assert_eq!(w.rest(id).state, State::Idle);
    assert_eq!(w.model.requests().len(), 2);
}

#[test]
fn calls_cut_off_halfway_do_not_run() {
    let w = World::new(|n, _| match n {
        0 => Answer::Cut("write_file", json!({ "path": "never", "content": "" })),
        _ => Answer::Say("好"),
    });
    let id = w.open("写");
    let done = w.rest(id);
    assert!(matches!(&outputs(&done)[..], [(why, true)] if why.contains("没有执行")));
    assert!(!w.file("never").exists());
    assert_eq!(w.model.requests().len(), 2, "the model hears about it and goes on");
}

/// 有一条消息读不出来：停下报错，不空转，也不耽误别的会话。
#[test]
fn an_unreadable_message_does_not_spin() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.open("一");
    w.rest(id);
    let db = rusqlite::Connection::open(w.dir.path().join("data/muliao.db")).unwrap();
    let broken = "INSERT INTO mail (session_id, mail, created_at) VALUES (?1, '{}', 0)";
    db.execute(broken, [id.to_string()]).unwrap();
    let begun = || -> i64 { db.query_row("PRAGMA data_version", [], |r| r.get(0)).unwrap() };
    w.send(id, "二");
    until("it gives up", || {
        let state: String =
            db.query_row("SELECT state FROM session WHERE id = ?1", [id.to_string()], |r| r.get(0)).unwrap();
        state == "failed"
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    let before = begun();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(begun(), before, "nothing is written while it rests");
    let other = w.open("别的");
    assert_eq!(w.rest(other).state, State::Idle);
}

#[test]
fn stopping_keeps_a_half_finished_reply() {
    let w = World::new(|n, _| if n == 0 { Answer::Stall("说到一") } else { Answer::Say("好") });
    let id = w.open("说");
    until("it is talking", || format!("{:?}", w.server.sessions.live(id)).contains("说到一"));
    w.stop(id);
    assert!(w.server.sessions.live(id).is_none());
    assert_eq!(kinds(&w.see(id)), ["context", "mail", "reply", "notice"]);
    w.send(id, "接着");
    w.rest(id);
    let asked = messages(&w.model.requests()[1]);
    assert_eq!(asked[1], json!({ "role": "assistant", "content": [{ "type": "text", "text": "说到一" }] }));
}

#[test]
fn passing_trouble_is_retried_and_real_trouble_is_shown() {
    let w = World::new(|n, _| match n {
        0 => Answer::Fail(529),
        1 => Answer::Say("一"),
        2 => Answer::Fail(400),
        3 => Answer::Say("二"),
        _ => Answer::Fail(401),
    });
    let id = w.open("a");
    assert_eq!(w.rest(id).state, State::Idle);
    w.send(id, "b");
    let failed = w.rest(id);
    assert!(matches!(&failed.state, State::Failed(why) if why.contains("the model is unhappy")), "{failed:?}");
    w.server.block(w.server.sessions.retry(id)).unwrap();
    assert_eq!(w.rest(id).state, State::Idle);
    let again = w.server.block(w.server.sessions.retry(id));
    assert!(matches!(again, Err(SessionError::NotFailed)));
    w.send(id, "c");
    assert!(matches!(w.rest(id).state, State::Failed(_)));
    w.stop(id);
    assert_eq!(w.see(id).state, State::Idle);
}

#[test]
fn messages_sent_meanwhile_join_the_next_request() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![shell("touch ran; until [ -e go ]; do sleep 0.05; done")]),
        _ => Answer::Say("好"),
    });
    let id = w.open("跑");
    until("it runs", || w.file("ran").exists());
    w.send(id, "插一句");
    assert_eq!(w.see(id).queued.len(), 1);
    fs::write(w.file("go"), "").unwrap();
    w.rest(id);
    let asked = messages(&w.model.requests()[1]);
    let last = asked.last().unwrap()["content"].as_array().unwrap();
    assert!(last[0]["type"] == "tool_result" && last[1]["text"] == "插一句", "{last:?}");
}

#[test]
fn a_long_context_is_replaced_by_a_summary() {
    let w = World::new(|_, body| {
        let last = body["messages"].as_array().unwrap().last().unwrap().to_string();
        if last.contains("压缩上下文") { Answer::Say("摘要在此") } else { Answer::SayAt(20_000, "嗯") }
    });
    let id = w.open("第一句");
    w.rest(id);
    w.send(id, "第二句");
    w.rest(id);
    w.send(id, "第三句");
    let done = w.rest(id);
    assert_eq!(
        kinds(&done),
        ["context", "mail", "reply", "context", "mail", "reply", "context", "mail", "summary", "reply"]
    );
    let requests = w.model.requests();
    assert!(messages(&requests[2]).starts_with(&messages(&requests[1])), "the summary request reuses the cache");
    let after = messages(&requests[3]);
    assert_eq!(after.len(), 1);
    let text = after[0]["content"][0]["text"].as_str().unwrap();
    assert!(["摘要在此", "- 第一句\n- 第二句\n- 第三句"].iter().all(|part| text.contains(part)), "{text}");
}

// ---- 记忆、skill、权限、secret、管理 agent ----

fn read(resource: &str) -> (&'static str, Value) {
    ("resource_read", json!({ "resource": resource }))
}

fn write(resource: &str, content: &str, version: Option<&str>) -> (&'static str, Value) {
    ("resource_write", json!({ "resource": resource, "content": content, "version": version }))
}

fn tool_names(request: &Value) -> Vec<&str> {
    request["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect()
}

#[test]
fn what_is_learned_is_there_in_the_next_run() {
    let w = World::new(|n, body| match n {
        0 => Answer::Call(vec![
            write("memory/me", "用户喜欢简短", None),
            write("memory/me", "没看过就盖掉", None),
            read("memory/me"),
            (
                "resource_edit",
                json!({ "resource": "memory/me", "edits": [{ "old_text": "简短", "new_text": "直接" }] }),
            ),
            write("memory/me", &"长".repeat(4001), None),
            write("memory/global", "人人守则", None),
            write("skill/greet/run.sh", "#!/bin/sh\n", None),
            write("skill/greet", "---\ndescription: 要打招呼时\n---\n说你好", None),
            write("skill/greet", "没有开头", None),
        ]),
        1 => {
            // 带上标题里的 version 就能整个覆盖
            let seen = body.to_string();
            assert!(seen.contains("version"));
            Answer::Say("记住了")
        }
        _ => Answer::Say("好"),
    });
    let id = w.open("学");
    let out = outputs(&w.rest(id));
    let errors: Vec<bool> = out.iter().map(|(_, is_error)| *is_error).collect();
    assert_eq!(errors, [false, true, false, false, true, true, true, false, true], "{out:?}");
    assert!(out[1].0.contains("已经有内容") && out[2].0.contains("用户喜欢简短"));
    assert!(out[5].0.contains("权限") && out[6].0.contains("SKILL.md"), "{out:?}");

    w.send(id, "再来");
    w.rest(id);
    let requests = w.model.requests();
    let system = |n: usize| requests[n]["system"].to_string();
    assert_eq!(system(0), system(1), "a run keeps the instructions it began with");
    assert!(system(2).contains("用户喜欢直接") && system(2).contains("greet（你的）：要打招呼时"), "{}", system(2));
}

#[test]
fn overwriting_needs_the_version_that_was_read() {
    let version = |body: &Value| {
        let text = body.to_string();
        let at = text.rfind("version ").unwrap() + "version ".len();
        text[at..at + 12].to_string()
    };
    let w = World::new(move |n, body| match n {
        0 => Answer::Call(vec![write("memory/me", "一", None), read("memory/me")]),
        1 => Answer::Call(vec![
            write("memory/me", "二", Some(&version(body))),
            write("memory/me", "三", Some(&version(body))),
        ]),
        _ => Answer::Say("好"),
    });
    let out = outputs(&w.rest(w.open("写")));
    assert!(!out[2].1 && out[3].1 && out[3].0.contains("不是同一版"), "{out:?}");
}

#[test]
fn a_skill_script_runs_in_the_workspace_with_its_secrets() {
    let head = "---\ndescription: 部署时\napproval: [danger.sh]\n---\n";
    let script = "#!/bin/sh\ncat \"$SKILL_DIR/lib/data\"; pwd; for a in \"$@\"; do echo \"<$a>\"; done; echo \"$ONLY_SCRIPTS\" | tr a-z A-Z; echo \"$ONLY_SCRIPTS\"\n";
    let run = |script: &str, secrets: Value| {
        (
            "skill_run",
            json!({ "skill": "deploy", "script": script, "args": ["a b", "it's $HOME"], "secrets": secrets, "timeout": 30 }),
        )
    };
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![
            write("skill/deploy", "---\ndescription: 部署时\n---\n", None),
            write("skill/deploy/bin/go.sh", script, None),
            write("skill/deploy/lib/data", "数据\n", None),
            write("skill/deploy/danger.sh", "#!/bin/sh\ntouch danger\n", None),
            (
                "resource_edit",
                json!({ "resource": "skill/deploy", "edits": [{ "old_text": "---\ndescription: 部署时\n---\n", "new_text": head }] }),
            ),
            run("bin/go.sh", json!(["ONLY_SCRIPTS"])),
            run("danger.sh", json!([])),
            run("lib/data", json!([])),
            run("../x", json!([])),
            ("run_shell", json!({ "command": "env > leaked", "timeout": 9, "secrets": ["ONLY_SCRIPTS"] })),
            ("run_shell", json!({ "command": "echo $ANY", "timeout": 9, "secrets": ["ANY"] })),
            ("run_shell", json!({ "command": "true", "timeout": 9, "secrets": ["NO_RIGHT"] })),
        ]),
        _ => Answer::Say("好"),
    });
    for (name, usage) in [("ONLY_SCRIPTS", Usage::Scripts), ("ANY", Usage::Shell), ("NO_RIGHT", Usage::Shell)] {
        let value = format!("hunter-{}", name.to_lowercase());
        let secret = Secret { name: name.into(), owner: None, description: "".into(), usage, value };
        w.server.block(w.server.vault.put(secret)).unwrap();
    }
    let agent = w.add("部署", json!({ "allow": ["use:secret:ONLY_*", "use:secret:ANY"] }));
    let id = w.open_with(agent, "部署");
    let done = w.rest(id);
    let out = outputs(&done);
    let work = fs::canonicalize(w.dir.path().join("work")).unwrap();
    assert!(out[..5].iter().all(|(_, e)| !e), "{out:?}");
    let ran = &out[5].0;
    assert!(
        ran.starts_with(&format!("exit_code: 0\n数据\n{}\n<a b>\n<it's $HOME>\nHUNTER-ONLY_SCRIPTS\n", work.display())),
        "{ran}"
    );
    assert!(out[6].1 && out[6].0.contains("批准") && !w.file("danger").exists());
    assert!(out[7].1 && out[7].0.contains("shebang") && out[8].1);
    assert!(out[9].1 && out[9].0.contains("skill 脚本") && !w.file("leaked").exists());
    assert!(!out[10].1 && out[11].1 && out[11].0.contains("权限"), "{out:?}");
    assert!(!format!("{done:?}").contains("hunter-"), "values never reach the records");
    let database = fs::read(w.dir.path().join("data/muliao.db")).unwrap();
    let wal = fs::read(w.dir.path().join("data/muliao.db-wal")).unwrap_or_default();
    for bytes in [database, wal] {
        assert!(!bytes.windows(7).any(|w| w == b"hunter-"));
    }
}

/// 派发那一刻再核对一次：等客户端的时候收回了权限，就不给了。
#[test]
fn a_right_taken_back_before_dispatch_counts() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("run_shell", json!({ "command": "touch ran", "timeout": 9, "secrets": ["KEY"] }))]),
        1 => Answer::Say("好"),
        2 => Answer::Call(vec![("update_agent", json!({ "agent": "部署", "allow": [] }))]),
        _ => Answer::Say("好"),
    });
    let secret =
        Secret { name: "KEY".into(), owner: None, description: "".into(), usage: Usage::Shell, value: "v".into() };
    w.server.block(w.server.vault.put(secret)).unwrap();
    let agent = w.add("部署", json!({ "allow": ["use:secret:KEY"] }));
    let refs = w.server.block(w.server.vault.issue(agent, vec!["KEY".into()], Purpose::Command)).unwrap();
    w.rest(w.open_with(agent, "跑"));
    assert!(w.file("ran").exists());
    assert!(w.server.block(w.server.vault.reveal(refs.clone())).is_ok());
    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    w.rest(w.open_with(admin, "收回"));
    let denied = w.server.block(w.server.vault.reveal(refs));
    assert!(matches!(&denied, Err(RevealError::Denied(why)) if why.contains("KEY")), "{denied:?}");
}

#[test]
fn an_admin_manages_the_others() {
    let call = |name: &'static str, args: Value| (name, args);
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![
            write("memory/team", "团队约定", None),
            call("set_role", json!({ "name": "队员", "description": "x" })),
            call("set_role", json!({ "name": "member", "description": "队员", "allow": ["use:memory:team"] })),
            call(
                "create_agent",
                json!({ "name": "新人", "description": "打杂", "roles": ["member"], "deny": ["use:tool:run_shell"] }),
            ),
            call("create_agent", json!({ "name": "新人", "description": "重名" })),
            call("create_agent", json!({ "name": "b", "description": "b", "allow": ["use:skill:nope"] })),
            call("create_agent", json!({ "name": "b", "description": "b", "model": "nobody:m" })),
            call("create_agent", json!({ "name": "b", "description": "b", "roles": ["nope"] })),
            call("delete_role", json!({ "name": "member" })),
            call("update_agent", json!({ "agent": "新人", "name": "老人" })),
            call("delete_agent", json!({ "agent": "管家" })),
            call("list_agents", json!({})),
        ]),
        1 => Answer::Say("好"),
        // 普通的 agent 看不到，也调不了管理类工具
        2 => Answer::Call(vec![call("delete_agent", json!({ "agent": "管家" }))]),
        _ => Answer::Say("好"),
    });
    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    let out = outputs(&w.rest(w.open_with(admin, "建")));
    let errors: Vec<bool> = out.iter().map(|(_, is_error)| *is_error).collect();
    assert_eq!(errors, [false, true, false, false, true, true, true, true, true, false, true, false], "{out:?}");
    let made: Value = serde_json::from_str(&out[3].0).unwrap();
    let usable = made["usable_tools"].to_string();
    assert!(!usable.contains("run_shell") && !usable.contains("create_agent") && usable.contains("read_file"));
    assert_eq!(made["usable_resources"], json!(["memory:global", "memory:team"]));
    assert!(out[11].0.contains("老人") && !out[11].0.contains("新人"));

    let plain = w.open("试试");
    let out = outputs(&w.rest(plain));
    assert!(out[0].1 && out[0].0.contains("不能用它"));
    let requests = w.model.requests();
    assert!(tool_names(&requests[0]).contains(&"delete_agent") && !tool_names(&requests[2]).contains(&"delete_agent"));
}

#[test]
fn deleting_an_agent_waits_for_its_work_and_hands_over_what_others_use() {
    let skill = "---\ndescription: 用\n---\n";
    let delete = || Answer::Call(vec![("delete_agent", json!({ "agent": "旧人" }))]);
    let w = World::new(move |n, body| {
        let last = body["messages"].as_array().unwrap().last().unwrap().to_string();
        if last.contains("tool_result") {
            Answer::Say("好")
        } else if last.contains("写 skill") {
            Answer::Call(vec![write("skill/shared", skill, None), write("skill/own", skill, None)])
        } else if last.contains("忙") {
            Answer::Call(vec![shell("touch busy; until [ -e go ]; do sleep 0.05; done")])
        } else if last.contains("归档") {
            Answer::Call(vec![("update_agent", json!({ "agent": "旧人", "archived": true }))])
        } else if last.contains("删") {
            delete()
        } else {
            panic!("{n}: {last}")
        }
    });
    let old = w.add("旧人", json!({}));
    w.rest(w.open_with(old, "写 skill"));
    let admin = w.add("管家", json!({ "roles": ["admin"] }));

    for name in ["MINE", "SHARED"] {
        let value = "v".into();
        let secret = Secret { name: name.into(), owner: Some(old), description: "".into(), usage: Usage::Shell, value };
        w.server.block(w.server.vault.put(secret)).unwrap();
    }
    let heir = w.add("同事", json!({ "allow": ["use:skill:shared", "use:secret:SHARED"] }));

    let busy = w.open_with(old, "忙");
    until("it is busy", || w.file("busy").exists());
    let out = outputs(&w.rest(w.open_with(admin, "删")));
    assert!(out[0].1 && out[0].0.contains("没做完"), "{out:?}");
    fs::write(w.file("go"), "").unwrap();
    w.rest(busy);

    assert!(!outputs(&w.rest(w.open_with(admin, "归档")))[0].1);
    let mail = Mail { source: Source::User, text: "还在吗".into() };
    assert!(matches!(w.server.block(w.server.sessions.send(busy, mail)), Err(SessionError::Archived)));
    assert!(w.server.block(w.server.sessions.create(old, None)).is_err());

    assert!(!outputs(&w.rest(w.open_with(admin, "删")))[0].1);
    assert!(matches!(w.server.block(w.server.sessions.snapshot(busy)), Err(SessionError::NoSuchSession)));
    let db = rusqlite::Connection::open(w.dir.path().join("data/muliao.db")).unwrap();
    let left = |table: &str| -> String {
        db.query_row(&format!("SELECT group_concat(name || ':' || ifnull(owner, '')) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(
        (left("skill"), left("secret")),
        ("shared:".into(), "SHARED:".into()),
        "an admin does not count as a user"
    );
    w.rest(w.open_with(heir, "忙"));
    let requests = w.model.requests();
    let system =
        requests.iter().rev().find(|r| r["system"].to_string().contains("同事的活")).unwrap()["system"].to_string();
    assert!(system.contains("- shared：用") && !system.contains("own"), "{system}");
}

#[test]
fn a_session_can_be_stopped_before_it_ever_runs() {
    let w = World::new(|_, _| Answer::Stall("说到一"));
    for _ in 0..20 {
        let id = w.open("别做了");
        w.stop(id);
        let stopped = w.see(id);
        assert!(stopped.state == State::Idle && stopped.queued.is_empty(), "{stopped:?}");
    }
}

/// 记忆的规则在没写过之前就能给；skill 里不许有别的机器上放不下的名字。
#[test]
fn what_cannot_work_later_is_refused_now() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![
            write("memory/global", "守则", None),
            write("skill/a", "---\ndescription: x\n---\n", None),
            write("skill/a/data", "", None),
            write("skill/a/Data", "", None),
            write("skill/a/data/x", "", None),
            write("skill/b", &format!("---\ndescription: {}\n---\n", "长".repeat(2001)), None),
            ("run_shell", json!({ "command": "true", "timeout": 0 })),
        ]),
        _ => Answer::Say("好"),
    });
    let keeper = w.add("管记忆", json!({ "allow": ["write:memory:global"] }));
    let out = outputs(&w.rest(w.open_with(keeper, "写")));
    let errors: Vec<bool> = out.iter().map(|(_, is_error)| *is_error).collect();
    assert_eq!(errors, [false, false, false, true, true, true, true], "{out:?}");
    assert!(out[5].0.contains("2001") && out[6].0.contains("timeout"), "{out:?}");
}

/// 客户端没了，agent 的权限和归档还改得了。
#[test]
fn an_agent_whose_client_is_gone_can_still_be_changed() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("update_agent", json!({ "agent": "远方", "allow": [], "archived": true }))]),
        _ => Answer::Say("好"),
    });
    let (far, _) = w.server.add_client_named(&w.dir.path().join("data"), "far");
    w.server.add_agent(far, json!({ "name": "远方", "description": "x", "allow": ["use:memory:global"] }));
    w.server.block(w.server.execution.remove_client(far)).unwrap();
    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    let out = outputs(&w.rest(w.open_with(admin, "改")));
    assert!(!out[0].1, "{out:?}");
}

/// 开始时就失败的，重试要从头开始，不能当成已经在运行。
#[test]
fn retrying_a_failed_start_starts_over() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.server.block(w.server.sessions.create(w.agent, None)).unwrap();
    let db = rusqlite::Connection::open(w.dir.path().join("data/muliao.db")).unwrap();
    db.execute("INSERT INTO mail (session_id, mail, created_at) VALUES (?1, '{}', 0)", [id.to_string()]).unwrap();
    w.send(id, "做吧");
    let state = || -> String {
        db.query_row("SELECT state FROM session WHERE id = ?1", [id.to_string()], |r| r.get(0)).unwrap()
    };
    until("it fails", || state() == "failed");
    db.execute("DELETE FROM mail WHERE mail = '{}'", []).unwrap();
    w.server.block(w.server.sessions.retry(id)).unwrap();
    until("it has run", || state() == "idle");
    assert_eq!(kinds(&w.see(id)), ["context", "mail", "reply"]);
}
