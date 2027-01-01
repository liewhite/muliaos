//! SKILL.md 的格式。

use serde::Deserialize;

pub const MAIN: &str = "SKILL.md";

/// 说明最多多少字：它在每个能用这个 skill 的 agent 的每次请求里。
const MAX_DESCRIPTION: usize = 2000;

/// SKILL.md 开头 YAML 里平台认的部分，别的键不管。
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct Head {
    #[serde(default)]
    name: Option<String>,
    /// 什么时候该用它
    pub description: String,
    /// 每次执行前要用户批准的脚本
    #[serde(default)]
    pub approval: Vec<String>,
}

/// `exists`：这个 skill 里有没有某个文件。
pub fn parse(text: &str, skill: &str, exists: impl Fn(&str) -> bool) -> Result<Head, String> {
    let text = text.replace("\r\n", "\n");
    let body = text.strip_prefix("---\n").ok_or("开头要有 --- 包起来的 YAML，至少有 description")?;
    let (yaml, _) = body.split_once("\n---").ok_or("开头的 YAML 没有结束的 ---")?;
    let head: Head = serde_yaml_ng::from_str(yaml).map_err(|e| format!("开头的 YAML 不对：{e}"))?;
    if head.description.trim().is_empty() {
        return Err("description 不能为空".into());
    }
    let size = head.description.chars().count();
    if size > MAX_DESCRIPTION {
        return Err(format!("description 有 {size} 字，最多 {MAX_DESCRIPTION}：只写什么时候该用，做法写在正文"));
    }
    if let Some(name) = head.name.as_ref().filter(|n| *n != skill) {
        return Err(format!("name（{name}）与 skill 名 {skill} 不同"));
    }
    if let Some(missing) = head.approval.iter().find(|path| !exists(path)) {
        return Err(format!("approval 里的脚本 {missing} 不存在：先写好脚本再列进来"));
    }
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_head_and_says_what_is_wrong() {
        let parse = |text: &str| parse(text, "a", |path| path == "run.sh");
        let head =
            parse("---\nname: a\ndescription: |\n  多行\n  说明\napproval: [run.sh]\nother: 1\n---\n正文").unwrap();
        assert!(head.description.contains("说明") && head.approval == ["run.sh"]);
        for (text, why) in [
            ("正文", "---"),
            ("---\ndescription: x\n", "结束"),
            ("---\nname: a\n---\n", "description"),
            ("---\ndescription: ' '\n---\n", "不能为空"),
            ("---\nname: b\ndescription: x\n---\n", "不同"),
            ("---\ndescription: x\napproval: [no.sh]\n---\n", "no.sh"),
        ] {
            let got = parse(text).unwrap_err();
            assert!(got.contains(why), "{text:?}: {got}");
        }
    }
}
