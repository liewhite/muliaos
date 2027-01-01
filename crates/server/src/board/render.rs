//! 动态、issue 和改动的后果怎么写成文字：页面的时间线、投给 agent 的信和工具结果共用。

use std::collections::HashMap;

use jiff::tz::TimeZone;

use super::{Activity, Actor, Assignee, Detail, Event, Handling, Issue, IssueId, Outcome, Priority, Reach, Status};
use crate::agents::AgentId;
use crate::sessions::State;
use crate::text::time;

/// 状态和优先级给模型看的是工具参数里的写法，给人看的是中文名。
pub enum Reader {
    Model,
    Person,
}

pub struct Render {
    names: HashMap<AgentId, String>,
    timezone: TimeZone,
    reader: Reader,
}

impl Render {
    pub fn new(names: HashMap<AgentId, String>, timezone: TimeZone, reader: Reader) -> Self {
        Self { names, timezone, reader }
    }

    fn status(&self, status: Status) -> &'static str {
        match self.reader {
            Reader::Model => status.label(),
            Reader::Person => status.name(),
        }
    }

    fn priority(&self, priority: Priority) -> &'static str {
        match self.reader {
            Reader::Model => priority.label(),
            Reader::Person => priority.name(),
        }
    }

    pub fn agent(&self, id: AgentId) -> String {
        self.names.get(&id).cloned().unwrap_or_else(|| id.to_string())
    }

    pub fn actor(&self, actor: &Actor) -> String {
        match actor {
            Actor::User => "用户".into(),
            Actor::Platform => "平台".into(),
            Actor::Agent { agent, .. } => self.agent(*agent),
        }
    }

    pub fn owner(&self, owner: Option<AgentId>) -> String {
        owner.map_or_else(|| "无".into(), |id| self.agent(id))
    }

    pub fn assignee(&self, assignee: Option<Assignee>) -> String {
        match assignee {
            None => "无".into(),
            Some(Assignee::User) => "用户".into(),
            Some(Assignee::Agent(id)) => self.agent(id),
        }
    }

    /// 一句话，和正文（评论、错误等）。
    pub fn activity(&self, what: &Activity) -> (String, Option<String>) {
        let text = match what {
            Activity::Created => "建了这个 issue".into(),
            Activity::Commented { text, files } => {
                let text = Some(text.clone()).filter(|t| !t.trim().is_empty());
                return (if files.is_empty() { "评论".into() } else { "附上文件".into() }, text);
            }
            Activity::HandedOver { text } => return ("交给用户".into(), Some(text.clone())),
            Activity::Retitled { from, to } => format!("把标题从「{from}」改成「{to}」"),
            Activity::Redescribed => "改了描述".into(),
            Activity::Status { from, to } => format!("把状态从 {} 改成 {}", self.status(*from), self.status(*to)),
            Activity::Priority { from, to } => {
                format!("把优先级从 {} 改成 {}", self.priority(*from), self.priority(*to))
            }
            Activity::Owner { from, to } => format!("把 owner 从 {} 改成 {}", self.owner(*from), self.owner(*to)),
            Activity::Assignee { from, to } => {
                format!("把指派从 {} 改成 {}", self.assignee(*from), self.assignee(*to))
            }
            Activity::Upstream { from, to } => format!("把依赖从 {} 改成 {}", ids(from), ids(to)),
            Activity::UpstreamMoved { issue, from, to } => {
                format!("把上游 {issue} 的状态从 {} 改成 {}", self.status(*from), self.status(*to))
            }
            Activity::UpstreamDeleted { issue } => format!("删除了上游 {issue}，不用再等它"),
            Activity::Stopped => "停掉了处理它的会话".into(),
            Activity::SessionReplaced { agent, .. } => {
                let text = format!("让 {} 换一个新会话接手", self.agent(*agent));
                return (text, Some("新会话不带旧会话的上下文，从描述和时间线接着做。".into()));
            }
            Activity::SessionFailed { agent, error } => {
                let text = format!("{} 处理它的会话失败停下了，不会自动重来（可以在会话里重试）", self.agent(*agent));
                return (text, Some(error.clone()));
            }
            Activity::DeliveryFailed { agent, why } => format!("没能投给 {}：{why}", self.agent(*agent)),
        };
        (text, None)
    }

    pub fn event(&self, Event { at, actor, what, .. }: &Event) -> String {
        let (text, body) = self.activity(what);
        let head = format!("- [{}] {} {text}", time(*at, &self.timezone), self.actor(actor));
        // 页面上文件另外显示；给模型看的写出编号，用 save_attachment 取
        let files =
            what.files().iter().map(|f| format!("附件 {}（{}，{} 字节，编号 {}）", f.name, f.mime, f.size, f.hash));
        let body: Vec<_> = body.into_iter().chain(files).collect();
        match (!body.is_empty()).then(|| body.join("\n")) {
            Some(body) => {
                let body: Vec<_> = body.lines().map(|line| format!("  {line}")).collect();
                format!("{head}：\n{}", body.join("\n"))
            }
            None => head,
        }
    }

    fn events<'a>(&self, events: impl IntoIterator<Item = &'a Event>) -> String {
        events.into_iter().map(|e| self.event(e)).collect::<Vec<_>>().join("\n")
    }

    /// 投给 agent 的信。
    pub fn letter(&self, issue: &Issue, handling: &Handling, new: &[Event]) -> String {
        format!(
            "{} {}\n状态 {} | 指派 {} | {}\n\n新动态：\n{}\n\n描述、依赖和完整的时间线用 issue_show 看。",
            issue.id,
            issue.title,
            self.status(issue.status),
            self.assignee(issue.assignee),
            self.handling(handling),
            self.events(new)
        )
    }

    pub fn handling(&self, handling: &Handling) -> String {
        match handling {
            Handling::Closed(status) => format!("已经结束：{}", self.status(*status)),
            Handling::Worked(agent) => format!("{} 在处理", self.agent(*agent)),
            Handling::Waiting(agent, upstream) => {
                let upstream: Vec<_> = upstream.iter().map(|(id, s)| format!("{id}（{}）", self.status(*s))).collect();
                format!(
                    "等上游 {} 都结束（{} 或 {}）就投给 {}",
                    upstream.join("、"),
                    self.status(Status::Done),
                    self.status(Status::Cancelled),
                    self.agent(*agent)
                )
            }
            Handling::Parked(agent, status) => {
                format!(
                    "指派给 {}，但状态是 {}，改成 {} 才会投给它",
                    self.agent(*agent),
                    self.status(*status),
                    self.status(Status::InProgress)
                )
            }
            Handling::WithUser => "在用户手上".into(),
            Handling::Unassigned => "没有指派，没人处理".into(),
        }
    }

    fn reach(&self, Reach { handling, sent, .. }: &Reach) -> String {
        let mut parts = vec![self.handling(handling)];
        for (agent, sent) in sent.iter().flatten() {
            parts.push(match sent {
                Ok(()) => format!("这次的动态已投给 {}", self.agent(*agent)),
                Err(why) => format!("没能投给 {}：{why}", self.agent(*agent)),
            });
        }
        parts.join("；")
    }

    /// 一次改动之后怎么样了。
    pub fn outcome(&self, Outcome { reach, downstream }: &Outcome) -> String {
        let unchanged = if reach.sent.is_none() { "和现在一样，什么都没改。" } else { "" };
        let mut lines = vec![format!("{}：{unchanged}{}", reach.issue, self.reach(reach))];
        lines.extend(downstream.iter().map(|d| format!("下游 {}：{}", d.issue, self.reach(d))));
        lines.join("\n")
    }

    /// 全文。`recent`：只要最近几条动态。
    pub fn detail(
        &self,
        Detail { row, upstream, downstream, events, workers }: &Detail,
        recent: Option<usize>,
    ) -> String {
        let issue = &row.issue;
        let links = |links: &[(IssueId, Status)]| {
            let links: Vec<_> = links.iter().map(|(id, s)| format!("{id}（{}）", self.status(*s))).collect();
            if links.is_empty() { "无".into() } else { links.join("、") }
        };
        let stalled = if row.is_stalled() { "，但它的会话歇着，没人在做" } else { "" };
        let workers: Vec<_> = workers
            .iter()
            .filter(|w| w.current)
            .map(|w| format!("{}（{}）", self.agent(w.agent), state(&w.state)))
            .collect();
        let workers = if workers.is_empty() { "无".into() } else { workers.join("、") };
        let omitted = events.len().saturating_sub(recent.unwrap_or(usize::MAX));
        let note = if omitted > 0 { format!("（更早的 {omitted} 条没列）\n") } else { String::new() };
        let description = if issue.description.trim().is_empty() { "（没有描述）" } else { &issue.description };
        format!(
            "# {} {}\n状态 {} | 优先级 {} | owner {} | 指派 {}\n现在：{}{stalled}\n上游：{} | 下游：{}\n处理它的会话：{workers}\n\n{description}\n\n## 动态\n{note}{}",
            issue.id,
            issue.title,
            self.status(issue.status),
            self.priority(issue.priority),
            self.owner(issue.owner),
            self.assignee(issue.assignee),
            self.handling(&row.handling),
            links(upstream),
            links(downstream),
            self.events(&events[omitted..])
        )
    }
}

pub fn state(state: &State) -> &'static str {
    match state {
        State::Idle => "idle",
        State::Running => "running",
        State::Waiting => "waiting",
        State::Failed(_) => "failed",
    }
}

fn ids(ids: &[IssueId]) -> String {
    let ids: Vec<_> = ids.iter().map(IssueId::to_string).collect();
    if ids.is_empty() { "无".into() } else { ids.join("、") }
}

/// 一次运行结束了，issue 却还挂在它名下。
pub fn nudge(issue: &Issue) -> String {
    format!(
        "{} {}\n这个 issue 还是 in_progress、指派给你，而你已经停下了。请用 issue_update 说明现在怎么样：
- 做完了：设 in_review、指派 user，message 写做完了什么、要他审什么。有下游在等它的（见 issue_show）改设 done，下游才会开始，结果先用 issue_comment 记下。
- 只有用户能处理：设 blocked、指派 user，message 写要他做什么。
- 要等别的 issue：把它加进 depends_on，它们都结束时会投到这里。
没做完就接着做。这条只提醒一次，之后有新动态才会再投到这里。",
        issue.id, issue.title
    )
}
