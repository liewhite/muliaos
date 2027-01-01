//! 用密钥对签名：内容解成人看得懂的样子，拼出待签的字节，签好后拼成结果。纯函数。
//!
//! 谁拿着私钥谁签（[`Key::sign`]，或用户的浏览器），签的只是 [`Content::to_sign`] 给的字节；
//! 签名交回来先核对是记下的那把钥匙签的（[`Content::finish`]）。内容怎么解、怎么拼只在这里有一份。

mod eth;
mod solana;
pub mod ssh;

use base64::prelude::{BASE64_STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use num_bigint::BigUint;
use num_traits::{Pow, Zero};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Algorithm {
    /// SSH CA、Solana
    Ed25519,
    /// 以太坊
    Secp256k1,
}

impl Algorithm {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::Secp256k1 => "secp256k1",
        }
    }
}

impl std::str::FromStr for Algorithm {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "ed25519" => Ok(Self::Ed25519),
            "secp256k1" => Ok(Self::Secp256k1),
            _ => Err(format!("the algorithm is ed25519 or secp256k1, not {s}")),
        }
    }
}

/// 密钥对的公开身份，从私钥算出来的。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Identity {
    pub algorithm: Algorithm,
    /// ed25519 是公钥的 base58（就是 Solana 地址），secp256k1 是以太坊地址
    pub address: String,
}

impl Identity {
    /// 核对写法。
    pub fn parse(algorithm: Algorithm, address: &str) -> Result<Self, String> {
        let address = match algorithm {
            Algorithm::Secp256k1 => eth::Address::parse(address)?.to_string(),
            Algorithm::Ed25519 => solana::base58(&public(address)?),
        };
        Ok(Self { algorithm, address })
    }

    /// 给人看的。
    pub fn rows(&self) -> Vec<Row> {
        match self.algorithm {
            Algorithm::Secp256k1 => vec![Row::new("以太坊地址", &self.address)],
            Algorithm::Ed25519 => {
                let line = public(&self.address).map_or_else(|why| why, |key| ssh::public_line(&key));
                vec![Row::new("Solana 地址", &self.address), Row::new("SSH 公钥", line)]
            }
        }
    }
}

fn public(address: &str) -> Result<[u8; 32], String> {
    let bytes = bs58::decode(address).into_vec().map_err(|_| "ed25519 公钥要是 base58")?;
    bytes.try_into().map_err(|_| "ed25519 公钥应是 32 字节".into())
}

/// 给人看的一行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Row {
    pub label: String,
    pub value: String,
}

impl Row {
    fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self { label: label.into(), value: value.into() }
    }
}

// ---- 私钥 ----

pub enum Key {
    Ed25519(SigningKey),
    Secp256k1(k256::ecdsa::SigningKey),
}

impl Key {
    /// 认得的写法：ed25519 是不带口令的 OpenSSH 私钥文件，或 Solana 私钥（JSON 数组或 base58）；secp256k1 是 64 位十六进制。
    pub fn read(algorithm: Algorithm, text: &str) -> Result<Self, String> {
        let text = text.trim();
        match algorithm {
            Algorithm::Ed25519 if text.contains("OPENSSH PRIVATE KEY") => {
                let seed = ssh::read_private(text).map_err(|e| format!("不是认得的 OpenSSH 私钥：{e}"))?;
                Ok(Self::Ed25519(SigningKey::from_bytes(&seed)))
            }
            Algorithm::Ed25519 => {
                let bytes = match text.starts_with('[') {
                    true => serde_json::from_str::<Vec<u8>>(text).ok(),
                    false => bs58::decode(text).into_vec().ok(),
                };
                let pair: Option<[u8; 64]> = bytes.and_then(|b| b.try_into().ok());
                let pair = pair.ok_or("不是认得的 ed25519 私钥（OpenSSH 私钥文件，或 64 字节的 Solana 私钥）")?;
                let key = SigningKey::from_keypair_bytes(&pair).map_err(|_| "私钥与里面带的公钥对不上")?;
                Ok(Self::Ed25519(key))
            }
            Algorithm::Secp256k1 => {
                let key = eth::unhex(text).ok().filter(|b| b.len() == 32);
                let key = key.and_then(|b| k256::ecdsa::SigningKey::from_slice(&b).ok());
                Ok(Self::Secp256k1(key.ok_or("不是认得的以太坊私钥（64 位十六进制，在有效范围内）")?))
            }
        }
    }

