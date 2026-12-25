//! MyBatisX-R Web 面板：JSON 快照和 RPC 桥接，页面资源位于 `web/`。
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::collections::{HashMap, HashSet};

use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Invocation, host};
use serde_json::{Value, json};

use crate::codegen::{self, GenSettings};
use crate::project::{MapperFile, scan_mappers};
use crate::sql_log;
use crate::sql_preview;
use crate::templates;
use crate::xml::{MapperXml, XmlNode};

const VIEW: &str = "mybatis";

#[derive(Default)]
pub struct PanelView;

impl Views for PanelView {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        Ok(View::message("MyBatisX-R"))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Ok(());
        }
        let ViewEvent::Message(raw) = event else {
            return Ok(());
        };
        let Ok(message) = serde_json::from_str::<Value>(&raw) else {
            return Ok(());
        };
        match message["op"].as_str().unwrap_or("") {
            "ready" => {
                // 任务打开期间，宿主把这次调用的时限从 5 秒放宽到 60 秒。
                let _task = host::begin_task("MyBatisX-R: 读取 Mapper", false);
                let payload = json!({
                    "op": "init",
                    "locale": host::locale(),
                    "snapshot": build_snapshot(ctx, false),
                });
                let _ = host::post_view_message(VIEW, &payload.to_string());
            }
            "rpc" => {
                let id = message["id"].as_u64().unwrap_or(0);
                let method = message["method"].as_str().unwrap_or("");
                let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
                let _task = matches!(method, "getSnapshot" | "refreshIndex")
                    .then(|| host::begin_task("MyBatisX-R: 读取 Mapper", false));
                let reply = match handle_rpc(method, &params, ctx) {
                    Ok(data) => json!({"op": "rpc-result", "id": id, "ok": true, "data": data}),
                    Err(error) => {
                        json!({"op": "rpc-result", "id": id, "ok": false, "error": error.to_string()})
                    }
                };
                let _ = host::post_view_message(VIEW, &reply.to_string());
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn refresh_panel(ctx: &Invocation) -> Result<(), Error> {
    let payload = json!({
        "op": "init",
        "locale": host::locale(),
        "snapshot": build_snapshot(ctx, true),
    });
    host::reveal_view(VIEW)?;
    // 页面可能尚未 ready；此时 ready 消息会再取一次快照，不应让刷新命令失败。
    let _ = host::post_view_message(VIEW, &payload.to_string());
    Ok(())
}

fn handle_rpc(method: &str, params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    match method {
        "getSnapshot" => Ok(build_snapshot(ctx, false)),
        "refreshIndex" => Ok(build_snapshot(ctx, true)),
        "openPermissions" => {
            host::open_permissions()?;
            Ok(json!({"opened": true}))
        }
        "openSettings" => {
            host::open_settings(None)?;
            Ok(json!({"opened": true}))
        }
        "openLocation" => {
            let path = params["path"]
                .as_str()
                .ok_or_else(|| Error::Invalid("缺少文件路径".into()))?;
            let line = params["line"].as_u64().unwrap_or(0) as u32;
            let character = params["character"].as_u64().unwrap_or(0) as u32;
            host::open_location(path, line, character)?;
            Ok(json!({"opened": true}))
        }
        "convertSqlLog" => convert_log(
            params["log"].as_str().unwrap_or(""),
            params["ignoredTables"].as_str().unwrap_or(""),
        ),
        "readClipboardLog" => {
            let content = host::read_clipboard()?;
            let raw = content
                .text
                .ok_or_else(|| Error::Invalid("剪贴板没有文本".into()))?;
            let mut result = convert_log(&raw, params["ignoredTables"].as_str().unwrap_or(""))?;
            result["raw"] = Value::String(raw);
            Ok(result)
        }
        "copyText" => {
            let text = params["text"].as_str().unwrap_or("");
            host::copy_to_clipboard(text)?;
            Ok(json!({"copied": true}))
        }
        "executeSql" => {
            let project = ctx
                .project()
                .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
            let source_id = params["sourceId"]
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| Error::Invalid("请选择数据源".into()))?;
            let sql = params["sql"]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| Error::Invalid("SQL 为空".into()))?;
            let max_rows = params["maxRows"].as_u64().unwrap_or(100).min(1000) as u32;
            let result = project.database_execute_query(source_id, sql, Some(max_rows))?;
            serde_json::to_value(result).map_err(|error| Error::Invalid(error.to_string()))
        }
        "openInDbConsole" => {
            let project = ctx
                .project()
                .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
            let source_id = params["sourceId"]
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| Error::Invalid("请选择数据源".into()))?;
            let sql = params["sql"].as_str();
            project.database_open_console(source_id, sql, None)?;
            Ok(json!({"opened": true}))
        }
        "sendToOutput" => {
            let channel = params["channel"].as_str().unwrap_or("MyBatis SQL Log");
            if params["clear"].as_bool().unwrap_or(false) {
                host::output_clear(channel)?;
            }
            host::output_append(channel, params["text"].as_str().unwrap_or(""))?;
            host::output_reveal(channel)?;
            Ok(json!({"sent": true}))
        }
        "runCommand" => {
            let command = params["command"]
                .as_str()
                .ok_or_else(|| Error::Invalid("缺少命令 id".into()))?;
            let value = host::execute_command(command, None)?;
            Ok(json!({"result": value}))
        }
        "codegenOptions" => codegen_options(ctx),
        "codegenSchemas" => codegen_schemas(params, ctx),
        "codegenTables" => codegen_tables(params, ctx),
        "codegenTable" => codegen_table(params, ctx),
        "previewCode" => codegen_preview(params, ctx, false),
        "generateCode" => codegen_preview(params, ctx, true),
        "renderDynamicSql" => render_dynamic_sql(params, ctx),
        "wrapperChains" => analyze_wrappers(params, ctx),
        "renderWrapper" => render_wrapper(params, ctx),
        "templates" => Ok(json!({"templates": templates::all()})),
        "previewTemplate" => {
            let id = params["id"]
                .as_str()
                .ok_or_else(|| Error::Invalid("缺少模板 id".into()))?;
            let content = params["content"].as_str();
            let preview = match content {
                Some(content) => templates::preview_content(id, content)?,
                None => templates::preview(id)?,
            };
            Ok(json!({"content": preview}))
        }
        "saveTemplate" => {
            let id = params["id"]
                .as_str()
                .ok_or_else(|| Error::Invalid("缺少模板 id".into()))?;
            let content = params["content"]
                .as_str()
                .ok_or_else(|| Error::Invalid("模板内容为空".into()))?;
            templates::save(id, content)?;
            Ok(json!({"templates": templates::all()}))
        }
        "resetTemplate" => {
            let id = params["id"]
                .as_str()
                .ok_or_else(|| Error::Invalid("缺少模板 id".into()))?;
            templates::reset(id)?;
            Ok(json!({"templates": templates::all()}))
        }
        _ => Err(Error::NotFound(method.into())),
    }
}

