//! 看板从头到尾：issue 投给谁、什么时候投，在真的会话里做。
#![allow(clippy::wildcard_enum_match_arm)] // 测试里意料之外的一律失败

mod common;

use common::model::Answer;
use common::page::Page;
use common::until;
use common::world::World;
use muliao_server::agents::AgentId;
use muliao_server::board::{
    Activity, Actor, Assignee, Board, Detail, Draft, Halt, Handling, IssueId, Patch, Priority, Status,
};
use muliao_server::db::After;
use muliao_server::refused;
use muliao_server::sessions::{Body, SessionId, State};
use rusqlite::Transaction;
use serde_json::{Value, json};

impl World {
    fn board<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Board, &Transaction) -> anyhow::Result<(T, After)> + Send + 'static,
    ) -> Result<T, String> {
        let board = self.server.platform.board.clone();
        let done = self.server.block(self.server.db.write_after(move |tx| work(&board, tx)));
        refused::sort(done).unwrap().map_err(|why| why.to_string())
    }

    fn issue(&self, id: IssueId) -> Detail {
        self.board(move |board, tx| Ok((board.detail(tx, id)?, After::default()))).unwrap()
    }

    fn file_issue(&self, draft: Draft) -> IssueId {
        let create = move |board: &Board, tx: &Transaction| {
            let (outcomes, after) = board.create(tx, &Actor::User, vec![draft])?;
            Ok((outcomes[0].reach.issue, after))
        };
        self.board(create).unwrap()
    }

    fn comment(&self, id: IssueId, text: &str) {
        let text = text.to_string();
        self.board(move |board, tx| board.comment(tx, &Actor::User, id, text, vec![])).unwrap();
    }

    /// 处理它的各个会话，新的在前。
    fn workers(&self, id: IssueId) -> Vec<SessionId> {
        self.issue(id).workers.iter().map(|w| w.session).collect()
    }

    /// 会话收到的各条消息。
    fn mails(&self, id: SessionId) -> Vec<String> {
        let mail = |body: Body| match body {
            Body::Mail(mail) => Some(mail.text),
            _ => None,
        };
        self.see(id).entries.into_iter().filter_map(|e| mail(e.body)).collect()
    }
}

fn draft(title: &str, owner: AgentId, assignee: Assignee) -> Draft {
    Draft {
        key: None,
        title: title.into(),
        description: "细节".into(),
        status: Status::InProgress,
        priority: Priority::None,
        owner,
        assignee: Some(assignee),
        upstream: vec![],
        upstream_keys: vec![],
    }
}

/// 最后一条消息里的文字（不含工具结果）。
fn heard(request: &Value) -> String {
    let last = request["messages"].as_array().unwrap().last().unwrap();
    last["content"].as_array().unwrap().iter().filter_map(|b| b["text"].as_str()).collect()
}

/// 交给用户审核，打回后再做，通过后下游自动开始。
#[test]
fn work_goes_round_between_agents_and_the_user() {
    let w = World::new(|_, request| {
        let heard = heard(request);
        if heard.contains("#1 第一步") && (heard.contains("建了这个") || heard.contains("重做")) {
            let args = json!({ "issue": 1, "status": "in_review", "assignee": "user", "message": "看看结果" });
            return Answer::Call(vec![("issue_update", args)]);
        }
        if heard.contains("#2 第二步") {
            return Answer::Call(vec![("issue_update", json!({ "issue": 2, "status": "done" }))]);
        }
        Answer::Say("好")
    });
    let one = w.file_issue(draft("第一步", w.agent, Assignee::Agent(w.agent)));
    let two = Draft { upstream: vec![one], ..draft("第二步", w.agent, Assignee::Agent(w.agent)) };
    let two = w.file_issue(two);
    assert!(matches!(w.issue(two).row.handling, Handling::Waiting(..)));

    until("it is handed over", || w.issue(one).row.handling == Handling::WithUser);
    let worker = w.workers(one)[0];
    w.rest(worker);
    assert!(w.issue(one).events.iter().any(|e| e.what == Activity::HandedOver { text: "看看结果".into() }));
    assert_eq!(w.mails(worker).len(), 1, "its own changes do not come back to it, nor is it nudged");

    w.board(move |board, tx| board.send_back(tx, one, "重做".into())).unwrap();
    until("it is handed over again", || w.issue(one).row.handling == Handling::WithUser);
    w.rest(worker);
    assert_eq!((w.workers(one), w.mails(worker).len()), (vec![worker], 2), "the same session goes on");

    // 用户的评论投给交出来的那个，虽然 issue 在用户手上
    w.comment(one, "顺便问一下");
    w.rest(worker);
    assert!(w.mails(worker)[2].contains("顺便问一下"));

    assert!(w.workers(two).is_empty(), "nothing starts before its upstream is done");
    w.board(move |board, tx| board.approve(tx, one)).unwrap();
    until("the next step is done", || w.issue(two).row.issue.status == Status::Done);
    let why = w.board(move |board, tx| board.approve(tx, one)).unwrap_err();
    assert!(why.contains("不在等你处理"), "{why}");
}

