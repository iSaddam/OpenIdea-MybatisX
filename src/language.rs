//! 语言特性：MyBatis XML / SQL 格式化与文档符号。
use openidea_plugin::language_features::{
    Document, DocumentSymbol, FormatOptions, LanguageFeatures,
};
use openidea_plugin::{Error, Range, TextEdit, text};

use crate::features;
use crate::format::format_sql;
use crate::xml::parse_mapper;

#[derive(Default)]
pub struct MybatisLanguage;

impl LanguageFeatures for MybatisLanguage {
    fn format(
        &mut self,
        doc: &Document,
        range: Option<Range>,
        _options: FormatOptions,
    ) -> Result<Vec<TextEdit>, Error> {
        match doc.language.as_str() {
            "sql" => {
                let target = range.unwrap_or_else(|| {
                    Range::new(
                        Default::default(),
                        text::position(&doc.text, doc.text.len()),
                    )
                });
                let Some(start) = text::offset(&doc.text, target.start) else {
                    return Ok(Vec::new());
                };
                let Some(end) = text::offset(&doc.text, target.end) else {
                    return Ok(Vec::new());
                };
                let source = &doc.text[start..end];
                let formatted = format_sql(source);
                if formatted == source {
                    return Ok(Vec::new());
                }
                Ok(vec![TextEdit {
                    range: target,
                    text: formatted,
                }])
            }
            "xml" => Ok(format_mapper_xml(doc)),
            _ => Ok(Vec::new()),
        }
    }

    fn document_symbols(&mut self, doc: &Document) -> Vec<DocumentSymbol> {
        match doc.language.as_str() {
            "java" => features::java_symbols(doc),
            "xml" => features::xml_symbols(doc),
            _ => Vec::new(),
        }
    }
}

/// 只格式化语句内部的 SQL 文本，保留 XML 标签与动态标签。
pub fn format_mapper(text: &str) -> Vec<TextEdit> {
    let doc = Document {
        path: String::new(),
        language: "xml".into(),
        version: 0,
        text: text.to_owned(),
    };
    format_mapper_xml(&doc)
}

fn format_mapper_xml(doc: &Document) -> Vec<TextEdit> {
    let Some(xml) = parse_mapper(&doc.text) else {
        return Vec::new();
    };
    let mut edits = Vec::new();
    for stmt in &xml.statements {
        let open_end = match doc.text[stmt.start..stmt.end].find('>') {
            Some(i) => stmt.start + i + 1,
            None => continue,
        };
        let close = match doc.text[stmt.start..stmt.end].rfind("</") {
            Some(i) => stmt.start + i,
            None => continue,
        };
        if open_end >= close {
            continue;
        }
        let body = &doc.text[open_end..close];
        if !body.contains('<') {
            let formatted = format_sql(body);
            let formatted = format!("\n        {}\n    ", formatted.trim());
            if formatted != body {
                edits.push(TextEdit {
                    range: crate::text::range(&doc.text, open_end, close),
                    text: formatted,
                });
            }
            continue;
        }
        for (start, end, text_block) in sql_text_blocks(body) {
            let formatted = format_sql(&text_block);
            if formatted.trim() != text_block.trim() {
                let indent = leading_indent(&text_block);
                let replacement = format!("\n{indent}{}\n{indent}", formatted.trim());
                edits.push(TextEdit {
                    range: crate::text::range(&doc.text, open_end + start, open_end + end),
                    text: replacement,
                });
            }
        }
    }
    edits
}

fn leading_indent(text: &str) -> String {
    text.chars()
        .take_while(|c| c.is_whitespace() && *c != '\n')
        .collect()
}

/// 动态标签之间的纯文本 SQL 片段。
fn sql_text_blocks(body: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut i = 0;
    while i < body.len() {
        if body[i..].starts_with('<') {
            if depth == 0 && start < i {
                let text = body[start..i].to_owned();
                if text.trim().len() > 8 {
                    out.push((start, i, text));
                }
            }
            if body[i..].starts_with("</") {
                depth -= 1;
            } else if !body[i..].starts_with("<!--") && !body[i..].starts_with("<![CDATA[") {
                depth += 1;
            }
            if let Some(end) = body[i..].find('>') {
                i += end + 1;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if depth == 0 && start < body.len() {
        let text = body[start..].to_owned();
        if text.trim().len() > 8 {
            out.push((start, body.len(), text));
        }
    }
    out
}
