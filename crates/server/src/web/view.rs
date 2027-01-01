//! 网页看得到的样子，也是生成到前端的接口类型。协议数据（思考块、签名）不给。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agents::AgentId;
use crate::models::{Part, Stop};
use crate::sessions::{self, Body, End, Entry, Mail, Progress, Snapshot, Source};
use crate::tools::Output;

#[derive(Debug, Serialize, TS)]
pub struct Overview {
    /// 没归档的
    pub agents: Vec<Agent>,
    /// 最近有动静的在前
    pub sessions: Vec<Line>,
}

#[derive(Debug, Serialize, TS)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub description: String,
    pub team: Option<String>,
    /// 新会话默认选它，至多一个
    pub default: bool,
}

#[derive(Debug, Serialize, TS)]
pub struct Line {
    pub id: String,
    pub agent: String,
    /// 归档的 agent 也有名字
    pub agent_name: String,
    pub title: String,
    pub state: State,
    /// Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum State {
    Idle,
    Running,
    Failed { error: String },
}

/// 谁。`agent` 没有就是用户。
#[derive(Debug, Serialize, TS)]
pub struct Who {
    pub agent: Option<String>,
    pub name: String,
}

pub fn who(agent: AgentId, name: String) -> Who {
    Who { agent: Some(agent.to_string()), name }
}

/// 新建会话。
#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct NewSession {
    pub agent: String,
    pub text: String,
}

#[derive(Debug, Serialize, TS)]
pub struct Created {
    pub id: String,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct Say {
    pub text: String,
}

/// 服务端推来的。
#[derive(Debug, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// 存下的东西变了：会话列表、看板、触发器，页面上显示着的重新取
    Overview,
    /// 在看的会话存下了新东西。同时带着进展，所以说完的话不会少一下或重一下
    Saved { saved: Saved, live: Option<Live> },
    /// 进展变了
    Live { live: Live },
    /// 在跑的调用最近的输出
    Outputs { outputs: Vec<Running> },
    /// 在看的会话没有了
    Gone,
    /// 在看的会话读不出来，稍后重连再试
    Broken { error: String },
}

/// 一个会话。
#[derive(Debug, Serialize, TS)]
pub struct Saved {
    pub agent: String,
    pub state: State,
    /// 还没交给模型的消息
    pub queued: Vec<String>,
    /// 新的或变了的条目，按编号换掉旧的
    pub items: Vec<Item>,
    /// 编号比它小的不会再变
    #[ts(type = "number")]
    pub next: i64,
}

#[derive(Debug, Serialize, TS)]
pub struct Item {
    #[ts(type = "number")]
    pub id: i64,
    /// Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
    pub body: ItemBody,
}

#[derive(Debug, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemBody {
    /// 这次运行的情况
    Context {
        text: String,
    },
    /// `from`：别的来源；没有就是用户自己
    Mail {
        from: Option<String>,
        text: String,
    },
    Reply {
        model: String,
        pieces: Vec<Piece>,
        end: ReplyEnd,
    },
    /// 压缩点
    Summary {
        text: String,
    },
    Notice {
        text: String,
    },
}

#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ReplyEnd {
    Complete,
    /// 没说完
    Cut,
}

#[derive(Debug, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Piece {
    Text { text: String },
    Call { name: String, args: String, progress: CallProgress },
}

#[derive(Debug, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallProgress {
    Waiting,
    Acting,
    Done { text: String, is_error: bool },
}

