//! 通知领域给 agent 的工具。

use schemars::JsonSchema;
use serde::Deserialize;

use super::{BODY, Notice, Notices, TITLE, Target};
use crate::refuse;
use crate::tools::{Order, Output, Plan, Tool};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// 短标题，一行
    title: String,
    /// 正文，几句话说清；最多 600 字
    body: String,
}

pub fn notify_user(notices: &Notices) -> Tool {
    let notices = notices.clone();
    Tool::new(
        "notify_user",
        "给用户的设备推一条通知，点开是这个会话。用户在等你回答时不用它：回答完平台会通知他。\
         没人在等的会话（触发器等开的）里，有值得他现在知道的事才用。",
        Order::InTurn,
        move |Args { title, body }, context| {
            let notices = notices.clone();
            async move {
                Ok(Plan::commit_after(move |tx| {
                    let fits = |text: &str, most| !text.trim().is_empty() && text.trim().chars().count() <= most;
                    if !fits(&title, TITLE) || !fits(&body, BODY) {
                        refuse!("标题要有 1 到 {TITLE} 个字，正文要有 1 到 {BODY} 个字");
                    }
                    let notice = Notice { title, body, target: Target::Session(context.session), review: false };
                    Ok((Output::ok("已通知用户"), notices.send(tx, notice)?))
                }))
            }
        },
    )
}
