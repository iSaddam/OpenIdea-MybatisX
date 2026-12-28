//! Mapper XML SQL 执行：读取项目配置、建立插件数据源并执行当前语句。
use std::collections::{BTreeMap, BTreeSet};

use openidea_plugin::{
    ConnectedDataSource, Error, Invocation, NotificationLevel, PluginDataSource, host,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::sql_preview::{SqlDialect, render_with_mapper_for_dialect};
use crate::xml::{MapperXml, XmlNode, param_refs, parse_mapper};

#[derive(Clone, Debug)]
struct SqlConfig {
    path: String,
    source: PluginDataSource,
    password: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SqlParamType {
    String,
    Array,
}

impl SqlParamType {
    fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Array => "array",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SqlParamSpec {
    name: String,
    default_type: SqlParamType,
}

/// 等待表单提交的 SQL 运行请求。
pub struct PendingSqlRun {
    source: String,
    mapper: MapperXml,
    statement: XmlNode,
    configs: Vec<SqlConfig>,
    params: Vec<SqlParamSpec>,
}

impl PendingSqlRun {
    pub fn has_parameters(&self) -> bool {
        !self.params.is_empty()
    }
}

pub struct SqlExecution {
    pub message: String,
    pub payload: Value,
}

/// 从当前 XML 光标或行号槽参数中准备 Mapper 语句，统一交由运行配置弹窗确认后执行。
pub fn start_at_caret(ctx: &Invocation, argument: Option<&str>) -> Result<PendingSqlRun, Error> {
    let editor = ctx
        .editor()
        .ok_or_else(|| Error::Invalid("请先打开 Mapper XML".into()))?;
    if editor.language() != "xml" {
        return Err(Error::Invalid("请在 Mapper XML 语句中运行此命令".into()));
    }
    let doc = editor.document()?;
    let mapper = parse_mapper(&doc.text).ok_or_else(|| Error::Invalid("不是 Mapper XML".into()))?;
    let statement = select_statement(&doc.text, &mapper, editor.selections()?, argument)?;
    ensure_safe_statement(&doc.text, &mapper, statement)?;
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;

    let params = collect_statement_params(&doc.text, &mapper, statement);
    let configs = discover_configs(&project)?;
    ensure_configs(&configs)?;
    Ok(PendingSqlRun {
        source: doc.text.clone(),
        mapper: mapper.clone(),
        statement: statement.clone(),
        configs,
        params,
    })
}

/// 生成参数表单初始化数据，默认选中排序后的第一个配置。
pub fn dialog_payload(pending: &PendingSqlRun) -> Value {
    json!({
        "op": "init",
        "statementId": pending.statement.attr_value("id").unwrap_or("SQL"),
        "statementTag": pending.statement.tag.to_ascii_lowercase(),
        "sqlPreview": statement_sql_preview(&pending.source, &pending.statement),
        "params": pending.params.iter().map(|param| json!({
            "name": param.name,
            "type": param.default_type.as_str(),
            "value": "",
        })).collect::<Vec<_>>(),
        "configs": pending.configs.iter().enumerate().map(|(index, config)| json!({
            "path": config.path,
            "name": config.source.name,
            "driver": config.source.driver,
            "host": config.source.host,
            "port": config.source.port,
            "database": config.source.database,
            "default": index == 0,
        })).collect::<Vec<_>>(),
    })
}

/// 提取语句内部 SQL 文本并去除公共缩进，用于弹窗只读预览。
fn statement_sql_preview(source: &str, statement: &XmlNode) -> String {
    let raw = source.get(statement.start..statement.end).unwrap_or("");
    let inner = raw
        .find('>')
        .map(|open_end| &raw[open_end + 1..])
        .unwrap_or(raw);
    let inner = inner
        .rfind("</")
        .map(|close_start| &inner[..close_start])
        .unwrap_or(inner);
    let lines: Vec<&str> = inner.lines().collect();
    let first = lines.iter().position(|line| !line.trim().is_empty());
    let last = lines.iter().rposition(|line| !line.trim().is_empty());
    let (Some(first), Some(last)) = (first, last) else {
        return String::new();
    };
    let slice = &lines[first..=last];
    let min_indent = slice
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    slice
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                ""
            } else {
                line.get(min_indent..).unwrap_or(line).trim_end()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 使用网页表单提交的参数和配置文件执行 SQL。
pub fn execute_pending(
    ctx: &Invocation,
    pending: &PendingSqlRun,
    config_path: &str,
    fields: &Value,
) -> Result<SqlExecution, Error> {
    ensure_safe_statement(&pending.source, &pending.mapper, &pending.statement)?;
    let config = pending
        .configs
        .iter()
        .find(|config| config.path == config_path)
        .ok_or_else(|| Error::Invalid("请选择有效的 SQL 连接配置文件".into()))?;
    let params = form_parameters(&pending.params, fields)?;
    let dialect = SqlDialect::from_driver(&config.source.driver);
    let sql = render_with_mapper_for_dialect(
        &pending.source,
        &pending.mapper,
        &pending.statement,
        &params,
        dialect,
    )?;
    ensure_readonly_query(&sql, dialect)?;
    execute_rendered(ctx, &pending.statement, &sql, config)
}

/// 校验语句标签为 `<select>` 且自身及 `<include>` 片段不包含 `${}` 文本直拼占位符。
fn ensure_safe_statement(
    source: &str,
    mapper: &MapperXml,
    statement: &XmlNode,
) -> Result<(), Error> {
    if !statement.tag.eq_ignore_ascii_case("select") {
        return Err(Error::Invalid(
            "当前语句不支持运行，仅支持执行 SELECT 查询语句".into(),
        ));
    }
    ensure_no_raw_interpolation(source, mapper, statement, 0)
}

/// 递归检查语句与 `<include>` 片段中是否存在 `${}`，阻止任意文本拼接注入。
fn ensure_no_raw_interpolation(
    source: &str,
    mapper: &MapperXml,
    node: &XmlNode,
    depth: usize,
) -> Result<(), Error> {
    if depth > 16 {
        return Err(Error::Invalid("include 嵌套超过 16 层".into()));
    }
    if node.tag == "include" {
        for child in &node.children {
            if child.tag == "property"
                && let Some(value) = child.attr_value("value")
                && contains_raw_interpolation(value)
            {
                return Err(Error::Invalid(
                    "安全限制：不支持运行包含 ${} 文本拼接占位符的语句，请改用 #{} 参数占位符"
                        .into(),
                ));
            }
        }
        if let Some(refid) = node.attr_value("refid")
            && let Some(fragment) = mapper
                .fragments
                .iter()
                .find(|fragment| fragment.attr_value("id") == Some(refid))
        {
            ensure_no_raw_interpolation(source, mapper, fragment, depth + 1)?;
        }
        return Ok(());
    }
    if node.self_closing {
        return Ok(());
    }
    let Some((open_end, close_start)) = node_inner_bounds(source, node) else {
        return Ok(());
    };
    let mut cursor = open_end;
    for child in &node.children {
        if child.start < cursor || child.end > close_start {
            continue;
        }
        if contains_raw_interpolation(&strip_xml_comments(&source[cursor..child.start])) {
            return Err(Error::Invalid(
                "安全限制：不支持运行包含 ${} 文本拼接占位符的语句，请改用 #{} 参数占位符".into(),
            ));
        }
        ensure_no_raw_interpolation(source, mapper, child, depth)?;
        cursor = child.end;
    }
    if contains_raw_interpolation(&strip_xml_comments(&source[cursor..close_start])) {
        return Err(Error::Invalid(
            "安全限制：不支持运行包含 ${} 文本拼接占位符的语句，请改用 #{} 参数占位符".into(),
        ));
    }
    Ok(())
}

fn contains_raw_interpolation(text: &str) -> bool {
    text.contains("${")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SqlToken {
    Word(String),
    QuotedIdent,
    StringLiteral,
    Semicolon,
    LParen,
    RParen,
    Dot,
    Other,
}

/// 严格校验渲染后的最终 SQL 为单条只读查询语句，阻止写操作、多语句及行锁子句。
fn ensure_readonly_query(sql: &str, dialect: SqlDialect) -> Result<(), Error> {
    if sql.contains('\0') {
        return Err(Error::Invalid("SQL 不能包含 NUL 字符".into()));
    }
    match dialect {
        // MySQL/MariaDB 的反斜杠转义受 sql_mode 影响，PostgreSQL 受
        // standard_conforming_strings 影响；两种解析都安全时才允许执行。
        SqlDialect::MySql | SqlDialect::Postgres => {
            let escaped = tokenize_sql(sql, dialect, true)?;
            validate_readonly_tokens(&escaped)?;
            let literal = tokenize_sql(sql, dialect, false)?;
            validate_readonly_tokens(&literal)?;
        }
        SqlDialect::ClickHouse => {
            let tokens = tokenize_sql(sql, dialect, true)?;
            validate_readonly_tokens(&tokens)?;
        }
        _ => {
            let tokens = tokenize_sql(sql, dialect, false)?;
            validate_readonly_tokens(&tokens)?;
        }
    }
    Ok(())
}

fn validate_readonly_tokens(tokens: &[SqlToken]) -> Result<(), Error> {
    let mut tokens = tokens.to_vec();
    if matches!(tokens.last(), Some(SqlToken::Semicolon)) {
        tokens.pop();
    }
    if tokens.is_empty() {
        return Err(Error::Invalid("SQL 语句为空".into()));
    }
    if tokens.contains(&SqlToken::Semicolon) {
        return Err(Error::Invalid(
            "安全限制：仅允许执行单条只读查询，不支持多语句 SQL".into(),
        ));
    }
    let first_non_paren = tokens
        .iter()
        .find(|token| !matches!(token, SqlToken::LParen));
    let Some(SqlToken::Word(leading)) = first_non_paren else {
        return Err(Error::Invalid(
            "安全限制：仅允许执行 SELECT / WITH 只读查询语句".into(),
        ));
    };
    if !matches!(leading.as_str(), "SELECT" | "WITH") {
        return Err(Error::Invalid(format!(
            "安全限制：仅允许执行 SELECT / WITH 只读查询，已拒绝 {leading} 语句"
        )));
    }
    if leading == "WITH"
        && !tokens
            .iter()
            .any(|token| matches!(token, SqlToken::Word(w) if w == "SELECT"))
    {
        return Err(Error::Invalid(
            "安全限制：WITH 查询必须包含只读 SELECT 语句".into(),
        ));
    }
    for (index, token) in tokens.iter().enumerate() {
        let SqlToken::Word(word) = token else {
            continue;
        };
        let prev = index.checked_sub(1).and_then(|i| tokens.get(i));
        if matches!(prev, Some(SqlToken::Dot)) {
            continue;
        }
        let next = tokens.get(index + 1);
        match word.as_str() {
            "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "UPSERT" | "CREATE" | "ALTER" | "DROP"
            | "RENAME" | "GRANT" | "REVOKE" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "CALL"
            | "EXEC" | "EXECUTE" | "COPY" | "LOAD" | "IMPORT" | "PRAGMA" | "VACUUM" | "ATTACH"
            | "DETACH" | "INTO" | "OUTFILE" | "DUMPFILE" | "LOCK" | "UNLOCK" => {
                return Err(Error::Invalid(format!(
                    "安全限制：只读查询中禁止使用 {word} 关键字"
                )));
            }
            "SET" => {
                // 允许 CAST(... AS CHAR CHARACTER SET utf8mb4) 中的字符集声明。
                if !matches!(prev, Some(SqlToken::Word(prev_word)) if prev_word == "CHARACTER") {
                    return Err(Error::Invalid(
                        "安全限制：只读查询中禁止使用 SET 关键字".into(),
                    ));
                }
            }
            "REPLACE" | "TRUNCATE" => {
                // 允许标量函数调用 REPLACE(...) / TRUNCATE(...)，拦截写操作语句。
                if !matches!(next, Some(SqlToken::LParen)) {
                    return Err(Error::Invalid(format!(
                        "安全限制：只读查询中禁止使用 {word} 语句"
                    )));
                }
            }
            "FOR" => {
                let next2 = tokens.get(index + 2);
                let next3 = tokens.get(index + 3);
                let is_row_lock = matches!(
                    next,
                    Some(SqlToken::Word(w)) if matches!(w.as_str(), "UPDATE" | "SHARE")
                ) || (matches!(next, Some(SqlToken::Word(w)) if w == "KEY")
                    && matches!(next2, Some(SqlToken::Word(w)) if w == "SHARE"))
                    || (matches!(next, Some(SqlToken::Word(w)) if w == "NO")
                        && matches!(next2, Some(SqlToken::Word(w)) if w == "KEY")
                        && matches!(next3, Some(SqlToken::Word(w)) if w == "UPDATE"));
                if is_row_lock {
                    return Err(Error::Invalid(
                        "安全限制：不支持执行带行锁子句（FOR UPDATE / FOR SHARE）的查询".into(),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// 扫描 SQL 词法单元；字符串、标识符和注释均按目标方言解析。
fn tokenize_sql(
    sql: &str,
    dialect: SqlDialect,
    backslash_escapes: bool,
) -> Result<Vec<SqlToken>, Error> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let ch = sql[i..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if sql[i..].starts_with("--") && is_line_comment_start(dialect, bytes.get(i + 2).copied()) {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if matches!(dialect, SqlDialect::MySql | SqlDialect::ClickHouse) && ch == '#' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if dialect == SqlDialect::ClickHouse && sql[i..].starts_with("//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if sql[i..].starts_with("/*") {
            if dialect == SqlDialect::MySql
                && (sql[i + 2..].starts_with('!')
                    || sql[i + 2..].starts_with("M!")
                    || sql[i + 2..].starts_with("m!"))
            {
                return Err(Error::Invalid(
                    "安全限制：不支持包含可执行条件注释 /*! ... */ 或 /*M! ... */ 的 SQL".into(),
                ));
            }
            let nested = matches!(
                dialect,
                SqlDialect::Postgres | SqlDialect::SqlServer | SqlDialect::ClickHouse
            );
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if nested && sql[i..].starts_with("/*") {
                    depth += 1;
                    i += 2;
                } else if sql[i..].starts_with("*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += sql[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
            if depth > 0 {
                return Err(Error::Invalid("SQL 块注释未闭合".into()));
            }
            continue;
        }

        // 先处理带前缀的字符串，避免 E'...'、U&'...'、q'[...]' 被误拆成标识符和普通引号。
        if let Some((end, token)) = consume_prefixed_string(sql, i, dialect, backslash_escapes)? {
            i = end;
            tokens.push(token);
            continue;
        }
        if ch == '$'
            && matches!(dialect, SqlDialect::Postgres | SqlDialect::ClickHouse)
            && let Some(end) = consume_dollar_quote(sql, i, dialect == SqlDialect::Postgres)?
        {
            i = end;
            tokens.push(SqlToken::StringLiteral);
            continue;
        }
        if ch == '\'' {
            let allow_backslash = backslash_escapes
                && matches!(
                    dialect,
                    SqlDialect::MySql | SqlDialect::Postgres | SqlDialect::ClickHouse
                );
            i = consume_quoted(
                sql,
                i,
                b'\'',
                true,
                allow_backslash,
                "SQL 字符串字面量未闭合",
            )?;
            tokens.push(SqlToken::StringLiteral);
            continue;
        }
        if ch == '"' {
            let allow_backslash = dialect == SqlDialect::ClickHouse;
            i = consume_quoted(sql, i, b'"', true, allow_backslash, "SQL 引号标识符未闭合")?;
            tokens.push(SqlToken::QuotedIdent);
            continue;
        }
        if ch == '`'
            && matches!(
                dialect,
                SqlDialect::MySql | SqlDialect::Sqlite | SqlDialect::ClickHouse
            )
        {
            let allow_backslash = dialect == SqlDialect::ClickHouse;
            i = consume_quoted(
                sql,
                i,
                b'`',
                true,
                allow_backslash,
                "SQL 反引号标识符未闭合",
            )?;
            tokens.push(SqlToken::QuotedIdent);
            continue;
        }
        if ch == '[' && matches!(dialect, SqlDialect::Sqlite | SqlDialect::SqlServer) {
            let allow_double = dialect == SqlDialect::SqlServer;
            i = consume_bracket(sql, i, allow_double)?;
            tokens.push(SqlToken::QuotedIdent);
            continue;
        }
        match ch {
            ';' => {
                tokens.push(SqlToken::Semicolon);
                i += 1;
            }
            '(' => {
                tokens.push(SqlToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(SqlToken::RParen);
                i += 1;
            }
            '.' => {
                tokens.push(SqlToken::Dot);
                i += 1;
            }
            _ if ch.is_ascii_alphabetic() || ch == '_' => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                tokens.push(SqlToken::Word(sql[start..i].to_ascii_uppercase()));
            }
            _ => {
                tokens.push(SqlToken::Other);
                i += ch.len_utf8();
            }
        }
    }
    Ok(tokens)
}

fn is_line_comment_start(dialect: SqlDialect, next: Option<u8>) -> bool {
    if dialect != SqlDialect::MySql {
        return true;
    }
    // MySQL 的 -- 注释要求第二个连字符后是空白或控制字符，否则只是两个减号。
    next.is_none_or(|byte| byte <= 0x20 || byte == 0x7f)
}

fn consume_prefixed_string(
    sql: &str,
    start: usize,
    dialect: SqlDialect,
    backslash_escapes: bool,
) -> Result<Option<(usize, SqlToken)>, Error> {
    let rest = &sql[start..];
    match dialect {
        SqlDialect::Postgres => {
            if starts_with_ignore_ascii_case(rest, "u&'") {
                return consume_quoted(
                    sql,
                    start + 2,
                    b'\'',
                    true,
                    false,
                    "SQL 字符串字面量未闭合",
                )
                .map(|end| Some((end, SqlToken::StringLiteral)));
            }
            if starts_with_ignore_ascii_case(rest, "e'") {
                return consume_quoted(sql, start + 1, b'\'', true, true, "SQL 字符串字面量未闭合")
                    .map(|end| Some((end, SqlToken::StringLiteral)));
            }
            if ["n'", "b'", "x'"]
                .iter()
                .any(|prefix| starts_with_ignore_ascii_case(rest, prefix))
            {
                return consume_quoted(
                    sql,
                    start + 1,
                    b'\'',
                    true,
                    false,
                    "SQL 字符串字面量未闭合",
                )
                .map(|end| Some((end, SqlToken::StringLiteral)));
            }
        }
        SqlDialect::MySql => {
            if starts_with_ignore_ascii_case(rest, "n'") {
                return consume_quoted(
                    sql,
                    start + 1,
                    b'\'',
                    true,
                    backslash_escapes,
                    "SQL 字符串字面量未闭合",
                )
                .map(|end| Some((end, SqlToken::StringLiteral)));
            }
        }
        SqlDialect::SqlServer | SqlDialect::Oracle => {
            if starts_with_ignore_ascii_case(rest, "n'") {
                return consume_quoted(
                    sql,
                    start + 1,
                    b'\'',
                    true,
                    false,
                    "SQL 字符串字面量未闭合",
                )
                .map(|end| Some((end, SqlToken::StringLiteral)));
            }
            if dialect == SqlDialect::Oracle
                && (starts_with_ignore_ascii_case(rest, "q'")
                    || starts_with_ignore_ascii_case(rest, "nq'"))
            {
                let prefix_len = if starts_with_ignore_ascii_case(rest, "nq'") {
                    3
                } else {
                    2
                };
                return consume_oracle_q_quote(sql, start + prefix_len)
                    .map(|end| Some((end, SqlToken::StringLiteral)));
            }
        }
        _ => {}
    }
    Ok(None)
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn consume_quoted(
    sql: &str,
    start: usize,
    quote: u8,
    allow_double: bool,
    allow_backslash: bool,
    unclosed_message: &str,
) -> Result<usize, Error> {
    let bytes = sql.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let byte = bytes[i];
        if allow_backslash && byte == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return Err(Error::Invalid(unclosed_message.into()));
            }
            i += sql[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if byte == quote {
            if allow_double && bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return Ok(i + 1);
        }
        i += sql[i..].chars().next().map_or(1, char::len_utf8);
    }
    Err(Error::Invalid(unclosed_message.into()))
}

fn consume_bracket(sql: &str, start: usize, allow_double: bool) -> Result<usize, Error> {
    let bytes = sql.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b']' {
            if allow_double && bytes.get(i + 1) == Some(&b']') {
                i += 2;
                continue;
            }
            return Ok(i + 1);
        }
        i += sql[i..].chars().next().map_or(1, char::len_utf8);
    }
    Err(Error::Invalid("SQL 方括号标识符未闭合".into()))
}

fn consume_oracle_q_quote(sql: &str, delimiter_start: usize) -> Result<usize, Error> {
    let bytes = sql.as_bytes();
    let Some(&delimiter) = bytes.get(delimiter_start) else {
        return Err(Error::Invalid("Oracle q-quote 字符串未闭合".into()));
    };
    if delimiter > 0x7f {
        return Err(Error::Invalid("Oracle q-quote 仅支持 ASCII 分隔符".into()));
    }
    let closing = match delimiter {
        b'[' => b']',
        b'{' => b'}',
        b'(' => b')',
        b'<' => b'>',
        b'\'' => return Err(Error::Invalid("Oracle q-quote 分隔符无效".into())),
        _ => delimiter,
    };
    let mut i = delimiter_start + 1;
    while i < bytes.len() {
        if bytes[i] == closing && bytes.get(i + 1) == Some(&b'\'') {
            return Ok(i + 2);
        }
        i += sql[i..].chars().next().map_or(1, char::len_utf8);
    }
    Err(Error::Invalid("Oracle q-quote 字符串未闭合".into()))
}

/// 识别 PostgreSQL/ClickHouse 的 dollar-quoted 字符串起始标记（`$$` 或 `$tag$`）。
fn dollar_quote_tag_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'$') {
        return None;
    }
    if bytes.get(1) == Some(&b'$') {
        return Some(2);
    }
    let second = *bytes.get(1)?;
    if !(second.is_ascii_alphabetic() || second == b'_') {
        return None;
    }
    let mut idx = 2;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if byte == b'$' {
            return Some(idx + 1);
        }
        if !(byte.is_ascii_alphanumeric() || byte == b'_') {
            return None;
        }
        idx += 1;
    }
    None
}

fn consume_dollar_quote(
    sql: &str,
    start: usize,
    require_closing: bool,
) -> Result<Option<usize>, Error> {
    let Some(tag_len) = dollar_quote_tag_len(&sql[start..]) else {
        return Ok(None);
    };
    let tag = &sql[start..start + tag_len];
    let content_start = start + tag_len;
    if let Some(relative_end) = sql[content_start..].find(tag) {
        return Ok(Some(content_start + relative_end + tag_len));
    }
    if require_closing {
        return Err(Error::Invalid("SQL 美元引号字符串未闭合".into()));
    }
    Ok(None)
}

/// 将网页表单字段转换为 MyBatis 求值上下文，并支持点号嵌套参数与 JSON 数组。
fn form_parameters(params: &[SqlParamSpec], fields: &Value) -> Result<Value, Error> {
    if params.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let fields = fields
        .as_object()
        .ok_or_else(|| Error::Invalid("SQL 参数表单格式错误".into()))?;
    let mut root = Map::new();
    for spec in params {
        let name = &spec.name;
        let field = fields
            .get(name)
            .and_then(Value::as_object)
            .ok_or_else(|| Error::Invalid(format!("缺少参数：{name}")))?;
        let kind = field
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(spec.default_type.as_str());
        let raw = field.get("value").and_then(Value::as_str).unwrap_or("");
        let value = match kind {
            "number" => {
                let parsed: Value = serde_json::from_str(raw)
                    .map_err(|_| Error::Invalid(format!("参数 {name} 必须是数字")))?;
                if !parsed.is_number() {
                    return Err(Error::Invalid(format!("参数 {name} 必须是数字")));
                }
                parsed
            }
            "boolean" => match raw {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Err(Error::Invalid(format!("参数 {name} 必须是 true 或 false"))),
            },
            "array" => {
                let parsed: Value = serde_json::from_str(raw).map_err(|_| {
                    Error::Invalid(format!("参数 {name} 必须是合法的 JSON 数组，例如 [1, 2]"))
                })?;
                if !parsed.is_array() {
                    return Err(Error::Invalid(format!(
                        "参数 {name} 必须是 JSON 数组，例如 [1, 2]"
                    )));
                }
                parsed
            }
            "null" => Value::Null,
            _ => Value::String(raw.to_owned()),
        };
        insert_parameter(&mut root, name, value)?;
    }
    Ok(Value::Object(root))
}

/// 把点号参数写入嵌套对象，匹配 MyBatis 的 user.name 取值方式。
fn insert_parameter(root: &mut Map<String, Value>, name: &str, value: Value) -> Result<(), Error> {
    let mut parts = name.split('.').peekable();
    let Some(first) = parts.next() else {
        return Err(Error::Invalid("参数名为空".into()));
    };
    if parts.peek().is_none() {
        root.insert(first.to_owned(), value);
        return Ok(());
    }
    let mut current = root;
    let mut key = first;
    while parts.peek().is_some() {
        let entry = current
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        current = entry
            .as_object_mut()
            .ok_or_else(|| Error::Invalid(format!("参数路径冲突：{name}")))?;
        key = parts.next().unwrap();
    }
    current.insert(key.to_owned(), value);
    Ok(())
}

/// 按 AST 作用域收集语句与 `<include>` 片段的外部参数，屏蔽 `<foreach>` 的局部循环变量。
fn collect_statement_params(
    source: &str,
    mapper: &MapperXml,
    statement: &XmlNode,
) -> Vec<SqlParamSpec> {
    let mut params = BTreeMap::new();
    let locals = BTreeSet::new();
    collect_node_params(source, mapper, statement, &locals, 0, &mut params);
    params
        .into_iter()
        .map(|(name, default_type)| SqlParamSpec { name, default_type })
        .collect()
}

fn record_param(
    params: &mut BTreeMap<String, SqlParamType>,
    locals: &BTreeSet<String>,
    name: &str,
    kind: SqlParamType,
) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    let root = name.split('.').next().unwrap_or("");
    if root.is_empty() || locals.contains(root) {
        return;
    }
    params
        .entry(name.to_owned())
        .and_modify(|existing| {
            if kind == SqlParamType::Array {
                *existing = SqlParamType::Array;
            }
        })
        .or_insert(kind);
}

fn collect_node_params(
    source: &str,
    mapper: &MapperXml,
    node: &XmlNode,
    locals: &BTreeSet<String>,
    depth: usize,
    params: &mut BTreeMap<String, SqlParamType>,
) {
    if depth > 16 {
        return;
    }
    if matches!(node.tag.as_str(), "if" | "when")
        && let Some(test) = node.attr_value("test")
    {
        collect_test_names_with_locals(test, locals, params);
    }
    if node.tag == "include" {
        let mut child_locals = locals.clone();
        for child in &node.children {
            if child.tag != "property" {
                continue;
            }
            if let Some(value) = child.attr_value("value") {
                for reference in param_refs(value) {
                    record_param(params, locals, &reference.expr, SqlParamType::String);
                }
            }
            if let Some(name) = child.attr_value("name")
                && !name.trim().is_empty()
            {
                child_locals.insert(name.trim().to_owned());
            }
        }
        if let Some(refid) = node.attr_value("refid")
            && let Some(fragment) = mapper
                .fragments
                .iter()
                .find(|fragment| fragment.attr_value("id") == Some(refid))
        {
            collect_node_params(source, mapper, fragment, &child_locals, depth + 1, params);
        }
        return;
    }
    let mut child_locals = locals.clone();
    if node.tag == "foreach" {
        if let Some(collection) = node.attr_value("collection") {
            record_param(params, locals, collection, SqlParamType::Array);
        }
        let item = node
            .attr_value("item")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("item");
        let index = node
            .attr_value("index")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("index");
        child_locals.insert(item.to_owned());
        child_locals.insert(index.to_owned());
    }
    if node.self_closing {
        return;
    }
    let Some((open_end, close_start)) = node_inner_bounds(source, node) else {
        return;
    };
    let mut cursor = open_end;
    for child in &node.children {
        if child.start < cursor || child.end > close_start {
            continue;
        }
        let text = strip_xml_comments(&source[cursor..child.start]);
        for reference in param_refs(&text) {
            record_param(params, &child_locals, &reference.expr, SqlParamType::String);
        }
        collect_node_params(source, mapper, child, &child_locals, depth, params);
        cursor = child.end;
    }
    let tail = strip_xml_comments(&source[cursor..close_start]);
    for reference in param_refs(&tail) {
        record_param(params, &child_locals, &reference.expr, SqlParamType::String);
    }
}

fn node_inner_bounds(source: &str, node: &XmlNode) -> Option<(usize, usize)> {
    let mut quote = None;
    let mut open_end = None;
    for (offset, ch) in source.get(node.start..node.end)?.char_indices() {
        match quote {
            Some(expected) if ch == expected => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => {
                open_end = Some(node.start + offset + 1);
                break;
            }
            None => {}
        }
    }
    let open_end = open_end?;
    let close_start = source[open_end..node.end]
        .rfind("</")
        .map(|offset| open_end + offset)?;
    Some((open_end, close_start))
}

/// 去除 XML 注释，保留 CDATA 与普通正文内容。
fn strip_xml_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        if let Some(comment) = tail.strip_prefix("<!--") {
            let Some(end) = comment.find("-->") else {
                return out;
            };
            rest = &comment[end + 3..];
        } else if let Some(cdata) = tail.strip_prefix("<![CDATA[") {
            let Some(end) = cdata.find("]]>") else {
                out.push_str(cdata);
                return out;
            };
            out.push_str(&cdata[..end]);
            rest = &cdata[end + 3..];
        } else {
            out.push('<');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// 执行已渲染的 SQL，并返回结果表格所需的数据。
fn execute_rendered(
    ctx: &Invocation,
    statement: &XmlNode,
    sql: &str,
    config: &SqlConfig,
) -> Result<SqlExecution, Error> {
    let project = ctx
        .project()
        .ok_or_else(|| Error::Invalid("没有打开的项目".into()))?;
    let source_id = match connect_config(&project, config) {
        Ok(source_id) => source_id,
        Err(error) => {
            host::notify(
                NotificationLevel::Error,
                "MyBatis SQL 连接失败",
                &error.to_string(),
            );
            return Err(error);
        }
    };
    let result = match project.database_execute_query(&source_id, sql, Some(100)) {
        Ok(result) => result,
        Err(error) => {
            host::notify(
                NotificationLevel::Error,
                "MyBatis SQL 执行失败",
                &error.to_string(),
            );
            return Err(error);
        }
    };
    host::notify(
        NotificationLevel::Info,
        "MyBatis SQL 已执行",
        &format!(
            "返回 {} 行，耗时 {} ms",
            result.rows.len(),
            result.elapsed_ms
        ),
    );
    Ok(SqlExecution {
        message: format!(
            "已执行 {}，耗时 {} ms",
            statement.attr_value("id").unwrap_or("SQL"),
            result.elapsed_ms
        ),
        payload: json!({
            "op": "init",
            "statementId": statement.attr_value("id").unwrap_or("SQL"),
            "config": config.path,
            "sql": sql,
            "elapsedMs": result.elapsed_ms,
            "affected": result.affected,
            "hasMore": result.has_more,
            "columns": result.columns.iter().map(|column| json!({
                "name": column.name,
                "type": column.type_name,
            })).collect::<Vec<_>>(),
            "rows": result.rows,
        }),
    })
}

/// 根据行号槽参数或光标位置定位 Mapper 语句。
fn select_statement<'a>(
    source: &str,
    mapper: &'a MapperXml,
    selections: Vec<openidea_plugin::Range>,
    argument: Option<&str>,
) -> Result<&'a XmlNode, Error> {
    if let Some(id) = argument.filter(|value| !value.is_empty()) {
        return mapper
            .statement(id)
            .ok_or_else(|| Error::Invalid(format!("找不到 SQL 语句：{id}")));
    }
    let caret = selections
        .first()
        .and_then(|selection| crate::text::byte_at(source, selection.start))
        .ok_or_else(|| Error::Invalid("无法定位光标".into()))?;
    mapper
        .statements
        .iter()
        .find(|statement| statement.start <= caret && caret < statement.end)
        .ok_or_else(|| Error::Invalid("请将光标放在 SQL 语句内".into()))
}

/// 从动态标签的 test 表达式收集外部参数路径，跳过字符串字面量与 `.size()` 等方法段。
fn collect_test_names_with_locals(
    expression: &str,
    locals: &BTreeSet<String>,
    params: &mut BTreeMap<String, SqlParamType>,
) {
    let decoded = decode_basic_xml_entities(expression);
    let expr = decoded.as_str();
    let mut i = 0;
    while i < expr.len() {
        let ch = expr[i..].chars().next().unwrap_or(' ');
        if ch == '\'' || ch == '"' {
            let quote = ch;
            i += ch.len_utf8();
            let mut escaped = false;
            while i < expr.len() {
                let next = expr[i..].chars().next().unwrap_or(' ');
                i += next.len_utf8();
                if escaped {
                    escaped = false;
                } else if next == '\\' {
                    escaped = true;
                } else if next == quote {
                    break;
                }
            }
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            let mut end = i;
            while end < expr.len() {
                let c = expr[end..].chars().next().unwrap_or(' ');
                if c.is_alphanumeric() || c == '_' {
                    end += c.len_utf8();
                } else {
                    break;
                }
            }
            let first_word = &expr[start..end];
            if matches!(
                first_word,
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
            ) {
                i = end;
                continue;
            }
            // 方法调用不作为参数路径采集，如 `foo()` 或 `ids.size()`。
            let mut path_end = end;
            let mut cursor = end;
            while expr[cursor..].starts_with('.') {
                let seg_start = cursor + 1;
                let mut seg_end = seg_start;
                while seg_end < expr.len() {
                    let c = expr[seg_end..].chars().next().unwrap_or(' ');
                    if c.is_alphanumeric() || c == '_' {
                        seg_end += c.len_utf8();
                    } else {
                        break;
                    }
                }
                if seg_end == seg_start {
                    break;
                }
                let after_ws = expr[seg_end..].trim_start();
                if after_ws.starts_with('(') {
                    cursor = seg_end;
                    break;
                }
                path_end = seg_end;
                cursor = seg_end;
            }
            if !expr[path_end..].trim_start().starts_with('(') {
                record_param(params, locals, &expr[start..path_end], SqlParamType::String);
            }
            i = cursor;
            continue;
        }
        i += ch.len_utf8();
    }
}

fn decode_basic_xml_entities(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// 校验配置文件列表，生产配置不会进入候选项。
fn ensure_configs(configs: &[SqlConfig]) -> Result<(), Error> {
    if configs.is_empty() {
        return Err(Error::Invalid(
            "没有找到可用的非生产 Spring/MyBatis 数据源配置（不会读取 prod/prd/release/uat 配置）"
                .into(),
        ));
    }
    Ok(())
}

const SOURCE_NAME_PREFIX: &str = "MyBatisX-R / ";
const PRODUCTION_PROFILES: &[&str] = &["prod", "production", "prd", "release", "uat"];
const IGNORED_DIRS: &[&str] = &[
    "target",
    "build",
    "out",
    "node_modules",
    ".git",
    ".gradle",
    ".idea",
    ".openidea",
    "dist",
    "bin",
    ".mvn",
    "coverage",
];

#[derive(Clone, Debug)]
struct ParsedConfigFile {
    path: String,
    directory: String,
    prefix: String,
    profile: Option<String>,
    values: BTreeMap<String, String>,
    production: bool,
}

/// 发现并解析非生产的 Spring/MyBatis 配置，并合并同目录的基础配置与 profile 配置。
fn discover_configs(project: &openidea_plugin::Project) -> Result<Vec<SqlConfig>, Error> {
    let mut paths = Vec::new();
    for pattern in [
        "**/application*.yml",
        "**/application*.yaml",
        "**/application*.properties",
        "**/application*.toml",
        "**/bootstrap*.yml",
        "**/bootstrap*.yaml",
        "**/bootstrap*.properties",
        "**/bootstrap*.toml",
    ] {
        paths.extend(project.find_files(pattern, 200)?);
    }
    paths.sort();
    paths.dedup();

    let mut parsed = Vec::new();
    for path in paths {
        if is_ignored_path(&path) {
            continue;
        }
        let text = project.read_file(&path)?;
        let file = parse_config_file(&path, &text);
        if !file.production {
            parsed.push(file);
        }
    }

    let mut groups: BTreeMap<(String, String), Vec<ParsedConfigFile>> = BTreeMap::new();
    for file in parsed {
        groups
            .entry((file.directory.clone(), file.prefix.clone()))
            .or_default()
            .push(file);
    }

    let mut configs = Vec::new();
    let mut skipped = Vec::new();
    let project_root = project.root().unwrap_or_default();
    for (_, mut files) in groups {
        files.sort_by(|left, right| {
            left.profile
                .is_some()
                .cmp(&right.profile.is_some())
                .then_with(|| left.path.cmp(&right.path))
        });

        let mut base_values = BTreeMap::new();
        let mut base_path = None;
        for file in files.iter().filter(|file| file.profile.is_none()) {
            base_values.extend(file.values.clone());
            if base_path.is_none() {
                base_path = Some(file.path.clone());
            }
        }

        let mut profile_files: BTreeMap<String, Vec<&ParsedConfigFile>> = BTreeMap::new();
        for file in &files {
            if let Some(profile) = &file.profile {
                profile_files.entry(profile.clone()).or_default().push(file);
            }
        }

        let active_profiles = match active_profiles_from_values(&base_values) {
            Ok(profiles) => profiles,
            Err(reason) => {
                skipped.push(reason);
                continue;
            }
        };
        if active_profiles
            .iter()
            .any(|profile| profile_expression_contains_production(profile))
        {
            continue;
        }

        for files in profile_files.values() {
            let mut merged = base_values.clone();
            for file in files {
                merged.extend(file.values.clone());
            }
            let candidate_path = files
                .first()
                .map(|file| file.path.clone())
                .unwrap_or_default();
            let relative_path = relative_path(&candidate_path, &project_root);
            let label = module_qualified_name(&relative_path);
            match build_sql_config(&candidate_path, &relative_path, &merged, &label) {
                Ok(Some(config)) => configs.push(config),
                Ok(None) => {}
                Err(reason) => skipped.push(reason),
            }
        }

        if let Some(base_path) = base_path {
            let relative_path = relative_path(&base_path, &project_root);
            if active_profiles.len() > 1 {
                let mut merged = base_values.clone();
                for profile in &active_profiles {
                    if let Some(files) = profile_files.get(profile) {
                        for file in files {
                            merged.extend(file.values.clone());
                        }
                    }
                }
                let label = format!(
                    "{} ({})",
                    module_qualified_name(&relative_path),
                    active_profiles.join(", ")
                );
                match build_sql_config(&base_path, &relative_path, &merged, &label) {
                    Ok(Some(config)) => configs.push(config),
                    Ok(None) => {}
                    Err(reason) => skipped.push(reason),
                }
            } else if active_profiles.is_empty()
                || !active_profiles
                    .iter()
                    .any(|profile| profile_files.contains_key(profile))
            {
                let label = module_qualified_name(&relative_path);
                match build_sql_config(&base_path, &relative_path, &base_values, &label) {
                    Ok(Some(config)) => configs.push(config),
                    Ok(None) => {}
                    Err(reason) => skipped.push(reason),
                }
            }
        }
    }

    configs.sort_by_key(|config| {
        (
            !config.path.to_ascii_lowercase().contains("dev"),
            config.path.clone(),
        )
    });
    disambiguate_source_names(&mut configs);
    if configs.is_empty() && !skipped.is_empty() {
        return Err(Error::Invalid(format!(
            "没有找到可用的非生产数据源配置：{}",
            skipped.into_iter().take(3).collect::<Vec<_>>().join("；")
        )));
    }
    Ok(configs)
}

/// 当多模块存在同名配置文件时，为重名项补充模块前缀或相对路径，避免数据源名称冲突。
fn disambiguate_source_names(configs: &mut [SqlConfig]) {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for config in configs.iter() {
        *counts.entry(config.source.name.clone()).or_insert(0) += 1;
    }
    let duplicated: BTreeSet<String> = counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(name, _)| name)
        .collect();
    if duplicated.is_empty() {
        return;
    }
    for config in configs.iter_mut() {
        if duplicated.contains(&config.source.name) {
            config.source.name = plugin_source_name(&module_qualified_name(&config.path));
        }
    }
    let mut second_counts: BTreeMap<String, usize> = BTreeMap::new();
    for config in configs.iter() {
        *second_counts.entry(config.source.name.clone()).or_insert(0) += 1;
    }
    for config in configs.iter_mut() {
        if second_counts
            .get(&config.source.name)
            .is_some_and(|count| *count > 1)
        {
            config.source.name = plugin_source_name(&config.path);
        }
    }
}

/// 从路径中提取模块前缀与文件名，例如 `module-a/src/main/resources/application-dev.yml` -> `module-a/application-dev.yml`。
fn module_qualified_name(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let file_name = config_file_name(&normalized);
    if let Some((prefix, _)) = normalized.split_once("/src/") {
        let prefix = prefix.trim_matches('/');
        if !prefix.is_empty() {
            return format!("{prefix}/{file_name}");
        }
        return file_name.to_owned();
    }
    if normalized.starts_with("src/") {
        return file_name.to_owned();
    }
    normalized
}

fn plugin_source_name(label: &str) -> String {
    let mut name = format!("{SOURCE_NAME_PREFIX}{label}");
    if name.len() <= 256 {
        return name;
    }
    let suffix = format!("…{}", short_hash(label));
    let limit = 256usize.saturating_sub(suffix.len());
    let mut end = 0;
    for (index, ch) in name.char_indices() {
        if index + ch.len_utf8() > limit {
            break;
        }
        end = index + ch.len_utf8();
    }
    name.truncate(end);
    name.push_str(&suffix);
    name
}

fn short_hash(text: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:08x}")
}

fn is_ignored_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .any(|part| IGNORED_DIRS.contains(&part.to_ascii_lowercase().as_str()))
}

fn is_production_path(path: &str) -> bool {
    path.replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty())
        .any(path_segment_is_production)
}

fn path_segment_is_production(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "prod" | "production" | "prd" | "release" | "uat"
    ) {
        return true;
    }
    lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|token| matches!(token, "prod" | "production" | "prd" | "uat"))
}

