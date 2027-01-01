//! 工作历史和活动回顾。设计见 docs/rewrite.md「工作历史与用量」。
//!
//! 工作历史是 agent 自己记下的做过的事，只能追加。活动回顾不另存，从会话、看板和这里取那一天的；只有失败的运行
//! 在发生时记一笔，因为重试之后会话里就看不出来了。

mod overview;
mod page;
mod read;
mod store;
pub mod tools;

use anyhow::Result;
use jiff::civil::Date;
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::agents::AgentId;
use crate::board::Board;
use crate::calendar::Calendar;
use crate::db::{After, Db, now};
use crate::refuse;
use crate::sessions::{self, Ended, SessionId, Watcher};
pub use store::{SCHEMA, add_failure, restore};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize, JsonSchema, ts_rs::TS,
)]
#[serde(rename_all = "snake_case")]
pub enum Importance {
    /// 日常
    #[default]
    Routine,
    /// 值得注意
    Notable,
    /// 重大：决定、事故、里程碑
    Major,
}

impl Importance {
    const ALL: [Self; 3] = [Self::Routine, Self::Notable, Self::Major];

    /// 存库的写法，越大越重要。
    fn level(self) -> i64 {
        match self {
            Self::Routine => 1,
            Self::Notable => 2,
            Self::Major => 3,
        }
    }

    pub fn of(level: i64) -> Result<Self> {
        let found = Self::ALL.into_iter().find(|i| i.level() == level);
        found.ok_or_else(|| anyhow::anyhow!("unknown importance {level}"))
    }
}

/// 要记的一件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct New {
    /// 哪天做的，不是哪天记的
    pub day: Date,
    pub title: String,
    pub summary: String,
    /// issue 号、会话编号、提交等
    pub refs: Vec<String>,
    pub importance: Importance,
}

/// 记下的一件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: i64,
    pub agent: AgentId,
    pub new: New,
    /// 在哪个会话里记的，可能已经删除
    pub session: Option<SessionId>,
    /// 什么时候记的，Unix 毫秒
    pub at: i64,
}

/// 要哪些。有关键字按相关度，没有就按日期从新到旧。
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// 空白分开的关键字，都要出现
    pub text: Option<String>,
    pub agent: Option<AgentId>,
    /// 都含当天
    pub since: Option<Date>,
    pub until: Option<Date>,
    /// 至少这么重要
    pub importance: Importance,
    pub limit: usize,
}

/// 失败了的一次运行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub agent: AgentId,
    pub session: SessionId,
    pub error: String,
    pub at: i64,
}

#[derive(Clone)]
pub struct History {
    db: Db,
    board: Board,
    pub calendar: Calendar,
}

/// 标题、摘要最多多少字，引用最多几个。
const TITLE: usize = 200;
const SUMMARY: usize = 4000;
const REFS: usize = 50;

impl History {
    pub fn new(db: Db, board: Board, calendar: Calendar) -> Self {
        Self { db, board, calendar }
    }

    /// 有一件不成立就全都不记。返回各自的编号。
    pub fn append(&self, tx: &Transaction, agent: AgentId, session: SessionId, all: &[New]) -> Result<Vec<i64>> {
        if all.is_empty() {
            refuse!("至少要有一条");
        }
        let today = self.calendar.today();
        let append = |(n, new): (usize, &New)| {
            let (n, New { day, title, summary, refs, .. }) = (n + 1, new);
            if *day > today {
                refuse!("第 {n} 条的 day {day} 还没到，今天是 {today}");
            }
            if title.trim().is_empty() || title.contains('\n') || title.chars().count() > TITLE {
                refuse!("第 {n} 条的 title 要有 1 到 {TITLE} 个字，写成一行");
            }
            if summary.trim().is_empty() || summary.chars().count() > SUMMARY {
                refuse!("第 {n} 条的 summary 要有 1 到 {SUMMARY} 个字");
            }
            if refs.len() > REFS || refs.iter().any(|r| r.trim().is_empty() || r.chars().count() > TITLE) {
                refuse!("第 {n} 条的 refs 最多 {REFS} 个，每个 1 到 {TITLE} 个字");
            }
            store::append(tx, agent, session, new)
        };
        all.iter().enumerate().map(append).collect()
    }

    pub fn search(&self, tx: &Transaction, query: &Query) -> Result<Vec<Entry>> {
        store::search(tx, query)
    }

    /// 记过历史的全部 agent，包括已经删除的。
    pub fn agents(&self, tx: &Transaction) -> Result<Vec<AgentId>> {
        store::agents(tx)
    }
}

impl Watcher for History {
    fn ended(&self, tx: &Transaction, session: SessionId, end: &Ended) -> Result<After> {
        match end {
            Ended::Finished => {}
            Ended::Failed(error) => {
                let agent = sessions::activity::agent(tx, session)?;
                store::add_failure(tx, &Failure { agent, session, error: error.clone(), at: now() })?;
            }
        }
        Ok(After::default())
    }
}