fn codegen_options(ctx: &Invocation) -> Result<Value, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let sources = crate::project::connected_data_sources(&project);
    Ok(json!({
        "settings": GenSettings::load().to_json(),
        "sources": sources,
        "templates": templates::all(),
    }))
}

fn codegen_schemas(params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let source_id = params["sourceId"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("请选择数据源".into()))?;
    Ok(json!({"schemas": project.database_schemas(source_id)?}))
}

fn codegen_tables(params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let source_id = params["sourceId"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("请选择数据源".into()))?;
    let schema = params["schema"].as_str().unwrap_or("");
    Ok(json!({"tables": project.database_tables(source_id, schema)?}))
}

fn codegen_table(params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let source_id = params["sourceId"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("请选择数据源".into()))?;
    let schema = params["schema"].as_str().unwrap_or("");
    let table = params["table"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("请选择数据表".into()))?;
    let info = project.database_table_schema(&openidea_plugin::DatabaseTableRef {
        source_id: source_id.to_owned(),
        catalog: None,
        schema: schema.to_owned(),
        table: table.to_owned(),
    })?;
    Ok(json!({"schema": info}))
}

fn codegen_preview(params: &Value, ctx: &Invocation, write: bool) -> Result<Value, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let source_id = params["sourceId"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("请选择数据源".into()))?;
    let schema = params["schema"].as_str().unwrap_or("");
    let table = params["table"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("请选择数据表".into()))?;
    let info = project.database_table_schema(&openidea_plugin::DatabaseTableRef {
        source_id: source_id.to_owned(),
        catalog: None,
        schema: schema.to_owned(),
        table: table.to_owned(),
    })?;
    let settings = GenSettings::from_json(params.get("settings").unwrap_or(&json!({})));
    let files = codegen::render_bundle(&project, table, &info.columns, &settings)?;
    let results = if write {
        let merge_entity = params
            .get("mergeEntity")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        codegen::apply_bundle(&project, &files, merge_entity)?
    } else {
        Vec::new()
    };
    Ok(json!({
        "files": files.iter().map(|file| file.to_json()).collect::<Vec<_>>(),
        "results": results,
        "settings": settings.to_json(),
    }))
}