fn profile_expression_contains_production(expression: &str) -> bool {
    let lower = expression.to_ascii_lowercase();
    let mut token = String::new();
    let mut negated = false;
    let mut pending_not = false;
    for ch in lower.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_alphanumeric() {
            if token.is_empty() && pending_not {
                negated = true;
                pending_not = false;
            }
            token.push(ch);
            continue;
        }
        if !token.is_empty() {
            if !negated && PRODUCTION_PROFILES.contains(&token.as_str()) {
                return true;
            }
            token.clear();
            negated = false;
        }
        if ch == '!' {
            pending_not = true;
        } else if !ch.is_whitespace() {
            pending_not = false;
        }
    }
    false
}

#[cfg(test)]
fn parse_config(path: &str, text: &str) -> Option<SqlConfig> {
    let file = parse_config_file(path, text);
    if file.production {
        return None;
    }
    build_sql_config(path, path, &file.values, &module_qualified_name(path))
        .ok()
        .flatten()
}

fn parse_config_file(path: &str, text: &str) -> ParsedConfigFile {
    let directory = normalized_parent(path);
    let file_name = config_file_name(path).to_ascii_lowercase();
    let file_stem = file_name
        .rsplit_once('.')
        .map_or(file_name.as_str(), |(stem, _)| stem);
    let (prefix, profile) = if let Some(rest) = file_stem.strip_prefix("application-") {
        ("application".to_owned(), Some(rest.to_owned()))
    } else if file_stem == "application" {
        ("application".to_owned(), None)
    } else if let Some(rest) = file_stem.strip_prefix("bootstrap-") {
        ("bootstrap".to_owned(), Some(rest.to_owned()))
    } else if file_stem == "bootstrap" {
        ("bootstrap".to_owned(), None)
    } else {
        (String::new(), None)
    };

    let documents = parse_config_documents(path, text);
    let mut production = is_production_path(path)
        || profile
            .as_deref()
            .is_some_and(profile_expression_contains_production)
        || documents.iter().any(document_has_production_profile);
    let mut active_profiles = Vec::new();
    for document in &documents {
        if doc_on_profile(document).is_none() {
            match active_profiles_from_values(document) {
                Ok(profiles) => active_profiles.extend(profiles),
                Err(_) => production = true,
            }
        }
    }
    let selected = select_config_documents(&documents, &active_profiles, profile.as_deref());
    let mut values = BTreeMap::new();
    for document in selected {
        values.extend(document.clone());
    }
    ParsedConfigFile {
        path: path.to_owned(),
        directory,
        prefix,
        profile,
        values,
        production,
    }
}

