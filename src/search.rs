//! Search Everywhere 的 MyBatis 分类：按 Mapper 方法名和 XML 语句检索。
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::{Error, Invocation, Location};

use crate::project::{load_mapper, scan_mappers};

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
        for path in project.find_files("**/*.java", 400).unwrap_or_default() {
            let Some(mapper) = load_mapper(&project, &path) else {
                continue;
            };
            for method in &mapper.java.methods {
                if !needle.is_empty() && !method.name.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                items.push(SearchItem {
                    id: format!("{}#{}", mapper.java.fqn, method.name),
                    title: method.name.clone(),
                    description: Some(format!("{} · {}", mapper.java.fqn, method.return_type)),
                    target: SearchTarget::Location(Location {
                        path: path.clone(),
                        range: crate::text::range(
                            &project.read_file(&path).unwrap_or_default(),
                            method.name_start,
                            method.name_end,
                        ),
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
        for mapper in scan_mappers(&project, 300) {
            let Some(xml_path) = mapper.xml_path.clone() else {
                continue;
            };
            let Ok(text) = project.read_file(&xml_path) else {
                continue;
            };
            if let Some(xml) = &mapper.xml {
                for stmt in &xml.statements {
                    let Some(id) = stmt.attr_value("id") else {
                        continue;
                    };
                    if !needle.is_empty() && !id.to_ascii_lowercase().contains(&needle) {
                        continue;
                    }
                    items.push(SearchItem {
                        id: format!("{}#{}", mapper.java.fqn, id),
                        title: id.to_owned(),
                        description: Some(format!("{} · XML {}", mapper.java.fqn, stmt.tag)),
                        target: SearchTarget::Location(Location {
                            path: xml_path.clone(),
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
        }
        Ok(SearchPage {
            items,
            has_more: false,
        })
    }
}
