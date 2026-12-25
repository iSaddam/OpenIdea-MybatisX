//! 项目级 MyBatis 关联：Mapper 接口与 XML 的互相查找、实体属性解析。
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use openidea_plugin::{ConnectedDataSource, Location, Project, TextQuery};

use crate::java::{JavaType, Method, Param, parse_java};
use crate::xml::{MapperXml, parse_mapper};

#[derive(Clone, Debug)]
pub struct MapperFile {
    pub java_path: String,
    /// Java 原文，用于把解析得到的字节偏移转换成页面需要的行列。
    pub java_text: String,
    pub java: JavaType,
    pub xml_path: Option<String>,
    pub xml: Option<MapperXml>,
    /// XML 原文，用于把语句偏移换算成行号。
    #[allow(dead_code)]
    pub xml_text: String,
}

impl MapperFile {
    /// 语句在 XML 中的行号。
    #[allow(dead_code)]
    pub fn statement_line(&self, id: &str) -> Option<u32> {
        let xml = self.xml.as_ref()?;
        let stmt = xml.statement(id)?;
        Some(crate::text::line_of(&self.xml_text, stmt.start))
    }
}

/// 当前工程可用的数据源。
///
/// OpenIDEA 某些版本已经建立数据库连接，但插件 API 的
/// `connected_data_sources` 仍返回空列表。此时回退读取 `.openidea` 中的
/// 非敏感配置，至少让代码生成能够发起连接并读取表结构；密码不在该文件里。
pub fn connected_data_sources(project: &Project) -> Vec<ConnectedDataSource> {
    let sources = project.connected_data_sources().unwrap_or_default();
    if !sources.is_empty() {
        return sources;
    }
    let Ok(text) = project.read_file(".openidea/data-sources.toml") else {
        return Vec::new();
    };
    parse_data_sources(&text)
}