fn render_dynamic_sql(params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let path = params["path"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("缺少 Mapper XML 路径".into()))?;
    let id = params["id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Invalid("缺少语句 id".into()))?;
    let source = project.read_file(path)?;
    let mapper = crate::xml::parse_mapper(&source)
        .ok_or_else(|| Error::Invalid("无法解析 Mapper XML".into()))?;
    let statement = mapper
        .statement(id)
        .ok_or_else(|| Error::Invalid(format!("找不到语句 {id}")))?;
    let values = params.get("params").cloned().unwrap_or_else(|| json!({}));
    let sql = sql_preview::render_with_mapper(&source, &mapper, statement, &values)?;
    Ok(json!({"sql": sql, "kind": statement.tag}))
}

/// 收集 Wrapper 候选源文件：优先当前 Java 编辑器，其次扫描项目内包含 Wrapper 的文件。
fn wrapper_sources(params: &Value, ctx: &Invocation) -> Vec<(String, String)> {
    let mut files = Vec::new();
    if let Some(path) = params["path"].as_str().filter(|path| !path.is_empty())
        && let Some(project) = ctx.project()
        && let Ok(text) = project.read_file(path)
    {
        files.push((path.to_owned(), text));
        return files;
    }
    if let Some(editor) = ctx.editor()
        && editor.language() == "java"
        && let Ok(doc) = editor.document()
        && doc.text.contains("Wrapper")
    {
        files.push((editor.path(), doc.text));
        return files;
    }
    let Some(project) = ctx.project() else {
        return files;
    };
    // 用宿主文本搜索先筛出含 Wrapper 的文件，避免逐个读取项目里所有 Java。
    let mut candidates: Vec<String> = Vec::new();
    for needle in ["LambdaQueryWrapper", "QueryWrapper", "LambdaUpdateWrapper"] {
        let query = openidea_plugin::TextQuery {
            pattern: needle.into(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
            include: vec!["*.java".into()],
            exclude: vec![],
        };
        if let Ok(found) = project.search_text(&query, 200) {
            candidates.extend(found.matches.into_iter().map(|m| m.location.path));
        }
    }
    candidates.sort();
    candidates.dedup();
    for path in candidates.into_iter().take(80) {
        let Ok(text) = project.read_file(&path) else {
            continue;
        };
        if text.contains("QueryWrapper") || text.contains("UpdateWrapper") {
            files.push((path, text));
        }
    }
    files
}

/// 解析项目里实体类的表名与列映射，供 Wrapper 列名还原使用。
fn wrapper_entities(
    project: &openidea_plugin::Project,
    names: &BTreeSet<String>,
) -> HashMap<String, crate::wrapper::EntityInfo> {
    let mut map = HashMap::new();
    for name in names {
        if let Some((_, ty)) = crate::project::find_java_by_name(project, name) {
            map.insert(name.clone(), crate::wrapper::entity_info(&ty));
        }
    }
    map
}

fn entities_json(entities: &HashMap<String, crate::wrapper::EntityInfo>) -> Value {
    let mut out = serde_json::Map::new();
    for (name, info) in entities {
        out.insert(
            name.clone(),
            json!({
                "table": info.table,
                "columns": info.columns.iter().map(|(property, column)| json!({
                    "property": property, "column": column,
                })).collect::<Vec<_>>(),
            }),
        );
    }
    Value::Object(out)
}

fn analyze_wrappers(params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    let sources = wrapper_sources(params, ctx);
    let mut chains = Vec::new();
    for (path, text) in &sources {
        chains.extend(crate::wrapper::analyze(text, path));
    }
    let names: BTreeSet<String> = chains.iter().map(|chain| chain.entity.clone()).collect();
    let entities = ctx
        .project()
        .map(|project| wrapper_entities(&project, &names))
        .unwrap_or_default();
    Ok(json!({
        "chains": chains.iter().map(crate::wrapper::Chain::to_json).collect::<Vec<_>>(),
        "entities": entities_json(&entities),
        "files": sources.iter().map(|(path, _)| path).collect::<Vec<_>>(),
    }))
}

fn render_wrapper(params: &Value, ctx: &Invocation) -> Result<Value, Error> {
    let chain = crate::wrapper::Chain::from_json(&params["chain"])
        .ok_or_else(|| Error::Invalid("缺少 Wrapper 链数据".into()))?;
    let disabled: HashSet<String> = params["disabled"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut names = BTreeSet::new();
    names.insert(chain.entity.clone());
    let entities = ctx
        .project()
        .map(|project| wrapper_entities(&project, &names))
        .unwrap_or_default();
    let result = crate::wrapper::render(&chain, &entities, &disabled);
    Ok(result.to_json())
}

fn convert_log(log: &str, ignored_raw: &str) -> Result<Value, Error> {
    if log.trim().is_empty() {
        return Err(Error::Invalid("请粘贴 MyBatis SQL 日志".into()));
    }
    let ignored: Vec<String> = ignored_raw
        .split(',')
        .map(|item| item.trim().to_owned())
        .filter(|item| !item.is_empty())
        .collect();
    let outcome = sql_log::parse_entries_detailed(log)?;
    let format = outcome
        .entries
        .first()
        .map(|entry| entry.format)
        .unwrap_or("");
    let entries: Vec<_> = outcome
        .entries
        .into_iter()
        .filter(|entry| !sql_log::references_ignored_table(&entry.executable_sql, &ignored))
        .collect();
    let summary = json!({
        "total": entries.len(),
        "selectCount": entries.iter().filter(|entry| sql_kind(&entry.executable_sql) == "select").count(),
        "insertCount": entries.iter().filter(|entry| sql_kind(&entry.executable_sql) == "insert").count(),
        "updateCount": entries.iter().filter(|entry| sql_kind(&entry.executable_sql) == "update").count(),
        "deleteCount": entries.iter().filter(|entry| sql_kind(&entry.executable_sql) == "delete").count(),
    });
    let entries: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            json!({
                "preparing": entry.preparing,
                "rawParameters": entry.parameters,
                "executableSql": entry.executable_sql,
                "kind": sql_kind(&entry.executable_sql),
                "format": entry.format,
            })
        })
        .collect();
    Ok(json!({
        "entries": entries,
        "summary": summary,
        "errors": outcome.errors,
        "format": format,
    }))
}

fn sql_kind(sql: &str) -> &'static str {
    match sql
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "select" => "select",
        "insert" => "insert",
        "update" => "update",
        "delete" => "delete",
        _ => "other",
    }
}

