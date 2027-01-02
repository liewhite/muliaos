//! secret：值加密存在库里，派发命令的那一刻才取出来，作为环境变量交给客户端。
//!
//! 三种存法（[`Value`]）：主密钥加密的，服务端随时能解开；用户的 passkey 加密的，只有用户在浏览器里能解开，
//! 解开的值只留在内存里（[`lease`]）；不保密的存明文。密钥对还可以只能签名，私钥谁也拿不到。
//!
//! 保密的值只从 [`Value`] 和 [`Vault::unlock`] 进、从 [`SecretSource::reveal`] 出，不进日志和报错。

mod lease;
pub mod tools;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use fernet::Fernet;
use muliao_protocol::Secrets;
use rusqlite::{OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use self::lease::Leases;
use crate::agents::access::{Action, Asset, Kind, Permissions, in_use};
use crate::agents::{self, AgentId};
use crate::db::Db;
use crate::execution::{Reveal, RevealError, SecretRef, SecretSource};
use crate::refuse;
use crate::refused::{self, Refused};
use crate::sessions::Asked;
use crate::signing::{Algorithm, Identity, Key, Signable, ssh};
use crate::tools::{Answer, Ask, Card, CardReply, Plan, Problem, Replaced, rejected};

pub const SCHEMA: crate::db::Schema =
    crate::db::Schema { domain: "vault", steps: &[include_str!("schema.sql"), include_str!("2-locks.sql")] };

/// 配置文件的 `[vault]`。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// 主密钥：URL-safe base64 的 32 字节（Fernet 密钥）
    key: String,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Settings(***)")
    }
}

/// 新生成一个主密钥。
pub fn new_key() -> String {
    Fernet::generate_key()
}

/// 能注入到哪里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename = "SecretUsage")]
pub enum Usage {
    /// 任意命令
    Shell,
    /// 只给 skill 脚本和 MCP server，不能注入 agent 自己写的命令
    Scripts,
    /// 哪里都不能，只能用来签名
    Sign,
}

impl Usage {
    fn label(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Scripts => "scripts",
            Self::Sign => "sign",
        }
    }
}

impl std::str::FromStr for Usage {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "shell" => Ok(Self::Shell),
            "scripts" => Ok(Self::Scripts),
            "sign" => Ok(Self::Sign),
            _ => Err(format!("the usage is shell, scripts or sign, not {s}")),
        }
    }
}

/// 这次拿去干什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// agent 自己写的命令
    Command,
    /// skill 里的脚本
    Script,
    /// 连 MCP server
    Mcp,
}

/// 用户的 passkey 加密的值（AES-GCM），只有那把 passkey 在它的域名下能解开。
///
/// 附加数据是 secret 名；只能签名的是 `signing:<算法>:<名>`，所以按取明文的办法解不开它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct PasskeyBox {
    /// 绑在哪个域名上
    pub rp: String,
    /// 哪把 passkey（base64url）
    pub credential: String,
    /// base64
    pub iv: String,
    /// base64
    pub ciphertext: String,
}

/// 一个新的值，也就定了怎么存。
#[derive(Clone, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(rename = "SecretValue")]
pub enum Value {
    /// 服务端用主密钥加密。是密钥对就说明算法，由服务端读懂它
    Server { text: String, algorithm: Option<Algorithm> },
    /// 浏览器里已经用 passkey 加密好；是密钥对就带着公开身份
    Passkey { sealed: PasskeyBox, identity: Option<Identity> },
    /// 不保密的，存明文
    Plain { text: String },
}

impl Value {
    /// 一段文字，服务端加密。
    pub fn text(text: impl Into<String>) -> Self {
        Self::Server { text: text.into(), algorithm: None }
    }
}

/// 要存的一个 secret。
pub struct Secret {
    /// 也是注入时的环境变量名
    pub name: String,
    /// 新建时归谁；没有就是平台的
    pub owner: Option<AgentId>,
    pub description: String,
    pub usage: Usage,
    pub value: Value,
}

/// 库里存的值。
enum Stored {
    Server(String),
    Passkey(PasskeyBox),
    Plain(String),
}

/// 库里的一个。
struct Entry {
    asset: Asset,
    description: String,
    usage: Usage,
    stored: Stored,
    identity: Option<Identity>,
}

