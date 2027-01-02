//! Bounded DevTools data for the currently visible panel. Never give a
//! window thread a reference to a live document or a JavaScript heap.
use super::*;
use crate::ui::DevToolsTab;
use ferrum_html::NodeKind;
use std::borrow::Cow;
use std::collections::HashSet;

pub(crate) const MAX_INSPECTOR_NET_ROWS: usize = 128;
pub(crate) const MAX_INSPECTOR_SOURCES: usize = 32;
pub(crate) const MAX_INSPECTOR_SOURCE_LINES: usize = 200;
pub(crate) const MAX_INSPECTOR_BREAKPOINTS: usize = 64;
pub(crate) const MAX_INSPECTOR_STORAGE_ROWS: usize = 64;
pub(crate) const MAX_INSPECTOR_A11Y_ROWS: usize = 256;

#[derive(Clone, Default)]
pub struct A11ySummaryRow {
    pub depth: u32,
    pub dom_node: u32,
    pub role: String,
    pub name: String,
    pub states: String,
    pub bounds: String,
}

#[derive(Clone, Default)]
pub struct SourceSummary {
    pub url: String,
    pub lines: u32,
    pub has_source_map: bool,
    pub preview: Vec<(u32, String)>,
}

#[derive(Clone, Default)]
pub struct BreakpointSummary {
    pub id: u64,
    pub url: String,
    pub line: u32,
    pub enabled: bool,
    pub hit_count: u32,
}

#[derive(Clone, Default)]
pub struct PauseSummary {
    pub reason: String,
    pub url: String,
    pub line: u32,
    pub column: u32,
    pub frames: Vec<String>,
    pub scopes: Vec<(String, Vec<(String, String)>)>,
}

#[derive(Clone, Default)]
pub struct ApplicationSnapshot {
    pub origin: String,
    pub local_storage: Vec<(String, String)>,
    pub session_storage: Vec<(String, String)>,
    pub local_bytes: usize,
    pub session_bytes: usize,
    pub cookie_count: usize,
    pub cookie_preview: String,
    pub indexed_db_bytes: usize,
    pub cache_api_bytes: usize,
    pub opfs_bytes: usize,
}

