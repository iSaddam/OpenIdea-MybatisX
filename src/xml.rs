//! Mapper XML 解析：namespace、增删改查语句、动态标签和参数占位符。
use crate::text::{camel_to_snake, snake_to_camel};

#[derive(Clone, Debug, Default)]
pub struct XmlAttribute {
    pub name: String,
    pub value: String,
    pub value_start: usize,
    pub value_end: usize,
}

#[derive(Clone, Debug, Default)]
pub struct XmlNode {
    pub tag: String,
    pub attrs: Vec<XmlAttribute>,
    pub start: usize,
    pub end: usize,
    /// 标签名起始位置，保留给后续按标签名定位的跳转使用。
    #[allow(dead_code)]
    pub name_start: usize,
    pub name_end: usize,
    /// 自闭合标签（`<select id="x"/>`）没有子节点。
    #[allow(dead_code)]
    pub self_closing: bool,
    pub children: Vec<XmlNode>,
}

impl XmlNode {
    pub fn attr(&self, name: &str) -> Option<&XmlAttribute> {
        self.attrs.iter().find(|a| a.name == name)
    }

    pub fn attr_value(&self, name: &str) -> Option<&str> {
        self.attr(name).map(|a| a.value.as_str())
    }
}

#[derive(Clone, Debug, Default)]
pub struct MapperXml {
    pub namespace: Option<String>,
    pub namespace_start: usize,
    pub namespace_end: usize,
    pub statements: Vec<XmlNode>,
}

impl MapperXml {
    pub fn statement(&self, id: &str) -> Option<&XmlNode> {
        self.statements
            .iter()
            .find(|s| s.attr_value("id") == Some(id))
    }
}

#[derive(Clone, Debug)]
pub struct ParamRef {
    /// `#` 或 `$`，区分预编译占位符与字符串替换。
    #[allow(dead_code)]
    pub kind: char,
    /// 去掉 `#{}`/`${}` 和 `,jdbcType=...` 后的表达式
    pub expr: String,
    pub start: usize,
    pub end: usize,
    pub expr_start: usize,
    pub expr_end: usize,
}

/// 只解析光标所在的开始标签，避免为一次跳转递归解析整份 Mapper XML。
pub fn class_name_at(text: &str, byte: usize) -> Option<&str> {
    if byte >= text.len() || !text.is_char_boundary(byte) {
        return None;
    }
    let open = text[..byte].rfind('<')?;
    if text[open..byte].contains('>') {
        return None;
    }
    if text[open..].starts_with("<!--") || text[open..].starts_with("</") {
        return None;
    }
    let fragment = &text[open + 1..];
    let tag_end = fragment.find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')?;
    let tag = &fragment[..tag_end];
    let allowed = match tag {
        "resultMap" | "parameterMap" | "collection" | "association" => {
            &["type", "ofType", "javaType", "typeHandler"][..]
        }
        "select" | "insert" | "update" | "delete" => &["resultType", "parameterType"][..],
        "result" | "id" => &["javaType", "typeHandler"][..],
        "selectKey" | "cache" => &["class"][..],
        _ => return None,
    };
    let mut cursor = open + 1 + tag_end;
    while cursor < text.len() {
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        if text[cursor..].starts_with('>') || text[cursor..].starts_with('/') {
            break;
        }
        let name_start = cursor;
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_alphanumeric() || *ch == '-' || *ch == ':')
            .map(char::len_utf8)
            .sum::<usize>();
        if cursor == name_start {
            return None;
        }
        let name = &text[name_start..cursor];
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        if !text[cursor..].starts_with('=') {
            continue;
        }
        cursor += 1;
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        let quote = text[cursor..].chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let start = cursor + 1;
        let end = start + text[start..].find(quote)?;
        cursor = end + 1;
        if !allowed.contains(&name) || byte < start || byte >= end {
            continue;
        }
        let value = &text[start..end];
        let trimmed = value.trim_start();
        let top = trimmed.split('<').next()?.trim_end();
        let top_start = start + value.len() - trimmed.len();
        if byte < top_start || byte >= top_start + top.len() || top.is_empty() {
            return None;
        }
        if !top
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '.')
            || matches!(
                top,
                "map"
                    | "list"
                    | "collection"
                    | "_parameter"
                    | "string"
                    | "int"
                    | "long"
                    | "boolean"
            )
        {
            return None;
        }
        return Some(top);
    }
    None
}

