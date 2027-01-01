//! 前置检查：触发之前先跑一条便宜的命令，有事才开会话。

use std::num::NonZeroU64;

use anyhow::{Result, bail};
use muliao_protocol::{Limit, Shell, ShellDone, ShellEnd, Streams};
use similar::TextDiff;

use super::how::{Check, FireWhen};
use crate::agents::{AgentId, Workspace};
use crate::execution::{Execution, Settled, SubmitError, WhyUnknown};
use crate::refused;
use crate::tools;
use crate::vault::{Purpose, Vault};

/// 输出最多多少字节。
const OUTPUT: usize = 100_000;
/// 客户端中途重启过的，重来几次。
const ATTEMPTS: usize = 5;

/// 检查的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 没事
    Quiet,
    /// 第一次，只记下输出
    Baseline(String),
    /// 有事。`baseline`：记下这次的输出
    Fire { event: Option<String>, baseline: Option<String> },
    /// 检查本身出了错
    Broken(String),
}

impl Verdict {
    /// 不用检查，直接触发。
    pub const ALWAYS: Self = Self::Fire { event: None, baseline: None };
}

/// 以这个 agent 的身份跑。重来多少次都一样，所以等多久、中途服务端重启都没关系。
pub async fn run(
    execution: &Execution,
    vault: &Vault,
    agent: AgentId,
    workspace: &Workspace,
    check: &Check,
    baseline: Option<&str>,
) -> Result<Verdict> {
    let secrets = match refused::sort(vault.issue(agent, check.secrets.clone(), Purpose::Command).await)? {
        Ok(secrets) => secrets,
        Err(why) => return Ok(Verdict::Broken(why.to_string())),
    };
    let shell = Shell {
        command: format!("set -o pipefail\n{}", check.command),
        timeout_ms: NonZeroU64::new(check.timeout_seconds.into()).map(|s| s.get() * 1000),
        output_limit: Limit::try_from(OUTPUT).expect("well below the protocol limit"),
        // 标准错误只在出错时才看
        streams: Streams::Apart,
    };
    for _ in 0..ATTEMPTS {
        let settled = match execution.repeatable(workspace.request(shell.clone(), secrets.clone())).await {
            Ok(settled) => settled,
            Err(SubmitError::NoSuchClient) => return Ok(Verdict::Broken("工作目录所在的客户端已经移除".into())),
            Err(SubmitError::TooLarge(_)) => return Ok(Verdict::Broken("命令太长".into())),
            Err(SubmitError::Internal(e)) => return Err(e),
        };
        return Ok(match settled {
            Settled::Unknown(WhyUnknown::Interrupted | WhyUnknown::Lost) => continue,
            Settled::Done(ShellDone { end: ShellEnd::Exited { code: 0 }, output, errors: _ }) => {
                match (output.omitted, check.fire_when) {
                    (1.., FireWhen::Changed) => Verdict::Broken(format!("输出超过 {OUTPUT} 字节，没法比较")),
                    (_, when) => decide(when, baseline, &tools::printed(&output)),
                }
            }
            failed @ (Settled::Done(_) | Settled::Failed(_) | Settled::NotExecuted(_) | Settled::Unknown(_)) => {
                Verdict::Broken(tools::shell_output(failed).text)
            }
        });
    }
    bail!("the client kept restarting during the check")
}

fn decide(when: FireWhen, baseline: Option<&str>, output: &str) -> Verdict {
    let output = output.trim_end().to_string();
    match (when, baseline) {
        (FireWhen::Output, _) if output.is_empty() => Verdict::Quiet,
        (FireWhen::Output, _) => Verdict::Fire { event: Some(output), baseline: None },
        (FireWhen::Changed, None) => Verdict::Baseline(output),
        (FireWhen::Changed, Some(before)) if before == output => Verdict::Quiet,
        (FireWhen::Changed, Some(before)) => {
            // 末行有没有换行不算差异
            let (before, now) = (format!("{before}\n"), format!("{output}\n"));
            let diff = TextDiff::from_lines(&before, &now).unified_diff().header("上一次", "现在").to_string();
            Verdict::Fire { event: Some(format!("{diff}\n现在的输出：\n{output}")), baseline: Some(output) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_only_when_something_happened() {
        assert_eq!(decide(FireWhen::Output, None, " \n"), Verdict::Quiet);
        assert_eq!(
            decide(FireWhen::Output, None, "来信\n"),
            Verdict::Fire { event: Some("来信".into()), baseline: None }
        );
        assert_eq!(decide(FireWhen::Changed, None, "a\n"), Verdict::Baseline("a".into()));
        assert_eq!(decide(FireWhen::Changed, Some("a"), "a\n\n"), Verdict::Quiet);
        let Verdict::Fire { event: Some(event), baseline } = decide(FireWhen::Changed, Some("a\nb"), "a\nc\n") else {
            panic!("it changed")
        };
        assert!(event.contains("-b\n+c") && event.ends_with("a\nc"), "{event}");
        assert_eq!(baseline.as_deref(), Some("a\nc"));
        // 变成没有输出也是变了
        assert!(matches!(decide(FireWhen::Changed, Some("a"), ""), Verdict::Fire { .. }));
    }
}
