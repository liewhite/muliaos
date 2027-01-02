//! `read_file`、`write_file`、`edit_file`。

use std::collections::BTreeMap;

use futures_util::Stream;
use muliao_protocol::{Bytes, Expect, FileChunk, Limit, MAX_CONTENT, ReadFile, Sha256, WriteFile, WriteFiles};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::text::{self, Edit, Listing, Locator};
use crate::tools::{Action, Context, Order, Output, Plan, Problem, Tool, rejected};
use crate::{files, refused::Refused};

/// 一次 `read_file` 最多输出多少字符。
const READ_BUDGET: usize = 60_000;
/// 一次最多看几张图。
const MAX_PICTURES: usize = 20;
/// 能读的文件最大多少字节。
const MAX_READ: u64 = 32 << 20;
/// 能改的文件最大多少字节：要整份写回，一次执行装不下更大的。
const MAX_EDIT: u64 = MAX_CONTENT as u64;

/// 读整个文本文件。
async fn load(context: &Context, path: &str, max: u64) -> Result<String, Problem> {
    text(path, load_bytes(context, path, max).await?)
}

fn text(path: &str, content: Vec<u8>) -> Result<String, Problem> {
    match String::from_utf8(content) {
        Ok(text) if !text.contains('\0') => Ok(text),
        Ok(_) | Err(_) => Err(rejected(format!("{path} 不是 UTF-8 文本文件"))),
    }
}

async fn load_bytes(context: &Context, path: &str, max: u64) -> Result<Vec<u8>, Problem> {
    let mut content = Vec::new();
    loop {
        let FileChunk { content: Bytes(chunk), size } = read(context, path, content.len() as u64).await?;
        if size > max {
            return Err(rejected(format!("{path} 太大（{size} 字节），用 run_shell 处理")));
        }
        let ended = chunk.is_empty();
        content.extend(chunk);
        if ended || content.len() as u64 >= size {
            return Ok(content);
        }
    }
}

async fn read(context: &Context, path: &str, offset: u64) -> Result<FileChunk, Problem> {
    let operation = ReadFile { path: path.into(), within: None, offset, limit: Limit::MAX };
    context.repeat(operation).await.map_err(|e| e.during(format!("读不了 {path}")))
}

// ---- read_file ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// 要读的各段，可以是几个文件，也可以是一个文件的几段
    #[schemars(length(min = 1))]
    reads: Vec<ReadPart>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadPart {
    /// 文件路径，相对路径按工作目录解析
    path: String,
    /// 从第几行起（1 起）；不给就从头
    offset: Option<usize>,
    /// 最多几行；不给就是 2000
    limit: Option<usize>,
}

pub fn read_file() -> Tool {
    Tool::new(
        "read_file",
        "读文本文件或图片（png、jpg、gif、webp，直接看得到画面）。文本的输出是 `cat -n` 格式：每行是右对齐占 6 格的行号、一个制表符、该行原文。\
         一次可以读几段，每段前有 `==> 路径 lines 起-止 of 总数 <==` 标题，读不了的段显示原因，其余照常。\
         输出有上限：停在整行处，最后单独一行在方括号里说明从哪个 offset 续读。",
        Order::InTurn,
        |ReadArgs { reads }, context| async move {
            if reads.is_empty() {
                return Err(rejected("reads 不能为空"));
            }
            let (mut blocks, mut budget, mut pictures) = (Vec::new(), READ_BUDGET, Vec::new());
            for ReadPart { path, offset, limit } in reads {
                if budget == 0 {
                    blocks.push(format!("==> {path}: 没有读，已经到了输出上限，另起一次调用 <=="));
                    continue;
                }
                let content = match load_bytes(&context, &path, MAX_READ).await {
                    Ok(content) if files::is_picture(&content) && pictures.len() >= MAX_PICTURES => {
                        blocks.push(format!("==> {path}: 图片，没有读：一次最多 {MAX_PICTURES} 张，另起一次调用 <=="));
                        continue;
                    }
                    Ok(content) if files::is_picture(&content) => {
                        blocks.push(format!("==> {path}: 图片，附在后面（第 {} 张） <==", pictures.len() + 1));
                        pictures.push(context.files.put_bytes(&path, content).await?);
                        continue;
                    }
                    Ok(content) => text(&path, content),
                    Err(problem) => Err(problem),
                };
                let listing = match content {
                    Ok(text) => text::list(&text, offset.unwrap_or(1), limit.unwrap_or(2000), budget),
                    Err(Problem::Rejected(why) | Problem::Declined(why)) => Err(why),
                    Err(internal @ Problem::Internal(_)) => return Err(internal),
                };
                blocks.push(match listing {
                    Ok(Listing { body, first, last, total, next }) => {
                        budget = budget.saturating_sub(body.chars().count());
                        let more = next.map(|n| format!("\n[还有 {} 行；从 offset={n} 继续读]", total - last));
                        format!("==> {path} lines {first}-{last} of {total} <==\n{body}{}", more.unwrap_or_default())
                    }
                    Err(why) => format!("==> {path}: {why} <=="),
                });
            }
            Ok(Plan::Done(Output { pictures, ..Output::ok(blocks.join("\n")) }))
        },
    )
}

