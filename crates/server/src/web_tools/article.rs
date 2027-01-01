//! 从网页里取出标题和正文。
//!
//! 网页是别人写的。转成 Markdown 是递归的，嵌套太深会用光栈，那样整个进程都没了；解析的时间也可能随嵌套的层数平方增长。
//! 所以一段一段地解析，边解析边看套了多少层、用了多久，不行就停；递归在一个栈够大的线程里做，同时只做几个。

use std::iter::successors;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dom_smoothie::dom_query::{Document, NodeRef};
use dom_smoothie::{Config, Readability, TextMode};
use html5ever::tendril::TendrilSink;
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{ParseOpts, parse_document};
use reqwest::Url;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::timeout;

/// 最多套多少层，和浏览器一样。
const MAX_DEPTH: usize = 512;
/// 引用和列表最多套多少层。转成 Markdown 时里面的每一行都带着全部前缀，套得深的小网页能撑成几百 MB。
const MAX_QUOTED: usize = 32;
/// [`MAX_DEPTH`] 层实际用不到 1 MB。
const STACK: usize = 16 << 20;
/// 一次交给解析器多少字节：两次之间才看层数和时间。
const CHUNK: usize = 4 << 10;
/// 解析最多多久，不含取正文。取正文停不下来，但层数有限，几秒就完。
const PARSING: Duration = Duration::from_secs(10);
/// 连排队一起最多等多久。不等了，线程也要做完才让出位置，所以卡住的不会越积越多。
const PATIENCE: Duration = Duration::from_secs(20);
const AT_ONCE: usize = 2;

#[derive(Clone)]
pub struct Reader(Arc<Semaphore>);

impl Reader {
    pub fn new() -> Self {
        Self(Arc::new(Semaphore::new(AT_ONCE)))
    }

    /// 标题和正文，相对链接按网页的地址补全。取不出来就说为什么。
    pub async fn read(&self, html: String, url: Url) -> Result<(String, String), String> {
        let broken = |_| "解析 HTML 时出错".to_string();
        let read = async {
            let turn = self.0.clone().acquire_owned().await.expect("it is never closed");
            let (tell, told) = oneshot::channel();
            let work = move || {
                let _turn = turn;
                let _ = tell.send(article(&html, &url));
            };
            let thread = std::thread::Builder::new().name("article".into()).stack_size(STACK);
            thread.spawn(work).map_err(|e| format!("解析 HTML 的线程起不来：{e}"))?;
            told.await.map_err(broken)?
        };
        let late = |_| format!("{} 秒内没有解析完", PATIENCE.as_secs());
        timeout(PATIENCE, read).await.map_err(late)?
    }
}

fn article(html: &str, url: &Url) -> Result<(String, String), String> {
    let document = parse(html)?;
    let config = Config { text_mode: TextMode::Markdown, ..Config::default() };
    let read = Readability::with_document(document, Some(url.as_str()), Some(config)).and_then(|mut r| r.parse());
    match read {
        Ok(article) if !article.text_content.trim().is_empty() => {
            Ok((article.title, article.text_content.trim().to_string()))
        }
        Ok(_) | Err(_) => Err("页面里提取不出正文，多半要靠 JavaScript 显示：改用浏览器打开".into()),
    }
}

/// 解析好的，层数不超过 [`MAX_DEPTH`]。数的是解析出来的树，不是标签：解析器会自己补上、改动元素。
fn parse(html: &str) -> Result<Document, String> {
    let too_deep = || Err(format!("页面的元素套了超过 {MAX_DEPTH} 层，解析不了"));
    let start = Instant::now();
    // 当作不跑脚本的浏览器，<noscript> 里的也要
    let tree_builder = TreeBuilderOpts { scripting_enabled: false, ..Default::default() };
    let mut parser = parse_document(Document::default(), ParseOpts { tree_builder, ..Default::default() });
    let mut rest = html;
    while !rest.is_empty() {
        let (chunk, after) = rest.split_at(rest.floor_char_boundary(CHUNK));
        parser.process(chunk.into());
        rest = after;
        // 最后一路就是现在还开着的
        let open = successors(Some(parser.tokenizer.sink.sink.root()), NodeRef::last_child);
        if open.take(MAX_DEPTH + 1).count() > MAX_DEPTH {
            return too_deep();
        }
        if start.elapsed() > PARSING {
            return Err(format!("页面太复杂，{} 秒内没有解析完", PARSING.as_secs()));
        }
    }
    let document = parser.finish();
    // 一段之内开了又关的，上面看不到
    if depth(&document, |_| true) > MAX_DEPTH {
        return too_deep();
    }
    let quotes = |node: &NodeRef| node.node_name().is_some_and(|name| matches!(&*name, "blockquote" | "ul" | "ol"));
    if depth(&document, quotes) > MAX_QUOTED {
        return Err(format!("页面的引用或列表套了超过 {MAX_QUOTED} 层，不解析"));
    }
    Ok(document)
}

