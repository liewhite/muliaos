//! 工具的长输出分页。纯函数。

/// 一次最多给多少字。
pub const BUDGET: usize = 40_000;

/// 太长就截到 `limit` 个字，说明怎么看全文。
pub fn clip(text: &str, limit: usize, more: &str) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…[共 {} 字，只给了前 {limit} 字；{more}]", &text[..cut], text.chars().count()),
        None => text.into(),
    }
}

/// 从第 `offset` 项（1 起）起，加起来不超过 [`BUDGET`]，但至少一项。没给完就说明从哪里继续。
pub fn page(total: usize, offset: usize, unit: &str, item: impl Fn(usize) -> String) -> Result<String, String> {
    if offset == 0 || (offset > total && offset > 1) {
        return Err(format!("offset 从 1 起，一共 {total} {unit}"));
    }
    let mut used = 0;
    let mut shown: Vec<String> = (offset..=total)
        .map(item)
        .take_while(|text| {
            let first = used == 0;
            used += text.chars().count() + 1;
            first || used <= BUDGET
        })
        .collect();
    let last = offset + shown.len() - 1;
    if last < total {
        shown.push(format!("[到了输出上限，停在第 {last} {unit}，一共 {total} {unit}；接着看用 offset={}]", last + 1));
    }
    Ok(shown.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_where_to_go_on() {
        let big = |n: usize| format!("{n}{}", "长".repeat(15_000));
        let first = page(3, 1, "条", big).unwrap();
        assert!(first.contains("\n2长") && !first.contains("\n3长") && first.ends_with("offset=3]"));
        assert!(page(3, 3, "条", big).unwrap().ends_with('长'));
        let huge = page(2, 1, "条", |_| "长".repeat(BUDGET * 2)).unwrap();
        assert!(huge.ends_with("offset=2]"), "always at least one");
        assert_eq!(page(0, 1, "条", big).unwrap(), "");
        assert!(page(3, 4, "条", big).is_err() && page(3, 0, "条", big).is_err());
        assert!(clip("一二三", 2, "x").starts_with("一二…[共 3 字") && clip("一二", 2, "x") == "一二");
    }
}