    pub fn identity(&self) -> Identity {
        match self {
            Self::Ed25519(key) => {
                Identity { algorithm: Algorithm::Ed25519, address: solana::base58(key.verifying_key().as_bytes()) }
            }
            Self::Secp256k1(key) => {
                Identity { algorithm: Algorithm::Secp256k1, address: address_of(key.verifying_key()).to_string() }
            }
        }
    }

    /// 签 [`Content::to_sign`] 给的字节。
    pub fn sign(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Self::Ed25519(key) => Ok(key.sign(bytes).to_bytes().to_vec()),
            Self::Secp256k1(key) => {
                let (signature, parity) = key.sign_prehash_recoverable(bytes).map_err(|e| e.to_string())?;
                let mut out = signature.to_bytes().to_vec();
                out.push(parity.to_byte());
                Ok(out)
            }
        }
    }
}

fn address_of(key: &k256::ecdsa::VerifyingKey) -> eth::Address {
    eth::Address::of_public(&key.to_encoded_point(false).as_bytes()[1..])
}

// ---- 内容 ----

/// 要签什么，agent 写的。数值是十进制或 0x 十六进制的字符串。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Draft {
    /// 以太坊 EIP-1559（type 2）交易
    EthTransaction {
        /// 链编号
        chain_id: String,
        nonce: String,
        /// 收款或合约地址；建合约不填
        to: Option<String>,
        /// 金额，单位 wei；缺省 0
        value: Option<String>,
        /// 调用数据，0x 十六进制
        data: Option<String>,
        /// gas 上限
        gas: String,
        /// 每单位 gas 最高费用，wei
        max_fee_per_gas: String,
        /// 每单位 gas 小费，wei
        max_priority_fee_per_gas: String,
        /// EIP-2930 访问列表
        #[serde(default)]
        access_list: Vec<Access>,
    },
    /// 以太坊 legacy 交易（EIP-155，签名带链编号）：只有不支持 EIP-1559 的链才用
    EthLegacyTransaction {
        /// 链编号
        chain_id: String,
        nonce: String,
        /// 收款或合约地址；建合约不填
        to: Option<String>,
        /// 金额，单位 wei；缺省 0
        value: Option<String>,
        /// 调用数据，0x 十六进制
        data: Option<String>,
        /// gas 上限
        gas: String,
        /// gas 价格，wei
        gas_price: String,
    },
    /// EIP-191 personal_sign 消息
    EthMessage {
        message: String,
        /// message 的写法，缺省 utf8
        #[serde(default)]
        encoding: Encoding,
    },
    /// EIP-712 结构化数据（eth_signTypedData_v4）
    EthTypedData {
        /// 完整的 JSON 文本：types、primaryType、domain、message
        typed_data: String,
    },
    /// Solana 交易（legacy 或 v0）
    SolanaTransaction {
        /// 序列化的交易，base64；签名位可以空着，也可以已有别人的签名
        transaction: String,
    },
    /// Solana 链下消息（钱包的 signMessage）；不能是交易的消息
    SolanaMessage {
        message: String,
        /// message 的写法，缺省 utf8
        #[serde(default)]
        encoding: Encoding,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Access {
    address: String,
    #[serde(default)]
    storage_keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    #[default]
    Utf8,
    Hex,
}

/// 存得下来的签名内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Signable {
    Draft { draft: Draft },
    Certificate { request: ssh::Request },
}

impl Signable {
    pub fn read(&self) -> Result<Content, String> {
        match self {
            Self::Draft { draft } => draft.read(),
            Self::Certificate { request } => Ok(Content::Certificate(request.clone())),
        }
    }
}

/// 读懂了、能签的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Certificate(ssh::Request),
    EthTransaction(eth::Transaction),
    EthMessage(Message),
    EthTypedData(eth::TypedData),
    SolanaTransaction(solana::Transaction),
    SolanaMessage(Message),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    bytes: Vec<u8>,
    shown: String,
}

