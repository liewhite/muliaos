//! 通知：告诉用户一件事，点开去哪，看过没有；并推到他的各台设备（[`push`]）。设计见 docs/rewrite.md「通知」。
//!
//! 在会话之上、看板和触发器之下：会话歇下时来告诉它（[`Watcher`]），别的领域在自己的事务里 [`Notices::send`]。

mod push;
mod store;
mod tool;

use std::sync::Arc;

use anyhow::Result;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::agents;
use crate::db::{After, Db};
use crate::sessions::{self, Ended, LastRun, SessionId, Watcher};
use crate::text;
use crate::tools::Card;
pub use push::{Device, Settings, release_login, restore_key};
pub use store::{SCHEMA, restore};
pub use tool::notify_user;

/// 点开去哪个页面；打开了那个页面，指向它的通知就都算看过了。要存库并按写法查，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Target {
    Session(#[ts(type = "string")] SessionId),
    /// 看板和触发器在通知之上，所以这里只有编号，没有它们的类型
    Issue(#[ts(type = "number")] i64),
    Trigger(#[ts(type = "string")] Uuid),
    /// 通知页自己
    Inbox,
}

/// 要告诉用户的一件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    pub target: Target,
    /// 请他审核 `target` 这个 issue：横幅上就能通过或打回
    pub review: bool,
}

/// 收件箱里的一条。
#[derive(Debug, Clone)]
pub struct Received {
    pub id: i64,
    /// Unix 毫秒
    pub at: i64,
    pub unread: bool,
    pub notice: Notice,
}

/// 标题、正文最多多少字。推送服务只收 4 KB，中文一个字三字节；全文在点开的页面上。
const TITLE: usize = 120;
const BODY: usize = 600;

/// 在等用户处理的事，各在哪一页：也算进角标。
pub type Todos = fn(&Transaction) -> Result<Vec<Target>>;

#[derive(Clone)]
pub struct Notices(Arc<Inner>);

struct Inner {
    db: Db,
    todos: Todos,
    /// 没有配置推送就没有
    push: Option<push::Push>,
}

impl Notices {
    /// 推送要等 [`Self::start`]。`http`：经它出去。
    pub fn new(db: Db, settings: Option<Settings>, http: reqwest::Client, todos: Todos) -> Self {
        Self(Arc::new(Inner { db, todos, push: settings.map(|settings| push::Push::new(settings, http)) }))
    }

    /// 开始推送，接着送上次没送到的。要在 tokio 里调，只能一次。
    pub fn start(&self) {
        if self.0.push.is_some() {
            tokio::spawn(self.clone().deliver());
        }
    }

    /// 在调用方的事务里发一条：记下了就一定会推。太长的截断。
    pub fn send(&self, tx: &Transaction, notice: Notice) -> Result<After> {
        let notice = Notice {
            title: text::clip(&text::title(&notice.title), TITLE),
            body: text::clip(notice.body.trim(), BODY),
            ..notice
        };
        let id = store::insert(tx, &notice)?;
        let Some(push) = &self.0.push else { return Ok(After::default()) };
        store::enqueue(tx, id)?;
        Ok(push.wake())
    }

    /// 最近的，新的在前。
    pub fn recent(&self, tx: &Transaction, limit: usize) -> Result<Vec<Received>> {
        store::recent(tx, limit)
    }

    /// 有未读通知指向的。会话、issue 在这里面就是未读。
    pub fn unread(&self, tx: &Transaction) -> Result<Vec<Target>> {
        store::unread(tx)
    }

    /// 角标上的数。
    pub fn badge(&self, tx: &Transaction) -> Result<i64> {
        let unread = store::unread(tx)?;
        // 出卡时已经发过通知，没看过的算在未读里
        let more = (self.0.todos)(tx)?.into_iter().filter(|target| !unread.contains(target)).count();
        Ok(store::count_unread(tx)? + more as i64)
    }

    /// 用户打开了这个页面。还没推出去的也不用推了。
    pub fn read(&self, tx: &Transaction, target: &Target) -> Result<()> {
        store::read(tx, target)
    }

    /// 编号不大于它的都看过了。
    pub fn read_through(&self, tx: &Transaction, id: i64) -> Result<()> {
        store::read_through(tx, id)
    }
}

/// 这个页面没有了，指向它的通知一起删掉。
pub fn forget(tx: &Transaction, target: &Target) -> Result<()> {
    store::forget(tx, target)
}

impl Watcher for Notices {
    /// 失败了总要告诉用户；做完了只在他等着回答时说。
    fn ended(&self, tx: &Transaction, session: SessionId, end: &Ended) -> Result<After> {
        let LastRun { agent, first, awaited, reported, answer } = sessions::last_run(tx, session)?;
        let (suffix, body) = match end {
            // 交给它活的会话会知道，由那边处理
            Ended::Failed(_) if reported && !awaited => return Ok(After::default()),
            Ended::Failed(error) => (" 运行失败", error.clone()),
            Ended::Finished if awaited => ("", answer),
            Ended::Finished => return Ok(After::default()),
        };
        let name = agents::get(tx, agent)?.config.name;
        let title = format!("{name} · {}{suffix}", text::title(&first));
        self.send(tx, Notice { title, body, target: Target::Session(session), review: false })
    }

    /// 出了一张卡等他处理。
    fn asked(&self, tx: &Transaction, session: SessionId, card: &Card) -> Result<After> {
        let name = agents::get(tx, sessions::last_run(tx, session)?.agent)?.config.name;
        let notice = Notice {
            title: format!("{name} 在等你"),
            body: card.gist(),
            target: Target::Session(session),
            review: false,
        };
        self.send(tx, notice)
    }

    fn removed(&self, tx: &Transaction, session: SessionId) -> Result<()> {
        forget(tx, &Target::Session(session))
    }
}
