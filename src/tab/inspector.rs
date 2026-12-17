//! Bounded DevTools data for the currently visible panel. Never give a
//! window thread a reference to a live document or a JavaScript heap.
use super::*;
use crate::ui::DevToolsTab;
use ferrum_html::NodeKind;
use std::borrow::Cow;

#[derive(Clone, Default)]
pub(crate) struct Inspector {
    pub rows: Vec<(usize, bool, String)>,
    pub node: Option<String>,
    pub computed: Vec<String>,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetLogEntry>,
}

impl Inspector {
    fn walk(&mut self, doc: &Document, id: NodeId, depth: usize, budget: &mut usize) {
        if *budget == 0 || depth > 9 || self.rows.len() >= 320 {
            return;
        }
        *budget -= 1;
        match &doc.nodes[id.0].kind {
            NodeKind::Element(el) => {
                let mut label = format!("<{}", el.tag_name.chars().take(80).collect::<String>());
                if let Some(id) = &el.id {
                    label.push_str(&format!(
                        " id=\"{}\"",
                        id.chars().take(96).collect::<String>()
                    ));
                }
                if !el.classes.is_empty() {
                    label.push_str(" class=\"");
                    for (i, cls) in el.classes.iter().take(24).enumerate() {
                        if label.len() > 240 {
                            break;
                        }
                        if i > 0 {
                            label.push(' ');
                        }
                        label.extend(cls.chars().take(96));
                    }
                    label.push('"');
                }
                label.push('>');
                self.rows.push((depth, true, label));
                if depth < 9 {
                    for child in doc.children(id) {
                        if *budget == 0 || self.rows.len() >= 320 {
                            break;
                        }
                        self.walk(doc, child, depth + 1, budget);
                    }
                }
            }
            NodeKind::Text(s) if !s.trim().is_empty() => {
                self.rows.push((
                    depth,
                    false,
                    format!("\"{}\"", s.trim().chars().take(38).collect::<String>()),
                ));
            }
            _ => {}
        }
    }
    fn collect_console(tab: &Tab, prefix: &str, depth: usize, out: &mut Vec<ConsoleEntry>) {
        if depth > 4 || out.len() >= 320 {
            return;
        }
        if let Some(js) = &tab.js {
            let room = 320 - out.len();
            let start = js.console.len().saturating_sub(room);
            for entry in &js.console[start..] {
                let text = if prefix.is_empty() {
                    entry.text.chars().take(2048).collect()
                } else {
                    let body: String = entry.text.chars().take(2000).collect();
                    format!("{prefix}{body}")
                };
                out.push(ConsoleEntry {
                    level: entry.level,
                    text,
                });
            }
        }
        for child in tab.frames.child_tabs() {
            if out.len() >= 320 {
                break;
            }
            let label = if child.url.host.is_empty() {
                String::from("[iframe] ")
            } else {
                format!(
                    "[iframe {}] ",
                    child.url.host.chars().take(64).collect::<String>()
                )
            };
            Self::collect_console(child, &label, depth + 1, out);
        }
    }

    fn collect_network(tab: &Tab, depth: usize, out: &mut Vec<NetLogEntry>) {
        if depth > 4 {
            return;
        }
        // The IPC contract carries the most recent 28 entries. Avoid copying
        // every URL on every panel refresh on pages with long-lived streams.
        const ROWS: usize = 28;
        let records = &tab.net_logs[tab.net_logs.len().saturating_sub(ROWS)..];
        let discard = (out.len() + records.len()).saturating_sub(ROWS);
        out.drain(..discard);
        for entry in records {
            out.push(NetLogEntry {
                url: entry.url.chars().take(2048).collect(),
                method: entry.method.chars().take(24).collect(),
                status: entry.status,
                from_cache: entry.from_cache,
                content_type: entry.content_type.chars().take(128).collect(),
                size_bytes: entry.size_bytes,
                encoded_body_size: entry.encoded_body_size,
                transfer_size: entry.transfer_size,
                duration_ms: entry.duration_ms,
            });
        }
        for child in tab.frames.child_tabs() {
            Self::collect_network(child, depth + 1, out);
        }
    }

    pub(super) fn collect(tab: &Tab, panel: DevToolsTab) -> Self {
        let mut info = Self::default();
        match panel {
            DevToolsTab::Console => {
                Self::collect_console(tab, "", 0, &mut info.console);
            }
            DevToolsTab::Network => {
                Self::collect_network(tab, 0, &mut info.network);
            }
            DevToolsTab::Elements => {
                let Some(doc) = tab.doc() else { return info };
                if let Some(id) = doc.document_element() {
                    info.walk(doc, id, 0, &mut 4096);
                }
                let target = tab
                    .inspected_node
                    .or_else(|| tab.interaction.hovered.iter().copied().max_by_key(|n| n.0))
                    .or_else(|| doc.body());
                if let Some(id) = target.filter(|n| n.0 < doc.nodes.len()) {
                    info.node = Some(if let Some(el) = doc.as_element(id) {
                        let tag: String = el.tag_name.chars().take(128).collect();
                        match &el.id {
                            Some(ident) => {
                                format!("<{tag}#{}>", ident.chars().take(128).collect::<String>())
                            }
                            None => format!("<{tag}>"),
                        }
                    } else {
                        String::from("node")
                    });
                    if let Some(st) = tab.styles.get(&id) {
                        let rect = tab
                            .layout
                            .as_ref()
                            .and_then(|l| l.node_bounds.get(&id).copied())
                            .unwrap_or_default();
                        info.computed = vec![
                            format!("display: {:?} | pos: {:?}", st.display, st.position),
                            format!(
                                "box: {:.0} × {:.0} px @ ({:.0}, {:.0})",
                                rect.width, rect.height, rect.x, rect.y
                            ),
                            format!(
                                "font: {:.1}px {:.128} (w:{})",
                                st.font_size, st.font_family, st.font_weight
                            ),
                            format!(
                                "color: rgba({},{},{},{})",
                                st.color.r, st.color.g, st.color.b, st.color.a
                            ),
                        ];
                    }
                }
            }
        }
        info
    }
}
fn clear_console_tree(tab: &mut Tab, depth: usize) {
    if depth > 4 {
        return;
    }
    if let Some(js) = &mut tab.js {
        js.console.clear();
    }
    for child in tab.frames.child_tabs_mut() {
        clear_console_tree(child, depth + 1);
    }
}

impl Tab {
    pub(crate) fn inspector(&self, panel: DevToolsTab) -> Cow<'_, Inspector> {
        if let Some(worker) = &self.worker {
            Cow::Borrowed(&worker.inspector)
        } else {
            Cow::Owned(Inspector::collect(self, panel))
        }
    }

    pub(crate) fn clear_console(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.clear_console();
            return;
        }
        clear_console_tree(self, 0);
        self.needs_repaint = true;
    }
}
