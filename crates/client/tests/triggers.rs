//! 触发器从头到尾：真的时钟、真的命令、真的会话。

mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::model::Answer;
use common::until;
use common::world::World;
use jiff::Timestamp;
use muliao_server::db::After;
use muliao_server::refused;
use muliao_server::sessions::Body;
use muliao_server::triggers::{Check, FireWhen, Fired, How, New, Patch, Phase, Trigger, TriggerId, Triggers};
use rusqlite::Transaction;
use serde_json::json;

impl World {
    fn triggers<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Triggers, &Transaction) -> anyhow::Result<(T, After)> + Send + 'static,
    ) -> Result<T, String> {
        let triggers = self.server.platform.triggers.clone();
        let done = self.server.block(self.server.db.write_after(move |tx| work(&triggers, tx)));
        refused::sort(done).unwrap().map_err(|why| why.to_string())
    }

    fn arm(&self, name: &str, how: How) -> TriggerId {
        let (name, agent) = (name.to_string(), self.agent);
        let new = New { name, agent, prompt: "看看".into(), how, enabled: true };
        self.triggers(move |triggers, tx| triggers.create(tx, new)).unwrap().id
    }

    fn change(&self, id: TriggerId, patch: Patch) -> Result<Trigger, String> {
        self.triggers(move |triggers, tx| triggers.update(tx, id, patch))
    }

    fn trigger(&self, id: TriggerId) -> Trigger {
        self.triggers(move |triggers, tx| Ok((triggers.get(tx, id)?, After::default()))).unwrap()
    }

    fn run(&self, id: TriggerId) -> Result<Fired, String> {
        let triggers = &self.server.platform.triggers;
        let attempt = refused::sort(self.server.block(triggers.try_now(id))).unwrap().map_err(|why| why.to_string())?;
        self.triggers(move |triggers, tx| triggers.run(tx, attempt))
    }

    /// 各个会话收到的第一条消息，旧的在前。
    fn opened(&self) -> Vec<String> {
        let lines = self.server.block(self.server.sessions.recent(100)).unwrap();
        let mut all: Vec<_> = lines.into_iter().map(|l| self.see(l.id)).collect();
        all.sort_by_key(|s| s.entries.first().map_or(i64::MAX, |e| e.at));
        let first = |s: muliao_server::sessions::Snapshot| {
            let mail = |body: Body| if let Body::Mail(mail) = body { Some(mail.text) } else { None };
            s.entries.into_iter().find_map(|e| mail(e.body)).unwrap_or_default()
        };
        all.into_iter().map(first).collect()
    }
}

fn soon(ms: i64) -> String {
    Timestamp::from_millisecond(Timestamp::now().as_millisecond() + ms).unwrap().to_string()
}

fn check(command: &str, fire_when: FireWhen) -> Option<Check> {
    Some(Check { command: command.into(), fire_when, secrets: vec![], timeout_seconds: 20 })
}

fn yearly(check: Option<Check>) -> How {
    How::Schedule { cron: "0 0 1 1 *".into(), check }
}

fn stream(command: &str) -> How {
    How::Stream { command: command.into(), secrets: vec![], debounce_seconds: 0 }
}

#[test]
fn a_one_off_fires_once_even_across_a_restart() {
    let w = World::new(|_, _| Answer::Say("好"));
    let (now, later) = (soon(1500), soon(3000));
    let past = w.arm("马上", How::Once { at: now, check: None });
    let down = w.arm("停机时", How::Once { at: later, check: None });
    until("it fires", || w.opened().len() == 1);
    assert!(matches!(w.trigger(past).phase, Phase::Finished { missed: None, .. }));
    // 到期时服务端没在跑
    let w = w.while_down(|| std::thread::sleep(Duration::from_millis(2500)));
    until("the missed one is made up", || w.opened().len() == 2);
    assert!(matches!(w.trigger(down).phase, Phase::Finished { .. }));
    assert!(w.change(down, Patch::default()).unwrap_err().contains("已经结束"));
    assert!(w.run(down).unwrap_err().contains("已经结束"));
}

