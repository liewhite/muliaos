//! `run_shell`，以及它和 `skill_run` 共用的前台/后台执行方式。

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use muliao_protocol::{Limit, Shell, Streams};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agents::Workspace;
use crate::execution::SecretRef;
use crate::tools::{Action, Background, Order, Plan, Problem, Tool, rejected};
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

/// 命令怎么跑：前台等到结束（有时限），或后台跑、结束时回信。
pub enum Mode {
    Wait(NonZeroU64),
    Background { heartbeat_seconds: Option<f64> },
}

impl Mode {
    /// 从工具参数里的 background、timeout、heartbeat_seconds 得出；组合不对就拒绝。
    pub fn of(background: bool, timeout: Option<NonZeroU64>, heartbeat_seconds: Option<f64>) -> Result<Mode, Problem> {
        match (background, timeout, heartbeat_seconds) {
            (false, _, Some(_)) => Err(rejected("heartbeat_seconds 只用于后台运行")),
            (false, None, None) => {
                Err(rejected("前台运行必须给 timeout（秒，按命令预计要多久估）；要长时间跑就用 background=true"))
            }
            (false, Some(timeout), None) => Ok(Mode::Wait(timeout)),
            (true, Some(_), _) => Err(rejected("后台运行不给 timeout：它没有时限，用 job_kill 结束")),
            (true, None, heartbeat_seconds) => Ok(Mode::Background { heartbeat_seconds }),
        }
    }
}

pub fn run_shell(vault: Vault) -> Tool {
    Tool::new(
        "run_shell",
        "在你的工作目录里用 bash 执行命令，返回退出码，以及标准输出与标准错误合在一起的文字。\
         前台运行必须给 timeout（秒），到时结束整组进程并返回已有的输出。输出太长时省略中间。\
         要跑很久或想边跑边做别的，用 background=true：立即返回任务号，没有时限，全部输出写进日志文件，结束时退出码和最后的输出\
         作为消息回到这个会话，期间会话处于等待中；用 job_status 看进度、job_kill 结束。\
         同一条回复里相邻的几个 run_shell 会同时执行，有先后依赖的写在一条命令里，或分几次调用。\
         secrets 里的名字作为同名环境变量注入，输出里出现的值会被打码。\
         heredoc 的内容里本身含有结束标记（如 EOF）时换一个不会出现的标记，否则内容会在那一行被截断。",
        Order::Concurrent,
        move |Args { command, timeout, background, heartbeat_seconds, secrets }, context| {
            let vault = vault.clone();
            async move {
                if command.trim().is_empty() {
                    return Err(rejected("command 不能为空"));
                }
                let mode = Mode::of(background, timeout, heartbeat_seconds)?;
                let deed = Deed { title: "执行命令".into(), what: command.clone(), approval: false };
                let secrets = match vault.obtain(&context, secrets, Purpose::Command, deed).await? {
                    Obtained::Ready { secrets, .. } => secrets,
                    Obtained::Ask(plan) => return Ok(plan),
                };
                Ok(run(&context.workspace, command.clone(), command, mode, secrets))
            }
        },
    )
}

/// 在工作目录里执行，最多等 `timeout` 秒。
pub fn plan(workspace: &Workspace, command: String, timeout: NonZeroU64, secrets: BTreeMap<String, SecretRef>) -> Plan {
    Plan::Act(Action::Shell(workspace.request(shell(command, Some(timeout)), secrets)))
}

/// 在工作目录里按 `mode` 执行；`label` 是后台任务在列表和结束消息里显示的名字。
pub fn run(
    workspace: &Workspace,
    command: String,
    label: String,
    mode: Mode,
    secrets: BTreeMap<String, SecretRef>,
) -> Plan {
    match mode {
        Mode::Wait(timeout) => plan(workspace, command, timeout, secrets),
        Mode::Background { heartbeat_seconds } => {
            let request = workspace.request(shell(command, None), secrets);
            Plan::Background(Background { request, label, heartbeat_seconds })
        }
    }
}

fn shell(command: String, timeout: Option<NonZeroU64>) -> Shell {
    let output_limit = Limit::try_from(OUTPUT).expect("well below the protocol limit");
    let timeout_ms = timeout.map(|t| t.get().saturating_mul(1000));
    Shell { command, timeout_ms, output_limit, streams: Streams::Merged }
}
