//! Web Push：把通知加密后交给各台设备的推送服务（RFC 8030、8291、8292）。
//!
//! 每条通知、每台设备各送各的，要送的排在库里，所以服务端重启、某台设备的服务不通都不耽误别的。

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Notify, OnceCell};
use tokio::task::JoinSet;
use tokio::time::sleep;
use ts_rs::TS;
use web_push_native::WebPushBuilder;
use web_push_native::p256::ecdsa::signature::Signer;
use web_push_native::p256::ecdsa::{Signature, SigningKey};
use web_push_native::p256::elliptic_curve::Generate;
use web_push_native::p256::{PublicKey, SecretKey};

use super::store::{self, Delivery, Parcel};
use super::{Notice, Notices, Received, Target};
use crate::db::{After, now};
use crate::refuse;

/// 配置文件的 `[push]`。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// 推送服务有事找谁，`mailto:` 或 `https:` 开头
    subject: Subject,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "String")]
struct Subject(String);

impl TryFrom<String> for Subject {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        match s.starts_with("mailto:") || s.starts_with("https:") {
            true => Ok(Self(s)),
            false => Err("push.subject must start with mailto: or https:".into()),
        }
    }
}

/// 设备离线时，推送服务替它留多久。
const KEPT: Duration = Duration::from_secs(24 * 3600);
/// 一次最多等多久。
const PATIENCE: Duration = Duration::from_secs(30);
/// 第一次失败后等多久再试，以后翻倍。
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);
/// 通知发出这么久还送不到就算了。
const GIVE_UP: Duration = Duration::from_secs(30 * 60);
/// 平台自己出了错，过多久再来。
const AGAIN: Duration = Duration::from_secs(10);

/// 浏览器给的推送订阅。要登记的先 [`Self::checked`]。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// 推送服务给这台设备的地址
    pub endpoint: String,
    /// 设备的公钥和口令，base64url
    pub p256dh: String,
    pub auth: String,
}

impl Device {
    fn checked(self) -> Result<Self> {
        let url = reqwest::Url::parse(&self.endpoint).ok();
        let loopback = |url: &reqwest::Url| matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
        // 明文只许本机的：自己搭的或测试用的推送服务
        let usable = |url: &reqwest::Url| url.scheme() == "https" || (url.scheme() == "http" && loopback(url));
        if !url.as_ref().is_some_and(usable) || self.builder().is_err() {
            refuse!("浏览器给的推送订阅不对，重新订阅试试");
        }
        Ok(self)
    }

    fn builder(&self) -> Result<WebPushBuilder> {
        let public = PublicKey::from_sec1_bytes(&decode(&self.p256dh)?).map_err(|_| anyhow!("not a P-256 key"))?;
        let auth = decode(&self.auth)?.try_into().map_err(|_| anyhow!("the auth secret is not 16 bytes"))?;
        Ok(WebPushBuilder::new(self.endpoint.parse()?, public, auth).with_valid_duration(KEPT))
    }

    /// 日志里只说是哪个推送服务。
    fn service(&self) -> String {
        let url = reqwest::Url::parse(&self.endpoint).ok();
        url.and_then(|url| url.host_str().map(Into::into)).unwrap_or_default()
    }
}

/// 有的浏览器带末尾的 `=`。
fn decode(text: &str) -> Result<Vec<u8>> {
    Ok(URL_SAFE_NO_PAD.decode(text.trim_end_matches('='))?)
}

pub struct Push {
    subject: String,
    http: reqwest::Client,
    key: OnceCell<SecretKey>,
    /// 有了新的要送
    queued: std::sync::Arc<Notify>,
}

/// 推给设备的，由 `web/public/sw.js` 读。
#[derive(Serialize)]
struct Payload<'a> {
    title: &'a str,
    body: &'a str,
    target: &'a Target,
    review: bool,
    badge: i64,
}

/// 送一次的结果。
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Delivered,
    /// 一时不行，推送服务要求至少等多久
    Later {
        why: String,
        wait: Duration,
    },
    /// 这个订阅失效了
    Gone,
    /// 推送服务不收，再试也一样；多半是平台这边的问题，设备留着
    Rejected(String),
}

impl Push {
    pub fn new(Settings { subject: Subject(subject) }: Settings, http: reqwest::Client) -> Self {
        Self { subject, http, key: OnceCell::new(), queued: Default::default() }
    }

    pub fn wake(&self) -> After {
        let queued = self.queued.clone();
        After::new(move || queued.notify_one())
    }

