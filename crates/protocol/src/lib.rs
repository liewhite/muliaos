//! 服务端与客户端之间的执行协议。设计与不变量见 docs/rewrite.md「执行协议」。
//!
//! 客户端只提供几个原语（跑命令、读一段文件、按前提写一批文件、列一个目录、问一个 MCP 进程）；行号、唯一匹配、给模型看的格式都在服务端算，
//! 所以工具怎么变，客户端一般不用升级。

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// 协议版本：两边不同就拒绝连接。
pub const VERSION: u32 = 3;

/// 客户端连接的路径。
pub const PATH: &str = "/client";

/// 一条消息最大字节数（两边同一上限）。
pub const MAX_MESSAGE: usize = 16 << 20;

/// 一个结局最多带多少字节内容（读到的文件、命令输出），更大的分段取。内容都用 base64，所以编码后一定不超 [`MAX_MESSAGE`]。
/// 收消息的一方要收齐整条才算收到东西，所以这个值要让慢网络也能在 [`SILENCE`] 内传完，否则会无休止地断线重传。
pub const MAX_CONTENT: usize = 4 << 20;

/// 每隔多久发一次 ping；超过 [`SILENCE`] 没收到任何东西就当断线。
pub const PING: Duration = Duration::from_secs(15);
pub const SILENCE: Duration = Duration::from_secs(60);

macro_rules! uuid_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.parse().map(Self)
            }
        }
    };
}

uuid_id!(
    /// 一次执行。同一个编号客户端只执行一次。
    CallId
);
uuid_id!(
    /// 客户端的执行记录（journal）的编号：记录丢了（重装、换机器）就会换一个。
    JournalId
);

/// 服务端的任期：每次启动都变大。客户端拒绝比见过的更小的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Epoch(pub u64);

/// 一次请求（工作目录加操作）编码后最多多少字节。连同 secret 一定不超 [`MAX_MESSAGE`]，传输时间的道理同 [`MAX_CONTENT`]。
pub const MAX_REQUEST: usize = 6 << 20;

/// 一次执行要注入的 secret 编码后合计最多多少字节。
pub const MAX_SECRETS: usize = 1 << 20;

/// 一次连接的编号，同一个客户端越晚越大：服务端据此拒绝在网络里迟到的旧连接。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Attempt(pub u64);

/// 派发的序号：同一个客户端每次派发都变大，重新派发也换新的。连接里按序送达，所以比客户端记下过的小的都送到过。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seq(pub u64);

/// 一个结局最多带回多少字节内容，不超过 [`MAX_CONTENT`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "usize", into = "usize")]
pub struct Limit(usize);

impl Limit {
    pub const MAX: Self = Self(MAX_CONTENT);

    pub fn get(self) -> usize {
        self.0
    }
}

impl TryFrom<usize> for Limit {
    type Error = String;
    fn try_from(bytes: usize) -> Result<Self, String> {
        if bytes <= MAX_CONTENT { Ok(Self(bytes)) } else { Err(format!("{bytes} is over the limit of {MAX_CONTENT}")) }
    }
}

impl From<Limit> for usize {
    fn from(limit: Limit) -> usize {
        limit.0
    }
}

/// 内容的 sha256，写成十六进制。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sha256([u8; 32]);

impl Sha256 {
    pub fn of(content: &[u8]) -> Self {
        use sha2::Digest;
        Self(sha2::Sha256::digest(content).into())
    }
}

impl From<[u8; 32]> for Sha256 {
    fn from(hash: [u8; 32]) -> Self {
        Self(hash)
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<Sha256> for String {
    fn from(hash: Sha256) -> String {
        hash.to_string()
    }
}

impl TryFrom<String> for Sha256 {
    type Error = String;
    fn try_from(hex: String) -> Result<Self, String> {
        let bad = || format!("not a sha256: {hex}");
        let bytes = hex.as_bytes().chunks(2).map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .filter(|_| pair.iter().all(u8::is_ascii_hexdigit))
                .and_then(|p| u8::from_str_radix(p, 16).ok())
        });
        let bytes: Vec<u8> = bytes.collect::<Option<_>>().ok_or_else(bad)?;
        if hex.len() == 64 { bytes.try_into().map(Self).map_err(|_| bad()) } else { Err(bad()) }
    }
}

/// 客户端所在的机器，写进给 agent 的说明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub os: String,
    pub arch: String,
    pub home: String,
}

/// 客户端做的一件事。路径可以是绝对的、`~/` 开头的，或相对工作目录的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Operation {
    Shell(Shell),
    ReadFile(ReadFile),
    WriteFiles(WriteFiles),
    McpList(McpList),
    McpCall(McpCall),
    ListDir(ListDir),
}

