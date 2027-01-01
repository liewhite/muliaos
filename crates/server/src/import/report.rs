//! 搬完之后说清楚：每一样原来多少、现在多少，什么没搬、为什么。

use std::collections::BTreeMap;
use std::fmt;

/// 为什么有的没有原样搬过来。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Agents,
    Skipped,
    Changed,
    Rules,
    Models,
    Enabled,
    Stopped,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Self::Agents => "已删除、归档的 agent",
            Self::Skipped => "没有搬",
            Self::Changed => "换了写法",
            Self::Rules => "没有对应写法、去掉的权限规则",
            Self::Models => "新配置里没有它的服务商的模型（照原名留着，用到时会报错；补上服务商或改 agent 的模型）",
            Self::Enabled => "原来启用着、现在停用的触发器",
            Self::Stopped => "搬的时候还没做完、停在原处的会话",
        }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    /// 名目 → 原来多少、现在多少
    pub counts: Vec<(&'static str, i64, i64)>,
    /// 同样的话只写一行，记下说了几次
    notes: BTreeMap<Section, BTreeMap<String, usize>>,
}

impl Report {
    pub fn note(&mut self, section: Section, what: impl Into<String>) {
        *self.notes.entry(section).or_default().entry(what.into()).or_default() += 1;
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "# 从旧系统搬来的数据\n\n| | 原来 | 现在 |\n|---|---:|---:|")?;
        for (what, old, new) in &self.counts {
            writeln!(f, "| {what} | {old} | {new} |")?;
        }
        for (section, notes) in &self.notes {
            writeln!(f, "\n## {}\n", section.title())?;
            for (note, times) in notes {
                match times {
                    1 => writeln!(f, "- {note}")?,
                    n => writeln!(f, "- {note}（{n}）")?,
                }
            }
        }
        if !self.notes.contains_key(&Section::Enabled) {
            writeln!(f, "\n## {}\n\n没有", Section::Enabled.title())?;
        }
        Ok(())
    }
}