/// 面板快照缓存：按项目 generation 复用结果，避免每次打开面板都重扫全部 Mapper。
///
/// `refresh` 为真时忽略缓存重新扫描（用户点了「刷新索引」）。
fn build_snapshot(ctx: &Invocation, refresh: bool) -> Value {
    let Some(project) = ctx.project() else {
        return empty_snapshot();
    };
    let root = project.root().unwrap_or_default();
    let generation = project.generation().unwrap_or(0);
    if !refresh
        && let Some(cached) = SNAPSHOT_CACHE
            .with(|cache| cache.borrow().clone())
            .as_ref()
            .filter(|(cached_root, cached_generation, _)| {
                cached_root == &root && *cached_generation == generation
            })
            .map(|(_, _, snapshot)| snapshot.clone())
    {
        return cached;
    }
    let mappers = scan_mappers(&project, 500);
    let mut frameworks = BTreeSet::new();
    let mut mappers_json = Vec::new();
    let mut xml_json = Vec::new();
    let mut issues = Vec::new();
    let mut seen_xml = BTreeSet::new();

    for mapper in &mappers {
        let framework = if mapper.java.base_mapper_entity.is_some()
            || mapper.java_text.contains("com.baomidou")
        {
            "mybatis-plus"
        } else {
            "mybatis"
        };
        frameworks.insert(framework.to_owned());
        let linked = linked_xml(mapper);
        let method_values: Vec<Value> = mapper
            .java
            .methods
            .iter()
            .map(|method| {
                let params: Vec<Value> = method
                    .params
                    .iter()
                    .map(|param| {
                        json!({
                            "name": param.name.as_str(),
                            "javaType": param.ty.as_str(),
                            "paramAnnotation": param.annotation("Param").and_then(|a| a.value()),
                        })
                    })
                    .collect();
                json!({
                    "name": method.name.as_str(),
                    "returnType": method.return_type.as_str(),
                    "range": range_json(&mapper.java_text, method.name_start, method.name_end),
                    "params": params,
                })
            })
            .collect();
        mappers_json.push(json!({
            "fqn": mapper.java.fqn.as_str(),
            "simpleName": mapper.java.name.as_str(),
            "path": mapper.java_path.as_str(),
            "language": "java",
            "framework": framework,
            "entityType": mapper.java.base_mapper_entity.as_deref(),
            "range": range_json(&mapper.java_text, mapper.java.name_start, mapper.java.name_end),
            "methods": method_values,
        }));

        if let (Some(xml), Some(path)) = (linked, mapper.xml_path.as_deref()) {
            let statements: Vec<Value> = xml
                .statements
                .iter()
                .map(|statement| {
                    let id = statement.attr_value("id").unwrap_or("");
                    json!({
                        "id": id,
                        "kind": statement.tag.as_str(),
                        "range": statement
                            .attr("id")
                            .map(|attr| range_json(&mapper.xml_text, attr.value_start, attr.value_end))
                            .unwrap_or_else(|| range_json(&mapper.xml_text, statement.start, statement.start)),
                        "rawBody": node_body(&mapper.xml_text, statement).trim(),
                        "resultType": statement.attr_value("resultType"),
                        "resultMap": statement.attr_value("resultMap"),
                    })
                })
                .collect();
            if seen_xml.insert(path.to_owned()) {
                xml_json.push(json!({
                    "path": path,
                    "namespace": xml.namespace.as_deref(),
                    "statements": statements,
                }));
            }
        }

        match linked {
            None if mapper.xml.is_some() => {
                issues.push(issue_json(
                    &mapper.java_path,
                    &mapper.java_text,
                    mapper.java.name_start,
                    mapper.java.name_end,
                    "warning",
                    "MB101",
                    "找到同名 XML，但 namespace 与 Mapper 全限定名不匹配",
                ));
            }
            None => {
                for method in mapper
                    .java
                    .methods
                    .iter()
                    .filter(|method| method.is_abstract() && !method.has_annotation_sql())
                {
                    issues.push(issue_json(
                        &mapper.java_path,
                        &mapper.java_text,
                        method.name_start,
                        method.name_end,
                        "warning",
                        "MB102",
                        "缺少 SQL：没有注解 SQL，也没有匹配 namespace 的 XML",
                    ));
                }
            }
            Some(xml) => {
                for method in mapper
                    .java
                    .methods
                    .iter()
                    .filter(|method| method.is_abstract() && !method.has_annotation_sql())
                {
                    if xml.statement(&method.name).is_none() {
                        issues.push(issue_json(
                            &mapper.java_path,
                            &mapper.java_text,
                            method.name_start,
                            method.name_end,
                            "warning",
                            "MB103",
                            "Mapper XML 缺少对应语句",
                        ));
                    }
                }
                if let Some(path) = mapper.xml_path.as_deref() {
                    for statement in &xml.statements {
                        let Some(id) = statement.attr_value("id") else {
                            continue;
                        };
                        if !mapper.java.methods.iter().any(|method| method.name == id) {
                            issues.push(issue_json(
                                path,
                                &mapper.xml_text,
                                statement
                                    .attr("id")
                                    .map_or(statement.start, |a| a.value_start),
                                statement
                                    .attr("id")
                                    .map_or(statement.start, |a| a.value_end),
                                "warning",
                                "MB104",
                                "XML 语句没有对应的 Mapper 方法",
                            ));
                        }
                    }
                    // MB105/MB106：`${}` 注入风险与缺少 WHERE 的写语句。
                    for statement in &xml.statements {
                        let body = node_body(&mapper.xml_text, statement);
                        // 正文从开始标签之后算起，偏移要加在正文起点上。
                        let body_at = opening_tag_end(&mapper.xml_text, statement.start)
                            .unwrap_or(statement.start);
                        for r in crate::xml::param_refs(body) {
                            if r.kind == '$' {
                                issues.push(issue_json(
                                    path,
                                    &mapper.xml_text,
                                    body_at + r.start,
                                    body_at + r.end,
                                    "warning",
                                    "MB105",
                                    "不建议使用 ${} 文本拼接，存在 SQL 注入风险",
                                ));
                            }
                        }
                        if matches!(statement.tag.as_str(), "update" | "delete")
                            && !body.to_ascii_lowercase().contains("where")
                            && let Some(attr) = statement.attr("id")
                        {
                            issues.push(issue_json(
                                path,
                                &mapper.xml_text,
                                attr.value_start,
                                attr.value_end,
                                "warning",
                                "MB106",
                                "写语句没有 WHERE 条件，会作用到整张表",
                            ));
                        }
                    }
                }
            }
        }
    }

    let sources = crate::project::connected_data_sources(&project);
    let default_dialect = sources
        .first()
        .map(|source| dialect_of(&source.driver))
        .unwrap_or("mysql");
    let snapshot = json!({
        "root": root,
        "detectedFrameworks": frameworks.into_iter().collect::<Vec<_>>(),
        "connectedSources": sources,
        "mappers": mappers_json,
        "xmlMappers": xml_json,
        "entities": [],
        "tables": [],
        "issues": issues,
        "templates": [],
        "defaultFramework": "auto",
        "defaultDialect": default_dialect,
    });
    SNAPSHOT_CACHE.with(|cache| {
        *cache.borrow_mut() = Some((root.clone(), generation, snapshot.clone()));
    });
    snapshot
}

