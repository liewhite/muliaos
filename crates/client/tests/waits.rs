//! 会话等着别的事：后台命令、用户、别的 agent、时间；以及附件和图片。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use std::fs;

use common::model::Answer;
use common::until;
use common::world::World;
use muliao_server::refused::Refused;
use muliao_server::sessions::{self, Body, Mail, Progress, SessionError, SessionId, Snapshot, State};
use muliao_server::tools::{CardReply, Ending, Output};
use serde_json::{Value, json};

fn outputs(snapshot: &Snapshot) -> Vec<Output> {
    let calls = snapshot.entries.iter().flat_map(|e| &e.calls);
    let output = |progress: &Progress| match progress {
        Progress::Done { output } => output.clone(),
        other => panic!("{other:?}"),
    };
    calls.map(output).collect()
}

/// 收到的消息，连同来源。
fn mails(snapshot: &Snapshot) -> Vec<String> {
    let mail = |body: &Body| match body {
        Body::Mail(mail) => Some(format!("{:?} {}", mail.source, mail.text)),
        _ => None,
    };
    snapshot.entries.iter().filter_map(|e| mail(&e.body)).collect()
}

/// 这个请求是哪个会话的：看它的第一条消息里有没有这段字。
fn about(request: &Value, text: &str) -> bool {
    request["messages"][0].to_string().contains(text)
}

/// 它已经说过几次话。
fn turns(request: &Value) -> usize {
    request["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "assistant").count()
}

#[test]
fn a_skill_script_can_run_in_the_background() {
    let script = "#!/bin/sh\n\"$SKILL_DIR/helper.sh\" \"$1\"; until [ -e go ]; do sleep 0.05; done; echo done\n";
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![
            ("resource_write", json!({ "resource": "skill/tool", "content": "---\ndescription: 时\n---\n" })),
            ("resource_write", json!({ "resource": "skill/tool/run.sh", "content": script })),
            (
                "resource_write",
                json!({ "resource": "skill/tool/helper.sh", "content": "#!/bin/sh\necho \"helper $1\"\n" }),
            ),
            ("skill_run", json!({ "skill": "tool", "script": "run.sh" })),
            ("skill_run", json!({ "skill": "tool", "script": "run.sh", "background": true, "timeout": 5 })),
            ("skill_run", json!({ "skill": "tool", "script": "run.sh", "args": ["a b"], "background": true })),
        ]),
        _ => Answer::Say("好"),
    });
    let id = w.open("跑");
    until("it is running", || w.model.requests().len() == 2);
    fs::write(w.file("go"), "").unwrap();
    let done = w.rest(id);
    let out = outputs(&done);
    assert!(out[3].ending.is_error() && out[3].text.contains("timeout"), "{out:?}");
    assert!(out[4].ending.is_error() && out[4].text.contains("后台"), "{out:?}");
    assert!(!out[5].ending.is_error(), "{out:?}");
    let report = mails(&done).into_iter().find(|m| m.contains("exit_code")).expect("it reports back");
    assert!(report.contains("exit_code: 0") && report.contains("helper a b") && report.contains("done"), "{report}");
    assert!(report.contains("skill tool 的 run.sh"), "{report}");
}