/// [`SecretRef`] 里写的。
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Ticket {
    /// 准许谁、为了什么、用哪个；`lease`：用户解开的那一份
    Secret { agent: AgentId, purpose: Purpose, name: String, lease: Option<Uuid> },
    /// 给 SSH 证书配的临时钥匙
    SshKey { nonce: [u8; 32] },
}

/// 要用户先解开的一个。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Locked {
    pub name: String,
    pub sealed: PasskeyBox,
}

enum Issued {
    Ready(BTreeMap<String, SecretRef>),
    /// 这些还没解开
    Locked(Vec<Locked>),
}

/// 请用户准许的一件事。同样的 `title` 和 `what` 就是同一件事。
pub struct Deed {
    pub title: String,
    /// 完整地说明要做什么
    pub what: String,
    /// 不需要解开什么，也要用户批准
    pub approval: bool,
}

pub enum Obtained {
    /// 可以做了。`always`：用户说以后一样的都准
    Ready { secrets: BTreeMap<String, SecretRef>, always: bool },
    /// 先问用户
    Ask(Plan),
}

pub enum Signing {
    /// 签好的结果
    Done(String),
    /// 先请用户签
    Ask(Plan),
}

#[derive(Clone)]
pub struct Vault {
    db: Db,
    key: Arc<Fernet>,
    /// 派生临时钥匙用的，从主密钥来
    seed: Arc<[u8]>,
    leases: Leases,
}

/// 用户最多能一次准许多久。
const LONGEST: u32 = 24 * 60;

impl Vault {
    /// 主密钥不对就是错误：已有的一个都解不开。
    pub async fn open(db: Db, Settings { key }: Settings) -> Result<Self> {
        let seed = key.trim().as_bytes().into();
        let key =
            Arc::new(Fernet::new(&key).context("vault.key is not a Fernet key; make one with `muliao-server key`")?);
        let all = |tx: &Transaction| {
            let mut stmt = tx.prepare("SELECT sealed FROM secret WHERE lock = 'server'")?;
            Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
        };
        let all = db.read(all).await?;
        ensure!(
            all.is_empty() || all.iter().any(|sealed| key.decrypt(sealed).is_ok()),
            "vault.key is wrong: it opens none of the {} secrets",
            all.len()
        );
        Ok(Self { db, key, seed, leases: Leases::default() })
    }

    /// 新建，或换掉已有的（归属不变）。
    pub async fn put(&self, secret: Secret) -> Result<()> {
        let me = self.clone();
        self.db.write(move |tx| me.save(tx, secret)).await
    }

    /// 同 [`Self::put`]，在调用方的事务里。
    pub fn save(&self, tx: &Transaction, Secret { name, owner, description, usage, value }: Secret) -> Result<()> {
        check_name(&name)?;
        let (stored, identity) = match value {
            Value::Server { text, algorithm } => {
                let text = injectable(text)?;
                let identity = algorithm.map(|a| Key::read(a, &text).map(|key| key.identity())).transpose();
                (Stored::Server(self.key.encrypt(text.as_bytes())), identity.map_err(Refused)?)
            }
            Value::Passkey { sealed, identity } => {
                let identity = identity.map(|i| Identity::parse(i.algorithm, &i.address)).transpose();
                (Stored::Passkey(sealed), identity.map_err(Refused)?)
            }
            Value::Plain { text } => (Stored::Plain(injectable(text)?), None),
        };
        if usage == Usage::Sign && identity.is_none() {
            refuse!("只能签名的要是密钥对");
        }
        if let Some(owner) = owner {
            agents::get(tx, owner)?;
        }
        let (lock, sealed) = match stored {
            Stored::Server(sealed) => ("server", sealed),
            Stored::Passkey(sealed) => ("passkey", serde_json::to_string(&sealed)?),
            Stored::Plain(text) => ("plain", text),
        };
        let (algorithm, address) = identity.map(|i| (i.algorithm.label(), i.address)).unzip();
        tx.execute(
            "INSERT INTO secret (name, owner, description, usage, lock, sealed, algorithm, address)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (name) DO UPDATE SET description = ?3, usage = ?4, lock = ?5, sealed = ?6, algorithm = ?7, address = ?8",
            (&name, owner.map(|id| id.to_string()), description.trim(), usage.label(), lock, sealed, algorithm, address),
        )?;
        self.leases.forget(&name);
        Ok(())
    }