#[test]
fn a_check_decides_whether_to_fire() {
    let w = World::new(|_, _| Answer::Say("好"));
    fs::write(w.file("state"), "一\n二\n").unwrap();
    let id = w.arm("变了", yearly(check("echo 杂音 >&2; cat state", FireWhen::Changed)));
    assert!(matches!(w.trigger(id).phase, Phase::On { next: Some(_) }));
    assert!(matches!(w.run(id), Ok(Fired::Quiet(why)) if why.contains("第一次")));
    assert!(matches!(w.run(id), Ok(Fired::Quiet(_))));
    fs::write(w.file("state"), "一\n三\n").unwrap();
    let Ok(Fired::Started(session)) = w.run(id) else { panic!("it changed") };
    w.rest(session);
    let text = &w.opened()[0];
    assert!(text.starts_with("看看\n\n<event>") && text.contains("-二\n+三") && !text.contains("杂音"), "{text}");
    assert!(matches!(w.run(id), Ok(Fired::Quiet(_))));
    assert!(matches!(w.trigger(id).phase, Phase::On { next: Some(_) }), "running it by hand does not use it up");

    // 手动跑时出错只告诉这个人
    fs::remove_file(w.file("state")).unwrap();
    let Ok(Fired::Missed(why)) = w.run(id) else { panic!("it is broken") };
    assert!(why.contains("No such file"), "{why}");
    assert_eq!((w.trigger(id).fault, w.opened().len()), (None, 1));
}

#[test]
fn nothing_overlaps() {
    let w = World::new(|_, _| {
        Answer::Call(vec![("run_shell", json!({ "command": "until [ -e go ]; do sleep 0.05; done", "timeout": 60 }))])
    });
    let id = w.arm("慢", yearly(None));
    let Ok(Fired::Started(first)) = w.run(id) else { panic!("it starts") };
    assert!(w.run(id).unwrap_err().contains("还没做完"));
    // 只触发一次的等它做完
    let once = How::Once { at: soon(1500), check: None };
    w.change(id, Patch { how: Some(once), ..Patch::default() }).unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert!(matches!(w.trigger(id).phase, Phase::On { .. }));
    w.stop(first);
    until("it fires after that", || matches!(w.trigger(id).phase, Phase::Finished { missed: None, .. }));
    assert_ne!(w.trigger(id).last_session, Some(first));
}

/// 每行是一个事件；服务端和命令断了都不漏不重。
#[test]
fn a_stream_delivers_every_line_exactly_once() {
    let w = World::new(|_, _| Answer::Say("好"));
    let feed = "touch events; n=$(cat seen 2>/dev/null || echo 0)\n\
                while true; do\n\
                  total=$(wc -l < events)\n\
                  while [ $n -lt $total ]; do n=$((n+1)); sed -n \"${n}p\" events; echo $n > seen; done\n\
                  [ -e die ] && { rm die; exit 0; }\n\
                  sleep 0.05\n\
                done";
    let id = w.arm("流", stream(feed));
    let lines = |w: &World| -> Vec<String> {
        let events = w.opened().join("\n");
        events.lines().filter(|l| l.starts_with("第")).map(Into::into).collect()
    };
    let events = w.file("events");
    let say = |events: &Path, line: &str| {
        let old = fs::read_to_string(events).unwrap_or_default();
        fs::write(events, format!("{old}{line}\n")).unwrap();
    };
    until("it starts", || w.file("events").exists());
    say(&events, "第一");
    until("the first arrives", || lines(&w) == ["第一"]);
    let w = w.while_down(|| {
        say(&events, "第二");
        std::thread::sleep(Duration::from_millis(500));
    });
    until("what came meanwhile arrives", || lines(&w) == ["第一", "第二"]);
    fs::write(w.file("die"), "").unwrap();
    until("it dies", || !w.file("die").exists());
    say(&events, "第三");
    until("it is started again", || lines(&w) == ["第一", "第二", "第三"]);

    // 停用就结束命令
    w.change(id, Patch { enabled: Some(false), ..Patch::default() }).unwrap();
    until("the command is gone", || w.server.executions() == 0);
    say(&events, "第四");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(lines(&w).len(), 3);
    assert!(fs::read_to_string(w.file("seen")).unwrap().trim() == "3");
}

/// 一直起不来就叫 agent 来修，只叫一次。
#[test]
fn a_broken_stream_asks_for_repair_once() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.arm("坏的", stream("echo 出错了 >&2; exit 7"));
    until("it is at fault", || w.trigger(id).fault.is_some());
    assert!(w.trigger(id).fault.unwrap().error.contains("exit_code: 7"));
    until("someone is asked", || w.opened().first().is_some_and(|m| m.contains("请查明原因并修好")));
    w.triggers(move |triggers, tx| Ok(((), triggers.remove(tx, id)?))).unwrap();
    until("the command is gone", || w.server.executions() == 0);
    assert_eq!(w.opened().len(), 1);
}