impl Message {
    fn read(text: &str, encoding: Encoding) -> Result<Self, String> {
        match encoding {
            Encoding::Utf8 => Ok(Self { bytes: text.into(), shown: text.into() }),
            Encoding::Hex => {
                let bytes = eth::unhex(text).map_err(|e| format!("message：{e}"))?;
                Ok(Self { shown: format!("{} 字节 {}", bytes.len(), eth::hex(&bytes)), bytes })
            }
        }
    }
}

impl Draft {
    /// 哪个字段不对就点名哪个。
    pub fn read(&self) -> Result<Content, String> {
        fn field<T>(name: &str, read: Result<T, String>) -> Result<T, String> {
            read.map_err(|why| format!("{name}：{why}"))
        }
        let number = |name: &str, text: &str| field(name, eth::quantity(text));
        let amount = |text: &Option<String>| text.as_deref().map_or(Ok(BigUint::zero()), |t| number("value", t));
        let target = |to: &Option<String>, data: &Option<String>| {
            let data = field("data", eth::unhex(data.as_deref().unwrap_or_default()))?;
            let to = to.as_deref().filter(|to| !to.trim().is_empty());
            let to = to.map(|to| field("to", eth::Address::parse(to))).transpose()?;
            // 没有初始化代码的建合约只会是漏填了收款地址，签出来金额会进一个取不出的空合约
            if to.is_none() && data.is_empty() {
                return Err("to：没填收款地址且没有 data（建合约要带初始化代码）".to_string());
            }
            Ok((to, data))
        };
        Ok(match self {
            Self::EthTransaction {
                chain_id,
                nonce,
                to,
                value,
                data,
                gas,
                max_fee_per_gas,
                max_priority_fee_per_gas,
                access_list,
            } => {
                let (to, data) = target(to, data)?;
                let key = |text: &String| {
                    let bytes = field("access_list.storage_keys", eth::unhex(text))?;
                    bytes.try_into().map_err(|_| "access_list.storage_keys：要是 32 字节".to_string())
                };
                let access = |Access { address, storage_keys }: &Access| {
                    let address = field("access_list.address", eth::Address::parse(address))?;
                    Ok((address, storage_keys.iter().map(key).collect::<Result<_, String>>()?))
                };
                Content::EthTransaction(eth::Transaction {
                    chain: number("chain_id", chain_id)?,
                    nonce: number("nonce", nonce)?,
                    gas: number("gas", gas)?,
                    to,
                    value: amount(value)?,
                    data,
                    fees: eth::Fees::Dynamic {
                        max: number("max_fee_per_gas", max_fee_per_gas)?,
                        priority: number("max_priority_fee_per_gas", max_priority_fee_per_gas)?,
                        access: access_list.iter().map(access).collect::<Result<_, String>>()?,
                    },
                })
            }
            Self::EthLegacyTransaction { chain_id, nonce, to, value, data, gas, gas_price } => {
                let (to, data) = target(to, data)?;
                Content::EthTransaction(eth::Transaction {
                    chain: number("chain_id", chain_id)?,
                    nonce: number("nonce", nonce)?,
                    gas: number("gas", gas)?,
                    to,
                    value: amount(value)?,
                    data,
                    fees: eth::Fees::Legacy { price: number("gas_price", gas_price)? },
                })
            }
            Self::EthMessage { message, encoding } => Content::EthMessage(Message::read(message, *encoding)?),
            Self::EthTypedData { typed_data } => {
                Content::EthTypedData(field("typed_data", eth::TypedData::parse(typed_data))?)
            }
            Self::SolanaTransaction { transaction } => {
                let wire = BASE64_STANDARD.decode(transaction.trim()).map_err(|_| "不是 base64".to_string());
                let parsed = wire.and_then(|wire| solana::Transaction::parse(&wire));
                Content::SolanaTransaction(field("transaction", parsed)?)
            }
            Self::SolanaMessage { message, encoding } => {
                let message = Message::read(message, *encoding)?;
                // ed25519 直接签原始字节，同一把钥匙又可能是 SSH CA：不能以「签消息」的名义签出交易或证书
                if solana::is_message(&message.bytes) {
                    return Err("message：这段字节是一笔 Solana 交易的消息，签交易用 solana_transaction".into());
                }
                if ssh::is_ours(&message.bytes) {
                    return Err("message：这段字节是 SSH 用的，签证书用 ssh_certificate".into());
                }
                Content::SolanaMessage(message)
            }
        })
    }
}

