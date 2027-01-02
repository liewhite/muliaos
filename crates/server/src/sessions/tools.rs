//! 本领域给 agent 的工具：问用户、委派、后台命令、约唤醒。

use anyhow::Result;
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use rusqlite::Transaction;
use schemars::JsonSchema;
use serde::Deserialize;

use super::waits::{Beat, Errand, Thread, Wait, What};
use super::{Mail, Origin, SessionId, Sessions, State, store, waits};
use crate::agents;
use crate::db::{After, now};
use crate::models::{ModelRef, Models};
use crate::refuse;
use crate::refused::Refused;
use crate::tools::{Answer, Ask, Card, CardReply, Context, Order, Output, Plan, Problem, Question, Tool, rejected};

pub fn all(sessions: &Sessions, models: &Models, timezone: TimeZone) -> Vec<Tool> {
    vec![
        ask_user(),
        delegate_task(sessions.clone(), models.clone()),
        ask_agent(sessions.clone(), models.clone()),
        list_threads(sessions.clone()),
        stop_thread(sessions.clone()),
        wake_me(sessions.clone(), timezone),
        job_status(sessions.clone()),
        job_kill(sessions.clone()),
    ]
}

// ---- 问用户 ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AskArgs {
    /// 1–4 个问题，一次问完
    #[schemars(length(min = 1, max = 4))]
    questions: Vec<Question>,
}

fn ask_user() -> Tool {
    Tool::new(
        "ask_user",
        "问用户 1–4 个选择题（他总能选「其他」自己写），需要他拍板或给偏好时用；答案作为这个调用的结果回来。\
         只在用户在等这个会话时可用：触发器、issue、别人委派来的会话里不可用，那时在 issue 上交给用户。能自己查到或定下的事别问。",
        Order::InTurn,
        |AskArgs { questions }, context| async move {
            if let Some(Answer::User { reply, .. }) = &context.answer {
                return Ok(Plan::Answer(answered(&questions, reply)));
            }
            if !(1..=4).contains(&questions.len()) {
                return Err(rejected("questions 要 1–4 个"));
            }
            for (i, Question { question, header, options, .. }) in questions.iter().enumerate() {
                if !(2..=6).contains(&options.len()) {
                    return Err(rejected(format!("第 {} 个问题的 options 要 2–6 个", i + 1)));
                }
                if question.trim().is_empty() || header.trim().is_empty() {
                    return Err(rejected(format!("第 {} 个问题的 question、header 不能为空", i + 1)));
                }
            }
            let session = context.session;
            Ok(Plan::Ask(Box::new(move |tx| {
                if !store::is_awaited(tx, session)? {
                    refuse!(
                        "用户现在没在等这个会话，ask_user 用不了：需要他决定的事，在 issue 上交给他，或写进最后的回答"
                    );
                }
                Ok((Ask::User { card: Card::Questions { questions } }, After::default()))
            })))
        },
    )
}

fn answered(questions: &[Question], reply: &CardReply) -> String {
    match reply {
        CardReply::Chosen { answers } => {
            let each = questions.iter().zip(answers).map(|(q, a)| format!("- {}\n  答：{}", q.question, a.join("；")));
            format!("用户的回答：\n{}", each.collect::<Vec<_>>().join("\n"))
        }
        CardReply::Declined { reason } if reason.trim().is_empty() => "用户不想答这些问题。".into(),
        CardReply::Declined { reason } => format!("没有得到选择：{reason}"),
        CardReply::Approved { .. } | CardReply::Filled | CardReply::Unlocked { .. } | CardReply::Signed { .. } => {
            "用户同意了。".into()
        }
    }
}

// ---- 委派 ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DelegateArgs {
    /// 目标 agent 名（list_agents 查）；可以是你自己：开一个新的你做旁支任务
    agent: String,
    /// 自成一体的任务说明：对方只看得到这个 thread 里的内容
    task: String,
    /// thread 名，如 weekly-report；同一个 agent 同名即续聊（带着之前的上下文），不相关的事用新名字
    thread: String,
    /// true：做完后把回答作为消息交回你这里（期间你处于等待中）；false：不交回，用户在那个 thread 里看
    #[serde(default)]
    report_back: bool,
    /// 仅 report_back：每隔多少秒给你投一条它在做什么的检查（不填不检查）
    heartbeat_seconds: Option<f64>,
    /// 这个 thread 用的模型 `<服务商>:<模型名>`；只在新开 thread 时定，之后不变；不给就跟对方 agent 的配置走
    model: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AskAgentArgs {
    /// 目标 agent 名；可以是你自己
    agent: String,
    /// 自成一体的请求：对方只看得到这个 thread 里的内容
    message: String,
    /// thread 名；同名续聊
    thread: String,
    /// 这个 thread 用的模型 `<服务商>:<模型名>`；只在新开 thread 时定，之后不变；不给就跟对方 agent 的配置走
    model: Option<String>,
}

