//! 后台文档索引：把 Mapper 方法、XML 语句和 `#{}` 参数连成项目级关联。
use openidea_plugin::indexing::{Anchor, Document, DocumentIndexer, Edges};

use crate::java::parse_java;
use crate::xml::{param_refs, parse_mapper};

#[derive(Default)]
pub struct MybatisIndexer;

impl DocumentIndexer for MybatisIndexer {
    fn index(&mut self, doc: &Document) -> Edges {
        if doc.path.ends_with(".java") {
            java_edges(doc)
        } else if doc.path.ends_with(".xml") {
            xml_edges(doc)
        } else {
            Edges::default()
        }
    }
}

fn java_edges(doc: &Document) -> Edges {
    let Some(java) = parse_java(&doc.text) else {
        return Edges::default();
    };
    if !java.is_mapper() {
        return Edges::default();
    }
    let mut edges = Edges::default();
    let ns = &java.fqn;
    for method in &java.methods {
        let key = format!("{ns}#{}", method.name);
        edges.definitions.push(Anchor {
            key: key.clone(),
            range: crate::text::range(&doc.text, method.name_start, method.name_end),
        });
        edges.references.push(Anchor {
            key,
            range: crate::text::range(&doc.text, method.name_start, method.name_end),
        });
    }
    edges.aliases.push(openidea_plugin::indexing::Alias {
        prefix: format!("{}#", java.name),
        target: format!("{ns}#"),
    });
    edges
}

fn xml_edges(doc: &Document) -> Edges {
    let Some(xml) = parse_mapper(&doc.text) else {
        return Edges::default();
    };
    let Some(ns) = xml.namespace.as_deref() else {
        return Edges::default();
    };
    let mut edges = Edges::default();
    for stmt in &xml.statements {
        let Some(id) = stmt.attr("id") else { continue };
        let key = format!("{ns}#{}", id.value);
        edges.definitions.push(Anchor {
            key: key.clone(),
            range: crate::text::range(&doc.text, id.value_start, id.value_end),
        });
        edges.references.push(Anchor {
            key,
            range: crate::text::range(&doc.text, id.value_start, id.value_end),
        });
        let body = &doc.text[stmt.start..stmt.end];
        for r in param_refs(body) {
            let head = r.expr.split('.').next().unwrap_or("");
            if head.is_empty() {
                continue;
            }
            edges.references.push(Anchor {
                key: format!("{ns}#param:{head}"),
                range: crate::text::range(
                    &doc.text,
                    stmt.start + r.expr_start,
                    stmt.start + r.expr_end,
                ),
            });
        }
    }
    edges
}
