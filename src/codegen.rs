//! 代码生成：Mapper XML、SQL 语句、@Param、MyBatis-Plus CRUD、数据库代码。
use openidea_plugin::{DatabaseColumn, Error, Invocation, Project, TextEdit, host};

use crate::java::{JavaType, Method, parse_java};
use crate::naming::{Op, parse_method_name, where_clause};
use crate::project::{find_xml, id_field, table_of};
use crate::text::{camel_to_snake, snake_to_camel};
use crate::xml::property_to_column;

#[derive(Clone, Debug)]
pub struct GenSettings {
    pub mapper_dir: String,
    pub base_package: String,
    pub author: String,
    pub lombok: bool,
    pub comments: bool,
    pub entity_suffix: String,
    pub table_prefix: String,
    pub logic_delete: String,
}

impl GenSettings {
    pub fn load() -> Self {
        let mapper_dir = host::setting_string("mapperXmlDir").unwrap_or_default();
        let base_package = host::setting_string("basePackage")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "com.example".into());
        Self {
            mapper_dir: if mapper_dir.trim().is_empty() {
                "src/main/resources/mapper".into()
            } else {
                mapper_dir
            },
            base_package,
            author: host::setting_string("author").unwrap_or_default(),
            lombok: host::setting_bool("useLombok").unwrap_or(true),
            comments: host::setting_bool("generateComments").unwrap_or(true),
            entity_suffix: host::setting_string("entitySuffix").unwrap_or_default(),
            table_prefix: host::setting_string("tablePrefix").unwrap_or_default(),
            logic_delete: host::setting_string("logicDeleteColumn").unwrap_or_default(),
        }
    }
}

/// 生成 Mapper XML；已存在时返回已有路径，不覆盖。
pub fn ensure_mapper_xml(
    project: &Project,
    java_path: &str,
    java: &JavaType,
) -> Result<String, Error> {
    if let (Some(path), Some(_)) = find_xml(project, java) {
        return Ok(path);
    }
    let settings = GenSettings::load();
    let path = if settings.mapper_dir.trim().is_empty() {
        let dir = java_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        format!("{dir}/{}.xml", java.name)
    } else {
        format!(
            "{}/{}.xml",
            settings.mapper_dir.trim_end_matches('/'),
            java.name
        )
    };
    let entity = crate::project::entity_for_mapper(project, java);
    let body = mapper_xml_body(java, entity.as_ref());
    project.write_file(&path, &body)?;
    Ok(path)
}

pub fn mapper_xml_body(java: &JavaType, entity: Option<&JavaType>) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE mapper PUBLIC \"-//mybatis.org//DTD Mapper 3.0//EN\" \"https://mybatis.org/dtd/mybatis-3-mapper.dtd\">\n");
    out.push_str(&format!("<mapper namespace=\"{}\">\n", java.fqn));
    // 有实体类型时先生成 resultMap，语句才能把列映射回属性。
    if let Some(result_map) = result_map_block(entity) {
        out.push_str(&result_map);
    }
    for method in java
        .methods
        .iter()
        .filter(|m| m.is_abstract() && m.sql_annotation().is_none())
    {
        let tag = statement_tag(&method.name);
        let parsed = parse_method_name(&method.name);
        let result = method.return_type.trim();
        let result_type = if result.is_empty() || result == "void" {
            String::new()
        } else {
            format!(" resultType=\"{result}\"")
        };
        if let Some(parsed) = parsed {
            let sql = statement_sql_for(&parsed);
            out.push_str(&format!(
                "\n    <{tag} id=\"{}\"{result_type}>\n",
                method.name
            ));
            out.push_str(&format!("        {sql}\n"));
            out.push_str(&format!("    </{tag}>\n"));
        } else {
            out.push_str(&format!(
                "\n    <{tag} id=\"{}\"{result_type}>\n",
                method.name
            ));
            out.push_str("        <!-- TODO: 补充 SQL -->\n");
            out.push_str(&format!("    </{tag}>\n"));
        }
    }
    out.push_str("\n</mapper>\n");
    out
}