#[test]
fn a_background_command_reports_back_across_a_restart() {
    let command = "echo begun; until [ -e go ]; do sleep 0.05; done; echo oops >&2; exit 4";
    let w = World::new(move |n, _| match n {
        0 => Answer::Call(vec![("run_shell", json!({ "command": command, "background": true }))]),
        1 => Answer::Call(vec![("job_status", json!({ "job_id": 1 })), ("job_status", json!({ "job_id": 9 }))]),
        2 => Answer::Say("等它"),
        _ => Answer::Say("知道了"),
    });
    let id = w.open("跑起来");
    let waiting = w.waits(id);
    until("it has said so", || w.model.requests().len() == 3);
    assert_eq!(waiting.waits.len(), 1);
    let w = w.restart_server();
    assert_eq!(w.see(id).state, State::Waiting, "still waiting after a restart");
    fs::write(w.file("go"), "").unwrap();
    let done = w.rest(id);
    assert_eq!(done.state, State::Idle);
    let out = outputs(&done);
    assert!(out[1].text.contains("还在跑") && out[2].ending.is_error(), "{out:?}");
    let report = &mails(&done)[1];
    assert!(report.contains("exit_code: 4") && report.contains("begun") && report.contains("oops"), "{report}");
    let log = report.split("~/").nth(1).unwrap().split(['\n', '"']).next().unwrap();
    assert_eq!(fs::read_to_string(w.dir.path().join("state.home").join(log)).unwrap(), "begun\noops\n");
    assert!(done.waits.is_empty() && w.server.executions() == 0);
}

#[test]
fn stopping_ends_what_it_waits_for() {
    let w = World::new(|_, request| match (about(request, "分工"), turns(request)) {
        (true, 0) => Answer::Call(vec![
            ("run_shell", json!({ "command": "echo $$ > pid; sleep 600", "background": true })),
            ("delegate_task", json!({ "agent": "工人", "task": "慢活", "thread": "a", "report_back": true })),
            ("wake_me", json!({ "after_seconds": 3600, "note": "看看" })),
        ]),
        (true, _) => Answer::Say("等"),
        (false, _) => Answer::Stall("做着"),
    });
    let id = w.open("分工");
    until("everything is under way", || w.see(id).waits.len() == 3 && w.file("pid").exists());
    let thread = w.see(id).threads[0].session;
    until("the thread runs", || w.server.sessions.live(thread).is_some());
    w.stop(id);
    let stopped = w.see(id);
    assert!(stopped.state == State::Idle && stopped.waits.is_empty(), "{stopped:?}");
    until("the thread stops too", || w.see(thread).state == State::Idle);
    let pid = fs::read_to_string(w.file("pid")).unwrap().trim().parse().unwrap();
    // SAFETY: 信号 0 只看进程在不在
    until("the command is killed", || unsafe { libc::kill(pid, 0) } != 0);
    assert_eq!(mails(&w.see(id)).len(), 1, "nothing is reported to whoever gave up on it");
}

fn choose(reply: &[&str]) -> CardReply {
    CardReply::Chosen { answers: vec![reply.iter().map(|s| s.to_string()).collect()] }
}

#[test]
fn asks_the_user_and_goes_on_with_the_answer() {
    let question = json!({ "questions": [{ "question": "哪天？", "header": "日期",
        "options": [{ "label": "今天" }, { "label": "明天" }] }] });
    let w = World::new(move |n, _| match n {
        0 | 2 => Answer::Call(vec![("ask_user", question.clone())]),
        _ => Answer::Say("好"),
    });
    let id = w.open("约个时间");
    w.waits(id);
    let w = w.restart_server();
    let card = || w.server.block(w.server.db.read(sessions::cards)).unwrap().pop().map(|(asked, _)| asked);
    let asked = card().expect("the card is still there");
    let answer = |reply| w.server.block(w.server.sessions.answer(id, asked.entry, asked.position, reply));
    for bad in [choose(&[" "]), CardReply::Approved { always: false }] {
        let Err(SessionError::Internal(why)) = answer(bad) else { panic!("a bad answer is refused") };
        assert!(why.is::<Refused>());
    }
    answer(choose(&["明天", "下午"])).unwrap();
    let done = w.rest(id);
    assert!(outputs(&done)[0].text.contains("哪天？\n  答：明天；下午"), "{done:?}");
    assert!(answer(choose(&["今天"])).is_err(), "only once");

    // 不理那张卡，直接说话
    w.send(id, "再问一次");
    w.waits(id);
    w.send(id, "算了，你定");
    let done = w.rest(id);
    assert!(outputs(&done)[1].text.contains("直接发来了消息"));
    assert!(card().is_none() && w.model.requests().last().unwrap().to_string().contains("算了，你定"));
}

