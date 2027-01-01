//! `run_shell`。

use muliao_protocol::{Limit, Shell, ShellDone, ShellEnd};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Action, Order, Plan, Problem, Tool};

/// 结果里最多带多少字节的输出。
const OUTPUT: usize = 100_000;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// 要执行的命令（bash）
    command: String,
    /// 最多等多少秒，到时结束整组进程；按命令预计要多久估
    #[schemars(range(min = 1))]
    timeout: u64,
}

pub fn run_shell() -> Tool {
    Tool::new(
        "run_shell",
        "在你的工作目录里用 bash 执行命令，返回退出码，以及标准输出与标准错误合在一起的文字。\
         必须给 timeout（秒），到时结束整组进程并返回已有的输出。输出太长时省略中间。\
         同一条回复里相邻的几个 run_shell 会同时执行，有先后依赖的写在一条命令里，或分几次调用。",
        Order::Concurrent,
        |Args { command, timeout }, context| async move {
            if command.trim().is_empty() {
                return Err(Problem::Rejected("command 不能为空".into()));
            }
            if timeout == 0 {
                return Err(Problem::Rejected("timeout 要大于 0（秒）".into()));
            }
            let output_limit = Limit::try_from(OUTPUT).expect("well below the protocol limit");
            let timeout_ms = Some(timeout.saturating_mul(1000));
            let shell = Shell { command, timeout_ms, output_limit, log: None };
            Ok(Plan::Act(Action::Shell(context.workspace.request(shell))))
        },
    )
}

/// 跑过了的命令怎么说给模型。
pub fn describe(ShellDone { end, output }: &ShellDone) -> String {
    let end = match end {
        ShellEnd::Exited { code } => format!("exit_code: {code}"),
        ShellEnd::Signaled { signal } => format!("killed by signal {signal}"),
        ShellEnd::TimedOut => "killed after timeout".into(),
        ShellEnd::Canceled => "killed: canceled".into(),
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut all = format!("{end}\n{}", text(&output.head.0));
    if output.omitted > 0 {
        all += &format!("\n[这里省略了 {} 字节]\n{}", output.omitted, text(&output.tail.0));
    }
    all.trim_end().to_string()
}
