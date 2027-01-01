//! 关键字检索：用 SQLite FTS5 时，存进去和查的文字怎么写。纯函数。
//!
//! 自带的分词器把连着的汉字当成一个词，trigram 又查不了两个字的词。所以存之前把每个汉字隔开，各算一个词，
//! 查的时候整个关键字当短语（几个词挨着出现），几个字的都查得到，相关度也照常算。

/// 存进全文索引的写法。
pub fn indexed(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if stands_alone(c) {
            out.extend([' ', c, ' ']);
        } else {
            out.push(c);
        }
    }
    out
}

/// 不用空格分词的文字：汉字、假名、谚文。
fn stands_alone(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}')
}

/// `MATCH` 的写法：空白分开的每个关键字都要出现。没有能查的字就是 None。
pub fn query(text: &str) -> Option<String> {
    let phrases: Vec<_> = words(text).map(phrase).collect();
    (!phrases.is_empty()).then(|| phrases.join(" "))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().filter(|word| word.contains(char::is_alphanumeric))
}

fn phrase(word: &str) -> String {
    // 英文边打边查，没写完的词也算；数字要整个对上，#12 不该查出 #123
    let whole = word.chars().all(|c| !c.is_alphabetic());
    format!("\"{}\"{}", indexed(word).replace('"', " "), if whole { "" } else { "*" })
}

/// 摘出来给人看时，关键字前后各带多少字。
const BEFORE: usize = 20;
const AFTER: usize = 100;

/// 文字里第一处提到关键字的地方，写成一行。
pub fn excerpt(text: &str, query: &str) -> String {
    let fold = |text: &str| text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect::<Vec<_>>();
    let folded = fold(text);
    let found = |word: &str| {
        let word = fold(word);
        folded.windows(word.len()).position(|here| here == word)
    };
    // 中间隔着标点也会查到，那就找不到原样的，从头给
    let start = words(query).filter_map(found).min().unwrap_or(0).saturating_sub(BEFORE);
    let shown: String = text.chars().skip(start).take(BEFORE + AFTER).collect();
    let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 { format!("…{shown}") } else { shown }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;

    #[test]
    fn finds_words_of_any_length() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE VIRTUAL TABLE t USING fts5(text, content='', contentless_delete=1)").unwrap();
        let texts = ["清理了磁盘和旧的部署备份", "先部，再署", "Deploy run_shell #871 v2", "盘磁 #8712"];
        for (id, text) in texts.iter().enumerate() {
            db.execute("INSERT INTO t (rowid, text) VALUES (?1, ?2)", (id, indexed(text))).unwrap();
        }
        let find = |text: &str| -> Vec<usize> {
            let Some(query) = query(text) else { return vec![99] };
            let mut stmt = db.prepare("SELECT rowid FROM t WHERE t MATCH ?1 ORDER BY rowid").unwrap();
            stmt.query_map([query], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        assert_eq!(find("磁盘"), [0]);
        assert_eq!(find("磁"), [0, 3]);
        assert_eq!(find("旧的部署备份"), [0]);
        assert_eq!(find("部署 磁盘"), [0]);
        assert_eq!(find("部署 deploy"), [0; 0]);
        assert_eq!(find("run_sh"), [2]);
        assert_eq!(find("#871"), [2]);
        assert_eq!(find("\"部署\" OR* (NEAR"), [0; 0], "nothing is an operator");
        assert_eq!(find(" # — "), [99]);
        // 删掉没有的也行
        db.execute("DELETE FROM t WHERE rowid IN (0, 50)", []).unwrap();
        assert_eq!(find("磁盘"), [0; 0]);
    }

    #[test]
    fn excerpts_show_where_it_is_said() {
        assert_eq!(excerpt("短\n句 Deploy", "deploy"), "短 句 Deploy");
        let long = format!("{}磁盘满了{}", "前".repeat(50), "后".repeat(500));
        let shown = excerpt(&long, "没有 磁盘");
        assert!(shown.starts_with("…前") && shown.contains("磁盘满了") && shown.chars().count() == 121, "{shown}");
    }
}