#[test]
fn an_agent_manages_its_own() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![
            (
                "trigger_create",
                json!({ "name": "早报", "prompt": "写早报", "how": { "kind": "schedule", "cron": "0 9 * * 1-5" } }),
            ),
            (
                "trigger_create",
                json!({ "name": "早报", "prompt": "x", "how": { "kind": "stream", "command": "true" } }),
            ),
            (
                "trigger_create",
                json!({ "name": "空", "prompt": "x", "how": { "kind": "schedule", "cron": "0 0 30 2 *" } }),
            ),
            ("trigger_update", json!({ "trigger": "早报", "name": "晨报", "enabled": false })),
            ("trigger_run", json!({ "trigger": "晨报" })),
            ("trigger_list", json!({})),
            ("trigger_delete", json!({ "trigger": "晨报" })),
            ("trigger_run", json!({ "trigger": "晨报" })),
        ]),
        _ => Answer::Say("好"),
    });
    let done = format!("{:?}", w.rest(w.open("建一个")).entries);
    for said in ["T09:00", "已经有叫 早报", "永远不会到", "已经开了新会话", "停用", "已经删除「晨报」", "没有叫 晨报"]
    {
        let said = if said == "T09:00" { " 09:00" } else { said };
        assert!(done.contains(said), "{said}: {done}");
    }
    until("it ran", || w.opened().contains(&"写早报".to_string()));
}

/// 删掉 agent，它的触发器也没了。
#[test]
fn triggers_go_with_their_agent() {
    let w = World::new(|_, request| match request.to_string().contains("tool_result") {
        false => Answer::Call(vec![("delete_agent", json!({ "agent": "工人" }))]),
        true => Answer::Say("好"),
    });
    w.arm("流", stream("touch on; sleep 1000"));
    until("it runs", || w.file("on").exists());
    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    w.rest(w.open_with(admin, "删掉它"));
    let left = w.triggers(|triggers, tx| Ok((triggers.all(tx)?.len(), After::default())));
    assert_eq!(left, Ok(0));
    until("the command is gone", || w.server.executions() == 0);
}

/// 它在客户端上的文件：输出、标准错误。
fn files(w: &World) -> Vec<(String, String)> {
    let Ok(all) = fs::read_dir(w.dir.path().join("state.home/.cache/muliao/triggers")) else { return vec![] };
    let read = |path: std::path::PathBuf| (path.to_string_lossy().into_owned(), fs::read_to_string(path).unwrap());
    all.map(|f| read(f.unwrap().path())).collect()
}

/// 最后没有换行的也是一行，不和下一次运行的连在一起；等着它写完一行时不空转。
#[test]
fn an_unfinished_line_is_neither_glued_nor_spun_on() {
    let w = World::new(|_, _| Answer::Say("好"));
    let command = "if [ -e ran ]; then printf partial; touch on; sleep 1000; else touch ran; printf 'evt'; fi";
    w.arm("流", stream(command));
    until("the first run is delivered", || w.opened().iter().any(|m| m.contains("<event>\nevt\n</event>")));
    until("it runs again", || w.file("on").exists());
    std::thread::sleep(Duration::from_secs(2));
    let before = *w.server.db.commits().borrow();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(*w.server.db.commits().borrow(), before, "a quiet stream leaves the database alone");
}

/// 一时读不到输出，不当作读完了。
#[test]
fn unreadable_output_is_not_skipped() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new(|_, _| Answer::Say("好"));
    let command =
        "[ -e ran ] && exec sleep 1000; touch ran; echo 第一; until [ -e go ]; do sleep 0.05; done; echo 第二";
    let id = w.arm("流", stream(command));
    until("the first arrives", || w.opened().len() == 1);
    let log = files(&w).into_iter().find(|(path, _)| !path.contains("stderr")).unwrap().0;
    fs::set_permissions(&log, fs::Permissions::from_mode(0o0)).unwrap();
    fs::write(w.file("go"), "").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
    until("the rest arrives", || w.opened().iter().any(|m| m.contains("第二")));

    // 删掉以后，客户端上什么都不留
    w.triggers(move |triggers, tx| Ok(((), triggers.remove(tx, id)?))).unwrap();
    until("its files are gone", || files(&w).is_empty());
}

