//! 怎么触发：配置的写法，和下一次是什么时候。纯函数。

use anyhow::Result;
use cronexpr::MakeTimestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::refuse;

/// 怎么触发。要存库，改写法时要加一步迁移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum How {
    /// 按 cron 定时。上一次开的会话还没做完就跳过这一次。停机期间错过的只补一次，停用期间的不补
    Schedule {
        /// 5 段 cron（分 时 日 月 周），如 `0 9 * * 1-5`；用平台配置的时区
        cron: String,
        /// 触发前先跑的检查，省得没事也开会话
        check: Option<Check>,
    },
    /// 到某个时刻触发一次，然后结束。上一次开的会话还没做完就等它做完
    Once {
        /// ISO 8601，如 `2027-03-01T09:30`；不带时区就用平台配置的。必须在将来
        at: String,
        check: Option<Check>,
    },
    /// 平台一直跑着一条命令，它标准输出的每一行是一个事件。退出了会自动重起；上一次开的会话没做完时事件攒着，不会丢
    Stream {
        /// bash 命令，在 agent 的工作目录里跑。断线重连、去重由它自己负责
        command: String,
        /// 作为同名环境变量注入的 secret
        #[serde(default)]
        secrets: Vec<String>,
        /// 第一个事件到了之后再等几秒，这期间的合在一起触发一次；省略是 5
        #[serde(default = "debounce")]
        debounce_seconds: u32,
    },
}

/// 触发前先跑的一条命令，在 agent 的工作目录里。退出码不是 0 算出错。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// bash 命令，只看它的标准输出
    pub command: String,
    pub fire_when: FireWhen,
    /// 作为同名环境变量注入的 secret
    #[serde(default)]
    pub secrets: Vec<String>,
    /// 最多跑几秒；省略是 60
    #[serde(default = "timeout")]
    pub timeout_seconds: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum FireWhen {
    /// 有输出才触发，输出交给 agent
    Output,
    /// 输出和上一次不同才触发，把差异和现在的输出交给 agent；第一次只记下来
    Changed,
}

fn debounce() -> u32 {
    5
}

fn timeout() -> u32 {
    60
}

/// 最长的等待和检查时限。
const LONGEST: u32 = 3600;

impl How {
    /// 核对并理好写法。
    pub fn checked(self, now: i64, timezone: &TimeZone) -> Result<Self> {
        let how = match self {
            Self::Schedule { cron, check } => {
                let cron = cron.split_whitespace().collect::<Vec<_>>().join(" ");
                next(&cron, now, timezone)?;
                Self::Schedule { cron, check }
            }
            Self::Once { at, check } => {
                let at = instant(&at, timezone)?;
                if at.timestamp().as_millisecond() <= now {
                    refuse!("at 必须在将来");
                }
                Self::Once { at: at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(), check }
            }
            stream @ Self::Stream { .. } => stream,
        };
        if let Self::Once { check: Some(Check { fire_when: FireWhen::Changed, .. }), .. } = how {
            refuse!("once 只检查一次，没有上一次可比，fire_when 只能是 output");
        }
        let (command, seconds) = match &how {
            Self::Schedule { check: None, .. } | Self::Once { check: None, .. } => return Ok(how),
            Self::Schedule { check: Some(check), .. } | Self::Once { check: Some(check), .. } => {
                if check.timeout_seconds == 0 {
                    refuse!("timeout_seconds 至少是 1");
                }
                (&check.command, check.timeout_seconds)
            }
            Self::Stream { command, debounce_seconds, .. } => (command, *debounce_seconds),
        };
        if command.trim().is_empty() {
            refuse!("command 不能为空");
        }
        if seconds > LONGEST {
            refuse!("秒数最多 {LONGEST}");
        }
        Ok(how)
    }

    /// `after` 之后第一次到期；常驻流没有到期。
    pub fn next(&self, after: i64, timezone: &TimeZone) -> Result<Option<i64>> {
        Ok(match self {
            Self::Schedule { cron, .. } => Some(next(cron, after, timezone)?),
            Self::Once { at, .. } => Some(instant(at, timezone)?.timestamp().as_millisecond()),
            Self::Stream { .. } => None,
        })
    }