// ---- 和用户互传文件 ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShareArgs {
    /// 要发的文件
    #[schemars(length(min = 1, max = 20))]
    paths: Vec<String>,
}

pub fn share_file() -> Tool {
    Tool::new(
        "share_file",
        "把工作目录里的文件发给用户：在对话里直接看得到（图片、视频、音频、PDF）或可以下载。发的是现在的内容，之后再改不影响。\
         用户看不到你的工作目录，做出来要给他看的文件用它发。",
        Order::InTurn,
        |ShareArgs { paths }, context| async move {
            if paths.is_empty() {
                return Err(rejected("paths 要 1–20 个"));
            }
            let shared = keep(&context, &paths).await?;
            Ok(Plan::Done(Output { shared, ..Output::ok(format!("已发给用户：{}", paths.join("、"))) }))
        },
    )
}

/// 把工作目录里的文件存成附件，存的是现在的内容。
pub async fn keep(context: &Context, paths: &[String]) -> Result<Vec<files::File>, Problem> {
    if paths.len() > 20 {
        return Err(rejected("一次最多 20 个文件"));
    }
    let mut kept = Vec::new();
    for path in paths {
        kept.push(context.files.put(path, Box::pin(content(context, path))).await?);
    }
    Ok(kept)
}

/// 一段一段地读。
fn content<'a>(context: &'a Context, path: &'a str) -> impl Stream<Item = anyhow::Result<Vec<u8>>> + 'a {
    futures_util::stream::try_unfold(0, move |offset| async move {
        match read(context, path, offset).await {
            Ok(FileChunk { content: Bytes(chunk), .. }) if chunk.is_empty() => Ok(None),
            Ok(FileChunk { content: Bytes(chunk), .. }) => {
                let next = offset + chunk.len() as u64;
                Ok(Some((chunk, next)))
            }
            Err(Problem::Rejected(why) | Problem::Declined(why)) => Err(Refused(why).into()),
            Err(Problem::Internal(e)) => Err(e),
        }
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    /// 附件的编号，写在收到它的那条消息里
    file: String,
    /// 存到哪里；父目录自动建，已有的文件会被换掉
    path: String,
}

pub fn save_attachment() -> Tool {
    Tool::new(
        "save_attachment",
        "把用户消息里的附件存进工作目录，之后就能用命令处理它。",
        Order::InTurn,
        |SaveArgs { file, path }, context| async move {
            let source = context.files.path(files::parse_hash(&file)?);
            let Ok(mut source) = tokio::fs::File::open(&source).await else {
                return Err(rejected(format!("没有编号是 {file} 的附件")));
            };
            let size = source.metadata().await.map_err(anyhow::Error::from)?.len();
            let done = format!("已存到 {path}（{size} 字节）。");
            let write = |path: &str, content: Vec<u8>| WriteFiles {
                files: vec![WriteFile { path: path.into(), content: Bytes(content), expect: Expect::Anything }],
            };
            let mut parts = Vec::new();
            loop {
                let mut part = Vec::new();
                (&mut source).take(MAX_CONTENT as u64).read_to_end(&mut part).await.map_err(anyhow::Error::from)?;
                if size <= MAX_CONTENT as u64 {
                    let request = context.workspace.request(write(&path, part), Default::default());
                    return Ok(Plan::Act(Action::Write { request, done }));
                }
                if part.is_empty() {
                    break;
                }
                // 一次执行装不下：分几份写在旁边，最后再拼起来。重来一遍写的还是同样的内容
                let name = format!("{path}.{}.part{:04}", &file[..8], parts.len());
                context.repeat(write(&name, part)).await?;
                parts.push(name);
            }
            let (parts, to) = (parts.iter().map(|p| quoted(p)).collect::<Vec<_>>().join(" "), quoted(&path));
            let join = format!(
                "cat -- {parts} > {to}; code=$?; rm -f -- {parts}; [ $code = 0 ] && echo {} ; exit $code",
                quoted(&done)
            );
            let timeout = std::num::NonZeroU64::new(600).expect("it is not zero");
            Ok(super::shell::plan(&context.workspace, join, timeout, Default::default()))
        },
    )
}

/// 写进 shell 命令里的路径；开头的 `~/` 照样是主目录。
fn quoted(path: &str) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    match path.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", quote(rest)),
        None => quote(path),
    }
}