/// 光标所在的 `column="..."` 属性值（用于跳转到实体字段）。
pub fn column_at(text: &str, byte: usize) -> Option<&str> {
    if byte >= text.len() || !text.is_char_boundary(byte) {
        return None;
    }
    let open = text[..byte].rfind('<')?;
    if text[open..byte].contains('>')
        || text[open..].starts_with("<!--")
        || text[open..].starts_with("</")
    {
        return None;
    }
    let fragment = &text[open + 1..];
    let tag_end = fragment.find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')?;
    let tag = &fragment[..tag_end];
    if !matches!(tag, "result" | "id" | "resultMap") {
        return None;
    }
    let mut cursor = open + 1 + tag_end;
    while cursor < text.len() {
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        if text[cursor..].starts_with('>') || text[cursor..].starts_with('/') {
            break;
        }
        let name_start = cursor;
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_alphanumeric() || *ch == '-' || *ch == ':')
            .map(char::len_utf8)
            .sum::<usize>();
        if cursor == name_start {
            return None;
        }
        let name = &text[name_start..cursor];
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        if !text[cursor..].starts_with('=') {
            continue;
        }
        cursor += 1;
        cursor += text[cursor..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        let quote = text[cursor..].chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let start = cursor + 1;
        let end = start + text[start..].find(quote)?;
        cursor = end + 1;
        if name != "column" || byte < start || byte >= end {
            continue;
        }
        return Some(&text[start..end]);
    }
    None
}

pub fn parse_mapper(text: &str) -> Option<MapperXml> {
    let (root, _) = parse_node(text, 0, None)?;
    if root.tag != "mapper" {
        return None;
    }
    let namespace = root.attr("namespace").cloned();
    let namespace_start = namespace.as_ref().map_or(0, |a| a.value_start);
    let namespace_end = namespace.as_ref().map_or(0, |a| a.value_end);
    let statements = root
        .children
        .iter()
        .filter(|n| matches!(n.tag.as_str(), "select" | "insert" | "update" | "delete"))
        .cloned()
        .collect();
    Some(MapperXml {
        namespace: namespace.map(|a| a.value),
        namespace_start,
        namespace_end,
        statements,
    })
}

fn parse_node(text: &str, from: usize, expected: Option<&str>) -> Option<(XmlNode, usize)> {
    let mut i = from;
    while i < text.len() {
        let open = text[i..].find('<')? + i;
        if text[open..].starts_with("<!--") {
            let end = text[open + 4..].find("-->").map(|e| open + 4 + e + 3)?;
            i = end;
            continue;
        }
        if text[open..].starts_with("<?") || text[open..].starts_with("<!") {
            let end = text[open..].find('>').map(|e| open + e + 1)?;
            i = end;
            continue;
        }
        if text[open..].starts_with("</") {
            let end = text[open..].find('>').map(|e| open + e + 1)?;
            return Some((XmlNode::default(), end));
        }
        let mut j = open + 1;
        let name_start = j;
        while j < text.len() {
            let ch = text[j..].chars().next()?;
            if ch.is_whitespace() || ch == '>' || ch == '/' {
                break;
            }
            j += ch.len_utf8();
        }
        let tag = text[name_start..j].to_owned();
        let name_end = j;
        let mut attrs = Vec::new();
        let mut self_closing = false;
        while j < text.len() {
            j = skip_xml_ws(text, j);
            if text[j..].starts_with("/>") {
                self_closing = true;
                j += 2;
                break;
            }
            if text[j..].starts_with('>') {
                j += 1;
                break;
            }
            let attr_start = j;
            while j < text.len() {
                let ch = text[j..].chars().next()?;
                if ch.is_whitespace() || ch == '=' || ch == '>' {
                    break;
                }
                j += ch.len_utf8();
            }
            let attr_name = text[attr_start..j].to_owned();
            j = skip_xml_ws(text, j);
            if !text[j..].starts_with('=') {
                if attr_name.is_empty() {
                    j += 1;
                    continue;
                }
                continue;
            }
            j = skip_xml_ws(text, j + 1);
            let quote = text[j..].chars().next()?;
            if quote != '"' && quote != '\'' {
                continue;
            }
            let value_start = j + 1;
            let value_end = text[value_start..].find(quote).map(|e| value_start + e)?;
            let value = text[value_start..value_end].to_owned();
            j = value_end + 1;
            attrs.push(XmlAttribute {
                name: attr_name,
                value,
                value_start,
                value_end,
            });
        }
        let start = open;
        let mut children = Vec::new();
        let mut end = j;
        if !self_closing {
            loop {
                let (child, next) = parse_node(text, j, Some(&tag))?;
                if child.tag.is_empty() {
                    end = next;
                    break;
                }
                children.push(child);
                j = next;
            }
        }
        let node = XmlNode {
            tag,
            attrs,
            start,
            end,
            name_start,
            name_end,
            self_closing,
            children,
        };
        if expected.is_none() {
            return Some((node, end));
        }
        return Some((node, end));
    }
    None
}