#[test]
fn hands_work_to_other_agents() {
    let w = World::new(|_, request| {
        let ask = |agent, text, thread| ("ask_agent", json!({ "agent": agent, "message": text, "thread": thread }));
        let hand = |text, back| {
            ("delegate_task", json!({ "agent": "帮手", "task": text, "thread": text, "report_back": back }))
        };
        match (about(request, "总管的活"), turns(request)) {
            (true, 0) => Answer::Call(vec![ask("帮手", "算一算", "算"), ask("工人", "自己想想", "想")]),
            (true, 1) => Answer::Call(vec![ask("帮手", "再算", "算"), ask("没这人", "x", "x")]),
            (true, 2) => Answer::Call(vec![hand("交回", true), hand("失败", true), hand("不交回", false)]),
            (true, 3) => Answer::Say("等结果"),
            (true, _) => Answer::Say("都齐了"),
            (false, _) if about(request, "失败") => Answer::Fail(400),
            (false, _) if about(request, "自己想想") => Answer::Call(vec![(
                "ask_user",
                json!({ "questions": [{ "question": "?", "header": "h",
                    "options": [{ "label": "a" }, { "label": "b" }] }] }),
            )]),
            (false, 0) => Answer::Say("第一次"),
            (false, _) => Answer::Say("第二次"),
        }
    });
    let helper = w.add("帮手", json!({}));
    let id = w.open("总管的活");
    // 委派来的没有用户在等，问不了用户：模型会一直问下去，停掉它
    let thinking = || w.see(id).threads.iter().find(|t| t.name == "想").map(|t| t.session);
    until("the other thread is refused", || {
        thinking().is_some_and(|t| {
            w.see(t)
                .entries
                .iter()
                .flat_map(|e| &e.calls)
                .any(|p| matches!(p, Progress::Done { output } if output.ending.is_error() && output.text.contains("没在等")))
        })
    });
    w.stop(thinking().unwrap());
    until("everything came back", || {
        let now = w.see(id);
        now.state == State::Idle && mails(&now).len() == 3
    });
    let done = w.see(id);
    let out = outputs(&done);
    assert_eq!((out[0].text.as_str(), out[2].text.as_str()), ("第一次", "第二次"), "the same thread goes on");
    assert!(out[1].ending == Ending::Interrupted && out[1].text.contains("停止"), "{out:?}");
    assert!(out[3].ending.is_error() && out[3].text.contains("没这人"), "{out:?}");
    let back = mails(&done)[1..].join("\n");
    assert!(back.contains("「交回」做完了，回答：\n第一次") && back.contains("「失败」没有做完"), "{back}");
    assert_eq!(done.threads.len(), 5);
    assert!(done.threads.iter().filter(|t| t.agent == "帮手").all(|t| w.see(t.session).agent == helper));

    // 列表里只有发起的那个；删掉它，开出的也一起删
    let recent = || w.server.block(w.server.sessions.recent(10)).unwrap();
    assert_eq!(recent().len(), 1);
    w.server.block(w.server.sessions.delete(id)).unwrap();
    assert!(recent().is_empty());
    let gone = |id: SessionId| !w.server.block(w.server.sessions.exists(id)).unwrap();
    assert!(gone(id) && done.threads.iter().all(|t| gone(t.session)));
}

#[test]
fn wakes_up_and_checks_on_time() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("wake_me", json!({ "after_seconds": 1, "note": "该看了" }))]),
        1 => Answer::Say("等"),
        2 => Answer::Call(vec![
            ("wake_me", json!({ "after_seconds": 500, "note": "x" })),
            ("wake_me", json!({ "cancel": true })),
            ("wake_me", json!({ "cancel": true, "after_seconds": 1 })),
        ]),
        _ => Answer::Say("好"),
    });
    let id = w.open("一会儿叫我");
    w.waits(id);
    let w = w.restart_server();
    until("it wakes up", || mails(&w.see(id)).len() == 2);
    let done = w.rest(id);
    assert!(mails(&done)[1].contains("该看了") && done.waits.is_empty());
    assert!(outputs(&done)[3].ending.is_error());
}

