//! 看板的规则，都是纯函数：谁在处理、投给谁、改动记成哪些动态、依赖有没有成环。

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::{Activity, Actor, Assignee, Event, Issue, IssueId, Status};
use crate::agents::AgentId;
use crate::refuse;

/// 现在由谁处理，由状态、指派和上游推出来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handling {
    Closed(Status),
    /// 只有这时动态才会投出去
    Worked(AgentId),
    /// 在等这些还没结束的上游
    Waiting(AgentId, Vec<(IssueId, Status)>),
    /// 指派了，但不是 in_progress
    Parked(AgentId, Status),
    WithUser,
    Unassigned,
}

impl Handling {
    /// `upstream`：它的每个上游现在的状态。
    pub fn of(issue: &Issue, upstream: Vec<(IssueId, Status)>) -> Self {
        let status = issue.status;
        if status.is_finished() {
            return Self::Closed(status);
        }
        let agent = match issue.assignee {
            None => return Self::Unassigned,
            Some(Assignee::User) => return Self::WithUser,
            Some(Assignee::Agent(agent)) => agent,
        };
        if status != Status::InProgress {
            return Self::Parked(agent, status);
        }
        let unfinished: Vec<_> = upstream.into_iter().filter(|(_, s)| !s.is_finished()).collect();
        if unfinished.is_empty() { Self::Worked(agent) } else { Self::Waiting(agent, unfinished) }
    }

    pub fn worker(&self) -> Option<AgentId> {
        match self {
            Self::Worked(agent) => Some(*agent),
            Self::Closed(_) | Self::Waiting(..) | Self::Parked(..) | Self::WithUser | Self::Unassigned => None,
        }
    }
}

/// 谁改的，在哪个 issue 的会话里改的。
pub struct By<'a> {
    pub actor: &'a Actor,
    pub inside: Option<IssueId>,
}

/// 这一批动态投给谁。`history`：全部动态，含这一批。
///
/// 有 agent 在处理就投给它，除非是它自己在处理这个 issue 的会话里做的。没人处理时还有两种话要送到：叫停时的留言给
/// 指派的 agent，让它收尾；用户的评论给该回话的 agent，见 [`answers`]。
pub fn recipients(handling: &Handling, issue: &Issue, by: &By, new: &[Activity], history: &[Event]) -> Vec<AgentId> {
    if let Some(worker) = handling.worker() {
        let own = by.actor.agent() == Some(worker) && by.inside == Some(issue.id);
        return if own { vec![] } else { vec![worker] };
    }
    if !new.iter().any(|a| matches!(a, Activity::Commented { .. })) {
        return vec![];
    }
    let stopped = issue.assignee.and_then(Assignee::agent).filter(|_| new.contains(&Activity::Stopped));
    let answers = || answers(issue, history).filter(|_| *by.actor == Actor::User);
    stopped.or_else(answers).into_iter().collect()
}

/// 用户的话（评论、打回）该由谁接：在用户手上时是最近一次把它交出来的 agent，此外是 owner。
/// `history` 里不要有已经删除的 agent 做的。
pub fn answers(issue: &Issue, history: &[Event]) -> Option<AgentId> {
    let handed_by = || {
        let handed = history.iter().rev().filter(|e| matches!(e.what, Activity::HandedOver { .. }));
        handed.filter_map(|e| e.actor.agent()).next()
    };
    match issue.assignee {
        Some(Assignee::User) => handed_by().or(issue.owner),
        Some(Assignee::Agent(_)) | None => issue.owner,
    }
}

/// 变了的每个字段一条动态。
pub fn changes(before: &Issue, after: &Issue) -> Vec<Activity> {
    let changes = [
        (before.title != after.title)
            .then(|| Activity::Retitled { from: before.title.clone(), to: after.title.clone() }),
        (before.description != after.description).then_some(Activity::Redescribed),
        (before.status != after.status).then_some(Activity::Status { from: before.status, to: after.status }),
        (before.priority != after.priority).then_some(Activity::Priority { from: before.priority, to: after.priority }),
        (before.owner != after.owner).then_some(Activity::Owner { from: before.owner, to: after.owner }),
        (before.assignee != after.assignee).then_some(Activity::Assignee { from: before.assignee, to: after.assignee }),
        (before.upstream != after.upstream)
            .then(|| Activity::Upstream { from: before.upstream.clone(), to: after.upstream.clone() }),
    ];
    changes.into_iter().flatten().collect()
}

/// 改动附的话记成什么。别人把它交给了用户（指派给用户且没结束，而指派或状态刚变）就是交接，必须写明要他做什么；
/// 否则是普通评论，可以没有。`before` 是 None：新建。
pub fn remark(before: Option<&Issue>, after: &Issue, by: &Actor, said: Option<String>) -> Result<Option<Activity>> {
    let said = said.filter(|s| !s.trim().is_empty());
    let with_user = |issue: &Issue| issue.assignee == Some(Assignee::User);
    let moved = before.is_none_or(|b| !with_user(b) || b.status != after.status);
    let handed = *by != Actor::User && with_user(after) && !after.status.is_finished() && moved;
    match (handed, said) {
        (false, text) => Ok(text.map(|text| Activity::Commented { text, files: vec![] })),
        (true, Some(text)) => Ok(Some(Activity::HandedOver { text })),
        (true, None) => {
            refuse!("把 issue 交给用户要写明要他做什么（改的时候写在 message，新建时写在 description）；什么都没改")
        }
    }
}