#[derive(Clone, Default)]
pub struct Inspector {
    pub rows: Vec<(usize, bool, String)>,
    pub node: Option<String>,
    pub computed: Vec<String>,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetLogEntry>,
    pub network_collected: bool,
    pub perf: Option<PerfSnapshot>,
    pub sources: Vec<SourceSummary>,
    pub breakpoints: Vec<BreakpointSummary>,
    pub pause_state: Option<PauseSummary>,
    pub application: Option<ApplicationSnapshot>,
    pub a11y_rows: Vec<A11ySummaryRow>,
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
            DevToolsTab::Sources => {
                if let Some(js) = &tab.js {
                    for src in js.debugger.sources.iter().take(MAX_INSPECTOR_SOURCES) {
                        let total_lines = src.text.lines().count() as u32;
                        let preview = src
                            .text
                            .lines()
                            .enumerate()
                            .take(MAX_INSPECTOR_SOURCE_LINES)
                            .map(|(i, line)| {
                                (
                                    i as u32 + 1,
                                    line.chars().take(180).collect::<String>(),
                                )
                            })
                            .collect();
                        info.sources.push(SourceSummary {
                            url: src.url.chars().take(512).collect(),
                            lines: total_lines,
                            has_source_map: src.source_map.is_some(),
                            preview,
                        });
                    }
                    for bp in js.debugger.breakpoints.iter().take(MAX_INSPECTOR_BREAKPOINTS) {
                        info.breakpoints.push(BreakpointSummary {
                            id: bp.id,
                            url: bp.url.chars().take(512).collect(),
                            line: bp.line,
                            enabled: bp.enabled,
                            hit_count: bp.hit_count,
                        });
                    }
                    if let Some(p) = &js.debugger.paused {
                        let frames = p
                            .frames
                            .iter()
                            .take(16)
                            .map(|f| {
                                let label = if let (Some(mu), Some(ml)) = (&f.mapped_url, f.mapped_line) {
                                    format!("{} ({mu}:{ml})", f.function_name)
                                } else {
                                    format!("{} ({}:{})", f.function_name, f.url, f.line)
                                };
                                label.chars().take(256).collect()
                            })
                            .collect();
                        let scopes = p
                            .frames
                            .first()
                            .map(|f| {
                                f.scopes
                                    .iter()
                                    .take(4)
                                    .map(|sc| {
                                        let entries = sc
                                            .entries
                                            .iter()
                                            .take(24)
                                            .map(|e| {
                                                (
                                                    e.name.chars().take(64).collect(),
                                                    e.value.chars().take(120).collect(),
                                                )
                                            })
                                            .collect();
                                        (sc.kind.clone(), entries)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        info.pause_state = Some(PauseSummary {
                            reason: p.reason.label(),
                            url: p.url.chars().take(512).collect(),
                            line: p.line,
                            column: p.column,
                            frames,
                            scopes,
                        });
                    }
                }
            }
            DevToolsTab::Application => {
                let (local_storage, session_storage, local_bytes, session_bytes) = tab
                    .js
                    .as_ref()
                    .map(|js| js.storage_inspector_snapshot(MAX_INSPECTOR_STORAGE_ROWS))
                    .unwrap_or_default();
                let cookie_count = tab.http.cookies.count_for_url(&tab.url);
                let cookie_preview = tab
                    .http
                    .cookies
                    .cookie_header_for_js(&tab.url)
                    .chars()
                    .take(256)
                    .collect();
                info.application = Some(ApplicationSnapshot {
                    origin: tab.url.origin(),
                    local_storage: local_storage
                        .into_iter()
                        .map(|(k, v)| (k.chars().take(96).collect(), v.chars().take(160).collect()))
                        .collect(),
                    session_storage: session_storage
                        .into_iter()
                        .map(|(k, v)| (k.chars().take(96).collect(), v.chars().take(160).collect()))
                        .collect(),
                    local_bytes,
                    session_bytes,
                    cookie_count,
                    cookie_preview,
                    indexed_db_bytes: 0,
                    cache_api_bytes: 0,
                    opfs_bytes: 0,
                });
            }
            DevToolsTab::Accessibility => {
                if let (Some(doc), Some(layout)) = (tab.doc(), tab.layout.as_deref()) {
                    let focused = tab.interaction.focused;
                    let tree = ferrum_layout::a11y::build_a11y_tree(doc, layout, focused);
                    let mut stack = vec![(tree.root, 0u32)];
                    while let Some((nid, depth)) = stack.pop() {
                        if info.a11y_rows.len() >= MAX_INSPECTOR_A11Y_ROWS {
                            break;
                        }
                        if let Some(node) = tree.node(nid) {
                            let mut st = Vec::new();
                            if node.states.focused { st.push("focused"); }
                            if node.states.disabled { st.push("disabled"); }
                            if node.states.required { st.push("required"); }
                            if node.states.invalid { st.push("invalid"); }
                            if node.states.hidden { st.push("hidden"); }
                            if node.states.readonly { st.push("readonly"); }
                            if node.states.expanded == Some(true) { st.push("expanded"); }
                            if node.states.selected == Some(true) { st.push("selected"); }
                            if matches!(node.states.checked, Some(ferrum_layout::a11y::CheckedState::True)) {
                                st.push("checked");
                            }
                            info.a11y_rows.push(A11ySummaryRow {
                                depth,
                                dom_node: node.dom_node.0 as u32,
                                role: format!("{:?}", node.role),
                                name: node.name.chars().take(120).collect(),
                                states: st.join(","),
                                bounds: format!(
                                    "{:.0}x{:.0}@{:.0},{:.0}",
                                    node.bounds.width, node.bounds.height, node.bounds.x, node.bounds.y
                                ),
                            });
                            for &child in node.children.iter().rev() {
                                stack.push((child, depth + 1));
                            }
                        }
                    }
                }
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
                if let Some(id) = target.filter(|&n| doc.contains(n)) {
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

    pub fn debug_toggle_breakpoint(&mut self, url: &str, line: u32) {
        if let Some(worker) = &mut self.worker {
            worker.debug_toggle_breakpoint(url.to_owned(), line);
            return;
        }
        if let Some(js) = &mut self.js {
            js.debugger.toggle_breakpoint(url, line);
        }
        self.needs_repaint = true;
    }

    pub fn debug_command(&mut self, cmd: u8) {
        if let Some(worker) = &mut self.worker {
            worker.debug_command(cmd);
            return;
        }
        if let Some(js) = &mut self.js {
            js.debugger.apply_ui_command(cmd);
        }
        self.needs_repaint = true;
    }
}
