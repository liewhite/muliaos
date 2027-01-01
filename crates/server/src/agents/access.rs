//! 权限规则：谁能用、能改什么。纯逻辑。只防误操作、省上下文，不是安全隔离。

use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};

use super::AgentId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 用：调用工具（含 MCP server 的），看到并读到记忆和 skill，注入 secret
    Use,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Skill,
    Secret,
    Memory,
    Mcp,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Secret => "secret",
            Self::Memory => "memory",
            Self::Mcp => "mcp",
        }
    }
}

/// 权限管的一样东西。
#[derive(Debug, Clone, Copy)]
pub enum Item<'a> {
    Tool {
        name: &'a str,
        /// 管理类的，要专门给
        admin: bool,
    },
    Asset {
        kind: Kind,
        name: &'a str,
        /// 没有就是平台的
        owner: Option<AgentId>,
    },
}

/// 一样资源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub kind: Kind,
    pub name: String,
    /// 没有就是平台的
    pub owner: Option<AgentId>,
}

impl Asset {
    pub fn item(&self) -> Item<'_> {
        Item::Asset { kind: self.kind, name: &self.name, owner: self.owner }
    }
}

/// 人人可读的那块共享记忆。
pub const GLOBAL_MEMORY: &str = "global";

/// 一条规则，形如 `动作:种类:名字通配`。存的是原文。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rule {
    text: String,
    /// 没有就是 `*`
    action: Option<Action>,
    kind: Option<Class>,
    name: GlobMatcher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Tool,
    Asset(Kind),
}

impl Rule {
    pub fn matches(&self, action: Action, item: &Item) -> bool {
        let (class, name) = match *item {
            Item::Tool { name, .. } => (Class::Tool, name),
            Item::Asset { kind, name, .. } => (Class::Asset(kind), name),
        };
        self.action.is_none_or(|a| a == action) && self.covers(class, name)
    }

    /// 不论动作，规则说的是不是它。
    pub fn names(&self, item: &Item) -> bool {
        self.matches(Action::Use, item) || self.matches(Action::Write, item)
    }

    fn covers(&self, class: Class, name: &str) -> bool {
        self.kind.is_none_or(|k| k == class) && self.name.is_match(name)
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

impl PartialEq for Rule {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl From<Rule> for String {
    fn from(rule: Rule) -> Self {
        rule.text
    }
}

impl TryFrom<String> for Rule {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        let parts: Vec<&str> = text.splitn(3, ':').collect();
        let [action, kind, name] = parts[..] else {
            return Err(format!("规则 `{text}` 格式不对，应写成 动作:种类:名字，如 use:skill:relay-host"));
        };
        let action = match action {
            "use" => Some(Action::Use),
            "write" => Some(Action::Write),
            "*" => None,
            _ => return Err(format!("规则 `{text}`：动作只能是 use、write 或 *")),
        };
        let kind = match kind {
            "tool" => Some(Class::Tool),
            "skill" => Some(Class::Asset(Kind::Skill)),
            "secret" => Some(Class::Asset(Kind::Secret)),
            "memory" => Some(Class::Asset(Kind::Memory)),
            "mcp" => Some(Class::Asset(Kind::Mcp)),
            "*" => None,
            _ => return Err(format!("规则 `{text}`：种类只能是 tool、skill、secret、memory、mcp 或 *")),
        };
        if (action, kind) == (Some(Action::Write), Some(Class::Tool)) {
            return Err(format!("规则 `{text}`：工具只能 use，没有 write"));
        }
        if name.is_empty() {
            return Err(format!("规则 `{text}`：缺名字（任意名字写 *）"));
        }
        let glob = GlobBuilder::new(name).build().map_err(|_| format!("规则 `{text}`：名字的通配写法不对"))?;
        Ok(Self { action, kind, name: glob.compile_matcher(), text })
    }
}

/// 一组允许与禁止，禁止优先。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub allow: Vec<Rule>,
    pub deny: Vec<Rule>,
}

/// 一个 agent 的最终权限：base、各角色、自己的规则合在一起。
#[derive(Debug, Clone)]
pub struct Permissions {
    pub(super) agent: AgentId,
    pub(super) admin: bool,
    pub(super) rules: Vec<Rules>,
}

impl Permissions {
    pub fn agent(&self) -> AgentId {
        self.agent
    }

