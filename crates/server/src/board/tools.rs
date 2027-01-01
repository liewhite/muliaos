//! 看板给 agent 的工具。

use std::num::NonZeroUsize;

use anyhow::Result;
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::render::state;
use super::{Actor, Assignee, Board, Draft, Halt, IssueId, Outcome, Patch, Priority, Row, Status};
use crate::agents::{self, AgentId};
use crate::db::After;
use crate::tools::{Context, Order, Output, Plan, Tool};
use crate::workspace;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// 只看这些状态的；不给就是没结束的
    #[serde(default)]
    statuses: Vec<Status>,
    /// 只看指派给这个 agent（名字）或 user 的
    assignee: Option<String>,
    /// 只看这个 agent（名字）负责的
    owner: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowArgs {
    issue: IssueId,
    /// 只列最近这么多条动态；不给就全列
    recent: Option<NonZeroUsize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    /// 要建的，一个或几个互相依赖的。有一个不成立就全都不建
    issues: Vec<Item>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Item {
    /// 在这一批里叫什么，给别的项的 depends_on_keys 引用
    key: Option<String>,
    /// 一行标题
    title: String,
    /// Markdown：背景、做成什么样算完
    #[serde(default)]
    description: String,
    /// 马上开始的用 in_progress（有上游的也是，上游一结束就开始），以后再说的用 backlog
    status: Status,
    priority: Option<Priority>,
    /// 负责这个项目的 agent（名字），不随指派变；省略就是你自己
    owner: Option<String>,
    /// 谁来做：agent 的名字，或 user；省略就不指派
    assignee: Option<String>,
    /// 等这些 issue 结束（done 或 cancelled）才开始
    #[serde(default)]
    depends_on: Vec<IssueId>,
    /// 等这一批里叫这些 key 的结束才开始
    #[serde(default)]
    depends_on_keys: Vec<String>,
}

/// 只改给出的。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    issue: IssueId,
    title: Option<String>,
    /// 整段换掉
    description: Option<String>,
    status: Option<Status>,
    priority: Option<Priority>,
    owner: Option<String>,
    /// agent 的名字，或 user；空的表示不指派
    assignee: Option<String>,
    /// 全部上游，整个换掉
    depends_on: Option<Vec<IssueId>>,
    /// 和改动一起记下的一句话。交给用户时必填：做完了什么、要他审什么或做什么
    message: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CommentArgs {
    issue: IssueId,
    /// Markdown
    text: String,
    /// 一起附上的工作目录里的文件（用户看不到你的工作目录），附的是现在的内容
    #[serde(default)]
    files: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    issue: IssueId,
    /// 停下之后是什么状态：backlog、blocked、cancelled，或 in_progress（改做别的，要给 message）
    status: Status,
    /// 投给被停下的 agent，它会再跑一次，照这个收尾或改做别的
    message: Option<String>,
}

pub fn all(board: &Board) -> Vec<Tool> {
    vec![
        list(board.clone()),
        show(board.clone()),
        create(board.clone()),
        update(board.clone()),
        comment(board.clone()),
        stop(board.clone()),
    ]
}

fn actor(context: &Context) -> Actor {
    Actor::Agent { agent: context.agent, session: Some(context.session) }
}

fn agent(tx: &Transaction, name: &str) -> Result<AgentId> {
    Ok(agents::named(tx, name)?.id)
}

fn assignee(tx: &Transaction, name: &str) -> Result<Assignee> {
    Ok(if name == "user" { Assignee::User } else { Assignee::Agent(agent(tx, name)?) })
}

/// 空的是不指派。
fn assign(tx: &Transaction, name: Option<String>) -> Result<Option<Option<Assignee>>> {
    name.map(|name| if name.is_empty() { Ok(None) } else { assignee(tx, &name).map(Some) }).transpose()
}

fn said(board: &Board, tx: &Transaction, (outcome, after): (Outcome, After)) -> Result<(Output, After)> {
    Ok((Output::ok(board.render(tx)?.outcome(&outcome)), after))
}

fn list(board: Board) -> Tool {
    Tool::new(
        "issue_list",
        "列出看板上的 issue，最近有动静的在前。session 是指派的 agent 处理它的会话（running、idle、failed，还没有是 null）；\
         stalled 表示该有人做却没人在做；waiting_for 是还没结束的上游。",
        Order::InTurn,
        move |ListArgs { statuses, assignee: to, owner }, _| {
            let board = board.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let to = to.map(|name| assignee(tx, &name)).transpose()?;
                    let owner = owner.map(|name| agent(tx, &name)).transpose()?;
                    let wanted = |Row { issue, .. }: &Row| {
                        let status = match statuses.is_empty() {
                            true => !issue.status.is_finished(),
                            false => statuses.contains(&issue.status),
                        };
                        status && (to.is_none() || issue.assignee == to) && (owner.is_none() || issue.owner == owner)
                    };
                    let render = board.render(tx)?;
                    let line = |row: &Row| {
                        let issue = &row.issue;
                        json!({
                            "issue": issue.id,
                            "title": issue.title,
                            "status": issue.status,
                            "priority": issue.priority,
                            "owner": issue.owner.map(|id| render.agent(id)),
                            "assignee": issue.assignee.map(|a| match a {
                                Assignee::User => "user".into(),
                                Assignee::Agent(id) => render.agent(id),
                            }),
                            "session": row.session.as_ref().map(|(_, s)| state(s)),
                            "stalled": row.is_stalled(),
                            "depends_on": issue.upstream,
                            "waiting_for": row.waiting_for(),
                        })
                    };
                    let lines: Vec<_> = board.all(tx)?.iter().filter(|r| wanted(r)).map(line).collect();
                    Ok(Output::ok(serde_json::to_string_pretty(&lines)?))
                }))
            }
        },
    )
}