    /// 签发一组引用，键是环境变量名。现在就用不了的当场拒绝，包括要用户先解开的；派发时还会再核对一次。
    pub async fn issue(
        &self,
        agent: AgentId,
        names: Vec<String>,
        purpose: Purpose,
    ) -> Result<BTreeMap<String, SecretRef>> {
        let me = self.clone();
        self.db.read(move |tx| me.issue_in(tx, agent, names, purpose)).await
    }

    /// 同 [`Self::issue`]，在调用方的事务里。
    pub fn issue_in(
        &self,
        tx: &Transaction,
        agent: AgentId,
        names: Vec<String>,
        purpose: Purpose,
    ) -> Result<BTreeMap<String, SecretRef>> {
        match self.attempt(tx, agent, names, purpose, None)? {
            Issued::Ready(secrets) => Ok(secrets),
            Issued::Locked(locked) => {
                let names: Vec<_> = locked.into_iter().map(|l| l.name).collect();
                refuse!(
                    "secret {} 由用户的 passkey 锁着，这里没法当场请用户解开：请用户在「AI 资源」里打开它，先准许你用一段时间",
                    names.join("、")
                )
            }
        }
    }

    fn attempt(
        &self,
        tx: &Transaction,
        agent: AgentId,
        names: Vec<String>,
        purpose: Purpose,
        mine: Option<Uuid>,
    ) -> Result<Issued> {
        let me = agents::permissions(tx, agent)?;
        let (mut ready, mut locked) = (BTreeMap::new(), Vec::new());
        for name in names {
            let lease = match injected(tx, &me, &name, purpose)? {
                Stored::Server(_) | Stored::Plain(_) => None,
                Stored::Passkey(sealed) => match self.leases.holding(agent, &name, mine) {
                    Some(lease) => Some(lease),
                    None => {
                        locked.push(Locked { name, sealed });
                        continue;
                    }
                },
            };
            let ticket = Ticket::Secret { agent, purpose, name: name.clone(), lease };
            ready.insert(name, SecretRef(serde_json::to_string(&ticket)?));
        }
        Ok(if locked.is_empty() { Issued::Ready(ready) } else { Issued::Locked(locked) })
    }

    /// 为会话里的一次调用要一组 secret：要用户解开或批准的，先问用户。解开就是批准。
    pub async fn obtain(
        &self,
        context: &crate::tools::Context,
        names: Vec<String>,
        purpose: Purpose,
        Deed { title, what, approval }: Deed,
    ) -> Result<Obtained, Problem> {
        let (mut lease, mut agreed, mut always) = (None, false, false);
        if let Some(Answer::User { card, reply }) = &context.answer {
            if let CardReply::Declined { reason } = reply {
                return Err(declined(reason));
            }
            // 问完以后要做的事变了，那次的答复就不算数
            if card.deed() == Some((&title, &what)) {
                match reply {
                    CardReply::Approved { always: all } => (agreed, always) = (true, *all),
                    CardReply::Unlocked { lease: id } => (agreed, lease) = (true, Some(*id)),
                    CardReply::Chosen { .. }
                    | CardReply::Declined { .. }
                    | CardReply::Filled
                    | CardReply::Signed { .. } => {}
                }
            }
        }
        let (me, agent) = (self.clone(), context.agent);
        let issued = self.db.read(move |tx| me.attempt(tx, agent, names, purpose, lease)).await?;
        Ok(match issued {
            Issued::Locked(secrets) => Obtained::Ask(Plan::ask_user(Card::Unlock { title, what, secrets })),
            Issued::Ready(_) if approval && !agreed => Obtained::Ask(Plan::ask_user(Card::Approval { title, what })),
            Issued::Ready(secrets) => Obtained::Ready { secrets, always },
        })
    }

