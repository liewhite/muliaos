//! `run_shell`。

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use muliao_protocol::{Limit, Shell, Streams};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agents::Workspace;
use crate::execution::SecretRef;
use crate::tools::{Action, Order, Plan, Tool, rejected};
use crate::vault::{Purpose, Vault};

/// 结果里最多带多少字节的输出。
const OUTPUT: usize = 100_000;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// 要执行的命令（bash）
    command: String,
    /// 最多等多少秒，到时结束整组进程；按命令预计要多久估
    timeout: NonZeroU64,
    /// 作为同名环境变量注入的 secret
    #[serde(default)]
    secrets: Vec<String>,
}

pub fn run_shell(vault: Vault) -> Tool {
    Tool::new(
        "run_shell",
        "在你的工作目录里用 bash 执行命令，返回退出码，以及标准输出与标准错误合在一起的文字。\
         必须给 timeout（秒），到时结束整组进程并返回已有的输出。输出太长时省略中间。\
         同一条回复里相邻的几个 run_shell 会同时执行，有先后依赖的写在一条命令里，或分几次调用。\
         secrets 里的名字作为同名环境变量注入，输出里出现的值会被打码。",
        Order::Concurrent,
        move |Args { command, timeout, secrets }, context| {
            let vault = vault.clone();
            async move {
                if command.trim().is_empty() {
                    return Err(rejected("command 不能为空"));
                }
                let secrets = vault.issue(context.agent, secrets, Purpose::Command).await?;
                Ok(plan(&context.workspace, command, timeout, secrets))
            }
        },
    )
}

/// 在工作目录里执行，最多等 `timeout` 秒。
pub fn plan(workspace: &Workspace, command: String, timeout: NonZeroU64, secrets: BTreeMap<String, SecretRef>) -> Plan {
    let output_limit = Limit::try_from(OUTPUT).expect("well below the protocol limit");
    let timeout_ms = Some(timeout.get().saturating_mul(1000));
    let shell = Shell { command, timeout_ms, output_limit, streams: Streams::Merged };
    Plan::Act(Action::Shell(workspace.request(shell, secrets)))
}
