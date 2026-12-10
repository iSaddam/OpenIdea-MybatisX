//! 编辑器功能：定义跳转、补全、诊断、代码操作与行标记。
use std::collections::BTreeSet;

use openidea_plugin::providers::{
    CodeAction, CompletionItem, CompletionKind, Document, LineMarker, Providers,
};
use openidea_plugin::{Diagnostic, Error, Location, Position, Range, Severity, TextEdit, host};

use crate::java::{JavaType, Method, parse_java};
use crate::naming::{parse_method_name, where_clause};
use crate::project::{
    base_type, find_java_by_namespace, find_xml, is_scalar, resolve_property, table_of,
};
use crate::text::{byte_at, line_of, range, word_span};
use crate::xml::{column_to_property, param_refs, parse_mapper, test_identifiers};

#[derive(Default)]
pub struct FeatureProvider;

impl Providers for FeatureProvider {
    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        let Some(byte) = byte_at(&doc.text, at) else {
            return Vec::new();
        };
        if doc.language == "xml" {
            self.xml_definition(doc, byte)
        } else if doc.language == "java" {
            self.java_definition(doc, byte)
        } else {
            Vec::new()
        }
    }

    fn completion(
        &mut self,
        doc: &Document,
        at: Position,
        _trigger: Option<&str>,
    ) -> Vec<CompletionItem> {
        let Some(byte) = byte_at(&doc.text, at) else {
            return Vec::new();
        };
        match doc.language.as_str() {
            "xml" => xml_completion(doc, byte),
            "java" => java_completion(doc, byte),
            "sql" => sql_completion(),
            _ => Vec::new(),
        }
    }

    fn code_actions(&mut self, doc: &Document, selection: Range) -> Vec<CodeAction> {
        if doc.language == "java" {
            java_code_actions(doc, selection)
        } else {
            Vec::new()
        }
    }

    /// 快速修复被选中后才计算编辑：生成 SQL 与生成 @Param 都需要当前文件内容。
    fn resolve_code_action(
        &mut self,
        doc: &Document,
        action: CodeAction,
    ) -> Result<CodeAction, Error> {
        let Some(data) = action.data.clone() else {
            return Ok(action);
        };
        let Some(java) = parse_java(&doc.text) else {
            return Ok(action);
        };
        if let Some(method_name) = data.strip_prefix("generate-sql:") {
            let Some(method) = java.methods.iter().find(|m| m.name == method_name) else {
                return Ok(action);
            };
            let Some(ann) = method.sql_annotation().map(|(_, a)| a) else {
                return Ok(action);
            };
            let entity = host::project_of(&doc.path).and_then(|project| {
                java.base_mapper_entity.as_deref().and_then(|name| {
                    crate::project::find_java_by_name(&project, name).map(|(_, t)| t)
                })
            });
            let Some(sql) = statement_sql(entity.as_ref(), method) else {
                return Ok(action);
            };
            // 注解参数整体替换，避免在括号内再拼字符串。
            let (start, end) = (ann.start, ann.end);
            let text = doc.text[start..end].to_owned();
            let name = text
                .split_once('(')
                .map(|(head, _)| head.to_owned())
                .unwrap_or(text);
            let new_text = format!("{name}(\"{}\")", sql.replace('"', "\\\""));
            let mut resolved = action;
            resolved.edits = vec![(
                doc.path.clone(),
                vec![TextEdit {
                    range: range(&doc.text, start, end),
                    text: new_text,
                }],
            )];
            return Ok(resolved);
        }
        if let Some(method_name) = data.strip_prefix("params:") {
            let Some(method) = java.methods.iter().find(|m| m.name == method_name) else {
                return Ok(action);
            };
            let edits = crate::codegen::param_edits(&doc.text, method);
            if edits.is_empty() {
                return Ok(action);
            }
            let mut resolved = action;
            resolved.edits = vec![(doc.path.clone(), edits)];
            return Ok(resolved);
        }
        Ok(action)
    }

    fn line_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        match doc.language.as_str() {
            "java" => java_line_markers(doc),
            "xml" => xml_line_markers(doc),
            _ => Vec::new(),
        }
    }
}