    pub fn check(&self) -> Option<&Check> {
        match self {
            Self::Schedule { check, .. } | Self::Once { check, .. } => check.as_ref(),
            Self::Stream { .. } => None,
        }
    }

    pub fn secrets(&self) -> &[String] {
        match self {
            Self::Schedule { check, .. } | Self::Once { check, .. } => check.as_ref().map_or(&[], |c| &c.secrets),
            Self::Stream { secrets, .. } => secrets,
        }
    }
}

fn next(cron: &str, after: i64, timezone: &TimeZone) -> Result<i64> {
    // 库的写法里第 6 段是时区；只收 5 段，免得有人把秒写进来
    if cron.split(' ').count() != 5 {
        refuse!("cron 要正好 5 段（分 时 日 月 周），收到「{cron}」");
    }
    let Some(zone) = timezone.iana_name() else { anyhow::bail!("the time zone has no IANA name; set `timezone`") };
    let found = cronexpr::parse_crontab(&format!("{cron} {zone}"))
        .and_then(|cron| cron.find_next(MakeTimestamp::from_millisecond(after)?));
    match found {
        Ok(at) => Ok(at.timestamp().as_millisecond()),
        Err(e) => refuse!("cron「{cron}」不对，或永远不会到：{e}"),
    }
}

fn instant(text: &str, timezone: &TimeZone) -> Result<ZonedDateTime> {
    let text = text.trim();
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(at.to_zoned_datetime(timezone.clone()));
    }
    match text.parse::<DateTime>().and_then(|at| at.to_zoned_datetime(timezone.clone())) {
        Ok(at) => Ok(at),
        Err(_) => refuse!("时刻「{text}」不对，要写成 2027-03-01T09:30 或带时区的 2027-03-01T09:30+08:00"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> TimeZone {
        TimeZone::get("Asia/Shanghai").unwrap()
    }

    fn at(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    fn schedule(cron: &str) -> How {
        How::Schedule { cron: cron.into(), check: None }
    }

    #[test]
    fn a_schedule_follows_the_configured_time_zone() {
        let friday = at("2027-01-01T10:00:00+08:00");
        let next = |cron: &str| schedule(cron).next(friday, &zone()).unwrap().unwrap();
        assert_eq!(next("0 9 * * 1-5"), at("2027-01-04T09:00:00+08:00"));
        assert_eq!(next("*/15 * * * *"), at("2027-01-01T10:15:00+08:00"), "strictly after");
        // 日和周都写了，符合一个就算
        assert_eq!(next("0 0 15 * 0"), at("2027-01-03T00:00:00+08:00"));
    }

    #[test]
    fn what_can_never_fire_is_refused() {
        let now = at("2027-01-01T10:00:00+08:00");
        let refused = |how: How| how.checked(now, &zone()).unwrap_err().to_string();
        assert!(refused(schedule("0 0 9 * * 1")).contains("5 段"));
        assert!(refused(schedule("0 0 30 2 *")).contains("cron"));
        assert!(refused(schedule("61 * * * *")).contains("cron"));
        let once = |at: &str| How::Once { at: at.into(), check: None };
        assert!(refused(once("2027-01-01T10:00")).contains("将来"));
        assert!(refused(once("明天")).contains("时刻"));
        let How::Once { at: kept, .. } = once("2027-01-01T10:01").checked(now, &zone()).unwrap() else { panic!() };
        assert_eq!(kept, "2027-01-01T10:01:00+08:00");
        assert_eq!(once(&kept).next(now, &zone()).unwrap(), Some(at("2027-01-01T02:01:00Z")));
        let check = Check { command: " ".into(), fire_when: FireWhen::Output, secrets: vec![], timeout_seconds: 60 };
        assert!(refused(How::Schedule { cron: "* * * * *".into(), check: Some(check) }).contains("command"));
    }
}
