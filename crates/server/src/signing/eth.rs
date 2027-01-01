//! 以太坊：地址、数值、交易（EIP-1559 与 EIP-155 legacy）、EIP-191 消息、EIP-712 结构化数据。只有编码与摘要，不含签名。

use std::collections::{BTreeMap, BTreeSet};

use num_bigint::{BigInt, BigUint, Sign};
use num_traits::{One, ToPrimitive, Zero};
use serde_json::{Map, Value};
use sha3::{Digest, Keccak256};

use super::{Row, decimal};

pub fn keccak(bytes: impl AsRef<[u8]>) -> [u8; 32] {
    Keccak256::digest(bytes).into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::from("0x"), |text, b| text + &format!("{b:02x}"))
}

/// 读十六进制，可带 0x。
pub fn unhex(text: &str) -> Result<Vec<u8>, String> {
    let text = text.trim();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("不是十六进制".into());
    }
    if !digits.len().is_multiple_of(2) {
        return Err("十六进制的位数要是偶数".into());
    }
    let pair = |i| u8::from_str_radix(&digits[i..i + 2], 16).expect("just checked");
    Ok((0..digits.len()).step_by(2).map(pair).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address(pub [u8; 20]);

impl Address {
    /// 大小写混写的按 EIP-55 核对。
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let bytes = text.strip_prefix("0x").and_then(|_| unhex(text).ok()).and_then(|b| b.try_into().ok());
        let Some(address) = bytes.map(Self) else {
            return Err(format!("地址要是 0x 加 40 位十六进制：{text}"));
        };
        let digits = &text[2..];
        let mixed = digits.bytes().any(|b| b.is_ascii_uppercase()) && digits.bytes().any(|b| b.is_ascii_lowercase());
        if mixed && address.to_string() != text {
            return Err(format!("地址的大小写校验（EIP-55）不对：{text}"));
        }
        Ok(address)
    }

    /// 未压缩公钥（去掉 0x04 前缀的 64 字节）对应的地址。
    pub fn of_public(xy: &[u8]) -> Self {
        Self(keccak(xy)[12..].try_into().expect("32 - 12"))
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lower = hex(&self.0);
        let hash = keccak(&lower[2..]);
        f.write_str("0x")?;
        for (i, c) in lower[2..].chars().enumerate() {
            let nibble = (hash[i / 2] >> (4 * (1 - i % 2))) & 0xf;
            write!(f, "{}", if nibble >= 8 { c.to_ascii_uppercase() } else { c })?;
        }
        Ok(())
    }
}

/// 0 到 2²⁵⁶−1 的整数：十进制，或 0x 十六进制。
pub fn quantity(text: &str) -> Result<BigUint, String> {
    let n = unsigned(text.trim()).ok_or_else(|| format!("不是非负整数（十进制或 0x 十六进制）：{text}"))?;
    if n.bits() > 256 {
        return Err(format!("数值要在 0 到 2^256-1 之间：{text}"));
    }
    Ok(n)
}

fn unsigned(text: &str) -> Option<BigUint> {
    let (digits, radix) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) => (digits, 16),
        None => (text, 10),
    };
    let valid = !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
    valid.then(|| BigUint::parse_bytes(digits.as_bytes(), radix)).flatten()
}

// ---- RLP ----

enum Rlp {
    Bytes(Vec<u8>),
    List(Vec<Rlp>),
}

impl Rlp {
    fn uint(n: &BigUint) -> Self {
        Self::Bytes(minimal(n))
    }

    fn encode(&self) -> Vec<u8> {
        let (base, body) = match self {
            Self::Bytes(bytes) if bytes.len() == 1 && bytes[0] < 0x80 => return bytes.clone(),
            Self::Bytes(bytes) => (0x80, bytes.clone()),
            Self::List(items) => (0xc0, items.iter().flat_map(Self::encode).collect()),
        };
        let short = u8::try_from(body.len()).ok().filter(|len| *len < 56);
        let mut out = match short {
            Some(len) => vec![base + len],
            None => {
                let len = minimal(&BigUint::from(body.len()));
                let mut head = vec![base + 55 + u8::try_from(len.len()).expect("at most 8 bytes")];
                head.extend(len);
                head
            }
        };
        out.extend(body);
        out
    }
}

