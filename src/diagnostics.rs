//! 编辑器诊断：未生成语句的 Mapper 方法、无法解析的 XML 参数。
use openidea_plugin::Diagnostic;
use openidea_plugin::diagnostics::{DiagnosticsProvider, Document};

use crate::features;

#[derive(Default)]
pub struct MybatisDiagnostics;

impl DiagnosticsProvider for MybatisDiagnostics {
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        match doc.language.as_str() {
            "java" => features::java_diagnostics(doc),
            "xml" => features::xml_diagnostics(doc),
            _ => Vec::new(),
        }
    }
}
