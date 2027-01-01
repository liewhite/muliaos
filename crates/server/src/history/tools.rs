//! 工作历史和活动回顾给 agent 的工具。

use anyhow::Result;
use regex::RegexBuilder;
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::page::page;
use super::read::{self, Kind, View};
use super::{Entry, History, Importance, New, Query};
use crate::agents::{self, AgentId};
use crate::calendar::day;
use crate::sessions::activity;
use crate::text::title;
use crate::tools::{Order, Output, Plan, Tool, rejected};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppendArgs {
    /// 一件事一条。有一条不成立就全都不记
    entries: Vec<Item>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Item {
    /// 哪天做的，YYYY-MM-DD，不是哪天记的
    day: String,
    /// 一行标题
    title: String,
    /// 两到五行：做了什么、结果如何、以后要知道什么
    summary: String,
    /// 省略就是 routine
    #[serde(default)]
    importance: Importance,
    /// 相关的 issue 号（如 #155）、会话编号、提交等
    #[serde(default)]
    refs: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    /// 关键字，空白分开，每个都要在标题、摘要或引用里出现；相关的在前。省略就按日期从新到旧列
    query: Option<String>,
    /// agent 的名字，all 是全部；省略就是你自己
    agent: Option<String>,
    /// 从哪天起（含），YYYY-MM-DD
    since: Option<String>,
    /// 到哪天为止（含），YYYY-MM-DD
    until: Option<String>,
    /// 只要至少这么重要的
    #[serde(default)]
    importance: Importance,
    /// 最多几条，1 到 200，省略是 20
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OverviewArgs {
    /// agent 的名字，all 是全部；省略就是你自己
    agent: Option<String>,
    /// 哪天，YYYY-MM-DD；省略就是今天
    day: Option<String>,
    /// 从第几项起（1 起），照上次输出最后一行说的给
    offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    /// 会话编号，或它唯一的开头（一般 8 位就够）
    session: String,
    /// 只要这几种；省略就是全部
    #[serde(default)]
    kinds: Vec<Kind>,
    /// 只要正文、工具名或来源匹配这个正则的，不分大小写
    grep: Option<String>,
    /// 每条最多给多少字。省略时说的话给 20000，工具调用、结果、摘要等给 2000
    clip: Option<usize>,
    /// 从筛过的第几条起（1 起），照上次输出里说的给
    offset: Option<usize>,
    /// offset 那一条跳过前多少字，照上次输出里说的给
    #[serde(default)]
    skip: usize,
}

pub fn all(history: &History) -> Vec<Tool> {
    vec![append(history.clone()), search(history.clone()), overview(history.clone()), read(history.clone())]
}

/// 省略是自己，all 是全部。
fn whose(tx: &Transaction, name: Option<&str>, me: AgentId) -> Result<Option<AgentId>> {
    Ok(match name {
        None => Some(me),
        Some("all") => None,
        Some(name) => Some(agents::named(tx, name)?.id),
    })
}

fn append(history: History) -> Tool {
    Tool::new(
        "history_append",
        "往你自己的工作历史里记做过的事，一件一条。记下后不能改也不能删，所以先用 history_search 看那天记过没有。",
        Order::InTurn,
        move |AppendArgs { entries }, context| {
            let history = history.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let new = |Item { day: on, title, summary, importance, refs }| {
                        Ok(New { day: day("day", &on)?, title: title.trim().into(), summary, refs, importance })
                    };
                    let new = entries.into_iter().map(new).collect::<Result<Vec<_>>>()?;
                    let ids = history.append(tx, context.agent, context.session, &new)?;
                    let line = |(id, new): (&i64, &New)| format!("{id} {} {}", new.day, new.title);
                    let lines: Vec<_> = ids.iter().zip(&new).map(line).collect();
                    Ok(Output::ok(format!("记下了 {} 条：\n{}", ids.len(), lines.join("\n"))))
                }))
            }
        },
    )
}

