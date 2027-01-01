//! 服务端与客户端之间的执行协议。设计与不变量见 docs/rewrite.md「执行协议」。
//!
//! 客户端只提供几个原语（跑命令、读一段文件、按前提写一批文件）；行号、唯一匹配、给模型看的格式都在服务端算，
//! 所以工具怎么变，客户端一般不用升级。

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// 协议版本：两边不同就拒绝连接。
pub const VERSION: u32 = 1;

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
}

/// 在工作目录里跑一条命令。前台与后台对客户端没有区别：后台只是服务端不等它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shell {
    pub command: String,
    /// 到时结束整组进程；不给就不限时。断线期间照样计时。
    pub timeout_ms: Option<u64>,
    /// 结果里最多带多少字节的输出，超出的从中间省略。
    pub output_limit: usize,
    /// 完整输出另写进这个文件。
    pub log: Option<String>,
}

/// 读文件的一段字节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFile {
    pub path: String,
    pub offset: u64,
    /// 最多 [`MAX_CONTENT`]。
    pub limit: usize,
}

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

/// 写之前文件应是什么样。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "sha256", rename_all = "snake_case")]
pub enum Expect {
    Anything,
    Absent,
    /// 内容的 sha256（小写十六进制）
    Content(String),
}

/// 一次执行的结局。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    Shell {
        end: ShellEnd,
        output: Output,
    },
    File {
        content: Bytes,
        size: u64,
    },
    Written,
    /// 没做成；留下了部分改动的话 `message` 里写明。
    Failed {
        message: String,
    },
    /// 客户端在执行途中退出过：可能已经生效，崩溃的话命令甚至可能还在跑。没有重新执行。
    Interrupted,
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

/// 服务端 → 客户端。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToClient {
    /// 回应 [`ToServer::Hello`]。
    Welcome { epoch: Epoch },
    /// 执行。`secrets` 作为环境变量注入并在输出里打码，不落盘。
    Start { call: CallId, seq: Seq, cwd: String, secrets: BTreeMap<String, String>, operation: Operation },
    /// 结束它；已结束或不认识的忽略。
    Cancel { call: CallId },
    /// 结局已存进数据库，客户端可以忘掉它。
    Ack { call: CallId },
}

// 手写 Debug：secret 的值不能进日志
impl fmt::Debug for ToClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Welcome { epoch } => write!(f, "Welcome({})", epoch.0),
            Self::Start { call, .. } => write!(f, "Start({call})"),
            Self::Cancel { call } => write!(f, "Cancel({call})"),
            Self::Ack { call } => write!(f, "Ack({call})"),
        }
    }
}

/// 客户端 → 服务端。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToServer {
    /// 每次连上的第一条。`held`：接过、还没被确认的执行（在跑的与已结束的）；`last`：记下过的最大序号。
    Hello { version: u32, journal: JournalId, attempt: Attempt, machine: Machine, held: Vec<CallId>, last: Seq },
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
            secrets: BTreeMap::from([("TOKEN".into(), "hunter2".into())]),
            operation: Operation::WriteFiles(WriteFiles {
                files: vec![WriteFile {
                    path: "a".into(),
                    content: Bytes(vec![0, 255]),
                    expect: Expect::Content("ab".into()),
                }],
            }),
        };
        let json = serde_json::to_string(&start).unwrap();
        assert_eq!(serde_json::from_str::<ToClient>(&json).unwrap(), start);
        assert!(!format!("{start:?}").contains("hunter2"));
        let done = ToServer::Finished {
            call: CallId::new(),
            outcome: Outcome::Shell { end: ShellEnd::Exited { code: 1 }, output: Output::default() },
        };
        let json = serde_json::to_string(&done).unwrap();
        assert_eq!(serde_json::from_str::<ToServer>(&json).unwrap(), done);
    }
}