/// 去掉前导零的大端字节，0 是空串。
fn minimal(n: &BigUint) -> Vec<u8> {
    if n.is_zero() { vec![] } else { n.to_bytes_be() }
}

fn word(n: &BigUint) -> [u8; 32] {
    let bytes = minimal(n);
    let mut word = [0; 32];
    word[32 - bytes.len()..].copy_from_slice(&bytes);
    word
}

// ---- 交易 ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub chain: BigUint,
    pub nonce: BigUint,
    pub gas: BigUint,
    /// 没有就是建合约
    pub to: Option<Address>,
    pub value: BigUint,
    pub data: Vec<u8>,
    pub fees: Fees,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fees {
    /// EIP-1559
    Dynamic { max: BigUint, priority: BigUint, access: Vec<(Address, Vec<[u8; 32]>)> },
    /// EIP-155，签名里带链编号
    Legacy { price: BigUint },
}

/// secp256k1 签名：r、s 各 32 字节，再加恢复位（0 或 1）。
pub type Signature = [u8; 65];

impl Transaction {
    pub fn digest(&self) -> [u8; 32] {
        keccak(self.encode(None))
    }

    /// 带上签名，可以直接广播。
    pub fn signed(&self, signature: &Signature) -> Vec<u8> {
        self.encode(Some(signature))
    }