#[test]
fn an_agent_that_stops_without_saying_so_is_asked_once() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.file_issue(draft("做事", w.agent, Assignee::Agent(w.agent)));
    let worker = w.workers(id)[0];
    until("it is asked", || w.mails(worker).len() == 2);
    w.rest(worker);
    assert!(w.mails(worker)[1].contains("这条只提醒一次"));
    assert!(w.issue(id).row.is_stalled());
    w.comment(id, "怎么样了");
    until("it is asked again after news", || w.mails(worker).len() == 4);
    w.rest(worker);
    assert_eq!(w.mails(worker).len(), 4);
}

#[test]
fn a_failed_session_shows_on_the_issue() {
    let w = World::new(|_, _| Answer::Fail(400));
    let id = w.file_issue(draft("做事", w.agent, Assignee::Agent(w.agent)));
    let failed = |w: &World| w.issue(id).events.iter().any(|e| matches!(e.what, Activity::SessionFailed { .. }));
    until("the failure is recorded", || failed(&w));
    let detail = w.issue(id);
    assert!(detail.row.is_stalled() && matches!(detail.workers[0].state, State::Failed(_)));

    // 换一个会话重来；旧的留着
    let old = w.workers(id)[0];
    w.board(move |board, tx| Ok(((), board.replace_session(tx, id, old)?))).unwrap();
    let now = w.issue(id).workers;
    assert_eq!(now.iter().map(|w| w.current).collect::<Vec<_>>(), [true, false]);
    let again = w.board(move |board, tx| Ok(((), board.replace_session(tx, id, old)?))).unwrap_err();
    assert!(again.contains("已经换过"), "{again}");
}

#[test]
fn work_can_be_called_off() {
    let w = World::new(|_, request| match heard(request).contains("停掉了") {
        true => Answer::Say("收尾了"),
        false => Answer::Call(vec![("run_shell", json!({ "command": "touch on; sleep 60", "timeout": 60 }))]),
    });
    let id = w.file_issue(draft("做事", w.agent, Assignee::Agent(w.agent)));
    until("it works", || w.file("on").exists());
    let remove = w.board(move |board, tx| Ok(((), board.remove(tx, id)?))).unwrap_err();
    assert!(remove.contains("先停下来"), "{remove}");

    let halted = w.server.block(w.server.platform.board.halt(&Actor::User, id)).unwrap();
    assert_eq!(halted.sessions, 1);
    let halt = Halt::new(Status::Cancelled, Some("不做了，收个尾".into())).unwrap();
    w.board(move |board, tx| board.halted(tx, &Actor::User, halted, halt)).unwrap();
    let worker = w.workers(id)[0];
    w.rest(worker);
    let mails = w.mails(worker);
    assert!(mails.len() == 2 && mails[1].contains("收个尾"), "told even though nobody works on it: {mails:?}");
    assert!(Halt::new(Status::Done, None).is_err() && Halt::new(Status::InProgress, None).is_err());

    // 删了以后，会话还在
    w.board(move |board, tx| Ok(((), board.remove(tx, id)?))).unwrap();
    assert_eq!(w.mails(worker).len(), 2);
}