impl FeatureProvider {
    fn xml_definition(&mut self, doc: &Document, byte: usize) -> Vec<Location> {
        if let Some(class_name) = crate::xml::class_name_at(&doc.text, byte) {
            return host::project_of(&doc.path)
                .map(|project| crate::project::class_locations(&project, class_name, &doc.path))
                .unwrap_or_default();
        }
        let Some(xml) = parse_mapper(&doc.text) else {
            return Vec::new();
        };
        let Some(project) = host::project_of(&doc.path) else {
            return Vec::new();
        };
        let Some(namespace) = xml.namespace.as_deref() else {
            return Vec::new();
        };
        let Some((java_path, java_text)) = find_java_by_namespace(&project, namespace) else {
            return Vec::new();
        };
        let Some(java) = parse_java(&java_text) else {
            return Vec::new();
        };
        if byte >= xml.namespace_start && byte <= xml.namespace_end {
            return vec![Location {
                path: java_path,
                range: range(&java_text, java.name_start, java.name_end),
            }];
        }
        // `<result column="X">` 里的列名跳转到实体字段。
        if let Some(column) = crate::xml::column_at(&doc.text, byte)
            && let Some(target) = resolve_xml_column(&project, &java, column)
        {
            return vec![target];
        }
        for stmt in &xml.statements {
            let Some(id_attr) = stmt.attr("id") else {
                continue;
            };
            if byte >= stmt.start && byte <= stmt.end {
                let id = &id_attr.value;
                if byte >= id_attr.value_start
                    && byte <= id_attr.value_end
                    && let Some(method) = java.methods.iter().find(|m| &m.name == id)
                {
                    return vec![Location {
                        path: java_path,
                        range: range(&java_text, method.name_start, method.name_end),
                    }];
                }
                if let Some(method) = java.methods.iter().find(|m| &m.name == id)
                    && let Some(target) = resolve_xml_property(
                        &project, &java_path, &java_text, method, &doc.text, byte,
                    )
                {
                    return target;
                }
            }
        }
        Vec::new()
    }

    fn java_definition(&mut self, doc: &Document, byte: usize) -> Vec<Location> {
        let Some(project) = host::project_of(&doc.path) else {
            return Vec::new();
        };
        let Some(java) = parse_java(&doc.text) else {
            return Vec::new();
        };
        if !java.is_mapper() {
            return Vec::new();
        }
        let Some((word_start, word_end)) = word_span(&doc.text, byte) else {
            return Vec::new();
        };
        let word = &doc.text[word_start..word_end];
        if let Some(method) = java.methods.iter().find(|m| m.name == word)
            && let Some((path, xml_text)) = find_xml_text(&project, &java)
            && let Some(xml) = parse_mapper(&xml_text)
            && let Some(stmt) = xml.statement(&method.name)
            && let Some(id) = stmt.attr("id")
        {
            return vec![Location {
                path,
                range: range(&xml_text, id.value_start, id.value_end),
            }];
        }
        for ann in java
            .annotations
            .iter()
            .chain(java.methods.iter().flat_map(|m| m.annotations.iter()))
        {
            if byte >= ann.start && byte <= ann.end && ann.name == "Select" {
                let _ = ann;
            }
        }
        Vec::new()
    }
}

/// XML 列名跳转到实体字段：列名先按驼峰还原成属性名，找不到再按原名匹配。
fn resolve_xml_column(
    project: &openidea_plugin::Project,
    java: &JavaType,
    column: &str,
) -> Option<Location> {
    let entity = crate::project::entity_for_mapper(project, java).or_else(|| {
        java.base_mapper_entity
            .as_deref()
            .and_then(|name| crate::project::find_java_by_name(project, name).map(|(_, t)| t))
    })?;
    let property = column_to_property(column);
    let field = entity
        .fields
        .iter()
        .find(|f| f.name == property)
        .or_else(|| entity.fields.iter().find(|f| f.name == column))?;
    let (path, _) = crate::project::find_java_by_name(project, &entity.name)?;
    let source = project.read_file(&path).ok()?;
    Some(Location {
        path,
        range: range(&source, field.name_start, field.name_end),
    })
}

