//! agent 写的网页：工作目录里的 `site/<页面>/index.html` 和它旁边的文件。
//!
//! 页面在与界面隔离的环境里跑，拿不到登录 cookie，所以凭链接里的签名访问：签的是哪个 agent、哪个页面、到什么时候，
//! 页面里的相对地址沿用同一个前缀。服务端不记发出过哪些链接，到期之前不能单独作废。

use anyhow::Result;
use futures_util::future::join_all;
use hmac::{Hmac, Mac};
use muliao_protocol::{DirEntry, EntryKind};
use rusqlite::Transaction;
use sha2::Sha256;

use crate::agents::{self, AgentId};
use crate::db::{Db, now};
use crate::execution::Execution;
use crate::workspace::browse::{BrowseError, Tree};

pub const SCHEMA: crate::db::Schema = crate::db::Schema { domain: "sites", steps: &[include_str!("schema.sql")] };

/// 工作目录里放页面的目录。
const DIR: &str = "site";
const INDEX: &str = "index.html";

/// 哪个 agent 的哪个页面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    agent: AgentId,
    name: String,
}

impl Site {
    /// 名字是 `site` 里的一个目录名，别的都不是页面。
    pub fn new(agent: AgentId, name: String) -> Option<Self> {
        let valid = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0']);
        valid.then_some(Self { agent, name })
    }

    pub fn agent(&self) -> AgentId {
        self.agent
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// 链接到什么时候为止。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    Forever,
    /// Unix 秒
    At(i64),
}

/// 链接里的一段，证明可以看这个页面：`<到期秒或 forever>.<签名>`。
pub struct Ticket(pub String);

/// 一个写好了的页面。
pub struct Found {
    pub site: Site,
    /// index.html 最后改动的时间，Unix 毫秒
    pub modified: Option<i64>,
}

#[derive(Clone)]
pub struct Sites {
    db: Db,
    execution: Execution,
}

impl Sites {
    pub fn new(db: Db, execution: Execution) -> Self {
        Self { db, execution }
    }

    /// 每个没归档的 agent 有哪些页面，或者为什么看不到。
    pub async fn all(&self) -> Result<Vec<(agents::Agent, Result<Vec<Found>, BrowseError>)>> {
        let agents = self.db.read(agents::all).await?.into_iter().filter(|a| !a.archived);
        let look = |agent: agents::Agent| async move {
            let found = self.of(agent.id).await;
            (agent, found)
        };
        Ok(join_all(agents.map(look)).await)
    }

    async fn of(&self, agent: AgentId) -> Result<Vec<Found>, BrowseError> {
        let tree = Tree::open(&self.db, &self.execution, agent, DIR.into()).await?;
        let Some(dirs) = tree.list("").await? else { return Ok(Vec::new()) };
        let sites =
            dirs.entries.into_iter().filter(|e| e.kind == EntryKind::Dir).filter_map(|e| Site::new(agent, e.name));
        let look = async |site: Site| -> Result<Option<Found>, BrowseError> {
            let files = match tree.list(&site.name).await {
                Ok(files) => files.map(|f| f.entries).unwrap_or_default(),
                // 比如指到外面去的链接：它不是页面，不耽误别的
                Err(BrowseError::Refused(_)) => Vec::new(),
                Err(e @ (BrowseError::Offline(_) | BrowseError::Internal(_))) => return Err(e),
            };
            let is_index = |e: &DirEntry| e.name == INDEX && matches!(e.kind, EntryKind::File { .. });
            Ok(files.into_iter().find(is_index).map(|index| Found { site, modified: index.modified }))
        };
        join_all(sites.map(look)).await.into_iter().filter_map(Result::transpose).collect()
    }

    pub async fn sign(&self, site: &Site, until: Until) -> Result<Ticket> {
        let (site, key) = (site.clone(), self.db.read(key).await?);
        let end = match until {
            Until::Forever => "forever".to_string(),
            Until::At(seconds) => seconds.to_string(),
        };
        let signature: String =
            mac(&key, &site, until)?.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        Ok(Ticket(format!("{end}.{signature}")))
    }