/// 一次建几个互相依赖的，指派给别的 agent；不成立就一个都不建。
#[test]
fn an_agent_plans_work_for_others() {
    let plan = |last: &str| {
        json!({ "issues": [
            { "key": "a", "title": "甲", "status": "in_progress", "assignee": "工人" },
            { "key": "b", "title": "乙", "status": "in_progress", "assignee": "工人", "depends_on_keys": [last] },
        ] })
    };
    let w = World::new(move |n, request| match n {
        0 => Answer::Call(vec![("issue_create", plan("b")), ("issue_create", plan("a")), ("issue_list", json!({}))]),
        _ => match heard(request) {
            text if text.contains("建了这个") || text.contains("上游") => {
                let issue = if text.contains("甲") { 1 } else { 2 };
                Answer::Call(vec![
                    ("issue_stop", json!({ "issue": issue, "status": "blocked" })),
                    ("issue_update", json!({ "issue": issue, "status": "done", "message": "做完了" })),
                    ("issue_show", json!({ "issue": issue, "recent": 1 })),
                ])
            }
            _ => Answer::Say("好"),
        },
    });
    let planner = w.add("主管", json!({}));
    let planned = w.rest(w.open_with(planner, "安排一下"));
    let text = format!("{:?}", planned.entries);
    assert!(text.contains("依赖成环了：b → b"), "{text}");
    assert!(text.contains("等上游 #1（in_progress）") && text.contains("waiting_for"), "{text}");

    until("both are done", || w.issue(2.into()).row.issue.status == Status::Done);
    let detail = w.issue(1.into());
    assert_eq!((detail.row.issue.owner, detail.events[0].actor.clone()), (Some(planner), planned_by(&detail)));
    let worked = format!("{:?}", w.rest(w.workers(2.into())[0]).entries);
    assert!(worked.contains("不能停自己") && worked.contains("条没列"), "{worked}");
    assert!(w.board(|board, tx| Ok((board.exists(tx, 3.into())?, After::default()))) == Ok(false));
}