    /// 用一把钥匙签名：服务端解得开的当场签，passkey 锁着的请用户在浏览器里签。
    pub async fn sign(
        &self,
        context: &crate::tools::Context,
        key: String,
        content: Signable,
    ) -> Result<Signing, Problem> {
        if let Some(Answer::User { card, reply }) = &context.answer {
            match (card, reply) {
                (_, CardReply::Declined { reason }) => return Err(declined(reason)),
                (Card::Sign { content: signed, .. }, CardReply::Signed { output }) if **signed == content => {
                    return Ok(Signing::Done(output.clone()));
                }
                (
                    Card::Questions { .. }
                    | Card::Approval { .. }
                    | Card::Secret { .. }
                    | Card::Unlock { .. }
                    | Card::Sign { .. },
                    _,
                ) => {}
            }
        }
        let (agent, name) = (context.agent, key.clone());
        let entry = self.db.read(move |tx| usable(tx, &agents::permissions(tx, agent)?, &name)).await?;
        let Some(signer) = entry.identity else {
            return Err(rejected(format!("secret {key} 不是密钥对，不能签名：请用户在「AI 资源」里把它存成密钥对")));
        };
        let (read, at) = (content.read().map_err(rejected)?, crate::db::now() / 1000);
        let bytes = read.to_sign(&signer, at).map_err(rejected)?;
        match entry.stored {
            Stored::Passkey(sealed) => Ok(Signing::Ask(Plan::ask_user(Card::Sign {
                title: read.title().into(),
                rows: [signer.rows(), read.rows()].concat(),
                signer,
                sealed,
                content: Box::new(content),
                key,
            }))),
            Stored::Server(sealed) => {
                let text = self.decrypt(&key, &sealed)?;
                let pair = Key::read(signer.algorithm, &text).map_err(rejected)?;
                let signature = pair.sign(&bytes).map_err(rejected)?;
                Ok(Signing::Done(read.finish(&signer, at, &signature).map_err(rejected)?))
            }
            Stored::Plain(_) => Err(rejected(format!("secret {key} 存的是明文，不能用来签名"))),
        }
    }

    /// 给证书配的临时钥匙的种子：由主密钥和随机数算出来，所以只用记下随机数。
    fn ssh_seed(&self, nonce: &[u8; 32]) -> [u8; 32] {
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.seed).expect("HMAC takes keys of any size");
        mac.update(b"muliao ssh key v1");
        mac.update(nonce);
        mac.finalize().into_bytes().into()
    }

    /// 别的领域自己存的保密数据（如 MCP 登录得到的令牌），用主密钥加密。它们不是 secret：不列出、不给 agent。
    pub fn seal(&self, plain: &[u8]) -> String {
        self.key.encrypt(plain)
    }

    /// [`Self::seal`] 的反面；解不开是 `None`。
    pub fn unseal(&self, sealed: &str) -> Option<Vec<u8>> {
        self.key.decrypt(sealed).ok()
    }

    fn decrypt(&self, name: &str, sealed: &str) -> Result<String> {
        match self.key.decrypt(sealed).ok().and_then(|value| String::from_utf8(value).ok()) {
            Some(value) => Ok(value),
            None => refuse!("secret {name} 解不开，请用户重新存一次它的值"),
        }
    }

    fn open_ticket(&self, tx: &Transaction, SecretRef(ticket): &SecretRef) -> Result<String> {
        match serde_json::from_str(ticket).context("unreadable secret reference")? {
            Ticket::SshKey { nonce } => Ok(ssh::write_private(&self.ssh_seed(&nonce))?.0),
            Ticket::Secret { agent, purpose, name, lease } => {
                match injected(tx, &agents::permissions(tx, agent)?, &name, purpose)? {
                    Stored::Server(sealed) => self.decrypt(&name, &sealed),
                    Stored::Plain(text) => Ok(text),
                    Stored::Passkey(_) => match lease.and_then(|lease| self.leases.value(lease, agent, &name)) {
                        Some(value) => Ok(value),
                        None => refuse!(
                            "用户解开的 secret {name} 已经过期（到时了，或服务端重启过）：重新调用一次，会再请用户解开"
                        ),
                    },
                }
            }
        }
    }

    // ---- 用户在卡上交来的 ----

    /// 填了 `request_secret` 要的值。
    pub fn fill(&self, tx: &Transaction, asked: &Asked, value: Value) -> Result<CardReply> {
        let Ask::User { card: Card::Secret { name, description, usage, replaces } } = &asked.ask else {
            return mismatch();
        };
        match &value {
            Value::Server { algorithm: None, .. } | Value::Passkey { identity: None, .. } => {}
            Value::Server { .. } | Value::Passkey { .. } | Value::Plain { .. } => return mismatch(),
        }
        // 出卡以后这个名字可能又建了、换了：用户看着原来的样子答的，就只能换掉原来的样子
        if fillable(may_set(tx, &agents::permissions(tx, asked.agent)?, name)?.as_ref())? != *replaces {
            refuse!("{name} 在这张卡出来以后变过了：不要提供，让它重新问一次");
        }
        let (name, description, usage) = (name.clone(), description.clone(), *usage);
        self.save(tx, Secret { name, owner: Some(asked.agent), description, usage, value })?;
        Ok(CardReply::Filled)
    }

    /// 解开了要的那几个。`minutes`：这段时间里这个 agent 再用不用问。
    pub fn unlock(
        &self,
        tx: &Transaction,
        asked: &Asked,
        values: BTreeMap<String, String>,
        minutes: Option<u32>,
    ) -> Result<CardReply> {
        let Ask::User { card: Card::Unlock { secrets, .. } } = &asked.ask else { return mismatch() };
        if values.len() != secrets.len() || !secrets.iter().all(|s| values.contains_key(&s.name)) {
            return mismatch();
        }
        for Locked { name, sealed } in secrets {
            same(tx, name, sealed)?;
        }
        Ok(CardReply::Unlocked { lease: self.leases.add(asked.agent, values, standing(minutes)?) })
    }

    /// 用户先解开一个，让这个 agent 在一段时间里随时能用（触发器、MCP server 没法当场问）。
    pub fn lend(
        &self,
        tx: &Transaction,
        agent: AgentId,
        Locked { name, sealed }: Locked,
        value: String,
        minutes: u32,
    ) -> Result<()> {
        if usable(tx, &agents::permissions(tx, agent)?, &name)?.usage == Usage::Sign {
            refuse!("只能签名的不用先解开");
        }
        same(tx, &name, &sealed)?;
        self.leases.add(agent, BTreeMap::from([(name, value)]), standing(Some(minutes))?);
        Ok(())
    }

    /// 现在有效的、一段时间里随时能用的准许。
    pub fn lent(&self) -> Vec<Lent> {
        let each = |(id, agent, names, left): (Uuid, AgentId, Vec<String>, Duration)| {
            let until = crate::db::now() + left.as_millis() as i64;
            names.into_iter().map(move |name| Lent { id, agent, name, until })
        };
        self.leases.standing().into_iter().flat_map(each).collect()
    }

    pub fn take_back(&self, id: Uuid, name: &str) -> Result<()> {
        if !self.leases.take_back(id, name) {
            refuse!("这份准许已经没有了");
        }
        Ok(())
    }

    /// 签好了。`at`：按哪个时刻（epoch 秒）签的。
    pub fn signed(&self, asked: &Asked, at: i64, signature: &[u8]) -> Result<CardReply> {
        let Ask::User { card: Card::Sign { signer, content, .. } } = &asked.ask else { return mismatch() };
        let output = content.read().and_then(|content| content.finish(signer, recent(at)?, signature));
        Ok(CardReply::Signed { output: output.map_err(Refused)? })
    }
}

