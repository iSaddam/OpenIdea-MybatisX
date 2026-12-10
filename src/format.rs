//! MyBatis SQL 格式化：保留 `#{}`/`${}`，只调整关键字大小写与缩进。

pub fn format_sql(sql: &str) -> String {
    // 占位符里的名字可能是 SQL 关键字（`#{order}`），先遮蔽再格式化，最后还原。
    let masked = mask_placeholders(sql);
    let mut out = String::new();
    let mut indent = 0usize;
    for raw in masked.text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            if !out.ends_with("\n\n") && !out.is_empty() {
                out.push('\n');
            }
            continue;
        }
        let upper = line.to_ascii_uppercase();
        let mut current_indent = indent;
        if upper.starts_with(")") || upper.starts_with("END") {
            current_indent = indent.saturating_sub(1);
        }
        let line = uppercase_keywords(line);
        out.push_str(&"    ".repeat(current_indent));
        out.push_str(&line);
        out.push('\n');
        if upper.starts_with("(") || upper.ends_with('(') {
            indent += 1;
        }
        if upper.ends_with(')') {
            indent = indent.saturating_sub(1);
        }
        if upper.starts_with("END") {
            indent = indent.saturating_sub(1);
        }
        if matches!(
            upper.split_whitespace().next().unwrap_or(""),
            "SELECT" | "FROM" | "WHERE" | "GROUP" | "ORDER" | "HAVING" | "UNION"
        ) {
            indent = 1;
        }
    }
    restore_placeholders(out.trim_end().to_owned(), &masked.slots)
}

/// 格式化过程中的占位符遮蔽表。
struct Masked {
    text: String,
    slots: Vec<String>,
}

/// 把 `#{a}`/`${a}` 换成不可被关键字规则命中的占位符。
fn mask_placeholders(sql: &str) -> Masked {
    let mut slots = Vec::new();
    let mut text = String::with_capacity(sql.len());
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = sql[i..].chars().next().unwrap_or(' ');
        if (ch == '#' || ch == '$')
            && sql[i..].starts_with(&format!("{ch}{{"))
            && let Some(close) = sql[i..].find('}')
        {
            slots.push(sql[i..i + close + 1].to_owned());
            text.push_str(&format!("\u{1}{}\u{1}", slots.len() - 1));
            i += close + 1;
            continue;
        }
        text.push(ch);
        i += ch.len_utf8();
    }
    Masked { text, slots }
}

/// 把遮蔽的占位符还原回原始写法。
fn restore_placeholders(text: String, slots: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = rest.find('\u{1}') {
        out.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let Some(end) = rest.find('\u{1}') else { break };
        let index = rest[..end].parse::<usize>().unwrap_or(0);
        if let Some(slot) = slots.get(index) {
            out.push_str(slot);
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn uppercase_keywords(line: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "select", "from", "where", "and", "or", "insert", "into", "values", "update", "set",
        "delete", "join", "left", "right", "inner", "outer", "on", "group", "by", "order",
        "having", "limit", "offset", "as", "distinct", "count", "sum", "avg", "max", "min", "case",
        "when", "then", "else", "end", "is", "not", "null", "in", "like", "between", "exists",
        "union", "all",
    ];
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    for ch in line.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            flush_word(&mut out, &mut word, KEYWORDS);
            out.push(ch);
        }
    }
    flush_word(&mut out, &mut word, KEYWORDS);
    out
}

fn flush_word(out: &mut String, word: &mut String, keywords: &[&str]) {
    if word.is_empty() {
        return;
    }
    if keywords.contains(&word.to_ascii_lowercase().as_str()) {
        out.push_str(&word.to_ascii_uppercase());
    } else {
        out.push_str(word);
    }
    word.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_parameters_and_formats_keywords() {
        let out = format_sql("select * from t where id=#{id} and name=${name}");
        assert!(out.starts_with("SELECT"));
        assert!(out.contains("#{id}"));
        assert!(out.contains("${name}"));
        assert!(out.contains("WHERE"));
    }
}