/// 正在做、还没存下的。
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
pub struct Live {
    pub doing: Doing,
    /// 出了什么错，在等着重试
    pub retrying: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Doing {
    /// `restarted`：从头说起，先收掉旧的
    Replying {
        restarted: bool,
        grown: Vec<Grown>,
    },
    Compacting,
}

/// 正在写的一段有了变化。
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
pub struct Grown {
    pub index: usize,
    /// 工具名；正文没有
    pub call: Option<String>,
    /// true 就接在原来的后面，否则整段换掉
    pub append: bool,
    pub text: String,
}

/// 一次在跑的调用。
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
pub struct Running {
    #[ts(type = "number")]
    pub item: i64,
    /// 是那条回复里的第几个调用
    pub position: usize,
    pub output: String,
}

impl From<sessions::State> for State {
    fn from(state: sessions::State) -> Self {
        match state {
            sessions::State::Idle => Self::Idle,
            sessions::State::Running => Self::Running,
            sessions::State::Failed(error) => Self::Failed { error },
        }
    }
}

impl From<Progress> for CallProgress {
    fn from(progress: Progress) -> Self {
        match progress {
            Progress::Waiting => Self::Waiting,
            Progress::Acting { .. } => Self::Acting,
            Progress::Done { output: Output { text, is_error } } => Self::Done { text, is_error },
        }
    }
}

impl From<Entry> for Item {
    fn from(Entry { id, at, body, calls }: Entry) -> Self {
        let body = match body {
            Body::Context { text } => ItemBody::Context { text },
            Body::Mail(Mail { source: Source::User, text }) => ItemBody::Mail { from: None, text },
            Body::Mail(Mail { source: Source::Other { label }, text }) => ItemBody::Mail { from: Some(label), text },
            Body::Summary { text, .. } => ItemBody::Summary { text },
            Body::Notice { text } => ItemBody::Notice { text },
            Body::Reply(reply) => {
                let mut calls = calls.into_iter();
                let pieces = reply.turn.parts.into_iter().filter_map(|part| match part {
                    Part::Text { text, .. } => Some(Piece::Text { text }),
                    Part::ToolCall(call) => calls.next().map(|progress| Piece::Call {
                        name: call.name,
                        args: call.args,
                        progress: progress.into(),
                    }),
                    Part::Opaque { .. } => None,
                });
                let end = match reply.end {
                    End::Model { stop: Stop::Finished | Stop::ToolUse, .. } => ReplyEnd::Complete,
                    End::Model { stop: Stop::Cut(_), .. } | End::Halted => ReplyEnd::Cut,
                };
                ItemBody::Reply { model: reply.model.to_string(), pieces: pieces.collect(), end }
            }
        };
        Self { id, at, body }
    }
}

/// `from`：取快照时从哪条起，一条都没有时下次还从它起。
impl Saved {
    pub fn new(Snapshot { agent, state, entries, queued, .. }: Snapshot, from: i64) -> Self {
        let open = entries.iter().find(|e| e.calls.iter().any(|c| !matches!(c, Progress::Done { .. })));
        let next = open.map(|e| e.id).or_else(|| entries.last().map(|e| e.id + 1)).unwrap_or(from);
        Self {
            agent: agent.to_string(),
            state: state.into(),
            queued: queued.into_iter().map(|m| m.text).collect(),
            items: entries.into_iter().map(Item::from).collect(),
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{access::*, agents::*, clients::*, files::*, issues::*, library::*, sites::*, triggers::*};
    use super::*;
    use crate::board::{Priority, Status};
    use crate::roster::{NewAgent, Patch};
    use crate::triggers::{Check, Fault, FireWhen, How, Phase};
    use crate::vault::Usage;

    /// 生成给前端的类型。
    fn typescript() -> String {
        let config = ts_rs::Config::default();
        macro_rules! all {
            ($($t:ty),* $(,)?) => { [$(format!("export {}\n", <$t>::decl(&config))),*].concat() };
        }
        let types = all![
            Overview,
            Agent,
            Line,
            State,
            NewSession,
            Created,
            Say,
            Event,
            Saved,
            Item,
            ItemBody,
            ReplyEnd,
            Piece,
            CallProgress,
            Live,
            Doing,
            Grown,
            Running,
            Who,
            Status,
            Priority,
            Issues,
            Issue,
            Standing,
            IssueDetail,
            IssueLink,
            IssueEvent,
            IssueWorker,
            NewIssue,
            AssignTo,
            IssueCreated,
            IssueAction,
            IssueEdit,
            Trigger,
            How,
            Check,
            FireWhen,
            Phase,
            Fault,
            NewTrigger,
            TriggerAction,
            TriggerEdit,
            TriggerDone,
            Access,
            Usable,
            Denied,
            AccessItem,
            AccessKind,
            Via,
            Reach,
            RuleSource,
            AccessUser,
            AgentSummary,
            AgentDetail,
            AgentChoices,
            NewAgent,
            AccessDraft,
            AgentAction,
            Patch,
            RoleDetail,
            NewRole,
            RoleAction,
            RoleEdit,
            Resources,
            Memory,
            Skill,
            SkillDetail,
            SkillFile,
            SecretAbout,
            Usage,
            ResourceText,
            ResourceAction,
            NewSecret,
            SecretAction,
            SecretEdit,
            Folder,
            FolderEntry,
            FolderEntryKind,
            AgentSites,
            Site,
            SiteShare,
            SiteLasts,
            SiteLink,
            ClientMachine,
            NewClient,
            ClientToken,
        ];
        format!("// 由服务端生成，不要手改：UPDATE_TYPES=1 cargo test -p muliao-server --lib typescript\n\n{types}")
    }

    #[test]
    fn typescript_types_are_up_to_date() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/src/api/types.ts");
        let now = typescript();
        if std::env::var_os("UPDATE_TYPES").is_some() {
            std::fs::write(path, &now).unwrap();
        }
        assert!(
            std::fs::read_to_string(path).unwrap() == now,
            "run UPDATE_TYPES=1 cargo test -p muliao-server --lib typescript"
        );
    }
}