/// 用户准许一个 agent 在 `until`（Unix 毫秒）之前随时用它。
pub struct Lent {
    pub id: Uuid,
    pub agent: AgentId,
    pub name: String,
    pub until: i64,
}

/// 解开的是不是库里现在这一份。不是就是换过值了，旧值不能当新的用。
fn same(tx: &Transaction, name: &str, sealed: &PasskeyBox) -> Result<()> {
    match find(tx, name)?.map(|entry| entry.stored) {
        Some(Stored::Passkey(now)) if now == *sealed => Ok(()),
        Some(Stored::Passkey(_) | Stored::Server(_) | Stored::Plain(_)) | None => {
            refuse!("secret {name} 已经换过值，解开的是旧的。在卡上解的话，给 agent 发一句话让它重新来")
        }
    }
}

/// 已有的能不能请用户在卡上重新填，它现在是什么样。
fn fillable(entry: Option<&Entry>) -> Result<Option<Replaced>> {
    let Some(entry) = entry else { return Ok(None) };
    if entry.identity.is_some() {
        refuse!("{} 是密钥对，换了就找不回来：请用户在「AI 资源」里换", entry.asset.name);
    }
    Ok(Some(Replaced { usage: entry.usage, locked: matches!(entry.stored, Stored::Passkey(_)) }))
}

/// 卡上的内容在这个时刻签，要签哪些字节。
pub fn to_sign(asked: &Asked, at: i64) -> Result<Vec<u8>> {
    let Ask::User { card: Card::Sign { signer, content, .. } } = &asked.ask else { return mismatch() };
    Ok(content.read().and_then(|content| content.to_sign(signer, recent(at)?)).map_err(Refused)?)
}