fn parse_data_sources(text: &str) -> Vec<ConnectedDataSource> {
    let mut sources = Vec::new();
    let mut current = ConnectedDataSource::default();
    for line in text.lines() {
        let line = line.trim();
        if line == "[[data-source]]" {
            push_source(&mut sources, std::mem::take(&mut current));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = toml_string(value.trim());
        match key.trim() {
            "id" => current.source_id = value,
            "name" => current.name = value,
            "driver" => current.driver = value,
            "database" => current.database = (!value.is_empty()).then_some(value),
            _ => {}
        }
    }
    push_source(&mut sources, current);
    sources
}

fn push_source(sources: &mut Vec<ConnectedDataSource>, source: ConnectedDataSource) {
    // 自定义 JDBC（例如达梦）不在宿主数据库 API 的支持范围内，避免给出必然失败的选项。
    if !source.source_id.is_empty()
        && matches!(
            source.driver.to_ascii_lowercase().as_str(),
            "mysql"
                | "mariadb"
                | "postgres"
                | "postgresql"
                | "oracle"
                | "sqlserver"
                | "clickhouse"
                | "sqlite"
        )
    {
        sources.push(source);
    }
}

fn toml_string(value: &str) -> String {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(value)
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

/// 读取一个 Mapper 接口及其 XML。
pub fn load_mapper(
    project: &Project,
    java_path: &str,
    xmls: &BTreeMap<String, String>,
) -> Option<MapperFile> {
    let java_text = project.read_file(java_path).ok()?;
    let java = parse_java(&java_text)?;
    if !java.is_mapper() {
        return None;
    }
    let linked = xmls.get(&java.fqn);
    // namespace 写错时按同名文件找，供检查提示；此时不算关联上。
    let path = linked.or_else(|| {
        let suffix = format!("/{}.xml", java.name);
        xmls.values().find(|path| path.ends_with(&suffix))
    });
    let xml_text = path
        .and_then(|path| project.read_file(path).ok())
        .unwrap_or_default();
    let xml = parse_mapper(&xml_text);
    let xml_path = linked.filter(|_| xml.is_some()).cloned();
    Some(MapperFile {
        java_path: java_path.to_owned(),
        java_text,
        java,
        xml_path,
        xml,
        xml_text,
    })
}

/// 项目里全部 Mapper XML：namespace → 文件。
///
/// 只搜一次。逐个 Mapper 去搜时，每个约 20 ms，几百个就超过宿主给一次调用的 5 秒。
pub fn mapper_xmls(project: &Project) -> BTreeMap<String, String> {
    let query = TextQuery {
        pattern: r#"namespace\s*=\s*["'][\w.$]+["']"#.into(),
        regex: true,
        case_sensitive: true,
        whole_word: false,
        include: vec!["*.xml".into()],
        exclude: vec![],
    };
    let mut found = project
        .search_text(&query, 10_000)
        .map(|found| found.matches)
        .unwrap_or_default();
    found.sort_by(|a, b| a.location.path.cmp(&b.location.path));
    let mut out = BTreeMap::new();
    for hit in found {
        let path = hit.location.path;
        // `<cache-ref namespace="…">` 指的是别的 Mapper；构建产物是源文件的副本。
        if hit.line.contains("cache-ref") || path.contains("/target/") || path.contains("/build/") {
            continue;
        }
        let namespace = hit
            .line
            .split("namespace")
            .nth(1)
            .and_then(|rest| rest.split(['"', '\'']).nth(1));
        if let Some(namespace) = namespace {
            out.entry(namespace.to_owned()).or_insert(path);
        }
    }
    out
}

/// 按 namespace 找 Mapper 接口。
pub fn find_java_by_namespace(project: &Project, namespace: &str) -> Option<(String, String)> {
    let simple = namespace.rsplit('.').next().unwrap_or(namespace);
    let paths = project.find_files(&format!("**/{simple}.java"), 10).ok()?;
    for path in paths {
        let Ok(text) = project.read_file(&path) else {
            continue;
        };
        if let Some(ty) = parse_java(&text)
            && ty.fqn == namespace
        {
            return Some((path, text));
        }
    }
    None
}

/// 按简单类名找 Java 类型。
pub fn find_java_by_name(project: &Project, name: &str) -> Option<(String, JavaType)> {
    let simple = name.rsplit('.').next().unwrap_or(name);
    let paths = project.find_files(&format!("**/{simple}.java"), 10).ok()?;
    for path in paths {
        let Ok(text) = project.read_file(&path) else {
            continue;
        };
        if let Some(ty) = parse_java(&text)
            && ty.name == simple
        {
            return Some((path, ty));
        }
    }
    None
}

/// 短名可能重名：用 package 校验全限定名，保留全部项目内候选交给宿主选择。
pub fn class_locations(project: &Project, name: &str, xml_path: &str) -> Vec<Location> {
    let short = name.rsplit('.').next().unwrap_or(name);
    if short.is_empty() {
        return Vec::new();
    }
    // 优先借助宿主的符号索引收窄候选，避免每次定义查询扫描全部 Java 文件。
    let mut paths: Vec<String> = project
        .symbols(short, 100)
        .unwrap_or_default()
        .into_iter()
        .filter(|symbol| {
            symbol.name == short
                && matches!(
                    symbol.kind.as_str(),
                    "class" | "interface" | "enum" | "record"
                )
        })
        .map(|symbol| symbol.location.path)
        .collect();
    paths.extend(
        project
            .find_files(&format!("**/{short}.java"), 100)
            .unwrap_or_default(),
    );
    paths.sort();
    paths.dedup();
    paths.sort_by_key(|path| {
        let xml_dir = xml_path.rsplit_once('/').map_or("", |(dir, _)| dir);
        (!path.starts_with(xml_dir), path.len())
    });
    paths
        .into_iter()
        .filter_map(|path| {
            let source = project.read_file(&path).ok()?;
            let java = parse_java(&source)?;
            if java.name != short || (name.contains('.') && java.fqn != name) {
                return None;
            }
            Some(Location {
                path,
                range: crate::text::range(&source, java.name_start, java.name_end),
            })
        })
        .collect()
}

/// 找 Mapper 对应的 XML：先按接口名，再按 namespace 校验。
pub fn find_xml(project: &Project, java: &JavaType) -> (Option<String>, Option<MapperXml>) {
    // 定义跳转只有 50ms 软超时：先用宿主索引按 namespace 定位 XML，避免逐个读全量 XML。
    let candidates = xml_candidates(project, java);
    let mut fallback = None;
    for path in candidates {
        let Ok(text) = project.read_file(&path) else {
            continue;
        };
        let Some(xml) = parse_mapper(&text) else {
            continue;
        };
        if xml.namespace.as_deref() == Some(java.fqn.as_str()) {
            return (Some(path), Some(xml));
        }
        if fallback.is_none() {
            fallback = Some((path, xml));
        }
    }
    (None, fallback.map(|(_, xml)| xml))
}

/// 候选的 Mapper XML 路径：优先索引搜 namespace，其次按接口名找同名文件。
fn xml_candidates(project: &Project, java: &JavaType) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // 宿主索引里直接搜 namespace，命中即文件路径。
    let query = TextQuery {
        pattern: format!("\"{}\"", java.fqn),
        regex: false,
        case_sensitive: true,
        whole_word: false,
        include: vec!["*.xml".into()],
        exclude: vec![],
    };
    if let Ok(found) = project.search_text(&query, 20) {
        for m in found.matches {
            out.push(m.location.path);
        }
    }
    // 同名的 XML 也可能是目标（namespace 写法不同或索引未收录）。
    if let Ok(paths) = project.find_files(&format!("**/{}.xml", java.name), 20) {
        out.extend(paths);
    }
    out.sort();
    out.dedup();
    out
}

/// 找 Mapper 接口对应的实体类（优先 BaseMapper<T> 声明的 T）。
pub fn entity_for_mapper(project: &Project, java: &JavaType) -> Option<JavaType> {
    let name = java.base_mapper_entity.as_ref()?;
    find_java_by_name(project, name).map(|(_, t)| t)
}

/// 扫描项目中的 Mapper 接口（用于工具窗口）。
pub fn scan_mappers(project: &Project, limit: u32) -> Vec<MapperFile> {
    let mut paths = project
        .find_files("**/*Mapper.java", limit)
        .unwrap_or_default();
    paths.sort();
    let xmls = mapper_xmls(project);
    let mut out = Vec::new();
    for path in paths {
        if let Some(mapper) = load_mapper(project, &path, &xmls) {
            out.push(mapper);
        }
    }
    out
}

/// 项目里的 Java 类名（按文件名的简单类名去重），用于 `resultType` 等补全。
///
/// 结果按项目 generation 缓存：补全在编辑路径上，不能每次都遍历全部 Java 文件。
pub fn project_class_names(project: &Project) -> Vec<String> {
    /// 项目根路径 + generation + 类名列表；路径必须参与键，不同项目的 generation 会重复。
    type ClassNameCache = Mutex<Option<(String, u64, Vec<String>)>>;
    static CACHE: OnceLock<ClassNameCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let generation = project.generation().unwrap_or(0);
    let root = project.root().unwrap_or_default();
    if let Ok(guard) = cache.lock()
        && let Some((cached_root, cached_generation, names)) = guard.as_ref()
        && cached_root == &root
        && *cached_generation == generation
    {
        return names.clone();
    }
    let mut names = BTreeSet::new();
    if let Ok(paths) = project.find_files("**/*.java", 400) {
        for path in paths {
            let Some(name) = path
                .rsplit('/')
                .next()
                .and_then(|f| f.strip_suffix(".java"))
            else {
                continue;
            };
            if !name.is_empty() {
                names.insert(name.to_owned());
            }
        }
    }
    let names: Vec<String> = names.into_iter().collect();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((root, generation, names.clone()));
    }
    names
}

