//! `read_file`、`write_file`、`edit_file`。

use std::collections::BTreeMap;

use muliao_protocol::{Bytes, Expect, FileChunk, Limit, MAX_CONTENT, ReadFile, Sha256, WriteFile, WriteFiles};
use schemars::JsonSchema;
use serde::Deserialize;

use super::text::{self, Edit, Listing, Locator};
use super::{Action, Context, NO_CLIENT, Order, Plan, Problem, Tool};
use crate::execution::{Settled, SubmitError};

/// 一次 `read_file` 最多输出多少字符。
const READ_BUDGET: usize = 60_000;
/// 能读的文件最大多少字节。
const MAX_READ: u64 = 32 << 20;
/// 能改的文件最大多少字节：要整份写回，一次执行装不下更大的。
const MAX_EDIT: u64 = MAX_CONTENT as u64;

fn rejected(why: impl Into<String>) -> Problem {
    Problem::Rejected(why.into())
}

/// 读整个文本文件。
async fn load(context: &Context, path: &str, max: u64) -> Result<String, Problem> {
    let mut content = Vec::new();
    loop {
        let FileChunk { content: Bytes(chunk), size } = read(context, path, content.len() as u64).await?;
        if size > max {
            return Err(rejected(format!("{path} 太大（{size} 字节），用 run_shell 处理")));
        }
        let ended = chunk.is_empty();
        content.extend(chunk);
        if ended || content.len() as u64 >= size {
            break;
        }
    }
    match String::from_utf8(content) {
        Ok(text) if !text.contains('\0') => Ok(text),
        Ok(_) | Err(_) => Err(rejected(format!("{path} 不是 UTF-8 文本文件"))),
    }
}

async fn read(context: &Context, path: &str, offset: u64) -> Result<FileChunk, Problem> {
    loop {
        let operation = ReadFile { path: path.into(), offset, limit: Limit::MAX };
        return match context.execution.read(context.workspace.request(operation)).await {
            Ok(Settled::Done(chunk)) => Ok(chunk),
            Ok(Settled::Failed(failure)) => Err(rejected(format!("读不了 {path}：{}", failure.message))),
            // 客户端或服务端中途重启过；读没有副作用，再读一次
            Ok(Settled::NotExecuted(_) | Settled::Unknown(_)) => continue,
            Err(SubmitError::NoSuchClient) => Err(rejected(NO_CLIENT)),
            Err(SubmitError::TooLarge(_)) => Err(rejected(format!("读不了 {path}：路径太长"))),
            Err(SubmitError::Internal(e)) => Err(Problem::Internal(e)),
        };
    }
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
        "读文本文件，输出是 `cat -n` 格式：每行是右对齐占 6 格的行号、一个制表符、该行原文。\
         一次可以读几段，每段前有 `==> 路径 lines 起-止 of 总数 <==` 标题，读不了的段显示原因，其余照常。\
         输出有上限：停在整行处，最后单独一行在方括号里说明从哪个 offset 续读。",
        Order::InTurn,
        |ReadArgs { reads }, context| async move {
            if reads.is_empty() {
                return Err(rejected("reads 不能为空"));
            }
            let (mut blocks, mut budget) = (Vec::new(), READ_BUDGET);
            for ReadPart { path, offset, limit } in reads {
                if budget == 0 {
                    blocks.push(format!("==> {path}: 没有读，已经到了输出上限，另起一次调用 <=="));
                    continue;
                }
                let listing = match load(&context, &path, MAX_READ).await {
                    Ok(text) => text::list(&text, offset.unwrap_or(1), limit.unwrap_or(2000), budget),
                    Err(Problem::Rejected(why)) => Err(why),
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
            Ok(Plan::Answer(blocks.join("\n")))
        },
    )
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
            Ok(Plan::Act(Action::Write { request: context.workspace.request(WriteFiles { files }), done }))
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
         任何一处失败，所有文件都不写。成功后回显每个文件改动处及上下文（`cat -n` 格式）。",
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
            let request = context.workspace.request(WriteFiles { files });
            Ok(Plan::Act(Action::Write { request, done: reports.join("\n\n") }))
        },
    )
}
