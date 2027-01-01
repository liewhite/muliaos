//! 文字怎么写、怎么改。纯函数。

use std::ops::Range;

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// 给人和模型看的时刻，到分钟。`at`：Unix 毫秒。
pub fn time(at: i64, timezone: &TimeZone) -> String {
    match Timestamp::from_millisecond(at) {
        Ok(at) => at.to_zoned_datetime(timezone.clone()).strftime("%Y-%m-%d %H:%M").to_string(),
        Err(_) => "（时间不明）".into(),
    }
}

/// 当标题用：第一行有字的，截短。
pub fn title(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("（空）");
    line.chars().take(80).collect()
}

/// 最多这么多字，截了就以「…」结尾。
pub fn clip(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some(_) => text.chars().take(most.saturating_sub(1)).chain(['…']).collect(),
        None => text.into(),
    }
}

/// 让 shell 当成一个原样的词。
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// serde 说类型或值不对时会带上原值，里面可能有密钥；只取「应当是什么」。别的原因是 None。
pub fn expected(why: &str) -> Option<&str> {
    let (head, expected) = why.rsplit_once(", expected ")?;
    head.starts_with("invalid ").then_some(expected)
}

/// 一行最多显示多少字符。
const MAX_LINE: usize = 4000;
/// 改完回显时，改动处前后各带几行。
const AROUND: usize = 2;

/// 按行的索引：行号从 1 起，最后一行可以没有换行，空文本没有行。
struct Lines<'a> {
    text: &'a str,
    /// 各行连同换行的范围
    ranges: Vec<Range<usize>>,
}

impl<'a> Lines<'a> {
    fn of(text: &'a str) -> Self {
        let mut at = 0;
        let ranges = text.split_inclusive('\n').map(|line| {
            at += line.len();
            at - line.len()..at
        });
        Self { text, ranges: ranges.collect() }
    }

    fn count(&self) -> usize {
        self.ranges.len()
    }

    fn line(&self, n: usize) -> &'a str {
        self.text[self.ranges[n - 1].clone()].trim_end_matches('\n').trim_end_matches('\r')
    }

    /// 这个位置在第几行；超出末尾的算最后一行。
    fn at(&self, offset: usize) -> usize {
        self.ranges.partition_point(|r| r.end <= offset).min(self.count() - 1) + 1
    }

    /// `cat -n` 的一行。
    fn numbered(&self, n: usize) -> String {
        let line = self.line(n);
        match line.char_indices().nth(MAX_LINE) {
            Some((cut, _)) => {
                format!("{n:>6}\t{} [这一行有 {} 个字符，只显示前 {MAX_LINE} 个]", &line[..cut], line.chars().count())
            }
            None => format!("{n:>6}\t{line}"),
        }
    }
}

/// 列出的一段。`next`：没列完时从哪行继续。
#[derive(Debug, PartialEq, Eq)]
pub struct Listing {
    pub body: String,
    pub first: usize,
    pub last: usize,
    pub total: usize,
    pub next: Option<usize>,
}

/// 从第 `offset` 行起最多 `limit` 行，总共不超过 `budget` 个字符，但至少一行。
pub fn list(text: &str, offset: usize, limit: usize, budget: usize) -> Result<Listing, String> {
    let lines = Lines::of(text);
    let total = lines.count();
    if total == 0 {
        return Ok(Listing { body: "（空文件）".into(), first: 0, last: 0, total: 0, next: None });
    }
    if offset == 0 || limit == 0 {
        return Err("offset 和 limit 都从 1 起".into());
    }
    if offset > total {
        return Err(format!("offset {offset} 超出了文件行数（共 {total} 行）"));
    }
    let mut used = 0;
    let body: Vec<String> = (offset..=total)
        .take(limit)
        .map(|n| lines.numbered(n))
        .take_while(|line| {
            let first = used == 0;
            used += line.chars().count() + 1;
            first || used <= budget
        })
        .collect();
    let last = offset + body.len() - 1;
    Ok(Listing { body: body.join("\n"), first: offset, last, total, next: (last < total).then_some(last + 1) })
}

/// 怎么找到要改的地方。
#[derive(Debug, Clone)]
pub enum Locator {
    /// 在前面的修改之后的文本里逐字找；不是 `all` 时必须恰好一处
    Text { old: String, all: bool },
    /// 改之前的文件里的整行，含两端；`anchor` 是第一行的全文
    Lines { first: usize, last: usize, anchor: String },
}

#[derive(Debug, Clone)]
pub struct Edit {
    pub locator: Locator,
    pub new: String,
}

/// 改完的文本，和改动过的范围。
#[derive(Debug)]
pub struct Edited {
    text: String,
    changed: Vec<Range<usize>>,
    /// 文件的换行是 `\r\n`；`text` 里都写成 `\n`
    crlf: bool,
}

