//! 配置时区的日历。

use anyhow::Result;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use std::ops::Range;

use crate::refuse;

#[derive(Debug, Clone)]
pub struct Calendar(pub TimeZone);

impl Calendar {
    pub fn today(&self) -> Date {
        Timestamp::now().to_zoned_datetime(self.0.clone()).date()
    }

    /// 到今天为止的这么多天，从早到晚。
    pub fn last(&self, days: u16) -> Result<Vec<Date>> {
        let today = self.today();
        (0..i64::from(days)).rev().map(|ago| Ok(today.checked_sub(ago.days())?)).collect()
    }

    /// 这一天从什么时候到什么时候，Unix 毫秒，不含末尾。
    pub fn span(&self, day: Date) -> Result<Range<i64>> {
        let start =
            |day: Date| Ok::<_, jiff::Error>(day.to_zoned_datetime(self.0.clone())?.timestamp().as_millisecond());
        match (start(day), day.tomorrow().and_then(start)) {
            (Ok(start), Ok(end)) => Ok(start..end),
            // 日历的两头
            (Err(_), _) | (_, Err(_)) => refuse!("{day} 超出了能查的范围"),
        }
    }
}

/// `field`：出错时说是哪个字段。
pub fn day(field: &str, text: &str) -> Result<Date> {
    match text.trim().parse() {
        Ok(day) => Ok(day),
        Err(_) => refuse!("{field} 要写成 YYYY-MM-DD"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_follow_the_clock_of_the_time_zone() {
        let calendar = Calendar(TimeZone::get("America/New_York").unwrap());
        let hours = |day: &str| {
            let span = calendar.span(day.parse().unwrap()).unwrap();
            (span.end - span.start) / 3_600_000
        };
        assert_eq!((hours("2026-03-07"), hours("2026-03-08"), hours("2026-11-01")), (24, 23, 25));
        let last = calendar.last(3).unwrap();
        assert!(last.len() == 3 && last[2] == calendar.today() && last[0] < last[1]);
        for edge in ["9999-12-31", "-009999-01-01"] {
            let why = calendar.span(day("day", edge).unwrap()).unwrap_err();
            assert!(why.is::<crate::refused::Refused>(), "{edge}: {why}");
        }
        assert!(day("day", "昨天").is_err() && day("day", " 2026-11-02 ").is_ok());
    }
}