/// 做成了的结果，与 [`Operation`] 一一对应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Done {
    Shell(ShellDone),
    ReadFile(FileChunk),
    WriteFiles,
    McpList(Vec<McpTool>),
    McpCall(McpSaid),
    /// 没有这个目录就是 None
    ListDir(Option<Listing>),
}

/// 哪一种操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Shell,
    ReadFile,
    WriteFiles,
    McpList,
    McpCall,
    ListDir,
}

impl Operation {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Shell(_) => Kind::Shell,
            Self::ReadFile(_) => Kind::ReadFile,
            Self::WriteFiles(_) => Kind::WriteFiles,
            Self::McpList(_) => Kind::McpList,
            Self::McpCall(_) => Kind::McpCall,
            Self::ListDir(_) => Kind::ListDir,
        }
    }
}

impl Done {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Shell(_) => Kind::Shell,
            Self::ReadFile(_) => Kind::ReadFile,
            Self::WriteFiles => Kind::WriteFiles,
            Self::McpList(_) => Kind::McpList,
            Self::McpCall(_) => Kind::McpCall,
            Self::ListDir(_) => Kind::ListDir,
        }
    }
}

/// 一种操作和它的结果类型：提交什么，就只会等到什么。
pub trait Primitive: Into<Operation> + Send + Sync + 'static {
    type Done: Send;
    /// 不是这种操作的结果就是 None。
    fn done(done: Done) -> Option<Self::Done>;
}

impl Primitive for Shell {
    type Done = ShellDone;
    fn done(done: Done) -> Option<ShellDone> {
        if let Done::Shell(done) = done { Some(done) } else { None }
    }
}

impl Primitive for ReadFile {
    type Done = FileChunk;
    fn done(done: Done) -> Option<FileChunk> {
        if let Done::ReadFile(chunk) = done { Some(chunk) } else { None }
    }
}

impl Primitive for WriteFiles {
    type Done = ();
    fn done(done: Done) -> Option<()> {
        matches!(done, Done::WriteFiles).then_some(())
    }
}

impl Primitive for McpList {
    type Done = Vec<McpTool>;
    fn done(done: Done) -> Option<Vec<McpTool>> {
        if let Done::McpList(tools) = done { Some(tools) } else { None }
    }
}

impl Primitive for McpCall {
    type Done = McpSaid;
    fn done(done: Done) -> Option<McpSaid> {
        if let Done::McpCall(said) = done { Some(said) } else { None }
    }
}

impl Primitive for ListDir {
    type Done = Option<Listing>;
    fn done(done: Done) -> Option<Option<Listing>> {
        if let Done::ListDir(listing) = done { Some(listing) } else { None }
    }
}

impl From<Shell> for Operation {
    fn from(op: Shell) -> Self {
        Self::Shell(op)
    }
}

impl From<ReadFile> for Operation {
    fn from(op: ReadFile) -> Self {
        Self::ReadFile(op)
    }
}

impl From<WriteFiles> for Operation {
    fn from(op: WriteFiles) -> Self {
        Self::WriteFiles(op)
    }
}

impl From<McpList> for Operation {
    fn from(op: McpList) -> Self {
        Self::McpList(op)
    }
}

impl From<McpCall> for Operation {
    fn from(op: McpCall) -> Self {
        Self::McpCall(op)
    }
}

impl From<ListDir> for Operation {
    fn from(op: ListDir) -> Self {
        Self::ListDir(op)
    }
}

/// 在工作目录里跑一条命令。前台与后台对客户端没有区别：后台只是服务端不等它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shell {
    pub command: String,
    /// 到时结束整组进程；不给就不限时。断线期间照样计时。
    pub timeout_ms: Option<u64>,
    /// 结果里最多带多少字节的输出，超出的从中间省略。
    pub output_limit: Limit,
    pub streams: Streams,
}

/// 标准输出和标准错误怎么收。落到盘上的和报上来的一样打过码。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Streams {
    /// 合在一起，先后对得上
    Merged,
    /// 分开收
    Apart,
    /// 标准输出完整写进 `output`（写不进就结束命令，算没做成）。标准错误分开收，写进 `errors`，太大就轮换；不给就和标准输出合在一起
    Logged { output: String, errors: Option<String> },
}

/// 读文件的一段字节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFile {
    pub path: String,
    /// 给了就只能读工作目录里这个目录之内的，`path` 相对它；符号链接走到底之后也要在里面。空的是工作目录自己
    #[serde(default)]
    pub within: Option<String>,
    pub offset: u64,
    pub limit: Limit,
}

/// 列一个目录，不往下走。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListDir {
    /// 同 [`ReadFile::within`]，一定要在里面
    pub within: String,
    pub path: String,
}

/// 一次最多列多少项：名字最长时编码后也远小于 [`MAX_MESSAGE`]。
pub const MAX_LISTED: usize = 2000;