fn png(seed: u8) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let picture = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(40, 30, image::Rgb([seed, 0, 0])));
    picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[test]
fn files_go_both_ways_and_pictures_are_seen() {
    let w = World::new(|n, request| match n {
        0 => {
            let said = request.to_string();
            let hash = |name: &str| {
                let after = said.split(&format!("附件「{name}」")).nth(1).unwrap().split("编号 ").nth(1).unwrap();
                after[..64].to_string()
            };
            Answer::Call(vec![
                ("save_attachment", json!({ "file": hash("big.bin"), "path": "in/it's big.bin" })),
                ("save_attachment", json!({ "file": hash("a.png"), "path": "in/a.png" })),
                ("save_attachment", json!({ "file": "../../etc", "path": "x" })),
                ("run_shell", json!({ "command": "ls in | wc -l; echo plain > note.txt", "timeout": 9 })),
                ("read_file", json!({ "reads": [{ "path": "in/a.png" }, { "path": "note.txt" }] })),
                ("share_file", json!({ "paths": ["in/it's big.bin", "note.txt"] })),
                ("share_file", json!({ "paths": ["none"] })),
            ])
        }
        _ => Answer::Say("好"),
    });
    let big: Vec<u8> = (0..9_000_000u32).map(|n| (n % 251) as u8).collect();
    let files = w.server.platform.files.clone();
    let put = |name: &str, content: Vec<u8>| w.server.block(files.put_bytes(name, content)).unwrap();
    let attachments = vec![put("a.png", png(1)), put("big.bin", big.clone())];
    let mail = Mail { attachments, ..Mail::user("看看") };
    let id = w.server.block(w.server.sessions.create(w.agent, None, mail)).unwrap();
    let out = outputs(&w.rest(id));
    let errors: Vec<bool> = out.iter().map(|o| o.ending.is_error()).collect();
    assert_eq!(errors, [false, false, true, false, false, false, true], "{out:?}");
    assert!(fs::read(w.file("in/it's big.bin")).unwrap() == big && out[3].text.contains('2'), "{out:?}");
    assert!(out[4].pictures.len() == 1 && out[4].text.contains("plain"));
    assert_eq!(out[5].shared.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["it's big.bin", "note.txt"]);
    assert_eq!(out[5].shared[0].size, 9_000_000);

    let requests = w.model.requests();
    let first = requests[0]["messages"][0]["content"].as_array().unwrap();
    assert!(first.iter().any(|b| b["type"] == "image" && b["source"]["media_type"] == "image/png"));
    let results = requests[1]["messages"][2]["content"].as_array().unwrap();
    assert_eq!(results[4]["content"][1]["type"], "image");
}

#[test]
fn compacts_when_asked() {
    let w = World::new(|n, _| match n {
        1 => Answer::Say("摘要在此"),
        3 => Answer::Fail(400),
        _ => Answer::Say("好"),
    });
    let id = w.open("开始");
    w.rest(id);
    let compact = || w.server.block(w.server.sessions.compact(id));
    compact().unwrap();
    until("it is compacted", || w.see(id).entries.iter().any(|e| matches!(e.body, Body::Summary { .. })));
    w.rest(id);
    assert!(compact().is_err(), "nothing new to compact");
    w.send(id, "接着");
    w.rest(id);
    compact().unwrap();
    until("it gives up", || w.model.requests().len() == 4);
    let done = w.rest(id);
    assert_eq!(done.state, State::Idle, "a failed compaction does not fail the session");
    assert!(matches!(&done.entries.last().unwrap().body, Body::Notice { text } if text.contains("压缩没有做成")));
}

