//! 项目级 MyBatis 关联：Mapper 接口与 XML 的互相查找、实体属性解析。
use openidea_plugin::{Location, Project, TextQuery};

use crate::java::{JavaType, Method, Param, parse_java};
use crate::xml::{MapperXml, parse_mapper};

#[derive(Clone, Debug)]
pub struct MapperFile {
    pub java_path: String,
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

/// 读取一个 Mapper 接口及其 XML。
pub fn load_mapper(project: &Project, java_path: &str) -> Option<MapperFile> {
    let java_text = project.read_file(java_path).ok()?;
    let java = parse_java(&java_text)?;
    if !java.is_mapper() {
        return None;
    }
    let (xml_path, xml) = find_xml(project, &java);
    let xml_text = xml_path
        .as_ref()
        .and_then(|p| project.read_file(p).ok())
        .unwrap_or_default();
    Some(MapperFile {
        java_path: java_path.to_owned(),
        java,
        xml_path,
        xml,
        xml_text,
    })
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
    let mut candidates = Vec::new();
    for glob in [format!("**/{}.xml", java.name), "**/*.xml".to_owned()] {
        if let Ok(paths) = project.find_files(&glob, 400) {
            candidates.extend(paths);
        }
        if !candidates.is_empty()
            && glob.starts_with("**/")
            && glob.ends_with(&format!("{}.xml", java.name))
        {
            break;
        }
    }
    candidates.sort();
    candidates.dedup();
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
    let mut out = Vec::new();
    for path in paths {
        if let Some(mapper) = load_mapper(project, &path) {
            out.push(mapper);
        }
    }
    out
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

/// 项目里是否像 MyBatis 项目（用于视图空状态）。
pub fn looks_like_mybatis(project: &Project) -> bool {
    if project.exists("pom.xml").unwrap_or(false) || project.exists("build.gradle").unwrap_or(false)
    {
        let query = TextQuery {
            pattern: "org.mybatis".into(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            include: vec!["pom.xml".into(), "build.gradle*".into()],
            exclude: vec![],
        };
        if project
            .search_text(&query, 1)
            .map(|r| !r.matches.is_empty())
            .unwrap_or(false)
        {
            return true;
        }
    }
    !project
        .find_files("**/*Mapper.java", 1)
        .unwrap_or_default()
        .is_empty()
}