// ---- write_file ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// 文件路径；父目录自动建
    path: String,
    /// 完整的文件内容
    content: String,
}

pub fn write_file() -> Tool {
    Tool::new(
        "write_file",
        "新建文件或整体覆盖（父目录自动建）。只改一部分用 edit_file。",
        Order::InTurn,
        |WriteArgs { path, content }, context| async move {
            let done = format!("已写入 {path}（{} 行）。", content.lines().count());
            let files = vec![WriteFile { path, content: Bytes(content.into()), expect: Expect::Anything }];
            Ok(Plan::Act(Action::Write {
                request: context.workspace.request(WriteFiles { files }, Default::default()),
                done,
            }))
        },
    )
}

// ---- edit_file ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    /// 各处修改，按顺序执行
    #[schemars(length(min = 1))]
    edits: Vec<EditItem>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditItem {
    /// 改哪个文件
    path: String,
    /// 替换成的内容；空的表示删掉
    new_text: String,
    /// 按原文定位：要替换的原文，与文件内容逐字一致，必须恰好出现一次（除非 replace_all）
    old_text: Option<String>,
    /// 替换 old_text 的全部出现
    replace_all: Option<bool>,
    /// 按行号定位：第一行（1 起），与 end_line、anchor 一起给
    start_line: Option<usize>,
    /// 按行号定位：最后一行（含）
    end_line: Option<usize>,
    /// 按行号定位：第 start_line 行的全文（首尾空白忽略），对不上就拒绝
    anchor: Option<String>,
}

impl EditItem {
    fn into_edit(self) -> Result<Edit, String> {
        let locator = match (self.old_text, self.start_line, self.end_line, self.anchor) {
            (Some(old), None, None, None) => Locator::Text { old, all: self.replace_all.unwrap_or(false) },
            (None, Some(first), Some(last), Some(anchor)) => Locator::Lines { first, last, anchor },
            _ => return Err("要么给 old_text，要么给 start_line、end_line、anchor 三个，二选一".into()),
        };
        Ok(Edit { locator, new: self.new_text })
    }
}

pub fn edit_file() -> Tool {
    Tool::new(
        "edit_file",
        "改文件的一部分。每处修改用 old_text 定位（逐字一致、恰好出现一次，除非 replace_all），\
         或用 start_line + end_line + anchor 定位整行（anchor 是第 start_line 行的全文，防止按过时的行号改错）。\
         可以一次改多处、多个文件：按顺序执行，old_text 在前面的修改之后的内容里找，行号和 anchor 总是指这次调用之前的文件。\
         任何一处失败，所有文件都不写。成功后回显每个文件改动处及上下文（`cat -n` 格式）。\
         删或换一整块时，先用 read_file 拿到行号，再按 start_line + end_line + anchor 定位，不用把整块原文抄进 old_text。",
        Order::InTurn,
        |EditArgs { edits }, context| async move {
            if edits.is_empty() {
                return Err(rejected("edits 不能为空"));
            }
            let mut by_file: BTreeMap<String, Vec<(usize, Edit)>> = BTreeMap::new();
            for (i, item) in edits.into_iter().enumerate() {
                let path = item.path.clone();
                let edit = item.into_edit().map_err(|why| rejected(format!("第 {} 处修改：{why}", i + 1)))?;
                by_file.entry(path).or_default().push((i + 1, edit));
            }
            let (mut files, mut reports) = (Vec::new(), Vec::new());
            for (path, edits) in by_file {
                let before = load(&context, &path, MAX_EDIT).await?;
                let after = text::edit(&before, &edits)
                    .map_err(|(n, why)| rejected(format!("{path}，第 {n} 处修改：{why}。没有改任何文件。")))?;
                reports.push(format!("edited {path}:\n{}", after.report()));
                files.push(WriteFile {
                    path,
                    content: Bytes(after.into_text().into()),
                    // 读过之后又被别人改了就不写
                    expect: Expect::Content(Sha256::of(before.as_bytes())),
                });
            }
            let request = context.workspace.request(WriteFiles { files }, Default::default());
            Ok(Plan::Act(Action::Write { request, done: reports.join("\n\n") }))
        },
    )
}