/// 依次做一组修改。任何一处不成立就整组失败，给出它的编号和原因。
///
/// 列出文件时看不到 `\r`，所以换行全是 `\r\n` 的文件按 `\n` 来找和改，最后换回去。
pub fn edit(before: &str, edits: &[(usize, Edit)]) -> Result<Edited, (usize, String)> {
    let breaks = before.matches('\n').count();
    let crlf = breaks > 0 && before.matches("\r\n").count() == breaks;
    let plain = |text: &str| if crlf { text.replace("\r\n", "\n") } else { text.to_string() };
    let before = &*plain(before);
    let mut now = Edited { text: before.into(), changed: Vec::new(), crlf };
    // 已经做过的：当时的范围，换成了多长
    let mut history: Vec<(Range<usize>, usize)> = Vec::new();
    for (n, Edit { locator, new }) in edits {
        let new = plain(new);
        let places = match locator {
            Locator::Text { old, all } => find(&now.text, &plain(old), *all).map(|places| (places, new)),
            Locator::Lines { first, last, anchor } => whole_lines(before, *first, *last, anchor, &new)
                .and_then(|(range, new)| Ok((vec![moved(range, &history)?], new))),
        };
        let (places, new) = places.map_err(|why| (*n, why))?;
        // 从后往前换，前面的位置才不会动
        for range in places.into_iter().rev() {
            now.replace(range.clone(), &new);
            history.push((range, new.len()));
        }
    }
    Ok(now)
}

fn find(text: &str, old: &str, all: bool) -> Result<Vec<Range<usize>>, String> {
    if old.is_empty() {
        return Err("old_text 不能为空".into());
    }
    if all {
        let places: Vec<_> = text.match_indices(old).map(|(at, _)| at..at + old.len()).collect();
        return if places.is_empty() { Err(not_found(text)) } else { Ok(places) };
    }
    // 互相重叠的也各算一处
    let starts = text.char_indices().map(|(at, _)| at).filter(|at| text[*at..].starts_with(old));
    match starts.collect::<Vec<_>>()[..] {
        [] => Err(not_found(text)),
        [at] => Ok(std::iter::once(at..at + old.len()).collect()),
        ref many => Err(format!("old_text 在文件里出现了 {} 次，不唯一：多带几行上下文，或设 replace_all", many.len())),
    }
}

fn not_found(text: &str) -> String {
    let mixed = if text.contains("\r\n") {
        "。这个文件混用了 \\r\\n 和 \\n 两种换行，跨行的改按行号来"
    } else {
        ""
    };
    format!("old_text 在文件里找不到：要和文件现在的内容逐字一致（含空白、缩进、换行）{mixed}")
}

/// 原文件里这几行的范围，和补好换行的新内容。
fn whole_lines(
    before: &str,
    first: usize,
    last: usize,
    anchor: &str,
    new: &str,
) -> Result<(Range<usize>, String), String> {
    let lines = Lines::of(before);
    let total = lines.count();
    if first == 0 || last < first || last > total {
        return Err(format!("行号范围 {first}-{last} 不对：文件共 {total} 行"));
    }
    if lines.line(first).trim() != anchor.trim() {
        let found: String = lines.line(first).chars().take(200).collect();
        return Err(format!("第 {first} 行现在是「{found}」，和 anchor 对不上，重新 read_file 看准再改"));
    }
    let range = lines.ranges[first - 1].start..lines.ranges[last - 1].end;
    let needs_newline = before[range.clone()].ends_with('\n') && !new.is_empty() && !new.ends_with('\n');
    Ok((range, if needs_newline { format!("{new}\n") } else { new.into() }))
}

/// 原文件里的范围，在做过 `history` 之后挪到了哪里。
fn moved(range: Range<usize>, history: &[(Range<usize>, usize)]) -> Result<Range<usize>, String> {
    history.iter().try_fold(range, |range, (gone, new)| {
        if range.end <= gone.start {
            Ok(range)
        } else if range.start >= gone.end {
            Ok(range.start - gone.len() + new..range.end - gone.len() + new)
        } else {
            Err("和同一次调用里前面的修改重叠：行号指这次调用之前的文件，重叠的改动请合成一处".into())
        }
    })
}

impl Edited {
    /// 要写回文件的。
    pub fn into_text(self) -> String {
        if self.crlf { self.text.replace('\n', "\r\n") } else { self.text }
    }

    fn replace(&mut self, gone: Range<usize>, new: &str) {
        self.text.replace_range(gone.clone(), new);
        let shift = |at: usize| at - gone.len() + new.len();
        let mut here = gone.start..gone.start + new.len();
        let mut others = Vec::new();
        for r in std::mem::take(&mut self.changed) {
            if r.end < gone.start {
                others.push(r);
            } else if r.start > gone.end {
                others.push(shift(r.start)..shift(r.end));
            } else {
                // 挨着或相交的并在一起
                here.start = here.start.min(r.start);
                here.end = here.end.max(if r.end > gone.end { shift(r.end) } else { here.end });
            }
        }
        others.push(here);
        others.sort_by_key(|r| r.start);
        self.changed = others;
    }