thread_local! {
    static SNAPSHOT_CACHE: RefCell<Option<(String, u64, Value)>> = const { RefCell::new(None) };
}

fn empty_snapshot() -> Value {
    json!({
        "root": "",
        "detectedFrameworks": [],
        "connectedSources": [],
        "mappers": [],
        "xmlMappers": [],
        "entities": [],
        "tables": [],
        "issues": [],
        "templates": [],
        "defaultFramework": "auto",
        "defaultDialect": "mysql",
    })
}

fn linked_xml(mapper: &MapperFile) -> Option<&MapperXml> {
    mapper
        .xml
        .as_ref()
        .filter(|xml| xml.namespace.as_deref() == Some(&mapper.java.fqn))
}

fn range_json(text: &str, start: usize, end: usize) -> Value {
    let range = crate::text::range(text, start, end);
    json!({
        "start": {"line": range.start.line, "character": range.start.character},
        "end": {"line": range.end.line, "character": range.end.character},
    })
}

fn issue_json(
    path: &str,
    text: &str,
    start: usize,
    end: usize,
    severity: &str,
    code: &str,
    message: &str,
) -> Value {
    let range = range_json(text, start, end);
    json!({
        "path": path,
        "line": range["start"]["line"],
        "range": range,
        "severity": severity,
        "code": code,
        "message": message,
    })
}