/// 谁交给谁，要交的话。
struct Commission {
    from: SessionId,
    by: agents::AgentId,
    to: String,
    thread: String,
    model: Option<ModelRef>,
    text: String,
}

async fn known(models: &Models, model: Option<String>) -> Result<Option<ModelRef>, Problem> {
    match model {
        Some(model) => Ok(Some(models.check(&model).await.map_err(|Refused(why)| rejected(why))?)),
        None => Ok(None),
    }
}

impl Commission {
    fn new(
        context: &Context,
        to: String,
        thread: String,
        model: Option<ModelRef>,
        text: String,
    ) -> Result<Self, Problem> {
        let (thread, text) = (thread.trim().to_string(), text.trim().to_string());
        if thread.is_empty() || thread.chars().count() > 100 {
            return Err(rejected("thread 要有名字，最长 100 个字"));
        }
        if text.is_empty() {
            return Err(rejected("要写清交给它什么"));
        }
        Ok(Self { from: context.session, by: context.agent, to, thread, model, text })
    }

    /// 交出去。返回怎么等它。`exclusive`：回答只能是这一件的。
    fn hand_over(self, sessions: &Sessions, tx: &Transaction, exclusive: bool) -> Result<(What, After)> {
        let Self { from, by, to, thread, model, text } = self;
        let agent = agents::named(tx, &to)?;
        let mail = Mail::other(Origin::Agent, format!("agent {}", agents::get(tx, by)?.config.name), text);
        let errand = Errand { agent: agent.id, thread: thread.clone(), model };
        let (session, after) = sessions.delegate(tx, from, &errand, mail)?;
        if waits::is_asked(tx, session)? || (exclusive && waits::is_followed(tx, session)?) {
            refuse!("thread「{thread}」上一件事的回答还没回来，等它，或者换个名字另开一个 thread");
        }
        Ok((What::Thread { session, agent: agent.config.name, name: thread }, after))
    }
}

fn delegate_task(sessions: Sessions, models: Models) -> Tool {
    Tool::new(
        "delegate_task",
        "把一件事交给某个 agent 的 thread（以你这个会话为发起方），不等结果，立即返回。默认它的回答不交回给你；\
         report_back=true 时回答作为消息交回这里（期间你处于等待中，可配心跳检查）。同一个 thread 连着交几件，只在都做完后交回最后一个回答。要等它的回答才能继续时用 ask_agent。",
        Order::InTurn,
        move |DelegateArgs { agent, task, thread, report_back, heartbeat_seconds, model }, context| {
            let (sessions, models) = (sessions.clone(), models.clone());
            async move {
                if heartbeat_seconds.is_some() && !report_back {
                    return Err(rejected("heartbeat_seconds 只用于 report_back=true"));
                }
                let model = known(&models, model).await?;
                let (session, commission) = (context.session, Commission::new(&context, agent, thread, model, task)?);
                Ok(Plan::commit_after(move |tx| {
                    let (what, mut after) = commission.hand_over(&sessions, tx, false)?;
                    let What::Thread { agent, name, .. } = &what else { unreachable!("hand_over opens a thread") };
                    let back = if report_back {
                        "回答会作为消息交回这里。"
                    } else {
                        "它的回答不会交回给你。"
                    };
                    let text = format!("已交给 {agent} 的 thread「{name}」。{back}");
                    if report_back {
                        let beat = heartbeat_seconds.map(Beat::every);
                        after = after.and(sessions.await_thread(tx, session, &what, beat)?);
                    }
                    Ok((Output::ok(text), after))
                }))
            }
        },
    )
}

