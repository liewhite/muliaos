//! 触发器给 agent 的工具。

use anyhow::Result;
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Fired, How, New, Patch, Phase, Trigger, Triggers};
use crate::agents;
use crate::text::time;
use crate::tools::{Context, Order, Output, Plan, Tool};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// 只看这个 agent（名字）的
    agent: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    /// 1 到 64 个字，不能重名
    name: String,
    /// 给哪个 agent（名字）开会话；省略就是你自己
    agent: Option<String>,
    /// 每次触发时新会话收到的第一条消息。新会话看不到现在的对话，要写全
    prompt: String,
    how: How,
    /// 省略就是启用
    enabled: Option<bool>,
}

/// 只改给出的。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    /// 现在的名字
    trigger: String,
    /// 新名字
    name: Option<String>,
    prompt: Option<String>,
    /// 整个换掉
    how: Option<How>,
    enabled: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NameArgs {
    /// 触发器的名字
    trigger: String,
}

pub fn all(triggers: &Triggers) -> Vec<Tool> {
    vec![
        list(triggers.clone()),
        create(triggers.clone()),
        update(triggers.clone()),
        run(triggers.clone()),
        delete(triggers.clone()),
    ]
}

fn shown(triggers: &Triggers, tx: &Transaction, trigger: &Trigger) -> Result<Value> {
    let time = |at: i64| time(at, triggers.timezone());
    let mut shown = json!({
        "trigger": trigger.name,
        "agent": agents::get(tx, trigger.agent)?.config.name,
        "how": trigger.how,
        "prompt": trigger.prompt,
        "last_fired": trigger.last_fired.map(time),
        "held_by_last_session": super::held(tx, trigger)?,
        "fault": trigger.fault.as_ref().map(|f| json!({ "since": time(f.at), "error": f.error })),
    });
    match &trigger.phase {
        Phase::Off => shown["state"] = "停用".into(),
        Phase::On { next } => {
            shown["state"] = "启用".into();
            shown["next"] = next.map(time).into();
        }
        Phase::Finished { at, missed } => {
            shown["state"] = match missed {
                Some(why) => format!("{} 结束了，没有触发：{why}", time(*at)),
                None => format!("{} 结束了", time(*at)),
            }
            .into();
        }
    }
    Ok(shown)
}

fn output(value: &Value) -> Result<Output> {
    Ok(Output::ok(serde_json::to_string_pretty(value)?))
}

fn list(triggers: Triggers) -> Tool {
    Tool::new(
        "trigger_list",
        "列出触发器：怎么触发、下次什么时候、上次什么时候、连续跳过了几次、出了什么故障。",
        Order::InTurn,
        move |ListArgs { agent }, _| {
            let triggers = triggers.clone();
            async move {
                Ok(Plan::commit(move |tx| {
                    let agent = agent.map(|name| agents::named(tx, &name)).transpose()?.map(|a| a.id);
                    let all = triggers.all(tx)?;
                    let wanted = all.iter().filter(|t| agent.is_none_or(|id| t.agent == id));
                    let lines = wanted.map(|t| shown(&triggers, tx, t)).collect::<Result<Vec<_>>>()?;
                    output(&lines.into())
                }))
            }
        },
    )
}

fn create(triggers: Triggers) -> Tool {
    Tool::new(
        "trigger_create",
        "建触发器：到点、到时刻或有了事件，就给 agent 开一个新会话。每次都是新会话，要跨次记住的东西写进记忆或文件。\
         how 有三种：schedule 按 cron 定时，once 到某个时刻触发一次，stream 一直跑着一条命令、它输出的每一行是一个事件。\
         「有变化才处理」的加 check：先跑一条便宜的命令，有输出（output）或输出变了（changed，只有 schedule 能用）才开会话，\
         输出放在 <event> 里交给新会话。要即时的用 stream。建好后可以用 trigger_run 试一次。",
        Order::InTurn,
        move |CreateArgs { name, agent, prompt, how, enabled }, context: Context| {
            let triggers = triggers.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let agent = agent.map_or(Ok(context.agent), |name| agents::named(tx, &name).map(|a| a.id))?;
                    let new = New { name, agent, prompt, how, enabled: enabled.unwrap_or(true) };
                    let (trigger, after) = triggers.create(tx, new)?;
                    Ok((output(&shown(&triggers, tx, &trigger)?)?, after))
                }))
            }
        },
    )
}

fn update(triggers: Triggers) -> Tool {
    Tool::new(
        "trigger_update",
        "改触发器，只改给出的字段。停用再启用的从现在算起，停用期间的不补。改了 stream 的命令会重起它，攒着的事件丢掉。",
        Order::InTurn,
        move |UpdateArgs { trigger, name, prompt, how, enabled }, _| {
            let triggers = triggers.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let id = triggers.named(tx, &trigger)?.id;
                    let (trigger, after) = triggers.update(tx, id, Patch { name, prompt, how, enabled })?;
                    Ok((output(&shown(&triggers, tx, &trigger)?)?, after))
                }))
            }
        },
    )
}

fn run(triggers: Triggers) -> Tool {
    Tool::new(
        "trigger_run",
        "立即触发一次，不影响它下次什么时候触发，停用的也能跑。有 check 的照样先检查。上一次开的会话还没做完时不能跑。",
        Order::InTurn,
        move |NameArgs { trigger }, _| {
            let triggers = triggers.clone();
            async move {
                let id = triggers.find(trigger.clone()).await?;
                let attempt = triggers.try_now(id).await?;
                Ok(Plan::commit_after(move |tx| {
                    let (fired, after) = triggers.run(tx, attempt)?;
                    let output = match fired {
                        Fired::Started(_) => Output::ok(format!("「{trigger}」触发了，已经开了新会话")),
                        Fired::Quiet(why) => Output::ok(format!("没有触发：{why}")),
                        Fired::Missed(why) => Output::error(why),
                    };
                    Ok((output, after))
                }))
            }
        },
    )
}

fn delete(triggers: Triggers) -> Tool {
    Tool::new(
        "trigger_delete",
        "删除触发器。它开过的会话留着。",
        Order::InTurn,
        move |NameArgs { trigger }, _| {
            let triggers = triggers.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let Trigger { id, name, .. } = triggers.named(tx, &trigger)?;
                    Ok((Output::ok(format!("已经删除「{name}」")), triggers.remove(tx, id)?))
                }))
            }
        },
    )
}