fn find_xml_text(project: &openidea_plugin::Project, java: &JavaType) -> Option<(String, String)> {
    let (path, _) = find_xml(project, java);
    let path = path?;
    let text = project.read_file(&path).ok()?;
    Some((path, text))
}

fn resolve_xml_property(
    project: &openidea_plugin::Project,
    java_path: &str,
    java_text: &str,
    method: &Method,
    text: &str,
    byte: usize,
) -> Option<Vec<Location>> {
    for r in param_refs(text) {
        if byte < r.start || byte > r.end {
            continue;
        }
        let (path, start, end) = resolve_property(project, method, &r.expr)?;
        if path.is_empty() {
            return Some(vec![Location {
                path: java_path.to_owned(),
                range: range(java_text, start, end),
            }]);
        }
        let entity_text = project.read_file(&path).ok()?;
        return Some(vec![Location {
            path,
            range: range(&entity_text, start, end),
        }]);
    }
    let test = test_identifiers(text);
    for (name, start, end) in test {
        if byte >= start
            && byte <= end
            && let Some(param) = method.params.iter().find(|p| p.name == name)
        {
            return Some(vec![Location {
                path: java_path.to_owned(),
                range: range(java_text, param.name_start, param.name_end),
            }]);
        }
    }
    None
}

fn xml_completion(doc: &Document, byte: usize) -> Vec<CompletionItem> {
    let (line_start, _) = crate::text::line_bounds(&doc.text, byte);
    let line = &doc.text[line_start..byte];
    let mut items = Vec::new();
    if line.trim_start().starts_with("</")
        || line.trim_start().starts_with('<') && !line.contains(' ')
    {
        for tag in [
            "select",
            "insert",
            "update",
            "delete",
            "resultMap",
            "sql",
            "include",
            "if",
            "foreach",
            "where",
            "set",
        ] {
            items.push(CompletionItem::new(tag, CompletionKind::Keyword));
        }
        return items;
    }
    if line.contains("resultType=\"") || line.contains("parameterType=\"") {
        if let Some(project) = host::project_of(&doc.path) {
            if let Ok(symbols) = project.symbols("", 0) {
                let _ = symbols;
            }
            if let Ok(paths) = project.find_files("**/*.java", 400) {
                let mut seen = BTreeSet::new();
                for path in paths {
                    let Some(name) = path
                        .rsplit('/')
                        .next()
                        .and_then(|f| f.strip_suffix(".java"))
                    else {
                        continue;
                    };
                    if !seen.insert(name.to_owned()) {
                        continue;
                    }
                    items.push(CompletionItem::new(name, CompletionKind::Class));
                }
            }
        }
        return items;
    }
    if line.contains("test=\"") {
        if let Some(xml) = parse_mapper(&doc.text)
            && let Some(project) = host::project_of(&doc.path)
            && let Some(ns) = xml.namespace.as_deref()
            && let Some((_, java_text)) = find_java_by_namespace(&project, ns)
            && let Some(java) = parse_java(&java_text)
        {
            for method in &java.methods {
                for param in &method.params {
                    let mut item = CompletionItem::new(&param.name, CompletionKind::Variable);
                    item.detail = Some(param.ty.clone());
                    items.push(item);
                }
            }
        }
        return items;
    }
    if (line.contains("#{") || line.contains("${"))
        && let Some(xml) = parse_mapper(&doc.text)
        && let Some(project) = host::project_of(&doc.path)
        && let Some(ns) = xml.namespace.as_deref()
        && let Some((_, java_text)) = find_java_by_namespace(&project, ns)
        && let Some(java) = parse_java(&java_text)
    {
        let stmt = xml
            .statements
            .iter()
            .find(|s| byte >= s.start && byte <= s.end)
            .and_then(|s| s.attr_value("id"))
            .and_then(|id| java.methods.iter().find(|m| m.name == id));
        if let Some(method) = stmt {
            for param in &method.params {
                items.push(CompletionItem::new(&param.name, CompletionKind::Variable));
                if let Some(ty) = crate::project::resolve_param_type(&project, param) {
                    for field in ty.fields {
                        let mut item = CompletionItem::new(
                            &format!("{}.{}", param.name, field.name),
                            CompletionKind::Field,
                        );
                        item.detail = Some(field.ty.clone());
                        items.push(item);
                    }
                }
            }
        }
    }
    items
}