    fn encode(&self, signature: Option<&Signature>) -> Vec<u8> {
        let parts = signature.map(|all| {
            (BigUint::from_bytes_be(&all[..32]), BigUint::from_bytes_be(&all[32..64]), BigUint::from(all[64]))
        });
        let to = Rlp::Bytes(self.to.map_or(vec![], |to| to.0.to_vec()));
        let (value, data) = (Rlp::uint(&self.value), Rlp::Bytes(self.data.clone()));
        match &self.fees {
            Fees::Dynamic { max, priority, access } => {
                let entry = |(address, keys): &(Address, Vec<[u8; 32]>)| {
                    let keys = keys.iter().map(|k| Rlp::Bytes(k.to_vec())).collect();
                    Rlp::List(vec![Rlp::Bytes(address.0.to_vec()), Rlp::List(keys)])
                };
                let mut fields: Vec<_> =
                    [&self.chain, &self.nonce, priority, max, &self.gas].into_iter().map(Rlp::uint).collect();
                fields.extend([to, value, data, Rlp::List(access.iter().map(entry).collect())]);
                if let Some((r, s, parity)) = &parts {
                    fields.extend([parity, r, s].map(Rlp::uint));
                }
                let mut out = vec![2];
                out.extend(Rlp::List(fields).encode());
                out
            }
            Fees::Legacy { price } => {
                let mut fields: Vec<_> = [&self.nonce, price, &self.gas].into_iter().map(Rlp::uint).collect();
                fields.extend([to, value, data]);
                let tail = match parts {
                    None => [self.chain.clone(), BigUint::zero(), BigUint::zero()],
                    Some((r, s, parity)) => [&self.chain * 2u8 + 35u8 + parity, r, s],
                };
                fields.extend(tail.iter().map(Rlp::uint));
                Rlp::List(fields).encode()
            }
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let gwei = |n: &BigUint| format!("{} gwei", decimal(n, 9));
        let (kind, fees, price) = match &self.fees {
            Fees::Dynamic { max, priority, .. } => {
                ("EIP-1559", vec![Row::new("最高费率", gwei(max)), Row::new("小费", gwei(priority))], max)
            }
            Fees::Legacy { price } => ("legacy", vec![Row::new("gas 价格", gwei(price))], price),
        };
        let data = match self.data.len() {
            0 => "无".into(),
            n => format!("{n} 字节，函数选择器 {}\n{}", hex(&self.data[..n.min(4)]), hex(&self.data)),
        };
        let call = token_call(&self.data).map(|call| format!("；{call}")).unwrap_or_default();
        let mut rows = vec![
            Row::new("链", chain_label(&self.chain)),
            Row::new("目标", self.to.map_or("（建合约）".into(), |to| to.to_string())),
            Row::new("金额", format!("{}（原生币；{} wei）{call}", decimal(&self.value, 18), self.value)),
            Row::new("调用数据", data),
            Row::new("类型", kind),
            Row::new("nonce", self.nonce.to_string()),
            Row::new("gas 上限", self.gas.to_string()),
        ];
        rows.extend(fees);
        let most = &self.gas * price + &self.value;
        rows.push(Row::new("最多花费", format!("{}（gas 费上限加金额）", decimal(&most, 18))));
        if let Fees::Dynamic { access, .. } = &self.fees
            && !access.is_empty()
        {
            let line = |(address, keys): &(Address, Vec<[u8; 32]>)| {
                let keys: Vec<_> = keys.iter().map(|k| hex(k)).collect();
                format!("{address} {}", keys.join(" "))
            };
            rows.push(Row::new("访问列表", access.iter().map(line).collect::<Vec<_>>().join("\n")));
        }
        rows
    }
}

/// 认得代币与 NFT 合约最常见的几种调用。不知道代币的小数位，金额写最小单位。
fn token_call(data: &[u8]) -> Option<String> {
    let (selector, args) = data.split_at_checked(4)?;
    if args.len() % 32 != 0 {
        return None;
    }
    let args: Vec<_> = args.chunks(32).collect();
    let address = |word: &[u8]| match word[..12].iter().all(|b| *b == 0) {
        true => Address(word[12..].try_into().expect("32 - 12")).to_string(),
        false => hex(word),
    };
    let amount = |word: &[u8]| match word.iter().all(|b| *b == 0xff) {
        true => "无限".to_string(),
        false => format!("{}（最小单位）", BigUint::from_bytes_be(word)),
    };
    match (selector, args.as_slice()) {
        ([0xa9, 0x05, 0x9c, 0xbb], [to, n]) => {
            Some(format!("代币转账 transfer：给 {} {}（目标是代币合约）", address(to), amount(n)))
        }
        ([0x09, 0x5e, 0xa7, 0xb3], [who, n]) => {
            Some(format!("代币授权 approve：允许 {} 动用 {}", address(who), amount(n)))
        }
        ([0x23, 0xb8, 0x72, 0xdd], [from, to, n]) => {
            Some(format!("代币代转 transferFrom：从 {} 给 {} {}", address(from), address(to), amount(n)))
        }
        ([0xa2, 0x2c, 0xb4, 0x65], [who, yes]) => {
            let what = if yes.iter().all(|b| *b == 0) { "取消" } else { "允许" };
            Some(format!("全部授权 setApprovalForAll：{what} {} 动用这个合约里你的全部 NFT/代币", address(who)))
        }
        _ => None,
    }
}

fn chain_label(id: &BigUint) -> String {
    let name = match id.to_u64() {
        Some(1) => "Ethereum 主网",
        Some(10) => "Optimism",
        Some(56) => "BNB Chain",
        Some(100) => "Gnosis",
        Some(137) => "Polygon",
        Some(999) => "HyperEVM",
        Some(8453) => "Base",
        Some(17000) => "Holesky 测试网",
        Some(42161) => "Arbitrum One",
        Some(43114) => "Avalanche C",
        Some(59144) => "Linea",
        Some(80094) => "Berachain",
        Some(11155111) => "Sepolia 测试网",
        _ => return format!("链编号 {id}"),
    };
    format!("{name}（{id}）")
}

/// EIP-191 `personal_sign` 的摘要。
pub fn personal_digest(message: &[u8]) -> [u8; 32] {
    let mut all = format!("\x19Ethereum Signed Message:\n{}", message.len()).into_bytes();
    all.extend(message);
    keccak(all)
}

// ---- EIP-712 ----

/// 读的时候就算好摘要：类型写错、字段缺了或多了、数值越界的读不进来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedData {
    /// primaryType 的完整类型，含被引用的结构
    types: String,
    domain: Map<String, Value>,
    message: Map<String, Value>,
    pub digest: [u8; 32],
}

/// 每个结构的字段：名字与类型。
type Types = BTreeMap<String, Vec<(String, String)>>;

const DOMAIN: &str = "EIP712Domain";
/// 没声明 EIP712Domain 时，按这个顺序取 domain 里有的。
const DOMAIN_FIELDS: [(&str, &str); 5] = [
    ("name", "string"),
    ("version", "string"),
    ("chainId", "uint256"),
    ("verifyingContract", "address"),
    ("salt", "bytes32"),
];
/// 结构里套结构最多多少层。
const DEPTH: usize = 32;