fn normalized_parent(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized
        .rsplit_once('/')
        .map(|(directory, _)| directory.to_owned())
        .unwrap_or_default()
}

fn relative_path(path: &str, root: &str) -> String {
    let path = path.replace('\\', "/");
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    if !root.is_empty()
        && let Some(rest) = path.strip_prefix(root)
    {
        let rest = rest.trim_start_matches('/');
        if !rest.is_empty() {
            return rest.to_owned();
        }
    }
    path
}

fn parse_config_documents(path: &str, text: &str) -> Vec<BTreeMap<String, String>> {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "properties" => vec![parse_properties(text)],
        "toml" => vec![parse_toml(text)],
        _ => parse_yaml_documents(text),
    }
}

fn document_has_production_profile(values: &BTreeMap<String, String>) -> bool {
    values.iter().any(|(key, value)| {
        let is_profile_key = matches!(
            key.as_str(),
            "spring.config.activate.on-profile"
                | "spring.profiles"
                | "spring.profiles.active"
                | "spring.profiles.include"
                | "spring.profiles.default"
        ) || key.starts_with("spring.profiles.group.");
        if !is_profile_key {
            return false;
        }
        match expand_placeholders(value) {
            Ok(expanded) => profile_expression_contains_production(&expanded),
            // 无法解析激活环境时不能判断是否生产环境，按生产配置排除。
            Err(_) => true,
        }
    })
}