impl Content {
    pub fn algorithm(&self) -> Algorithm {
        match self {
            Self::Certificate(_) | Self::SolanaTransaction(_) | Self::SolanaMessage(_) => Algorithm::Ed25519,
            Self::EthTransaction(_) | Self::EthMessage(_) | Self::EthTypedData(_) => Algorithm::Secp256k1,
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Certificate(_) => "签 SSH 证书",
            Self::EthTransaction(_) => "签以太坊交易",
            Self::EthMessage(_) => "签以太坊消息（EIP-191）",
            Self::EthTypedData(_) => "签以太坊结构化数据（EIP-712）",
            Self::SolanaTransaction(_) => "签 Solana 交易",
            Self::SolanaMessage(_) => "签 Solana 消息",
        }
    }

    /// 从内容本身解出来的，不采信 agent 写的说明。
    pub fn rows(&self) -> Vec<Row> {
        match self {
            Self::Certificate(r) => vec![
                Row::new("可登", r.logins.join("  ")),
                Row::new("有效", format!("{} 分钟（从签发时算起）", r.minutes)),
                Row::new("来源", r.source.as_deref().unwrap_or("不限")),
                Row::new("记录", &r.label),
            ],
            Self::EthTransaction(tx) => tx.rows(),
            Self::EthMessage(m) => {
                vec![Row::new("消息", &m.shown), Row::new("摘要", eth::hex(&eth::personal_digest(&m.bytes)))]
            }
            Self::EthTypedData(data) => data.rows(),
            Self::SolanaTransaction(tx) => tx.rows(),
            Self::SolanaMessage(m) => vec![Row::new("消息", &m.shown)],
        }
    }

    /// 待签的字节：ed25519 直接签它，secp256k1 签的是这 32 字节摘要。`at`（epoch 秒）只有证书用得上。
    pub fn to_sign(&self, signer: &Identity, at: i64) -> Result<Vec<u8>, String> {
        if signer.algorithm != self.algorithm() {
            return Err(format!("{}要用 {:?} 的密钥对", self.title(), self.algorithm()));
        }
        Ok(match self {
            Self::Certificate(r) => r.to_sign(&public(&signer.address)?, at)?,
            Self::EthTransaction(tx) => tx.digest().into(),
            Self::EthMessage(m) => eth::personal_digest(&m.bytes).into(),
            Self::EthTypedData(data) => data.digest.into(),
            Self::SolanaTransaction(tx) => {
                tx.position(&public(&signer.address)?)?;
                tx.message.clone()
            }
            Self::SolanaMessage(m) => m.bytes.clone(),
        })
    }