/// 解析 `#{...}` / `${...}` 表达式指向的 Java 字段。
pub fn resolve_property(
    project: &Project,
    method: &Method,
    expr: &str,
) -> Option<(String, usize, usize)> {
    let expr = expr.trim();
    if expr.is_empty() || matches!(expr, "_parameter" | "value" | "parameter") {
        return None;
    }
    let mut parts = expr.split('.');
    let head = parts.next()?;
    let mut current: Option<JavaType> = None;
    let mut rest: Vec<&str> = parts.collect();
    if let Some(param) = method.params.iter().find(|p| p.name == head) {
        if rest.is_empty() {
            return Some((String::new(), param.name_start, param.name_end));
        }
        current = resolve_param_type(project, param);
    } else if method.params.len() == 1 {
        let param = &method.params[0];
        if let Some(ty) = resolve_param_type(project, param) {
            current = Some(ty);
            rest.insert(0, head);
        } else {
            return Some((String::new(), param.name_start, param.name_end));
        }
    } else if let Some(param) = method.params.iter().find(|p| {
        p.annotation("Param")
            .and_then(|a| a.value())
            .is_some_and(|v| v == head)
    }) {
        if rest.is_empty() {
            return Some((String::new(), param.name_start, param.name_end));
        }
        current = resolve_param_type(project, param);
    }
    let mut ty = current?;
    for (index, part) in rest.iter().enumerate() {
        let field = ty.fields.iter().find(|f| f.name == *part)?;
        if index + 1 == rest.len() {
            let (path, _) = find_java_by_name(project, &ty.name)?;
            return Some((path, field.name_start, field.name_end));
        }
        ty = find_java_by_name(project, &field.ty).map(|(_, t)| t)?;
    }
    None
}

