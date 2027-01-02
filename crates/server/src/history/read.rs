//! 把一个会话的时间线写成一条一条的，给 `session_read`。纯函数。

use regex::Regex;
use schemars::JsonSchema;
use serde::Deserialize;

use super::page::{BUDGET, page};
use crate::calendar::Calendar;
use crate::models::{Part, Stop};
use crate::sessions::{Body, End, Entry, Mail, Progress, Source};
use crate::text::time;
use crate::tools::{Output, shown_args};

/// 时间线里的一种东西。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// 用户亲手发的
    User,
    /// 别的来源（触发器、issue 等）发来的
    Mail,
    /// agent 说的话
    Reply,
    /// 工具调用的参数
    Call,
    /// 工具调用的结果
    Result,
    /// 出错的工具调用的结果
    Error,
    /// 压缩时的摘要
    Summary,
    /// 每次运行开始时的情况
    Context,
    /// 平台的说明（停止、失败等）
    Notice,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::User => "USER",
            Self::Mail => "MAIL",
            Self::Reply => "REPLY",
            Self::Call => "CALL",
            Self::Result => "RESULT",
            Self::Error => "ERROR",
            Self::Summary => "SUMMARY",
            Self::Context => "CONTEXT",
            Self::Notice => "NOTICE",
        }
    }

    /// 没要求时最多给多少字：说的话尽量给全，其余的只给开头。
    fn limit(self) -> usize {
        match self {
            Self::User | Self::Mail | Self::Reply | Self::Notice => 20_000,
            Self::Call | Self::Result | Self::Error | Self::Summary | Self::Context => 2000,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Item {
    at: i64,
    kind: Kind,
    /// 工具名，或哪里发来的
    about: Option<String>,
    text: String,
}

pub fn items(entries: Vec<Entry>) -> Vec<Item> {
    entries.into_iter().flat_map(split).collect()
}

fn split(Entry { at, body, calls, .. }: Entry) -> Vec<Item> {
    let one = |kind, text| vec![Item { at, kind, about: None, text }];
    let reply = match body {
        Body::Context { text } => return one(Kind::Context, text),
        Body::Summary { text, .. } => return one(Kind::Summary, text),
        Body::Notice { text } => return one(Kind::Notice, text),
        Body::Mail(Mail { source: Source::User, text, .. }) => return one(Kind::User, text),
        Body::Mail(Mail { source: Source::Other { label, .. }, text, .. }) => {
            return vec![Item { at, kind: Kind::Mail, about: Some(label), text }];
        }
        Body::Reply(reply) => reply,
    };
    let (mut items, mut calls) = (Vec::new(), calls.into_iter());
    for part in reply.turn.parts {
        match part {
            Part::Opaque { .. } => {}
            Part::Text { text, .. } => items.extend(one(Kind::Reply, text)),
            Part::ToolCall(call) => {
                let text = shown_args(&call.name, call.args);
                let about = Some(call.name);
                items.push(Item { at, kind: Kind::Call, about: about.clone(), text });
                match calls.next() {
                    Some(Progress::Done { output: Output { text, ending, .. } }) => {
                        let kind = if ending.is_error() { Kind::Error } else { Kind::Result };
                        items.push(Item { at, kind, about, text });
                    }
                    Some(
                        Progress::Waiting
                        | Progress::Asking { .. }
                        | Progress::Answered { .. }
                        | Progress::Acting { .. },
                    )
                    | None => {}
                }
            }
        }
    }
    match reply.end {
        End::Model { stop: Stop::Finished | Stop::ToolUse, .. } => {}
        End::Model { stop: Stop::Cut(_), .. } | End::Halted => {
            items.extend(one(Kind::Notice, "这条回复没有说完就断了。".into()));
        }
    }
    items
}

/// 要哪些、从哪里看起。
pub struct View {
    /// 空的就是全部
    pub kinds: Vec<Kind>,
    /// 正文、工具名或来源匹配的
    pub grep: Option<Regex>,
    /// 每条最多多少字
    pub clip: Option<usize>,
    /// 从筛过的第几条起（1 起）
    pub offset: usize,
    /// 那一条从第几个字之后起
    pub skip: usize,
}

pub fn render(all: &[Item], view: &View, calendar: &Calendar) -> Result<String, String> {
    let View { kinds, grep, clip, offset, skip } = view;
    let wanted = |item: &&Item| {
        (kinds.is_empty() || kinds.contains(&item.kind))
            && grep.as_ref().is_none_or(|grep| {
                grep.is_match(&item.text) || item.about.as_ref().is_some_and(|about| grep.is_match(about))
            })
    };
    let picked: Vec<_> = all.iter().filter(wanted).collect();
    if picked.is_empty() {
        return Ok(format!("（没有符合条件的，全部有 {} 条）", all.len()));
    }
    page(picked.len(), *offset, "条", |n| {
        let Item { at, kind, about, text } = picked[n - 1];
        let about = about.as_ref().map(|a| format!(" {a}")).unwrap_or_default();
        let skip = if n == *offset { *skip } else { 0 };
        let limit = clip.unwrap_or(kind.limit()).clamp(1, BUDGET);
        let total = text.chars().count();
        let shown: String = text.chars().skip(skip).take(limit).collect();
        let end = (skip + limit).min(total);
        let note = if end < total {
            format!("\n[这条共 {total} 字，给到第 {end} 字；接着看用 offset={n}、skip={end}]")
        } else {
            String::new()
        };
        format!("[{n}] {} {}{about}\n{shown}{note}", time(*at, &calendar.0), kind.label())
    })
}

#[cfg(test)]
mod tests {
    use jiff::tz::TimeZone;

    use super::*;

    #[test]
    fn filters_and_goes_on_inside_a_long_item() {
        let item = |kind, about: Option<&str>, text: String| Item { at: 0, kind, about: about.map(Into::into), text };
        let all = [
            item(Kind::User, None, "部署".into()),
            item(Kind::Call, Some("run_shell"), "{}".into()),
            item(Kind::Result, Some("run_shell"), format!("{}尾", "长".repeat(3000))),
        ];
        let calendar = Calendar(TimeZone::UTC);
        let see = |kinds: &[Kind], grep: Option<&str>, offset, skip| {
            let grep = grep.map(|g| Regex::new(g).unwrap());
            render(&all, &View { kinds: kinds.into(), grep, clip: None, offset, skip }, &calendar)
        };
        let everything = see(&[], None, 1, 0).unwrap();
        assert!(everything.starts_with("[1] 1970-01-01 00:00 USER\n部署\n[2] "), "{everything}");
        assert!(everything.contains("RESULT run_shell") && everything.ends_with("offset=3、skip=2000]"));
        let rest = see(&[], None, 3, 2000).unwrap();
        assert!(rest.ends_with("长尾") && rest.matches('长').count() == 1000, "{rest}");
        assert!(see(&[Kind::Call, Kind::User], None, 1, 0).unwrap().matches("\n[").count() == 1);
        assert!(see(&[Kind::Result], Some("SHELL$"), 1, 0).unwrap().contains("没有符合条件"));
        assert!(see(&[], Some("shell$"), 1, 0).unwrap().starts_with("[1] 1970-01-01 00:00 CALL"));
        assert!(see(&[], None, 4, 0).is_err());
    }
}