/// 最深的一路上，`counts` 的有几层。
fn depth(document: &Document, counts: impl Fn(&NodeRef) -> bool) -> usize {
    let count = |node: &NodeRef| usize::from(counts(node));
    let mut at = document.root();
    let mut depth = count(&at);
    let mut deepest = depth;
    loop {
        if let Some(child) = at.first_child() {
            depth += count(&child);
            at = child;
            deepest = deepest.max(depth);
            continue;
        }
        at = loop {
            depth -= count(&at);
            if let Some(next) = at.next_sibling() {
                depth += count(&next);
                deepest = deepest.max(depth);
                break next;
            }
            let Some(parent) = at.parent() else { return deepest };
            at = parent;
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: &str = "<p>这一段正文要够长，不然，提取不出来，所以，多写几句，再写几句。</p>";

    fn page(start: &str, times: usize, end: &str) -> String {
        let (start, text, end) = (start.repeat(times), LONG.repeat(20), end.repeat(times));
        format!("<html><body><article>{start}{text}{end}</article></body></html>")
    }

    async fn read(html: String) -> Result<String, String> {
        Reader::new().read(html, "https://example.com/".parse().unwrap()).await.map(|(_, text)| text)
    }

    /// 栈溢出会让整个测试进程退出。
    #[tokio::test]
    async fn deep_nesting_is_refused_and_never_overflows() {
        // 各种元素一层会变成几层：<table> 里会补上 <tbody>
        for (start, end, each) in
            [("<div>", "</div>", 1), ("<b>", "", 1), ("<table><tr><td>", "", 4), ("<table><td>", "</table>", 4)]
        {
            let fits = (MAX_DEPTH - 10) / each;
            let text = read(page(start, fits, end)).await.unwrap();
            assert!(text.contains("这一段正文"), "{start}");
            for times in [fits + 20, 20_000, 200_000] {
                let why = read(page(start, times, end)).await.unwrap_err();
                assert!(why.contains("512 层"), "{start} {times}: {why}");
            }
        }
        for start in ["<blockquote>", "<ul><li>"] {
            assert!(read(page(start, MAX_QUOTED - 1, "")).await.unwrap().contains("这一段正文"), "{start}");
            assert!(read(page(start, MAX_QUOTED + 1, "")).await.unwrap_err().contains("32 层"), "{start}");
            assert!(read(page(start, 200_000, "")).await.unwrap_err().contains("512 层"), "{start}");
        }
        // 一段之内就关上的
        let shut = format!("{}{}", "<i>".repeat(600), "</i>".repeat(400));
        assert!(read(format!("{LONG}{shut}{LONG}")).await.unwrap_err().contains("512 层"));
    }

    #[tokio::test]
    async fn a_stuck_page_does_not_pile_up() {
        let reader = Reader::new();
        let held = reader.0.clone().acquire_many_owned(AT_ONCE as u32).await.unwrap();
        tokio::time::pause();
        let url: Url = "https://example.com/".parse().unwrap();
        assert!(reader.read(page("", 1, ""), url.clone()).await.unwrap_err().contains("20 秒"));
        tokio::time::resume();
        drop(held);
        assert!(reader.read(page("", 1, ""), url).await.is_ok());
        // 线程先回话再让出位置
        let _all = reader.0.acquire_many(AT_ONCE as u32).await.unwrap();
    }
}