fn doc_on_profile(values: &BTreeMap<String, String>) -> Option<&str> {
    values
        .get("spring.config.activate.on-profile")
        .or_else(|| values.get("spring.profiles"))
        .map(String::as_str)
}

fn active_profiles_from_values(values: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let mut profiles = Vec::new();
    for key in ["spring.profiles.active", "spring.profiles.include"] {
        let Some(value) = values.get(key) else {
            continue;
        };
        let expanded = expand_placeholders(value)
            .map_err(|variable| format!("配置中的环境变量 ${{{variable}}} 无法解析"))?;
        for profile in parse_profile_list(&expanded) {
            if !profiles.contains(&profile) {
                profiles.push(profile);
            }
        }
    }
    Ok(profiles)
}

fn parse_profile_list(value: &str) -> Vec<String> {
    let mut profiles = Vec::new();
    let mut token = String::new();
    for ch in value.chars().chain(std::iter::once(',')) {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            token.push(ch.to_ascii_lowercase());
        } else if !token.is_empty() {
            profiles.push(std::mem::take(&mut token));
        }
    }
    profiles
}

fn select_config_documents<'a>(
    documents: &'a [BTreeMap<String, String>],
    active_profiles: &[String],
    file_profile: Option<&str>,
) -> Vec<&'a BTreeMap<String, String>> {
    let default_documents: Vec<_> = documents
        .iter()
        .filter(|document| doc_on_profile(document).is_none())
        .collect();
    let mut wanted = active_profiles.to_vec();
    if let Some(profile) = file_profile
        && !wanted.iter().any(|existing| existing == profile)
    {
        wanted.push(profile.to_owned());
    }
    if !wanted.is_empty() {
        let selected: Vec<_> = documents
            .iter()
            .filter(|document| match doc_on_profile(document) {
                Some(expression) => {
                    let expanded = expand_placeholders(expression).unwrap_or_default();
                    profile_expression_matches(&expanded, &wanted)
                }
                None => true,
            })
            .collect();
        if !selected.is_empty() {
            return selected;
        }
    }
    if !default_documents.is_empty() {
        return default_documents;
    }
    documents.iter().collect()
}

fn profile_expression_matches(expression: &str, active_profiles: &[String]) -> bool {
    let trimmed = expression.trim();
    if let Some(negated) = trimmed.strip_prefix('!') {
        let negated_profiles = parse_profile_list(negated);
        return !active_profiles
            .iter()
            .any(|profile| negated_profiles.contains(profile));
    }
    let profiles = parse_profile_list(trimmed);
    profiles
        .iter()
        .any(|profile| active_profiles.contains(profile))
}

fn build_sql_config(
    path: &str,
    source_key: &str,
    values: &BTreeMap<String, String>,
    label: &str,
) -> Result<Option<SqlConfig>, String> {
    let Some((url_key, raw_url)) = find_datasource_url(values) else {
        return Ok(None);
    };
    let url = expand_placeholders(&raw_url)
        .map_err(|variable| format!("{path} 的 JDBC URL 包含无法解析的环境变量 ${{{variable}}}"))?;
    let endpoint =
        parse_jdbc_url(&url).ok_or_else(|| format!("{path} 的 JDBC URL 无法识别：{url}"))?;
    let prefix = url_key
        .strip_suffix(".jdbc-url")
        .or_else(|| url_key.strip_suffix(".url"))
        .unwrap_or("");
    let username = value_with_prefix(
        values,
        prefix,
        &["username", "user"],
        &[
            "spring.datasource.username",
            "spring.datasource.user",
            "datasource.username",
            "datasource.user",
            "db.username",
            "db.user",
        ],
    )
    .map(|value| expand_placeholders(&value))
    .transpose()
    .map_err(|variable| format!("{path} 的用户名包含无法解析的环境变量 ${{{variable}}}"))?
    .filter(|value| !value.is_empty());
    let password = value_with_prefix(
        values,
        prefix,
        &["password"],
        &[
            "spring.datasource.password",
            "datasource.password",
            "db.password",
        ],
    )
    .and_then(|value| expand_placeholders(&value).ok())
    .filter(|value| !value.is_empty());
    let id = source_id(source_key, &endpoint, username.as_deref());
    let options = host_safe_options(&endpoint.driver, endpoint.options);
    let source = PluginDataSource {
        id,
        name: plugin_source_name(label),
        driver: endpoint.driver,
        host: endpoint.host,
        port: endpoint.port,
        database: endpoint.database,
        user: username,
        // URL 可能包含用户误写的凭据，拆分后只使用非敏感连接字段。
        url: None,
        options,
    };
    Ok(Some(SqlConfig {
        path: path.to_owned(),
        source,
        password,
    }))
}

/// 先匹配标准 datasource URL，再回退到动态数据源的任意 `.url` 键。
fn find_datasource_url(values: &BTreeMap<String, String>) -> Option<(String, String)> {
    let known = [
        "spring.datasource.url",
        "spring.datasource.jdbc-url",
        "spring.datasource.hikari.jdbc-url",
        "spring.datasource.druid.url",
        "datasource.url",
        "db.url",
    ];
    for key in known {
        if let Some(value) = values.get(key)
            && !value.is_empty()
        {
            return Some((key.to_owned(), value.clone()));
        }
    }
    values.iter().find_map(|(key, value)| {
        let is_url = key.ends_with(".url") || key.ends_with(".jdbc-url");
        if !is_url || !key.contains("datasource") {
            return None;
        }
        (!value.is_empty()).then(|| (key.clone(), value.clone()))
    })
}

/// 按动态数据源 URL 的同级前缀读取用户名或密码，找不到时回退标准键。
fn value_with_prefix(
    values: &BTreeMap<String, String>,
    prefix: &str,
    suffixes: &[&str],
    fallback: &[&str],
) -> Option<String> {
    if !prefix.is_empty() {
        for suffix in suffixes {
            let key = format!("{prefix}.{suffix}");
            if let Some(value) = values.get(&key)
                && !value.is_empty()
            {
                return Some(value.clone());
            }
        }
    }
    first_value(values, fallback)
}

/// 按优先级读取第一个非空配置值。
fn first_value(values: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| values.get(*key))
        .cloned()
        .filter(|value| !value.is_empty())
}

