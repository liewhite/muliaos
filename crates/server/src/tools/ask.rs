//! 一次调用要等别人答复才能往下做。答复来了，同一个工具带着它再准备一遍（[`super::Context::answer`]）。

use muliao_protocol::Sha256;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::Output;
use crate::refuse;
use crate::sessions::SessionId;
use crate::signing::{Identity, Row, Signable};
use crate::vault::{Locked, PasskeyBox, Usage};

/// 在等谁答复什么。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ask {
    /// 请用户处理
    User { card: Card },
    /// 等一个 thread 做完
    Thread { session: SessionId, agent: String, name: String },
}

/// 给用户处理的一张卡。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Card {
    /// 选择题
    Questions { questions: Vec<Question> },
    /// 准不准做这件事；用户可以选以后一样的都准
    Approval { title: String, what: String },
    /// 填一个 secret 的值，直接存进 vault
    Secret {
        name: String,
        description: String,
        usage: Usage,
        /// 已经有这个，填了就换掉；原来是这样的
        replaces: Option<Replaced>,
    },
    /// 用 passkey 解开几个 secret，给这件事用。也就是准许了它
    Unlock { title: String, what: String, secrets: Vec<Locked> },
    /// 用 passkey 锁着的私钥签名，在浏览器里签
    Sign {
        key: String,
        signer: Identity,
        title: String,
        /// 签的是什么，从内容本身解出来的
        rows: Vec<Row>,
        sealed: PasskeyBox,
        #[ts(skip)]
        content: Box<Signable>,
    },
}

/// 要换掉的那个 secret 原来怎么锁、给谁用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(rename = "SecretReplaced")]
pub struct Replaced {
    pub usage: Usage,
    /// 由用户的 passkey 锁着
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// 完整的问题
    pub question: String,
    /// 很短的标签，如「时间范围」
    pub header: String,
    /// 2–6 个选项；用户总能选「其他」自己写，不要自己加「其他」
    pub options: Vec<Choice>,
    /// 可多选
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    /// 按钮上的短文字
    pub label: String,
    /// 选它意味着什么（不明显时写）
    #[serde(default)]
    pub description: String,
}

/// 答复。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    /// `card`：答的是哪张，重新准备时看问的和现在要做的是不是同一件事
    User {
        card: Card,
        reply: CardReply,
    },
    Thread {
        output: Output,
    },
}

/// 用户怎么处理的。保密的值不在里面。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CardReply {
    /// 每个问题选了什么，或自己写的
    Chosen { answers: Vec<Vec<String>> },
    /// `always`：以后一样的都不再问
    Approved { always: bool },
    /// 不准、不提供、不想答；可以说为什么
    Declined { reason: String },
    /// 值已经存进 vault
    Filled,
    /// 解开的值在 vault 的内存里，用这个编号取
    Unlocked { lease: uuid::Uuid },
    /// 签好的结果
    Signed { output: String },
}

impl Card {
    /// 认这张卡的记号。同一个调用可以先后出几张不同的卡，答复要带着它看到的那张的。
    pub fn mark(&self) -> String {
        Sha256::of(serde_json::to_string(self).expect("a card was stored as json").as_bytes()).to_string()
    }

    /// 请用户准许的是哪件事。
    pub fn deed(&self) -> Option<(&String, &String)> {
        match self {
            Self::Approval { title, what } | Self::Unlock { title, what, .. } => Some((title, what)),
            Self::Questions { .. } | Self::Secret { .. } | Self::Sign { .. } => None,
        }
    }

    /// 一句话：要用户做什么。
    pub fn gist(&self) -> String {
        match self {
            Self::Questions { questions } => {
                questions.iter().map(|q| q.question.as_str()).collect::<Vec<_>>().join("\n")
            }
            Self::Approval { title, .. } | Self::Unlock { title, .. } => title.clone(),
            Self::Secret { name, description, .. } => format!("填写 secret {name}：{description}"),
            Self::Sign { title, key, .. } => format!("{title}（{key}）"),
        }
    }

    /// 这份答复答的是不是这张卡。
    pub fn check(&self, reply: &CardReply) -> anyhow::Result<()> {
        match (self, reply) {
            (_, CardReply::Declined { .. })
            | (Self::Approval { .. }, CardReply::Approved { .. })
            | (Self::Secret { .. }, CardReply::Filled)
            | (Self::Unlock { .. }, CardReply::Unlocked { .. })
            | (Self::Sign { .. }, CardReply::Signed { .. }) => Ok(()),
            (Self::Questions { questions }, CardReply::Chosen { answers }) => {
                if answers.len() != questions.len() || answers.iter().any(|a| a.iter().all(|s| s.trim().is_empty())) {
                    refuse!("每个问题都要答");
                }
                Ok(())
            }
            (
                Self::Questions { .. }
                | Self::Approval { .. }
                | Self::Secret { .. }
                | Self::Unlock { .. }
                | Self::Sign { .. },
                CardReply::Chosen { .. }
                | CardReply::Approved { .. }
                | CardReply::Filled
                | CardReply::Unlocked { .. }
                | CardReply::Signed { .. },
            ) => refuse!("答复和问的对不上，刷新页面再看"),
        }
    }
}
