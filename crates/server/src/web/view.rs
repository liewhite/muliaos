//! 网页看得到的样子，也是生成到前端的接口类型。协议数据（思考块、签名）不给。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agents::AgentId;
use crate::board::IssueId;
use crate::files;
use crate::models::{Part, Stop};
use crate::notices::Target;
use crate::sessions::{self, Body, End, Entry, Mail, Origin, Progress, Snapshot, Source, Wait, What};
use crate::tools::{Answer, Ask, Card, Ending, Output, shown_args};
use crate::vault;

#[derive(Debug, Serialize, TS)]
pub struct Overview {
    /// 没归档的
    pub agents: Vec<Agent>,
    /// 最近有动静的在前
    pub sessions: Vec<Line>,
    /// 等用户处理的卡，早的在前
    pub todos: Vec<Todo>,
    /// 交给用户、在等他处理的 issue，早交的在前
    pub handed: Vec<Handed>,
    /// 角标上的数：上面两样的件数加未读通知数
    #[ts(type = "number")]
    pub badge: i64,
    /// 有未读通知指向的：会话、issue 在这里面就是未读
    pub unread: Vec<Target>,
}

/// 交给用户、在等他处理的一个 issue。
#[derive(Debug, Serialize, TS)]
pub struct Handed {
    #[ts(type = "number")]
    pub id: i64,
    pub title: String,
    pub wanted: Wanted,
    /// 哪个 agent 交给他的
    pub by: Option<String>,
    /// 交接时说要他做什么
    pub said: Option<String>,
    /// 什么时候交的，Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
}

/// 要用户做什么。
#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Wanted {
    /// 审核：通过或打回
    Review,
    /// 照交接的话处理
    Handle,
}

impl From<crate::board::Wanted> for Wanted {
    fn from(wanted: crate::board::Wanted) -> Self {
        match wanted {
            crate::board::Wanted::Review => Self::Review,
            crate::board::Wanted::Handle => Self::Handle,
        }
    }
}

/// 等用户处理的一张卡。
#[derive(Debug, Serialize, TS)]
pub struct Todo {
    pub session: String,
    pub agent_name: String,
    /// 时间线上的哪条回复、里面的第几个调用
    #[ts(type = "number")]
    pub item: i64,
    pub position: usize,
    pub card: Card,
    /// 答复时带上，见 [`AnswerCard`]
    pub mark: String,
    /// 什么时候问的，Unix 毫秒
    #[ts(type = "number")]
    pub at: i64,
}

/// 处理一张卡。
#[derive(Deserialize, TS)]
pub struct AnswerCard {
    #[ts(type = "number")]
    pub item: i64,
    pub position: usize,
    /// 看到的是哪张卡：它的 `mark`
    pub mark: String,
    pub reply: Reply,
}

/// 用户在卡上填的。
#[derive(Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(rename = "CardReply")]
pub enum Reply {
    /// 每个问题选了什么，或自己写的
    Chosen { answers: Vec<Vec<String>> },
    /// `always`：以后一样的都不再问
    Approved { always: bool },
    /// 不准、不提供、不想答；可以说为什么
    Declined { reason: String },
    /// 要的 secret 的值
    Secret { value: vault::Value },
    /// 用 passkey 解开的值。`minutes`：这段时间里这个 agent 再用不用问
    Unlocked { values: BTreeMap<String, String>, minutes: Option<u32> },
    /// 签名（base64），`at`（epoch 秒）同 `/to_sign` 那次的
    Signed {
        #[ts(type = "number")]
        at: i64,
        signature: String,
    },
}

/// 签哪张卡，按哪个时刻签。
#[derive(Deserialize)]
pub struct ToSign {
    pub item: i64,
    pub position: usize,
    pub mark: String,
    pub at: i64,
}

/// 保存着的文件，地址是 `/api/files/<hash>?name=<name>`。
#[derive(Debug, Serialize, TS)]
pub struct File {
    pub hash: String,
    pub name: String,
    pub mime: String,
    #[ts(type = "number")]
    pub size: u64,
}

impl From<files::File> for File {
    fn from(files::File { hash, name, mime, size }: files::File) -> Self {
        Self { hash: hash.to_string(), name, mime, size }
    }
}

fn shown(all: Vec<files::File>) -> Vec<File> {
    all.into_iter().map(File::from).collect()
}

/// 发消息时带上的、已经传好的文件。
#[derive(Debug, Deserialize, TS)]
pub struct Attached {
    pub hash: String,
    pub name: String,
}