/// 展开 `${VAR:default}` 形式的环境变量；没有默认值或未闭合时明确报错。
fn expand_placeholders(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = find_placeholder_end(after) else {
            return Err(after.trim().to_owned());
        };
        let expression = &after[..end];
        let (name, default) = split_placeholder_expression(expression);
        match default {
            Some(default) => out.push_str(&expand_placeholders(default)?),
            None => return Err(name.trim().to_owned()),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn find_placeholder_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = 0;
    while index < text.len() {
        if text[index..].starts_with("${") {
            depth += 1;
            index += 2;
            continue;
        }
        if text[index..].starts_with('}') {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
            index += 1;
            continue;
        }
        index += text[index..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

fn split_placeholder_expression(expression: &str) -> (&str, Option<&str>) {
    let mut depth = 0usize;
    let mut index = 0;
    while index < expression.len() {
        if expression[index..].starts_with("${") {
            depth += 1;
            index += 2;
            continue;
        }
        if expression[index..].starts_with('}') {
            depth = depth.saturating_sub(1);
            index += 1;
            continue;
        }
        if depth == 0 && expression[index..].starts_with(':') {
            return (&expression[..index], Some(&expression[index + 1..]));
        }
        index += expression[index..].chars().next().map_or(1, char::len_utf8);
    }
    (expression, None)
}

struct JdbcEndpoint {
    driver: String,
    host: Option<String>,
    port: Option<u16>,
    database: Option<String>,
    options: Vec<(String, String)>,
}

/// 从 JDBC URL 提取驱动、主机、端口和数据库名（支持常见关系型数据库、Oracle Thin/SID 与 SQLite）。
fn parse_jdbc_url(url: &str) -> Option<JdbcEndpoint> {
    let trimmed = url.trim();
    let raw = strip_prefix_ignore_ascii_case(trimmed, "jdbc:").unwrap_or(trimmed);
    let (scheme, rest) = raw.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "sqlite" | "sqlite3" => parse_sqlite_url(rest),
        "oracle" | "oracledb" => parse_oracle_url(rest),
        "mysql" | "mariadb" => parse_authority_jdbc_url("mysql", rest),
        "postgresql" | "postgres" => parse_authority_jdbc_url("postgres", rest),
        "sqlserver" | "mssql" => parse_authority_jdbc_url("sqlServer", rest),
        "clickhouse" => parse_authority_jdbc_url("clickhouse", rest),
        _ => None,
    }
}

fn strip_prefix_ignore_ascii_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// 解析 SQLite JDBC/文件 URL，例如 `jdbc:sqlite:/path/app.db`、`jdbc:sqlite:./app.db`、`jdbc:sqlite::memory:`。
fn parse_sqlite_url(rest: &str) -> Option<JdbcEndpoint> {
    let without_slashes = rest.strip_prefix("//").unwrap_or(rest);
    let without_file =
        strip_prefix_ignore_ascii_case(without_slashes, "file:").unwrap_or(without_slashes);
    let (path_part, query) = without_file.split_once('?').unwrap_or((without_file, ""));
    let path = path_part.trim();
    if path.is_empty() {
        return None;
    }
    let mut options = Vec::new();
    for pair in query.split('&') {
        push_jdbc_option(&mut options, pair);
    }
    Some(JdbcEndpoint {
        driver: "sqlite".to_owned(),
        host: None,
        port: None,
        database: Some(path.to_owned()),
        options,
    })
}

/// 解析 Oracle URL：支持 `jdbc:oracle:thin:@//host:1521/service`、`jdbc:oracle:thin:@host:1521:sid`、
/// `jdbc:oracle:thin:@host:1521/service`、`oracle://host:1521/service` 及 TNS 描述符。
fn parse_oracle_url(rest: &str) -> Option<JdbcEndpoint> {
    if rest.starts_with("//") {
        return parse_authority_jdbc_url("oracle", rest);
    }
    let target = if let Some((_, after)) = rest.split_once("@//") {
        format!("//{after}")
    } else if let Some((_, after)) = rest.rsplit_once('@') {
        after.to_owned()
    } else {
        return None;
    };
    let target = target.trim();
    if target.starts_with("//") {
        return parse_authority_jdbc_url("oracle", target);
    }
    let (target_main, query) = target.split_once('?').unwrap_or((target, ""));
    let mut options = Vec::new();
    for pair in query.split('&') {
        push_jdbc_option(&mut options, pair);
    }
    if target_main.starts_with('(') {
        let mut endpoint = parse_oracle_tns(target_main)?;
        endpoint.options = options;
        return Some(endpoint);
    }
    let main = target_main.split(';').next().unwrap_or(target_main);
    if let Some((host_port, service)) = main.split_once('/') {
        let (host, port) = split_host_port(host_port)?;
        let database = (!service.is_empty()).then(|| service.to_owned());
        return Some(JdbcEndpoint {
            driver: "oracle".to_owned(),
            host: Some(host),
            port,
            database,
            options,
        });
    }
    let (host, port, sid) = split_oracle_sid_endpoint(main)?;
    Some(JdbcEndpoint {
        driver: "oracle".to_owned(),
        host: Some(host),
        port,
        database: sid,
        options,
    })
}

/// 解析 `host:port:sid` 或 `[ipv6]:port:sid` 形式的 Oracle Thin SID 地址。
fn split_oracle_sid_endpoint(endpoint: &str) -> Option<(String, Option<u16>, Option<String>)> {
    if let Some(rest) = endpoint.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some((host.to_owned(), None, None));
        }
        let after = after.strip_prefix(':')?;
        if let Some((port_str, sid)) = after.split_once(':') {
            let port = port_str.parse::<u16>().ok()?;
            let sid = (!sid.is_empty()).then(|| sid.to_owned());
            return Some((host.to_owned(), Some(port), sid));
        }
        let port = after.parse::<u16>().ok()?;
        return Some((host.to_owned(), Some(port), None));
    }
    let parts: Vec<&str> = endpoint.split(':').collect();
    match parts.as_slice() {
        [host] if !host.is_empty() => Some(((*host).to_owned(), None, None)),
        [host, port_str] if !host.is_empty() => {
            let port = port_str.parse::<u16>().ok()?;
            Some(((*host).to_owned(), Some(port), None))
        }
        [host, port_str, sid] if !host.is_empty() => {
            let port = port_str.parse::<u16>().ok()?;
            let sid = (!sid.is_empty()).then(|| (*sid).to_owned());
            Some(((*host).to_owned(), Some(port), sid))
        }
        _ => None,
    }
}

/// 从 Oracle TNS 描述符中提取 HOST、PORT 与 SERVICE_NAME/SID。
fn parse_oracle_tns(tns: &str) -> Option<JdbcEndpoint> {
    let host = extract_tns_field(tns, "HOST")?;
    let port = extract_tns_field(tns, "PORT").and_then(|v| v.parse::<u16>().ok());
    let database = extract_tns_field(tns, "SERVICE_NAME").or_else(|| extract_tns_field(tns, "SID"));
    Some(JdbcEndpoint {
        driver: "oracle".to_owned(),
        host: Some(host),
        port,
        database,
        options: Vec::new(),
    })
}

fn extract_tns_field(tns: &str, key: &str) -> Option<String> {
    let upper = tns.to_ascii_uppercase();
    let mut offset = 0;
    while let Some(open) = upper[offset..].find('(') {
        let content_start = offset + open + 1;
        let rest_upper = upper[content_start..].trim_start();
        let ws = upper[content_start..].len() - rest_upper.len();
        if let Some(after_key) = rest_upper.strip_prefix(key) {
            let after_key_trim = after_key.trim_start();
            if let Some(after_eq) = after_key_trim.strip_prefix('=') {
                let consumed = ws + key.len() + (after_key.len() - after_key_trim.len()) + 1;
                let value_start = content_start + consumed;
                let value_end = tns[value_start..].find(')')? + value_start;
                let value = tns[value_start..value_end].trim();
                if !value.is_empty() && !after_eq.trim_start().starts_with('(') {
                    return Some(value.to_owned());
                }
            }
        }
        offset = content_start;
    }
    None
}

/// 解析 `//host[:port][/database][;databaseName=...][?params]` 形式的通用 JDBC URL。
fn parse_authority_jdbc_url(driver: &str, rest: &str) -> Option<JdbcEndpoint> {
    let rest = rest.strip_prefix("//")?;
    let authority = rest.split(['/', ';', '?']).next()?;
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host_port = host_port.split(',').next().unwrap_or(host_port);
    let (host, port) = split_host_port(host_port)?;
    let database = rest
        .split('/')
        .nth(1)
        .and_then(|value| value.split(['?', ';']).next())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            rest.split(';').find_map(|part| {
                strip_prefix_ignore_ascii_case(part.trim(), "databaseName=")
                    .or_else(|| strip_prefix_ignore_ascii_case(part.trim(), "database="))
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
        });
    let mut options = Vec::new();
    if let Some((_, query)) = rest.split_once('?') {
        for pair in query.split('&') {
            push_jdbc_option(&mut options, pair);
        }
    }
    if driver == "sqlServer" {
        for part in rest.split(';').skip(1) {
            push_jdbc_option(&mut options, part);
        }
    }
    Some(JdbcEndpoint {
        driver: driver.to_owned(),
        host: Some(host),
        port,
        database,
        options,
    })
}

fn push_jdbc_option(options: &mut Vec<(String, String)>, pair: &str) {
    let pair = pair.trim();
    if pair.is_empty() {
        return;
    }
    let Some((key, value)) = pair.split_once('=') else {
        return;
    };
    let key = percent_decode(key.trim());
    let value = percent_decode(value.trim());
    if key.is_empty()
        || key.len() > 256
        || value.len() > 16_384
        || key.contains('\0')
        || value.contains('\0')
        || options.len() >= 64
    {
        return;
    }
    let lower = key.to_ascii_lowercase();
    let sensitive = ["password", "passwd", "pwd", "token", "secret", "credential"]
        .iter()
        .any(|needle| lower.contains(needle));
    let identity = matches!(
        lower.as_str(),
        "user" | "username" | "database" | "databasename"
    );
    if sensitive || identity {
        return;
    }
    if options
        .iter()
        .any(|(existing, _)| existing.eq_ignore_ascii_case(&key))
    {
        return;
    }
    options.push((key, value));
}

/// 只保留宿主数据源认识的连接参数。
///
/// JDBC URL 里的 `useSSL`、`serverTimezone`、`characterEncoding` 等是 JDBC 驱动自己的参数，
/// 宿主把它们当成数据库会话变量执行（MySQL 会 `SET SESSION useSSL = ...`），
/// 连接会直接失败，所以原生驱动只保留白名单内的连接选项。
fn host_safe_options(driver: &str, options: Vec<(String, String)>) -> Vec<(String, String)> {
    if driver.eq_ignore_ascii_case("jdbc") {
        return options;
    }
    const COMMON: &[&str] = &["statement_cache_capacity", "connect_timeout"];
    const ALLOWED: &[&str] = &["application_name", "timezone", "charset", "collation"];
    options
        .into_iter()
        .filter(|(key, _)| {
            let name = key.trim().replace('-', "_").to_ascii_lowercase();
            COMMON.contains(&name.as_str())
                || ALLOWED.contains(&name.as_str())
                // SQLite 的 mode 是 PRAGMA，宿主按 PRAGMA 下发，其他驱动不能放行。
                || (driver.eq_ignore_ascii_case("sqlite") && name == "mode")
        })
        .collect()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        if bytes[index] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[index]);
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn split_host_port(endpoint: &str) -> Option<(String, Option<u16>)> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return None;
    }
    if let Some(rest) = endpoint.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some((host.to_owned(), None));
        }
        let port = after.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((host.to_owned(), Some(port)));
    }
    if let Some((host, port_str)) = endpoint.rsplit_once(':') {
        if host.is_empty() {
            return None;
        }
        if let Ok(port) = port_str.parse::<u16>() {
            return Some((host.to_owned(), Some(port)));
        }
    }
    Some((endpoint.to_owned(), None))
}

/// 解析 Java properties 的键值。
fn parse_properties(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut pending_key = None;
    let mut pending_value = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if pending_key.is_none()
            && (line.is_empty() || line.starts_with('#') || line.starts_with('!'))
        {
            continue;
        }
        if pending_key.is_some() {
            if let Some(stripped) = line.strip_suffix('\\') {
                pending_value.push_str(stripped);
                continue;
            }
            pending_value.push_str(line);
            if let Some(key) = pending_key.take() {
                out.insert(key, unquote_yaml_scalar(pending_value.trim()));
            }
            pending_value.clear();
            continue;
        }
        let Some((key, value)) = line.split_once(['=', ':']) else {
            continue;
        };
        let key = unquote_yaml_scalar(key.trim()).to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let value = value.trim();
        if let Some(stripped) = value.strip_suffix('\\') {
            pending_key = Some(key);
            pending_value.push_str(stripped);
        } else {
            out.insert(key, unquote_yaml_scalar(value));
        }
    }
    if let Some(key) = pending_key {
        out.insert(key, unquote_yaml_scalar(pending_value.trim()));
    }
    out
}

/// 解析简单 TOML 节和键值。
fn parse_toml(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut section = String::new();
    for raw_line in text.lines() {
        let line = strip_comment_outside_quotes(raw_line, false).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = unquote_yaml_scalar(key.trim()).to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let full = if section.is_empty() {
            key
        } else {
            format!("{section}.{key}")
        };
        let value = value.trim();
        let value = if value.starts_with('[') && value.ends_with(']') {
            value[1..value.len() - 1]
                .split(',')
                .map(|part| unquote_yaml_scalar(part.trim()))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(",")
        } else {
            unquote_yaml_scalar(value)
        };
        out.insert(full, value);
    }
    out
}

/// 解析多文档 YAML，`---` 分隔的文档分别保留，避免后面的生产配置覆盖前值。
fn parse_yaml_documents(text: &str) -> Vec<BTreeMap<String, String>> {
    let mut documents = Vec::new();
    let mut current = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if indent == 0
            && (trimmed == "---"
                || trimmed.starts_with("--- ")
                || trimmed == "..."
                || trimmed.starts_with("... "))
        {
            if !current.is_empty() {
                documents.push(parse_yaml_document(&current));
                current.clear();
            }
            continue;
        }
        current.push(line);
    }
    if !current.is_empty() || documents.is_empty() {
        documents.push(parse_yaml_document(&current));
    }
    documents
}

fn parse_yaml_document(lines: &[&str]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    for line in lines {
        let raw = line.trim_end();
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        if trimmed.starts_with('-')
            && trimmed
                .as_bytes()
                .get(1)
                .is_none_or(u8::is_ascii_whitespace)
        {
            if !stack.is_empty() {
                let full = stack
                    .iter()
                    .map(|(_, key)| key.as_str())
                    .collect::<Vec<_>>()
                    .join(".");
                let value = unquote_yaml_scalar(
                    strip_comment_outside_quotes(trimmed[1..].trim(), true).trim(),
                );
                if !value.is_empty() {
                    out.entry(full)
                        .and_modify(|existing: &mut String| {
                            if !existing.is_empty() {
                                existing.push(',');
                            }
                            existing.push_str(&value);
                        })
                        .or_insert(value);
                }
            }
            continue;
        }
        let Some((key, value)) = split_yaml_key_value(trimmed) else {
            continue;
        };
        let key = unquote_yaml_scalar(key.trim()).to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        while stack.last().is_some_and(|(level, _)| *level >= indent) {
            stack.pop();
        }
        let value = value.trim();
        if value.is_empty() || value.starts_with('#') {
            stack.push((indent, key));
            continue;
        }
        let mut full = stack
            .iter()
            .map(|(_, key)| key.as_str())
            .collect::<Vec<_>>()
            .join(".");
        if !full.is_empty() {
            full.push('.');
        }
        full.push_str(&key);
        let value = strip_comment_outside_quotes(value, true).trim();
        out.insert(full, unquote_yaml_scalar(value));
    }
    out
}

fn split_yaml_key_value(line: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    for (index, ch) in line.char_indices() {
        match quote {
            Some(expected) if ch == expected => quote = None,
            Some(_) => {}
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch == ':' => return Some((&line[..index], &line[index + 1..])),
            None => {}
        }
    }
    None
}

fn strip_comment_outside_quotes(value: &str, require_whitespace: bool) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut previous_whitespace = true;
    for (index, ch) in value.char_indices() {
        if let Some(expected) = quote {
            if expected == '"' {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == expected {
                    quote = None;
                }
            } else if ch == expected {
                quote = None;
            }
            previous_whitespace = false;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                previous_whitespace = false;
            }
            '#' if !require_whitespace || previous_whitespace => return &value[..index],
            _ => previous_whitespace = ch.is_whitespace(),
        }
    }
    value
}

fn unquote_yaml_scalar(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        return unescape_double_quoted(&value[1..value.len() - 1]);
    }
    if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        return value[1..value.len() - 1].replace("''", "'");
    }
    value.to_owned()
}

