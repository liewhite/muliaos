//! `request_secret`、`vault_set`、`sign`、`ssh_certificate`。

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{About, Action, Lock, Secret, Signing, Stored, Ticket, Usage, Value, Vault, injectable, may_set};
use crate::agents;
use crate::db::Db;
use crate::execution::SecretRef;
use crate::refuse;
use crate::signing::{Draft, Signable, ssh};
use crate::text::quote;
use crate::tools::{Answer, Card, CardReply, Context, Order, Output, Plan, Problem, Tool, rejected};
use crate::workspace;

pub fn all(db: &Db, vault: &Vault) -> Vec<Tool> {
    vec![
        vault_list(),
        request_secret(vault.clone()),
        vault_set(vault.clone()),
        sign(vault.clone()),
        ssh_certificate(db, vault),
    ]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

fn vault_list() -> Tool {
    Tool::new(
        "vault_list",
        "列出你能用的 secret：名字、是什么、能用在哪里（shell：命令和脚本；scripts：只有 skill 脚本和 MCP server；\
         sign：只能用 sign、ssh_certificate 签名）、密钥对的地址。看不到值。locked 的用的时候会请用户解开。",
        Order::InTurn,
        |Nothing {}, context| async move {
            Ok(Plan::commit(move |tx| {
                let me = agents::permissions(tx, context.agent)?;
                let usable = super::list(tx)?.into_iter().filter(|s| me.may(Action::Use, &s.asset.item()));
                let line = |s: About| {
                    json!({
                        "name": s.asset.name,
                        "description": s.description,
                        "usage": s.usage.label(),
                        "locked": matches!(s.lock, Lock::Passkey { .. }),
                        "address": s.identity.map(|i| i.address),
                    })
                };
                let lines: Vec<_> = usable.map(line).collect();
                Ok(Output::ok(serde_json::to_string_pretty(&lines)?))
            }))
        },
    )
}

/// 值能注入到哪里。
#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Scope {
    /// 任意命令
    #[default]
    Shell,
    /// 只给 skill 脚本和 MCP server
    Scripts,
}

impl From<Scope> for Usage {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::Shell => Self::Shell,
            Scope::Scripts => Self::Scripts,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    /// 也是以后注入时的环境变量名：大写字母、数字和下划线
    key: String,
    /// 是什么、去哪里拿、要什么权限：用户照着它填，以后也留在 secret 的说明里
    description: String,
    /// 能注入到哪里，缺省 shell
    #[serde(default)]
    usage: Scope,
}