fn show(board: Board) -> Tool {
    Tool::new(
        "issue_show",
        "看一个 issue：描述、上下游、处理它的会话、时间线（评论和每次改动）。",
        Order::InTurn,
        move |ShowArgs { issue, recent }, _| {
            let board = board.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let detail = board.detail(tx, issue)?;
                    Ok(Output::ok(board.render(tx)?.detail(&detail, recent.map(NonZeroUsize::get))))
                }))
            }
        },
    )
}

fn create(board: Board) -> Tool {
    Tool::new(
        "issue_create",
        "建 issue，一次可以建几个互相依赖的。in_progress 且指派给 agent 的，建好就投进那个 agent 专门处理它的会话，\
         以后的动态也投到那里；指派给你自己也一样，在那个会话里做，不在这里做。\
         要按顺序做的用 depends_on、depends_on_keys 连起来，都设 in_progress，上一步结束下一步自动开始。\
         指派给 user 的，description 里要写明要他做什么。",
        Order::InTurn,
        move |CreateArgs { issues }, context| {
            let board = board.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let draft = |item: Item| {
                        Ok(Draft {
                            owner: item.owner.map_or(Ok(context.agent), |name| agent(tx, &name))?,
                            assignee: assign(tx, item.assignee)?.flatten(),
                            priority: item.priority.unwrap_or(Priority::None),
                            key: item.key,
                            title: item.title,
                            description: item.description,
                            status: item.status,
                            upstream: item.depends_on,
                            upstream_keys: item.depends_on_keys,
                        })
                    };
                    let drafts: Vec<Draft> = issues.into_iter().map(draft).collect::<Result<_>>()?;
                    let titles: Vec<_> = drafts.iter().map(|d| d.title.clone()).collect();
                    let (outcomes, after) = board.create(tx, &actor(&context), drafts)?;
                    let render = board.render(tx)?;
                    let line = |(title, o): (String, &Outcome)| format!("已建「{title}」{}", render.outcome(o));
                    let lines: Vec<_> = titles.into_iter().zip(&outcomes).map(line).collect();
                    Ok((Output::ok(lines.join("\n")), after))
                }))
            }
        },
    )
}

fn update(board: Board) -> Tool {
    Tool::new(
        "issue_update",
        "改 issue，只改给出的字段。改动会投给正在处理它的 agent（你在处理它的会话里改的不投回给你）。\
         做完了：设 in_review、指派 user，message 写做完了什么、要他审什么；有下游在等它的改设 done，下游才会开始。\
         只有用户能处理：设 blocked、指派 user，message 写要他做什么。用户的回复和打回会投回给你。\
         改状态不会停下正在做的会话，要停用 issue_stop。",
        Order::InTurn,
        move |args: UpdateArgs, context| {
            let board = board.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let patch = Patch {
                        owner: args.owner.map(|name| agent(tx, &name)).transpose()?,
                        assignee: assign(tx, args.assignee)?,
                        title: args.title,
                        description: args.description,
                        status: args.status,
                        priority: args.priority,
                        upstream: args.depends_on,
                    };
                    said(&board, tx, board.update(tx, &actor(&context), args.issue, patch, args.message)?)
                }))
            }
        },
    )
}

fn comment(board: Board) -> Tool {
    Tool::new(
        "issue_comment",
        "在 issue 上写评论：进展、发现、结果。用户看的是 issue，不是你的会话，结论要记在这里。会投给正在处理它的 agent。\
         要把 issue 交给用户，直接用 issue_update 的 message 写，不用先评论。",
        Order::InTurn,
        move |CommentArgs { issue, text, files }, context| {
            let board = board.clone();
            async move {
                let files = workspace::keep(&context, &files).await?;
                Ok(Plan::commit_after(move |tx| {
                    said(&board, tx, board.comment(tx, &actor(&context), issue, text, files)?)
                }))
            }
        },
    )
}

fn stop(board: Board) -> Tool {
    Tool::new(
        "issue_stop",
        "停下正在处理某个 issue 的会话（在跑的命令结束，排队的消息不再处理），再改它的状态。\
         用来叫停已经不需要的工作，或让它改做别的。不能用在你正在处理的这个 issue 上。",
        Order::InTurn,
        move |StopArgs { issue, status, message }, context| {
            let board = board.clone();
            async move {
                let halt = Halt::new(status, message)?;
                let actor = actor(&context);
                // 停过的再停一次没有影响，所以可以放在准备里
                let halted = board.halt(&actor, issue).await?;
                let stopped = halted.sessions;
                Ok(Plan::commit_after(move |tx| {
                    let (outcome, after) = board.halted(tx, &actor, halted, halt)?;
                    let text = match stopped {
                        0 => "没有在跑的会话。".into(),
                        n => format!("停下了 {n} 个会话。"),
                    };
                    Ok((Output::ok(format!("{text}{}", board.render(tx)?.outcome(&outcome))), after))
                }))
            }
        },
    )
}
