//! 方法名转 SQL 条件：覆盖 MyBatis-Plus 与 Spring Data JPA 常见前缀。
use crate::text::{camel_to_snake, capitalize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    NotEq,
    Gt,
    Gte,
    Lt,
    Lte,
    Like,
    NotLike,
    StartsWith,
    EndsWith,
    Contains,
    In,
    NotIn,
    IsNull,
    IsNotNull,
    Between,
    True,
    False,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    pub column: String,
    pub property: String,
    pub op: Op,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    Asc(String),
    Desc(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedName {
    /// select / update / delete / count / exists / insert
    pub action: String,
    pub conditions: Vec<Condition>,
    pub order: Vec<Order>,
    pub distinct: bool,
    pub limit: Option<u32>,
    pub top: Option<u32>,
    pub leftover: Vec<String>,
}

pub fn parse_method_name(name: &str) -> Option<ParsedName> {
    let mut rest = name;
    let mut action = String::new();
    for (prefix, act) in [
        ("select", "select"),
        ("find", "select"),
        ("query", "select"),
        ("get", "select"),
        ("read", "select"),
        ("count", "count"),
        ("exists", "exists"),
        ("update", "update"),
        ("delete", "delete"),
        ("remove", "delete"),
        ("insert", "insert"),
        ("save", "insert"),
    ] {
        if let Some(rest_name) = strip_prefix_word(rest, prefix) {
            action = act.to_owned();
            rest = rest_name;
            break;
        }
    }
    if action.is_empty() {
        return None;
    }
    let mut parsed = ParsedName {
        action,
        ..ParsedName::default()
    };
    if let Some(rest_name) = strip_prefix_word(rest, "distinct") {
        parsed.distinct = true;
        rest = rest_name;
    }
    if let Some((n, rest_name)) = strip_number(rest, "Top") {
        parsed.top = Some(n);
        rest = rest_name;
    }
    if let Some((n, rest_name)) = strip_number(rest, "Limit") {
        parsed.limit = Some(n);
        rest = rest_name;
    }
    let tokens = split_camel(rest);
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].as_str();
        if token == "OrderBy" {
            i += 1;
            // 排序属性可能由多个驼峰片段组成（CreateTime），先收集属性再判定方向。
            let mut property = String::new();
            let mut direction = "Asc";
            while i < tokens.len() {
                let part = tokens[i].as_str();
                if matches!(part, "Asc" | "Desc") {
                    direction = part;
                    break;
                }
                property.push_str(part);
                i += 1;
            }
            if !property.is_empty() {
                let column = camel_to_snake(&lower_first(&property));
                parsed.order.push(if direction == "Desc" {
                    Order::Desc(column)
                } else {
                    Order::Asc(column)
                });
            }
            break;
        }
        if token == "By" || token == "And" || token == "Or" {
            i += 1;
            continue;
        }
        let Some((property, op, used)) = read_condition(&tokens[i..]) else {
            parsed.leftover.extend_from_slice(&tokens[i..]);
            break;
        };
        parsed.conditions.push(Condition {
            column: camel_to_snake(&lower_first(&property)),
            property: lower_first(&property),
            op,
        });
        i += used;
    }
    Some(parsed)
}

fn strip_prefix_word<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(prefix)?;
    if rest.is_empty() || rest.chars().next().is_some_and(|c| c.is_uppercase()) {
        Some(rest)
    } else {
        None
    }
}

fn strip_number<'a>(text: &'a str, prefix: &str) -> Option<(u32, &'a str)> {
    let rest = text.strip_prefix(prefix)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    Some((digits.parse().ok()?, &rest[digits.len()..]))
}

fn split_camel(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = name.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_uppercase() && !current.is_empty() {
            let next_lower = chars.peek().is_some_and(|c| c.is_lowercase());
            let prev_lower = current
                .chars()
                .last()
                .is_some_and(|c| c.is_lowercase() || c.is_ascii_digit());
            if prev_lower || next_lower {
                out.push(current.clone());
                current.clear();
            }
        }
        current.push(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    merge_keywords(out)
}

/// 驼峰切分会把 `OrderBy`、`GreaterThan` 这类关键字拆成多个片段，
/// 这里按关键字表把它们合并回一个词，否则条件与排序都无法识别。
fn merge_keywords(tokens: Vec<String>) -> Vec<String> {
    const KEYWORDS: [&str; 22] = [
        "GreaterThanEqual",
        "LessThanEqual",
        "GreaterThan",
        "LessThan",
        "StartingWith",
        "EndingWith",
        "IsNotNull",
        "NotNull",
        "NotLike",
        "NotIn",
        "IsNull",
        "Containing",
        "Between",
        "OrderBy",
        "Order",
        "Like",
        "True",
        "False",
        "Null",
        "Not",
        "And",
        "Or",
    ];
    let mut merged: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let mut matched = None;
        for len in (2..=3).rev() {
            if i + len > tokens.len() {
                continue;
            }
            let candidate = tokens[i..i + len].concat();
            if KEYWORDS.contains(&candidate.as_str()) {
                matched = Some((len, candidate));
                break;
            }
        }
        match matched {
            Some((len, candidate)) => {
                merged.push(candidate);
                i += len;
            }
            None => {
                merged.push(tokens[i].clone());
                i += 1;
            }
        }
    }
    merged
}