/// 按实体字段生成 `<resultMap>`，列名按驼峰转下划线。
fn result_map_block(entity: Option<&JavaType>) -> Option<String> {
    let entity = entity?;
    let type_name = entity.fqn.clone();
    let mut out = String::new();
    out.push_str("\n    <resultMap id=\"BaseResultMap\" type=\"");
    out.push_str(&type_name);
    out.push_str("\">\n");
    for field in &entity.fields {
        let column = property_to_column(&field.name);
        out.push_str(&format!(
            "        <result column=\"{column}\" property=\"{}\"/>\n",
            field.name
        ));
    }
    out.push_str("    </resultMap>\n");
    Some(out)
}

fn statement_tag(name: &str) -> &'static str {
    match parse_method_name(name).map(|p| p.action) {
        Some(a) if a == "insert" => "insert",
        Some(a) if a == "update" => "update",
        Some(a) if a == "delete" => "delete",
        _ => "select",
    }
}

fn statement_sql_for(parsed: &crate::naming::ParsedName) -> String {
    let table = "table_name";
    match parsed.action.as_str() {
        "update" => {
            let sets = parsed
                .conditions
                .iter()
                .filter(|c| c.op == Op::Eq)
                .map(|c| format!("{} = #{{{}}}", c.column, c.property))
                .collect::<Vec<_>>()
                .join(",\n            ");
            format!(
                "UPDATE {table}\n        SET {}\n        {}",
                if sets.is_empty() {
                    "updated_at = NOW()"
                } else {
                    &sets
                },
                where_clause(parsed).trim_start()
            )
        }
        "delete" => format!("DELETE FROM {table}{}", where_clause(parsed)),
        "insert" => format!(
            "INSERT INTO {table}\n        ({})\n        VALUES ({})",
            "columns", "values"
        ),
        _ => format!(
            "SELECT *\n        FROM {table}{}{}",
            where_clause(parsed),
            crate::naming::order_clause(parsed)
        ),
    }
}