fn skip_xml_ws(text: &str, mut i: usize) -> usize {
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

/// 找出 XML 中的 `#{}` / `${}` 占位符。
pub fn param_refs(text: &str) -> Vec<ParamRef> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let kind = bytes[i] as char;
        if (kind == '#' || kind == '$') && bytes[i + 1] == b'{' {
            let expr_start = i + 2;
            if let Some(close) = text[expr_start..].find('}') {
                let expr_end = expr_start + close;
                let raw = text[expr_start..expr_end].trim();
                let expr = raw.split(',').next().unwrap_or(raw).trim().to_owned();
                out.push(ParamRef {
                    kind,
                    expr,
                    start: i,
                    end: expr_end + 1,
                    expr_start,
                    expr_end,
                });
                i = expr_end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `<if test="...">` 里的属性名。
pub fn test_identifiers(test: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let bytes = test.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = test[i..].chars().next().unwrap_or(' ');
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            let mut end = i;
            while end < test.len() {
                let c = test[end..].chars().next().unwrap_or(' ');
                if c.is_alphanumeric() || c == '_' {
                    end += c.len_utf8();
                } else {
                    break;
                }
            }
            let word = &test[start..end];
            let reserved = matches!(
                word,
                "and"
                    | "or"
                    | "not"
                    | "null"
                    | "true"
                    | "false"
                    | "eq"
                    | "ne"
                    | "gt"
                    | "lt"
                    | "ge"
                    | "le"
            );
            if !reserved {
                out.push((word.to_owned(), start, end));
            }
            i = end;
            continue;
        }
        i += ch.len_utf8();
    }
    out
}

/// 提取 `<foreach collection="list" item="item">` 等局部变量。
pub fn local_vars(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["item", "index", "collection"] {
        if let Some(at) = text.find(&format!("{key}=\"")) {
            let start = at + key.len() + 2;
            if let Some(end) = text[start..].find('"') {
                out.push(text[start..start + end].to_owned());
            }
        }
    }
    out
}

pub fn property_to_column(name: &str) -> String {
    camel_to_snake(name)
}

pub fn column_to_property(name: &str) -> String {
    snake_to_camel(name, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0"?>
<mapper namespace="com.example.UserMapper">
    <select id="selectById" resultType="com.example.User">
        select * from user where id = #{id}
    </select>
    <update id="updateName">
        update user set name = #{name} where id = #{id}
    </update>
</mapper>"#;

    #[test]
    fn parses_statements() {
        let xml = parse_mapper(XML).unwrap();
        assert_eq!(xml.namespace.as_deref(), Some("com.example.UserMapper"));
        assert_eq!(xml.statements.len(), 2);
        assert_eq!(xml.statements[1].attr_value("id"), Some("updateName"));
    }

    #[test]
    fn finds_param_refs() {
        let refs = param_refs("select * from t where a=#{a} and b=${b}");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].expr, "a");
        assert_eq!(refs[1].kind, '$');
    }
}