    async fn send(&self, key: &SecretKey, device: &Device, payload: Vec<u8>) -> Result<Sent> {
        let mut request = reqwest::Request::try_from(device.builder()?.build(payload)?)?;
        let signed = authorization(key, &self.subject, request.url())?;
        request.headers_mut().insert("authorization", signed.parse()?);
        request.headers_mut().insert("urgency", "high".parse()?);
        *request.timeout_mut() = Some(PATIENCE);
        let response = match self.http.execute(request).await {
            Ok(response) => response,
            // 错误里带着地址，它本身就是凭据
            Err(e) => {
                let why = format!("{:#}", anyhow::Error::new(e.without_url()));
                return Ok(Sent::Later { why, wait: Duration::ZERO });
            }
        };
        let status = response.status();
        let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        Ok(match status.as_u16() {
            200..=299 => Sent::Delivered,
            404 | 410 => Sent::Gone,
            408 | 425 | 429 | 500..=599 => {
                Sent::Later { why: status.to_string(), wait: Duration::from_secs(wait.unwrap_or(0)) }
            }
            _ => {
                let why: String = response.text().await.unwrap_or_default().chars().take(300).collect();
                Sent::Rejected(format!("{status} {why}"))
            }
        })
    }
}

/// 证明是这个平台推的：推送服务认得订阅时用的公钥（RFC 8292）。
fn authorization(key: &SecretKey, subject: &str, endpoint: &reqwest::Url) -> Result<String> {
    let claims = json!({
        "aud": endpoint.origin().ascii_serialization(),
        "exp": now() / 1000 + 12 * 3600,
        "sub": subject,
    });
    let encode = |part: &serde_json::Value| URL_SAFE_NO_PAD.encode(part.to_string());
    let signed = format!("{}.{}", encode(&json!({ "typ": "JWT", "alg": "ES256" })), encode(&claims));
    let signature: Signature = SigningKey::from(key).try_sign(signed.as_bytes())?;
    let signature = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    Ok(format!("vapid t={signed}.{signature}, k={}", public(key)))
}

/// 沿用旧系统的推送私钥（P-256 的 32 字节）。
pub fn restore_key(tx: &Transaction, secret: &[u8]) -> Result<()> {
    SecretKey::from_slice(secret).map_err(|_| anyhow!("the old push key is not a P-256 key"))?;
    store::push_key(tx, secret).map(drop)
}

/// 浏览器订阅时要的公钥。
fn public(key: &SecretKey) -> String {
    URL_SAFE_NO_PAD.encode(key.public_key().to_sec1_bytes())
}

/// 失败了 `failures` 次之后等多久。
fn pause(failures: u32, asked: Duration) -> Duration {
    (FIRST_RETRY * 2u32.saturating_pow(failures.min(20))).min(LONGEST_RETRY).max(asked)
}

impl Notices {
    /// 浏览器订阅时要的公钥；没有配置推送就是 None。
    pub async fn push_key(&self) -> Result<Option<String>> {
        match &self.0.push {
            Some(push) => Ok(Some(public(self.key(push).await?))),
            None => Ok(None),
        }
    }

    /// 往这台设备推。`login`：它用的是哪次登录。
    pub fn register(&self, tx: &Transaction, device: Device, login: &str) -> Result<()> {
        if self.0.push.is_none() {
            refuse!("服务端没有配置 [push]，不能推送");
        }
        store::register(tx, &device.checked()?, login)
    }