/// 写一批文件：先核对全部前提，有一个不符就一个都不写。逐个替换，写到一半机器掉电时可能只写了前几个。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFiles {
    pub files: Vec<WriteFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFile {
    pub path: String,
    pub content: Bytes,
    pub expect: Expect,
}

/// 一个 MCP 进程：经标准输入输出说话，用到时才起，之后留着接着用，很久没人用或客户端退出就结束。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProcess {
    /// 谁在用：各用各的进程
    pub user: String,
    pub command: String,
    /// 参数和环境变量的值里可以写 `${vault:名字}`，换成 `secrets` 里的那个
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// 它有哪些工具。没有副作用，可以重来。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpList {
    pub process: McpProcess,
}

/// 调用它的一个工具。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCall {
    pub process: McpProcess,
    pub tool: String,
    pub arguments: serde_json::Map<String, Value>,
    /// 到时就不等了，并结束那个进程
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    /// 参数的 JSON Schema
    pub parameters: Value,
}

/// MCP 工具的答复。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSaid {
    pub parts: Vec<McpPart>,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpPart {
    Text { text: String },
    Image { media: String, data: Bytes },
}

/// 写之前文件应是什么样。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "sha256", rename_all = "snake_case")]
pub enum Expect {
    Anything,
    Absent,
    Content(Sha256),
}

/// 客户端报上来的结局。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Outcome {
    Done(Done),
    Failed(Failure),
    /// 客户端在执行途中退出过：可能已经生效，崩溃的话命令甚至可能还在跑。没有重新执行。
    Interrupted,
}

/// 没做成。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub effect: Effect,
    pub message: String,
}

/// 没做成的时候已经改动了什么：决定能不能直接重试。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "files", rename_all = "snake_case")]
pub enum Effect {
    /// 什么都没改
    Nothing,
    /// 写好了这些文件（请求里的写法），其余没动
    Wrote(Vec<String>),
    /// 已经动手，改了什么不知道
    Unknown,
}

/// 命令跑过了，不论退出码是什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellDone {
    pub end: ShellEnd,
    pub output: Output,
    /// 标准错误；和标准输出合在一起收的没有
    pub errors: Option<Output>,
}

/// 读到的一段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChunk {
    pub content: Bytes,
    /// 整个文件多大
    pub size: u64,
}

/// 一个目录里有什么：目录在前，各按名字。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub entries: Vec<DirEntry>,
    /// 超过 [`MAX_LISTED`]，没列出来的有多少
    pub omitted: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
    /// Unix 毫秒；不知道就没有
    pub modified: Option<i64>,
}

/// 符号链接算它指的那样东西。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryKind {
    Dir,
    File {
        size: u64,
    },
    /// 命名管道、断了的链接等
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellEnd {
    Exited {
        code: i32,
    },
    /// 被别的什么用信号结束
    Signaled {
        signal: i32,
    },
    TimedOut,
    Canceled,
}

/// 命令的输出（标准输出与标准错误按到达顺序合在一起，secret 已打码）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Output {
    pub head: Bytes,
    /// `head` 与 `tail` 之间省略了多少字节；没有省略时 `tail` 为空。
    pub omitted: u64,
    pub tail: Bytes,
}

/// 注入命令的环境变量。值不进日志。
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secrets(pub BTreeMap<String, String>);

impl Secrets {
    /// 把各个值换成 `[secret:名字]`。值互为前缀、首尾重叠时也不漏。分段来的用客户端的 `Masker`。
    pub fn mask(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut covered = 0;
        for (at, c) in text.char_indices() {
            let here = self.0.iter().filter(|(_, v)| !v.is_empty() && text[at..].starts_with(v.as_str()));
            if let Some((name, value)) = here.max_by_key(|(_, v)| v.len())
                && at + value.len() > covered
            {
                out += &format!("[secret:{name}]");
                covered = at + value.len();
            }
            if at >= covered {
                out.push(c);
            }
        }
        out
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

// ---- 握手：客户端说 Hello，服务端回 Reply，之后才是 ToClient / ToServer ----

/// 客户端连上后的第一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub version: u32,
    pub journal: JournalId,
    pub attempt: Attempt,
    pub machine: Machine,
    /// 接过、还没被确认的执行（在跑的与已结束的）
    pub held: Vec<CallId>,
    /// 记下过的最大序号
    pub last: Seq,
}

impl Hello {
    /// 先只看版本：别的版本的其余字段不一定认得。
    pub fn parse(text: &str) -> serde_json::Result<Result<Self, Refusal>> {
        #[derive(Deserialize)]
        struct Versioned {
            version: u32,
        }
        let Versioned { version } = serde_json::from_str(text)?;
        if version == VERSION {
            serde_json::from_str(text).map(Ok)
        } else {
            Ok(Err(Refusal::Version { client: version }))
        }
    }
}

/// 服务端的第一条。各版本的客户端都要读得懂，所以已有的写法不能改。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    Welcome {
        epoch: Epoch,
    },
    /// 只带说明文字：以后多了新的原因，旧客户端也显示得出来
    Refused {
        message: String,
    },
}

