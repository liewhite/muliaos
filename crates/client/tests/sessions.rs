//! 会话从头到尾：假的模型、真的服务端、真的客户端进程。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use std::fs;
use std::path::PathBuf;

use common::model::{Answer, FakeModel};
use common::{Client, Server, until};
use muliao_server::sessions::{Body, Mail, Progress, SessionError, SessionId, Snapshot, Source, State};
use serde_json::{Value, json};

struct World {
    dir: tempfile::TempDir,
    model: FakeModel,
    server: Server,
    agent: String,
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
        let agent = format!("{id}|{}", dir.path().join("work").display());
        Self { dir, model, server, agent, _client: client }
    }

    fn restart_server(self) -> Self {
        let address = self.server.kill();
        let server = Server::with_models(&self.dir.path().join("data"), Some(address), self.model.address);
        Self { server, ..self }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("work").join(name)
    }

    fn open(&self, text: &str) -> SessionId {
        let id = self.server.block(self.server.sessions.create(&self.agent, None)).unwrap();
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