/// 签证书的时刻由浏览器给，只许是现在前后。
fn recent(at: i64) -> Result<i64, String> {
    match at.abs_diff(crate::db::now() / 1000) < 600 {
        true => Ok(at),
        false => Err("这台设备的时间不准，或者签得太久了，再签一次".into()),
    }
}

fn mismatch<T>() -> Result<T> {
    refuse!("交来的和问的对不上，刷新页面再看")
}

fn declined(reason: &str) -> Problem {
    Problem::Declined(match reason.trim() {
        "" => "用户没有同意，没有做。别换个办法绕过去。".to_string(),
        reason => format!("用户没有同意，没有做：{reason}"),
    })
}

fn standing(minutes: Option<u32>) -> Result<Option<Duration>> {
    match minutes {
        Some(minutes) if !(1..=LONGEST).contains(&minutes) => refuse!("最多准许 24 小时"),
        minutes => Ok(minutes.map(|m| Duration::from_secs(u64::from(m) * 60))),
    }
}

/// 名字也是环境变量名。
fn check_name(name: &str) -> Result<()> {
    let valid = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    if !name.starts_with(|c: char| c.is_ascii_uppercase()) || name.len() > 128 || !name.chars().all(valid) {
        refuse!("secret 名 {name} 不合法：大写字母开头，只用大写字母、数字和下划线");
    }
    Ok(())
}

fn injectable(text: String) -> Result<String> {
    if text.is_empty() || text.contains('\0') {
        refuse!("secret 的值不能为空，也不能含空字符");
    }
    Ok(text)
}

/// 这个 agent 能不能存这个名字的值，顺带给出已有的。
fn may_set(tx: &Transaction, me: &Permissions, name: &str) -> Result<Option<Entry>> {
    check_name(name)?;
    let entry = find(tx, name)?;
    if entry.as_ref().is_some_and(|e| !me.may(Action::Write, &e.asset.item())) {
        refuse!("已经有 secret {name}，你没有改它的权限：换个名字，或请用户、admin 授权");
    }
    Ok(entry)
}

impl SecretSource for Vault {
    fn reveal(&self, refs: BTreeMap<String, SecretRef>) -> Reveal {
        let me = self.clone();
        Box::pin(async move {
            let open = {
                let me = me.clone();
                move |tx: &Transaction| {
                    refs.into_iter().map(|(variable, r)| Ok((variable, me.open_ticket(tx, &r)?))).collect::<Result<_>>()
                }
            };
            match refused::sort(me.db.read(open).await) {
                Ok(Ok(values)) => Ok(Secrets(values)),
                Ok(Err(Refused(why))) => Err(RevealError::Denied(why)),
                Err(e) => Err(RevealError::Unavailable(format!("{e:#}"))),
            }
        })
    }
}

const COLUMNS: &str = "name, owner, description, usage, lock, sealed, algorithm, address";

fn entry(r: &Row) -> Result<Entry> {
    let text = |i| r.get::<_, String>(i);
    let asset = Asset { kind: Kind::Secret, name: text(0)?, owner: agents::owner(r.get(1)?)? };
    let sealed = text(5)?;
    let stored = match text(4)?.as_str() {
        "server" => Stored::Server(sealed),
        "passkey" => Stored::Passkey(serde_json::from_str(&sealed)?),
        "plain" => Stored::Plain(sealed),
        lock => anyhow::bail!("unknown lock {lock}"),
    };
    let identity = match (r.get::<_, Option<String>>(6)?, r.get(7)?) {
        (Some(algorithm), Some(address)) => {
            Some(Identity { algorithm: algorithm.parse().map_err(anyhow::Error::msg)?, address })
        }
        _ => None,
    };
    let usage = text(3)?.parse().map_err(anyhow::Error::msg)?;
    Ok(Entry { asset, description: text(2)?, usage, stored, identity })
}

fn find(tx: &Transaction, name: &str) -> Result<Option<Entry>> {
    let query = format!("SELECT {COLUMNS} FROM secret WHERE name = ?1");
    tx.query_row(&query, [name], |r| Ok(entry(r))).optional()?.transpose()
}

/// 这个 agent 能用的那个。
fn usable(tx: &Transaction, me: &Permissions, name: &str) -> Result<Entry> {
    let Some(entry) = find(tx, name)? else { refuse!("没有 secret {name}") };
    if !me.may(Action::Use, &entry.asset.item()) {
        refuse!("你没有用 secret {name} 的权限，需要的话请用户或 admin 授权");
    }
    Ok(entry)
}