    /// 核对签名，拼成给 agent 的结果。`at` 同 [`Self::to_sign`] 那次的。
    pub fn finish(&self, signer: &Identity, at: i64, signature: &[u8]) -> Result<String, String> {
        let bytes = self.to_sign(signer, at)?;
        let wrong = || format!("签名不是 {} 签的，或签的不是这份内容", signer.address);
        let pretty = |value| serde_json::to_string_pretty(&value).expect("it is JSON");
        let ed25519 = || {
            let (key, signature) = (public(&signer.address)?, signature.try_into().map_err(|_| wrong())?);
            let verifier = VerifyingKey::from_bytes(&key).map_err(|_| wrong())?;
            verifier.verify_strict(&bytes, &ed25519_dalek::Signature::from_bytes(&signature)).map_err(|_| wrong())?;
            Ok::<_, String>((key, signature))
        };
        let secp256k1 = || {
            let signature: eth::Signature = signature.try_into().map_err(|_| wrong())?;
            let parity = k256::ecdsa::RecoveryId::from_byte(signature[64]).filter(|id| !id.is_x_reduced());
            let plain = k256::ecdsa::Signature::from_slice(&signature[..64]).ok().filter(|s| s.normalize_s().is_none());
            let (Some(parity), Some(plain)) = (parity, plain) else { return Err(wrong()) };
            let key = k256::ecdsa::VerifyingKey::recover_from_prehash(&bytes, &plain, parity).map_err(|_| wrong())?;
            if address_of(&key).to_string() != signer.address {
                return Err(wrong());
            }
            Ok(signature)
        };
        let digest_signed = || {
            let mut rsv = secp256k1()?;
            rsv[64] += 27;
            Ok(pretty(json!({
                "address": signer.address, "signature": eth::hex(&rsv), "digest": eth::hex(&bytes)
            })))
        };
        match self {
            Self::Certificate(r) => ed25519().and_then(|(ca, signature)| r.signed(&ca, at, &signature)),
            Self::EthTransaction(tx) => {
                let raw = tx.signed(&secp256k1()?);
                Ok(pretty(json!({
                    "from": signer.address,
                    "transaction_hash": eth::hex(&eth::keccak(&raw)),
                    "raw_transaction": eth::hex(&raw),
                })))
            }
            Self::EthMessage(_) | Self::EthTypedData(_) => digest_signed(),
            Self::SolanaTransaction(tx) => {
                let (key, signature) = ed25519()?;
                Ok(pretty(json!({
                    "public_key": signer.address,
                    "signature": solana::base58(&signature),
                    "transaction": BASE64_STANDARD.encode(tx.signed(tx.position(&key)?, signature)),
                })))
            }
            Self::SolanaMessage(_) => {
                let (_, signature) = ed25519()?;
                Ok(pretty(json!({ "public_key": signer.address, "signature": solana::base58(&signature) })))
            }
        }
    }
}