fn search(history: History) -> Tool {
    Tool::new(
        "history_search",
        "查工作历史：什么时候做过什么、和哪些 issue 或提交有关。只有 agent 自己记下的；没记的（通常是今天的）用 \
         activity_overview 看。",
        Order::InTurn,
        move |args: SearchArgs, context| {
            let history = history.clone();
            async move {
                let SearchArgs { query, agent, since, until, importance, limit } = args;
                let limit = limit.unwrap_or(20);
                if !(1..=200).contains(&limit) {
                    return Err(rejected("limit 要在 1 到 200 之间"));
                }
                let db = history.db.clone();
                let find = move |tx: &Transaction| {
                    let query = Query {
                        text: query,
                        agent: whose(tx, agent.as_deref(), context.agent)?,
                        since: since.map(|d| day("since", &d)).transpose()?,
                        until: until.map(|d| day("until", &d)).transpose()?,
                        importance,
                        limit,
                    };
                    let names = agents::names(tx)?;
                    let line = |Entry { id, agent, new, .. }: Entry| {
                        let New { day, title, summary, refs, importance } = new;
                        json!({ "id": id, "day": day.to_string(), "agent": names.get(&agent), "title": title,
                                "summary": summary, "refs": refs, "importance": importance })
                    };
                    let found: Vec<_> = history.search(tx, &query)?.into_iter().map(line).collect();
                    Ok(serde_json::to_string_pretty(&found)?)
                };
                Ok(Plan::Answer(db.read(find).await?))
            }
        },
    )
}

fn overview(history: History) -> Tool {
    Tool::new(
        "activity_overview",
        "看某一天的活动：活跃的会话、用户亲手发的每条消息、对 issue 的操作（那个 agent 做的，和用户在它负责或指派给它的 \
         issue 上做的）、失败的运行、当天的工作历史。不含 agent 说的话，要看就拿会话编号用 session_read。",
        Order::InTurn,
        move |OverviewArgs { agent, day: on, offset }, context| {
            let history = history.clone();
            async move {
                let db = history.db.clone();
                let look = move |tx: &Transaction| {
                    let agent = whose(tx, agent.as_deref(), context.agent)?;
                    let on = on.map(|d| day("day", &d)).transpose()?.unwrap_or_else(|| history.calendar.today());
                    history.overview(tx, agent, on)
                };
                let all = db.read(look).await?;
                page(all.len(), offset.unwrap_or(1), "项", |n| all[n - 1].clone()).map(Plan::Answer).map_err(rejected)
            }
        },
    )
}

fn read(history: History) -> Tool {
    Tool::new(
        "session_read",
        "按时间读一个会话，你的或别的 agent 的都行。会话编号从 activity_overview、issue_show 等处来。",
        Order::InTurn,
        move |ReadArgs { session, kinds, grep, clip, offset, skip }, _| {
            let history = history.clone();
            async move {
                let grep = grep.map(|grep| RegexBuilder::new(&grep).case_insensitive(true).build()).transpose();
                let grep = grep.map_err(|e| rejected(format!("grep 不是能用的正则：{e}")))?;
                let view = View { kinds, grep, clip, offset: offset.unwrap_or(1), skip };
                let load = move |tx: &Transaction| {
                    let id = activity::find(tx, &session)?;
                    let agent = agents::names(tx)?.remove(&activity::agent(tx, id)?).unwrap_or_default();
                    let subject =
                        activity::opened_by(tx, id)?.map_or_else(|| "（空）".into(), |mail| title(&mail.text));
                    Ok((format!("# 会话 {id}（{agent}）：{subject}"), activity::entries(tx, id)?))
                };
                let (head, entries) = history.db.read(load).await?;
                let body = read::render(&read::items(entries), &view, &history.calendar).map_err(rejected)?;
                Ok(Plan::Answer(format!("{head}\n\n{body}")))
            }
        },
    )
}