fn ask_agent(sessions: Sessions, models: Models) -> Tool {
    Tool::new(
        "ask_agent",
        "问某个 agent 并等它回答：交给它的 thread（同名续聊），它的最后一条回答就是这个调用的结果。期间这个会话处于等待中。\
         同一条回复里相邻的几个会同时问。不需要等结果时用 delegate_task。",
        Order::Concurrent,
        move |AskAgentArgs { agent, message, thread, model }, context| {
            let (sessions, models) = (sessions.clone(), models.clone());
            async move {
                if let Some(Answer::Thread { output }) = &context.answer {
                    return Ok(Plan::Done(output.clone()));
                }
                let model = known(&models, model).await?;
                let commission = Commission::new(&context, agent, thread, model, message)?;
                Ok(Plan::Ask(Box::new(move |tx| {
                    let (what, after) = commission.hand_over(&sessions, tx, true)?;
                    let What::Thread { session, agent, name } = what else { unreachable!("hand_over opens a thread") };
                    Ok((Ask::Thread { session, agent, name }, after))
                })))
            }
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

fn said_state(state: &State) -> &'static str {
    match state {
        State::Idle => "空闲",
        State::Running => "在运行",
        State::Waiting => "在等待",
        State::Failed(_) => "失败",
    }
}

fn list_threads(sessions: Sessions) -> Tool {
    Tool::new(
        "list_threads",
        "列出这个会话委派开出的 thread：名字、agent、会话编号、状态、失败原因、最新回复（没做完时是中间回复）。",
        Order::Concurrent,
        move |Nothing {}, context| {
            let sessions = sessions.clone();
            async move {
                let list = move |tx: &Transaction| {
                    let threads = waits::threads(tx, context.session)?;
                    let line = |Thread { session, name, agent, state }: Thread| {
                        let said = store::last_answer(tx, session)?.unwrap_or_default();
                        let said: String = said.chars().take(1000).collect();
                        let why = match &state {
                            State::Failed(why) => format!("\n  失败原因：{why}"),
                            State::Idle | State::Running | State::Waiting => String::new(),
                        };
                        let state = said_state(&state);
                        Ok(format!("- 「{name}」，agent {agent}，{state}，会话 {session}{why}\n  最新回复：{said}"))
                    };
                    threads.into_iter().map(line).collect::<Result<Vec<_>>>()
                };
                let lines = sessions.0.db.read(list).await?;
                Ok(Plan::Answer(if lines.is_empty() { "没有开过 thread。".into() } else { lines.join("\n") }))
            }
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StopThreadArgs {
    /// thread 名
    thread: String,
    /// thread 的 agent；同名 thread 只有一个时可省略
    agent: Option<String>,
}

fn stop_thread(sessions: Sessions) -> Tool {
    Tool::new(
        "stop_thread",
        "停下这个会话开出的某个 thread：它正在跑的停下（已做的保留），排队的不再处理，它开出的 thread 也一并停下。",
        Order::InTurn,
        move |StopThreadArgs { thread, agent }, context| {
            let sessions = sessions.clone();
            async move {
                let all = sessions.0.db.read(move |tx| waits::threads(tx, context.session)).await?;
                let fits =
                    |t: &&Thread| t.name == thread && agent.as_ref().is_none_or(|a| a.eq_ignore_ascii_case(&t.agent));
                let found: Vec<_> = all.iter().filter(fits).collect();
                let [Thread { session, state, .. }] = found.as_slice() else {
                    return Err(rejected(match found.len() {
                        0 => format!("这个会话没有开过叫「{thread}」的 thread（list_threads 看有哪些）"),
                        _ => format!("有好几个 agent 的 thread 都叫「{thread}」，用 agent 指明是哪个"),
                    }));
                };
                // 停下是收敛的：重来一次也还是停着
                sessions.stop(*session).await.map_err(|e| Problem::Internal(e.into()))?;
                Ok(Plan::Answer(match state {
                    State::Running | State::Waiting => format!("已停下 thread「{thread}」，连同它开出的。"),
                    State::Idle | State::Failed(_) => format!("thread「{thread}」本来就没在跑。"),
                }))
            }
        },
    )
}

// ---- 约唤醒 ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WakeArgs {
    /// 多少秒后醒（与 at 二选一）
    after_seconds: Option<f64>,
    /// 什么时候醒，ISO 8601，如 2026-10-22T10:30；不带时区按平台的时区（与 after_seconds 二选一）
    at: Option<String>,
    /// 醒来时看到的提醒：要做什么
    note: Option<String>,
    /// true：取消已约的唤醒（其他参数都不给）
    #[serde(default)]
    cancel: bool,
}

/// 最远约到多久以后。
const FARTHEST: f64 = 366.0 * 86_400.0;

fn wake_me(sessions: Sessions, timezone: TimeZone) -> Tool {
    Tool::new(
        "wake_me",
        "约一个时间把这个会话叫醒：到时 note 作为消息投到这里，你接着做。一个会话至多约一个，再约就替换；cancel=true 取消。\
         期间会话处于等待中，约好后结束这一轮回答。别用它等后台命令和 report_back 的委派：它们的结果会自己回到这里；\
         在 issue 会话里等别的 issue，给本 issue 设依赖。",
        Order::InTurn,
        move |WakeArgs { after_seconds, at, note, cancel }, context| {
            let (sessions, timezone) = (sessions.clone(), timezone.clone());
            async move {
                let due = match (cancel, after_seconds, at) {
                    (true, None, None) => None,
                    (true, ..) => return Err(rejected("cancel=true 时不要再给时间")),
                    (false, Some(s), None) if s > 0.0 && s <= FARTHEST => Some(now() + (s * 1000.0) as i64),
                    (false, Some(_), None) => return Err(rejected("after_seconds 要大于 0，最多一年")),
                    (false, None, Some(at)) => Some(parse_time(&at, &timezone).map_err(rejected)?),
                    (false, Some(_), Some(_)) => return Err(rejected("after_seconds 和 at 只给一个")),
                    (false, None, None) => return Err(rejected("给 after_seconds 或 at（取消用 cancel=true）")),
                };
                let note = note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                let wake = match (due, note) {
                    (Some(_), None) => return Err(rejected("要写 note：醒来时要做什么")),
                    (Some(due), Some(note)) => Some((due, note)),
                    (None, _) => None,
                };
                let when = due.and_then(|d| Timestamp::from_millisecond(d).ok()).map(|t| t.to_zoned_datetime(timezone));
                Ok(Plan::commit_after(move |tx| {
                    let (had, after) = sessions.wake_at(tx, context.session, wake)?;
                    let text = match (when, had) {
                        (Some(at), had) => {
                            let replaced = if had { "（替换了之前约的）" } else { "" };
                            format!("约好了，{} 叫醒你{replaced}。", at.strftime("%Y-%m-%d %H:%M:%S%:z"))
                        }
                        (None, true) => "已取消。".into(),
                        (None, false) => "本来就没有约。".into(),
                    };
                    Ok((Output::ok(text), after))
                }))
            }
        },
    )
}

/// 不带时区的按 `zone`。
fn parse_time(text: &str, zone: &TimeZone) -> Result<i64, String> {
    let text = text.trim();
    let bad = |_| format!("at 不是 ISO 8601 时间（如 2026-10-22T10:30 或 2026-10-22T10:30+08:00）：{text}");
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(at.as_millisecond());
    }
    let local: DateTime = text.parse().map_err(bad)?;
    Ok(local.to_zoned_datetime(zone.clone()).map_err(bad)?.timestamp().as_millisecond())
}

// ---- 后台命令 ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    /// run_shell 后台运行返回的任务号
    job_id: i64,
}

fn job_status(sessions: Sessions) -> Tool {
    Tool::new(
        "job_status",
        "看这个会话的一个后台任务到哪了：跑了多久、最近的输出、全部输出在哪个文件。",
        Order::Concurrent,
        move |JobArgs { job_id }, context| {
            let sessions = sessions.clone();
            async move {
                let me = sessions.clone();
                let look = move |tx: &Transaction| {
                    let mine = waits::find(tx, job_id)?
                        .filter(|w| w.session == context.session && matches!(w.what, What::Job { .. }));
                    mine.map(|w: Wait| me.progress(tx, &w)).transpose()
                };
                let found = sessions.0.db.read(look).await?;
                Ok(Plan::Answer(found.ok_or_else(|| rejected(not_running(job_id)))?))
            }
        },
    )
}

fn job_kill(sessions: Sessions) -> Tool {
    Tool::new(
        "job_kill",
        "结束这个会话的一个后台任务（整组进程）。它的结局照常作为消息回到这里。",
        Order::InTurn,
        move |JobArgs { job_id }, context| {
            let sessions = sessions.clone();
            async move {
                match sessions.kill_job(context.session, job_id).await? {
                    Some(_) => Ok(Plan::Answer(format!("已要求结束后台任务 {job_id}，结束后会有消息。"))),
                    None => Err(rejected(not_running(job_id))),
                }
            }
        },
    )
}

fn not_running(id: i64) -> String {
    format!("这个会话没有在跑的后台任务 {id}：可能已经结束，结果在之前的消息里")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_without_a_zone_are_local() {
        let zone = TimeZone::get("Asia/Shanghai").unwrap();
        let at = |text| parse_time(text, &zone);
        assert_eq!(at("2026-10-22T10:30"), at("2026-10-22T02:30:00Z"));
        assert_eq!(at("2026-10-22 10:30"), at("2026-10-22T11:30+09:00"));
        assert!(at("明天").is_err());
    }
}