    /// 改动处及上下文，`cat -n` 格式，不相连的块用 `--` 隔开。
    pub fn report(&self) -> String {
        let lines = Lines::of(&self.text);
        if lines.count() == 0 {
            return "（文件现在是空的）".into();
        }
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        for r in &self.changed {
            let first = lines.at(r.start).saturating_sub(AROUND).max(1);
            let last = (lines.at(r.end.saturating_sub(1).max(r.start)) + AROUND).min(lines.count());
            match blocks.last_mut() {
                Some((_, end)) if first <= *end + 1 => *end = last.max(*end),
                Some(_) | None => blocks.push((first, last)),
            }
        }
        let block = |(first, last)| (first..=last).map(|n| lines.numbered(n)).collect::<Vec<_>>().join("\n");
        blocks.into_iter().map(block).collect::<Vec<_>>().join("\n--\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_text(old: &str, new: &str, all: bool) -> Edit {
        Edit { locator: Locator::Text { old: old.into(), all }, new: new.into() }
    }

    fn by_lines(first: usize, last: usize, anchor: &str, new: &str) -> Edit {
        Edit { locator: Locator::Lines { first, last, anchor: anchor.into() }, new: new.into() }
    }

    fn run(before: &str, edits: &[Edit]) -> Result<Edited, (usize, String)> {
        edit(before, &edits.iter().cloned().enumerate().map(|(i, e)| (i + 1, e)).collect::<Vec<_>>())
    }

    #[test]
    fn lists_lines_within_both_limits() {
        let got = list("a\r\n二\n\nd", 2, 2, 1000).unwrap();
        assert_eq!(got, Listing { body: "     2\t二\n     3\t".into(), first: 2, last: 3, total: 4, next: Some(4) });
        assert_eq!(list("a\nb\n", 1, 9, 1).unwrap().next, Some(2), "always at least one line");
        assert_eq!(list("a\nb\n", 1, 9, 1000).unwrap().next, None);
        assert_eq!(list("", 1, 9, 9).unwrap().total, 0);
        assert!(list("a", 2, 1, 9).is_err() && list("a", 0, 1, 9).is_err());
        assert!(list(&"长".repeat(5000), 1, 1, 9).unwrap().body.contains("5000"));
    }

    #[test]
    fn line_numbers_always_mean_the_file_before() {
        let edits = [
            by_text("a", "a1\na2", false),
            by_lines(3, 3, " c ", "C"),
            by_lines(2, 2, "b", ""),
            by_text("C", "CC", false),
        ];
        let after = run("a\nb\nc\nd", &edits).unwrap();
        assert_eq!(after.text, "a1\na2\nCC\nd");
        assert_eq!(after.report(), "     1\ta1\n     2\ta2\n     3\tCC\n     4\td");
        assert_eq!(run("a\nb", &[by_lines(2, 2, "b", "x")]).unwrap().text, "a\nx", "no newline is invented");
    }

    #[test]
    fn replaces_all_and_reports_each_place() {
        let before: String = (1..=20).map(|n| if n % 10 == 0 { "x\n".into() } else { format!("{n}\n") }).collect();
        let after = run(&before, &[by_text("x", "yy", true)]).unwrap();
        assert_eq!(after.text, before.replace('x', "yy"));
        let report = after.report();
        assert!(report.starts_with("     8\t8\n") && report.contains("\n--\n    18\t18\n"), "{report}");
    }

    #[test]
    fn keeps_the_line_breaks_of_the_file() {
        let after = run("a\r\nb\r\nc\r\n", &[by_text("a\nb", "x\ny", false), by_lines(3, 3, "c", "z")]).unwrap();
        assert_eq!(after.into_text(), "x\r\ny\r\nz\r\n");
        let (_, why) = run("a\r\nb\n", &[by_text("a\nb", "", false)]).unwrap_err();
        assert!(why.contains("混用"), "{why}");
    }

    #[test]
    fn refuses_what_is_ambiguous_or_stale() {
        let why = |edits: &[Edit]| run("a\nb\na\n", edits).unwrap_err();
        assert!(why(&[by_text("a", "z", false)]).1.contains("2 次"));
        let overlapping = run("x\nx\nx\n", &[by_text("x\nx\n", "", false)]);
        assert!(overlapping.unwrap_err().1.contains("2 次"));
        assert!(why(&[by_text("nope", "z", false)]).1.contains("找不到"));
        assert!(why(&[by_lines(2, 2, "a", "z")]).1.contains("「b」"));
        assert!(why(&[by_lines(2, 9, "b", "z")]).1.contains("3 行"));
        let (n, overlap) = why(&[by_lines(1, 2, "a", "z"), by_lines(2, 3, "b", "z")]);
        assert!(n == 2 && overlap.contains("重叠"));
    }
}
