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
    pub(super) rules: Vec<Layer>,
}

/// 一组规则和它的来处。
#[derive(Debug, Clone)]
pub struct Layer {
    /// 哪个角色的；没有就是 agent 自己额外的
    pub role: Option<String>,
    pub rules: Rules,
}

/// 是哪条规则说的。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cause<'a> {
    /// 同 [`Layer::role`]
    pub role: Option<&'a str>,
    pub rule: &'a Rule,
}

/// 能不能，凭什么。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict<'a> {
    Granted(Grant<'a>),
    /// 有规则禁止它
    Denied(Cause<'a>),
    /// 没有谁给过
    Nothing,
}

impl Permissions {
    pub fn agent(&self) -> AgentId {
        self.agent
    }

    pub fn may(&self, action: Action, item: &Item) -> bool {
        matches!(self.judge(action, item), Verdict::Granted(_))
    }

    pub fn judge(&self, action: Action, item: &Item) -> Verdict<'_> {
        let find = |pick: fn(&Rules) -> &Vec<Rule>| {
            self.rules.iter().find_map(|Layer { role, rules }| {
                let rule = pick(rules).iter().find(|r| r.matches(action, item))?;
                Some(Cause { role: role.as_deref(), rule })
            })
        };
        let everyone = match *item {
            // 这两种不受禁止规则影响
            Item::Asset { owner, .. } if owner == Some(self.agent) => return Verdict::Granted(Grant::Owner),
            Item::Asset { kind: Kind::Memory, name, .. } if name == GLOBAL_MEMORY && action == Action::Use => {
                return Verdict::Granted(Grant::Everyone);
            }
            Item::Asset { .. } => false,
            Item::Tool { admin, .. } => !admin && action == Action::Use,
        };
        if let Some(cause) = find(|r| &r.deny) {
            Verdict::Denied(cause)
        } else if let Some(cause) = find(|r| &r.allow) {
            Verdict::Granted(Grant::Rule(cause))
        } else if everyone {
            Verdict::Granted(Grant::Everyone)
        } else if self.admin {
            Verdict::Granted(Grant::Admin)
        } else {
            Verdict::Nothing
        }
    }
}

/// 凭什么可以用或改。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Grant<'a> {
    Owner,
    /// 人人都可以
    Everyone,
    /// 有规则说到它
    Rule(Cause<'a>),
    /// 只因为是 admin
    Admin,
}

/// 有没有人是专门给了权限才用它、改它的。admin 什么都能用，不算。
pub fn in_use(by: &[Permissions], asset: &Asset) -> bool {
    let given = |p: &Permissions, action| matches!(p.judge(action, &asset.item()), Verdict::Granted(Grant::Rule(_)));
    by.iter().any(|p| given(p, Action::Use) || given(p, Action::Write))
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
            Permissions { agent, admin, rules: vec![Layer { role: None, rules }] }.may(action, &item)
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
    fn a_verdict_names_the_rule_and_its_role() {
        let layer = |role: Option<&str>, rules| Layer { role: role.map(Into::into), rules };
        let layers = [layer(Some("ops"), rules(&["use:skill:a*"], &[])), layer(None, rules(&[], &["*:skill:ab"]))];
        let who = Permissions { agent: AgentId::new(), admin: false, rules: layers.into() };
        let told = |name| match who.judge(Action::Use, &skill(name, None)) {
            Verdict::Granted(Grant::Rule(Cause { role, rule })) => (true, role, rule.text()),
            Verdict::Denied(Cause { role, rule }) => (false, role, rule.text()),
            other @ (Verdict::Granted(_) | Verdict::Nothing) => panic!("{other:?}"),
        };
        assert_eq!(told("aa"), (true, Some("ops"), "use:skill:a*"));
        assert_eq!(told("ab"), (false, None, "*:skill:ab"));
        assert_eq!(who.judge(Action::Write, &skill("aa", None)), Verdict::Nothing);
    }

    #[test]
    fn any_rule_that_grants_it_keeps_it_in_use() {
        let asset = Asset { kind: Kind::Skill, name: "a".into(), owner: Some(AgentId::new()) };
        let used = |admin, rules| {
            in_use(&[Permissions { agent: AgentId::new(), admin, rules: vec![Layer { role: None, rules }] }], &asset)
        };
        assert!(used(false, rules(&["use:skill:a"], &[])) && used(false, rules(&["write:skill:a"], &[])));
        assert!(!used(true, rules(&[], &[])) && !used(false, rules(&["*:skill:a"], &["*:skill:a"])));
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