fn unescape_double_quoted(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// 从配置路径提取文件名，兼容正反斜杠分隔符。
fn config_file_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

/// 同一个配置文件的数据源 id 的共同前缀；0.5.1 及以前直接用它作 id。
fn source_id_prefix(path: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("mybatisx-sql-{hash:016x}")
}

/// 数据源 id：配置路径加上连接目标的 SHA-256，不含密码。
///
/// 宿主按 id 保存密码。驱动、地址、端口、库、用户或任何连接参数（包括加密方式，也包括不会下发给宿主的）
/// 变了就换一个 id，旧密码不会发给新的目标。
fn source_id(path: &str, endpoint: &JdbcEndpoint, user: Option<&str>) -> String {
    let mut options = endpoint.options.clone();
    options.sort();
    let target = json!([
        endpoint.driver,
        endpoint.host,
        endpoint.port,
        endpoint.database,
        user,
        options,
    ]);
    let digest = Sha256::digest(target.to_string());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{hex}", source_id_prefix(path))
}

/// 删除同一个配置文件以前的数据源，连同宿主保存的密码。
fn remove_replaced_sources(host: &impl SourceHost, config: &SqlConfig) -> Result<(), Error> {
    let id = &config.source.id;
    let Some((prefix, _)) = id.rsplit_once('-') else {
        return Ok(());
    };
    for old in host.owned_sources()? {
        let same_file = old
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
        if same_file && old != *id {
            match host.remove(&old) {
                // 另一个窗口已经删掉了。
                Ok(()) | Err(Error::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// 连接时用到的宿主数据源接口；测试里换成按 id 保存密码的假宿主。
trait SourceHost {
    fn owned_sources(&self) -> Result<Vec<String>, Error>;
    fn upsert(&self, config: &SqlConfig) -> Result<(), Error>;
    fn remove(&self, id: &str) -> Result<(), Error>;
    fn set_credential(&self, id: &str, password: &str) -> Result<(), Error>;
    fn connect(&self, id: &str) -> Result<(), Error>;
    fn connected(&self) -> Result<Vec<ConnectedDataSource>, Error>;
}

impl SourceHost for openidea_plugin::Project {
    fn owned_sources(&self) -> Result<Vec<String>, Error> {
        self.data_sources()
    }
    fn upsert(&self, config: &SqlConfig) -> Result<(), Error> {
        upsert_config_source(self, config)
    }
    fn remove(&self, id: &str) -> Result<(), Error> {
        self.remove_data_source(id)
    }
    fn set_credential(&self, id: &str, password: &str) -> Result<(), Error> {
        self.set_data_source_credential(id, password)
    }
    fn connect(&self, id: &str) -> Result<(), Error> {
        self.connect_data_source(id)
    }
    fn connected(&self) -> Result<Vec<ConnectedDataSource>, Error> {
        self.connected_data_sources()
    }
}

/// 将配置写入宿主安全数据源并连接，密码不会进入日志或普通配置字段。
fn connect_config(host: &impl SourceHost, config: &SqlConfig) -> Result<String, Error> {
    remove_replaced_sources(host, config)?;
    let mut last_error = None;
    for attempt in 0..2 {
        // 每次运行都同步插件数据源，用户从数据库工具窗口删除或停用后可以自动恢复。
        host.upsert(config)?;
        if let Some(password) = config.password.as_deref() {
            host.set_credential(&config.source.id, password)?;
        }
        // upsert 会让宿主断开旧连接；在同步完成后再拍快照，避免把已存在的插件连接错误排除。
        let before = host.connected()?;
        if let Err(error) = host.connect(&config.source.id) {
            last_error = Some(error);
            continue;
        }
        let after = host.connected()?;
        match match_connected_source(&before, &after, config) {
            Some(source_id) => return Ok(source_id),
            None => {
                last_error = Some(Error::Invalid(format!(
                    "已连接插件数据源，但无法确认当前窗口中的宿主连接 ID：{}；为避免误用其他数据源，已停止执行",
                    config.source.name
                )));
            }
        }
        if attempt == 0 {
            // 某些宿主版本在刚重建数据源后首次连接只刷新数据库树，再连接一次即可完成握手。
            continue;
        }
    }
    Err(last_error.unwrap_or_else(|| Error::Invalid("数据库连接失败".into())))
}

/// 同步插件数据源；宿主数据源文件只由宿主维护，插件不直接改写。
fn upsert_config_source(
    project: &openidea_plugin::Project,
    config: &SqlConfig,
) -> Result<(), Error> {
    project.upsert_data_source(&config.source).map_err(|error| {
        if is_empty_sources_table_error(&error) {
            Error::Invalid(
                "检测到 .openidea/data-sources.toml 中存在空的 data-source = []，宿主拒绝写入插件数据源。请在数据库工具窗口重建或修复项目数据源后重试；插件不会直接改写该文件。"
                    .into(),
            )
        } else {
            error
        }
    })
}

/// 判断错误是否为 OpenIDEA 拒绝 `data-source = []` 空数组格式的校验失败。
fn is_empty_sources_table_error(error: &Error) -> bool {
    error
        .to_string()
        .contains("plugin sources require [[data-source]] tables")
}

/// 只匹配本次连接新增且带插件前缀的数据源，避免误用用户已有的同名连接。
fn match_connected_source(
    before: &[ConnectedDataSource],
    after: &[ConnectedDataSource],
    config: &SqlConfig,
) -> Option<String> {
    if !config.source.name.starts_with(SOURCE_NAME_PREFIX) {
        return None;
    }
    let before_ids: BTreeSet<&str> = before
        .iter()
        .map(|source| source.source_id.as_str())
        .collect();
    let matches: Vec<_> = after
        .iter()
        .filter(|source| {
            !before_ids.contains(source.source_id.as_str())
                && source.name == config.source.name
                && source.driver.eq_ignore_ascii_case(&config.source.driver)
                && source.database == config.source.database
        })
        .collect();
    (matches.len() == 1).then(|| matches[0].source_id.clone())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    use openidea_plugin::mock::MockHost;
    use openidea_plugin::{ConnectedDataSource, Error, PluginDataSource};
    use serde_json::{Value, json};

    use super::{
        SourceHost, SqlConfig, SqlParamSpec, SqlParamType, collect_statement_params,
        collect_test_names_with_locals, config_file_name, connect_config,
        disambiguate_source_names, discover_configs, ensure_readonly_query, ensure_safe_statement,
        expand_placeholders, form_parameters, is_empty_sources_table_error, match_connected_source,
        parse_config, parse_jdbc_url, parse_properties, parse_toml, parse_yaml_documents,
        profile_expression_contains_production, source_id_prefix, statement_sql_preview,
    };
    use crate::sql_preview::{SqlDialect, render_with_mapper, render_with_mapper_for_dialect};
    use crate::xml::parse_mapper;

    #[test]
    fn parses_spring_properties() {
        let values = parse_properties(
            "spring.datasource.url=jdbc:mysql://127.0.0.1:3306/app\nspring.datasource.username=dev",
        );
        assert_eq!(values["spring.datasource.username"], "dev");
    }

    #[test]
    fn parses_nested_yaml() {
        let documents = parse_yaml_documents(
            "spring:\n  datasource:\n    url: jdbc:postgresql://localhost:5432/app",
        );
        let values = &documents[0];
        assert_eq!(
            values["spring.datasource.url"],
            "jdbc:postgresql://localhost:5432/app"
        );
    }

    #[test]
    fn parses_jdbc_host_and_database() {
        let parsed = parse_jdbc_url("jdbc:mysql://localhost:3306/app?useSSL=false").unwrap();
        assert_eq!(parsed.driver, "mysql");
        assert_eq!(parsed.host.as_deref(), Some("localhost"));
        assert_eq!(parsed.port, Some(3306));
        assert_eq!(parsed.database.as_deref(), Some("app"));
        assert!(
            parsed
                .options
                .iter()
                .any(|(key, value)| key == "useSSL" && value == "false")
        );
    }

    #[test]
    fn parses_oracle_easy_connect_url() {
        let parsed = parse_jdbc_url("jdbc:oracle:thin:@//db.internal:1521/orclpdb").unwrap();
        assert_eq!(parsed.driver, "oracle");
        assert_eq!(parsed.host.as_deref(), Some("db.internal"));
        assert_eq!(parsed.port, Some(1521));
        assert_eq!(parsed.database.as_deref(), Some("orclpdb"));

        let with_creds =
            parse_jdbc_url("JDBC:ORACLE:THIN:scott/tiger@//10.0.0.8/svc?connectTimeout=5000")
                .unwrap();
        assert_eq!(with_creds.driver, "oracle");
        assert_eq!(with_creds.host.as_deref(), Some("10.0.0.8"));
        assert_eq!(with_creds.port, None);
        assert_eq!(with_creds.database.as_deref(), Some("svc"));
    }

    #[test]
    fn parses_oracle_sid_and_tns_urls() {
        let sid = parse_jdbc_url("jdbc:oracle:thin:@127.0.0.1:1521:orcl").unwrap();
        assert_eq!(sid.driver, "oracle");
        assert_eq!(sid.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(sid.port, Some(1521));
        assert_eq!(sid.database.as_deref(), Some("orcl"));

        let slash = parse_jdbc_url("jdbc:oracle:oci:@127.0.0.1:1521/xe").unwrap();
        assert_eq!(slash.driver, "oracle");
        assert_eq!(slash.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(slash.port, Some(1521));
        assert_eq!(slash.database.as_deref(), Some("xe"));

        let ipv6 = parse_jdbc_url("jdbc:oracle:thin:@[2001:db8::1]:1521:orcl").unwrap();
        assert_eq!(ipv6.host.as_deref(), Some("2001:db8::1"));
        assert_eq!(ipv6.port, Some(1521));
        assert_eq!(ipv6.database.as_deref(), Some("orcl"));

        let tns = parse_jdbc_url(
            "jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST = ora.local)(PORT = 1522))(CONNECT_DATA=(SERVICE_NAME = sales)))",
        )
        .unwrap();
        assert_eq!(tns.driver, "oracle");
        assert_eq!(tns.host.as_deref(), Some("ora.local"));
        assert_eq!(tns.port, Some(1522));
        assert_eq!(tns.database.as_deref(), Some("sales"));
    }

    #[test]
    fn parses_sqlite_urls() {
        let unix = parse_jdbc_url("jdbc:sqlite:/path/app.db").unwrap();
        assert_eq!(unix.driver, "sqlite");
        assert_eq!(unix.host, None);
        assert_eq!(unix.port, None);
        assert_eq!(unix.database.as_deref(), Some("/path/app.db"));

        let relative = parse_jdbc_url("jdbc:sqlite:./data/app.db").unwrap();
        assert_eq!(relative.database.as_deref(), Some("./data/app.db"));

        let triple_slash = parse_jdbc_url("jdbc:sqlite:///var/lib/app.db").unwrap();
        assert_eq!(triple_slash.database.as_deref(), Some("/var/lib/app.db"));

        let uri = parse_jdbc_url("jdbc:sqlite:file:/tmp/app.db?mode=ro").unwrap();
        assert_eq!(uri.database.as_deref(), Some("/tmp/app.db"));

        let memory = parse_jdbc_url("jdbc:sqlite::memory:").unwrap();
        assert_eq!(memory.database.as_deref(), Some(":memory:"));

        let windows = parse_jdbc_url("jdbc:sqlite:C:/data/app.db").unwrap();
        assert_eq!(windows.database.as_deref(), Some("C:/data/app.db"));

        assert!(parse_jdbc_url("jdbc:sqlite:").is_none());
    }

    #[test]
    fn parses_oracle_and_sqlite_spring_configs() {
        let oracle = parse_config(
            "src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:oracle:thin:@//ora.dev:1521/orclpdb?connectTimeout=5000\n    username: app\n",
        )
        .unwrap();
        assert_eq!(oracle.source.driver, "oracle");
        assert_eq!(oracle.source.host.as_deref(), Some("ora.dev"));
        assert_eq!(oracle.source.port, Some(1521));
        assert_eq!(oracle.source.database.as_deref(), Some("orclpdb"));
        assert_eq!(oracle.source.user.as_deref(), Some("app"));
        // JDBC 专有参数不能透传给原生驱动，宿主会把它们当会话变量执行。
        assert!(oracle.source.options.is_empty());

        let sqlite = parse_config(
            "src/main/resources/application-local.properties",
            "spring.datasource.url=jdbc:sqlite:/tmp/local.db?mode=ro\n",
        )
        .unwrap();
        assert_eq!(sqlite.source.driver, "sqlite");
        assert_eq!(sqlite.source.host, None);
        assert_eq!(sqlite.source.port, None);
        assert_eq!(sqlite.source.database.as_deref(), Some("/tmp/local.db"));
        assert_eq!(sqlite.source.options, vec![("mode".into(), "ro".into())]);
    }

    #[test]
    fn rejects_raw_dollar_interpolation_in_select_and_included_fragments() {
        let direct_xml = "<mapper namespace=\"demo.M\"><select id=\"x\">${sql}</select></mapper>";
        let direct_mapper = parse_mapper(direct_xml).unwrap();
        assert!(
            ensure_safe_statement(
                direct_xml,
                &direct_mapper,
                direct_mapper.statement("x").unwrap()
            )
            .is_err()
        );

        let include_xml = r#"<mapper namespace="demo.M">
            <sql id="orderPart">ORDER BY ${col}</sql>
            <select id="list">SELECT * FROM users <include refid="orderPart"/></select>
        </mapper>"#;
        let include_mapper = parse_mapper(include_xml).unwrap();
        assert!(
            ensure_safe_statement(
                include_xml,
                &include_mapper,
                include_mapper.statement("list").unwrap()
            )
            .is_err()
        );

        let commented_xml = r#"<mapper namespace="demo.M">
            <select id="ok"><!-- ${ignored} -->SELECT * FROM users WHERE id = #{id}</select>
        </mapper>"#;
        let commented_mapper = parse_mapper(commented_xml).unwrap();
        assert!(
            ensure_safe_statement(
                commented_xml,
                &commented_mapper,
                commented_mapper.statement("ok").unwrap()
            )
            .is_ok()
        );
    }

    #[test]
    fn allows_valid_single_readonly_queries() {
        for sql in [
            "SELECT * FROM users WHERE id = 1",
            "SELECT * FROM users WHERE id = 1;",
            "/* comment */ SELECT id, REPLACE(name, 'a', 'b'), TRUNCATE(score, 2) FROM users ORDER BY id DESC",
            "WITH active AS (SELECT id FROM users WHERE status = 'DELETE FROM users; DROP TABLE x') SELECT * FROM active",
            "(SELECT id FROM a) UNION ALL (SELECT id FROM b)",
            "SELECT CAST(name AS CHAR CHARACTER SET utf8mb4) FROM users",
            "SELECT 1 -- comment ; DELETE FROM users",
            "SELECT 1 /* comment ; DELETE FROM users */",
        ] {
            assert!(
                ensure_readonly_query(sql, SqlDialect::Standard).is_ok(),
                "unexpected error for: {sql}"
            );
        }

        for (dialect, sql) in [
            (SqlDialect::MySql, "SELECT 1 # ; DROP TABLE users"),
            (SqlDialect::MySql, "SELECT 1 -- comment ; DROP TABLE users"),
            (
                SqlDialect::Postgres,
                "SELECT u.id, u.delete, \"update\" FROM users u WHERE u.note = $$DELETE FROM users$$",
            ),
            (
                SqlDialect::Postgres,
                "SELECT $tag$; DROP TABLE users --$tag$",
            ),
            (
                SqlDialect::Postgres,
                "SELECT 1 /* /* */ ; DELETE FROM users -- */",
            ),
            (SqlDialect::Postgres, "SELECT 1 --; DROP TABLE users"),
            (
                SqlDialect::SqlServer,
                "SELECT 1 /* /* */ ; DELETE FROM users -- */",
            ),
            (
                SqlDialect::SqlServer,
                "SELECT [a]]; DROP TABLE users --] FROM t",
            ),
            (
                SqlDialect::ClickHouse,
                "SELECT 1 /* /* */ ; DELETE FROM users -- */",
            ),
            (
                SqlDialect::ClickHouse,
                "SELECT $tag$; DROP TABLE users --$tag$",
            ),
            (SqlDialect::ClickHouse, "SELECT 1 // ; DROP TABLE users"),
            (SqlDialect::ClickHouse, "SELECT 1 # ; DROP TABLE users"),
            (
                SqlDialect::Oracle,
                "SELECT q'[; DROP TABLE users --]' FROM dual",
            ),
            (SqlDialect::Sqlite, "SELECT [a;b] FROM t"),
            (SqlDialect::Sqlite, "SELECT 1 --; DROP TABLE users"),
        ] {
            assert!(
                ensure_readonly_query(sql, dialect).is_ok(),
                "unexpected error for {dialect:?}: {sql}"
            );
        }
    }

    #[test]
    fn rejects_write_multistatement_locking_and_bypass_queries() {
        for sql in [
            "DELETE FROM users",
            "UPDATE users SET active = 0",
            "INSERT INTO users (id) VALUES (1)",
            "DROP TABLE users",
            "TRUNCATE TABLE users",
            "REPLACE INTO users (id) VALUES (1)",
            "PRAGMA writable_schema = ON",
            "CALL clean_users()",
            "EXPLAIN ANALYZE DELETE FROM users",
            "SELECT 1; DELETE FROM users",
            "SELECT 1; ;",
            "WITH d AS (DELETE FROM users RETURNING *) SELECT * FROM d",
            "WITH x AS (SELECT 1) UPDATE users SET active = 0",
            "SELECT * INTO backup_users FROM users",
            "SELECT * FROM users INTO OUTFILE '/tmp/out.txt'",
            "SELECT * FROM users WHERE id = 1 FOR UPDATE",
            "SELECT * FROM users WHERE id = 1 FOR SHARE",
            "SELECT * FROM users WHERE id = 1 LOCK IN SHARE MODE",
            "SELECT 'abc\\'; DELETE FROM users -- '",
            "SELECT $$; DROP TABLE users --$$",
            "SELECT 1 /* /* */ ; DROP TABLE users -- */",
            "SELECT 'unterminated",
            "/* unterminated SELECT 1",
        ] {
            assert!(
                ensure_readonly_query(sql, SqlDialect::Standard).is_err(),
                "expected Standard rejection for: {sql}"
            );
        }

        for (dialect, sql) in [
            (SqlDialect::MySql, "/*!50000 DELETE FROM users */"),
            (
                SqlDialect::MySql,
                "SELECT 1 /*!50000 ; DELETE FROM users */",
            ),
            (
                SqlDialect::MySql,
                "SELECT 1 /*M!100000 ; DELETE FROM users */",
            ),
            (SqlDialect::MySql, "SELECT 'x\\'' ; DROP TABLE users -- '"),
            (SqlDialect::MySql, "SELECT 1 --; DROP TABLE users"),
            (
                SqlDialect::MySql,
                "SELECT 1 /* /* */ ; DROP TABLE users -- */",
            ),
            (SqlDialect::MySql, "SELECT $tag$; DROP TABLE users; --$tag$"),
            (SqlDialect::MySql, "SELECT [a]]; DROP TABLE users --]"),
            (SqlDialect::Postgres, "SELECT 'a\\' ; DROP TABLE users -- '"),
            (SqlDialect::Postgres, "SELECT 1 # ; DROP TABLE users"),
            (SqlDialect::SqlServer, "SELECT 1 # ; DROP TABLE users"),
            (SqlDialect::SqlServer, "SELECT [a]]] ; DROP TABLE users --"),
            (SqlDialect::Sqlite, "SELECT [a]]; DROP TABLE users --]"),
            (SqlDialect::Sqlite, "SELECT 1 # ; DROP TABLE users"),
            (
                SqlDialect::Sqlite,
                "SELECT 1 /* /* */ ; DROP TABLE users -- */",
            ),
            (SqlDialect::Sqlite, "SELECT $$; DROP TABLE users --$$"),
            (SqlDialect::ClickHouse, "SELECT 1; DROP TABLE users"),
            (SqlDialect::ClickHouse, "SELECT [a]]; DROP TABLE users --]"),
        ] {
            assert!(
                ensure_readonly_query(sql, dialect).is_err(),
                "expected {dialect:?} rejection for: {sql}"
            );
        }
    }

    #[test]
    fn dialect_specific_parameter_escaping_blocks_quote_breakout() {
        let xml = r#"<mapper namespace="demo.M">
            <select id="findByName">SELECT * FROM users WHERE name = #{name}</select>
        </mapper>"#;
        let mapper = parse_mapper(xml).unwrap();
        let statement = mapper.statement("findByName").unwrap();
        let payload = r"x\' ; DROP TABLE users -- ";
        let params = json!({ "name": payload });

        let mysql =
            render_with_mapper_for_dialect(xml, &mapper, statement, &params, SqlDialect::MySql)
                .unwrap();
        assert_eq!(
            mysql,
            r"SELECT * FROM users WHERE name = 'x\\'' ; DROP TABLE users -- '"
        );
        assert!(ensure_readonly_query(&mysql, SqlDialect::MySql).is_ok());

        let postgres =
            render_with_mapper_for_dialect(xml, &mapper, statement, &params, SqlDialect::Postgres)
                .unwrap();
        assert_eq!(
            postgres,
            r"SELECT * FROM users WHERE name = E'x\\'' ; DROP TABLE users -- '"
        );
        assert!(ensure_readonly_query(&postgres, SqlDialect::Postgres).is_ok());

        let sqlite =
            render_with_mapper_for_dialect(xml, &mapper, statement, &params, SqlDialect::Sqlite)
                .unwrap();
        assert_eq!(
            sqlite,
            r"SELECT * FROM users WHERE name = 'x\'' ; DROP TABLE users -- '"
        );
        assert!(ensure_readonly_query(&sqlite, SqlDialect::Sqlite).is_ok());

        let clickhouse = render_with_mapper_for_dialect(
            xml,
            &mapper,
            statement,
            &params,
            SqlDialect::ClickHouse,
        )
        .unwrap();
        assert_eq!(
            clickhouse,
            r"SELECT * FROM users WHERE name = 'x\\'' ; DROP TABLE users -- '"
        );
        assert!(ensure_readonly_query(&clickhouse, SqlDialect::ClickHouse).is_ok());

        let sqlserver = render_with_mapper_for_dialect(
            xml,
            &mapper,
            statement,
            &json!({ "name": "x' ; DROP TABLE users -- " }),
            SqlDialect::SqlServer,
        )
        .unwrap();
        assert_eq!(
            sqlserver,
            "SELECT * FROM users WHERE name = N'x'' ; DROP TABLE users -- '"
        );
        assert!(ensure_readonly_query(&sqlserver, SqlDialect::SqlServer).is_ok());
    }

    #[test]
    fn collects_foreach_collection_as_array_and_excludes_loop_locals() {
        let xml = r#"<mapper namespace="demo.M">
            <sql id="idFilter">
                <if test="ids != null and ids.size() &gt; 0">
                    AND id IN
                    <foreach collection="ids" item="id" index="idx" open="(" separator="," close=")">
                        #{id}
                    </foreach>
                </if>
            </sql>
            <select id="findUsers">
                SELECT * FROM users
                <where>
                    <include refid="idFilter"/>
                    <if test="status != null and status != 'deleted'">
                        AND status = #{status}
                    </if>
                    <foreach collection="groups" item="group">
                        <foreach collection="group.tags" item="tag">
                            AND tag = #{tag}
                        </foreach>
                    </foreach>
                </where>
            </select>
        </mapper>"#;
        let mapper = parse_mapper(xml).unwrap();
        let statement = mapper.statement("findUsers").unwrap();
        let params = collect_statement_params(xml, &mapper, statement);
        assert_eq!(
            params,
            vec![
                SqlParamSpec {
                    name: "groups".into(),
                    default_type: SqlParamType::Array,
                },
                SqlParamSpec {
                    name: "ids".into(),
                    default_type: SqlParamType::Array,
                },
                SqlParamSpec {
                    name: "status".into(),
                    default_type: SqlParamType::String,
                },
            ]
        );
    }

    #[test]
    fn renders_foreach_query_from_array_form_parameter() {
        let xml = r#"<mapper namespace="demo.M">
            <select id="findByIds">
                SELECT * FROM users WHERE id IN
                <foreach collection="ids" item="id" open="(" separator="," close=")">
                    #{id}
                </foreach>
            </select>
        </mapper>"#;
        let mapper = parse_mapper(xml).unwrap();
        let statement = mapper.statement("findByIds").unwrap();
        let specs = collect_statement_params(xml, &mapper, statement);
        let fields = json!({
            "ids": { "type": "array", "value": "[1, 2, 3]" }
        });
        let params = form_parameters(&specs, &fields).unwrap();
        let sql = render_with_mapper(xml, &mapper, statement, &params).unwrap();
        assert_eq!(
            sql,
            "SELECT * FROM users WHERE id IN\n                (\n                    1\n                ,\n                    2\n                ,\n                    3\n                )"
        );
        assert!(ensure_readonly_query(&sql, SqlDialect::Standard).is_ok());
    }

    #[test]
    fn rejects_invalid_array_and_number_form_values() {
        let array_specs = vec![SqlParamSpec {
            name: "ids".into(),
            default_type: SqlParamType::Array,
        }];
        assert!(
            form_parameters(
                &array_specs,
                &json!({"ids": {"type": "array", "value": "123"}})
            )
            .is_err()
        );
        assert!(
            form_parameters(
                &array_specs,
                &json!({"ids": {"type": "array", "value": "[1,"}})
            )
            .is_err()
        );

        let num_specs = vec![SqlParamSpec {
            name: "age".into(),
            default_type: SqlParamType::String,
        }];
        assert!(
            form_parameters(
                &num_specs,
                &json!({"age": {"type": "number", "value": "\"not-a-number\""}})
            )
            .is_err()
        );
    }

    #[test]
    fn recognizes_empty_sources_table_error() {
        let error = Error::Invalid("plugin sources require [[data-source]] tables".into());
        assert!(is_empty_sources_table_error(&error));
        assert!(!is_empty_sources_table_error(&Error::Invalid(
            "other error".into()
        )));
    }

    #[test]
    fn accepts_empty_parameter_list_without_fields() {
        assert_eq!(form_parameters(&[], &Value::Null).unwrap(), json!({}));
        assert_eq!(form_parameters(&[], &json!({})).unwrap(), json!({}));
    }

    #[test]
    fn extracts_dedented_sql_preview_from_statement() {
        let xml = "<mapper namespace=\"demo.M\">\n    <select id=\"tree\">\n        select id\n        from demo\n    </select>\n</mapper>";
        let mapper = parse_mapper(xml).unwrap();
        let statement = mapper.statement("tree").unwrap();
        assert_eq!(
            statement_sql_preview(xml, statement),
            "select id\nfrom demo"
        );
    }

    #[test]
    fn extracts_config_file_name_from_unix_and_windows_paths() {
        assert_eq!(
            config_file_name("/Users/dev/project/src/main/resources/application-dev.yml"),
            "application-dev.yml"
        );
        assert_eq!(
            config_file_name(r"C:\repo\resources\application-local.properties"),
            "application-local.properties"
        );
    }

    #[test]
    fn keeps_dotted_test_parameter_as_one_path() {
        let mut params = BTreeMap::new();
        collect_test_names_with_locals("user.name != null", &BTreeSet::new(), &mut params);
        assert_eq!(
            params.keys().cloned().collect::<Vec<_>>(),
            vec!["user.name"]
        );
    }

    #[test]
    fn disambiguates_duplicate_config_names_across_modules() {
        let mut configs = vec![
            parse_config(
                "module-a/src/main/resources/application-dev.yml",
                "spring:\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app_a\n",
            )
            .unwrap(),
            parse_config(
                "module-b/src/main/resources/application-dev.yml",
                "spring:\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app_b\n",
            )
            .unwrap(),
            parse_config(
                "src/main/resources/application-local.yml",
                "spring:\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app_local\n",
            )
            .unwrap(),
        ];
        disambiguate_source_names(&mut configs);
        assert_eq!(
            configs[0].source.name,
            "MyBatisX-R / module-a/application-dev.yml"
        );
        assert_eq!(
            configs[1].source.name,
            "MyBatisX-R / module-b/application-dev.yml"
        );
        assert_eq!(configs[2].source.name, "MyBatisX-R / application-local.yml");
    }

    #[test]
    fn filters_production_profiles_without_false_positives() {
        let base = "spring:\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app\n";
        for path in [
            "src/main/resources/application-prod.yml",
            "src/main/resources/application-prd.yml",
            "src/main/resources/application-release.yml",
            "src/main/resources/application-uat.yml",
            "prod/application.yml",
        ] {
            assert!(parse_config(path, base).is_none(), "should exclude {path}");
        }
        assert!(
            parse_config(
                "src/main/resources/application.yml",
                "spring:\n  profiles:\n    active: prod\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app\n",
            )
            .is_none()
        );
        assert!(
            parse_config(
                "src/main/resources/application.yml",
                "spring:\n  config:\n    activate:\n      on-profile: prod\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app\n",
            )
            .is_none()
        );
        assert!(
            parse_config(
                "product-service/src/main/resources/application-dev.yml",
                base,
            )
            .is_some()
        );
        assert!(
            parse_config("src/main/resources/application-product-service.yml", base,).is_some()
        );
        assert!(
            parse_config(
                "src/main/resources/application.yml",
                "spring:\n  config:\n    activate:\n      on-profile: '!prod'\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app\n",
            )
            .is_some()
        );
        assert!(profile_expression_contains_production("prod"));
        assert!(profile_expression_contains_production("pre-prod,dev"));
        assert!(profile_expression_contains_production("release"));
        assert!(profile_expression_contains_production("uat"));
        assert!(!profile_expression_contains_production("product-service"));
        assert!(!profile_expression_contains_production("!prod"));
    }

    #[test]
    fn handles_yaml_quoted_values_and_comments() {
        let config = parse_config(
            "src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app?useSSL=false # comment\n    username: 'dev#user'\n    password: \"p#ss\\\"word\"\n",
        )
        .unwrap();
        assert_eq!(config.source.database.as_deref(), Some("app"));
        assert_eq!(config.source.user.as_deref(), Some("dev#user"));
        assert_eq!(config.password.as_deref(), Some("p#ss\"word"));
        assert!(config.source.options.is_empty());
    }

    #[test]
    fn expands_placeholders_and_rejects_unresolved_values() {
        assert_eq!(
            expand_placeholders("jdbc:mysql://${DB_HOST:127.0.0.1}:${DB_PORT:3306}/${DB_NAME:app}")
                .unwrap(),
            "jdbc:mysql://127.0.0.1:3306/app"
        );
        assert_eq!(
            expand_placeholders("${A:${B:fallback}}").unwrap(),
            "fallback"
        );
        assert_eq!(expand_placeholders("${DB_HOST}").unwrap_err(), "DB_HOST");
        assert!(
            parse_config(
                "src/main/resources/application-dev.yml",
                "spring:\n  datasource:\n    url: jdbc:mysql://${DB_HOST}/app\n",
            )
            .is_none()
        );
        let config = parse_config(
            "src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://${DB_HOST:127.0.0.1}:${DB_PORT:3306}/${DB_NAME:app}\n    username: ${DB_USER:dev}\n    password: ${DB_PASSWORD:secret}\n",
        )
        .unwrap();
        assert_eq!(config.source.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(config.source.user.as_deref(), Some("dev"));
        assert_eq!(config.password.as_deref(), Some("secret"));
    }

    #[test]
    fn parses_multi_document_yaml_profiles() {
        let prod_document = "spring:\n  datasource:\n    url: jdbc:mysql://dev:3306/dev\n---\nspring:\n  config:\n    activate:\n      on-profile: prod\n  datasource:\n    url: jdbc:mysql://prod:3306/prod\n";
        assert!(parse_config("src/main/resources/application.yml", prod_document).is_none());

        let active_dev = "spring:\n  profiles:\n    active: dev\n  datasource:\n    url: jdbc:mysql://base:3306/base\n---\nspring:\n  config:\n    activate:\n      on-profile: dev\n  datasource:\n    url: jdbc:mysql://dev:3306/dev\n";
        let config = parse_config("src/main/resources/application.yml", active_dev).unwrap();
        assert_eq!(config.source.host.as_deref(), Some("dev"));
        assert_eq!(config.source.database.as_deref(), Some("dev"));

        let profile_file = "spring:\n  datasource:\n    url: jdbc:mysql://base:3306/base\n---\nspring:\n  config:\n    activate:\n      on-profile: dev\n  datasource:\n    url: jdbc:mysql://dev:3306/dev\n";
        let config = parse_config("src/main/resources/application-dev.yml", profile_file).unwrap();
        assert_eq!(config.source.host.as_deref(), Some("dev"));
    }

    #[test]
    fn preserves_non_secret_jdbc_options() {
        let mysql = parse_jdbc_url(
            "jdbc:mysql://user:secret@localhost:3306/app?useSSL=false&serverTimezone=Asia%2FShanghai&user=leak&password=secret",
        )
        .unwrap();
        assert!(mysql.options.contains(&("useSSL".into(), "false".into())));
        assert!(
            mysql
                .options
                .contains(&("serverTimezone".into(), "Asia/Shanghai".into()))
        );
        assert!(!mysql.options.iter().any(|(key, _)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "user" | "password" | "username"
            )
        }));

        let sqlserver = parse_jdbc_url(
            "jdbc:sqlserver://localhost:1433;databaseName=app;encrypt=true;trustServerCertificate=true;password=secret",
        )
        .unwrap();
        assert_eq!(sqlserver.database.as_deref(), Some("app"));
        assert!(
            sqlserver
                .options
                .contains(&("encrypt".into(), "true".into()))
        );
        assert!(
            sqlserver
                .options
                .contains(&("trustServerCertificate".into(), "true".into()))
        );
        assert!(!sqlserver.options.iter().any(|(key, _)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "password" | "databasename"
            )
        }));

        let sqlite = parse_jdbc_url("jdbc:sqlite:file:/tmp/app.db?mode=ro&cache=shared").unwrap();
        assert_eq!(sqlite.database.as_deref(), Some("/tmp/app.db"));
        assert!(sqlite.options.contains(&("mode".into(), "ro".into())));
        assert!(sqlite.options.contains(&("cache".into(), "shared".into())));
    }

    #[test]
    fn parses_toml_comments_and_profile_arrays() {
        let values = parse_toml(
            "[spring.datasource]\nurl = \"jdbc:mysql://localhost:3306/app\" # comment\nusername = \"dev\"\n[spring.profiles]\nactive = [\"dev\", \"local\"]\n",
        );
        assert_eq!(
            values["spring.datasource.url"],
            "jdbc:mysql://localhost:3306/app"
        );
        assert_eq!(values["spring.profiles.active"], "dev,local");
    }

    #[test]
    fn discovers_and_merges_base_and_profile_configs() {
        let mock = MockHost::install();
        let project = mock.invocation().project().unwrap();
        mock.add_file(
            "src/main/resources/application.yml",
            "spring:\n  profiles:\n    active: dev\n  datasource:\n    url: jdbc:mysql://${DB_HOST:127.0.0.1}:3306/base\n    username: dev\n    password: \"p#ss\"\n",
        );
        mock.add_file(
            "src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://${DB_HOST:127.0.0.1}:3306/dev\n    password: devpass\n",
        );
        mock.add_file(
            "src/main/resources/application-prod.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://prod:3306/prod\n",
        );
        mock.add_file(
            "target/classes/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://target:3306/target\n",
        );
        mock.add_file(
            "product-service/src/main/resources/application-local.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://product:3306/product\n",
        );

        let configs = discover_configs(&project).unwrap();
        assert!(
            configs
                .iter()
                .all(|config| !config.path.contains("prod.yml")
                    && !config.path.contains("target/"))
        );
        let dev = configs
            .iter()
            .find(|config| {
                config
                    .path
                    .ends_with("src/main/resources/application-dev.yml")
            })
            .unwrap();
        assert_eq!(dev.source.database.as_deref(), Some("dev"));
        assert_eq!(dev.source.user.as_deref(), Some("dev"));
        assert_eq!(dev.password.as_deref(), Some("devpass"));
        assert!(dev.source.name.starts_with("MyBatisX-R / "));
        assert!(
            configs
                .iter()
                .all(|config| !config.path.ends_with("src/main/resources/application.yml"))
        );

        let local = configs
            .iter()
            .find(|config| config.path.ends_with("application-local.yml"))
            .unwrap();
        assert_eq!(local.source.database.as_deref(), Some("product"));
        assert_eq!(
            local.source.name,
            "MyBatisX-R / product-service/application-local.yml"
        );
    }

    #[test]
    fn does_not_fallback_to_unrelated_user_data_source() {
        let config = parse_config(
            "src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:mysql://127.0.0.1:3306/app\n",
        )
        .unwrap();
        let unrelated_prod = ConnectedDataSource {
            source_id: "user-prod".into(),
            name: "prod-readonly".into(),
            driver: "mysql".into(),
            database: Some("app".into()),
        };
        assert_eq!(
            match_connected_source(&[], &[unrelated_prod], &config),
            None
        );

        let same_name_without_prefix = ConnectedDataSource {
            source_id: "user-same-name".into(),
            name: "application-dev.yml".into(),
            driver: "mysql".into(),
            database: Some("app".into()),
        };
        assert_eq!(
            match_connected_source(&[], &[same_name_without_prefix], &config),
            None
        );

        let already_connected = ConnectedDataSource {
            source_id: "plugin-existing".into(),
            name: config.source.name.clone(),
            driver: "mysql".into(),
            database: Some("app".into()),
        };
        assert_eq!(
            match_connected_source(
                std::slice::from_ref(&already_connected),
                std::slice::from_ref(&already_connected),
                &config,
            ),
            None
        );
    }

    #[test]
    fn matches_connected_source_by_name_and_driver_case_insensitively() {
        let config = parse_config(
            "src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:sqlserver://127.0.0.1:1433;databaseName=app\n",
        )
        .unwrap();
        let connected = ConnectedDataSource {
            source_id: "host-id-1".into(),
            name: config.source.name.clone(),
            driver: "sqlserver".into(),
            database: Some("app".into()),
        };
        assert_eq!(
            match_connected_source(&[], std::slice::from_ref(&connected), &config).as_deref(),
            Some("host-id-1")
        );
        let duplicate = ConnectedDataSource {
            source_id: "host-id-2".into(),
            ..connected.clone()
        };
        assert_eq!(
            match_connected_source(&[], &[connected, duplicate], &config),
            None
        );
    }

    /// 和 OpenIDEA 一样按数据源 id 保存密码：更新数据源会断开连接，但保留密码；删除时一起清掉。
    #[derive(Default)]
    struct FakeHost {
        sources: RefCell<BTreeMap<String, PluginDataSource>>,
        passwords: RefCell<BTreeMap<String, String>>,
        connected: RefCell<BTreeSet<String>>,
        /// 每次连接时发给数据库的：主机和密码。
        logins: RefCell<Vec<(String, Option<String>)>>,
    }

    impl SourceHost for FakeHost {
        fn owned_sources(&self) -> Result<Vec<String>, Error> {
            Ok(self.sources.borrow().keys().cloned().collect())
        }
        fn upsert(&self, config: &SqlConfig) -> Result<(), Error> {
            let source = config.source.clone();
            self.connected.borrow_mut().remove(&source.id);
            self.sources.borrow_mut().insert(source.id.clone(), source);
            Ok(())
        }
        fn remove(&self, id: &str) -> Result<(), Error> {
            self.connected.borrow_mut().remove(id);
            self.passwords.borrow_mut().remove(id);
            self.sources
                .borrow_mut()
                .remove(id)
                .map(|_| ())
                .ok_or_else(|| Error::NotFound(id.to_owned()))
        }
        fn set_credential(&self, id: &str, password: &str) -> Result<(), Error> {
            self.passwords
                .borrow_mut()
                .insert(id.to_owned(), password.to_owned());
            Ok(())
        }
        fn connect(&self, id: &str) -> Result<(), Error> {
            let host = self.sources.borrow()[id].host.clone().unwrap_or_default();
            let password = self.passwords.borrow().get(id).cloned();
            self.logins.borrow_mut().push((host, password));
            self.connected.borrow_mut().insert(id.to_owned());
            Ok(())
        }
        fn connected(&self) -> Result<Vec<ConnectedDataSource>, Error> {
            let sources = self.sources.borrow();
            Ok(self
                .connected
                .borrow()
                .iter()
                .map(|id| ConnectedDataSource {
                    source_id: format!("plugin-{id}"),
                    name: sources[id].name.clone(),
                    driver: sources[id].driver.clone(),
                    database: sources[id].database.clone(),
                })
                .collect())
        }
    }

    const DEV_YML: &str = "src/main/resources/application-dev.yml";

    fn postgres(host: &str, extra: &str) -> SqlConfig {
        let text = format!(
            "spring:\n  datasource:\n    url: jdbc:postgresql://{host}:5432/app\n    username: dev\n{extra}"
        );
        parse_config(DEV_YML, &text).unwrap()
    }

    #[test]
    fn a_changed_endpoint_never_receives_the_saved_password() {
        for password_line in [
            "",
            "    password: ''\n",
            "    password: ${MYBATISX_TEST_UNSET_PASSWORD}\n",
        ] {
            let host = FakeHost::default();
            connect_config(&host, &postgres("a.test", "    password: secret-a\n")).unwrap();
            connect_config(&host, &postgres("b.test", password_line)).unwrap();
            assert_eq!(
                *host.logins.borrow(),
                [
                    ("a.test".to_owned(), Some("secret-a".to_owned())),
                    ("b.test".to_owned(), None),
                ],
                "{password_line:?}"
            );
            // A 的数据源和密码也不留着。
            assert_eq!(host.sources.borrow().len(), 1);
            assert!(host.passwords.borrow().is_empty());
        }
    }

    #[test]
    fn every_part_of_the_connection_target_gets_its_own_source_id() {
        let id = |url: &str, user: &str| {
            let text = format!("spring:\n  datasource:\n    url: {url}\n    username: {user}\n");
            parse_config(DEV_YML, &text).unwrap().source.id
        };
        let targets = [
            ("jdbc:postgresql://a.test:5432/app", "dev"),
            ("jdbc:mysql://a.test:5432/app", "dev"),
            ("jdbc:postgresql://b.test:5432/app", "dev"),
            ("jdbc:postgresql://a.test:5433/app", "dev"),
            ("jdbc:postgresql://a.test:5432/other", "dev"),
            ("jdbc:postgresql://a.test:5432/app", "admin"),
            ("jdbc:postgresql://a.test:5432/app?sslmode=require", "dev"),
            ("jdbc:postgresql://a.test:5432/app?sslmode=disable", "dev"),
        ];
        let ids: BTreeSet<_> = targets.iter().map(|(url, user)| id(url, user)).collect();
        assert_eq!(ids.len(), targets.len());
        assert!(ids.iter().all(|id| id.len() <= 128));
    }

    #[test]
    fn the_same_target_keeps_a_password_typed_in_the_ide() {
        let host = FakeHost::default();
        let config = postgres("a.test", "");
        connect_config(&host, &config).unwrap();
        host.set_credential(&config.source.id, "typed").unwrap();
        connect_config(&host, &postgres("a.test", "")).unwrap();
        assert_eq!(
            host.logins.borrow().last(),
            Some(&("a.test".to_owned(), Some("typed".to_owned())))
        );
    }

    #[test]
    fn connecting_removes_the_source_of_an_earlier_version_and_no_other() {
        let host = FakeHost::default();
        let config = postgres("b.test", "");
        let other = parse_config(
            "other/src/main/resources/application-dev.yml",
            "spring:\n  datasource:\n    url: jdbc:postgresql://c.test:5432/app\n    password: secret-c\n",
        )
        .unwrap();
        connect_config(&host, &other).unwrap();
        // 0.5.1 及以前的 id 只由路径决定。
        let mut old = postgres("a.test", "");
        old.source.id = source_id_prefix(DEV_YML);
        host.upsert(&old).unwrap();
        host.set_credential(&old.source.id, "secret-a").unwrap();

        connect_config(&host, &config).unwrap();
        assert_eq!(
            host.logins.borrow().last(),
            Some(&("b.test".to_owned(), None))
        );
        assert!(!host.sources.borrow().contains_key(&old.source.id));
        assert_eq!(
            host.passwords.borrow().keys().collect::<Vec<_>>(),
            [&other.source.id]
        );
    }
}