/// 换了工作目录，常驻命令跟着换过去：原来的结束，在新地方重新起，接着收事件。
#[test]
fn a_stream_follows_its_agent_to_another_directory() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.arm("流", stream("echo 第一; pwd > on; until [ -e go ]; do sleep 0.05; done; echo 第二; sleep 1000"));
    until("the first arrives", || w.opened().len() == 1);
    until("everything is done", || {
        let session = w.trigger(id).last_session;
        session.is_some_and(|s| w.see(s).state == muliao_server::sessions::State::Idle)
    });
    let old = files(&w);

    let (roster, agent) = (w.server.platform.roster.clone(), w.agent);
    let elsewhere = w.dir.path().join("elsewhere");
    let patch =
        muliao_server::roster::Patch { workspace: Some(elsewhere.to_str().unwrap().into()), ..Default::default() };
    let patch = w.server.block(roster.vet(patch)).unwrap();
    let moved = w.server.db.write_after(move |tx| roster.update(tx, agent, patch));
    w.server.block(moved).unwrap();

    until("it runs in the new place", || elsewhere.join("on").exists());
    fs::write(elsewhere.join("go"), "").unwrap();
    until("its events arrive", || w.opened().iter().any(|m| m.contains("第二")));
    until("only the new command is left", || w.server.executions() == 1);
    assert!(files(&w).iter().all(|(path, _)| path.contains("stderr") || !old.iter().any(|(p, _)| p == path)));
}

#[test]
fn a_removed_client_is_a_fault() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.arm("流", stream("touch on; sleep 1000"));
    until("it runs", || w.file("on").exists());
    w.server.block(w.server.execution.remove_client(w.client)).unwrap();
    until("it is at fault", || w.trigger(id).fault.is_some_and(|f| f.error.contains("已经移除")));
    assert_eq!(w.server.executions(), 0);
}

#[test]
fn secrets_stay_out_of_every_file() {
    use muliao_server::vault::{Secret, Usage};
    let w = World::new(|_, _| Answer::Say("好"));
    let value = "hunter2hunter2";
    let (description, usage) = (String::new(), Usage::Shell);
    let secret =
        Secret { name: "KEY".into(), owner: None, description, usage, value: muliao_server::vault::Value::text(value) };
    w.server.block(w.server.vault.put(secret)).unwrap();
    let agent = w.add("甲", json!({ "allow": ["use:secret:KEY"] }));
    let command = "echo out $KEY; echo err $KEY >&2; touch on; sleep 1000".into();
    let how = How::Stream { command, secrets: vec!["KEY".into()], debounce_seconds: 0 };
    let new = New { name: "流".into(), agent, prompt: "x".into(), how, enabled: true };
    w.triggers(move |triggers, tx| triggers.create(tx, new)).unwrap();
    until("both are written", || files(&w).iter().filter(|(_, text)| text.contains("[secret:KEY]")).count() == 2);
    assert!(files(&w).iter().all(|(_, text)| !text.contains(value)));
}

/// 同一个变化只触发一次；没触发成的，下次还算变了。
#[test]
fn a_change_fires_exactly_once() {
    let w = World::new(|_, _| Answer::Say("好"));
    fs::write(w.file("state"), "一\n").unwrap();
    let id = w.arm("变了", yearly(check("cat state", FireWhen::Changed)));
    assert!(matches!(w.run(id), Ok(Fired::Quiet(_))));
    fs::write(w.file("state"), "二\n").unwrap();
    let look = || w.server.block(w.server.platform.triggers.try_now(id)).unwrap();
    let (one, other) = (look(), look());
    let Ok(Fired::Started(session)) = w.triggers(move |triggers, tx| triggers.run(tx, one)) else { panic!() };
    w.rest(session);
    let second = w.triggers(move |triggers, tx| triggers.run(tx, other));
    assert!(matches!(&second, Ok(Fired::Missed(why)) if why.contains("已经检查或触发过")), "{second:?}");

    fs::write(w.file("state"), "三\n").unwrap();
    let ready = look();
    let (agent, db) = (w.agent, &w.server.db);
    let archive =
        |yes| w.server.block(db.write(move |tx| muliao_server::agents::set_archived(tx, agent, yes))).unwrap();
    archive(true);
    assert!(matches!(w.triggers(move |triggers, tx| triggers.run(tx, ready)), Ok(Fired::Missed(_))));
    assert!(w.run(id).unwrap_err().contains("归档"));
    archive(false);
    assert!(matches!(w.run(id), Ok(Fired::Started(_))));
}

/// 一次输出很多，不用等到下次去看才读完。
#[test]
fn a_backlog_is_read_at_once() {
    let w = World::new(|_, _| Answer::Say("好"));
    w.arm("流", stream("seq -f 'line %05g 0123456789012345678901234567890123456789' 1 4000; sleep 1000"));
    until("the last line arrives", || w.opened().iter().any(|m| m.contains("line 04000 ")));
    let all: usize = w.opened().iter().map(|m| m.matches("line 0").count()).sum();
    assert_eq!(all, 4000, "each exactly once");
}