/// 这个 agent 为这件事能注入的那个，还没解开。
fn injected(tx: &Transaction, me: &Permissions, name: &str, purpose: Purpose) -> Result<Stored> {
    let entry = usable(tx, me, name)?;
    match (entry.usage, purpose) {
        (Usage::Scripts, Purpose::Command) => {
            refuse!("secret {name} 只给 skill 脚本（skill_run）和 MCP server 用，不能注入自己写的命令")
        }
        (Usage::Sign, _) => refuse!("secret {name} 只能签名（sign、ssh_certificate），取不出值"),
        (Usage::Scripts, Purpose::Script | Purpose::Mcp)
        | (Usage::Shell, Purpose::Command | Purpose::Script | Purpose::Mcp) => Ok(entry.stored),
    }
}

/// 这个 agent 能不能为这件事用这些；现在锁着没关系。
pub fn check(tx: &Transaction, agent: AgentId, names: &[String], purpose: Purpose) -> Result<()> {
    let me = agents::permissions(tx, agent)?;
    names.iter().try_for_each(|name| injected(tx, &me, name, purpose).map(drop))
}

/// 全部 secret，按名字。
pub fn all(tx: &Transaction) -> Result<Vec<Asset>> {
    Ok(list(tx)?.into_iter().map(|about| about.asset).collect())
}

/// 怎么存的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(rename = "SecretLock")]
pub enum Lock {
    /// 服务端加密，值不给看
    Server,
    /// 用户的 passkey 加密
    Passkey { sealed: PasskeyBox },
    /// 明文
    Plain { value: String },
}

/// 一个 secret 保密的值以外的部分。
#[derive(Debug, Clone)]
pub struct About {
    pub asset: Asset,
    pub description: String,
    pub usage: Usage,
    pub lock: Lock,
    /// 是密钥对
    pub identity: Option<Identity>,
}

/// 全部的说明，按名字。
pub fn list(tx: &Transaction) -> Result<Vec<About>> {
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM secret ORDER BY name"))?;
    let rows = stmt.query_map([], |r| Ok(entry(r)))?;
    rows.map(|row| {
        let Entry { asset, description, usage, stored, identity } = row??;
        let lock = match stored {
            Stored::Server(_) => Lock::Server,
            Stored::Passkey(sealed) => Lock::Passkey { sealed },
            Stored::Plain(value) => Lock::Plain { value },
        };
        Ok(About { asset, description, usage, lock, identity })
    })
    .collect()
}

/// 改说明和能注入到哪里，值不变。
pub fn describe(tx: &Transaction, name: &str, description: &str, usage: Usage) -> Result<()> {
    let Some(entry) = find(tx, name)? else { return found(name, 0) };
    // 两种用 passkey 加密的办法不一样；服务端加密的也不许变，否则「只能签名」就白设了
    if (entry.usage == Usage::Sign) != (usage == Usage::Sign) {
        refuse!("「只能签名」要和值一起设：重新设一次值");
    }
    let change = "UPDATE secret SET description = ?2, usage = ?3 WHERE name = ?1";
    found(name, tx.execute(change, (name, description.trim(), usage.label()))?)
}

/// 转给别的 agent；没有就是平台。
pub fn give(tx: &Transaction, name: &str, owner: Option<AgentId>) -> Result<()> {
    if let Some(owner) = owner {
        agents::get(tx, owner)?;
    }
    found(name, tx.execute("UPDATE secret SET owner = ?2 WHERE name = ?1", (name, owner.map(|id| id.to_string())))?)
}

pub fn remove(tx: &Transaction, name: &str) -> Result<()> {
    found(name, tx.execute("DELETE FROM secret WHERE name = ?1", [name])?)
}

fn found(name: &str, changed: usize) -> Result<()> {
    if changed == 0 {
        refuse!("没有 secret {name}，可能已经删除了");
    }
    Ok(())
}

/// agent 要删除了，`others` 是其余各个的权限：它的 secret 还有别人用的转给平台，其余删掉。
pub fn release_agent(tx: &Transaction, id: AgentId, others: &[Permissions]) -> Result<()> {
    for asset in all(tx)?.into_iter().filter(|a| a.owner == Some(id)) {
        let end = match in_use(others, &asset) {
            true => "UPDATE secret SET owner = NULL WHERE name = ?1",
            false => "DELETE FROM secret WHERE name = ?1",
        };
        tx.execute(end, [asset.name])?;
    }
    Ok(())
}