fn planned_by(detail: &Detail) -> Actor {
    match &detail.events[0].actor {
        by @ Actor::Agent { .. } => by.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn what_makes_no_sense_is_refused_and_changes_nothing() {
    let w = World::new(|_, _| Answer::Say("好"));
    let parked = |title: &str| Draft { status: Status::Backlog, ..draft(title, w.agent, Assignee::User) };
    let (a, b) = (w.file_issue(parked("甲")), w.file_issue(Draft { upstream: vec![1.into()], ..parked("乙") }));
    let edit = |id, patch: Patch| w.board(move |board, tx| board.update(tx, &Actor::User, id, patch, None));
    let cycle = edit(a, Patch { upstream: Some(vec![b]), ..Patch::default() }).unwrap_err();
    assert!(cycle.contains("#1 → #2 → #1"), "{cycle}");
    assert!(edit(a, Patch { title: Some(" ".into()), ..Patch::default() }).is_err());
    assert!(edit(a, Patch { upstream: Some(vec![99.into()]), ..Patch::default() }).is_err());
    // 这一批里的编号猜中了也不行，不然会成环
    let first = Draft { upstream_keys: vec!["x".into()], ..parked("丙") };
    let second = Draft { key: Some("x".into()), upstream: vec![3.into()], ..parked("丁") };
    let batch = w.board(move |board, tx| board.create(tx, &Actor::User, vec![first, second]));
    assert!(batch.is_err_and(|why| why.contains("#3")));
    let same = edit(a, Patch { title: Some("甲".into()), ..Patch::default() }).unwrap();
    assert_eq!((same.reach.sent, w.issue(a).events.len()), (None, 1));

    // agent 交给用户要写明要他做什么
    let (agent, session) = (w.agent, w.open("闲着"));
    let hand = move |board: &Board, tx: &Transaction| {
        let patch = Patch { status: Some(Status::InReview), ..Patch::default() };
        board.update(tx, &Actor::Agent { agent, session: Some(session) }, a, patch, None)
    };
    assert!(w.board(hand).unwrap_err().contains("写明"));
}

/// 删掉 agent：它名下的都空出来，名字还认得。归档的收不到，但改动照样记下。
#[test]
fn issues_outlive_their_agents() {
    let w = World::new(|_, request| match heard(request).as_str() {
        text if text.contains("归档它") => {
            Answer::Call(vec![("update_agent", json!({ "agent": "临时", "archived": true }))])
        }
        text if text.contains("删掉它") => Answer::Call(vec![("delete_agent", json!({ "agent": "临时" }))]),
        _ => Answer::Say("好"),
    });
    let temp = w.add("临时", json!({}));
    let id = w.file_issue(draft("做事", temp, Assignee::Agent(temp)));
    let worker = w.workers(id)[0];
    until("it is asked", || w.mails(worker).len() == 2);
    w.rest(worker);

    let admin = w.add("管家", json!({ "roles": ["admin"] }));
    w.rest(w.open_with(admin, "归档它"));
    w.comment(id, "还在吗");
    let failed = |e: &muliao_server::board::Event| matches!(e.what, Activity::DeliveryFailed { .. });
    assert!(w.issue(id).events.iter().any(failed));
    w.rest(w.open_with(admin, "删掉它"));
    let detail = w.issue(id);
    assert_eq!((detail.row.issue.owner, detail.row.issue.assignee, detail.workers.len()), (None, None, 0));
    let shown = w.board(move |board, tx| {
        let render = board.render(tx)?;
        Ok((render.detail(&board.detail(tx, id)?, None), After::default()))
    });
    assert!(shown.unwrap().contains("临时（已删除）"));
}

/// 交给用户的 agent 已经删除：用户的话由 owner 接。
#[test]
fn the_owner_answers_for_a_departed_agent() {
    let w = World::new(|_, request| match heard(request).as_str() {
        text if text.contains("删掉它") => Answer::Call(vec![("delete_agent", json!({ "agent": "临时" }))]),
        _ => Answer::Say("好"),
    });
    let temp = w.add("临时", json!({}));
    let id = w.file_issue(draft("做事", w.agent, Assignee::Agent(temp)));
    let session = w.workers(id)[0];
    until("it is asked", || w.mails(session).len() == 2);
    w.rest(session);
    let patch = Patch { status: Some(Status::InReview), assignee: Some(Some(Assignee::User)), ..Patch::default() };
    let hander = Actor::Agent { agent: temp, session: Some(session) };
    w.board(move |board, tx| board.update(tx, &hander, id, patch, Some("请看".into()))).unwrap();
    w.rest(w.open_with(w.add("管家", json!({ "roles": ["admin"] })), "删掉它"));
    w.comment(id, "不错");
    w.board(move |board, tx| board.send_back(tx, id, "再改改".into())).unwrap();
    assert_eq!(w.issue(id).row.issue.assignee, Some(Assignee::Agent(w.agent)));
}

/// 交给用户拍板的提议不是做完了：不能通过；同意开始不用写理由，交回给提议的 agent。
#[test]
fn a_proposal_is_started_not_approved() {
    let w = World::new(|_, _| Answer::Say("好"));
    let other = w.add("提议者", json!({}));
    let id = w.file_issue(draft("提议", w.agent, Assignee::Agent(other)));
    let session = w.workers(id)[0];
    w.rest(session);
    let patch = Patch { status: Some(Status::Backlog), assignee: Some(Some(Assignee::User)), ..Patch::default() };
    let hander = Actor::Agent { agent: other, session: Some(session) };
    w.board(move |board, tx| board.update(tx, &hander, id, patch, Some("要不要做".into()))).unwrap();
    let why = w.board(move |board, tx| board.approve(tx, id)).unwrap_err();
    assert!(why.contains("不是待审核"), "{why}");
    w.board(move |board, tx| board.send_back(tx, id, " ".into())).unwrap();
    let issue = w.issue(id).row.issue;
    assert_eq!((issue.status, issue.assignee), (Status::InProgress, Some(Assignee::Agent(other))));
}

/// 会话连开始都开始不了：也算失败，不算在做。
#[test]
fn a_session_that_cannot_begin_is_a_failure() {
    let w = World::new(|_, _| Answer::Say("好"));
    let agent = w.agent;
    let spoil = move |tx: &Transaction| {
        tx.execute("INSERT INTO skill VALUES ('bad', ?1)", [agent.to_string()])?;
        tx.execute("INSERT INTO skill_file VALUES ('bad', 'SKILL.md', 'junk')", [])?;
        Ok(())
    };
    w.server.block(w.server.db.write(spoil)).unwrap();
    let id = w.file_issue(draft("做事", w.agent, Assignee::Agent(w.agent)));
    until("it shows", || w.issue(id).events.iter().any(|e| matches!(e.what, Activity::SessionFailed { .. })));
    assert!(w.issue(id).row.is_stalled());
    let mend = |tx: &Transaction| Ok(tx.execute_batch("DELETE FROM skill_file; DELETE FROM skill")?);
    w.server.block(w.server.db.write(mend)).unwrap();
    // 修好了也等用户说了才接着做：这期间活可能已经取消了
    let w = w.restart_server();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let session = w.workers(id)[0];
    assert!(matches!(w.see(session).state, State::Failed(_)));
    w.server.block(w.server.sessions.retry(session)).unwrap();
    w.rest(session);
    assert!(matches!(w.issue(id).workers[0].state, State::Idle | State::Running));
}

#[test]
fn an_issue_goes_on_after_its_session_is_deleted() {
    let w = World::new(|_, _| Answer::Say("好"));
    let id = w.file_issue(draft("做事", w.agent, Assignee::Agent(w.agent)));
    let old = w.workers(id)[0];
    until("it has been asked once", || w.mails(old).len() == 2);
    w.rest(old);
    w.server.block(w.server.sessions.delete(old)).unwrap();
    assert!(w.workers(id).is_empty());
    w.comment(id, "接着做");
    let new = w.workers(id);
    assert!(new.len() == 1 && new[0] != old, "a new session takes over");
    w.rest(new[0]);
    assert!(w.mails(new[0])[0].contains("接着做"));
}

#[test]
fn comments_carry_files() {
    let w = World::new(|n, _| match n {
        0 => Answer::Call(vec![("run_shell", json!({ "command": "echo 报告 > report.txt", "timeout": 9 }))]),
        1 => Answer::Call(vec![
            ("issue_comment", json!({ "issue": 1, "text": "做好了", "files": ["report.txt"] })),
            ("issue_comment", json!({ "issue": 1, "text": "没有的", "files": ["none"] })),
            ("issue_update", json!({ "issue": 1, "status": "done" })),
        ]),
        _ => Answer::Say("好"),
    });
    let id = w.file_issue(draft("写报告", w.agent, Assignee::Agent(w.agent)));
    until("it is done", || w.issue(id).row.issue.status == Status::Done);
    let page = Page::login(&w);
    let events = page.get("issues/1")["events"].clone();
    let with = |events: &Value| {
        events.as_array().unwrap().iter().filter(|e| e["files"] != json!([])).cloned().collect::<Vec<_>>()
    };
    let said = with(&events);
    assert_eq!(
        (said.len(), &said[0]["body"], &said[0]["files"][0]["name"]),
        (1, &json!("做好了"), &json!("report.txt"))
    );
    let file = json!({ "hash": said[0]["files"][0]["hash"], "name": "again.txt" });
    page.post("issues/1", json!({ "kind": "comment", "text": "", "files": [file] })).unwrap();
    page.refused("issues/1", json!({ "kind": "comment", "text": " " }), "不能为空");
    // 结束了的由 owner 接话，附件跟着到它的会话里
    let got = || {
        w.see(w.workers(id)[0])
            .entries
            .into_iter()
            .any(|e| matches!(e.body, Body::Mail(m) if m.attachments.iter().any(|f| f.name == "again.txt")))
    };
    until("the file is delivered", got);
}