#[derive(Debug, Serialize, TS)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub description: String,
    pub team: Option<String>,
    /// 新会话默认选它，至多一个
    pub default: bool,
    /// 用的模型 `<服务商>:<模型名>`，没配就是平台默认的
    pub model: String,
}

/// 别的来源的消息是谁发来的。
#[derive(Debug, Serialize, TS)]
pub struct Sender {
    pub origin: Origin,
    /// 给模型看的名字，如「触发器 daily」
    pub label: String,
}

#[derive(Debug, Serialize, TS)]
pub struct Line {
    pub id: String,
    pub agent: String,
    /// 归档的 agent 也有名字
    pub agent_name: String,
    pub title: String,
    /// 第一条消息从哪来；用户发的、还没有消息的是 null
    pub from: Option<Origin>,
    /// 建会话时指定的 `<服务商>:<模型名>`；null 是跟着 agent
    pub model: Option<String>,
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
    /// 手里的活没完，在等什么
    Waiting,
    Failed {
        error: String,
    },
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
    /// 已经传好的附件
    #[serde(default)]
    pub files: Vec<Attached>,
    /// `<服务商>:<模型名>`；不给就用 agent 的
    #[ts(optional)]
    pub model: Option<String>,
}

#[derive(Debug, Serialize, TS)]
pub struct Created {
    pub id: String,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct Say {
    pub text: String,
    /// 已经传好的附件
    #[serde(default)]
    pub files: Vec<Attached>,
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
    /// 在等的事
    pub waits: Vec<Waiting>,
    /// 委派开出的会话
    pub threads: Vec<Thread>,
    /// 它自己是哪个会话委派开出的
    pub parent: Option<String>,
    /// 它是为哪个 issue 开的
    #[ts(type = "number | null")]
    pub issue: Option<i64>,
    pub size: Size,
}

/// 上下文多大、到多大会压缩，和一共用了多少 token。`input` 含缓存读写的部分。
#[derive(Debug, Serialize, TS)]
pub struct Size {
    /// 压缩后还没回复过是 null
    #[ts(type = "number | null")]
    pub context: Option<u64>,
    #[ts(type = "number")]
    pub compact_above: u64,
    #[ts(type = "number")]
    pub input: u64,
    #[ts(type = "number")]
    pub output: u64,
    #[ts(type = "number")]
    pub cache_read: u64,
}

#[derive(Debug, Serialize, TS)]
pub struct Waiting {
    /// 在等什么，给人看的
    pub what: String,
    /// 从什么时候起，Unix 毫秒
    #[ts(type = "number")]
    pub since: i64,
    /// 约好的唤醒在什么时候
    #[ts(type = "number | null")]
    pub until: Option<i64>,
}

#[derive(Debug, Serialize, TS)]
pub struct Thread {
    pub session: String,
    pub name: String,
    pub agent: String,
    pub state: State,
}

impl From<Wait> for Waiting {
    fn from(Wait { id, what, since, due, .. }: Wait) -> Self {
        let (what, until) = match what {
            What::Job { command, .. } => (format!("后台任务 {id}：{command}"), None),
            What::Thread { agent, name, .. } => (format!("{agent} 的 thread「{name}」"), None),
            What::Wake { note } => (format!("到时间：{note}"), due),
        };
        Self { what, since, until }
    }
}

impl From<sessions::Thread> for Thread {
    fn from(sessions::Thread { session, name, agent, state }: sessions::Thread) -> Self {
        Self { session: session.to_string(), name, agent, state: state.into() }
    }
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
        from: Option<Sender>,
        text: String,
        files: Vec<File>,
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
    /// 等用户处理
    AskingUser {
        card: Box<Card>,
        /// 答复时带上，见 [`AnswerCard`]
        mark: String,
    },
    /// 等另一个 agent 回答
    AskingThread {
        session: String,
        agent: String,
        name: String,
    },
    Acting,
    /// `files`：给用户看的图片和文件
    Done {
        text: String,
        ending: Ending,
        files: Vec<File>,
    },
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
            sessions::State::Waiting => Self::Waiting,
            sessions::State::Failed(error) => Self::Failed { error },
        }
    }
}