/// 生成单条语句 XML 片段。
pub fn statement_snippet(java: &JavaType, method: &Method, entity: Option<&JavaType>) -> String {
    let tag = statement_tag(&method.name);
    let parsed = parse_method_name(&method.name);
    let table = entity
        .map(|e| table_of(e, ""))
        .unwrap_or_else(|| camel_to_snake(&java.name));
    let sql = match parsed {
        Some(parsed) => match parsed.action.as_str() {
            "update" => {
                let sets = entity
                    .map(|e| {
                        e.fields
                            .iter()
                            .filter(|f| !parsed.conditions.iter().any(|c| c.property == f.name))
                            .map(|f| format!("{} = #{{{}}}", camel_to_snake(&f.name), f.name))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                format!(
                    "UPDATE {table}\n        SET {}\n        {}",
                    if sets.is_empty() {
                        "updated_at = NOW()".to_owned()
                    } else {
                        sets.join(",\n            ")
                    },
                    where_clause(&parsed).trim_start()
                )
            }
            "delete" => format!("DELETE FROM {table}{}", where_clause(&parsed)),
            "insert" => {
                let cols = entity
                    .map(|e| {
                        e.fields
                            .iter()
                            .map(|f| camel_to_snake(&f.name))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let vals = entity
                    .map(|e| {
                        e.fields
                            .iter()
                            .map(|f| format!("#{{{}}}", f.name))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                format!(
                    "INSERT INTO {table}\n        ({})\n        VALUES ({})",
                    cols.join(", "),
                    vals.join(", ")
                )
            }
            _ => format!(
                "SELECT {}\n        FROM {table}{}{}",
                if parsed.action == "count" {
                    "COUNT(*)"
                } else {
                    "*"
                },
                where_clause(&parsed),
                crate::naming::order_clause(&parsed)
            ),
        },
        None => "/* TODO: 补充 SQL */".into(),
    };
    let result = if method.return_type.is_empty() || method.return_type == "void" {
        String::new()
    } else {
        format!(" resultType=\"{}\"", method.return_type)
    };
    format!(
        "\n    <{tag} id=\"{}\"{result}>\n        {sql}\n    </{tag}>\n",
        method.name
    )
}

/// 在 Mapper XML 末尾插入一条语句。
pub fn add_statement(project: &Project, xml_path: &str, snippet: &str) -> Result<(), Error> {
    let text = project.read_file(xml_path)?;
    let Some(at) = text.rfind("</mapper>") else {
        return Err(Error::Invalid("找不到 </mapper>".into()));
    };
    let mut out = text[..at].trim_end().to_owned();
    out.push('\n');
    out.push_str(snippet);
    out.push('\n');
    out.push_str(&text[at..]);
    project.write_file(xml_path, &out)
}

/// 生成 @Param 注解编辑。
pub fn param_edits(doc_text: &str, method: &Method) -> Vec<TextEdit> {
    let mut edits = Vec::new();
    for param in &method.params {
        if param.has_annotation("Param") {
            continue;
        }
        let insert = format!("@Param(\"{}\") ", param.name);
        edits.push(TextEdit {
            range: crate::text::range(doc_text, param.start, param.start),
            text: insert,
        });
    }
    edits
}

/// 生成 MyBatis-Plus CRUD 方法文本。
pub fn crud_methods(entity: &JavaType) -> String {
    let name = &entity.name;
    // 主键字段决定按主键查询/更新/删除方法的参数名，@TableId 优先。
    let id = id_field(entity)
        .map(|f| f.name.clone())
        .unwrap_or_else(|| "id".to_owned());
    let mut out = String::new();
    out.push_str(&format!("\n    /** 按条件查询 {} 列表 */\n", name));
    out.push_str(&format!(
        "    List<{name}> selectList(Wrapper<{name}> wrapper);\n"
    ));
    out.push_str(&format!("\n    /** 分页查询 {} */\n", name));
    out.push_str(&format!(
        "    IPage<{name}> selectPage(IPage<{name}> page, Wrapper<{name}> wrapper);\n"
    ));
    out.push_str(&format!("\n    /** 按主键查询 {} */\n", name));
    out.push_str(&format!("    {name} selectById(Serializable {id});\n"));
    out.push_str(&format!("\n    /** 按主键更新 {} */\n", name));
    out.push_str(&format!("    int updateById({name} {name});\n"));
    out.push_str(&format!("\n    /** 按主键删除 {} */\n", name));
    out.push_str(&format!("    int deleteById(Serializable {id});\n"));
    out.push_str(&format!("\n    /** 按主键批量删除 {} */\n", name));
    out.push_str("    int deleteBatchIds(Collection<?> idList);\n");
    out
}

/// 数据库表生成实体源码。
pub fn entity_source(
    table: &str,
    columns: &[DatabaseColumn],
    settings: &GenSettings,
) -> (String, String) {
    let mut class_name = snake_to_camel(strip_prefix(table, &settings.table_prefix), true);
    if !settings.entity_suffix.is_empty() {
        class_name.push_str(&settings.entity_suffix);
    }
    let mut out = String::new();
    out.push_str(&format!("package {}.entity;\n\n", settings.base_package));
    out.push_str("import com.baomidou.mybatisplus.annotation.IdType;\n");
    out.push_str("import com.baomidou.mybatisplus.annotation.TableId;\n");
    out.push_str("import com.baomidou.mybatisplus.annotation.TableName;\n");
    if !settings.logic_delete.is_empty() && columns.iter().any(|c| c.name == settings.logic_delete)
    {
        out.push_str("import com.baomidou.mybatisplus.annotation.TableLogic;\n");
    }
    if columns
        .iter()
        .any(|c| c.data_type.to_ascii_lowercase().contains("date"))
    {
        out.push_str("import java.time.LocalDateTime;\n");
    }
    if columns
        .iter()
        .any(|c| c.data_type.to_ascii_lowercase().contains("decimal"))
    {
        out.push_str("import java.math.BigDecimal;\n");
    }
    if settings.lombok {
        out.push_str("import lombok.Data;\n");
    }
    out.push('\n');
    if settings.comments {
        out.push_str("/**\n * 数据表 ");
        out.push_str(table);
        out.push_str(" 对应的实体。\n");
        if !settings.author.is_empty() {
            out.push_str(&format!(" *\n * @author {}\n", settings.author));
        }
        out.push_str(" */\n");
    }
    if settings.lombok {
        out.push_str("@Data\n");
    }
    out.push_str(&format!("@TableName(\"{table}\")\n"));
    out.push_str(&format!("public class {class_name} {{\n"));
    for column in columns {
        if settings.comments
            && let Some(comment) = column.comment.as_deref().filter(|c| !c.trim().is_empty())
        {
            out.push_str(&format!("    /** {} */\n", comment.trim()));
        }
        if column.primary_key {
            out.push_str("    @TableId(type = IdType.AUTO)\n");
        }
        if column.name == settings.logic_delete && !settings.logic_delete.is_empty() {
            out.push_str("    @TableLogic\n");
        }
        let ty = java_type(&column.data_type);
        out.push_str(&format!(
            "    private {ty} {};\n\n",
            snake_to_camel(&column.name, false)
        ));
    }
    out.push_str("}\n");
    (class_name, out)
}

fn strip_prefix<'a>(name: &'a str, prefixes: &str) -> &'a str {
    for prefix in prefixes.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(rest) = name.strip_prefix(prefix) {
            return rest;
        }
    }
    name
}

fn java_type(db: &str) -> &'static str {
    let ty = db.to_ascii_lowercase();
    if ty.contains("bigint") {
        "Long"
    } else if ty.contains("int") || ty.contains("smallint") || ty.contains("tinyint") {
        "Integer"
    } else if ty.contains("decimal") || ty.contains("numeric") || ty.contains("money") {
        "BigDecimal"
    } else if ty.contains("date") || ty.contains("time") {
        "LocalDateTime"
    } else if ty.contains("bool") || ty.contains("bit") {
        "Boolean"
    } else if ty.contains("double") || ty.contains("float") || ty.contains("real") {
        "Double"
    } else {
        "String"
    }
}

/// 生成 Mapper 接口源码。
pub fn mapper_source(class_name: &str, entity: &str, settings: &GenSettings) -> String {
    format!(
        "package {}.mapper;\n\nimport com.baomidou.mybatisplus.core.mapper.BaseMapper;\nimport {}.entity.{};\nimport org.apache.ibatis.annotations.Mapper;\n\n/**\n * {} 数据访问接口。\n */\n@Mapper\npublic interface {}Mapper extends BaseMapper<{}> {{\n}}\n",
        settings.base_package, settings.base_package, entity, entity, class_name, entity
    )
}

pub fn service_source(class_name: &str, entity: &str, settings: &GenSettings) -> String {
    format!(
        "package {}.service;\n\nimport com.baomidou.mybatisplus.extension.service.IService;\nimport {}.entity.{};\n\n/**\n * {} 业务接口。\n */\npublic interface {}Service extends IService<{}> {{\n}}\n",
        settings.base_package, settings.base_package, entity, entity, class_name, entity
    )
}

pub fn service_impl_source(class_name: &str, entity: &str, settings: &GenSettings) -> String {
    format!(
        "package {}.service.impl;\n\nimport com.baomidou.mybatisplus.extension.service.impl.ServiceImpl;\nimport {}.entity.{};\nimport {}.mapper.{}Mapper;\nimport {}.service.{}Service;\nimport org.springframework.stereotype.Service;\n\n/**\n * {} 业务实现。\n */\n@Service\npublic class {}ServiceImpl extends ServiceImpl<{}Mapper, {}> implements {}Service {{\n}}\n",
        settings.base_package,
        settings.base_package,
        entity,
        settings.base_package,
        class_name,
        settings.base_package,
        class_name,
        entity,
        class_name,
        class_name,
        entity,
        class_name
    )
}

pub fn controller_source(class_name: &str, entity: &str, settings: &GenSettings) -> String {
    let route = camel_to_snake(class_name);
    format!(
        "package {}.controller;\n\nimport {}.entity.{};\nimport {}.service.{}Service;\nimport org.springframework.web.bind.annotation.*;\n\n/**\n * {} 接口。\n */\n@RestController\n@RequestMapping(\"/{route}\")\npublic class {}Controller {{\n\n    private final {}Service service;\n\n    public {}Controller({}Service service) {{\n        this.service = service;\n    }}\n\n    @GetMapping(\"/{{id}}\")\n    public {} getById(@PathVariable Long id) {{\n        return service.getById(id);\n    }}\n}}\n",
        settings.base_package,
        settings.base_package,
        entity,
        settings.base_package,
        class_name,
        entity,
        class_name,
        class_name,
        class_name,
        class_name,
        entity
    )
}

pub fn write_new(project: &Project, path: &str, text: &str) -> Result<(), Error> {
    if project.exists(path)? {
        return Err(Error::Invalid(format!("文件已存在：{path}")));
    }
    project.write_file(path, text)
}

/// 从数据库生成一套代码，返回生成的文件列表。
pub fn generate_from_table(
    project: &Project,
    table: &str,
    columns: &[DatabaseColumn],
    settings: &GenSettings,
) -> Result<Vec<String>, Error> {
    let (class_name, entity) = entity_source(table, columns, settings);
    let entity_path = format!(
        "src/main/java/{}/entity/{}.java",
        settings.base_package.replace('.', "/"),
        class_name
    );
    let mapper_path = format!(
        "src/main/java/{}/mapper/{}Mapper.java",
        settings.base_package.replace('.', "/"),
        class_name
    );
    let xml_path = format!(
        "{}/{}.xml",
        settings.mapper_dir.trim_end_matches('/'),
        class_name
    );
    let service_path = format!(
        "src/main/java/{}/service/{}Service.java",
        settings.base_package.replace('.', "/"),
        class_name
    );
    let impl_path = format!(
        "src/main/java/{}/service/impl/{}ServiceImpl.java",
        settings.base_package.replace('.', "/"),
        class_name
    );
    let controller_path = format!(
        "src/main/java/{}/controller/{}Controller.java",
        settings.base_package.replace('.', "/"),
        class_name
    );
    write_new(project, &entity_path, &entity)?;
    write_new(
        project,
        &mapper_path,
        &mapper_source(&class_name, &class_name, settings),
    )?;
    write_new(
        project,
        &xml_path,
        &format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE mapper PUBLIC \"-//mybatis.org//DTD Mapper 3.0//EN\" \"https://mybatis.org/dtd/mybatis-3-mapper.dtd\">\n<mapper namespace=\"{}.mapper.{}Mapper\">\n\n</mapper>\n",
            settings.base_package, class_name
        ),
    )?;
    write_new(
        project,
        &service_path,
        &service_source(&class_name, &class_name, settings),
    )?;
    write_new(
        project,
        &impl_path,
        &service_impl_source(&class_name, &class_name, settings),
    )?;
    write_new(
        project,
        &controller_path,
        &controller_source(&class_name, &class_name, settings),
    )?;
    Ok(vec![
        entity_path,
        mapper_path,
        xml_path,
        service_path,
        impl_path,
        controller_path,
    ])
}

/// 从上下文取 Mapper 并补齐 XML。
pub fn generate_statement_command(ctx: &Invocation) -> Result<String, Error> {
    let editor = ctx
        .editor()
        .ok_or_else(|| Error::Invalid("请先打开 Mapper 接口".into()))?;
    let doc = editor.document()?;
    let java =
        parse_java(&doc.text).ok_or_else(|| Error::Invalid("当前文件不是 Java 类型".into()))?;
    if !java.is_mapper() {
        return Err(Error::Invalid("当前文件不是 Mapper 接口".into()));
    }
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let selections = editor.selections()?;
    let byte = selections
        .first()
        .and_then(|r| crate::text::byte_at(&doc.text, r.start))
        .unwrap_or(0);
    let method = java
        .methods
        .iter()
        .find(|m| byte >= m.start && byte <= m.end)
        .or_else(|| java.methods.iter().find(|m| m.is_abstract()))
        .ok_or_else(|| Error::Invalid("光标不在 Mapper 方法内".into()))?;
    let entity = java
        .base_mapper_entity
        .as_deref()
        .and_then(|name| crate::project::find_java_by_name(&project, name))
        .map(|(_, t)| t);
    let xml_path = ensure_mapper_xml(&project, &editor.path(), &java)?;
    let text = project.read_file(&xml_path)?;
    if crate::xml::parse_mapper(&text)
        .and_then(|x| x.statement(&method.name).map(|_| ()))
        .is_some()
    {
        host::open_location(&xml_path, 0, 0)?;
        return Ok(format!("语句已存在：{}", method.name));
    }
    let snippet = statement_snippet(&java, method, entity.as_ref());
    add_statement(&project, &xml_path, &snippet)?;
    host::open_location(&xml_path, 0, 0)?;
    Ok(format!("已生成语句：{}", method.name))
}

pub fn generate_param_command(ctx: &Invocation) -> Result<String, Error> {
    let editor = ctx
        .editor()
        .ok_or_else(|| Error::Invalid("请先打开 Mapper 接口".into()))?;
    let doc = editor.document()?;
    let java =
        parse_java(&doc.text).ok_or_else(|| Error::Invalid("当前文件不是 Java 类型".into()))?;
    let selections = editor.selections()?;
    let byte = selections
        .first()
        .and_then(|r| crate::text::byte_at(&doc.text, r.start))
        .unwrap_or(0);
    let method = java
        .methods
        .iter()
        .find(|m| byte >= m.start && byte <= m.end)
        .ok_or_else(|| Error::Invalid("光标不在方法内".into()))?;
    let edits = param_edits(&doc.text, method);
    if edits.is_empty() {
        return Ok("所有参数都已有 @Param".into());
    }
    editor.apply_edits(doc.version, &edits)?;
    Ok(format!("已为 {} 个参数生成 @Param", edits.len()))
}

pub fn generate_crud_command(ctx: &Invocation) -> Result<String, Error> {
    let editor = ctx
        .editor()
        .ok_or_else(|| Error::Invalid("请先打开 Mapper 接口".into()))?;
    let doc = editor.document()?;
    let java =
        parse_java(&doc.text).ok_or_else(|| Error::Invalid("当前文件不是 Java 类型".into()))?;
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let entity_name = java
        .base_mapper_entity
        .clone()
        .ok_or_else(|| Error::Invalid("Mapper 未继承 BaseMapper<T>".into()))?;
    let entity = crate::project::entity_for_mapper(&project, &java)
        .ok_or_else(|| Error::Invalid(format!("找不到实体 {entity_name}")))?;
    let insert_at = java.body_end;
    let text = crud_methods(&entity);
    editor.apply_edits(
        doc.version,
        &[TextEdit {
            range: crate::text::range(&doc.text, insert_at, insert_at),
            text,
        }],
    )?;
    Ok("已生成 MyBatis-Plus CRUD 方法".into())
}
