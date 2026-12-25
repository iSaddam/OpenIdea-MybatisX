//! Search Everywhere 的 MyBatis 分类：按 Mapper 方法名和 XML 语句检索。
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::{Error, Invocation, Location, TextQuery};

use crate::java::parse_java;
use crate::xml::parse_mapper;

#[derive(Default)]
pub struct MybatisSearch;

impl SearchProvider for MybatisSearch {
    fn search(
        &mut self,
        category: &str,
        query: &str,
        limit: u32,
        ctx: &Invocation,
    ) -> Result<SearchPage, Error> {
        if category != "mybatis" {
            return Ok(SearchPage::default());
        }
        let Some(project) = ctx.project() else {
            return Ok(SearchPage::default());
        };
        let needle = query.trim().to_ascii_lowercase();
        let mut items = Vec::new();
        // 候选必须先按 Mapper 文件名收窄，否则大型项目的普通 Java 文件会占满上限。
        // 局部变量不与入参 query 同名，后面还要用未转小写的原始查询过滤。
        let java_query = TextQuery {
            pattern: needle.clone(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            include: vec!["**/*Mapper.java".into()],
            exclude: vec![],
        };
        let mut paths: Vec<_> = project
            .search_text(&java_query, 64)?
            .matches
            .into_iter()
            .map(|m| m.location.path)
            .collect();
        paths.sort();
        paths.dedup();
        for path in paths {
            let Ok(text) = project.read_file(&path) else {
                continue;
            };
            let Some(java) = parse_java(&text).filter(|java| java.is_mapper()) else {
                continue;
            };
            for method in &java.methods {
                if !needle.is_empty() && !method.name.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                items.push(SearchItem {
                    id: format!("{}#{}", java.fqn, method.name),
                    title: method.name.clone(),
                    description: Some(format!("{} · {}", java.fqn, method.return_type)),
                    target: SearchTarget::Location(Location {
                        path: path.clone(),
                        range: crate::text::range(&text, method.name_start, method.name_end),
                    }),
                });
                if items.len() >= limit as usize {
                    return Ok(SearchPage {
                        items,
                        has_more: true,
                    });
                }
            }
        }
        // XML 语句同样交给宿主索引定位，避免再全量扫描 Mapper。
        let xml_query = TextQuery {
            pattern: needle.clone(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            include: vec!["**/*Mapper.xml".into()],
            exclude: vec![],
        };
        let mut xml_paths: Vec<_> = project
            .search_text(&xml_query, 32)?
            .matches
            .into_iter()
            .map(|m| m.location.path)
            .collect();
        xml_paths.sort();
        xml_paths.dedup();
        for path in xml_paths {
            let Ok(text) = project.read_file(&path) else {
                continue;
            };
            let Some(xml) = parse_mapper(&text) else {
                continue;
            };
            for stmt in &xml.statements {
                let Some(id) = stmt.attr_value("id") else {
                    continue;
                };
                if !id.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                items.push(SearchItem {
                    id: format!("{path}#{id}"),
                    title: id.to_owned(),
                    description: Some(format!("XML · {}", stmt.tag)),
                    target: SearchTarget::Location(Location {
                        path: path.clone(),
                        range: crate::text::range(&text, stmt.start, stmt.start + 1),
                    }),
                });
                if items.len() >= limit as usize {
                    return Ok(SearchPage {
                        items,
                        has_more: true,
                    });
                }
            }
        }
        Ok(SearchPage {
            items,
            has_more: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::TextSearch;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn finds_mapper_method_after_unrelated_java_files() {
        let host = MockHost::install();
        // 宿主按 include 分别检索 Java 与 XML，这里模拟两次查询的命中。
        host.on_search(|query, _| {
            let path = if query.include.iter().any(|i| i.ends_with(".xml")) {
                "/project/mapper/AreaMapper.xml"
            } else {
                "/project/src/AreaMapper.java"
            };
            Ok(TextSearch {
                matches: vec![openidea_plugin::TextMatch {
                    location: Location {
                        path: path.into(),
                        range: Default::default(),
                    },
                    line: "selectProvince".into(),
                }],
                limit_hit: false,
            })
        });
        for index in 0..400 {
            host.add_file(&format!("src/A{index:03}.java"), "class Unrelated {}");
        }
        host.add_file(
            "src/AreaMapper.java",
            "package example; @Mapper interface AreaMapper { void selectProvince(); }",
        );
        let page = MybatisSearch
            .search("mybatis", "selectProvince", 20, &host.invocation())
            .unwrap();
        assert!(page.items.iter().any(|item| item.title == "selectProvince"));
    }
}