fn request_secret(vault: Vault) -> Tool {
    Tool::new(
        "request_secret",
        "要用户给 API key、口令、token 这类密钥时用：出一张填写卡并通知用户，填的值直接存进 vault，不经过聊天；\
         结果只说存好了没有。用户不在时也能用。别让用户把密钥贴进聊天。密钥对（SSH、链上私钥）请用户在「AI 资源」里设。",
        Order::InTurn,
        move |RequestArgs { key, description, usage }, context| {
            let vault = vault.clone();
            async move {
                if let Some(Answer::User { reply, .. }) = &context.answer {
                    return match reply {
                        CardReply::Filled => Ok(Plan::Answer(format!("已存 {key}。"))),
                        CardReply::Declined { reason } if reason.trim().is_empty() => {
                            Ok(Plan::Answer(format!("用户不提供 {key}。")))
                        }
                        CardReply::Declined { reason } => Ok(Plan::Answer(format!("没有得到 {key}：{reason}"))),
                        CardReply::Chosen { .. }
                        | CardReply::Approved { .. }
                        | CardReply::Unlocked { .. }
                        | CardReply::Signed { .. } => Err(rejected("答复和问的对不上")),
                    };
                }
                if description.trim().is_empty() {
                    return Err(rejected("description 不能为空"));
                }
                let agent = context.agent;
                let replaces = move |tx: &Transaction| {
                    let entry = may_set(tx, &agents::permissions(tx, agent)?, &key)?;
                    if entry.as_ref().is_some_and(|e| e.identity.is_some()) {
                        refuse!("{key} 是密钥对，请用户在「AI 资源」里换");
                    }
                    Ok(Card::Secret { name: key, description, usage: usage.into(), replaces: entry.is_some() })
                };
                Ok(Plan::ask_user(vault.db.read(replaces).await?))
            }
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetArgs {
    /// 也是注入时的环境变量名：大写字母、数字和下划线
    key: String,
    /// 值，原样保存
    value: String,
    /// 是什么、在哪里用
    description: String,
    /// 能注入到哪里；不给就沿用原来的，新的是 shell
    usage: Option<Scope>,
    /// 新建时：true 就存明文，只用于不保密的配置
    #[serde(default)]
    plain: bool,
}

fn vault_set(vault: Vault) -> Tool {
    Tool::new(
        crate::tools::VAULT_SET,
        "把你已经有的一个值存进 vault，之后在 run_shell、skill_run 的 secrets 里写名字，就作为环境变量注入。新的归你；\
         换已有的要有改它的权限，存法沿用原来的。要用户提供的用 request_secret。",
        Order::InTurn,
        move |SetArgs { key, value, description, usage, plain }, context| {
            let vault = vault.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let old = may_set(tx, &agents::permissions(tx, context.agent)?, &key)?;
                    let text = injectable(value)?;
                    let new = old.is_none();
                    let (kept, value) = match old {
                        None if plain => (Usage::Shell, Value::Plain { text }),
                        None => (Usage::Shell, Value::Server { text, algorithm: None }),
                        Some(old) => match old.stored {
                            Stored::Plain(_) => (old.usage, Value::Plain { text }),
                            Stored::Server(_) => {
                                (old.usage, Value::Server { text, algorithm: old.identity.map(|i| i.algorithm) })
                            }
                            Stored::Passkey(_) => {
                                refuse!("{key} 由用户的 passkey 锁着，你换不了：用 request_secret 请用户填")
                            }
                        },
                    };
                    let usage = match (kept, usage) {
                        (Usage::Sign, Some(_)) => refuse!("{key} 只能签名，不能改 usage"),
                        (kept, usage) => usage.map_or(kept, Usage::from),
                    };
                    let owner = Some(context.agent);
                    vault.save(tx, Secret { name: key.clone(), owner, description, usage, value })?;
                    Ok(Output::ok(format!("{} secret {key}。", if new { "已新建" } else { "已更新" })))
                }))
            }
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SignArgs {
    /// 密钥对 secret 的名字：以太坊的要 secp256k1，Solana 的要 ed25519
    key: String,
    /// 要签什么，kind 定类型
    content: Draft,
}

fn sign(vault: Vault) -> Tool {
    Tool::new(
        "sign",
        "用密钥对 secret 签名，你拿到签好的结果，拿不到私钥：以太坊交易（返回 raw_transaction）、EIP-191 消息、EIP-712 结构化数据，\
         Solana 交易（返回填好签名的交易，base64）与消息。只签，不广播。passkey 锁着的，每次都等用户在界面上看着内容批准。\
         签交易前自己查好 nonce、gas 和费率。",
        Order::InTurn,
        move |SignArgs { key, content }, context| {
            let vault = vault.clone();
            async move {
                Ok(match vault.sign(&context, key, Signable::Draft { draft: content }).await? {
                    Signing::Done(output) => Plan::Answer(format!("已签好（只签名，没有广播）：\n{output}")),
                    Signing::Ask(plan) => plan,
                })
            }
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CertificateArgs {
    /// 能登录哪些「账户@主机」，主机是服务器上认的名字，不一定是 ssh 别名
    #[schemars(length(min = 1))]
    logins: Vec<String>,
    /// 签好后多少分钟内有效，缺省 30
    #[serde(default = "half_hour")]
    minutes: u32,
    /// 只许从哪些地址用（CIDR，逗号分隔）；缺省不限
    source_address: Option<String>,
    /// 作为 CA 的 ed25519 密钥对 secret，缺省 SSH_CA
    #[serde(default = "default_ca")]
    ca: String,
}

fn half_hour() -> u32 {
    30
}

fn default_ca() -> String {
    "SSH_CA".into()
}

/// 证书最长多少分钟。旧钥匙也按它清理。
const LONGEST: u32 = 7 * 24 * 60;

fn ssh_certificate(db: &Db, vault: &Vault) -> Tool {
    let (db, vault) = (db.clone(), vault.clone());
    Tool::new(
        "ssh_certificate",
        "签一张短期 SSH 证书来登录服务器：现生成一把临时钥匙，用 CA 给它签证书，放到你的工作目录那台机器上，返回钥匙路径。\
         CA 由 passkey 锁着的，每张都等用户批准。之后 `ssh -i <钥匙> -l <账户> <主机>`，账户要和证书里的一致；scp、rsync 同样带 -i。\
         到期后重新申请。",
        Order::InTurn,
        move |CertificateArgs { logins, minutes, source_address, ca }, context| {
            let (db, vault) = (db.clone(), vault.clone());
            async move {
                let request = match &context.answer {
                    // 用户批准的是这一张，随机数和临时钥匙要还是它的
                    Some(Answer::User { card: Card::Sign { content, .. }, .. }) => match &**content {
                        Signable::Certificate { request } => request.clone(),
                        Signable::Draft { .. } => return Err(rejected("答复和问的对不上")),
                    },
                    Some(Answer::User { .. } | Answer::Thread { .. }) | None => {
                        draw_up(&db, &vault, &context, logins, minutes, source_address).await?
                    }
                };
                let signable = Signable::Certificate { request: request.clone() };
                let certificate = match vault.sign(&context, ca, signable).await? {
                    Signing::Done(certificate) => certificate,
                    Signing::Ask(plan) => return Ok(plan),
                };
                deliver(&context, &request, &certificate)
            }
        },
    )
}

/// 写好申请：临时钥匙的公钥和随机数也在里面。
async fn draw_up(
    db: &Db,
    vault: &Vault,
    context: &Context,
    logins: Vec<String>,
    minutes: u32,
    source: Option<String>,
) -> Result<ssh::Request, Problem> {
    let word = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control() || c == ',');
    let is_login = |l: &String| l.split_once('@').is_some_and(|(user, host)| word(user) && word(host));
    if logins.is_empty() {
        return Err(rejected("logins 至少写一个「账户@主机」"));
    }
    if let Some(bad) = logins.iter().find(|l| !is_login(l)) {
        return Err(rejected(format!("{bad} 不是「账户@主机」的写法")));
    }
    if !(1..=LONGEST).contains(&minutes) {
        return Err(rejected(format!("minutes 要在 1 到 {LONGEST} 之间")));
    }
    let source = source.map(|s| s.split_whitespace().collect::<String>()).filter(|s| !s.is_empty());
    let agent = context.agent;
    let name = db.read(move |tx| Ok(agents::get(tx, agent)?.config.name)).await?;
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let nonce: [u8; 32] = [a.into_bytes(), b.into_bytes()].concat().try_into().expect("16 + 16 bytes");
    let (_, public_key) = ssh::write_private(&vault.ssh_seed(&nonce)).map_err(anyhow::Error::from)?;
    let label = format!("muliao:{name}:{}", context.session);
    Ok(ssh::Request { public_key, logins, minutes, source, label, nonce })
}

/// 把钥匙和证书写到工作目录那台机器上。私钥作为环境变量送过去，不进命令。
fn deliver(context: &Context, request: &ssh::Request, certificate: &str) -> Result<Plan, Problem> {
    let name: String = request.nonce[..8].iter().map(|b| format!("{b:02x}")).collect();
    let (logins, minutes) = (request.logins.join("、"), request.minutes);
    let told = format!("证书已签好，可登 {logins}，{minutes} 分钟内有效。");
    let command = format!(
        "set -e; umask 077; dir=\"$HOME/.cache/muliao/ssh\"; mkdir -p \"$dir\"\n\
         find \"$dir\" -type f -mmin +{LONGEST} -delete\n\
         key=\"$dir/{name}\"; printf '%s\\n' \"$MULIAO_SSH_KEY\" > \"$key\"; printf '%s\\n' {} > \"$key-cert.pub\"\n\
         printf '%s\\n' {} \"钥匙：$key（证书在旁边的 -cert.pub，ssh 自动带上）\" \"用法：ssh -i $key -l <账户> <主机>\"",
        quote(certificate),
        quote(&told),
    );
    let ticket = serde_json::to_string(&Ticket::SshKey { nonce: request.nonce }).map_err(anyhow::Error::from)?;
    let secrets = BTreeMap::from([("MULIAO_SSH_KEY".to_string(), SecretRef(ticket))]);
    let timeout = NonZeroU64::new(30).expect("not zero");
    Ok(workspace::shell::plan(&context.workspace, command, timeout, secrets))
}