fn read_condition(tokens: &[String]) -> Option<(String, Op, usize)> {
    let mut property = String::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].as_str();
        if matches!(
            token,
            "IsNull"
                | "IsNotNull"
                | "NotNull"
                | "Null"
                | "In"
                | "NotIn"
                | "Like"
                | "NotLike"
                | "Between"
                | "True"
                | "False"
                | "GreaterThan"
                | "GreaterThanEqual"
                | "LessThan"
                | "LessThanEqual"
                | "Gt"
                | "Ge"
                | "Lt"
                | "Le"
                | "StartingWith"
                | "EndingWith"
                | "Containing"
                | "Not"
                | "And"
                | "Or"
                | "OrderBy"
                | "Order"
        ) {
            break;
        }
        property.push_str(token);
        i += 1;
    }
    if property.is_empty() {
        return None;
    }
    let property = capitalize(&property);
    let mut op = Op::Eq;
    let mut used = i;
    if i < tokens.len() {
        let token = tokens[i].as_str();
        let (next_op, extra) = match token {
            "IsNull" | "Null" => (Op::IsNull, 1),
            "IsNotNull" | "NotNull" => (Op::IsNotNull, 1),
            "In" => (Op::In, 1),
            "NotIn" => (Op::NotIn, 1),
            "Like" => (Op::Like, 1),
            "NotLike" => (Op::NotLike, 1),
            "Between" => (Op::Between, 1),
            "True" => (Op::True, 1),
            "False" => (Op::False, 1),
            "GreaterThan" => (Op::Gt, 1),
            "GreaterThanEqual" => (Op::Gte, 1),
            "LessThan" => (Op::Lt, 1),
            "LessThanEqual" | "Le" => (Op::Lte, 1),
            "StartingWith" => (Op::StartsWith, 1),
            "EndingWith" => (Op::EndsWith, 1),
            "Containing" => (Op::Contains, 1),
            "Not" => {
                if tokens.get(i + 1).map(String::as_str) == Some("In") {
                    (Op::NotIn, 2)
                } else if tokens.get(i + 1).map(String::as_str) == Some("Like") {
                    (Op::NotLike, 2)
                } else if tokens.get(i + 1).map(String::as_str) == Some("Null") {
                    (Op::IsNotNull, 2)
                } else {
                    (Op::NotEq, 1)
                }
            }
            "Gt" => (Op::Gt, 1),
            "Ge" => (Op::Gte, 1),
            "Lt" => (Op::Lt, 1),
            _ => (Op::Eq, 0),
        };
        op = next_op;
        used += extra;
    }
    Some((property, op, used))
}

fn lower_first(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// 生成 SQL 条件片段。
pub fn condition_sql(cond: &Condition, param: &str) -> String {
    let col = &cond.column;
    match cond.op {
        Op::Eq => format!("{col} = #{{{param}}}"),
        Op::NotEq => format!("{col} <> #{{{param}}}"),
        Op::Gt => format!("{col} > #{{{param}}}"),
        Op::Gte => format!("{col} >= #{{{param}}}"),
        Op::Lt => format!("{col} < #{{{param}}}"),
        Op::Lte => format!("{col} <= #{{{param}}}"),
        Op::Like => format!("{col} LIKE CONCAT('%', #{{{param}}}, '%')"),
        Op::NotLike => format!("{col} NOT LIKE CONCAT('%', #{{{param}}}, '%')"),
        Op::StartsWith => format!("{col} LIKE CONCAT(#{{{param}}}, '%')"),
        Op::EndsWith => format!("{col} LIKE CONCAT('%', #{{{param}}})"),
        Op::Contains => format!("{col} LIKE CONCAT('%', #{{{param}}}, '%')"),
        Op::In => format!(
            "{col} IN <foreach collection=\"{param}\" item=\"item\" open=\"(\" separator=\",\" close=\")\">#{{item}}</foreach>"
        ),
        Op::NotIn => format!(
            "{col} NOT IN <foreach collection=\"{param}\" item=\"item\" open=\"(\" separator=\",\" close=\")\">#{{item}}</foreach>"
        ),
        Op::IsNull => format!("{col} IS NULL"),
        Op::IsNotNull => format!("{col} IS NOT NULL"),
        Op::Between => format!("{col} BETWEEN #{{{param}Start}} AND #{{{param}End}}"),
        Op::True => format!("{col} = 1"),
        Op::False => format!("{col} = 0"),
    }
}

pub fn where_clause(parsed: &ParsedName) -> String {
    if parsed.conditions.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = parsed
        .conditions
        .iter()
        .map(|c| condition_sql(c, &c.property))
        .collect();
    format!("\n        WHERE {}", parts.join("\n          AND "))
}

pub fn order_clause(parsed: &ParsedName) -> String {
    if parsed.order.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = parsed
        .order
        .iter()
        .map(|o| match o {
            Order::Asc(c) => format!("{c} ASC"),
            Order::Desc(c) => format!("{c} DESC"),
        })
        .collect();
    format!("\n        ORDER BY {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mybatis_plus_names() {
        let p = parse_method_name("selectByUsernameAndStatusOrderByCreateTimeDesc").unwrap();
        assert_eq!(p.action, "select");
        assert_eq!(p.conditions.len(), 2);
        assert_eq!(p.conditions[0].column, "username");
        assert_eq!(p.conditions[1].column, "status");
        assert_eq!(p.order, vec![Order::Desc("create_time".into())]);
    }

    #[test]
    fn parses_jpa_names() {
        let p = parse_method_name("findTop10ByAgeGreaterThanAndNameLikeOrderByAgeAsc").unwrap();
        assert_eq!(p.top, Some(10));
        assert_eq!(p.conditions[0].op, Op::Gt);
        assert_eq!(p.conditions[1].op, Op::Like);
    }

    #[test]
    fn parses_exists_and_count() {
        assert_eq!(parse_method_name("existsByEmail").unwrap().action, "exists");
        assert_eq!(parse_method_name("countByStatus").unwrap().action, "count");
    }
}
