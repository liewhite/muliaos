//! Solana 交易的线上格式（legacy 与 v0）：读出要签的消息、填进签名、解成人能看懂的概要。

use num_bigint::BigUint;

use super::{Row, decimal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    signatures: Vec<[u8; 64]>,
    /// 要签的字节
    pub message: Vec<u8>,
    parsed: Message,
}

/// 账户表先是静态账户，v0 再接查找表里取出的可写、只读账户。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    /// 没有就是 legacy
    version: Option<u8>,
    signers: usize,
    readonly_signers: usize,
    readonly_others: usize,
    accounts: Vec<[u8; 32]>,
    blockhash: [u8; 32],
    instructions: Vec<Instruction>,
    lookups: Vec<Lookup>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Instruction {
    program: u8,
    accounts: Vec<u8>,
    data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Lookup {
    table: [u8; 32],
    writable: Vec<u8>,
    readonly: Vec<u8>,
}

pub fn base58(bytes: &[u8]) -> String {
    bs58::encode(bytes).into_string()
}

impl Transaction {
    pub fn parse(wire: &[u8]) -> Result<Self, String> {
        let mut rest = Reader(wire);
        let signatures = rest.many(Reader::array)?;
        let message = rest.0.to_vec();
        let parsed = Message::read(&mut rest)?;
        if !rest.0.is_empty() {
            return Err("交易末尾有多余的字节".into());
        }
        if signatures.len() != parsed.signers {
            return Err(format!("签名位 {} 个，消息要求 {} 个", signatures.len(), parsed.signers));
        }
        Ok(Self { signatures, message, parsed })
    }

    fn signers(&self) -> &[[u8; 32]] {
        &self.parsed.accounts[..self.parsed.signers]
    }

    /// 这把公钥的签名填在第几位。
    pub fn position(&self, public: &[u8; 32]) -> Result<usize, String> {
        self.signers().iter().position(|k| k == public).ok_or_else(|| {
            let wanted: Vec<_> = self.signers().iter().map(|k| base58(k)).collect();
            format!("这笔交易不需要 {} 签名（要签名的是：{}）", base58(public), wanted.join("、"))
        })
    }

    /// 填进签名，得到交易的线上字节。
    pub fn signed(&self, position: usize, signature: [u8; 64]) -> Vec<u8> {
        let mut signatures = self.signatures.clone();
        signatures[position] = signature;
        let mut out = compact(signatures.len());
        out.extend(signatures.concat());
        out.extend(&self.message);
        out
    }

    pub fn rows(&self) -> Vec<Row> {
        let m = &self.parsed;
        let mut rows = vec![Row::new("付费账户", m.account(0))];
        let each = m.instructions.iter().enumerate();
        rows.extend(each.map(|(i, one)| Row::new(format!("指令 {}", i + 1), m.describe(one))));
        rows.push(Row::new("要签名的", self.signers().iter().map(|k| base58(k)).collect::<Vec<_>>().join("\n")));
        rows.push(Row::new("版本", m.version.map_or("legacy".into(), |v| format!("v{v}"))));
        rows.push(Row::new("区块哈希", base58(&m.blockhash)));
        rows
    }
}

/// 这段字节是不是一笔交易的消息。带版本号的（第一位是 1）不管认不认得都算；文字不会这样开头。
pub fn is_message(bytes: &[u8]) -> bool {
    if matches!(bytes.first(), Some(0x80..=0xbf)) {
        return true;
    }
    let mut rest = Reader(bytes);
    Message::read(&mut rest).is_ok() && rest.0.is_empty()
}

impl Message {
    fn read(r: &mut Reader) -> Result<Self, String> {
        let first = r.byte()?;
        let version = (first & 0x80 != 0).then_some(first & 0x7f);
        if version.is_some_and(|v| v != 0) {
            return Err(format!("不认得的消息版本 {}", first & 0x7f));
        }
        let signers = if version.is_some() { r.byte()? } else { first };
        let (readonly_signers, readonly_others) = (r.byte()?, r.byte()?);
        let accounts: Vec<[u8; 32]> = r.many(Reader::array)?;
        let blockhash = r.array()?;
        let instructions = r.many(|r| {
            Ok(Instruction { program: r.byte()?, accounts: r.many(Reader::byte)?, data: r.many(Reader::byte)? })
        })?;
        let lookups = match version {
            None => vec![],
            Some(_) => r.many(|r| {
                Ok(Lookup { table: r.array()?, writable: r.many(Reader::byte)?, readonly: r.many(Reader::byte)? })
            })?,
        };
        let m = Self {
            version,
            signers: signers.into(),
            readonly_signers: readonly_signers.into(),
            readonly_others: readonly_others.into(),
            accounts,
            blockhash,
            instructions,
            lookups,
        };
        let count = m.accounts.len();
        if m.signers == 0
            || m.signers > count
            || m.readonly_signers >= m.signers
            || m.readonly_others > count - m.signers
        {
            return Err("消息头的签名数与账户数对不上".into());
        }
        let total = count + m.lookups.iter().map(|l| l.writable.len() + l.readonly.len()).sum::<usize>();
        let inside = |i: &u8| usize::from(*i) < total;
        if !m.instructions.iter().all(|one| inside(&one.program) && one.accounts.iter().all(inside)) {
            return Err("指令引用的账户越界".into());
        }
        Ok(m)
    }

    fn account(&self, index: usize) -> String {
        if let Some(key) = self.accounts.get(index) {
            return base58(key);
        }
        let writable = self.lookups.iter().flat_map(|l| l.writable.iter().map(|n| (l.table, *n)));
        let readonly = self.lookups.iter().flat_map(|l| l.readonly.iter().map(|n| (l.table, *n)));
        match writable.chain(readonly).nth(index - self.accounts.len()) {
            Some((table, n)) => format!("查找表 {} 第 {n} 项", base58(&table)),
            None => format!("#{index}（越界）"),
        }
    }

    fn writable(&self, index: usize) -> bool {
        let count = self.accounts.len();
        if index < self.signers {
            index < self.signers - self.readonly_signers
        } else if index < count {
            index < count - self.readonly_others
        } else {
            index - count < self.lookups.iter().map(|l| l.writable.len()).sum()
        }
    }

    /// 认得的解出含义，否则给程序、账户和数据。
    fn describe(&self, one: &Instruction) -> String {
        let program = self.account(one.program.into());
        let name = PROGRAMS.iter().find(|(address, _)| *address == program).map(|(_, program)| *program);
        name.and_then(|name| self.known(name, one)).unwrap_or_else(|| {
            let shown = name.map_or(program.clone(), |name| format!("{}（{program}）", name.label()));
            let account = |i: &u8| {
                let mark = if self.writable((*i).into()) { "（可写）" } else { "" };
                format!("{}{mark}", self.account((*i).into()))
            };
            let accounts: Vec<_> = one.accounts.iter().map(account).collect();
            let data = super::eth::hex(&one.data);
            format!("程序 {shown}\n账户 {}\n数据 {} 字节 {data}", accounts.join("\n     "), one.data.len())
        })
    }

    fn known(&self, program: Program, one: &Instruction) -> Option<String> {
        let at = |n: usize| one.accounts.get(n).map_or("（缺）".into(), |i| self.account((*i).into()));
        let number = |bytes: &[u8]| BigUint::from_bytes_le(bytes);
        match (program, one.data.as_slice()) {
            (Program::System, [2, 0, 0, 0, n @ ..]) if n.len() == 8 => {
                let n = number(n);
                Some(format!("System 转账 {} SOL（{n} lamports）\n从 {}\n到 {}", decimal(&n, 9), at(0), at(1)))
            }
            (Program::System, [4, 0, 0, 0]) => Some(format!(
                "System 推进 durable nonce：这笔交易不会因区块哈希过期而失效，签了以后随时能被发出\nnonce 账户 {}\n权限 {}",
                at(0),
                at(2)
            )),
            (Program::Budget, [2, n @ ..]) if n.len() == 4 => {
                Some(format!("ComputeBudget 设计算单元上限 {}", number(n)))
            }
            (Program::Budget, [3, n @ ..]) if n.len() == 8 => {
                Some(format!("ComputeBudget 设优先费 {} micro-lamports/单元", number(n)))
            }
            (Program::Memo(_), text) => Some(format!("{}：{}", program.label(), String::from_utf8_lossy(text))),
            (Program::Token(_), [3, n @ ..]) if n.len() == 8 => {
                Some(format!("代币转账 {}（最小单位）\n从 {}\n到 {}\n签名者 {}", number(n), at(0), at(1), at(2)))
            }
            (Program::Token(_), [12, n @ .., decimals]) if n.len() == 8 => Some(format!(
                "代币转账 {}（mint {}）\n从 {}\n到 {}\n签名者 {}",
                decimal(&number(n), (*decimals).into()),
                at(1),
                at(0),
                at(2),
                at(3)
            )),
            (Program::Token(_), [4, n @ ..]) if n.len() == 8 => Some(format!(
                "代币授权：允许 {} 动用 {}（最小单位）\n代币账户 {}\n签名者 {}",
                at(1),
                number(n),
                at(0),
                at(2)
            )),
            (Program::Token(_), [13, n @ .., decimals]) if n.len() == 8 => Some(format!(
                "代币授权：允许 {} 动用 {}（mint {}）\n代币账户 {}\n签名者 {}",
                at(2),
                decimal(&number(n), (*decimals).into()),
                at(1),
                at(0),
                at(3)
            )),
            (Program::Token(_), data @ [6, ..]) => Some(format!(
                "代币改权限（SetAuthority）：账户 {} 的权限换人\n数据 {}\n签名者 {}",
                at(0),
                super::eth::hex(data),
                at(1)
            )),
            (Program::Token(_), [9]) => {
                Some(format!("代币关账户：关掉 {}，余下的 SOL 给 {}\n签名者 {}", at(0), at(1), at(2)))
            }
            _ => None,
        }
    }
}

/// 认得的程序。
#[derive(Clone, Copy)]
enum Program {
    System,
    Budget,
    Token(&'static str),
    Memo(&'static str),
    Other(&'static str),
}

impl Program {
    fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Budget => "ComputeBudget",
            Self::Token(name) | Self::Memo(name) | Self::Other(name) => name,
        }
    }
}

const PROGRAMS: [(&str, Program); 7] = [
    ("11111111111111111111111111111111", Program::System),
    ("ComputeBudget111111111111111111111111111111", Program::Budget),
    ("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA", Program::Token("SPL Token")),
    ("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb", Program::Token("Token-2022")),
    ("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL", Program::Other("Associated Token")),
    ("MemoSq4gqABAXKb96qnH8TuSbKY2fQXbt3Mds8eESjx3", Program::Memo("Memo")),
    ("Memo1UhkJRfHyvLMcVucJwxXeuD728EtVDDdjNfjLu7", Program::Memo("Memo v1")),
];

/// compact-u16：每字节 7 位，低位在前。
fn compact(mut n: usize) -> Vec<u8> {
    let mut out = vec![];
    loop {
        let low = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(low);
            return out;
        }
        out.push(low | 0x80);
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let (head, rest) = self.0.split_first_chunk().ok_or("交易被截断")?;
        self.0 = rest;
        Ok(*head)
    }

    fn byte(&mut self) -> Result<u8, String> {
        self.array::<1>().map(|[b]| b)
    }

    /// 先是个数，再是一个个。
    fn many<T>(&mut self, mut one: impl FnMut(&mut Self) -> Result<T, String>) -> Result<Vec<T>, String> {
        let mut count = 0usize;
        for shift in [0, 7, 14] {
            let b = self.byte()?;
            count |= usize::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return (0..count).map(|_| one(self)).collect();
            }
        }
        Err("compact-u16 太长".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_instructions_are_explained() {
        let key = |text: &str| <[u8; 32]>::try_from(bs58::decode(text).into_vec().unwrap()).unwrap();
        let mut accounts: Vec<[u8; 32]> = (1..=5).map(|i| [i; 32]).collect();
        accounts.extend([key(PROGRAMS[2].0), key(PROGRAMS[0].0)]);
        let data = |kind: u8, n: u64, tail: &[u8]| [&[kind], n.to_le_bytes().as_slice(), tail].concat();
        let m = Message {
            version: None,
            signers: 1,
            readonly_signers: 0,
            readonly_others: 2,
            accounts,
            blockhash: [9; 32],
            instructions: vec![
                Instruction { program: 5, accounts: vec![1, 2, 3, 0], data: data(12, 1_500_000, &[6]) },
                Instruction { program: 5, accounts: vec![1, 4, 0], data: data(4, 7, &[]) },
                Instruction { program: 6, accounts: vec![2, 3, 0], data: vec![4, 0, 0, 0] },
            ],
            lookups: vec![],
        };
        let text: Vec<_> = m.instructions.iter().map(|one| m.describe(one)).collect();
        assert!(text[0].starts_with(&format!("代币转账 1.5（mint {}）", base58(&[3; 32]))), "{}", text[0]);
        assert!(text[0].contains(&format!("到 {}", base58(&[4; 32]))));
        assert!(text[1].starts_with(&format!("代币授权：允许 {} 动用 7", base58(&[5; 32]))));
        assert!(text[2].contains("durable nonce"));
    }
}
