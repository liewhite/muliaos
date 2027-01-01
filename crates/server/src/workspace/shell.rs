//! `run_shell`。

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use muliao_protocol::{Limit, Shell, Streams};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agents::Workspace;
use crate::execution::SecretRef;
use crate::tools::{Action, Background, Order, Plan, Tool, rejected};
use crate::vault::{Deed, Obtained, Purpose, Vault};

/// 结果里最多带多少字节的输出。
const OUTPUT: usize = 100_000;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// 要执行的命令（bash）
    command: String,
    /// 前台运行必须给：最多等多少秒，到时结束整组进程；按命令预计要多久估
    timeout: Option<NonZeroU64>,
    /// true：后台运行，立即返回任务号；结束时结果作为消息回到这个会话
    #[serde(default)]
    background: bool,
    /// 仅后台：每隔多少秒给你投一条检查（跑了多久、最近的输出）
    heartbeat_seconds: Option<f64>,
    /// 作为同名环境变量注入的 secret
    #[serde(default)]
    secrets: Vec<String>,
}

pub fn run_shell(vault: Vault) -> Tool {
    Tool::new(
        "run_shell",
        "在你的工作目录里用 bash 执行命令，返回退出码，以及标准输出与标准错误合在一起的文字。\
         前台运行必须给 timeout（秒），到时结束整组进程并返回已有的输出。输出太长时省略中间。\
         要跑很久或想边跑边做别的，用 background=true：立即返回任务号，没有时限，全部输出写进日志文件，结束时退出码和最后的输出\
         作为消息回到这个会话，期间会话处于等待中；用 job_status 看进度、job_kill 结束。\
         同一条回复里相邻的几个 run_shell 会同时执行，有先后依赖的写在一条命令里，或分几次调用。\
         secrets 里的名字作为同名环境变量注入，输出里出现的值会被打码。",
        Order::Concurrent,
        move |Args { command, timeout, background, heartbeat_seconds, secrets }, context| {
            let vault = vault.clone();
            async move {
                if command.trim().is_empty() {
                    return Err(rejected("command 不能为空"));
                }
                if heartbeat_seconds.is_some() && !background {
                    return Err(rejected("heartbeat_seconds 只用于后台运行"));
                }
                match (background, timeout) {
                    (false, None) => {
                        return Err(rejected(
                            "前台运行必须给 timeout（秒，按命令预计要多久估）；要长时间跑就用 background=true",
                        ));
                    }
                    (true, Some(_)) => return Err(rejected("后台运行不给 timeout：它没有时限，用 job_kill 结束")),
                    (false, Some(_)) | (true, None) => {}
                }
                let deed = Deed { title: "执行命令".into(), what: command.clone(), approval: false };
                let secrets = match vault.obtain(&context, secrets, Purpose::Command, deed).await? {
                    Obtained::Ready { secrets, .. } => secrets,
                    Obtained::Ask(plan) => return Ok(plan),
                };
                Ok(match timeout {
                    Some(timeout) => plan(&context.workspace, command, timeout, secrets),
                    None => {
                        let shell = shell(command.clone(), None);
                        let request = context.workspace.request(shell, secrets);
                        Plan::Background(Background { request, label: command, heartbeat_seconds })
                    }
                })
            }
        },
    )
}

/// 在工作目录里执行，最多等 `timeout` 秒。
pub fn plan(workspace: &Workspace, command: String, timeout: NonZeroU64, secrets: BTreeMap<String, SecretRef>) -> Plan {
    Plan::Act(Action::Shell(workspace.request(shell(command, Some(timeout)), secrets)))
}

fn shell(command: String, timeout: Option<NonZeroU64>) -> Shell {
    let output_limit = Limit::try_from(OUTPUT).expect("well below the protocol limit");
    let timeout_ms = timeout.map(|t| t.get().saturating_mul(1000));
    Shell { command, timeout_ms, output_limit, streams: Streams::Merged }
}