/// 参数类型对应的实体（排除集合、Map、基本类型）。
pub fn resolve_param_type(project: &Project, param: &Param) -> Option<JavaType> {
    let ty = base_type(&param.ty);
    if ty.is_empty() || is_scalar(ty) || ty == "Object" {
        return None;
    }
    find_java_by_name(project, ty).map(|(_, t)| t)
}

pub fn base_type(ty: &str) -> &str {
    let ty = ty.trim();
    let ty = ty.strip_prefix("final ").unwrap_or(ty);
    let head = ty.split('<').next().unwrap_or(ty);
    let head = head.split('[').next().unwrap_or(head);
    head.rsplit('.').next().unwrap_or(head).trim()
}

pub fn is_scalar(ty: &str) -> bool {
    matches!(
        ty,
        "String"
            | "Integer"
            | "int"
            | "Long"
            | "long"
            | "Short"
            | "short"
            | "Byte"
            | "byte"
            | "Double"
            | "double"
            | "Float"
            | "float"
            | "Boolean"
            | "boolean"
            | "BigDecimal"
            | "Date"
            | "LocalDate"
            | "LocalDateTime"
            | "LocalTime"
            | "Timestamp"
            | "Character"
            | "char"
    )
}

/// 实体对应表名：优先 @TableName，否则按类名转下划线。
pub fn table_of(entity: &JavaType, prefix: &str) -> String {
    if let Some(name) = entity.table_name() {
        return name;
    }
    let name = crate::text::camel_to_snake(&entity.name);
    for p in prefix.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(rest) = name.strip_prefix(p) {
            return rest.to_owned();
        }
    }
    name
}

/// 主键字段：@TableId 优先，其次 id。
pub fn id_field(entity: &JavaType) -> Option<&crate::java::Field> {
    entity
        .fields
        .iter()
        .find(|f| f.annotation("TableId").is_some())
        .or_else(|| entity.fields.iter().find(|f| f.name == "id"))
        .or_else(|| entity.fields.first())
}

#[cfg(test)]
mod tests {
    use super::parse_data_sources;

    #[test]
    fn parses_data_sources_driver_case_insensitively() {
        let toml = concat!(
            "[[data-source]]\n",
            "id = \"s1\"\n",
            "name = \"mssql-dev\"\n",
            "driver = \"sqlServer\"\n",
            "database = \"app\"\n",
        );
        let sources = parse_data_sources(toml);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].source_id, "s1");
        assert_eq!(sources[0].driver, "sqlServer");
    }
}
