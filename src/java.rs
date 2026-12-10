//! 轻量 Java 结构解析：只解析 Mapper、实体需要的包名、类型、方法和字段。
use crate::text::{find_matching, mask_java, parse_ident, qualified_ident, skip_ws};

#[derive(Clone, Debug, Default)]
pub struct Annotation {
    pub name: String,
    pub args: String,
    pub start: usize,
    pub end: usize,
}

impl Annotation {
    pub fn value(&self) -> Option<&str> {
        let args = self.args.trim();
        if args.is_empty() {
            return None;
        }
        let first = args.split(',').next()?.trim();
        if first.contains('=') {
            let (_, value) = first.split_once('=')?;
            return Some(trim_literal(value.trim()));
        }
        Some(trim_literal(first))
    }
}

fn trim_literal(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

#[derive(Clone, Debug, Default)]
pub struct Param {
    pub name: String,
    pub ty: String,
    pub annotations: Vec<Annotation>,
    pub start: usize,
    /// 保留参数区间，供后续按参数定位的编辑使用。
    #[allow(dead_code)]
    pub end: usize,
    pub name_start: usize,
    pub name_end: usize,
}

impl Param {
    pub fn annotation(&self, name: &str) -> Option<&Annotation> {
        self.annotations.iter().find(|a| a.name == name)
    }

    pub fn has_annotation(&self, name: &str) -> bool {
        self.annotations.iter().any(|a| a.name == name)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Method {
    pub name: String,
    pub return_type: String,
    pub params: Vec<Param>,
    pub annotations: Vec<Annotation>,
    pub start: usize,
    pub end: usize,
    pub name_start: usize,
    pub name_end: usize,
    pub has_body: bool,
}

impl Method {
    pub fn annotation(&self, name: &str) -> Option<&Annotation> {
        self.annotations.iter().find(|a| a.name == name)
    }

    pub fn is_abstract(&self) -> bool {
        !self.has_body
    }

    pub fn sql_annotation(&self) -> Option<(&'static str, &Annotation)> {
        for (tag, name) in [
            ("select", "Select"),
            ("insert", "Insert"),
            ("update", "Update"),
            ("delete", "Delete"),
        ] {
            if let Some(a) = self.annotation(name) {
                return Some((tag, a));
            }
        }
        None
    }
}

#[derive(Clone, Debug, Default)]
pub struct Field {
    pub name: String,
    pub ty: String,
    /// 字段注解（如 @TableId），生成 CRUD 与表结构映射时要用。
    #[allow(dead_code)]
    pub annotations: Vec<Annotation>,
    #[allow(dead_code)]
    pub start: usize,
    #[allow(dead_code)]
    pub end: usize,
    pub name_start: usize,
    pub name_end: usize,
}

impl Field {
    /// 取字段上的指定注解。
    pub fn annotation(&self, name: &str) -> Option<&Annotation> {
        self.annotations.iter().find(|a| a.name == name)
    }
}

#[derive(Clone, Debug, Default)]
pub struct JavaType {
    /// 包名，用于按全限定名校验同名类。
    #[allow(dead_code)]
    pub package: String,
    pub name: String,
    /// class / interface / enum / record。
    #[allow(dead_code)]
    pub kind: String,
    pub fqn: String,
    pub name_start: usize,
    pub name_end: usize,
    pub annotations: Vec<Annotation>,
    pub supertypes: Vec<String>,
    pub base_mapper_entity: Option<String>,
    pub methods: Vec<Method>,
    pub fields: Vec<Field>,
    /// 类型体起始位置，插入生成代码时使用。
    #[allow(dead_code)]
    pub body_start: usize,
    pub body_end: usize,
}

impl JavaType {
    pub fn is_mapper(&self) -> bool {
        self.annotations.iter().any(|a| a.name == "Mapper")
            || self.base_mapper_entity.is_some()
            || self.supertypes.iter().any(|s| s.ends_with("BaseMapper"))
    }

    pub fn table_name(&self) -> Option<String> {
        self.annotations
            .iter()
            .find(|a| a.name == "TableName")
            .and_then(|a| a.value())
            .map(str::to_owned)
    }
}

pub fn parse_java(text: &str) -> Option<JavaType> {
    let masked = mask_java(text);
    let package = parse_package(&masked).unwrap_or_default();
    let (kind, keyword_at) = find_type_keyword(&masked)?;
    let after = skip_ws(&masked, keyword_at + kind.len());
    let (name, name_end) = parse_ident(&masked, after);
    if name.is_empty() {
        return None;
    }
    let body_open = find_body_open(&masked, name_end)?;
    let body_end = find_matching(&masked, body_open, '{', '}')?;
    let header_start = member_start(&masked, keyword_at);
    let annotations = parse_annotations(text, &masked, header_start, body_open);
    let supertypes = parse_supertypes(
        &masked[body_open.min(masked.len())..body_open.min(masked.len())],
        &masked[header_start..body_open],
    );
    let base_mapper_entity = find_generic(&masked[header_start..body_open], "BaseMapper");
    let (methods, fields) = parse_members(text, &masked, body_open, body_end);
    let fqn = if package.is_empty() {
        name.clone()
    } else {
        format!("{package}.{name}")
    };
    Some(JavaType {
        package,
        name,
        kind: kind.to_owned(),
        fqn,
        name_start: after,
        name_end,
        annotations,
        supertypes,
        base_mapper_entity,
        methods,
        fields,
        body_start: body_open,
        body_end,
    })
}

fn parse_package(masked: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = masked[from..].find("package") {
        let at = from + i;
        if at > 0
            && masked[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '.')
        {
            from = at + 7;
            continue;
        }
        let start = skip_ws(masked, at + 7);
        let end = masked[start..].find(';').map(|i| start + i)?;
        return Some(masked[start..end].trim().to_owned());
    }
    None
}

fn find_type_keyword(masked: &str) -> Option<(&'static str, usize)> {
    let mut depth = 0i32;
    let mut from = 0;
    while from < masked.len() {
        let rest = &masked[from..];
        let next = ["class", "interface", "enum", "record"]
            .iter()
            .filter_map(|kw| rest.find(kw).map(|i| (from + i, *kw)))
            .min_by_key(|(i, _)| *i);
        let Some((at, kw)) = next else { break };
        depth += masked[from..at].chars().filter(|c| *c == '{').count() as i32;
        depth -= masked[from..at].chars().filter(|c| *c == '}').count() as i32;
        let before = masked[..at].chars().next_back();
        let after = masked[at + kw.len()..].chars().next();
        let is_word =
            |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$');
        if depth <= 0
            && !before.is_some_and(|c| c == '.')
            && !is_word(before)
            && after.is_some_and(|c| c.is_whitespace())
            && !masked[..at].trim_end().ends_with("new")
        {
            return Some((kw, at));
        }
        from = at + kw.len();
    }
    None
}

fn find_body_open(masked: &str, mut i: usize) -> Option<usize> {
    let mut angle = 0i32;
    while i < masked.len() {
        let ch = masked[i..].chars().next()?;
        match ch {
            '<' => angle += 1,
            '>' => angle -= 1,
            '{' if angle <= 0 => return Some(i),
            ';' if angle <= 0 => return None,
            _ => {}
        }
        i += ch.len_utf8();
    }
    None
}

fn parse_supertypes(_body: &str, header: &str) -> Vec<String> {
    let mut out = Vec::new();
    for keyword in ["extends", "implements"] {
        if let Some(at) = header.find(keyword) {
            let rest = &header[at + keyword.len()..];
            let end = rest.find('{').unwrap_or(rest.len());
            for part in split_top_level(&rest[..end], ',') {
                let name = part.trim().split('<').next().unwrap_or("").trim();
                if !name.is_empty() {
                    out.push(name.rsplit('.').next().unwrap_or(name).to_owned());
                }
            }
        }
    }
    out
}

fn find_generic(header: &str, base: &str) -> Option<String> {
    let at = header.find(base)?;
    let rest = header[at + base.len()..].trim_start();
    let rest = rest.strip_prefix('<')?;
    let end = rest.find('>')?;
    let generic = rest[..end].trim();
    Some(generic.rsplit('.').next().unwrap_or(generic).to_owned())
}

fn member_start(masked: &str, at: usize) -> usize {
    let mut i = at;
    while i > 0 {
        let ch = masked[..i].chars().next_back().unwrap_or(' ');
        if ch == ';' || ch == '}' || ch == '{' {
            break;
        }
        i -= ch.len_utf8();
    }
    skip_ws(masked, i + 1)
}

fn parse_members(
    text: &str,
    masked: &str,
    body_open: usize,
    body_end: usize,
) -> (Vec<Method>, Vec<Field>) {
    let mut methods = Vec::new();
    let mut fields = Vec::new();
    let mut i = body_open + 1;
    while i < body_end {
        i = skip_ws(masked, i);
        while i < body_end && masked[i..].starts_with(';') {
            i = skip_ws(masked, i + 1);
        }
        if i >= body_end {
            break;
        }
        let start = i;
        let mut depth = 0i32;
        let mut header_end = body_end;
        let mut body_at = None;
        let mut j = i;
        while j < body_end {
            let ch = masked[j..].chars().next().unwrap_or(' ');
            match ch {
                '{' => {
                    if depth == 0 {
                        body_at = Some(j);
                        header_end = j;
                        break;
                    }
                    depth += 1;
                }
                '}' => depth -= 1,
                ';' if depth == 0 => {
                    header_end = j;
                    break;
                }
                _ => {}
            }
            j += ch.len_utf8();
        }
        if header_end >= body_end {
            break;
        }
        let mut member_end = header_end + 1;
        if let Some(body_at) = body_at
            && let Some(close) = find_matching(masked, body_at, '{', '}')
        {
            member_end = close + 1;
        }
        let header_mask = &masked[start..header_end];
        let annotations = parse_annotations(text, masked, start, header_end);
        let mut cleaned = header_mask.to_owned();
        for a in &annotations {
            let from = a.start.saturating_sub(start);
            let to = a.end.saturating_sub(start).min(cleaned.len());
            if from < to {
                cleaned.replace_range(from..to, &" ".repeat(to - from));
            }
        }
        let paren = find_top_level(&cleaned, '(');
        // 顶层 `=` 表示字段带初始值，字段初始化器里的 Lambda（`r -> {`）不能当成方法声明。
        let assign = find_top_level(&cleaned, '=');
        let is_field = match (assign, paren) {
            (Some(assign), Some(paren)) => assign < paren,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => true,
        };
        if !is_field && let Some(paren) = paren {
            let name_end = header_mask[..paren].trim_end().len();
            let name_start = header_mask[..name_end]
                .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                .map_or(0, |i| i + 1);
            let name = &header_mask[name_start..name_end];
            if !name.is_empty()
                && !matches!(name, "if" | "for" | "while" | "switch" | "catch" | "new")
            {
                // 括号不配对时按无参数处理，避免用 paren 兜底产生倒置区间。
                let params = match find_matching(header_mask, paren, '(', ')') {
                    Some(close) => parse_params(text, masked, start + paren + 1, start + close),
                    None => Vec::new(),
                };
                let before = header_mask[..name_start].trim_end();
                let return_type = clean_type(before);
                methods.push(Method {
                    name: name.to_owned(),
                    return_type,
                    params,
                    annotations,
                    start,
                    end: member_end,
                    name_start: start + name_start,
                    name_end: start + name_end,
                    has_body: body_at.is_some(),
                });
            }
        } else if is_field
            && let Some(field) = parse_field(text, masked, start, header_end, annotations)
        {
            fields.push(field);
        }
        i = member_end;
    }
    (methods, fields)
}

fn find_top_level(masked: &str, needle: char) -> Option<usize> {
    let mut depth = 0i32;
    for (i, ch) in masked.char_indices() {
        match ch {
            '<' => depth += 1,
            // Lambda 的 `->` 不是泛型闭合。
            '>' if !masked[i..].starts_with("->") => depth -= 1,
            c if c == needle && depth <= 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn clean_type(before: &str) -> String {
    let mut out = before.trim();
    for modifier in [
        "public",
        "protected",
        "private",
        "static",
        "final",
        "abstract",
        "default",
        "synchronized",
        "native",
        "strictfp",
    ] {
        if let Some(rest) = out.strip_prefix(modifier)
            && rest.starts_with(char::is_whitespace)
        {
            out = rest.trim_start();
        }
    }
    out.trim().to_owned()
}

fn parse_field(
    text: &str,
    masked: &str,
    start: usize,
    end: usize,
    annotations: Vec<Annotation>,
) -> Option<Field> {
    let header = &text[start..end];
    let header_mask = &masked[start..end];
    let mut cleaned = header_mask.to_owned();
    for a in &annotations {
        let from = a.start.saturating_sub(start);
        let to = a.end.saturating_sub(start).min(cleaned.len());
        if from < to {
            cleaned.replace_range(from..to, &" ".repeat(to - from));
        }
    }
    let eq = cleaned.find('=').unwrap_or(cleaned.len());
    let left = cleaned[..eq].trim_end();
    if left.is_empty() {
        return None;
    }
    let name_end = left.len();
    let name_start = left
        .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .map_or(0, |i| i + 1);
    let name = &header_mask[name_start..name_end];
    if name.is_empty() || name == "return" {
        return None;
    }
    let ty = clean_type(&header_mask[..name_start]);
    if ty.is_empty() {
        return None;
    }
    let _ = header;
    Some(Field {
        name: name.to_owned(),
        ty,
        annotations,
        start,
        end,
        name_start: start + name_start,
        name_end: start + name_end,
    })
}

fn parse_params(text: &str, masked: &str, start: usize, end: usize) -> Vec<Param> {
    let mut out = Vec::new();
    if start >= end {
        return out;
    }
    for part in split_spans(masked, start, end, ',') {
        if part.0 >= part.1 {
            continue;
        }
        let annotations = parse_annotations(text, masked, part.0, part.1);
        let mut cleaned = masked[part.0..part.1].to_owned();
        for a in &annotations {
            let from = a.start.saturating_sub(part.0);
            let to = a.end.saturating_sub(part.0).min(cleaned.len());
            if from < to {
                cleaned.replace_range(from..to, &" ".repeat(to - from));
            }
        }
        let cleaned = cleaned.trim_end();
        if cleaned.trim().is_empty() {
            continue;
        }
        let name_end = cleaned.len();
        let name_start = cleaned
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
            .map_or(0, |i| i + 1);
        let name = &masked[part.0 + name_start..part.0 + name_end];
        if name.is_empty() {
            continue;
        }
        let mut ty = clean_type(&masked[part.0..part.0 + name_start]);
        ty = ty.trim_end_matches("...").trim().to_owned();
        out.push(Param {
            name: name.to_owned(),
            ty,
            annotations,
            start: part.0,
            end: part.1,
            name_start: part.0 + name_start,
            name_end: part.0 + name_end,
        });
    }
    out
}

fn split_spans(text: &str, start: usize, end: usize, sep: char) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut part = start;
    let mut i = start;
    while i < end {
        let ch = text[i..].chars().next().unwrap_or(' ');
        match ch {
            '(' | '<' | '[' => depth += 1,
            // Lambda 的 `->` 不是泛型闭合，否则深度会提前归零。
            '>' if !text[i..].starts_with("->") => depth -= 1,
            ')' | ']' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push((part, i));
                part = i + c.len_utf8();
            }
            _ => {}
        }
        i += ch.len_utf8();
    }
    out.push((part, end));
    out
}

pub fn split_top_level(text: &str, sep: char) -> Vec<&str> {
    split_spans(text, 0, text.len(), sep)
        .into_iter()
        .map(|(a, b)| &text[a..b])
        .collect()
}

fn parse_annotations(text: &str, masked: &str, start: usize, end: usize) -> Vec<Annotation> {
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        let Some(at) = masked[i..end].find('@') else {
            break;
        };
        let at = i + at;
        if masked[..at].trim_end().ends_with("//") {
            break;
        }
        let (name, mut after) = qualified_ident(masked, skip_ws(masked, at + 1));
        if name.is_empty() || name == "interface" {
            i = at + 1;
            continue;
        }
        let mut ann_end = after;
        let ws = skip_ws(masked, after);
        if ws < end
            && masked[ws..].starts_with('(')
            && let Some(close) = find_matching(masked, ws, '(', ')')
        {
            ann_end = (close + 1).min(end);
            after = ws + 1;
        }
        out.push(Annotation {
            name,
            // 保留括号内的原文，不能把闭括号纳入注解值。
            args: text[after.min(end)..ann_end.saturating_sub(usize::from(ann_end > after))]
                .to_owned(),
            start: at,
            end: ann_end,
        });
        i = ann_end.max(at + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"
package com.example.mapper;

import com.baomidou.mybatisplus.core.mapper.BaseMapper;
import org.apache.ibatis.annotations.*;

@Mapper
public interface UserMapper extends BaseMapper<User> {
    @Select("select * from user where id = #{id}")
    User selectById(@Param("id") Long id);

    List<User> findByUsernameAndStatus(String username, Integer status);
}
"#;

    #[test]
    fn parses_mapper_methods_and_annotations() {
        let ty = parse_java(SRC).unwrap();
        assert_eq!(ty.fqn, "com.example.mapper.UserMapper");
        assert!(ty.is_mapper());
        assert_eq!(ty.base_mapper_entity.as_deref(), Some("User"));
        assert_eq!(ty.methods.len(), 2);
        let m = &ty.methods[1];
        assert_eq!(m.name, "findByUsernameAndStatus");
        assert_eq!(m.params.len(), 2);
        assert_eq!(m.params[0].name, "username");
    }

    #[test]
    fn parses_entity_fields() {
        let src = r#"
package com.example.entity;
import com.baomidou.mybatisplus.annotation.*;
@TableName("sys_user")
public class User {
    @TableId
    private Long id;
    @TableField("user_name")
    private String username;
}
"#;
        let ty = parse_java(src).unwrap();
        assert_eq!(ty.table_name().as_deref(), Some("sys_user"));
        assert_eq!(ty.fields.len(), 2);
        assert_eq!(ty.fields[1].name, "username");
    }

    #[test]
    fn treats_lambda_field_initializer_as_field() {
        // Lambda 的 `-> {` 曾被当成方法声明，导致参数区间倒置并 panic。
        let src = r#"
package com.example;

public class ExecManage {
    private final ExecutorService reader = Executors.newFixedThreadPool(4, r -> {
        Thread thread = new Thread(r, "reader");
        thread.setDaemon(true);
        return thread;
    });

    private String name;
}
"#;
        let ty = parse_java(src).unwrap();
        assert_eq!(ty.methods.len(), 0);
        assert_eq!(ty.fields.len(), 2);
        assert_eq!(ty.fields[0].name, "reader");
        assert_eq!(ty.fields[1].name, "name");
    }

    #[test]
    fn keeps_methods_with_generic_params() {
        let src = r#"
package com.example;

public class Holder {
    public java.util.Map<String, java.util.List<Integer>> group(
            java.util.Map<String, Integer> input, String key) {
        return null;
    }
}
"#;
        let ty = parse_java(src).unwrap();
        assert_eq!(ty.methods.len(), 1);
        assert_eq!(ty.methods[0].name, "group");
        assert_eq!(ty.methods[0].params.len(), 2);
        assert_eq!(ty.methods[0].params[1].name, "key");
    }
}
