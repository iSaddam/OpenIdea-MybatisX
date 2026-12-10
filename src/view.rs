//! Mapper 工具窗口：接口 → 方法 → XML 语句的三级树。
use openidea_plugin::details::{Details, Pane, Tab};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Invocation, host};

use crate::project::{MapperFile, load_mapper, looks_like_mybatis, scan_mappers};

const VIEW: &str = "mybatis";

#[derive(Default)]
pub struct MapperView {
    mappers: Vec<MapperFile>,
    selected: Option<String>,
    loaded: bool,
}

impl MapperView {
    fn reload(&mut self, ctx: &Invocation) -> bool {
        let Some(project) = ctx.project() else {
            return false;
        };
        self.mappers = scan_mappers(&project, 500);
        self.loaded = true;
        true
    }

    fn key_path(key: &str) -> Option<&str> {
        key.strip_prefix("mapper:")
            .map(|k| k.split('#').next().unwrap_or(k))
    }
}

impl Views for MapperView {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        if !self.loaded {
            self.reload(ctx);
        }
        let mut items = Vec::new();
        if self.mappers.is_empty() {
            let empty = if self.loaded && ctx.project().is_some_and(|p| !looks_like_mybatis(&p)) {
                "当前项目里没有找到 Mapper 接口。\n确认项目包含 @Mapper 或 BaseMapper 的 Java 接口后点击刷新。"
            } else {
                "没有找到 Mapper 接口。\n打开包含 @Mapper 或 BaseMapper 的 Java 项目后点击刷新。"
            };
            return Ok(View::new(Body::Message(empty.into()))
                .button(Button::new("refresh", "刷新").icon("refresh")));
        }
        for mapper in &self.mappers {
            let key = format!("mapper:{}", mapper.java_path);
            let xml = mapper
                .xml
                .as_ref()
                .map(|x| format!("{} 条语句", x.statements.len()))
                .unwrap_or_else(|| "未关联 XML".into());
            items.push(
                TreeItem::new(&key, &mapper.java.fqn)
                    .icon("class")
                    .detail(&xml)
                    .expandable(true),
            );
            for method in &mapper.java.methods {
                let has_xml = mapper
                    .xml
                    .as_ref()
                    .is_some_and(|x| x.statement(&method.name).is_some());
                let has_ann = method.sql_annotation().is_some();
                let detail = if has_xml {
                    "XML"
                } else if has_ann {
                    "注解"
                } else {
                    "缺少 SQL"
                };
                items.push(
                    TreeItem::new(&format!("{key}#method:{}", method.name), &method.name)
                        .parent(&key)
                        .icon(if has_xml || has_ann {
                            "method"
                        } else {
                            "warning"
                        })
                        .detail(&format!("{} · {detail}", method.return_type)),
                );
            }
        }
        let status = format!(
            "{} 个 Mapper · {} 个方法",
            self.mappers.len(),
            self.mappers
                .iter()
                .map(|m| m.java.methods.len())
                .sum::<usize>()
        );
        Ok(View::new(Body::Tree(items))
            .button(Button::new("refresh", "刷新").icon("refresh"))
            .status(&status))
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        match event {
            ViewEvent::Button(id) if id == "refresh" => {
                self.reload(ctx);
                host::refresh_view(VIEW);
            }
            ViewEvent::Select(key) => {
                self.selected = Some(key.clone());
            }
            ViewEvent::Activate(key) => {
                self.selected = Some(key.clone());
                if let Some(path) = Self::key_path(&key) {
                    host::open_location(path, 0, 0)?;
                }
            }
            ViewEvent::Expand(_) | ViewEvent::Collapse(_) => {}
            _ => {}
        }
        Ok(())
    }
}

impl Details for MapperView {
    fn detail(&mut self, _view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
        let Some(project) = ctx.project() else {
            return Ok(vec![Tab::new(
                "empty",
                "信息",
                Pane::Message("没有打开的项目".into()),
            )]);
        };
        if key.starts_with("mapper:") && !key.contains('#') {
            let path = key.trim_start_matches("mapper:");
            let mapper = load_mapper(&project, path);
            let Some(mapper) = mapper else {
                return Ok(vec![Tab::new(
                    "empty",
                    "信息",
                    Pane::Message("无法读取 Mapper".into()),
                )]);
            };
            let mut info = String::new();
            info.push_str(&format!("接口：{}\n", mapper.java.fqn));
            info.push_str(&format!(
                "XML：{}\n",
                mapper.xml_path.as_deref().unwrap_or("未关联")
            ));
            info.push_str(&format!("方法：{}\n\n", mapper.java.methods.len()));
            for method in &mapper.java.methods {
                info.push_str(&format!(
                    "- {}({}) : {}\n",
                    method.name,
                    method.params.len(),
                    method.return_type
                ));
            }
            let mut tabs = vec![Tab::new("info", "接口信息", Pane::Text(info))];
            if let Some(xml) = mapper.xml.as_ref() {
                let mut sql = String::new();
                for stmt in &xml.statements {
                    let id = stmt.attr_value("id").unwrap_or("?");
                    sql.push_str(&format!("<{} id=\"{id}\">\n", stmt.tag));
                }
                tabs.push(Tab::new("statements", "XML 语句", Pane::Text(sql)));
            }
            return Ok(tabs);
        }
        let (path, method) = key
            .split_once("#method:")
            .ok_or_else(|| Error::Invalid("未知节点".into()))?;
        let path = path.trim_start_matches("mapper:");
        let mapper = load_mapper(&project, path);
        let Some(mapper) = mapper else {
            return Ok(vec![Tab::new(
                "empty",
                "信息",
                Pane::Message("无法读取 Mapper".into()),
            )]);
        };
        let Some(method) = mapper.java.methods.iter().find(|m| m.name == method) else {
            return Ok(vec![Tab::new(
                "empty",
                "信息",
                Pane::Message("方法不存在".into()),
            )]);
        };
        let mut info = String::new();
        info.push_str(&format!("{}\n\n参数：\n", method.name));
        for param in &method.params {
            info.push_str(&format!("- {} {}\n", param.ty, param.name));
        }
        info.push_str(&format!("\n返回：{}\n", method.return_type));
        let mut tabs = vec![Tab::new("info", "方法", Pane::Text(info))];
        if let Some(ann) = method.sql_annotation() {
            tabs.push(Tab::new(
                "sql",
                "注解 SQL",
                Pane::Text(ann.1.value().unwrap_or_default().to_owned()),
            ));
        }
        if let Some(xml) = mapper.xml.as_ref()
            && let Some(stmt) = xml.statement(&method.name)
        {
            tabs.push(Tab::new(
                "xml",
                "XML 语句",
                Pane::Text(format!("<{} id=\"{}\">", stmt.tag, method.name)),
            ));
        }
        Ok(tabs)
    }
}