    /// 第一次用时生成，以后一直是它。
    async fn key<'a>(&self, push: &'a Push) -> Result<&'a SecretKey> {
        let load = async || {
            let new = SecretKey::generate().to_bytes();
            let secret = self.0.db.write(move |tx| store::push_key(tx, &new)).await?;
            SecretKey::from_slice(&secret).map_err(|_| anyhow!("the push key in the database is unreadable"))
        };
        push.key.get_or_try_init(load).await
    }

    /// 一直送下去。
    pub(super) async fn deliver(self) {
        let push = self.0.push.as_ref().expect("only started with push");
        let (mut flying, mut tasks) = (HashSet::<Delivery>::new(), JoinSet::new());
        loop {
            let queue = match self.0.db.read(store::queue).await {
                Ok(queue) => queue,
                Err(e) => {
                    tracing::error!("read what to push: {e:#}");
                    sleep(AGAIN).await;
                    continue;
                }
            };
            let (now, mut nap) = (now(), LONGEST_RETRY);
            for (delivery, at) in queue.into_iter().filter(|(d, _)| !flying.contains(d)).collect::<Vec<_>>() {
                if at > now {
                    nap = nap.min(Duration::from_millis((at - now) as u64));
                    continue;
                }
                flying.insert(delivery.clone());
                let me = self.clone();
                tasks.spawn(async move {
                    if let Err(e) = me.deliver_one(&delivery).await {
                        tracing::error!(notice = delivery.notice, "push a notice: {e:#}");
                        sleep(AGAIN).await;
                    }
                    delivery
                });
            }
            tokio::select! {
                () = push.queued.notified() => {}
                Some(done) = tasks.join_next() => match done {
                    Ok(delivery) => { flying.remove(&delivery); }
                    // 不知道是哪一个，留在 flying 里，重启后再送
                    Err(e) => tracing::error!("a push panicked: {e}"),
                },
                () = sleep(nap) => {}
            }
        }
    }

    async fn deliver_one(&self, delivery: &Delivery) -> Result<()> {
        let push = self.0.push.as_ref().context("push is not configured")?;
        let (me, which) = (self.clone(), delivery.clone());
        let look = move |tx: &Transaction| Ok((store::parcel(tx, &which)?, me.badge(tx)?));
        let (Some(Parcel { notice, device, failures }), badge) = self.0.db.read(look).await? else { return Ok(()) };
        let Received { id, at, notice: Notice { title, body, target, review }, .. } = notice;
        let payload = Payload { title: &title, body: &body, target: &target, review, badge };
        let sent = push.send(self.key(push).await?, &device, serde_json::to_vec(&payload)?).await?;

        let (which, service) = (delivery.clone(), device.service());
        let record = move |tx: &Transaction| match sent {
            Sent::Delivered => store::finish(tx, &which),
            Sent::Gone => {
                tracing::info!("a subscription at {service} has ended");
                store::unregister(tx, &which.device)
            }
            Sent::Rejected(why) => {
                tracing::error!(notice = id, "{service} refused a push: {why}");
                store::finish(tx, &which)
            }
            Sent::Later { why, wait } => {
                let next = now() + pause(failures, wait).as_millis() as i64;
                if next > at + GIVE_UP.as_millis() as i64 {
                    tracing::warn!(notice = id, "{service} is still failing, giving up: {why}");
                    return store::finish(tx, &which);
                }
                tracing::info!(notice = id, "{service} failed, trying again later: {why}");
                store::postpone(tx, &which, next)
            }
        };
        self.0.db.write(record).await
    }
}

/// 这次登录结束了：不再往它的设备推。
pub fn release_login(tx: &Transaction, login: &str) -> Result<()> {
    store::unregister_login(tx, login)
}

#[cfg(test)]
mod tests {
    use web_push_native::p256::ecdsa::VerifyingKey;
    use web_push_native::p256::ecdsa::signature::Verifier;

    use super::*;

    #[test]
    fn waits_grow_to_five_minutes() {
        let wait = |failures, asked| pause(failures, Duration::from_secs(asked)).as_secs();
        assert_eq!([wait(0, 0), wait(1, 0), wait(3, 0), wait(40, 0)], [2, 4, 16, 300]);
        assert_eq!(wait(0, 60), 60, "the service asked for it");
    }

    #[test]
    fn a_push_proves_who_sent_it() {
        let key = SecretKey::generate();
        let endpoint = "https://push.example.com:8443/secret/path".parse().unwrap();
        let header = authorization(&key, "mailto:me@example.com", &endpoint).unwrap();
        let (token, k) = header.strip_prefix("vapid t=").unwrap().split_once(", k=").unwrap();
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let verifier = VerifyingKey::from_sec1_bytes(&decode(k).unwrap()).unwrap();
        let signature = Signature::from_slice(&decode(signature).unwrap()).unwrap();
        verifier.verify(signed.as_bytes(), &signature).unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&decode(signed.split_once('.').unwrap().1).unwrap()).unwrap();
        assert_eq!(
            (&claims["aud"], &claims["sub"]),
            (&"https://push.example.com:8443".into(), &"mailto:me@example.com".into())
        );
    }

    #[test]
    fn only_usable_subscriptions_are_kept() {
        let p256dh = public(&SecretKey::generate());
        let device = |endpoint: &str, auth: &[u8]| Device {
            endpoint: endpoint.into(),
            p256dh: p256dh.clone(),
            auth: URL_SAFE_NO_PAD.encode(auth),
        };
        assert!(device("https://push.example.com/x", &[1; 16]).checked().is_ok());
        assert!(device("http://push.example.com/x", &[1; 16]).checked().is_err());
        assert!(device("https://push.example.com/x", &[1; 15]).checked().is_err());
        let broken = Device { p256dh: "AAAA".into(), ..device("https://push.example.com/x", &[1; 16]) };
        assert!(broken.checked().is_err());
    }
}