impl From<Progress> for CallProgress {
    fn from(progress: Progress) -> Self {
        match progress {
            Progress::Waiting | Progress::Answered { answer: Answer::User { .. } | Answer::Thread { .. } } => {
                Self::Waiting
            }
            Progress::Asking { ask: Ask::User { card } } => {
                Self::AskingUser { mark: card.mark(), card: Box::new(card) }
            }
            Progress::Asking { ask: Ask::Thread { session, agent, name } } => {
                Self::AskingThread { session: session.to_string(), agent, name }
            }
            Progress::Acting { .. } => Self::Acting,
            Progress::Done { output: Output { text, ending, pictures, shared } } => {
                Self::Done { text, ending, files: shown(pictures.into_iter().chain(shared).collect()) }
            }
        }
    }
}

impl From<Entry> for Item {
    fn from(Entry { id, at, body, calls }: Entry) -> Self {
        let body = match body {
            Body::Context { text } => ItemBody::Context { text },
            Body::Mail(Mail { source, text, attachments }) => {
                let from = match source {
                    Source::User => None,
                    Source::Other { origin, label } => Some(Sender { origin, label }),
                };
                ItemBody::Mail { from, text, files: shown(attachments) }
            }
            Body::Summary { text, .. } => ItemBody::Summary { text },
            Body::Notice { text } => ItemBody::Notice { text },
            Body::Reply(reply) => {
                let mut calls = calls.into_iter();
                let pieces = reply.turn.parts.into_iter().filter_map(|part| match part {
                    Part::Text { text, .. } => Some(Piece::Text { text }),
                    Part::ToolCall(call) => calls.next().map(|progress| Piece::Call {
                        args: shown_args(&call.name, call.args),
                        name: call.name,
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
    /// `compact_above`：上下文超过多少 token 就压缩。
    pub fn new(snapshot: Snapshot, issue: Option<IssueId>, from: i64, compact_above: u64) -> Self {
        let Snapshot { agent, state, entries, queued, waits, threads, parent, context, used, .. } = snapshot;
        let open = entries.iter().find(|e| e.calls.iter().any(|c| !matches!(c, Progress::Done { .. })));
        let next = open.map(|e| e.id).or_else(|| entries.last().map(|e| e.id + 1)).unwrap_or(from);
        Self {
            agent: agent.to_string(),
            state: state.into(),
            queued: queued.into_iter().map(|m| m.text).collect(),
            items: entries.into_iter().map(Item::from).collect(),
            next,
            waits: waits.into_iter().map(Waiting::from).collect(),
            threads: threads.into_iter().map(Thread::from).collect(),
            parent: parent.map(|id| id.to_string()),
            issue: issue.map(i64::from),
            size: Size { context, compact_above, input: used.input, output: used.output, cache_read: used.cache_read },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        access::*, agents::*, clients::*, history::*, issues::*, library::*, mcp::*, models::*, notices::*, sites::*,
        transcribe::*, triggers::*, workspace::*,
    };
    use super::*;
    use crate::board::{Priority, Status};
    use crate::history::Importance;
    use crate::notices::Device;
    use crate::roster::{NewAgent, Patch};
    use crate::signing::{Algorithm, Identity, Row};
    use crate::tools::{Choice, Question, Replaced};
    use crate::triggers::{Check, Fault, FireWhen, How, Phase};
    use crate::vault::{Lock, Locked, PasskeyBox, Usage, Value};

    /// 生成给前端的类型。
    fn typescript() -> String {
        let config = ts_rs::Config::default();
        macro_rules! all {
            ($($t:ty),* $(,)?) => { [$(format!("export {}\n", <$t>::decl(&config))),*].concat() };
        }
        let types = all![
            Overview,
            Todo,
            Handed,
            Wanted,
            AnswerCard,
            Card,
            Question,
            Choice,
            Reply,
            Passkey,
            PasskeyBox,
            Locked,
            Lock,
            Value,
            Algorithm,
            Identity,
            Row,
            ScriptGrant,
            SecretLent,
            Replaced,
            File,
            Attached,
            Waiting,
            Thread,
            Agent,
            Line,
            Origin,
            Sender,
            State,
            NewSession,
            Created,
            Say,
            Event,
            Saved,
            Size,
            Item,
            ItemBody,
            ReplyEnd,
            Piece,
            CallProgress,
            Ending,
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
            Target,
            Notice,
            ReadNotices,
            PushKey,
            Device,
            Histories,
            HistoryEntry,
            Importance,
            UsageReport,
            UsageDay,
            UsageTotal,
            FoundSessions,
            FoundSession,
            Models,
            ModelProvider,
            Voice,
            Speech,
            McpServer,
            NewMcpServer,
            McpAction,
            McpEdit,
            crate::mcp::Transport,
            McpTry,
            McpFound,
            McpToolLine,
            McpLogin,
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
