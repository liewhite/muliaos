//! 命令输出：先打码，再分给结局、日志和实时展示。

use std::collections::VecDeque;

use muliao_protocol::{Bytes, Output, Secrets};

/// 把 secret 的值换成 `[secret:名字]`，值跨几次读到也换得掉。
///
/// 逐个位置看：后面的字节够长、能排除所有 secret 时才决定这个位置。被任何一个值盖住的字节都不放出去，所以值互为前缀、
/// 首尾重叠时也不漏。
pub struct Masker {
    secrets: Vec<(Vec<u8>, String)>,
    longest: usize,
    pending: Vec<u8>,
    /// `pending` 开头有多少字节已被前面的值盖住
    covered: usize,
}

impl Masker {
    pub fn new(secrets: &Secrets) -> Self {
        let mut secrets: Vec<_> = secrets
            .0
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (v.as_bytes().to_vec(), format!("[secret:{k}]")))
            .collect();
        secrets.sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
        let longest = secrets.first().map_or(0, |(v, _)| v.len());
        Self { secrets, longest, pending: Vec::new(), covered: 0 }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.longest == 0 {
            return bytes.to_vec();
        }
        self.pending.extend_from_slice(bytes);
        let decided = (self.pending.len() + 1).saturating_sub(self.longest);
        self.release(decided)
    }

    /// 没有更多输出了：放出留着的。
    pub fn finish(&mut self) -> Vec<u8> {
        self.release(self.pending.len())
    }

    /// 决定前 `count` 个字节。
    fn release(&mut self, count: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(count);
        for at in 0..count {
            let rest = &self.pending[at..];
            if let Some((value, mark)) = self.secrets.iter().find(|(v, _)| rest.starts_with(v))
                && at + value.len() > self.covered
            {
                out.extend_from_slice(mark.as_bytes());
                self.covered = at + value.len();
            }
            if at >= self.covered {
                out.push(rest[0]);
            }
        }
        self.pending.drain(..count);
        self.covered = self.covered.saturating_sub(count);
        out
    }
}

/// 留头留尾，中间超出的只计数。
pub struct Capture {
    half: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: u64,
}

impl Capture {
    pub fn new(limit: usize) -> Self {
        Self { half: limit / 2, head: Vec::new(), tail: VecDeque::new(), omitted: 0 }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let (head, rest) = bytes.split_at(bytes.len().min(self.half - self.head.len()));
        self.head.extend_from_slice(head);
        self.tail.extend(rest);
        let extra = self.tail.len().saturating_sub(self.half);
        self.tail.drain(..extra);
        self.omitted += extra as u64;
    }

    pub fn finish(mut self) -> Output {
        if self.omitted == 0 {
            self.head.extend(self.tail.drain(..));
        }
        Output { head: Bytes(self.head), omitted: self.omitted, tail: Bytes(self.tail.into()) }
    }
}

/// 在跑的命令最近的输出，连接来取。断线或取得慢时只丢旧的，内存有界。
#[derive(Default)]
pub struct Live {
    recent: VecDeque<u8>,
    end: u64,
    taken: u64,
}

/// [`Live`] 取出的一段。
#[derive(Debug, PartialEq, Eq)]
pub struct Piece {
    pub from: u64,
    pub to: u64,
    pub text: String,
}

impl Live {
    const KEEP: usize = 16 << 10;

    pub fn push(&mut self, bytes: &[u8]) {
        self.recent.extend(bytes);
        self.end += bytes.len() as u64;
        let extra = self.recent.len().saturating_sub(Self::KEEP);
        self.recent.drain(..extra);
    }

    /// 上次取过之后的新输出。末尾不完整的字符留到下次。
    pub fn take(&mut self) -> Option<Piece> {
        let start = self.end - self.recent.len() as u64;
        let from = self.taken.max(start);
        let bytes = &self.recent.make_contiguous()[(from - start) as usize..];
        let whole = match std::str::from_utf8(bytes) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Ok(_) | Err(_) => bytes.len(),
        };
        if whole == 0 {
            return None;
        }
        self.taken = from + whole as u64;
        Some(Piece { from, to: self.taken, text: String::from_utf8_lossy(&bytes[..whole]).into_owned() })
    }

    /// 换了连接：留着的从头再给一遍。
    pub fn rewind(&mut self) {
        self.taken = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(secrets: &[(&str, &str)], chunks: &[&str]) -> String {
        let secrets = secrets.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let mut m = Masker::new(&Secrets(secrets));
        let mut out: Vec<u8> = chunks.iter().flat_map(|c| m.push(c.as_bytes())).collect();
        out.extend(m.finish());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn masks_across_chunks_and_prefers_the_longest() {
        let s = [("A", "abc"), ("B", "abcdef")];
        assert_eq!(masked(&s, &["x abc", "def y"]), "x [secret:B] y");
        assert_eq!(masked(&s, &["x ab", "c", " y abcd"]), "x [secret:A] y [secret:A]d");
        assert_eq!(masked(&s, &["a", "b", "c", "d", "e", "f"]), "[secret:B]");
        let overlapping = [("A", "abc"), ("B", "cde"), ("C", "b")];
        assert_eq!(masked(&overlapping, &["xab", "cd", "ey"]), "x[secret:A][secret:B]y");
        assert_eq!(masked(&[("E", "")], &["plain"]), "plain");
    }

    #[test]
    fn captures_head_and_tail() {
        let run = |limit, chunks: &[&str]| {
            let mut c = Capture::new(limit);
            chunks.iter().for_each(|s| c.push(s.as_bytes()));
            c.finish()
        };
        assert_eq!(run(8, &["中", "ab"]), Output { head: Bytes("中ab".into()), omitted: 0, tail: Bytes::default() });
        assert_eq!(run(4, &["abc", "defg"]), Output { head: Bytes("ab".into()), omitted: 3, tail: Bytes("fg".into()) });
    }

    #[test]
    fn live_output_keeps_characters_whole() {
        let mut l = Live::default();
        let bytes = "a中".as_bytes();
        l.push(&bytes[..2]);
        assert_eq!(l.take(), Some(Piece { from: 0, to: 1, text: "a".into() }));
        assert_eq!(l.take(), None);
        l.push(&bytes[2..]);
        assert_eq!(l.take(), Some(Piece { from: 1, to: 4, text: "中".into() }));
        l.rewind();
        assert_eq!(l.take().unwrap().text, "a中");
        l.push(&vec![b'x'; Live::KEEP + 10]);
        let piece = l.take().unwrap();
        assert_eq!((piece.from, piece.to), (14, 14 + Live::KEEP as u64), "older output is dropped");
    }
}