impl TypedData {
    pub fn parse(text: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(text).map_err(|e| format!("不是 JSON：{e}"))?;
        let part = |name: &str| root.get(name).ok_or_else(|| format!("缺少 {name}"));
        let (domain, message) = (object(part("domain")?, "domain")?, object(part("message")?, "message")?);
        let primary = part("primaryType")?.as_str().ok_or("primaryType 要是字符串")?;
        if primary == DOMAIN {
            return Err(format!("primaryType 不能是 {DOMAIN}"));
        }
        let mut types = Types::new();
        for (name, fields) in object(part("types")?, "types")? {
            let field = |f: &Value| Some((f.get("name")?.as_str()?.to_string(), f.get("type")?.as_str()?.to_string()));
            let fields: Option<Vec<_>> = fields.as_array().and_then(|all| all.iter().map(field).collect());
            let fields = fields.ok_or_else(|| format!("types.{name} 要是数组，每项有字符串 name 与 type"))?;
            let names: BTreeSet<_> = fields.iter().map(|(name, _)| name).collect();
            if names.len() != fields.len() {
                return Err(format!("types.{name} 有重名的字段"));
            }
            types.insert(name.clone(), fields);
        }
        types.entry(DOMAIN.into()).or_insert_with(|| {
            let there = DOMAIN_FIELDS.into_iter().filter(|(name, _)| domain.contains_key(*name));
            there.map(|(name, kind)| (name.into(), kind.into())).collect()
        });
        if !types.contains_key(primary) {
            return Err(format!("types 里没有 primaryType {primary}"));
        }
        let mut all = vec![0x19, 0x01];
        all.extend(hash_struct(&types, DOMAIN, part("domain")?, "domain", 0)?);
        all.extend(hash_struct(&types, primary, part("message")?, "message", 0)?);
        Ok(Self {
            types: encode_type(&types, primary),
            domain: domain.clone(),
            message: message.clone(),
            digest: keccak(all),
        })
    }

    pub fn rows(&self) -> Vec<Row> {
        let chain = self.domain.get("chainId").and_then(|id| integer(id).ok()).and_then(|id| id.to_biguint());
        let pretty = |map: &Map<String, Value>| serde_json::to_string_pretty(map).expect("it is JSON already");
        let mut rows = vec![Row::new("类型", self.types.replace(')', ")\n").trim())];
        rows.extend(chain.map(|id| Row::new("链", chain_label(&id))));
        rows.push(Row::new("摘要", hex(&self.digest)));
        rows.push(Row::new("域", pretty(&self.domain)));
        rows.push(Row::new("内容", pretty(&self.message)));
        rows
    }
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    value.as_object().ok_or_else(|| format!("{what} 要是 JSON 对象"))
}

/// `Name(type1 name1,…)`，后面接按名字排序的被引用的结构。
fn encode_type(types: &Types, name: &str) -> String {
    fn collect<'a>(types: &'a Types, name: &str, seen: &mut BTreeSet<&'a str>) {
        for (_, kind) in types.get(name).into_iter().flatten() {
            let base = kind.split('[').next().unwrap_or_default();
            if let Some((base, _)) = types.get_key_value(base)
                && seen.insert(base)
            {
                collect(types, base, seen);
            }
        }
    }
    let one = |name: &str| {
        let fields: Vec<_> = types[name].iter().map(|(name, kind)| format!("{kind} {name}")).collect();
        format!("{name}({})", fields.join(","))
    };
    let mut used = BTreeSet::new();
    collect(types, name, &mut used);
    used.remove(name);
    used.into_iter().fold(one(name), |all, name| all + &one(name))
}