    /// 凭链接打开页面所在的目录；签名不对或过期了就是 None。归档的 agent 的页面不给看。
    pub async fn open(&self, site: &Site, ticket: &Ticket) -> Result<Option<Tree>, BrowseError> {
        let key = self.db.read(key).await?;
        if !is_valid(&key, site, ticket, now() / 1000)? {
            return Ok(None);
        }
        let agent = site.agent;
        if self.db.read(move |tx| agents::get(tx, agent)).await?.archived {
            return Err(BrowseError::Refused("它的 agent 已经归档".into()));
        }
        let within = format!("{DIR}/{}", site.name);
        Tree::open(&self.db, &self.execution, site.agent, within).await.map(Some)
    }
}

fn key(tx: &Transaction) -> Result<Vec<u8>> {
    Ok(tx.query_row("SELECT value FROM site_key", [], |r| r.get(0))?)
}

fn mac(key: &[u8], Site { agent, name }: &Site, until: Until) -> Result<Hmac<Sha256>> {
    let until = match until {
        Until::Forever => None,
        Until::At(seconds) => Some(seconds),
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(key)?;
    // JSON 分得清各段，拼法不同就一定不同
    mac.update(&serde_json::to_vec(&(agent, name, until))?);
    Ok(mac)
}

fn is_valid(key: &[u8], site: &Site, Ticket(ticket): &Ticket, now: i64) -> Result<bool> {
    let Some((end, signature)) = ticket.split_once('.') else { return Ok(false) };
    let until = match (end, end.parse()) {
        ("forever", _) => Until::Forever,
        (_, Ok(seconds)) => Until::At(seconds),
        (_, Err(_)) => return Ok(false),
    };
    let digits = signature.as_bytes().chunks(2).map(|pair| {
        std::str::from_utf8(pair).ok().filter(|p| p.len() == 2).and_then(|p| u8::from_str_radix(p, 16).ok())
    });
    let Some(signature) = digits.collect::<Option<Vec<u8>>>() else { return Ok(false) };
    let in_time = match until {
        Until::Forever => true,
        Until::At(seconds) => now < seconds,
    };
    Ok(in_time && mac(key, site, until)?.verify_slice(&signature).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_opens_one_page_until_its_time() {
        let site = |agent, name: &str| Site::new(agent, name.into()).unwrap();
        let (one, other) = (AgentId::new(), AgentId::new());
        let signed = |site: &Site, until, end: &str| {
            let signature = mac(b"key", site, until).unwrap().finalize().into_bytes();
            Ticket(format!("{end}.{}", signature.iter().map(|b| format!("{b:02x}")).collect::<String>()))
        };
        let page = site(one, "a");
        let valid = |key: &[u8], site: &Site, ticket: &Ticket, now| is_valid(key, site, ticket, now).unwrap();
        let hour = signed(&page, Until::At(100), "100");
        assert!(valid(b"key", &page, &hour, 99) && !valid(b"key", &page, &hour, 100));
        assert!(!valid(b"another", &page, &hour, 0), "another key");
        assert!(!valid(b"key", &site(other, "a"), &hour, 0) && !valid(b"key", &site(one, "b"), &hour, 0));
        // 改不了到期的时刻
        assert!(!valid(b"key", &page, &signed(&page, Until::At(100), "999"), 0));
        assert!(!valid(b"key", &page, &signed(&page, Until::At(100), "forever"), 0));
        assert!(valid(b"key", &page, &signed(&page, Until::Forever, "forever"), i64::MAX));
        for bad in ["", "forever", "forever.", "forever.é", "forever.0", "x.00", "100.+1"] {
            assert!(!valid(b"key", &page, &Ticket(bad.into()), 0), "{bad}");
        }
        assert!(Site::new(one, "..".into()).is_none() && Site::new(one, "a/b".into()).is_none());
    }
}
