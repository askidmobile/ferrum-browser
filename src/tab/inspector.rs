//! Bounded DevTools data for the currently visible panel. Never give a
//! window thread a reference to a live document or a JavaScript heap.
use super::*;
use crate::ui::DevToolsTab;
use ferrum_html::NodeKind;
use std::borrow::Cow;
use std::collections::HashSet;

pub(crate) const MAX_INSPECTOR_NET_ROWS: usize = 128;

#[derive(Clone, Default)]
pub struct Inspector {
    pub rows: Vec<(usize, bool, String)>,
    pub node: Option<String>,
    pub computed: Vec<String>,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetLogEntry>,
    pub network_collected: bool,
    pub perf: Option<PerfSnapshot>,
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

    fn gather_network_candidates(
        tab: &Tab,
        depth: usize,
        now_ms: u64,
        seen_ids: &mut HashSet<u64>,
        out: &mut Vec<NetLogEntry>,
    ) {
        if depth > 4 {
            return;
        }
        let is_subframe = depth > 0 || tab.frames.context.is_some();
        let slice_start = tab
            .net_logs
            .len()
            .saturating_sub(MAX_INSPECTOR_NET_ROWS * 2);
        // Iterate newest-first so duplicate IDs in `tab.net_logs` resolve to
        // the latest state (`trim_network_entries` restores chronological order).
        for entry in tab.net_logs[slice_start..].iter().rev() {
            if entry.id != 0 && !seen_ids.insert(entry.id) {
                continue;
            }
            let duration_ms = if entry.state.is_active() {
                now_ms.saturating_sub(entry.started_ms)
            } else {
                entry.duration_ms
            };
            out.push(NetLogEntry {
                id: entry.id,
                state: entry.state,
                kind: entry.kind,
                url: entry.url.chars().take(2048).collect(),
                method: entry.method.chars().take(24).collect(),
                status: entry.status,
                from_cache: entry.from_cache,
                content_type: entry.content_type.chars().take(128).collect(),
                size_bytes: entry.size_bytes,
                encoded_body_size: entry.encoded_body_size,
                transfer_size: entry.transfer_size,
                started_ms: entry.started_ms,
                duration_ms,
                is_subframe: entry.is_subframe || is_subframe,
            });
        }
        // Also make sure any older still-active rows before `slice_start` are retained!
        for entry in tab.net_logs[..slice_start].iter().rev() {
            if !entry.state.is_active() {
                continue;
            }
            if entry.id != 0 && !seen_ids.insert(entry.id) {
                continue;
            }
            out.push(NetLogEntry {
                id: entry.id,
                state: entry.state,
                kind: entry.kind,
                url: entry.url.chars().take(2048).collect(),
                method: entry.method.chars().take(24).collect(),
                status: entry.status,
                from_cache: entry.from_cache,
                content_type: entry.content_type.chars().take(128).collect(),
                size_bytes: entry.size_bytes,
                encoded_body_size: entry.encoded_body_size,
                transfer_size: entry.transfer_size,
                started_ms: entry.started_ms,
                duration_ms: now_ms.saturating_sub(entry.started_ms),
                is_subframe: entry.is_subframe || is_subframe,
            });
        }
        if let Some(js) = &tab.js {
            for tr in js.collect_active_transfers() {
                if tr.id != 0 && !seen_ids.insert(tr.id) {
                    continue;
                }
                let mut entry = NetLogEntry::from_js_transfer(tr, is_subframe);
                entry.url = entry.url.chars().take(2048).collect();
                entry.method = entry.method.chars().take(24).collect();
                entry.content_type = entry.content_type.chars().take(128).collect();
                entry.duration_ms = now_ms.saturating_sub(entry.started_ms);
                out.push(entry);
            }
        }
        for child in tab.frames.child_tabs() {
            Self::gather_network_candidates(child, depth + 1, now_ms, seen_ids, out);
        }
    }

    pub(crate) fn trim_network_entries(entries: &mut Vec<NetLogEntry>, cap: usize) {
        entries.sort_by_key(|e| (e.started_ms, e.id));
        if entries.len() <= cap {
            return;
        }
        let mut to_drop = entries.len() - cap;
        entries.retain(|e| {
            if to_drop > 0 && !e.state.is_active() {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
        if entries.len() > cap {
            let extra = entries.len() - cap;
            entries.drain(..extra);
        }
    }

    pub(crate) fn collect_network_tree(tab: &Tab) -> Vec<NetLogEntry> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let now_ms = net_now_ms();
        Self::gather_network_candidates(tab, 0, now_ms, &mut seen, &mut out);
        Self::trim_network_entries(&mut out, MAX_INSPECTOR_NET_ROWS);
        out
    }

    pub(super) fn collect(tab: &Tab, panel: DevToolsTab) -> Self {
        let mut info = Self::default();
        if panel == DevToolsTab::Network || tab.preserve_net_log {
            info.network = Self::collect_network_tree(tab);
            info.network_collected = true;
        }
        match panel {
            DevToolsTab::Console => {
                Self::collect_console(tab, "", 0, &mut info.console);
            }
            DevToolsTab::Network => {}
            DevToolsTab::Performance => {
                info.perf = Some(tab.collect_perf_snapshot());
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

fn clear_net_log_tree(tab: &mut Tab, depth: usize) {
    if depth > 4 {
        return;
    }
    // Keep only actively in-flight rows so later completions still match by ID,
    // or clear completed/canceled/failed rows immediately.
    tab.net_logs.retain(|e| e.state.is_active());
    tab.bump_net_ledger();
    for child in tab.frames.child_tabs_mut() {
        clear_net_log_tree(child, depth + 1);
    }
}

fn set_preserve_net_log_tree(tab: &mut Tab, preserve: bool, depth: usize) {
    if depth > 4 {
        return;
    }
    tab.preserve_net_log = preserve;
    if preserve {
        tab.bump_net_ledger();
    }
    for child in tab.frames.child_tabs_mut() {
        set_preserve_net_log_tree(child, preserve, depth + 1);
    }
}

fn clear_perf_log_tree(tab: &mut Tab, depth: usize) {
    if depth > 4 {
        return;
    }
    if let Some(js) = &mut tab.js {
        js.clear_long_tasks();
    }
    tab.retained_child_long_tasks.clear();
    tab.telemetry.scroll_blit_attempts = 0;
    tab.telemetry.scroll_blit_hits_window = 0;
    tab.telemetry.style_recalcs = 0;
    tab.telemetry.layout_passes = 0;
    tab.telemetry.paint_passes = 0;
    for child in tab.frames.child_tabs_mut() {
        clear_perf_log_tree(child, depth + 1);
    }
}

impl Tab {
    pub fn inspector(&self, panel: DevToolsTab) -> Cow<'_, Inspector> {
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

    pub fn clear_net_log(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.clear_net_log();
            self.needs_repaint = true;
            return;
        }
        clear_net_log_tree(self, 0);
        self.needs_repaint = true;
    }

    pub fn set_preserve_net_log(&mut self, preserve: bool) {
        self.preserve_net_log = preserve;
        if let Some(worker) = &mut self.worker {
            worker.set_preserve_net_log(preserve);
            self.needs_repaint = true;
            return;
        }
        set_preserve_net_log_tree(self, preserve, 0);
        self.needs_repaint = true;
    }

    pub fn preserve_net_log(&self) -> bool {
        self.preserve_net_log
    }

    pub fn clear_perf_log(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.clear_perf_log();
            self.needs_repaint = true;
            return;
        }
        clear_perf_log_tree(self, 0);
        self.needs_repaint = true;
    }
}