fn sql_completion() -> Vec<CompletionItem> {
    [
        "SELECT",
        "FROM",
        "WHERE",
        "INSERT INTO",
        "UPDATE",
        "DELETE FROM",
        "JOIN",
        "LEFT JOIN",
        "GROUP BY",
        "ORDER BY",
        "LIMIT",
        "VALUES",
        "SET",
        "AND",
        "OR",
    ]
    .iter()
    .map(|k| CompletionItem::new(k, CompletionKind::Keyword))
    .collect()
}

fn java_completion(doc: &Document, byte: usize) -> Vec<CompletionItem> {
    let Some(java) = parse_java(&doc.text) else {
        return Vec::new();
    };
    if !java.is_mapper() {
        return Vec::new();
    }
    let (line_start, _) = crate::text::line_bounds(&doc.text, byte);
    let line = &doc.text[line_start..byte];
    if !line
        .trim_start()
        .starts_with(|c: char| c.is_alphabetic() || c == '@')
    {
        return Vec::new();
    }
    let mut items = Vec::new();
    for (label, detail) in [
        ("selectById", "根据主键查询"),
        ("selectList", "条件列表查询"),
        ("selectPage", "分页查询"),
        ("insert", "插入一条记录"),
        ("updateById", "按主键更新"),
        ("deleteById", "按主键删除"),
        ("count", "统计数量"),
    ] {
        let mut item = CompletionItem::new(label, CompletionKind::Method);
        item.detail = Some(detail.into());
        items.push(item);
    }
    for ann in [
        "@Select", "@Insert", "@Update", "@Delete", "@Param", "@Mapper", "@Results",
    ] {
        items.push(CompletionItem::new(ann, CompletionKind::Keyword));
    }
    items
}

fn java_code_actions(doc: &Document, selection: Range) -> Vec<CodeAction> {
    let Some(java) = parse_java(&doc.text) else {
        return Vec::new();
    };
    if !java.is_mapper() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let byte = byte_at(&doc.text, selection.start).unwrap_or(0);
    let method = java
        .methods
        .iter()
        .find(|m| byte >= m.start && byte <= m.end);
    if let Some(method) = method {
        if let Some((_, ann)) = method.sql_annotation()
            && ann.args.trim().is_empty()
        {
            out.push(CodeAction {
                title: "MyBatisX: 生成 SQL".into(),
                kind: Some("quickfix".into()),
                preferred: true,
                edits: vec![],
                data: Some(format!("generate-sql:{}", method.name)),
            });
        }
        if method.params.len() > 1 && !method.params.iter().all(|p| p.has_annotation("Param")) {
            out.push(CodeAction {
                title: "MyBatisX: 生成 @Param 注解".into(),
                kind: Some("quickfix".into()),
                preferred: false,
                edits: vec![],
                data: Some(format!("params:{}", method.name)),
            });
        }
    }
    out
}