/// 依赖里的一个环，首尾是同一个；没有就是 None。`edges`：每个点依赖哪些点。
pub fn cycle<T: Copy + Ord>(edges: &BTreeMap<T, Vec<T>>) -> Option<Vec<T>> {
    fn visit<T: Copy + Ord>(
        at: T,
        edges: &BTreeMap<T, Vec<T>>,
        path: &mut Vec<T>,
        clear: &mut BTreeSet<T>,
    ) -> Option<Vec<T>> {
        if let Some(from) = path.iter().position(|p| *p == at) {
            return Some(path[from..].iter().copied().chain([at]).collect());
        }
        if clear.contains(&at) {
            return None;
        }
        path.push(at);
        let found = edges.get(&at).into_iter().flatten().find_map(|next| visit(*next, edges, path, clear));
        path.pop();
        clear.insert(at);
        found
    }
    let mut clear = BTreeSet::new();
    edges.keys().find_map(|at| visit(*at, edges, &mut Vec::new(), &mut clear))
}

#[cfg(test)]
mod tests {
    use super::super::Priority;
    use super::*;

    fn issue(status: Status, assignee: Option<Assignee>) -> Issue {
        let owner = Some(AgentId::new());
        Issue {
            id: IssueId(1),
            title: "t".into(),
            description: String::new(),
            status,
            priority: Priority::None,
            owner,
            assignee,
            upstream: vec![IssueId(2), IssueId(3)],
            created_at: 0,
            updated_at: 0,
        }
    }

    fn agent(agent: AgentId) -> Actor {
        Actor::Agent { agent, session: "00000000-0000-0000-0000-000000000000".parse().unwrap() }
    }

    fn comment() -> Activity {
        Activity::Commented { text: "话".into(), files: vec![] }
    }

    #[test]
    fn work_starts_when_every_upstream_is_finished() {
        let a = AgentId::new();
        let mine = issue(Status::InProgress, Some(Assignee::Agent(a)));
        let upstream = |last| vec![(IssueId(2), Status::Done), (IssueId(3), last)];
        assert_eq!(Handling::of(&mine, upstream(Status::Cancelled)), Handling::Worked(a));
        let waiting = Handling::of(&mine, upstream(Status::InReview));
        assert_eq!(waiting, Handling::Waiting(a, vec![(IssueId(3), Status::InReview)]));
        assert_eq!(waiting.worker(), None);
        let parked = issue(Status::Backlog, Some(Assignee::Agent(a)));
        assert_eq!(Handling::of(&parked, vec![]), Handling::Parked(a, Status::Backlog));
        let closed = issue(Status::Done, Some(Assignee::User));
        assert_eq!(Handling::of(&closed, vec![]), Handling::Closed(Status::Done));
    }

    #[test]
    fn news_goes_to_whoever_should_act_but_not_back_to_its_source() {
        let (a, b) = (AgentId::new(), AgentId::new());
        let worked = issue(Status::InProgress, Some(Assignee::Agent(a)));
        let to = |issue: &Issue, actor: &Actor, inside: Option<IssueId>, new: &[Activity], history: &[Event]| {
            recipients(&Handling::of(issue, vec![]), issue, &By { actor, inside }, new, history)
        };
        assert_eq!(to(&worked, &agent(a), Some(IssueId(1)), &[comment()], &[]), []);
        assert_eq!(to(&worked, &agent(a), Some(IssueId(7)), &[comment()], &[]), [a], "from its other work");
        assert_eq!(to(&worked, &agent(b), None, &[comment()], &[]), [a]);

        // 没人处理：用户的话有人接，agent 的没有
        let with_user = issue(Status::InReview, Some(Assignee::User));
        let handed = Event { id: 1, at: 0, actor: agent(b), what: Activity::HandedOver { text: "看".into() } };
        assert_eq!(to(&with_user, &Actor::User, None, &[comment()], std::slice::from_ref(&handed)), [b]);
        assert_eq!(to(&with_user, &Actor::User, None, &[comment()], &[]), [with_user.owner.unwrap()]);
        assert_eq!(to(&with_user, &agent(a), None, &[comment()], &[]), []);
        assert_eq!(to(&with_user, &Actor::User, None, &[Activity::Redescribed], &[]), []);

        // 叫停时的留言给被叫停的
        let parked = issue(Status::Backlog, Some(Assignee::Agent(a)));
        assert_eq!(to(&parked, &agent(b), None, &[Activity::Stopped, comment()], &[]), [a]);
        assert_eq!(to(&parked, &agent(b), None, &[Activity::Stopped], &[]), []);
    }

    #[test]
    fn handing_over_needs_words() {
        let a = agent(AgentId::new());
        let before = issue(Status::InProgress, None);
        let after = issue(Status::InReview, Some(Assignee::User));
        let say = |text: &str| Some(text.to_string());
        assert!(remark(Some(&before), &after, &a, say(" ")).is_err());
        assert!(matches!(remark(Some(&before), &after, &a, say("看")).unwrap(), Some(Activity::HandedOver { .. })));
        assert_eq!(remark(Some(&before), &after, &Actor::User, None).unwrap(), None);
        assert!(matches!(remark(Some(&after), &after, &a, say("补充")).unwrap(), Some(Activity::Commented { .. })));
        let done = issue(Status::Done, Some(Assignee::User));
        assert_eq!(remark(Some(&after), &done, &a, None).unwrap(), None);
    }

    #[test]
    fn finds_a_cycle() {
        let edges = |list: &[(i32, &[i32])]| list.iter().map(|(a, b)| (*a, b.to_vec())).collect();
        assert_eq!(cycle(&edges(&[(1, &[2, 3]), (2, &[4]), (3, &[4])])), None);
        assert_eq!(cycle(&edges(&[(1, &[2]), (2, &[3]), (3, &[2])])), Some(vec![2, 3, 2]));
        assert_eq!(cycle(&edges(&[(1, &[1])])), Some(vec![1, 1]));
    }
}