fn hash_struct(types: &Types, name: &str, value: &Value, path: &str, depth: usize) -> Result<[u8; 32], String> {
    if depth > DEPTH {
        return Err(format!("{path} 套得太深"));
    }
    let fields = types.get(name).ok_or_else(|| format!("{path}：types 里没有 {name}"))?;
    let value = object(value, path)?;
    if let Some(extra) = value.keys().find(|key| !fields.iter().any(|(name, _)| name == *key)) {
        return Err(format!("{path} 有 {name} 里没声明的字段：{extra}"));
    }
    let mut all = keccak(encode_type(types, name)).to_vec();
    for (field, kind) in fields {
        let value = value.get(field).ok_or_else(|| format!("{path} 缺少字段 {field}"))?;
        all.extend(encode_field(types, kind, value, &format!("{path}.{field}"), depth)?);
    }
    Ok(keccak(all))
}

/// 一个字段编码成 32 字节。
fn encode_field(types: &Types, kind: &str, value: &Value, path: &str, depth: usize) -> Result<[u8; 32], String> {
    let text = || value.as_str().ok_or_else(|| format!("{path} 要是字符串"));
    let at = |why: String| format!("{path}：{why}");
    if let Some((element, size)) = kind.strip_suffix(']').and_then(|kind| kind.rsplit_once('[')) {
        let items = value.as_array().ok_or_else(|| format!("{path} 要是数组"))?;
        if !size.is_empty() && size.parse() != Ok(items.len()) {
            return Err(format!("{path} 应有 {size} 项，实际 {}", items.len()));
        }
        let mut all = vec![];
        for (i, item) in items.iter().enumerate() {
            all.extend(encode_field(types, element, item, &format!("{path}[{i}]"), depth + 1)?);
        }
        return Ok(keccak(all));
    }
    if types.contains_key(kind) {
        return hash_struct(types, kind, value, path, depth + 1);
    }
    let sized = |prefix: &str| kind.strip_prefix(prefix).map(|size| size.parse::<u32>());
    let width = |bits: u32| match (8..=256).contains(&bits) && bits.is_multiple_of(8) {
        true => Ok(bits),
        false => Err(format!("{path}：整数位数要是 8 到 256 间 8 的倍数")),
    };
    match kind {
        "string" => Ok(keccak(text()?)),
        "bytes" => Ok(keccak(unhex(text()?).map_err(at)?)),
        "bool" => {
            let yes = value.as_bool().ok_or_else(|| format!("{path} 要是 true 或 false"))?;
            Ok(word(&BigUint::from(yes)))
        }
        "address" => {
            let mut word = [0; 32];
            word[12..].copy_from_slice(&Address::parse(text()?).map_err(at)?.0);
            Ok(word)
        }
        _ => {
            if let Some(Ok(size @ 1..=32)) = sized("bytes") {
                let (bytes, size) = (unhex(text()?).map_err(at)?, size as usize);
                if bytes.len() != size {
                    return Err(format!("{path} 要是 {size} 字节，实际 {}", bytes.len()));
                }
                let mut word = [0; 32];
                word[..size].copy_from_slice(&bytes);
                return Ok(word);
            }
            let (signed, bits) = match (kind, sized("uint"), sized("int")) {
                ("uint", ..) => (false, 256),
                ("int", ..) => (true, 256),
                (_, Some(Ok(bits)), _) => (false, width(bits)?),
                (_, _, Some(Ok(bits))) => (true, width(bits)?),
                _ => return Err(format!("{path}：不认得的类型 {kind}")),
            };
            let n = integer(value).map_err(|why| format!("{path} {why}"))?;
            let one = BigInt::one();
            let (low, high) = match signed {
                false => (BigInt::zero(), &one << bits),
                true => (-(&one << (bits - 1)), &one << (bits - 1)),
            };
            if n < low || n >= high {
                return Err(format!("{path} 超出 {kind} 的范围"));
            }
            let wrapped = if n.sign() == Sign::Minus { n + (&one << 256) } else { n };
            Ok(word(wrapped.magnitude()))
        }
    }
}

/// JSON 数字，或十进制、0x 十六进制的字符串，可带负号。
fn integer(value: &Value) -> Result<BigInt, String> {
    let text = match value {
        Value::Number(n) if n.is_f64() => return Err("太大或不是整数：大数写成字符串".into()),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => return Err("要是整数".into()),
    };
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => (Sign::Minus, digits),
        None => (Sign::Plus, text.as_str()),
    };
    let n = unsigned(digits).ok_or("要是整数")?;
    Ok(BigInt::from_biguint(sign, n))
}