fn java_line_markers(doc: &Document) -> Vec<LineMarker> {
    let Some(java) = parse_java(&doc.text) else {
        return Vec::new();
    };
    if !java.is_mapper() {
        return Vec::new();
    }
    let Some(project) = host::project_of(&doc.path) else {
        return Vec::new();
    };
    let Some((path, xml_text)) = find_xml_text(&project, &java) else {
        return Vec::new();
    };
    let Some(xml) = parse_mapper(&xml_text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for method in &java.methods {
        if let Some(stmt) = xml.statement(&method.name) {
            out.push(LineMarker {
                line: line_of(&doc.text, method.name_start),
                icon: Some("navigate".into()),
                tooltip: format!("跳转到 {}", stmt.attr_value("id").unwrap_or(&method.name)),
                target: Some(Location {
                    path: path.clone(),
                    range: range(&xml_text, stmt.start, stmt.start + 1),
                }),
            });
        }
    }
    out
}

fn xml_line_markers(doc: &Document) -> Vec<LineMarker> {
    let Some(xml) = parse_mapper(&doc.text) else {
        return Vec::new();
    };
    let Some(project) = host::project_of(&doc.path) else {
        return Vec::new();
    };
    let Some(ns) = xml.namespace.as_deref() else {
        return Vec::new();
    };
    let Some((path, java_text)) = find_java_by_namespace(&project, ns) else {
        return Vec::new();
    };
    let Some(java) = parse_java(&java_text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for stmt in &xml.statements {
        let Some(id) = stmt.attr_value("id") else {
            continue;
        };
        let Some(method) = java.methods.iter().find(|m| m.name == id) else {
            continue;
        };
        out.push(LineMarker {
            line: line_of(&doc.text, stmt.start),
            icon: Some("navigate".into()),
            tooltip: format!("跳转到 {id}"),
            target: Some(Location {
                path: path.clone(),
                range: range(&java_text, method.name_start, method.name_end),
            }),
        });
    }
    out
}

/// XML 诊断：namespace 是否能对应到接口、语句是否有同名方法、占位符是否能解析。
pub fn xml_diagnostics(doc: &Document) -> Vec<Diagnostic> {
    let Some(xml) = parse_mapper(&doc.text) else {
        return Vec::new();
    };
    let Some(project) = host::project_of(&doc.path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(ns) = xml.namespace.as_deref() else {
        out.push(
            Diagnostic::new(
                Range::new(Position::default(), Position::new(0, 7)),
                Severity::Error,
                "Mapper XML 缺少 namespace",
            )
            .code("mybatisx.namespace"),
        );
        return out;
    };
    let Some((java_path, java_text)) = find_java_by_namespace(&project, ns) else {
        out.push(
            Diagnostic::new(
                range(&doc.text, xml.namespace_start, xml.namespace_end),
                Severity::Warning,
                format!("找不到 namespace 对应的 Mapper 接口：{ns}"),
            )
            .code("mybatisx.namespace"),
        );
        return out;
    };
    let Some(java) = parse_java(&java_text) else {
        return out;
    };
    for stmt in &xml.statements {
        let Some(id) = stmt.attr_value("id") else {
            out.push(
                Diagnostic::new(
                    range(&doc.text, stmt.start, stmt.name_end),
                    Severity::Error,
                    format!("<{}> 缺少 id", stmt.tag),
                )
                .code("mybatisx.statement-id"),
            );
            continue;
        };
        let Some(method) = java.methods.iter().find(|m| m.name == id) else {
            if let Some(attr) = stmt.attr("id") {
                out.push(
                    Diagnostic::new(
                        range(&doc.text, attr.value_start, attr.value_end),
                        Severity::Warning,
                        format!("接口 {} 中没有方法 {id}", java.name),
                    )
                    .code("mybatisx.statement-method"),
                );
            }
            continue;
        };
        let body = &doc.text[stmt.start..stmt.end];
        let mut known = BTreeSet::new();
        for param in &method.params {
            known.insert(param.name.clone());
        }
        for var in crate::xml::local_vars(body) {
            known.insert(var);
        }
        for r in param_refs(body) {
            let head = r.expr.split('.').next().unwrap_or("");
            if head.is_empty() || head == "item" || known.contains(head) {
                continue;
            }
            if method.params.len() == 1 && !is_scalar(base_type(&method.params[0].ty)) {
                continue;
            }
            let start = stmt.start + r.expr_start;
            let end = stmt.start + r.expr_end;
            out.push(
                Diagnostic::new(
                    range(&doc.text, start, end),
                    Severity::Warning,
                    format!(
                        "无法解析参数 {head}；可用参数：{}",
                        known.iter().cloned().collect::<Vec<_>>().join(", ")
                    ),
                )
                .code("mybatisx.param"),
            );
        }
    }
    let _ = java_path;
    out
}

/// Java 诊断：Mapper 抽象方法是否已有 XML 或注解语句。
pub fn java_diagnostics(doc: &Document) -> Vec<Diagnostic> {
    let Some(java) = parse_java(&doc.text) else {
        return Vec::new();
    };
    if !java.is_mapper() {
        return Vec::new();
    }
    let Some(project) = host::project_of(&doc.path) else {
        return Vec::new();
    };
    let (_, xml) = find_xml(&project, &java);
    let mut out = Vec::new();
    for method in &java.methods {
        if !method.is_abstract() || method.sql_annotation().is_some() {
            continue;
        }
        let exists = xml
            .as_ref()
            .is_some_and(|x| x.statement(&method.name).is_some());
        if !exists {
            out.push(
                Diagnostic::new(
                    range(&doc.text, method.name_start, method.name_end),
                    Severity::Warning,
                    format!("方法 {} 没有对应的 XML 语句或 SQL 注解", method.name),
                )
                .code("mybatisx.missing-statement"),
            );
        }
    }
    out
}

pub fn xml_symbols(doc: &Document) -> Vec<openidea_plugin::language_features::DocumentSymbol> {
    use openidea_plugin::language_features::DocumentSymbol;
    let Some(xml) = parse_mapper(&doc.text) else {
        return Vec::new();
    };
    xml.statements
        .iter()
        .filter_map(|s| {
            let id = s.attr("id")?;
            Some(DocumentSymbol {
                name: id.value.clone(),
                detail: s.tag.clone(),
                kind: "method".into(),
                range: range(&doc.text, s.start, s.end),
                selection_range: range(&doc.text, id.value_start, id.value_end),
                parent: None,
            })
        })
        .collect()
}

pub fn java_symbols(doc: &Document) -> Vec<openidea_plugin::language_features::DocumentSymbol> {
    use openidea_plugin::language_features::DocumentSymbol;
    let Some(java) = parse_java(&doc.text) else {
        return Vec::new();
    };
    java.methods
        .iter()
        .map(|m| DocumentSymbol {
            name: m.name.clone(),
            detail: m.return_type.clone(),
            kind: "method".into(),
            range: range(&doc.text, m.start, m.end),
            selection_range: range(&doc.text, m.name_start, m.name_end),
            parent: None,
        })
        .collect()
}

/// 生成方法对应的 SQL（供代码操作与命令共用）。
pub fn statement_sql(entity: Option<&JavaType>, method: &Method) -> Option<String> {
    let parsed = parse_method_name(&method.name)?;
    let table = entity
        .map(|e| table_of(e, ""))
        .unwrap_or_else(|| "table_name".into());
    let columns = entity
        .map(|e| e.fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>())
        .unwrap_or_default();
    let sql = match parsed.action.as_str() {
        "select" | "count" | "exists" => {
            let cols = if columns.is_empty() {
                "*".to_owned()
            } else {
                columns.join(", ")
            };
            let select = if parsed.action == "count" {
                "COUNT(*)".to_owned()
            } else if parsed.distinct {
                format!("DISTINCT {cols}")
            } else {
                cols
            };
            format!(
                "SELECT {select}\n        FROM {table}{}{}",
                where_clause(&parsed),
                crate::naming::order_clause(&parsed)
            )
        }
        "update" => {
            let sets: Vec<String> = columns
                .iter()
                .filter(|c| !parsed.conditions.iter().any(|cond| &cond.property == *c))
                .map(|c| format!("{c} = #{{{c}}}"))
                .collect();
            format!(
                "UPDATE {table}\n        SET {}{}",
                if sets.is_empty() {
                    "updated_at = NOW()".to_owned()
                } else {
                    sets.join(",\n            ")
                },
                where_clause(&parsed)
            )
        }
        "delete" => format!("DELETE FROM {table}{}", where_clause(&parsed)),
        _ => return None,
    };
    Some(sql)
}