fn node_body<'a>(source: &'a str, node: &XmlNode) -> &'a str {
    let Some(open_end) = opening_tag_end(source, node.start) else {
        return "";
    };
    let Some(close_start) = source[open_end..node.end]
        .rfind("</")
        .map(|offset| open_end + offset)
    else {
        return "";
    };
    &source[open_end..close_start]
}

fn opening_tag_end(source: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, ch) in source[start..].char_indices() {
        match quote {
            Some(expected) if ch == expected => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(start + offset + 1),
            None => {}
        }
    }
    None
}

fn dialect_of(driver: &str) -> &'static str {
    let driver = driver.to_ascii_lowercase();
    if driver.contains("oracle") {
        "oracle"
    } else if driver.contains("postgres") {
        "postgresql"
    } else if driver.contains("sqlserver") || driver.contains("mssql") {
        "sqlserver"
    } else {
        "mysql"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::views::{ViewEvent, Views};

    fn rpc(mock: &MockHost, id: u64, method: &str, params: Value) -> Value {
        let mut view = PanelView;
        let event = ViewEvent::Message(
            json!({"op": "rpc", "id": id, "method": method, "params": params}).to_string(),
        );
        let ctx = mock.invocation();
        view.handle("mybatis", event, &ctx).unwrap();
        let messages = mock.view_messages();
        let last = messages
            .iter()
            .rev()
            .find(|(name, _)| name == "mybatis")
            .expect("应回写 RPC 结果");
        let parsed: Value = serde_json::from_str(&last.1).unwrap();
        assert_eq!(parsed["ok"], true, "RPC {method} 失败: {parsed}");
        parsed["data"].clone()
    }

    #[test]
    fn wrapper_rpc_returns_chains_and_renders_with_toggles() {
        let mock = MockHost::install();
        mock.add_file(
            "/project/src/main/java/com/example/validate/UserAccount.java",
            r#"package com.example.validate;

import com.baomidou.mybatisplus.annotation.TableField;
import com.baomidou.mybatisplus.annotation.TableId;
import com.baomidou.mybatisplus.annotation.TableName;

@TableName("user_account")
public class UserAccount {
    @TableId("id")
    private Long id;
    @TableField("user_id")
    private String userId;
    private String username;
    @TableField("real_name")
    private String realName;
    private String role;
    @TableField("user_type")
    private String userType;
}
"#,
        );
        let service = r#"package com.example.validate;

import com.baomidou.mybatisplus.core.conditions.query.LambdaQueryWrapper;
import com.baomidou.mybatisplus.core.toolkit.Wrappers;

public class UserQueryService {
    public void list(String username, boolean onlyAdmin) {
        LambdaQueryWrapper<UserAccount> wrapper = Wrappers.lambdaQuery();
        wrapper.select(UserAccount::getId, UserAccount::getUserId, UserAccount::getUsername,
                       UserAccount::getRealName, UserAccount::getRole, UserAccount::getUserType)
               .eq(onlyAdmin, UserAccount::getRole, "ADMIN")
               .like(StringUtils.isNotBlank(username), UserAccount::getUsername, username)
               .orderByAsc(UserAccount::getId)
               .last("LIMIT 10");
        userMapper.selectList(wrapper);
    }
}
"#;
        mock.open_editor(
            "/project/src/main/java/com/example/validate/UserQueryService.java",
            "java",
            service,
            &[],
        );
        let analysis = rpc(&mock, 1, "wrapperChains", json!({}));
        let chains = analysis["chains"].as_array().unwrap();
        assert_eq!(chains.len(), 1);
        let chain = &chains[0];
        assert_eq!(chain["entity"], "UserAccount");
        assert_eq!(chain["kind"], "select");
        assert_eq!(chain["toggles"].as_array().unwrap().len(), 2);
        assert_eq!(
            analysis["entities"]["UserAccount"]["columns"][1]["column"],
            "user_id"
        );

        let rendered = rpc(
            &mock,
            2,
            "renderWrapper",
            json!({"chain": chain, "disabled": []}),
        );
        let sql = rendered["sql"].as_str().unwrap();
        assert!(
            sql.starts_with(
                "SELECT id, user_id, username, real_name, role, user_type\nFROM user_account"
            ),
            "SQL: {sql}"
        );
        assert!(sql.contains("role = ?"));
        assert!(sql.contains("username LIKE ?"));
        assert!(sql.ends_with("ORDER BY id ASC\nLIMIT 10"));
        assert_eq!(rendered["params"].as_array().unwrap().len(), 2);

        let toggles: Vec<String> = chain["toggles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect();
        let disabled = rpc(
            &mock,
            3,
            "renderWrapper",
            json!({"chain": chain, "disabled": toggles}),
        );
        let sql = disabled["sql"].as_str().unwrap();
        assert!(!sql.contains("WHERE"), "关闭所有开关后不应有条件: {sql}");
    }

    #[test]
    fn sql_log_rpc_reports_errors_and_formats() {
        let mock = MockHost::install();
        let log = concat!(
            "Hibernate: select * from t_order where id = ? and status = ?\n",
            "binding parameter [1] as [BIGINT] - [42]\n",
            "binding parameter [2] as [VARCHAR] - [PAID]\n",
            "==>  Preparing: UPDATE t_order SET status = ? WHERE id = ?\n",
            "==> Parameters: only_one(String)\n",
        );
        let result = rpc(
            &mock,
            1,
            "convertSqlLog",
            json!({"log": log, "ignoredTables": ""}),
        );
        assert_eq!(result["entries"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["entries"][0]["executableSql"],
            "select * from t_order where id = 42 and status = 'PAID'"
        );
        assert_eq!(result["entries"][0]["format"], "hibernate");
        let errors = result["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].as_str().unwrap().contains("第 2 条"));
    }

    #[test]
    fn snapshot_lists_mapper_statements_and_is_stable() {
        let mock = MockHost::install();
        mock.add_file(
            "src/main/java/example/UserMapper.java",
            "package example; @Mapper interface UserMapper { void find(); }",
        );
        mock.add_file(
            "src/main/resources/mapper/UserMapper.xml",
            "<mapper namespace=\"example.UserMapper\"><select id=\"find\">select 1</select></mapper>",
        );
        answer_searches(
            &mock,
            vec![(
                "src/main/resources/mapper/UserMapper.xml".into(),
                "<mapper namespace=\"example.UserMapper\">".into(),
            )],
        );
        let ctx = mock.invocation();
        let snapshot = build_snapshot(&ctx, false);
        assert_eq!(snapshot["mappers"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["xmlMappers"][0]["statements"][0]["id"], "find");
        let again = build_snapshot(&ctx, false);
        assert_eq!(snapshot, again, "同一 generation 应复用缓存结果");
        let refreshed = build_snapshot(&ctx, true);
        assert_eq!(refreshed["mappers"].as_array().unwrap().len(), 1);
    }

    /// 宿主按文件内容回答 namespace 搜索，并数出搜了几次。
    fn answer_searches(
        mock: &MockHost,
        files: Vec<(String, String)>,
    ) -> std::rc::Rc<std::cell::Cell<usize>> {
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let searches = count.clone();
        mock.on_search(move |query, _| {
            searches.set(searches.get() + 1);
            let needle = if query.regex {
                "namespace="
            } else {
                &query.pattern
            };
            let matches = files.iter().filter_map(|(path, text)| {
                let line = text.lines().find(|line| line.contains(needle))?;
                Some(openidea_plugin::TextMatch {
                    location: openidea_plugin::Location {
                        path: path.clone(),
                        range: Default::default(),
                    },
                    line: line.to_owned(),
                })
            });
            Ok(openidea_plugin::TextSearch {
                matches: matches.collect(),
                limit_hit: false,
            })
        });
        count
    }

    #[test]
    fn snapshot_searches_once_however_many_mappers() {
        let mock = MockHost::install();
        mock.set_project_root(Some("/many"));
        let mut xmls = Vec::new();
        for i in 0..300 {
            let java =
                format!("package a;\n@Mapper\npublic interface T{i}Mapper {{ void find(); }}");
            mock.add_file(&format!("/many/java/T{i}Mapper.java"), &java);
            // 文件名和接口名不同，只能靠 namespace 关联。
            let path = format!("/many/xml/t{i}.xml");
            let xml = format!(
                "<mapper namespace=\"a.T{i}Mapper\"><select id=\"find\">select 1</select></mapper>"
            );
            mock.add_file(&path, &xml);
            xmls.push((path, xml));
        }
        let searches = answer_searches(&mock, xmls);
        let snapshot = build_snapshot(&mock.invocation(), true);
        assert_eq!(snapshot["mappers"].as_array().unwrap().len(), 300);
        assert_eq!(snapshot["xmlMappers"].as_array().unwrap().len(), 300);
        assert_eq!(searches.get(), 1);
    }

    #[test]
    fn interpolation_issue_points_at_the_placeholder_next_to_chinese_text() {
        let mock = MockHost::install();
        mock.set_project_root(Some("/zh"));
        mock.add_file(
            "/zh/UserMapper.java",
            "package a;\n@Mapper\npublic interface UserMapper { void find(); }",
        );
        let xml = "<mapper namespace=\"a.UserMapper\">\n<select id=\"find\">\n select 1 -- 之后按后台排序\n order by ${sort} -- 排序后\n</select></mapper>";
        mock.add_file("/zh/User.xml", xml);
        answer_searches(&mock, vec![("/zh/User.xml".into(), xml.into())]);
        let snapshot = build_snapshot(&mock.invocation(), true);
        let issues = snapshot["issues"].as_array().unwrap();
        let issue = issues.iter().find(|i| i["code"] == "MB105").unwrap();
        assert_eq!(issue["range"]["start"], json!({"line": 3, "character": 10}));
        assert_eq!(issue["range"]["end"], json!({"line": 3, "character": 17}));
    }
}