    pub fn may(&self, action: Action, item: &Item) -> bool {
        self.grant(action, item).is_some()
    }

    /// 凭什么可以；不可以就是 None。
    pub fn grant(&self, action: Action, item: &Item) -> Option<Grant> {
        let any = |pick: fn(&Rules) -> &Vec<Rule>| self.rules.iter().flat_map(pick).any(|r| r.matches(action, item));
        let everyone = match *item {
            // 这两种不受禁止规则影响
            Item::Asset { owner, .. } if owner == Some(self.agent) => return Some(Grant::Owner),
            Item::Asset { kind: Kind::Memory, name, .. } if name == GLOBAL_MEMORY && action == Action::Use => {
                return Some(Grant::Everyone);
            }
            Item::Asset { .. } => false,
            Item::Tool { admin, .. } => !admin && action == Action::Use,
        };
        if any(|r| &r.deny) {
            None
        } else if any(|r| &r.allow) {
            Some(Grant::Rule)
        } else if everyone {
            Some(Grant::Everyone)
        } else {
            self.admin.then_some(Grant::Admin)
        }
    }
}

/// 凭什么可以用或改。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant {
    Owner,
    /// 人人都可以
    Everyone,
    /// 有规则说到它
    Rule,
    /// 只因为是 admin
    Admin,
}

/// 有没有人是专门给了权限才用它的。admin 什么都能用，不算。
pub fn in_use(by: &[Permissions], asset: &Asset) -> bool {
    by.iter().any(|p| p.grant(Action::Use, &asset.item()) == Some(Grant::Rule))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(allow: &[&str], deny: &[&str]) -> Rules {
        let parse = |texts: &[&str]| texts.iter().map(|t| Rule::try_from(t.to_string()).unwrap()).collect();
        Rules { allow: parse(allow), deny: parse(deny) }
    }

    fn skill(name: &str, owner: Option<AgentId>) -> Item<'_> {
        Item::Asset { kind: Kind::Skill, name, owner }
    }

    #[test]
    fn deny_wins_except_over_ownership() {
        let agent = AgentId::new();
        let may = |rules: Rules, admin, action, item: Item| {
            Permissions { agent, admin, rules: vec![Rules::default(), rules] }.may(action, &item)
        };
        let none = || rules(&[], &[]);
        assert!(!may(none(), false, Action::Use, skill("a", None)));
        assert!(may(rules(&["use:skill:a*"], &[]), false, Action::Use, skill("ab", None)));
        assert!(!may(rules(&["use:skill:a*"], &[]), false, Action::Write, skill("ab", None)));
        assert!(!may(rules(&["*:*:*"], &["use:skill:ab"]), true, Action::Use, skill("ab", None)));
        assert!(may(rules(&[], &["*:*:*"]), false, Action::Write, skill("ab", Some(agent))));
        assert!(!may(none(), false, Action::Use, skill("ab", Some(AgentId::new()))));
        let global = || Item::Asset { kind: Kind::Memory, name: GLOBAL_MEMORY, owner: None };
        assert!(may(none(), false, Action::Use, global()) && !may(none(), false, Action::Write, global()));
        let tool = |admin| Item::Tool { name: "t", admin };
        assert!(may(none(), false, Action::Use, tool(false)) && !may(none(), false, Action::Use, tool(true)));
        assert!(
            may(none(), true, Action::Use, tool(true))
                && !may(rules(&[], &["use:tool:t"]), false, Action::Use, tool(false))
        );
    }

    #[test]
    fn bad_rules_say_why() {
        let why = |text: &str| Rule::try_from(text.to_string()).unwrap_err();
        assert!(why("use:skill").contains("格式"));
        assert!(why("read:skill:a").contains("动作"));
        assert!(why("use:file:a").contains("种类"));
        assert!(why("write:tool:a").contains("工具"));
        assert!(why("use:skill:").contains("缺名字"));
        assert!(why("use:skill:[a").contains("通配"));
    }
}