/// 为什么拒绝。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// 两边协议版本不同
    Version { client: u32 },
    /// 更晚的连接已经来过
    Superseded,
    /// 同一个令牌正在另一份安装上用着
    InUse,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version { client } => {
                write!(f, "the server speaks protocol {VERSION}, the client {client}; upgrade the older one")
            }
            Self::Superseded => f.write_str("a newer connection of this client was already there"),
            Self::InUse => f.write_str("this token is in use by another installation; give each machine its own"),
        }
    }
}

/// 服务端 → 客户端，握手之后。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)] // 收到就拆开，不成批留着
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToClient {
    /// 执行。`secrets` 作为环境变量注入并在输出里打码，不落盘。
    Start { call: CallId, seq: Seq, cwd: String, secrets: Secrets, operation: Operation },
    /// 结束它；已结束或不认识的忽略。
    Cancel { call: CallId },
    /// 结局已存进数据库，客户端可以忘掉它。
    Ack { call: CallId },
}

/// 客户端 → 服务端，握手之后。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToServer {
    /// 在跑的命令的新输出，只用于展示，可能丢、可能从中间开始。`from`、`to` 是这段在全部输出里的字节位置。
    Progress { call: CallId, from: u64, to: u64, text: String },
    /// 结局；没收到 [`ToClient::Ack`] 就在下次连上时再发。
    Finished { call: CallId, outcome: Outcome },
}

/// JSON 里写成 base64 的字节。
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({})", self.0.len())
    }
}

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine;
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(text).map(Self).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_and_debug_hides_secrets() {
        let start = ToClient::Start {
            call: CallId::new(),
            seq: Seq(1),
            cwd: "~/w".into(),
            secrets: Secrets(BTreeMap::from([("TOKEN".into(), "hunter2".into())])),
            operation: Operation::WriteFiles(WriteFiles {
                files: vec![WriteFile {
                    path: "a".into(),
                    content: Bytes(vec![0, 255]),
                    expect: Expect::Content(Sha256::of(b"a")),
                }],
            }),
        };
        let json = serde_json::to_string(&start).unwrap();
        assert_eq!(serde_json::from_str::<ToClient>(&json).unwrap(), start);
        assert!(!format!("{start:?}").contains("hunter2"));
        let shell = ShellDone { end: ShellEnd::Exited { code: 1 }, output: Output::default(), errors: None };
        let entry = DirEntry { name: "a".into(), kind: EntryKind::File { size: 1 }, modified: Some(1) };
        for outcome in [
            Outcome::Done(Done::Shell(shell)),
            Outcome::Done(Done::WriteFiles),
            Outcome::Done(Done::ListDir(Some(Listing { entries: vec![entry], omitted: 1 }))),
            Outcome::Done(Done::ListDir(None)),
            Outcome::Failed(Failure { effect: Effect::Wrote(vec!["a".into()]), message: "no".into() }),
            Outcome::Interrupted,
        ] {
            let done = ToServer::Finished { call: CallId::new(), outcome };
            let json = serde_json::to_string(&done).unwrap();
            assert_eq!(serde_json::from_str::<ToServer>(&json).unwrap(), done);
        }
    }

    #[test]
    fn masks_secrets_even_when_they_overlap() {
        let secrets = [("A", "abc"), ("B", "abcd"), ("C", "cde"), ("EMPTY", "")];
        let secrets = Secrets(secrets.map(|(k, v)| (k.to_string(), v.to_string())).into());
        assert_eq!(secrets.mask("x abc 是 abcde y"), "x [secret:A] 是 [secret:B][secret:C] y");
    }

    #[test]
    fn limits_and_hashes_are_checked_when_read() {
        assert!(serde_json::from_str::<Limit>(&MAX_CONTENT.to_string()).is_ok());
        assert!(serde_json::from_str::<Limit>(&(MAX_CONTENT + 1).to_string()).is_err());
        let hash = Sha256::of(b"a");
        let upper = format!("\"{}\"", hash.to_string().to_uppercase());
        assert_eq!(serde_json::from_str::<Sha256>(&upper).unwrap(), hash);
        for bad in ["\"ab\"", "\"+1\"", "\"é\""] {
            assert!(serde_json::from_str::<Sha256>(bad).is_err());
        }
    }

    #[test]
    fn another_version_is_recognized_before_anything_else() {
        let refused = Hello::parse(r#"{"version": 99, "something": "new"}"#).unwrap();
        assert_eq!(refused, Err(Refusal::Version { client: 99 }));
    }
}