/// 起了后台命令，接着模型就坏了。
fn failed_with_a_job() -> (World, SessionId, i32) {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("run_shell", json!({ "command": "echo $$ > pid; sleep 600", "background": true }))]),
        1 => Answer::Fail(400),
        _ => Answer::Say("好"),
    });
    let id = w.open("跑起来");
    until("it fails", || matches!(w.see(id).state, State::Failed(_)) && w.file("pid").exists());
    until("the pid is written", || fs::read_to_string(w.file("pid")).unwrap().ends_with('\n'));
    let pid = fs::read_to_string(w.file("pid")).unwrap().trim().parse().unwrap();
    (w, id, pid)
}

#[test]
fn a_failed_session_still_holds_its_background_command() {
    let (w, id, pid) = failed_with_a_job();
    assert!(matches!(w.server.block(w.server.sessions.delete(id)), Err(SessionError::Busy)));
    w.stop(id);
    // SAFETY: 信号 0 只看进程在不在
    until("the command is killed", || unsafe { libc::kill(pid, 0) } != 0);
    w.server.block(w.server.sessions.delete(id)).unwrap();
    until("nothing is left behind", || w.server.executions() == 0);
}

#[test]
fn a_thread_that_is_compacted_as_it_finishes_still_reports() {
    let w = World::new(|_, request| match (about(request, "总管的活"), turns(request)) {
        (true, 0) => Answer::Call(vec![("ask_agent", json!({ "agent": "工人", "message": "慢慢来", "thread": "慢" }))]),
        (true, _) => Answer::Say("收到"),
        (false, 0) => Answer::Call(vec![(
            "run_shell",
            json!({ "command": "until [ -e go ]; do sleep 0.05; done", "timeout": 60 }),
        )]),
        // 压缩这一次总是失败
        (false, _) if request.to_string().contains("平台请求：压缩上下文") => Answer::Fail(400),
        (false, _) => Answer::Say("做完了"),
    });
    let id = w.open("总管的活");
    until("the thread is at work", || w.see(id).threads.first().is_some_and(|t| w.see(t.session).entries.len() >= 3));
    let thread = w.see(id).threads[0].session;
    w.server.block(w.server.sessions.compact(thread)).unwrap();
    fs::write(w.file("go"), "").unwrap();
    let done = w.rest(id);
    assert_eq!((outputs(&done)[0].text.as_str(), done.state), ("做完了", State::Idle));
    let thread = w.rest(thread);
    let noted =
        thread.entries.iter().any(|e| matches!(&e.body, Body::Notice { text } if text.contains("压缩没有做成")));
    assert!(noted && thread.state == State::Idle, "a failed compaction does not fail the session");
}

#[test]
fn stopping_reaches_threads_nobody_waits_for() {
    let w = World::new(|_, request| match (about(request, "分工"), turns(request)) {
        (true, 0) => Answer::Call(vec![
            ("delegate_task", json!({ "agent": "工人", "task": "慢活", "thread": "a" })),
            ("ask_agent", json!({ "agent": "工人", "message": "一问", "thread": "b" })),
            ("ask_agent", json!({ "agent": "工人", "message": "二问", "thread": "b" })),
        ]),
        (true, _) => Answer::Say("等"),
        (false, _) => Answer::Stall("做着"),
    });
    let id = w.open("分工");
    until("both threads run", || {
        let threads = w.see(id).threads;
        threads.len() == 2 && threads.iter().all(|t| w.server.sessions.live(t.session).is_some())
    });
    let refused = |e: &sessions::Entry| {
        e.calls.iter().any(|c| matches!(c, Progress::Done { output } if output.text.contains("还没回来")))
    };
    assert!(w.see(id).entries.iter().any(refused), "one question at a time in a thread");
    w.stop(id);
    until("both stop", || w.see(id).threads.iter().all(|t| t.state == State::Idle));
    w.server.block(w.server.sessions.delete(id)).unwrap();
}