/// 以 10^`places` 为单位的小数写法。
fn decimal(n: &BigUint, places: u32) -> String {
    let unit = BigUint::from(10u8).pow(places);
    let (whole, rest) = (n / &unit, n % &unit);
    if rest.is_zero() {
        return whole.to_string();
    }
    let rest = format!("{rest:0>width$}", width = places as usize, rest = rest.to_string());
    format!("{whole}.{}", rest.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// 用 ethers、@solana/web3.js、tweetnacl 生成的。
    fn vectors() -> Value {
        serde_json::from_str(include_str!("vectors.json")).unwrap()
    }

    fn draft(json: Value) -> Draft {
        serde_json::from_value(json).unwrap()
    }

    fn sign(key: &Key, draft: &Draft) -> Value {
        let (content, signer) = (draft.read().unwrap(), key.identity());
        let signature = key.sign(&content.to_sign(&signer, 0).unwrap()).unwrap();
        serde_json::from_str(&content.finish(&signer, 0, &signature).unwrap()).unwrap()
    }

    fn typed(v: &Value) -> Value {
        let data = &v["typedData"];
        json!(data.as_str().map_or_else(|| data.to_string(), str::to_string))
    }

    const TO: &str = "0x3535353535353535353535353535353535353535";
    const TOKEN: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";

    #[test]
    fn ethereum_signatures_match_ethers() {
        let v = vectors();
        let text = v["ethKey"].as_str().unwrap();
        let key = Key::read(Algorithm::Secp256k1, text).unwrap();
        assert_eq!(key.identity().address, v["ethAddress"]);
        let call = format!("0xa9059cbb{:0>64}{:0>64}", &TO[2..], "a");
        let eip1559 = |chain: &str, nonce: &str, tip: &str, max: &str, gas: &str, more: Value| {
            let mut all = json!({ "kind": "eth_transaction", "chain_id": chain, "nonce": nonce, "gas": gas,
                "max_priority_fee_per_gas": tip, "max_fee_per_gas": max });
            all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            draft(all)
        };
        let ether = "1000000000000000000";
        let access = json!([{ "address": TOKEN, "storage_keys": [format!("0x{:0>64}", 1)] }]);
        let all = [
            ("eip1559", eip1559("1", "7", "0x59682f00", "30000000000", "21000", json!({ "to": TO, "value": ether }))),
            (
                "eip1559b",
                eip1559(
                    "8453",
                    "0",
                    "1",
                    "2000000",
                    "100000",
                    json!({ "to": TOKEN, "data": call, "access_list": access }),
                ),
            ),
            ("eip1559c", eip1559("11155111", "300", "0", "1", "53000", json!({ "data": "0x6000" }))),
            (
                "legacy",
                draft(json!({ "kind": "eth_legacy_transaction", "chain_id": "1", "nonce": "9", "gas": "21000",
                    "gas_price": "20000000000", "to": TO, "value": ether })),
            ),
        ];
        for (name, draft) in &all {
            let signed = sign(&key, draft);
            assert_eq!(signed["raw_transaction"], v[name]["raw"], "{name}");
            assert_eq!(signed["transaction_hash"], v[name]["hash"], "{name}");
        }
        let rows = all[1].1.read().unwrap().rows();
        assert!(rows.iter().any(|r| r.value.contains(&format!("transfer：给 {TO} 10（最小单位）"))), "{rows:?}");
        for (name, encoding) in [("personalText", "utf8"), ("personalHex", "hex")] {
            let message = json!({ "kind": "eth_message", "message": v[name]["message"], "encoding": encoding });
            assert_eq!(sign(&key, &draft(message))["signature"], v[name]["sig"], "{name}");
        }
        for name in ["mail", "safe", "complex"] {
            let data = json!({ "kind": "eth_typed_data", "typed_data": typed(&v[name]) });
            let signed = sign(&key, &draft(data));
            assert_eq!((&signed["digest"], &signed["signature"]), (&v[name]["digest"], &v[name]["sig"]), "{name}");
        }
    }

    #[test]
    fn typed_data_that_does_not_fit_its_types_is_refused() {
        let v = vectors();
        let mail: Value = serde_json::from_str(typed(&v["mail"]).as_str().unwrap()).unwrap();
        let digest = |data: &Value| eth::TypedData::parse(&data.to_string()).map(|d| eth::hex(&d.digest));
        let change = |at: &str, to: Value| {
            let mut data = mail.clone();
            *data.pointer_mut(at).unwrap() = to;
            digest(&data)
        };
        let mut inferred = mail.clone();
        inferred["types"].as_object_mut().unwrap().remove("EIP712Domain");
        assert_eq!(digest(&inferred).unwrap(), v["mail"]["digest"].as_str().unwrap());
        let mut extra = mail.clone();
        extra["message"]["extra"] = json!(1);
        assert!(digest(&extra).unwrap_err().contains("extra"));
        let mut missing = mail.clone();
        missing["message"].as_object_mut().unwrap().remove("contents");
        assert!(digest(&missing).unwrap_err().contains("contents"));
        assert!(change("/domain/chainId", json!(-1)).unwrap_err().contains("范围"));
        assert!(change("/primaryType", json!("EIP712Domain")).is_err());
        let one = |kind: &str, x: Value| {
            let types = json!({ "A": [{ "name": "x", "type": kind }] });
            digest(&json!({ "types": types, "primaryType": "A", "domain": {}, "message": { "x": x } }))
        };
        for (kind, good, bad) in [
            ("uint8", json!(255), json!(256)),
            ("int8", json!("-128"), json!("-129")),
            ("bytes4", json!("0x01020304"), json!("0x0102")),
            ("uint256", json!("99999999999999999999999"), json!(1e30)),
            ("bool[2]", json!([true, false]), json!([true])),
            ("address", json!(TO), json!("0x35")),
        ] {
            assert!(one(kind, good).is_ok() && one(kind, bad).is_err(), "{kind}");
        }
        assert!(one("strin", json!("x")).is_err() && one("uint7", json!(1)).is_err());
        let endless = json!({ "A": [{ "name": "x", "type": "A" }] });
        let deep = (0..100).fold(json!({}), |inner, _| json!({ "x": inner }));
        assert!(digest(&json!({ "types": endless, "primaryType": "A", "domain": {}, "message": deep })).is_err());
    }

    #[test]
    fn solana_signatures_match_web3_js() {
        let v = vectors();
        let (array, text) = (&v["solana"]["secretKeyJson"], v["solana"]["secretKeyB58"].as_str().unwrap());
        let array = array.as_str().map_or_else(|| array.to_string(), str::to_string);
        let key = Key::read(Algorithm::Ed25519, &array).unwrap();
        assert_eq!(key.identity().address, v["solana"]["publicKey"]);
        let transaction = |wire: &Value| draft(json!({ "kind": "solana_transaction", "transaction": wire }));
        for name in ["solanaLegacy", "solanaV0", "solanaMulti"] {
            let signed = sign(&key, &transaction(&v[name]["unsigned"]));
            assert_eq!((&signed["transaction"], &signed["signature"]), (&v[name]["signed"], &v[name]["signature"]));
        }
        let message = |text: &str, encoding: &str| {
            draft(json!({ "kind": "solana_message", "message": text, "encoding": encoding }))
        };
        let signed = sign(
            &Key::read(Algorithm::Ed25519, text).unwrap(),
            &message(v["solanaMessage"]["message"].as_str().unwrap(), "utf8"),
        );
        assert_eq!(signed["signature"], v["solanaMessage"]["signature"]);

        let Content::SolanaTransaction(tx) = transaction(&v["solanaLegacy"]["unsigned"]).read().unwrap() else {
            panic!()
        };
        let shown: String = tx.rows().into_iter().map(|r| r.value + "\n").collect();
        assert!(shown.contains("System 转账 1.23456789 SOL（1234567890 lamports）"), "{shown}");
        assert!(shown.contains("ComputeBudget 设优先费 1000"), "{shown}");
        let stranger = Key::Ed25519(SigningKey::from_bytes(&[1; 32])).identity();
        assert!(Content::SolanaTransaction(tx.clone()).to_sign(&stranger, 0).unwrap_err().contains("不需要"));
        assert!(message(&eth::hex(&tx.message), "hex").read().unwrap_err().contains("solana_transaction"));
        // 还不认得的消息版本，和 SSH 认的各种字节
        let refused = |bytes: &[u8]| message(&eth::hex(bytes), "hex").read().is_err();
        assert!(refused(b"\x81something new"));
        for kind in ["ssh-ed25519", "ecdsa-sha2-nistp256", "ssh-rsa", "sk-ssh-ed25519", "sk-ecdsa-sha2-nistp256"] {
            assert!(refused(format!("\0\0\0\x20{kind}-cert-v01@openssh.com…").as_bytes()), "{kind}");
        }
        assert!(refused(b"SSHSIG\0\0\0\x04file") && !refused("普通的话".as_bytes()));
        let wire = BASE64_STANDARD.decode(v["solanaV0"]["unsigned"].as_str().unwrap()).unwrap();
        assert!(solana::Transaction::parse(&wire[..wire.len() - 1]).is_err());
        assert!(solana::Transaction::parse(&[wire, vec![0]].concat()).is_err());
    }

    #[test]
    fn a_signature_by_another_key_or_over_something_else_is_refused() {
        let v = vectors();
        let mine = Key::read(Algorithm::Secp256k1, v["ethKey"].as_str().unwrap()).unwrap();
        let other = Key::read(Algorithm::Secp256k1, &"11".repeat(32)).unwrap();
        let message = |text: &str| draft(json!({ "kind": "eth_message", "message": text })).read().unwrap();
        let (content, signer) = (message("转 1 元"), mine.identity());
        let bytes = content.to_sign(&signer, 0).unwrap();
        assert!(content.finish(&signer, 0, &mine.sign(&bytes).unwrap()).is_ok());
        assert!(content.finish(&signer, 0, &other.sign(&bytes).unwrap()).is_err());
        assert!(message("转 9 元").finish(&signer, 0, &mine.sign(&bytes).unwrap()).is_err());
        assert!(content.finish(&signer, 0, b"short").is_err());

        let bad = [
            (Algorithm::Secp256k1, format!("0x{}", "f".repeat(64))),
            (Algorithm::Secp256k1, "0".repeat(64)),
            (Algorithm::Ed25519, "abc".into()),
        ];
        assert!(bad.iter().all(|(algorithm, text)| Key::read(*algorithm, text).is_err()));
        assert!(Identity::parse(Algorithm::Secp256k1, "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d35A").is_err());
        let no_target =
            json!({ "kind": "eth_legacy_transaction", "chain_id": "1", "nonce": "0", "gas": "1", "gas_price": "1" });
        assert!(draft(no_target).read().unwrap_err().contains("没填收款地址"));
        assert_eq!(decimal(&BigUint::from(10_500u32), 3), "10.5");
    }
}
