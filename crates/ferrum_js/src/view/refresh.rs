//! Synchronous layout reads share the stylesheet cache and layout code used
//! by the painter. Invalidation is tied to the document mutation generation.
use super::{BoxMetrics, PendingPaintProvenance, View};
use crate::JsRuntime;
use ferrum_css::{ComputedStyle, InteractionState, MediaViewport, Stylesheet, parse_stylesheet};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_layout::{
    LayoutContext, LayoutNode, LayoutTree, build_layout_tree, measure_text_control,
};
use ferrum_render::FontSystem;
use std::cell::Cell;
use std::collections::HashMap;
use std::borrow::Cow;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Identifies the DOM/viewport state that produced the cached stylesheet list.
/// Class/style attribute toggles bump only the dirty/visual generations, so
/// repeated passes on such mutations still reuse the collected list. All
/// fields are small `Copy` values: a lookup allocates nothing. `external` is
/// guarded by `external_revision`, so a Vec replacement (even one reusing
/// sheet pointers after free/realloc, ABA) always invalidates the cache.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SheetCacheKey {
    epoch: u64,
    layout_generation: u64,
    viewport: (u32, u32, bool, bool),
    scripting: bool,
    shadow: bool,
    external_revision: u64,
    external_len: usize,
}

struct SheetCache {
    key: SheetCacheKey,
    /// Owned copy of the CSP source compared by content on lookup; avoids
    /// cloning the policy string on every hit.
    csp: Option<String>,
    sheets: Rc<[Rc<Stylesheet>]>,
}

/// Per-event-turn allowance for forced style-only recomputes after the
/// style/layout time budget is exhausted.
const STYLE_FLUSH_BUDGET: u8 = 8;
/// Extra geometry measurements reserved for pending style-only layout changes.
const STYLE_MEASUREMENT_BUDGET: u8 = 2;

#[derive(Default)]
pub struct StyleSources {
    inline: HashMap<NodeId, (String, Rc<Stylesheet>)>,
    external: Vec<(usize, Rc<Stylesheet>)>,
    pub interaction: InteractionState,
    adopted: HashMap<(NodeId, Option<NodeId>), (String, Rc<Stylesheet>)>,
    cache: Option<SheetCache>,
    external_revision: u64,
}

// A large stylesheet is usually a single text node. Borrow it while validating
// the CSP and comparing with the previous source, and retain the previous owned
// string on a hit. Multiple text nodes still follow DOM textContent semantics.
fn style_text(doc: &Document, id: NodeId) -> Cow<'_, str> {
    let node = &doc.nodes[id.0];
    if let Some(child) = node.first_child && node.last_child == Some(child)
        && let NodeKind::Text(text) = &doc.nodes[child.0].kind
    {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(doc.text_content(id))
    }
}

impl StyleSources {
    pub(crate) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.inline.retain(|node, _| !freed.contains(node));
        self.adopted.retain(|(node, scope), _| {
            !freed.contains(node) && scope.is_none_or(|scope| !freed.contains(&scope))
        });
        self.cache = None;
    }
    /// Replacement stylesheets already parsed by the network layer (mirroring
    /// a child document or syncing loaded links). Only a real pointer/order
    /// change bumps the revision and invalidates the collected-sheet cache.
    pub fn set_external(&mut self, sheets: &[(usize, Rc<Stylesheet>)]) {
        let unchanged = self.external.len() == sheets.len()
            && self
                .external
                .iter()
                .zip(sheets)
                .all(|((ao, as_), (bo, bs))| ao == bo && Rc::ptr_eq(as_, bs));
        if unchanged {
            return;
        }
        self.external.clear();
        self.external.extend(sheets.iter().cloned());
        self.external_revision = self.external_revision.wrapping_add(1).max(1);
        self.cache = None;
    }
    pub fn push_external(&mut self, order: usize, sheet: Rc<Stylesheet>) {
        self.external.push((order, sheet));
        self.external_revision = self.external_revision.wrapping_add(1).max(1);
        self.cache = None;
    }
    pub fn set_inline(&mut self, inline: HashMap<NodeId, (String, Rc<Stylesheet>)>) {
        self.inline = inline;
        self.cache = None;
    }
    pub fn external(&self) -> &[(usize, Rc<Stylesheet>)] {
        &self.external
    }
    pub fn active(el: &ferrum_html::ElementData, viewport: MediaViewport) -> bool {
        el.get_attr("disabled").is_none()
            && el.get_attr("type").is_none_or(|v| v.trim().is_empty() || v.trim().eq_ignore_ascii_case("text/css"))
            && el.get_attr("media").is_none_or(|v| {
                v.trim().is_empty() || ferrum_css::parser::matches_media_query(v, viewport)
            })
    }

    pub fn collect(
        &mut self,
        doc: &Document,
        scripting: bool,
        csp: Option<&ferrum_net::CspPolicy>,
    ) -> Vec<Rc<Stylesheet>> {
        self.collect_at(doc, scripting, csp, MediaViewport::default()).to_vec()
    }

    pub fn collect_at(
        &mut self,
        doc: &Document,
        scripting: bool,
        csp: Option<&ferrum_net::CspPolicy>,
        viewport: MediaViewport,
    ) -> Rc<[Rc<Stylesheet>]> {
        let viewport_key = (
            viewport.width.to_bits(),
            viewport.height.to_bits(),
            viewport.dark_mode,
            viewport.reduced_motion,
        );
        let shadow = doc.has_shadow_trees();
        if let Some(cache) = &self.cache {
            let key = cache.key;
            if key.epoch == doc.epoch.get()
                && key.layout_generation == doc.layout_generation
                && key.viewport == viewport_key
                && key.scripting == scripting
                && key.shadow == shadow
                && key.external_revision == self.external_revision
                && key.external_len == self.external.len()
                && cache.csp.as_deref() == csp.map(|p| p.raw.as_str())
            {
                return Rc::clone(&cache.sheets);
            }
        }
        let mut fetched: HashMap<(NodeId, &str), &Rc<Stylesheet>> = HashMap::new();
        for (_, sheet) in &self.external {
            if let Some((node, key)) = &sheet.owner {
                fetched.insert((*node, key.as_str()), sheet);
            }
        }
        let mut combined_sheets = Vec::new();
        let mut old_inline = std::mem::take(&mut self.inline);
        for (nid, scope) in doc.active_elements(scripting) {
            let Some(el) = doc.as_element(nid) else {
                continue;
            };
            if matches!(el.tag_name.as_str(), "link" | "style") && !Self::active(el, viewport) {
                continue;
            }
            let external = |href: &str| {
                let sheet = fetched.get(&(nid, href))?;
                if sheet.scope == scope {
                    Some(Rc::clone(sheet))
                } else {
                    let mut copy = sheet.as_ref().clone();
                    copy.scope = scope;
                    Some(Rc::new(copy))
                }
            };
            if el.tag_name == "style" {
                let text = style_text(doc, nid);
                if text.trim().is_empty()
                    || csp.is_some_and(|p| !p.allows_style_source(el.get_attr("nonce"), &text))
                {
                    continue;
                }
                let (source, sheet) = old_inline
                    .remove(&nid)
                    .filter(|(prev, sheet)| prev.as_str() == text && sheet.scope == scope)
                    .unwrap_or_else(|| {
                        let mut sheet = parse_stylesheet(&text);
                        sheet.scope = scope;
                        (text.into_owned(), Rc::new(sheet))
                    });
                self.inline.insert(nid, (source, Rc::clone(&sheet)));
                // @imports precede the enclosing sheet's declarations.
                combined_sheets.extend(
                    sheet
                        .import_rules
                        .iter()
                        .filter(|imp| imp.is_active(viewport))
                        .filter_map(|imp| external(&imp.url)),
                );
                combined_sheets.push(sheet);
            } else if el.tag_name == "link"
                && el.get_attr("disabled").is_none()
                && el.get_attr("rel").is_some_and(|r| {
                    r.split_ascii_whitespace()
                        .any(|s| s.eq_ignore_ascii_case("stylesheet"))
                })
                && let Some(sheet) = el.get_attr("href").and_then(external)
            {
                combined_sheets.push(sheet);
            }
        }
        // Constructable stylesheets adopted via `document.adoptedStyleSheets` and
        // `shadowRoot.adoptedStyleSheets` participate after DOM `<style>`/`<link>`
        // in their respective document or shadow root scope.
        let mut old_adopted = std::mem::take(&mut self.adopted);
        for (style_nid, scope) in doc.all_adopted_stylesheets() {
            let text = style_text(doc, style_nid);
            if text.trim().is_empty() {
                continue;
            }
            let key = (style_nid, scope);
            let (source, sheet) = old_adopted
                .remove(&key)
                .filter(|(prev, sheet)| prev.as_str() == text && sheet.scope == scope)
                .or_else(|| {
                    self.adopted
                        .get(&key)
                        .filter(|(prev, sheet)| prev.as_str() == text && sheet.scope == scope)
                        .cloned()
                })
                .unwrap_or_else(|| {
                    let mut sheet = parse_stylesheet(&text);
                    sheet.scope = scope;
                    (text.into_owned(), Rc::new(sheet))
                });
            self.adopted.insert(key, (source, Rc::clone(&sheet)));
            combined_sheets.push(sheet);
        }
        let ui = (self.external_revision, self.external.len());
        let key = SheetCacheKey {
            epoch: doc.epoch.get(),
            layout_generation: doc.layout_generation,
            viewport: viewport_key,
            scripting,
            shadow,
            external_revision: ui.0,
            external_len: ui.1,
        };
        let sheets: Rc<[Rc<Stylesheet>]> = Rc::from(combined_sheets);
        self.cache = Some(SheetCache {
            key,
            csp: csp.map(|p| p.raw.clone()),
            sheets: Rc::clone(&sheets),
        });
        sheets
    }
}
fn style_stage_detail(rendering: bool, styled: usize) -> String {
    if rendering {
        format!("Observer style ({styled} styled)")
    } else {
        format!("Forced style ({styled} styled)")
    }
}

fn layout_stage_detail(rendering: bool, styled: usize, suffix: &str) -> String {
    let prefix = if rendering { "Observer layout" } else { "Forced layout" };
    if suffix.is_empty() {
        format!("{prefix} ({styled} styled)")
    } else {
        format!("{prefix} ({styled} styled, {suffix})")
    }
}

fn visit_into(
    boxes: &mut HashMap<NodeId, BoxMetrics>,
    doc: &Document,
    node: &LayoutNode,
    fonts: &mut FontSystem,
) -> ferrum_layout::ScrollExtent {
    let client = node.dims.padding_box();
    let extent = node.scroll_content_extent(|child| visit_into(boxes, doc, child, fonts));
    if let Some(id) = node.dom_node {
        let limit_x = node.horizontal_scroll_limit(extent);
        let limit_y = node.vertical_scroll_limit(extent);
        let mut m = BoxMetrics {
            content_width: node.dims.content.width,
            content_height: node.dims.content.height,
            client_width: client.width,
            client_height: client.height,
            left: node.dims.border.left + node.dims.scrollbar.left,
            top: node.dims.border.top + node.dims.scrollbar.top,
            margin: node.dims.margin,
            scroll_width: client.width + limit_x.abs(),
            scroll_left_min: limit_x.min(0.),
            scroll_height: client.height + limit_y.abs(),
            scroll_top_min: limit_y.min(0.),
        };
        if let Some(e) = doc.as_element(id)
            && e.tag_name == "textarea"
        {
            let (w, h) = measure_text_control(fonts, node, e);
            let pad = node.dims.padding;
            m.scroll_height = m.scroll_height.max(h + pad.top + pad.bottom);
            m.scroll_width = m.scroll_width.max(w + pad.left + pad.right);
        }
        boxes.insert(id, m);
    }
    node.propagated_scroll_extent(extent)
}
fn visit(view: &mut View, doc: &Document, node: &LayoutNode, fonts: &mut FontSystem) -> ferrum_layout::ScrollExtent {
    visit_capture(view, doc, node, fonts)
}

/// Full capture walk: rebuilds `boxes` and relative scroll extents for every
/// box in the tree.
fn visit_capture(
    view: &mut View,
    doc: &Document,
    node: &LayoutNode,
    fonts: &mut FontSystem,
) -> ferrum_layout::ScrollExtent {
    let client = node.dims.padding_box();
    let extent = node.scroll_content_extent(|child| visit_capture(view, doc, child, fonts));
    if let Some(id) = node.dom_node {
        let limit_x = node.horizontal_scroll_limit(extent);
        let limit_y = node.vertical_scroll_limit(extent);
        let mut m = BoxMetrics {
            content_width: node.dims.content.width,
            content_height: node.dims.content.height,
            client_width: client.width,
            client_height: client.height,
            left: node.dims.border.left + node.dims.scrollbar.left,
            top: node.dims.border.top + node.dims.scrollbar.top,
            margin: node.dims.margin,
            scroll_width: client.width + limit_x.abs(),
            scroll_left_min: limit_x.min(0.),
            scroll_height: client.height + limit_y.abs(),
            scroll_top_min: limit_y.min(0.),
        };
        if let Some(e) = doc.as_element(id)
            && e.tag_name == "textarea"
        {
            let (w, h) = measure_text_control(fonts, node, e);
            let pad = node.dims.padding;
            m.scroll_height = m.scroll_height.max(h + pad.top + pad.bottom);
            m.scroll_width = m.scroll_width.max(w + pad.left + pad.right);
        }
        view.boxes.insert(id, m);
        let bb = node.dims.border_box();
        view.scroll_extents.insert(
            id,
            ferrum_layout::ScrollExtent {
                left: extent.left - bb.x,
                top: extent.top - bb.y,
                right: extent.right - bb.x,
                bottom: extent.bottom - bb.y,
            },
        );
    }
    node.propagated_scroll_extent(extent)
}

/// Delta capture walk: recomputes boxes for boxes laid out after the captured
/// base epoch (including intermediate chained container rounds); wholesale-
/// reused element subtrees keep their cached metrics and return their stored
/// relative scroll extent. Returns `None` when a reused subtree has no cached
/// extent (caller falls back to a full capture).
fn visit_delta(
    view: &mut View,
    doc: &Document,
    node: &LayoutNode,
    fonts: &mut FontSystem,
    base_epoch: u64,
    is_root: bool,
) -> Option<ferrum_layout::ScrollExtent> {
    let fresh = is_root || node.dom_node.is_none() || node.laid_out_after(base_epoch);
    if !fresh {
        let id = node.dom_node?;
        let rel = *view.scroll_extents.get(&id)?;
        view.boxes.get(&id)?;
        let bb = node.dims.border_box();
        return Some(ferrum_layout::ScrollExtent {
            left: rel.left + bb.x,
            top: rel.top + bb.y,
            right: rel.right + bb.x,
            bottom: rel.bottom + bb.y,
        });
    }
    let client = node.dims.padding_box();
    let mut failed = false;
    let extent = node.scroll_content_extent(|child| {
        match visit_delta(view, doc, child, fonts, base_epoch, false) {
            Some(e) => e,
            None => {
                failed = true;
                ferrum_layout::ScrollExtent {
                    left: client.x,
                    top: client.y,
                    right: client.right(),
                    bottom: client.bottom(),
                }
            }
        }
    });
    if failed {
        return None;
    }
    if let Some(id) = node.dom_node {
        let limit_x = node.horizontal_scroll_limit(extent);
        let limit_y = node.vertical_scroll_limit(extent);
        let mut m = BoxMetrics {
            content_width: node.dims.content.width,
            content_height: node.dims.content.height,
            client_width: client.width,
            client_height: client.height,
            left: node.dims.border.left + node.dims.scrollbar.left,
            top: node.dims.border.top + node.dims.scrollbar.top,
            margin: node.dims.margin,
            scroll_width: client.width + limit_x.abs(),
            scroll_left_min: limit_x.min(0.),
            scroll_height: client.height + limit_y.abs(),
            scroll_top_min: limit_y.min(0.),
        };
        if let Some(e) = doc.as_element(id)
            && e.tag_name == "textarea"
        {
            let (w, h) = measure_text_control(fonts, node, e);
            let pad = node.dims.padding;
            m.scroll_height = m.scroll_height.max(h + pad.top + pad.bottom);
            m.scroll_width = m.scroll_width.max(w + pad.left + pad.right);
        }
        view.boxes.insert(id, m);
        let bb = node.dims.border_box();
        view.scroll_extents.insert(
            id,
            ferrum_layout::ScrollExtent {
                left: extent.left - bb.x,
                top: extent.top - bb.y,
                right: extent.right - bb.x,
                bottom: extent.bottom - bb.y,
            },
        );
    }
    Some(node.propagated_scroll_extent(extent))
}

impl View {
    pub fn invalidate(&mut self) {
        self.generation = None;
        self.visual_generation = None;
        self.style_generation = None;
        self.pending_style_layout = false;
        self.pending_style_layout_nodes.clear();
        self.pending_style_layout_ancestors.clear();
        self.pending_style_layout_all = false;
        self.fallback_styles.clear();
        self.fallback_key = None;
        self.prepared = false;
        self.paint_only_prepared = false;
        self.captured_epoch = None;
    }

    /// A geometry read or ResizeObserver may already have produced the
    /// tree for this paint. Only offer that result once and verify every
    /// cascade input before the tab updates its interaction snapshot.
    pub fn take_prepared(
        &mut self,
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
    ) -> Option<Rc<LayoutTree>> {
        if std::mem::take(&mut self.prepared)
            && self.visual_generation == Some(doc.visual_generation)
            && self.cascade.covers(sheets, viewport)
            && &self.sources.interaction == interaction
        {
            self.layout.clone()
        } else {
            self.paint_only_prepared = false;
            None
        }
    }
    /// True once after `take_prepared` when the snapshot came from a
    /// paint-only fast path; the host has already applied the deferred tree
    /// patches before calling this.
    pub fn take_paint_only_prepared(&mut self) -> bool {
        std::mem::take(&mut self.paint_only_prepared)
    }
    pub(crate) fn begin_tick(&mut self) {
        self.layout_cost = Duration::ZERO;
        self.pending_measurements = 3;
        self.pending_style_flushes = STYLE_FLUSH_BUDGET;
        self.pending_style_measurements = STYLE_MEASUREMENT_BUDGET;
        self.positioned_measurements = 2;
        self.overflow_measurements = 16;
    }

    /// Collects active stylesheets for `doc`. `StyleSources::collect_at` caches
    /// the collected list across style-only reads until a stylesheet-affecting
    /// input changes (document epoch, layout generation, viewport/dark/reduced,
    /// scripting, shadow flag, external revision/order, CSP content).
    fn style_sheets(
        &mut self,
        doc: &Document,
        scripting: bool,
        csp: Option<&ferrum_net::CspPolicy>,
        viewport: MediaViewport,
    ) -> Rc<[Rc<Stylesheet>]> {
        self.sources.collect_at(doc, scripting, csp, viewport)
    }

    /// Records that `node` had a layout-affecting style change in a style-only
    /// flush. Keeps the changed nodes and their ancestors so a read is related
    /// when it targets a changed node, its ancestor, or its descendant, while
    /// unrelated siblings stay unrelated.
    pub(crate) fn record_pending_style_layout(&mut self, doc: &Document, node: NodeId) {
        if !self.pending_style_layout {
            self.pending_style_layout = true;
            self.pending_style_layout_nodes.clear();
            self.pending_style_layout_ancestors.clear();
            self.pending_style_layout_all = false;
        }
        if self.pending_style_layout_all {
            return;
        }
        if self.pending_style_layout_nodes.contains(&node) {
            return;
        }
        if self.pending_style_layout_nodes.len() >= 256 {
            self.pending_style_layout_all = true;
            self.pending_style_layout_nodes.clear();
            self.pending_style_layout_ancestors.clear();
            return;
        }
        self.pending_style_layout_nodes.insert(node);
        let mut cur = doc.assigned_slot(node).or_else(|| {
            doc.nodes
                .get(node.0)
                .and_then(|n| n.parent)
        });
        let mut steps = 0usize;
        let limit = doc.nodes.len().saturating_add(8);
        while let Some(id) = cur {
            self.pending_style_layout_ancestors.insert(id);
            if self.pending_style_layout_ancestors.len() > 256 {
                self.pending_style_layout_all = true;
                self.pending_style_layout_nodes.clear();
                self.pending_style_layout_ancestors.clear();
                return;
            }
            steps += 1;
            if steps > limit {
                // A malformed/very deep chain: treat all nodes as affected
                // instead of silently dropping ancestors above a fixed cap.
                self.pending_style_layout_all = true;
                self.pending_style_layout_nodes.clear();
                self.pending_style_layout_ancestors.clear();
                return;
            }
            cur = doc
                .assigned_slot(id)
                .or_else(|| doc.nodes.get(id.0).and_then(|n| n.parent))
                .or_else(|| doc.shadow(id).map(|root| root.host));
        }
    }

    pub fn capture(
        &mut self,
        doc: &Document,
        bounds: &mut HashMap<NodeId, (f32, f32, f32, f32)>,
        tree: &LayoutTree,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        fonts: &mut FontSystem,
    ) {
        self.generation = Some(doc.dirty_generation);
        self.visual_generation = Some(doc.visual_generation);
        self.style_generation = Some(doc.visual_generation);
        self.layout_generation = Some(doc.layout_generation);
        self.pending_style_layout = false;
        self.pending_style_layout_nodes.clear();
        self.pending_style_layout_ancestors.clear();
        self.pending_style_layout_all = false;
        self.capture_epoch = self.capture_epoch.wrapping_add(1).max(1);
        self.prepared = false;
        self.observers.dirty = true;
        let _previous_styles = std::mem::replace(&mut self.styles, styles);
        self.fallback_styles.clear();
        self.fallback_key = None;
        let mut delta_ok = false;
        if let Some(base) = tree.capture_delta_base()
            && self.captured_epoch == Some(base)
            && !self.boxes.is_empty()
            && !self.scroll_extents.is_empty()
        {
            let updated = tree.capture_updated();
            if tree.capture_bounds_full() {
                bounds.clear();
                bounds.reserve(tree.node_bounds.len());
                bounds.extend(
                    tree.node_bounds
                        .iter()
                        .map(|(&id, r)| (id, (r.x, r.y, r.width, r.height))),
                );
            } else {
                for &id in updated {
                    if let Some(r) = tree.node_bounds.get(&id) {
                        bounds.insert(id, (r.x, r.y, r.width, r.height));
                    } else {
                        bounds.remove(&id);
                        self.boxes.remove(&id);
                        self.scroll_extents.remove(&id);
                    }
                }
            }
            for &id in &tree.pruned_dom_ids {
                // An id can be pruned and re-created (positioned descendants
                // are re-laid each pass); keep it when the new tree still
                // owns a box for it.
                if tree.node_bounds.contains_key(&id) {
                    continue;
                }
                bounds.remove(&id);
                self.boxes.remove(&id);
                self.scroll_extents.remove(&id);
            }
            if let Some(extent) = visit_delta(self, doc, tree.root(), fonts, base, true) {
                self.content_size = (extent.right, tree.content_height);
                delta_ok = true;
            }
        }
        if !delta_ok {
            bounds.clear();
            bounds.reserve(tree.node_bounds.len());
            bounds.extend(
                tree.node_bounds
                    .iter()
                    .map(|(&id, r)| (id, (r.x, r.y, r.width, r.height))),
            );
            self.boxes.clear();
            self.scroll_extents.clear();
            let extent = visit(self, doc, tree.root(), fonts);
            self.content_size = (extent.right, tree.content_height);
        }
        self.captured_epoch = Some(tree.epoch());
        // The snapshot now reflects this tree epoch: a following update
        // starts a fresh delta chain from it instead of inheriting stale
        // intermediate updates.
        tree.mark_captured();
        // A CSSOM read can force layout before the next paint. Remove stale
        // offsets immediately when the scrollport resized or stopped clipping.
        for (values, horizontal) in [(&mut self.offsets_x, true), (&mut self.offsets, false)] {
            if values.is_empty() {
                continue;
            }
            values.retain(|id, value| {
                if doc.nodes.get(id.0).is_some_and(|n| n.owner_doc != doc.root()) {
                    return true;
                }
                let (Some(s), Some(m)) = (self.styles.get(id), self.boxes.get(id)) else {
                    return false;
                };
                let (x, y) = m.limits(s);
                let limit = if horizontal { x } else { y };
                *value = value.clamp(limit.min(0.), limit.max(0.));
                *value != 0.
            });
        }
    }
}
fn paint_debug() -> bool {
    static ONCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| std::env::var_os("FERRUM_PAINT_DEBUG").is_some())
}

fn layout_tree_identity(tree: &LayoutTree) -> usize {
    tree as *const LayoutTree as usize
}

fn pending_paint_provenance(doc: &Document, tree: &LayoutTree) -> PendingPaintProvenance {
    PendingPaintProvenance {
        doc_epoch: doc.epoch.get(),
        layout_generation: doc.layout_generation,
        root: ferrum_layout::layout_root_dom(doc),
        tree_epoch: tree.epoch(),
        tree_ptr: layout_tree_identity(tree),
    }
}

/// A deferred paint patch may only be applied to the exact document/layout
/// tree generation it was computed for. Returns `false` when the document
/// arena, layout generation, root or tree identity/epoch moved since then;
/// callers must then drop the patches and recompute style/layout.
fn pending_paint_matches(
    doc: &Document,
    tree: &LayoutTree,
    provenance: Option<PendingPaintProvenance>,
) -> bool {
    let Some(p) = provenance else {
        return false;
    };
    p.doc_epoch == doc.epoch.get()
        && p.layout_generation == doc.layout_generation
        && p.root == ferrum_layout::layout_root_dom(doc)
        && p.tree_epoch == tree.epoch()
        && p.tree_ptr == layout_tree_identity(tree)
        && tree.root_matches_document(doc)
}

impl JsRuntime {
    /// Computes the paint-only style patch set and updated layout inputs for
    /// `styles`. Returns `Err(reason)` when any part of the pass needs layout.
    fn paint_only_plan(
        &mut self,
        layout: &Option<Rc<LayoutTree>>,
        prev_styles: &HashMap<NodeId, ComputedStyle>,
        styles: &Rc<HashMap<NodeId, ComputedStyle>>,
        sheets: &[Rc<Stylesheet>],
        interaction: &InteractionState,
        viewport: MediaViewport,
    ) -> Result<(HashMap<NodeId, ComputedStyle>, ferrum_layout::LayoutFingerprint), &'static str>
    {
        if self.view.layout_generation != Some(self.doc.layout_generation) {
            return Err("layout_generation changed");
        }
        if !self.view.cascade.summary_valid() {
            return Err("style summary invalid");
        }
        // Container sizes cannot change here: `layout_generation` is
        // unchanged (no DOM geometry mutation) and every style delta is
        // paint-only, so the stored cascade sizes remain the tree's sizes.
        if self.has_layout_affecting_animations(styles) {
            return Err("layout-affecting animation");
        }
        if prev_styles.len() != styles.len() {
            return Err("style map length changed");
        }
        let Some(rc) = layout.as_ref() else {
            return Err("no retained tree");
        };
        if !self.view.layout.as_ref().is_some_and(|v| Rc::ptr_eq(v, rc)) {
            return Err("retained tree differs from view tree");
        }
        let fp = {
            let probe = LayoutContext {
                doc: &self.doc,
                styles,
                fonts: &mut self.fonts,
                images: &self.images,
                viewport_w: viewport.width,
                viewport_h: viewport.height,
            };
            ferrum_layout::compute_fingerprint(
                &probe,
                sheets,
                self.view.images_layout_revision,
                interaction,
                viewport.dark_mode,
                viewport.reduced_motion,
            )
        };
        let Some(fingerprint) = rc.fingerprint.as_ref() else {
            return Err("tree has no fingerprint");
        };
        if !fingerprint.same_layout_inputs(&fp) {
            return Err("layout inputs differ");
        }
        let use_fresh = !self.view.cascade.has_motion()
            && !self.has_active_web_animations()
            && !self.view.cascade.fresh_nodes().is_empty();
        let fresh_scan: Vec<NodeId> = if use_fresh {
            self.view.cascade.fresh_nodes().to_vec()
        } else {
            Vec::new()
        };
        let mut changed: HashMap<NodeId, ComputedStyle> = HashMap::with_capacity(
            if use_fresh { fresh_scan.len() } else { styles.len() },
        );
        if use_fresh {
            for id in fresh_scan {
                let Some(new_st) = styles.get(&id) else {
                    continue;
                };
                let Some(old_st) = prev_styles.get(&id) else {
                    return Err("node missing from previous styles");
                };
                if old_st.same_data(new_st) {
                    continue;
                }
                if !ferrum_layout::is_paint_only_change(old_st, new_st) {
                    return Err("non-paint-only style delta");
                }
                if old_st.own_text_props != new_st.own_text_props
                    && rc.has_typographic_pseudo_runs()
                {
                    return Err("typographic own text props changed");
                }
                changed.insert(id, new_st.clone());
            }
        } else {
            for (&id, new_st) in styles.iter() {
                let Some(old_st) = prev_styles.get(&id) else {
                    return Err("node missing from previous styles");
                };
                if old_st.same_data(new_st) {
                    continue;
                }
                if !ferrum_layout::is_paint_only_change(old_st, new_st) {
                    return Err("non-paint-only style delta");
                }
                if old_st.own_text_props != new_st.own_text_props
                    && rc.has_typographic_pseudo_runs()
                {
                    return Err("typographic own text props changed");
                }
                changed.insert(id, new_st.clone());
            }
        }
        if !changed.is_empty() && rc.affects_typographic_pseudo_runs(&changed) {
            return Err("typographic pseudo run affected");
        }
        Ok((changed, fp))
    }

    /// Whether the fresh cascade map would qualify for the paint-only fast
    /// path without mutating the retained tree. Container-query pages use it
    /// to skip an eager full layout before resource selection.
    pub fn paint_only_layout_candidate(
        &mut self,
        layout: &Option<Rc<LayoutTree>>,
        prev_styles: &HashMap<NodeId, ComputedStyle>,
        styles: &Rc<HashMap<NodeId, ComputedStyle>>,
        sheets: &[Rc<Stylesheet>],
        interaction: &InteractionState,
        viewport: MediaViewport,
    ) -> bool {
        self.paint_only_plan(layout, prev_styles, styles, sheets, interaction, viewport)
            .is_ok()
    }

    /// Attempts to apply a fresh cascade map as an in-place paint-only update
    /// of the retained layout tree. Returns `true` when every changed computed
    /// style is paint-only, no layout input changed, and the tree was patched
    /// without running layout. `layout` must be the host tab's retained tree,
    /// shared with `self.view.layout`.
    ///
    /// On success the script-side snapshot (styles, generations, boxes) is
    /// synced; callers only need to refresh paint/telemetry state.
    pub fn try_apply_paint_only_layout(
        &mut self,
        layout: &mut Option<Rc<LayoutTree>>,
        prev_styles: &HashMap<NodeId, ComputedStyle>,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        sheets: &[Rc<Stylesheet>],
        interaction: &InteractionState,
        viewport: MediaViewport,
    ) -> bool {
        let debug = paint_debug();
        let started = Instant::now();
        let (changed, fp) = match self.paint_only_plan(
            layout,
            prev_styles,
            &styles,
            sheets,
            interaction,
            viewport,
        ) {
            Ok(plan) => plan,
            Err(reason) => {
                if debug {
                    eprintln!(
                        "[paint-debug] ensure paint-only refused: {} (layout_gen {:?} doc_gen {} styles {} prev {})",
                        reason,
                        self.view.layout_generation,
                        self.doc.layout_generation,
                        styles.len(),
                        prev_styles.len()
                    );
                }
                return false;
            }
        };
        let scan_elapsed = started.elapsed();
        let update_started = Instant::now();
        let mut update_elapsed = Duration::ZERO;
        if !changed.is_empty() {
            let mut tree = layout.take().unwrap();
            self.view.layout = None;
            self.view.styles = Rc::default();
            Rc::make_mut(&mut tree).update_paint_styles_pruned(&self.doc, &changed);
            update_elapsed = update_started.elapsed();
            if let Some(t) = Rc::get_mut(&mut tree) {
                t.fingerprint = Some(fp);
            }
            self.view.layout = Some(Rc::clone(&tree));
            *layout = Some(tree);
        } else if let Some(tree) = layout.as_mut()
            && let Some(t) = Rc::get_mut(tree)
        {
            t.fingerprint = Some(fp);
        }
        self.view.capture_epoch = self.view.capture_epoch.wrapping_add(1).max(1);
        self.view.sync_paint_styles(
            Rc::clone(&styles),
            self.doc.dirty_generation,
            self.doc.visual_generation,
            self.doc.layout_generation,
        );
        self.view.layout_styles = Rc::downgrade(&styles);
        self.view.prepared = true;
        self.view.layout_cost += started.elapsed();
        if debug {
            eprintln!(
                "[paint-debug] ensure paint-only applied: changed={} scan={:.2}ms update={:.2}ms total={:.2}ms",
                changed.len(),
                scan_elapsed.as_secs_f64() * 1000.0,
                update_elapsed.as_secs_f64() * 1000.0,
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
        true
    }

    /// Whether paint-only style patches are waiting for the host to adopt the
    /// prepared layout snapshot.
    pub fn has_pending_paint_styles(&self) -> bool {
        !self.view.pending_paint_styles.is_empty()
    }

    /// Applies deferred paint-only style patches to the host's retained tree.
    /// The host must already own the only handle to `layout`; the view handle
    /// is released while patching and restored afterwards. Returns `false`
    /// when the patches were missing, structurally stale, or had no tree to
    /// target; the caller must then force a fresh style/layout pass.
    /// Returns a layout tree reflecting any deferred paint-only style patches
    /// without consuming `pending_paint_styles` or mutating the host's shared handle.
    pub(crate) fn layout_with_pending_paint_styles(&self) -> Option<Rc<LayoutTree>> {
        let tree = self.view.layout.as_ref()?;
        if !self.view.pending_paint_styles.is_empty()
            && pending_paint_matches(&self.doc, tree, self.view.pending_paint_provenance)
        {
            let mut copy = (**tree).clone();
            copy.update_paint_styles_pruned(&self.doc, &self.view.pending_paint_styles);
            Some(Rc::new(copy))
        } else {
            Some(Rc::clone(tree))
        }
    }

    pub fn flush_pending_paint_styles(&mut self, layout: &mut Option<Rc<LayoutTree>>) -> bool {
        let pending = std::mem::take(&mut self.view.pending_paint_styles);
        let provenance = self.view.pending_paint_provenance.take();
        if pending.is_empty() {
            return false;
        }
        let Some(tree) = layout.as_ref() else {
            self.view.paint_only_prepared = false;
            self.view.invalidate();
            return false;
        };
        if !pending_paint_matches(&self.doc, tree, provenance) {
            // Deferred patches belong to another document/layout generation
            // or tree; never apply them pruned (or at all). Drop them, detach
            // the retained tree from this view and make the host recompute
            // style/layout from the live document.
            self.view.paint_only_prepared = false;
            self.view.layout = None;
            self.view.layout_styles = std::rc::Weak::new();
            self.view.invalidate();
            return false;
        }
        self.view.layout = None;
        if let Some(tree) = layout.as_mut() {
            Rc::make_mut(tree).update_paint_styles_pruned(&self.doc, &pending);
            self.view.layout = Some(Rc::clone(tree));
        }
        true
    }

    /// Drops deferred paint-only patches when no retained tree can adopt them
    /// (the next full build reads the fresh cascade map directly).
    pub fn clear_pending_paint_styles(&mut self) {
        self.view.pending_paint_styles.clear();
        self.view.pending_paint_provenance = None;
        self.view.paint_only_prepared = false;
    }

    /// Resolve `line-height: normal` and CSP/JS animation samples for a fresh
    /// cascade map. Line-height resolution is incremental across passes when
    /// font metrics are unchanged and no active animation touches fonts.
    pub fn settle_styles(
        &mut self,
        styles: &mut HashMap<NodeId, ComputedStyle>,
        sheets: &[Rc<Stylesheet>],
    ) {
        let font_anim = self.animations_affect_font_metrics();
        if !font_anim {
            ferrum_layout::resolve_line_heights_cached(
                &mut self.view.cascade,
                styles,
                &mut self.fonts,
            );
        }
        self.sample_animations(styles, sheets);
        if font_anim || self.animations_affect_font_metrics() {
            ferrum_layout::resolve_line_heights(styles, &mut self.fonts);
        }
    }

    pub fn layout_with_containers(
        &mut self,
        styles: &mut Rc<HashMap<NodeId, ComputedStyle>>,
        sheets: &[Rc<Stylesheet>],
        vp: MediaViewport,
        images: Option<&HashMap<String, ferrum_image::ImageResource>>,
    ) -> Rc<LayoutTree> {
        for round in 0.. {
            let tree = self.view.text_layout.build(LayoutContext {
                doc: &self.doc,
                styles,
                fonts: &mut self.fonts,
                images: images.unwrap_or(&self.images),
                viewport_w: vp.width,
                viewport_h: vp.height,
            });
            // One additional pass per depth of nested changes. Guard sites
            // with pathological depth or unstable layout against a spin.
            let has_containers = if self.view.cascade.summary_valid() {
                self.view.cascade.has_container_type()
            } else {
                styles
                    .values()
                    .any(|s| s.container_type != ferrum_css::ContainerType::Normal)
            };
            if round >= 8
                || (!self.view.cascade.has_sizes() && !has_containers)
                || !self.view.cascade.update_sizes(tree.container_sizes())
            {
                return Rc::new(tree);
            }
            let mut next = self.view.cascade.compute(
                &self.doc, sheets, vp, &self.view.sources.interaction,
            );
            self.settle_styles(&mut next, sheets);
            *styles = Rc::new(next);
        }
        unreachable!()
    }

    pub(crate) fn clear_child_layout_metrics(&mut self, realm: u16) {
        self.view.child_projected.borrow_mut().remove(&realm);
        let old = self.realms.take_layout_nodes(realm);
        if old.is_empty() {
            return;
        }
        let styles = Rc::make_mut(&mut self.view.styles);
        for nid in old {
            self.node_bounds.remove(&nid);
            self.view.boxes.remove(&nid);
            styles.remove(&nid);
            self.view.offsets.remove(&nid);
            self.view.offsets_x.remove(&nid);
        }
    }

    fn child_layout_version(&self, sub_doc: NodeId, vp: (f32, f32)) -> u64 {
        let mut h = crate::realms::live_subdoc_version(self, sub_doc, 0);
        h ^= self.view.capture_epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h = h.rotate_left(13) ^ (vp.0.to_bits() as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(17) ^ (vp.1.to_bits() as u64).wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^= ((self.dark_mode as u64) << 1) | (self.reduced_motion as u64);
        h
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_mirror_layout_inner(
        &mut self,
        realm: u16,
        mirror_doc: Rc<Document>,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        tree: Rc<LayoutTree>,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        svg_sprites: Option<Rc<ferrum_image::svg::SvgSprites>>,
        version: Option<u64>,
    ) {
        if realm == 0 || !self.realms.is_active(realm) {
            return;
        }
        self.view.child_projected.borrow_mut().remove(&realm);
        let mut tmp_boxes = HashMap::new();
        let extent = self.with_realm(realm, |rt| {
            visit_into(&mut tmp_boxes, &mirror_doc, tree.root(), &mut rt.fonts)
        });
        let content_size = (extent.right, tree.content_height);
        let mut new_nodes = Vec::with_capacity(mirror_to_live.len());
        let mut live_to_mirror = HashMap::with_capacity(mirror_to_live.len());
        let mut clean_mirror_to_live = HashMap::with_capacity(mirror_to_live.len());
        let main_root = self.doc.root();
        let live_styles = Rc::make_mut(&mut self.view.styles);
        for (&mirror_id, &live_id) in mirror_to_live {
            if live_id == main_root
                || self
                    .doc
                    .nodes
                    .get(live_id.0)
                    .is_none_or(|n| n.owner_doc == main_root)
            {
                continue;
            }
            live_to_mirror.insert(live_id, mirror_id);
            clean_mirror_to_live.insert(mirror_id, live_id);
            let mut touched = false;
            if let Some(r) = tree.node_bounds.get(&mirror_id) {
                self.node_bounds
                    .insert(live_id, (r.x, r.y, r.width, r.height));
                touched = true;
            }
            if let Some(&bm) = tmp_boxes.get(&mirror_id) {
                self.view.boxes.insert(live_id, bm);
                touched = true;
            }
            if let Some(st) = styles.get(&mirror_id) {
                live_styles.insert(live_id, st.clone());
                touched = true;
            }
            if touched {
                new_nodes.push(live_id);
            }
        }
        let new_set: std::collections::HashSet<NodeId> = new_nodes.iter().copied().collect();
        let (prev_ver, prev_nodes) = self.realms.update_layout_cache(
            realm,
            version,
            content_size,
            new_nodes,
            tree,
            live_to_mirror,
            clean_mirror_to_live,
            Some(mirror_doc),
            Some(styles),
            svg_sprites,
        );
        if prev_ver != version && !self.view.observers.active.is_empty() {
            self.view.observers.dirty = true;
        }
        if !prev_nodes.is_empty() {
            let live_styles = Rc::make_mut(&mut self.view.styles);
            for old in prev_nodes {
                if !new_set.contains(&old) {
                    self.node_bounds.remove(&old);
                    self.view.boxes.remove(&old);
                    live_styles.remove(&old);
                    self.view.offsets.remove(&old);
                    self.view.offsets_x.remove(&old);
                }
            }
        }
        crate::realms::sync_in_heap_frame_viewports(self);
    }

    /// Remaps and stores loaded external stylesheets from a visual mirror `Tab`
    /// onto an active in-heap child realm so `getComputedStyle()` and synchronous
    /// child reflows see the fetched CSS immediately (even before the mirror paints).
    pub fn sync_mirror_stylesheets(
        &mut self,
        realm: u16,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        external_sheets: &[(usize, Rc<Stylesheet>)],
        mirror_loading: bool,
    ) -> bool {
        if !self.realms.is_active(realm) {
            return false;
        }
        if external_sheets.is_empty() && mirror_loading {
            return false;
        }
        let remapped: Vec<(usize, Rc<Stylesheet>)> = external_sheets
            .iter()
            .filter_map(|(order, sheet)| {
                let (mirror_nid, href) = sheet.owner.as_ref()?;
                let &live_nid = mirror_to_live.get(mirror_nid)?;
                let mut copy = sheet.as_ref().clone();
                copy.owner = Some((live_nid, href.clone()));
                if let Some(scope) = copy.scope {
                    copy.scope = mirror_to_live.get(&scope).copied();
                }
                Some((*order, Rc::new(copy)))
            })
            .collect();
        let prev = self.realms.external_stylesheets_for(realm);
        let changed = prev.len() != remapped.len()
            || prev.iter().zip(remapped.iter()).any(|((ao, as_), (bo, bs_))| {
                ao != bo
                    || as_.owner != bs_.owner
                    || as_.scope != bs_.scope
                    || as_.rules.len() != bs_.rules.len()
                    || as_.font_faces.len() != bs_.font_faces.len()
            });
        if changed {
            self.realms.set_external_stylesheets(realm, remapped);
            self.realms.invalidate_layout(realm);
        }
        changed
    }

    /// Publishes layout metrics and loaded external stylesheets computed by a
    /// visual mirror `Tab` back onto the corresponding live nodes of an active
    /// in-heap child realm.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_mirror_layout(
        &mut self,
        realm: u16,
        mirror_doc: &Document,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        tree: Rc<LayoutTree>,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        svg_sprites: Rc<ferrum_image::svg::SvgSprites>,
        external_sheets: &[(usize, Rc<Stylesheet>)],
        mirror_loading: bool,
    ) {
        let Some(sub_doc) = self
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .map(|m| m.document_root)
        else {
            return;
        };
        let _ = self.sync_mirror_stylesheets(realm, mirror_to_live, external_sheets, mirror_loading);
        let vp = self.realms.viewport_size_resolved(realm, self.viewport_size);
        let ver = self.child_layout_version(sub_doc, vp);
        if self.realms.layout_matches(realm, ver, &tree) {
            return;
        }
        self.publish_mirror_layout_inner(
            realm,
            Rc::new(mirror_doc.clone()),
            mirror_to_live,
            tree,
            styles,
            Some(svg_sprites),
            Some(ver),
        );
    }

    pub(crate) fn ensure_realm_viewport_fresh(&mut self, realm: u16) {
        if realm == 0 || ferrum_platform::stack_is_low() {
            return;
        }
        let Some((frame_node, parent_realm)) = self
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .and_then(|m| m.frame_node.map(|f| (f, m.parent_realm.unwrap_or(0))))
        else {
            return;
        };
        if parent_realm == 0 {
            if crate::web_apis::is_connected_to_main_doc(&self.doc, frame_node)
                && (!self.node_bounds.contains_key(&frame_node) || self.pending_layout())
            {
                self.reflow(Some(frame_node), false);
            }
            self.sync_in_heap_frame_viewports();
        } else {
            self.flush_child_realm_layout(parent_realm);
            self.sync_in_heap_frame_viewports();
        }
    }

    pub fn ensure_child_layout(&mut self, realm: u16) {
        self.flush_child_realm_layout(realm);
    }

    pub(crate) fn flush_child_realm_layout(&mut self, realm: u16) {
        if realm == 0 || ferrum_platform::stack_is_low() {
            return;
        }
        let Some((frame_node, parent_realm, sub_doc, scripts_allowed)) = self
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .and_then(|m| {
                m.frame_node.map(|f| {
                    (
                        f,
                        m.parent_realm.unwrap_or(0),
                        m.document_root,
                        m.scripts_allowed,
                    )
                })
            })
        else {
            return;
        };
        // Ensure the owning parent document (main doc or enclosing child realm) has
        // been laid out so this child picks up its real CSS `<iframe>` box size.
        if parent_realm == 0 {
            if crate::web_apis::is_connected_to_main_doc(&self.doc, frame_node)
                && (!self.node_bounds.contains_key(&frame_node) || self.pending_layout())
            {
                self.reflow(Some(frame_node), false);
                self.sync_in_heap_frame_viewports();
            }
        } else {
            self.flush_child_realm_layout(parent_realm);
        }
        let vp_size = self.realms.viewport_size_resolved(realm, self.viewport_size);
        let ver = self.child_layout_version(sub_doc, vp_size);
        if self.realms.layout_version_for(realm) == Some(ver) {
            return;
        }
        let Some(mut mirror) = crate::realms::clone_in_heap_frame_doc(self, frame_node) else {
            return;
        };
        if !self.doc.image_sources.is_empty() {
            for (&mirror_nid, &live_nid) in &mirror.mirror_to_live {
                if let Some(selected) = self.doc.image_sources.get(&live_nid) {
                    mirror.doc.image_sources.insert(mirror_nid, selected.clone());
                }
            }
        }
        let vp = MediaViewport {
            width: vp_size.0.max(1.0),
            height: vp_size.1.max(1.0),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let mut sources = StyleSources::default();
        let saved_ext = self.realms.external_stylesheets_for(realm);
        if !saved_ext.is_empty() {
            let live_to_mirror: HashMap<NodeId, NodeId> = mirror
                .mirror_to_live
                .iter()
                .map(|(&m, &l)| (l, m))
                .collect();
            let remapped: Vec<(usize, Rc<Stylesheet>)> = saved_ext
                .iter()
                .filter_map(|(order, sheet)| {
                    let (live_nid, href) = sheet.owner.as_ref()?;
                    let &mirror_nid = live_to_mirror.get(live_nid)?;
                    let mut copy = sheet.as_ref().clone();
                    copy.owner = Some((mirror_nid, href.clone()));
                    if let Some(scope) = copy.scope {
                        copy.scope = live_to_mirror.get(&scope).copied();
                    }
                    Some((*order, Rc::new(copy)))
                })
                .collect();
            sources.set_external(&remapped);
        }
        let sheets = sources.collect_at(
            &mirror.doc,
            self.scripting_enabled && scripts_allowed,
            mirror.csp.as_ref(),
            vp,
        );
        let mut cascade = ferrum_css::style::StyleCache::default();
        let interaction = InteractionState {
            focused: mirror.focused,
            ..Default::default()
        };
        let mut styles_map = cascade.compute(&mirror.doc, &sheets, vp, &interaction);
        if !mirror.animations.is_empty() {
            Self::apply_mirrored_effects_for(&mirror.animations, vp_size, &mut styles_map);
        }
        let (styles, tree) = self.with_realm(realm, |rt| {
            ferrum_layout::resolve_line_heights(&mut styles_map, &mut rt.fonts);
            let mut styles = Rc::new(styles_map);
            let tree = {
                let mut round = 0usize;
                loop {
                    let candidate = build_layout_tree(LayoutContext {
                        doc: &mirror.doc,
                        styles: &styles,
                        fonts: &mut rt.fonts,
                        images: &rt.images,
                        viewport_w: vp.width,
                        viewport_h: vp.height,
                    });
                    if round >= 8
                        || (!cascade.has_sizes()
                            && !styles
                                .values()
                                .any(|s| s.container_type != ferrum_css::ContainerType::Normal))
                        || !cascade.update_sizes(candidate.container_sizes())
                    {
                        break candidate;
                    }
                    round += 1;
                    let mut next = cascade.compute(&mirror.doc, &sheets, vp, &interaction);
                    if !mirror.animations.is_empty() {
                        Self::apply_mirrored_effects_for(&mirror.animations, vp_size, &mut next);
                    }
                    ferrum_layout::resolve_line_heights(&mut next, &mut rt.fonts);
                    styles = Rc::new(next);
                }
            };
            (styles, tree)
        });
        self.publish_mirror_layout_inner(
            realm,
            Rc::new(mirror.doc),
            &mirror.mirror_to_live,
            Rc::new(tree),
            styles,
            None,
            Some(ver),
        );
    }

    fn next_layout_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
        doc.assigned_slot(node)
            .or_else(|| doc.nodes.get(node.0).and_then(|n| n.parent))
            .or_else(|| doc.shadow(node).map(|root| root.host))
    }

    /// True when an ancestor of `node` clips or scrolls overflow (`overflow:
    /// hidden/clip/auto/scroll`), or when `node` can contribute to the
    /// document viewport's scrollable overflow. An absolute box extends the
    /// scrollable overflow of its scroll container (which can clamp the saved
    /// scroll offset when it shrinks); in the root document it also extends
    /// the document scroll range (or participates in a shared scrollable
    /// overflow ancestor). `fresh` is the newly computed cascade; `previous`
    /// covers entries missing from it (e.g. detached/display:none). Malformed
    /// or very deep chains are treated conservatively.
    fn out_of_flow_change_can_clamp_scroll(
        doc: &Document,
        fresh: &HashMap<NodeId, ferrum_css::ComputedStyle>,
        previous: &HashMap<NodeId, ferrum_css::ComputedStyle>,
        node: NodeId,
    ) -> bool {
        let mut cur = Self::next_layout_parent(doc, node);
        let mut steps = 0usize;
        let limit = doc.nodes.len().saturating_add(8);
        while let Some(id) = cur {
            if let Some(style) = fresh.get(&id).or_else(|| previous.get(&id))
                && (super::scrollable(style.overflow_x)
                    || super::scrollable(style.overflow_y)
                    || style.overflow_hidden)
            {
                return true;
            }
            steps += 1;
            if steps > limit {
                return true;
            }
            cur = Self::next_layout_parent(doc, id);
        }
        // Every root document can scroll its viewport; an out-of-flow box
        // contributes to that scrollable overflow (unless it is viewport-fixed,
        // which is handled separately above) and can clamp the document scroll
        // offset when it shrinks.
        true
    }

    /// True when an ancestor establishes a containing block for fixed
    /// descendants (transform/filter/contain/will-change/perspective). Such a
    /// `position: fixed` box is laid out like an absolute box and participates
    /// in its ancestors' scrollable overflow.
    fn has_containing_block_ancestor(
        doc: &Document,
        fresh: &HashMap<NodeId, ferrum_css::ComputedStyle>,
        previous: &HashMap<NodeId, ferrum_css::ComputedStyle>,
        node: NodeId,
    ) -> bool {
        let mut cur = Self::next_layout_parent(doc, node);
        let mut steps = 0usize;
        let limit = doc.nodes.len().saturating_add(8);
        while let Some(id) = cur {
            if let Some(style) = fresh.get(&id).or_else(|| previous.get(&id))
                && style.establishes_containing_block()
            {
                return true;
            }
            steps += 1;
            if steps > limit {
                return true;
            }
            cur = Self::next_layout_parent(doc, id);
        }
        false
    }

    /// Whether a layout-affecting style change on an out-of-flow node can be
    /// treated as isolated from flow siblings and scroll clamping.
    fn out_of_flow_change_is_isolated(
        doc: &Document,
        fresh: &HashMap<NodeId, ferrum_css::ComputedStyle>,
        previous: &HashMap<NodeId, ferrum_css::ComputedStyle>,
        node: NodeId,
        old: &ferrum_css::ComputedStyle,
        new: &ferrum_css::ComputedStyle,
    ) -> bool {
        use ferrum_css::Position;
        let both_out_of_flow = matches!(old.position, Position::Fixed | Position::Absolute)
            && matches!(new.position, Position::Fixed | Position::Absolute);
        if !both_out_of_flow {
            return false;
        }
        if old.position == Position::Fixed
            && new.position == Position::Fixed
            && !Self::has_containing_block_ancestor(doc, fresh, previous, node)
        {
            // Viewport-fixed boxes are excluded from scroll extents and content
            // bounds, so they cannot move flow siblings or clamp scroll offsets.
            return true;
        }
        // An absolute box (or fixed inside a transformed/containment ancestor)
        // contributes to its ancestors' scrollable overflow and to the document
        // viewport's scroll range. Shrinking it may clamp a saved scroll offset
        // and shift flow siblings' viewport rectangles, so never isolate it.
        !Self::out_of_flow_change_can_clamp_scroll(doc, fresh, previous, node)
    }

    /// True when pending style-only layout changes may affect `id`.
    /// In-flow layout changes set `pending_style_layout_all` because siblings
    /// and ancestors in the same formatting context can move; the per-node
    /// sets are only a proven out-of-flow (fixed/absolute) fast path and the
    /// reserved-quota eligibility check.
    fn pending_style_layout_affects(&self, id: NodeId) -> bool {
        if !self.view.pending_style_layout {
            return false;
        }
        if self.view.pending_style_layout_all {
            return true;
        }
        if self.view.pending_style_layout_nodes.contains(&id)
            || self.view.pending_style_layout_ancestors.contains(&id)
        {
            return true;
        }
        let mut cur = self
            .doc
            .assigned_slot(id)
            .or_else(|| self.doc.nodes.get(id.0).and_then(|n| n.parent));
        let mut steps = 0usize;
        let limit = self.doc.nodes.len().saturating_add(8);
        while let Some(node) = cur {
            if self.view.pending_style_layout_nodes.contains(&node) {
                return true;
            }
            steps += 1;
            if steps > limit {
                return true;
            }
            cur = self
                .doc
                .assigned_slot(node)
                .or_else(|| self.doc.nodes.get(node.0).and_then(|n| n.parent))
                .or_else(|| self.doc.shadow(node).map(|root| root.host));
        }
        false
    }

    pub(crate) fn flush_element_style(&mut self, id: NodeId) {
        let force_display = self.has_stale_display_animation_on_ancestor(id);
        self.flush_element_inner(id, force_display);
    }

    /// Recomputes styles without running layout for layout-independent `getComputedStyle`
    /// queries when no `@container` queries are active. Leaves `visual_generation` stale
    /// so any subsequent geometry read or paint still runs layout cleanly.
    pub(crate) fn flush_element_style_only(&mut self, id: NodeId) {
        if ferrum_platform::stack_is_low() {
            return;
        }
        if !crate::web_apis::is_connected_to_main_doc(&self.doc, id) {
            if let Some(realm) = self.realms.connected_realm_for_node(&self.doc, id) {
                self.flush_child_realm_layout(realm);
                return;
            }
            self.view.boxes.remove(&id);
            self.node_bounds.remove(&id);
            return;
        }
        if self.realms.current != 0 {
            self.with_realm(0, |rt| rt.flush_element_style_only(id));
            return;
        }
        // Focus/hover/active can change without a DOM mutation. Refresh the
        // interaction snapshot before any generation-equality early return,
        // and note an unmarked ElementData edit that detached the cache entry.
        self.view.sources.interaction.focused = self.focused_node_in_main_realm();
        let interaction_changed = !self
            .view
            .cascade
            .interaction_matches(&self.view.sources.interaction);
        let anchored = self
            .view
            .cascade
            .node_entry_detached(&self.doc, id);
        if interaction_changed || anchored {
            self.view.invalidate_interaction_styles();
        }
        let force_display = self.has_stale_display_animation_on_ancestor(id);
        if (self.view.visual_generation == Some(self.doc.visual_generation)
            || self.view.style_generation == Some(self.doc.visual_generation))
            && !force_display
            && !interaction_changed
            && !anchored
        {
            return;
        }
        if self.view.cascade.has_sizes() {
            self.flush_element_inner(id, force_display);
            return;
        }
        let budgeted = self.view.layout_cost >= Duration::from_millis(60);
        if budgeted
            && !interaction_changed
            && !anchored
            && self.view.styles.contains_key(&id)
            && !self.restyled_since_layout(id)
            && !self.view.cascade.node_style_stale(
                &self.doc,
                id,
                &self.view.sources.interaction,
            )
        {
            return;
        }
        if budgeted {
            // Bound style-only recomputes per event turn: mutation -> read
            // loops on long lists or shadow trees must not run a full cascade
            // on every read. The next paint publishes the final styles.
            if self.view.pending_style_flushes == 0 {
                return;
            }
            self.view.pending_style_flushes -= 1;
        }
        let previous_styles = Rc::clone(&self.view.styles);
        let started = Instant::now();
        let vp = MediaViewport {
            width: self.viewport_size.0.max(120.),
            height: self.viewport_size.1.max(120.),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let sheets = self.view.style_sheets(
            &self.doc,
            self.scripting_enabled,
            self.csp.as_ref(),
            vp,
        );
        if sheets
            .iter()
            .any(|s| s.rules.iter().any(|r| !r.containers.is_empty()))
        {
            self.flush_element_inner(id, force_display);
            return;
        }
        let styles = self.with_perf_stage(
            crate::PerfStage::Style,
            |rt| format!("Forced style ({} styled)", rt.view.cascade.style_count()),
            |rt| {
                let mut s = rt.view.cascade.compute(
                    &rt.doc,
                    &sheets,
                    vp,
                    &rt.view.sources.interaction,
                );
                rt.settle_styles(&mut s, &sheets);
                s
            },
        );
        let mut layout_changed_nodes: Vec<NodeId> = Vec::new();
        let mut layout_spread = false;
        for &nid in self.view.cascade.fresh_nodes() {
            let changed = match (previous_styles.get(&nid), styles.get(&nid)) {
                (Some(old), Some(new)) => {
                    let layout_changed =
                        !old.same_data(new) && !ferrum_layout::is_paint_only_change(old, new);
                    if layout_changed {
                        // A viewport-fixed element cannot shift flow siblings
                        // or scroll extents; an absolute element only stays
                        // isolated when no ancestor scrolls/clips overflow.
                        let isolated = Self::out_of_flow_change_is_isolated(
                            &self.doc,
                            &styles,
                            previous_styles.as_ref(),
                            nid,
                            old,
                            new,
                        );
                        layout_spread |= !isolated;
                    }
                    layout_changed
                }
                _ => {
                    layout_spread = true;
                    true
                }
            };
            if changed {
                layout_changed_nodes.push(nid);
            }
        }
        if !layout_changed_nodes.is_empty() {
            if layout_spread {
                // Without a layout-containment guarantee an in-flow style
                // change may move arbitrary siblings/ancestors; treat every
                // node as potentially affected and use the shared quota.
                self.view.pending_style_layout = true;
                self.view.pending_style_layout_all = true;
                self.view.pending_style_layout_nodes.clear();
                self.view.pending_style_layout_ancestors.clear();
            } else {
                for nid in layout_changed_nodes {
                    self.view.record_pending_style_layout(&self.doc, nid);
                }
            }
        }
        self.view.styles = Rc::new(styles);
        self.view.fallback_styles.clear();
        self.view.fallback_key = None;
        self.view.style_generation = Some(self.doc.visual_generation);
        self.view.layout_cost += started.elapsed();
    }

    pub(crate) fn flush_element_layout(&mut self, id: NodeId) {
        let force_display = self.has_stale_display_animation();
        self.flush_element_inner(id, force_display);
    }

    fn flush_element_inner(&mut self, id: NodeId, force_display_anim: bool) {
        if !crate::web_apis::is_connected_to_main_doc(&self.doc, id) {
            if let Some(realm) = self.realms.connected_realm_for_node(&self.doc, id) {
                self.flush_child_realm_layout(realm);
                return;
            }
            self.view.boxes.remove(&id);
            self.node_bounds.remove(&id);
            return;
        }
        self.view.sources.interaction.focused = self.focused_node_in_main_realm();
        if self.view.visual_generation == Some(self.doc.visual_generation)
            && !force_display_anim
            && !self.view.pending_style_layout
            && self
                .view
                .cascade
                .interaction_matches(&self.view.sources.interaction)
        {
            if !self.needs_transform_sync_for(Some(id)) || self.sync_animated_layers(Some(id)) {
                return;
            }
            self.view.visual_generation = None;
        }
        self.reflow_ex(Some(id), false, force_display_anim);
    }

    pub(super) fn flush_box_metric(&mut self, id: NodeId, metric: &str) {
        self.flush_element_layout(id);
        if !self.pending_layout() || self.view.overflow_measurements == 0
            || !self.node_bounds.contains_key(&id)
        {
            return;
        }
        // Truncation scripts measure overflow repeatedly while replacing text,
        // then position a control at the offset of a trailing inline box.
        // Neither the container nor that box needs to have been restyled.
        let clipped = |node: NodeId| self.view.styles.get(&node).is_some_and(|s| s.overflow_hidden);
        let owner = match metric {
            "scrollWidth" | "scrollHeight" if clipped(id) => id,
            "offsetLeft" | "offsetTop" => {
                let mut ancestor = self.doc.nodes[id.0].parent;
                loop {
                    let Some(parent) = ancestor else { return };
                    if clipped(parent) {
                        break parent;
                    }
                    ancestor = self.doc.nodes[parent.0].parent;
                }
            }
            _ => return,
        };
        if let Some(generation) = self.view.generation
            && self.doc.has_recent_content_change(owner, generation)
        {
            self.view.overflow_measurements -= 1;
            self.reflow(Some(id), true);
        }
    }

    pub(crate) fn flush_layout(&mut self) {
        self.reflow(None, false);
    }

    pub(crate) fn pending_layout(&self) -> bool {
        self.view.visual_generation != Some(self.doc.visual_generation)
    }

    /// A rendering opportunity needs a current snapshot independently of the
    /// amount of layout work already forced by individual CSSOM reads.
    pub(crate) fn flush_for_observers(&mut self) {
        self.reflow(None, true);
    }

    fn restyled_since_layout(&self, mut id: NodeId) -> bool {
        let Some(generation) = self.view.generation else {
            return true;
        };
        loop {
            if self
                .doc
                .as_element(id)
                .is_some_and(|e| e.attribute_generation > generation)
            {
                return true;
            }
            let parent = self
                .doc
                .assigned_slot(id)
                .or(self.doc.nodes[id.0].parent)
                .or_else(|| self.doc.shadow(id).map(|root| root.host));
            let Some(next) = parent else { return false };
            id = next;
        }
    }

    /// Apply the current paint-only animation sample (notably animated
    /// transforms) to the script-side layout snapshot without a full reflow,
    /// so synchronous geometry reads and observers see up-to-date positions.
    pub(crate) fn sync_animated_layers(&mut self, target: Option<NodeId>) -> bool {
        if !self.needs_transform_sync_for(target) {
            return false;
        }
        let sample = if self.has_culled_animations() {
            self.animation_sample_including_culled()
        } else {
            self.animation_sample()
        };
        let Some((layers, true)) = sample else {
            return false;
        };
        let Some(tree) = self.view.layout.as_mut() else {
            return false;
        };
        Rc::make_mut(tree).update_layers(&layers);
        Rc::make_mut(&mut self.view.styles).extend(layers);
        self.view.projected.borrow_mut().take();
        self.view.forked = true;
        for (&nid, rect) in &tree.node_bounds {
            self.node_bounds
                .insert(nid, (rect.x, rect.y, rect.width, rect.height));
        }
        true
    }

    fn reflow(&mut self, target: Option<NodeId>, rendering: bool) {
        let force_display_anim = self.has_stale_display_animation();
        self.reflow_ex(target, rendering, force_display_anim);
    }

    fn reflow_ex(&mut self, target: Option<NodeId>, rendering: bool, force_display_anim: bool) {
        if ferrum_platform::stack_is_low() {
            return;
        }
        // `reflow()` always lays out the top-level document (realm 0). If a child
        // realm triggered a parent layout flush, switch back to realm 0 so the
        // main document uses its own viewport, scroll offset, and CSP.
        if self.realms.current != 0 {
            self.with_realm(0, |rt| rt.reflow_ex(target, rendering, force_display_anim));
            return;
        }
        // Focus/hover/active can change without a DOM mutation. Refresh the
        // interaction snapshot before the generation-equality early return so
        // budgeted geometry reads observe new `:focus`/`:hover` styles.
        self.view.sources.interaction.focused = self.focused_node_in_main_realm();
        let interaction_current = self
            .view
            .cascade
            .interaction_matches(&self.view.sources.interaction);
        let target_detached = target
            .is_some_and(|id| self.view.cascade.node_entry_detached(&self.doc, id));
        if self.view.visual_generation == Some(self.doc.visual_generation)
            && !force_display_anim
            && interaction_current
            && !target_detached
            && !self.view.pending_style_layout
        {
            if rendering {
                return;
            }
            if !self.needs_transform_sync_for(target) || self.sync_animated_layers(target) {
                return;
            }
            self.view.visual_generation = None;
        }
        // A script may interleave mutations and geometry reads in a loop.
        // Bound forced reflows per event turn. The next paint always
        // publishes the final layout, independent of this budget.
        if !rendering && self.view.layout_cost >= Duration::from_millis(60) {
            let Some(id) = target else {
                return;
            };
            // A class, inline style or inherited custom property on a parent
            // can resize its descendants even if their own attributes did not
            // change. Reserve a few forced reads for these and new boxes.
            let stale = self.view.cascade.node_style_stale(
                &self.doc,
                id,
                &self.view.sources.interaction,
            );
            let restyled = self.restyled_since_layout(id);
            let has_bounds = self.node_bounds.contains_key(&id);
            let style_layout_affects = self.pending_style_layout_affects(id);
            if has_bounds
                && self.view.cascade.interaction_matches(&self.view.sources.interaction)
                && !style_layout_affects
                && !restyled
                && !stale
            {
                return;
            }
            let style_layout_related = self.view.pending_style_layout
                && (!has_bounds || restyled || stale || style_layout_affects);
            if self.view.pending_measurements > 0 {
                self.view.pending_measurements -= 1;
            } else if self.view.pending_style_measurements > 0 && style_layout_related {
                // Separate allowance for style-only changes that moved layout,
                // so unrelated reads cannot consume the general quota.
                self.view.pending_style_measurements -= 1;
            } else if self.view.positioned_measurements > 0
                && self.view.styles.get(&id).is_some_and(|style| {
                    matches!(style.position, ferrum_css::Position::Fixed | ferrum_css::Position::Absolute)
                })
                && self.doc.as_element(id).is_some_and(|el| {
                    self.view.generation.is_some_and(|g| el.attribute_generation > g)
                })
            {
                // Dialogs and popovers often measure, constrain their size to
                // the viewport, then center themselves in the same task. A
                // stale second measurement leaves controls off-screen. This
                // extra allowance applies only to a directly restyled box.
                self.view.positioned_measurements -= 1;
            } else {
                return;
            }
        }
        let started = Instant::now();
        let vp = MediaViewport {
            width: self.viewport_size.0.max(120.),
            height: self.viewport_size.1.max(120.),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let sheets = self.view.style_sheets(
            &self.doc, self.scripting_enabled, self.csp.as_ref(), vp,
        );
        let styles = self.with_perf_stage(
            crate::PerfStage::Style,
            |rt| style_stage_detail(rendering, rt.view.cascade.style_count()),
            |rt| {
                let mut s = rt.view.cascade.compute(
                    &rt.doc,
                    &sheets,
                    vp,
                    &rt.view.sources.interaction,
                );
                rt.settle_styles(&mut s, &sheets);
                s
            },
        );
        let hit = Cell::new("");
        self.with_perf_stage(
            crate::PerfStage::Layout,
            |rt| layout_stage_detail(rendering, rt.view.cascade.style_count(), hit.get()),
            |rt| {
                let mut styles = Rc::new(styles);
                // Fingerprint of this pass's inputs, shared by the incremental
                // attempt below and the full rebuild fallback.
                let mut fp = {
                    let probe = LayoutContext {
                        doc: &rt.doc,
                        styles: &styles,
                        fonts: &mut rt.fonts,
                        images: &rt.images,
                        viewport_w: vp.width,
                        viewport_h: vp.height,
                    };
                    ferrum_layout::compute_fingerprint(
                        &probe,
                        &sheets,
                        rt.view.images_layout_revision,
                        &rt.view.sources.interaction,
                        vp.dark_mode,
                        vp.reduced_motion,
                    )
                };
                // Paint-only and geometry-only animations can use incremental
                // updates; only box-structure/text-layout animations force a
                // full rebuild.
                fp.animations_active = rt.has_full_layout_animations(&styles);
                fp.style_feedback = rt.view.cascade.has_sizes()
                    || rt.view.cascade.has_container_type();
                let layout_affecting = rt.has_layout_affecting_animations(&styles);
                let summary_valid = rt.view.cascade.summary_valid();
                fp.style_checks_cached = summary_valid && !layout_affecting;
                if fp.style_checks_cached {
                    fp.has_ch_dimensions = rt.view.cascade.has_ch_dimensions();
                    fp.has_inline_relative_ruby =
                        rt.view.cascade.has_inline_relative_or_ruby();
                    fp.has_float = rt.view.cascade.has_float();
                }

                // Paint-only fast path: when only class/style attributes changed
                // (layout_generation unchanged), layout inputs match, and every
                // style delta is paint-only, patch paint styles in place
                // without running incremental layout or capture. It is style
                // work, so attribute it to the Style stage.
                let paint_hit = rt.with_perf_stage(
                    crate::PerfStage::Style,
                    |_| String::from("Paint-only style update"),
                    |rt| {
                        let prev_styles = rt.view.layout_styles.upgrade();
                        if paint_debug() {
                            let tree_fp = rt
                                .view
                                .layout
                                .as_ref()
                                .and_then(|t| t.fingerprint.as_ref())
                                .is_some_and(|pf| pf.same_layout_inputs(&fp));
                            eprintln!(
                                "[paint-debug] refresh_ex: layout_affecting={layout_affecting} summary={summary_valid} gen={:?}/{} prev_len={} styles={} tree_fp={tree_fp}",
                                rt.view.layout_generation,
                                rt.doc.layout_generation,
                                prev_styles.as_ref().map_or(0, |p| p.len()),
                                styles.len()
                            );
                        }
                        if !layout_affecting
                            && summary_valid
                            && rt.view.layout_generation == Some(rt.doc.layout_generation)
                            && let (Some(prev), Some(tree)) =
                                (prev_styles.as_ref(), rt.view.layout.as_ref())
                            && tree
                                .fingerprint
                                .as_ref()
                                .is_some_and(|pf| pf.same_layout_inputs(&fp))
                            && prev.len() == styles.len()
                            && (rt.view.pending_paint_styles.is_empty()
                                || pending_paint_matches(
                                    &rt.doc,
                                    tree,
                                    rt.view.pending_paint_provenance,
                                ))
                        {
                            let scan_started = Instant::now();
                            let use_fresh = !rt.view.cascade.has_motion()
                                && !rt.has_active_web_animations()
                                && !rt.view.cascade.fresh_nodes().is_empty();
                            let fresh_scan: Vec<NodeId> = if use_fresh {
                                rt.view.cascade.fresh_nodes().to_vec()
                            } else {
                                Vec::new()
                            };
                            let mut changed: HashMap<NodeId, ComputedStyle> =
                                HashMap::with_capacity(
                                    if use_fresh { fresh_scan.len() } else { styles.len() },
                                );
                            let mut paint_only = true;
                            if use_fresh {
                                for id in fresh_scan {
                                    let Some(new_st) = styles.get(&id) else {
                                        continue;
                                    };
                                    let Some(old_st) = prev.get(&id) else {
                                        paint_only = false;
                                        break;
                                    };
                                    if old_st.same_data(new_st) {
                                        continue;
                                    }
                                    if !ferrum_layout::is_paint_only_change(old_st, new_st) {
                                        paint_only = false;
                                        break;
                                    }
                                    if old_st.own_text_props != new_st.own_text_props
                                        && tree.has_typographic_pseudo_runs()
                                    {
                                        paint_only = false;
                                        break;
                                    }
                                    changed.insert(id, new_st.clone());
                                }
                            } else {
                                for (&id, new_st) in styles.iter() {
                                    let Some(old_st) = prev.get(&id) else {
                                        paint_only = false;
                                        break;
                                    };
                                    if old_st.same_data(new_st) {
                                        continue;
                                    }
                                    if !ferrum_layout::is_paint_only_change(old_st, new_st) {
                                        paint_only = false;
                                        break;
                                    }
                                    if old_st.own_text_props != new_st.own_text_props
                                        && tree.has_typographic_pseudo_runs()
                                    {
                                        paint_only = false;
                                        break;
                                    }
                                    changed.insert(id, new_st.clone());
                                }
                            }
                            let scan_elapsed = scan_started.elapsed();
                            if paint_debug() {
                                eprintln!(
                                    "[paint-debug] refresh_ex loop: paint_only={paint_only} changed={} scan={:.2}ms",
                                    changed.len(),
                                    scan_elapsed.as_secs_f64() * 1000.0
                                );
                            }
                            let provenance = pending_paint_provenance(&rt.doc, tree);
                            let pending_fresh = pending_paint_matches(
                                &rt.doc,
                                tree,
                                rt.view.pending_paint_provenance,
                            );
                            if paint_only
                                && !changed.is_empty()
                                && !tree.affects_typographic_pseudo_runs(&changed)
                            {
                                // The host tab still holds a shared handle to
                                // the tree. Defer the node style patches until
                                // the host adopts this snapshot, where it owns
                                // the only handle and updates in place.
                                rt.view.pending_paint_styles.extend(changed);
                                rt.view.pending_paint_provenance = Some(provenance);
                                rt.view.capture_epoch = rt.view.capture_epoch.wrapping_add(1).max(1);
                                rt.view.styles = std::mem::take(&mut styles);
                                rt.view.layout_styles = Rc::downgrade(&rt.view.styles);
                                rt.view.generation = Some(rt.doc.dirty_generation);
                                rt.view.visual_generation = Some(rt.doc.visual_generation);
                                rt.view.style_generation = Some(rt.doc.visual_generation);
                                rt.view.layout_generation = Some(rt.doc.layout_generation);
                                rt.view.pending_style_layout = false;
                                rt.view.pending_style_layout_nodes.clear();
                                rt.view.pending_style_layout_ancestors.clear();
                                rt.view.pending_style_layout_all = false;
                                rt.view.prepared = true;
                                rt.view.paint_only_prepared = true;
                                rt.view.fallback_styles.clear();
                                rt.view.fallback_key = None;
                                rt.realms.invalidate_all_layouts();
                                rt.view.layout_cost += started.elapsed();
                                return Some("paint-only");
                            }
                            if paint_only && changed.is_empty() {
                                // Identical computed styles: only refresh generations.
                                rt.view.generation = Some(rt.doc.dirty_generation);
                                rt.view.visual_generation = Some(rt.doc.visual_generation);
                                rt.view.style_generation = Some(rt.doc.visual_generation);
                                rt.view.layout_generation = Some(rt.doc.layout_generation);
                                rt.view.pending_style_layout = false;
                                rt.view.pending_style_layout_nodes.clear();
                                rt.view.pending_style_layout_ancestors.clear();
                                rt.view.pending_style_layout_all = false;
                                rt.view.prepared = true;
                                rt.view.paint_only_prepared =
                                    !rt.view.pending_paint_styles.is_empty() && pending_fresh;
                                rt.view.layout_cost += started.elapsed();
                                return Some("no-op");
                            }
                        }
                        None
                    },
                );
                if let Some(tag) = paint_hit {
                    hit.set(tag);
                    return;
                }

                // Try the incremental relayout of the script-side tree first.
                // A geometry read must observe every previous write: the
                // update runs before the answer is served, guided by DOM
                // subtree stamps.
                let pending_paint = std::mem::take(&mut rt.view.pending_paint_styles);
                let pending_provenance = rt.view.pending_paint_provenance.take();
                rt.view.paint_only_prepared = false;
                // A deferred patch is only valid for the exact tree/document
                // snapshot it was computed against. On mismatch drop both the
                // patches and the retained tree so the full rebuild below
                // re-applies every style from the live cascade.
                let pending_stale = !pending_paint.is_empty()
                    && rt.view.layout.as_ref().is_none_or(|tree| {
                        !pending_paint_matches(&rt.doc, tree, pending_provenance)
                    });
                if pending_stale {
                    rt.view.layout = None;
                    rt.view.layout_styles = std::rc::Weak::new();
                    rt.view.invalidate();
                }
                let mut incremental: Option<Rc<LayoutTree>> = None;
                if let Some(mut rc) = rt.view.layout.take() {
                    if !pending_paint.is_empty() {
                        Rc::make_mut(&mut rc).update_paint_styles_pruned(&rt.doc, &pending_paint);
                    }
                    let mut prev_layout_styles = rt.view.layout_styles.upgrade();
                    let mut applied = 0u32;
                    let mut failed = false;
                    // Container queries feed measured contents back into the
                    // cascade: repeat the incremental pass for changed
                    // container sizes instead of rebuilding the whole tree.
                    for round in 0..=8u32 {
                        let fp = {
                            let probe = LayoutContext {
                                doc: &rt.doc,
                                styles: &styles,
                                fonts: &mut rt.fonts,
                                images: &rt.images,
                                viewport_w: vp.width,
                                viewport_h: vp.height,
                            };
                            let mut fp = ferrum_layout::compute_fingerprint(
                                &probe,
                                &sheets,
                                rt.view.images_layout_revision,
                                &rt.view.sources.interaction,
                                vp.dark_mode,
                                vp.reduced_motion,
                            );
                            fp.animations_active = rt.has_full_layout_animations(&styles);
                            fp.style_feedback = rt.view.cascade.has_sizes()
                                || rt.view.cascade.has_container_type();
                            let layout_affecting = rt.has_layout_affecting_animations(&styles);
                            let summary_valid = rt.view.cascade.summary_valid();
                            fp.style_checks_cached = summary_valid && !layout_affecting;
                            if fp.style_checks_cached {
                                fp.has_ch_dimensions = rt.view.cascade.has_ch_dimensions();
                                fp.has_inline_relative_ruby =
                                    rt.view.cascade.has_inline_relative_or_ruby();
                                fp.has_float = rt.view.cascade.has_float();
                            }
                            fp
                        };
                        // Plan while the tree is still shared: an ineligible pass
                        // must not pay for the `Rc::make_mut` deep clone.
                        let plan = match ferrum_layout::plan_update(
                            &rc,
                            &LayoutContext {
                                doc: &rt.doc,
                                styles: &styles,
                                fonts: &mut rt.fonts,
                                images: &rt.images,
                                viewport_w: vp.width,
                                viewport_h: vp.height,
                            },
                            &fp,
                            prev_layout_styles.as_deref(),
                        ) {
                            Ok(plan) => plan,
                            Err(_) => {
                                failed = true;
                                break;
                            }
                        };
                        let tree = Rc::make_mut(&mut rc);
                        ferrum_layout::apply_update(
                            tree,
                            LayoutContext {
                                doc: &rt.doc,
                                styles: &styles,
                                fonts: &mut rt.fonts,
                                images: &rt.images,
                                viewport_w: vp.width,
                                viewport_h: vp.height,
                            },
                            Some(&mut rt.view.text_layout),
                            plan,
                        );
                        tree.fingerprint = Some(fp);
                        // Dropped subtrees' text-cache entries must go.
                        rt.view
                            .text_layout
                            .remove_entries(&tree.pruned_dom_ids);
                        applied += 1;
                        if round >= 8
                            || !(rt.view.cascade.has_sizes()
                                || rt.view.cascade.has_container_type())
                        {
                            break;
                        }
                        let sizes = rc.container_sizes();
                        if !rt.view.cascade.update_sizes(sizes) {
                            break;
                        }
                        let mut next = rt.view.cascade.compute(
                            &rt.doc,
                            &sheets,
                            vp,
                            &rt.view.sources.interaction,
                        );
                        rt.settle_styles(&mut next, &sheets);
                        prev_layout_styles = Some(Rc::clone(&styles));
                        styles = Rc::new(next);
                    }
                    if failed {
                        if applied == 0 {
                            rt.view.layout = Some(rc);
                        }
                    } else if applied > 0 {
                        incremental = Some(rc);
                    } else {
                        rt.view.layout = Some(rc);
                    }
                }
                if let Some(tree) = incremental {
                    hit.set("incremental");
                    rt.view.layout_styles = Rc::downgrade(&styles);
                    rt.view.capture(
                        &rt.doc,
                        &mut rt.node_bounds,
                        &tree,
                        styles,
                        &mut rt.fonts,
                    );
                    rt.realms.invalidate_all_layouts();
                    rt.view.layout = Some(tree);
                    rt.view.prepared = true;
                    rt.view.layout_cost += started.elapsed();
                    return;
                }
                let mut tree = rt.layout_with_containers(&mut styles, &sheets, vp, None);
                if tree.fingerprint.is_none()
                    && let Some(t) = Rc::get_mut(&mut tree)
                {
                    t.fingerprint = Some(fp);
                }
                rt.view.layout_styles = Rc::downgrade(&styles);
                rt.view.capture(
                    &rt.doc,
                    &mut rt.node_bounds,
                    &tree,
                    styles,
                    &mut rt.fonts,
                );
                rt.realms.invalidate_all_layouts();
                rt.view.layout = Some(tree);
                rt.view.prepared = true;
                rt.view.layout_cost += started.elapsed();
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    #[test]
    fn hidden_ancestor_stops_css_animation_and_unnecessary_observer_reflows() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes spin { from { transform: rotate(0deg) } to { transform: rotate(360deg) } }
                .spinner { animation: spin 1s linear infinite; width:30px; height:30px }
            </style><main id="root" style="display:none"><section><div class="spinner"></div></section></main>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let root = rt.doc.get_element_by_id("root").unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        assert!(!rt.animation_changed());
        assert!(!rt.pending_layout());
        rt.doc.set_attribute(root, "style", "display:contents");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        assert!(rt.animation_changed());
        rt.doc.set_attribute(root, "style", "display:none");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        assert!(!rt.animation_changed());
        assert!(!rt.pending_layout());
    }

    #[test]
    fn paint_only_css_animation_skips_view_invalidation_and_observer_reflow() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes shimmer {
                    from { background-position: 200% 0; opacity: 0.4; transform: translateX(0px); }
                    to { background-position: -200% 0; opacity: 1; transform: translateX(10px); }
                }
                @keyframes grow {
                    from { width: 40px; }
                    to { width: 120px; }
                }
                #shimmer {
                    width: 100px;
                    height: 20px;
                    background: linear-gradient(90deg, #eee, #ddd, #eee);
                    background-size: 200% 100%;
                    animation: shimmer 1s linear infinite;
                }
                #grow { width: 40px; height: 20px; }
                #grow.active { animation: grow 1s linear infinite; }
            </style><div id="shimmer"></div><div id="grow"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.eval_script(
            "window.__io = new IntersectionObserver(function() {}); \
             window.__io.observe(document.getElementById('shimmer'));",
        )
        .unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        // Let initial observer notification run once so `dirty` is cleared.
        rt.tick_timers_and_raf();
        rt.acknowledge_animation();
        let layout_before = Rc::as_ptr(rt.view.layout.as_ref().unwrap());

        // Subsequent paint-only shimmer tick must mark animation dirty for repaint
        // WITHOUT invalidating `rt.view` or triggering `flush_for_observers()`.
        rt.tick_timers_and_raf();
        assert!(rt.animation_changed());
        assert!(!rt.pending_layout());
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_before,
            "paint-only CSS animation must not trigger observer full layout"
        );

        // A layout-affecting animation (`width`) MUST invalidate `rt.view` and
        // rebuild layout during observer flush.
        let grow = rt.doc.get_element_by_id("grow").unwrap();
        rt.doc.set_attribute(grow, "class", "active");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let capture_before_grow = rt.view.capture_epoch;
        rt.tick_timers_and_raf();
        assert!(rt.animation_changed());
        assert_ne!(
            rt.view.capture_epoch, capture_before_grow,
            "layout-affecting width animation must invalidate layout and capture geometry"
        );
    }

    #[test]
    fn transform_animation_refreshes_geometry_for_observers_without_full_layout() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes slide { from { transform: translateX(0px) } to { transform: translateX(6000px) } }
                #mover { width: 50px; height: 20px; animation: slide 1s linear infinite; }
            </style><div id="mover"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.eval_script(
            "window.__io = new IntersectionObserver(function() {}); \
             window.__io.observe(document.getElementById('mover'));",
        )
        .unwrap();
        let mover = rt.doc.get_element_by_id("mover").unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        rt.acknowledge_animation();
        let before = rt.node_bounds.get(&mover).copied().unwrap().0;
        std::thread::sleep(Duration::from_millis(60));
        rt.tick_timers_and_raf();
        assert!(!rt.pending_layout(), "transform animation must not invalidate layout");
        let after = rt.node_bounds.get(&mover).copied().unwrap().0;
        assert!(
            (after - before).abs() > 50.,
            "observers must see refreshed animated transform geometry ({before} -> {after})"
        );
    }

    #[test]
    fn clipped_text_measurements_and_trailing_offsets_follow_content_edits() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
              #clip { position:relative; overflow:hidden; width:300px; max-height:60px;
                      font:14px/20px sans-serif; line-height:20px; white-space:pre-wrap }
              #tail { display:inline-block; width:30px; height:16px; vertical-align:top }
            </style><div id="clip"><span id="words">original</span><span id="tail"></span></div><div id="other"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let clip = rt.doc.get_element_by_id("clip").unwrap();
        rt.flush_element_layout(clip);
        rt.view.layout_cost = Duration::from_millis(200);
        rt.view.pending_measurements = 0;
        let result = rt.eval_script(r#"
            var clipBox=document.getElementById('clip');
            var wordsBox=document.getElementById('words');
            var tailBox=document.getElementById('tail');
            var sizes=[];
            for (var n of [11,6,3,4,2]) {
                wordsBox.textContent = 'x\n'.repeat(n-1) + 'x';
                sizes.push(clipBox.scrollHeight + '/' + clipBox.offsetHeight);
            }
            var wasRight = tailBox.offsetLeft > 0;
            wordsBox.firstChild.data = 'x\nx\n';
            [sizes.join(','),wasRight,tailBox.offsetLeft,tailBox.offsetTop].join('|')
        "#).unwrap();
        assert_eq!(rt.val_to_string(&result), "220/60,120/60,60/60,80/60,40/40|true|0|40");
        let remaining = rt.view.overflow_measurements;
        assert!(remaining > 0 && remaining < 16);
        let other = rt.doc.get_element_by_id("other").unwrap();
        rt.doc.set_text_content(other, "unrelated");
        rt.flush_box_metric(clip, "scrollHeight");
        assert_eq!(rt.view.overflow_measurements, remaining);
        assert!(rt.pending_layout());
        rt.view.begin_tick();
        assert_eq!(rt.view.overflow_measurements, 16);
    }

    #[test]
    fn delta_capture_matches_full_capture_after_incremental_layout() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                #scroll { width: 200px; height: 60px; overflow: auto; }
                #inner { width: 100%; }
                #block { height: 200px; background: rgb(1, 2, 3); }
                #sticky { position: sticky; top: 4px; height: 12px; }
                #fixed { position: fixed; top: 7px; left: 9px; width: 20px; height: 10px; }
                .paint { color: rgb(10, 20, 30); }
                .paint.red { color: rgb(200, 10, 10); }
            </style>
            <div id="scroll"><div id="inner"><div id="block"></div><div id="sticky"></div><div id="tail" class="paint tail">tail</div></div></div><div id="fixed"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        let scroll = rt.doc.get_element_by_id("scroll").unwrap();
        let tail = rt.doc.get_element_by_id("tail").unwrap();
        let sticky = rt.doc.get_element_by_id("sticky").unwrap();
        let fixed = rt.doc.get_element_by_id("fixed").unwrap();
        assert!(rt.node_bounds.contains_key(&sticky));
        assert!(rt.node_bounds.contains_key(&fixed));

        let compare_full = |rt: &mut JsRuntime| {
            let tree = Rc::clone(rt.view.layout.as_ref().unwrap());
            let styles = Rc::clone(&rt.view.styles);
            let mut bounds = HashMap::new();
            let mut full = View::default();
            full.capture(&rt.doc, &mut bounds, &tree, styles, &mut rt.fonts);
            if bounds.len() != rt.node_bounds.len() {
                let missing: Vec<_> = bounds.keys().filter(|k| !rt.node_bounds.contains_key(k)).collect();
                let extra: Vec<_> = rt.node_bounds.keys().filter(|k| !bounds.contains_key(k)).collect();
                panic!("bounds id count {} vs {}: missing={missing:?} extra={extra:?}", bounds.len(), rt.node_bounds.len());
            }
            for (id, (x, y, w, h)) in &bounds {
                let got = rt
                    .node_bounds
                    .get(id)
                    .unwrap_or_else(|| panic!("delta capture missing bounds for {id:?}"));
                assert_eq!(
                    (got.0, got.1, got.2, got.3),
                    (*x, *y, *w, *h),
                    "bounds mismatch for {id:?}"
                );
            }
            assert_eq!(full.boxes.len(), rt.view.boxes.len(), "box count");
            for (id, a) in &full.boxes {
                let b = rt
                    .view
                    .boxes
                    .get(id)
                    .unwrap_or_else(|| panic!("delta capture missing box metrics for {id:?}"));
                assert_eq!(format!("{a:?}"), format!("{b:?}"), "box metrics for {id:?}");
            }
            assert_eq!(full.content_size, rt.view.content_size, "content size");
        };

        // 1. Scroll clamping + text/layout growth: incremental update + delta capture.
        rt.view.offsets.insert(scroll, 1000.);
        let epoch_before = rt.view.layout.as_ref().unwrap().epoch();
        rt.doc.set_text_content(tail, "short tail");
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        assert_eq!(tree.capture_delta_base(), Some(epoch_before), "incremental layout expected");
        assert_eq!(rt.view.captured_epoch, Some(tree.epoch()));
        let limit1 = rt.view.scroll_limits(scroll).1;
        assert!(limit1 > 0., "scroll content should overflow");
        assert_eq!(
            rt.view.offsets.get(&scroll).copied().unwrap_or(0.),
            limit1,
            "capture must clamp the retained scroll offset to the current limit"
        );
        compare_full(&mut rt);
        rt.doc.set_text_content(tail, "much longer tail text that wraps and grows the inner height significantly");
        rt.flush_for_observers();
        let limit2 = rt.view.scroll_limits(scroll).1;
        assert!(limit2 > limit1, "scroll content should grow");
        assert_eq!(
            rt.view.offsets.get(&scroll).copied().unwrap_or(0.),
            limit1,
            "growing content keeps the retained offset"
        );
        rt.eval_script("document.getElementById('block').style.height='10px';").unwrap();
        rt.flush_for_observers();
        let limit3 = rt.view.scroll_limits(scroll).1;
        assert!(limit3 < limit1, "content should shrink ({limit3} < {limit1})");
        assert_eq!(
            rt.view.offsets.get(&scroll).copied().unwrap_or(0.),
            limit3,
            "shrinking content clamps the retained scroll offset"
        );
        compare_full(&mut rt);

        // 2. Add a child element.
        rt.eval_script(
            "var n=document.createElement('div'); n.id='added'; n.style.height='40px'; \
             document.getElementById('inner').appendChild(n);",
        )
        .unwrap();
        rt.flush_for_observers();
        assert!(rt.node_bounds.contains_key(&rt.doc.get_element_by_id("added").unwrap()));
        compare_full(&mut rt);

        // 3. Remove a child again (pruned ids must disappear from the snapshot).
        let added = rt.doc.get_element_by_id("added").unwrap();
        rt.eval_script("document.getElementById('added').remove();").unwrap();
        rt.flush_for_observers();
        assert!(!rt.node_bounds.contains_key(&added));
        assert!(!rt.view.boxes.contains_key(&added));
        assert!(rt.view.layout.as_ref().unwrap().pruned_dom_ids.contains(&added));
        compare_full(&mut rt);

        // 4. Sticky/fixed positions and scroll clamping remain exact.
        rt.view.offsets.clear();
        rt.flush_for_observers();
        let sticky_y = rt.node_bounds[&sticky].1;
        assert!(sticky_y >= 4.0 - 0.01, "sticky top bound: {sticky_y}");
        assert!(rt.node_bounds.contains_key(&fixed));
        compare_full(&mut rt);

        // 5. Paint-only class change must use the paint-only fast path now that
        //    capture records layout_generation; tree and capture epoch stay.
        let layout_ptr = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        rt.doc.set_attribute(tail, "class", "paint red");
        rt.flush_for_observers();
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_ptr,
            "paint-only class change must not relayout"
        );
        assert_eq!(rt.view.styles[&tail].color, ferrum_css::CssColor::rgb(200, 10, 10));
    }

    fn assert_delta_capture_matches_full(rt: &mut JsRuntime) {
        let tree = Rc::clone(rt.view.layout.as_ref().expect("retained tree"));
        let styles = Rc::clone(&rt.view.styles);
        let mut full_bounds = HashMap::new();
        let mut full = View::default();
        full.capture(&rt.doc, &mut full_bounds, &tree, styles, &mut rt.fonts);
        assert_eq!(
            full_bounds.len(),
            rt.node_bounds.len(),
            "delta capture bounds key count {} vs full {}",
            rt.node_bounds.len(),
            full_bounds.len()
        );
        for (id, (x, y, w, h)) in &full_bounds {
            let got = rt
                .node_bounds
                .get(id)
                .unwrap_or_else(|| panic!("delta capture missing bounds for {id:?}"));
            assert_eq!(
                (got.0, got.1, got.2, got.3),
                (*x, *y, *w, *h),
                "delta capture bounds mismatch for {id:?}"
            );
        }
        for id in rt.node_bounds.keys() {
            assert!(
                full_bounds.contains_key(id),
                "delta capture retained stale bounds for {id:?}"
            );
        }
        assert_eq!(full.boxes.len(), rt.view.boxes.len(), "box metrics count");
        for (id, a) in &full.boxes {
            let b = rt
                .view
                .boxes
                .get(id)
                .unwrap_or_else(|| panic!("delta capture missing box metrics for {id:?}"));
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "box metrics for {id:?}");
        }
        assert_eq!(full.content_size, rt.view.content_size, "content size");
    }

    #[test]
    fn delta_capture_only_lists_changed_and_translated_nodes() {
        let mut html = String::from(
            "<style>body{margin:0} .row{height:10px;background:rgb(1,2,3)} .row.tall{height:30px}</style><body>",
        );
        for i in 0..120 {
            html.push_str(&format!("<div id='r{i}' class='row'></div>"));
        }
        html.push_str("</body>");
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        let epoch0 = rt.view.layout.as_ref().unwrap().epoch();
        let first = rt.doc.get_element_by_id("r0").unwrap();
        let last = rt.doc.get_element_by_id("r119").unwrap();

        // A local height change on the last row: siblings are reused and do
        // not move, so only the changed branch (plus its ancestors) is fresh.
        rt.doc.set_attribute(last, "class", "row tall");
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        assert_eq!(tree.capture_delta_base(), Some(epoch0), "incremental layout expected");
        assert!(!tree.capture_bounds_full(), "local style change must not force a full bounds copy");
        let updated = tree.capture_updated();
        assert!(updated.contains(&last), "changed row must be listed for refresh");
        assert!(!updated.contains(&first), "unchanged earlier sibling must stay untouched");
        assert!(
            updated.len() < 16,
            "delta capture must stay proportional to the changed branch, got {} ids",
            updated.len()
        );
        assert!((rt.node_bounds[&last].3 - 30.0).abs() < 0.01);
        assert_delta_capture_matches_full(&mut rt);

        // Growing the first row translates every following reused sibling;
        // their bounds must be refreshed without falling back to a full copy.
        let epoch1 = rt.view.layout.as_ref().unwrap().epoch();
        rt.doc.set_attribute(first, "class", "row tall");
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        assert_eq!(tree.capture_delta_base(), Some(epoch1));
        assert!(
            !tree.capture_bounds_full(),
            "translated reused subtrees must refresh via delta, not a full copy"
        );
        let updated = tree.capture_updated();
        assert!(updated.contains(&first));
        assert!(updated.contains(&last), "translated sibling must be refreshed");
        assert!((rt.node_bounds[&last].1 - 1210.0).abs() < 0.01);
        assert_delta_capture_matches_full(&mut rt);
    }

    #[test]
    fn delta_capture_drops_hidden_inline_fragment_bounds() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>body{margin:0} #box{width:300px} #inl{display:inline} #box2{width:300px} #inner{display:inline}</style>
                   <div id="box">before <span id="inl">middle text</span> after</div>
                   <div id="box2">before <span id="inner">nested inline</span> after</div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        let box_id = rt.doc.get_element_by_id("box").unwrap();
        let box2 = rt.doc.get_element_by_id("box2").unwrap();
        let inl = rt.doc.get_element_by_id("inl").unwrap();
        let inner = rt.doc.get_element_by_id("inner").unwrap();
        assert!(rt.node_bounds.contains_key(&inl), "inline fragment must be recorded after initial capture");
        assert!(rt.node_bounds.contains_key(&inner), "nested inline fragment must be recorded");
        let epoch0 = rt.view.layout.as_ref().unwrap().epoch();
        rt.doc.set_attribute(inl, "style", "display:none");
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        assert_eq!(tree.capture_delta_base(), Some(epoch0));
        assert!(
            !tree.node_bounds.contains_key(&inl),
            "hidden inline fragment must leave new node_bounds"
        );
        assert!(
            !rt.node_bounds.contains_key(&inl),
            "delta capture must drop stale inline bounds"
        );
        assert!(!rt.view.boxes.contains_key(&inl), "stale box metrics must be dropped");
        assert!(rt.node_bounds.contains_key(&box_id));
        assert_delta_capture_matches_full(&mut rt);

        // Hiding the whole containing block must also drop inline fragment
        // bounds of its reused/dropped descendants.
        let epoch1 = rt.view.layout.as_ref().unwrap().epoch();
        rt.doc.set_attribute(box2, "style", "display:none");
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        assert_eq!(tree.capture_delta_base(), Some(epoch1));
        assert!(!tree.node_bounds.contains_key(&box2), "hidden block must leave node_bounds");
        assert!(!rt.node_bounds.contains_key(&box2), "hidden block bounds must be dropped");
        assert!(
            !rt.node_bounds.contains_key(&inner),
            "inline fragment inside a hidden block must be dropped from delta bounds"
        );
        assert!(!rt.view.boxes.contains_key(&inner), "hidden nested inline box metrics must be dropped");
        assert_delta_capture_matches_full(&mut rt);
    }

    #[test]
    fn chained_container_updates_keep_one_delta_capture_base() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    body { margin: 0; }
                    #c { container-type: inline-size; width: 200px; height: 80px; background: rgb(240, 240, 240); }
                    #child { width: 50px; height: 20px; background: rgb(10, 20, 30); }
                    @container (min-width: 300px) { #child { width: 150px; height: 30px; } }
                    #tail { height: 10px; }
                </style><div id="c"><div id="child">x</div></div><div id="tail"></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        let c = rt.doc.get_element_by_id("c").unwrap();
        let child = rt.doc.get_element_by_id("child").unwrap();
        let tail = rt.doc.get_element_by_id("tail").unwrap();
        assert_eq!(rt.node_bounds[&child].2, 50.0);
        let epoch0 = rt.view.layout.as_ref().unwrap().epoch();

        rt.doc.set_attribute(
            c,
            "style",
            "container-type:inline-size;width:400px;height:80px;background:rgb(240,240,240)",
        );
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        assert!(tree.epoch() > epoch0, "container geometry pass must advance epoch");
        assert_eq!(
            tree.capture_delta_base(),
            Some(epoch0),
            "multi-round container update must keep the originally captured base epoch"
        );
        assert_eq!(rt.node_bounds[&child].2, 150.0);
        assert_eq!(rt.node_bounds[&child].3, 30.0);
        let updated = tree.capture_updated();
        assert!(updated.contains(&child), "changed container child must be refreshed");
        assert!(
            !updated.contains(&tail),
            "unchanged following sibling must stay out of the delta"
        );
        assert_delta_capture_matches_full(&mut rt);
    }

    #[test]
    fn three_container_rounds_refresh_boxes_laid_out_in_an_intermediate_epoch() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    body { margin: 0; }
                    #outer { container-type: inline-size; width: 200px; }
                    #left { width: 50px; height: 40px; overflow: auto; }
                    #filler { width: 400px; height: 200px; }
                    #right { container-type: inline-size; width: 100px; }
                    #leaf { width: 20px; height: 10px; }
                    @container (min-width: 300px) {
                        #left { width: 150px; }
                        #right { width: 250px; }
                    }
                    @container (min-width: 200px) {
                        #leaf { width: 60px; height: 30px; }
                    }
                </style><div id="outer"><div id="left"><div id="filler"></div></div><div id="right"><div id="leaf"></div></div></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        let outer = rt.doc.get_element_by_id("outer").unwrap();
        let left = rt.doc.get_element_by_id("left").unwrap();
        let leaf = rt.doc.get_element_by_id("leaf").unwrap();
        assert_eq!(rt.view.boxes[&left].client_width, 50.0);
        assert_eq!(rt.node_bounds[&leaf].2, 20.0);
        let epoch0 = rt.view.layout.as_ref().unwrap().epoch();

        rt.doc.set_attribute(outer, "style", "container-type:inline-size;width:400px");
        rt.flush_for_observers();
        let tree = rt.view.layout.as_ref().unwrap();
        // Outer resize -> container feedback resizes #left/#right on one of
        // the middle passes and #leaf on the final pass; #left is reused in
        // the last pass even though its metrics changed after the snapshot.
        assert!(
            tree.epoch() >= epoch0 + 3,
            "expected more than two container rounds, got epoch {} from {epoch0}",
            tree.epoch()
        );
        assert_eq!(
            tree.capture_delta_base(),
            Some(epoch0),
            "chained rounds must keep the originally captured base epoch"
        );
        assert_eq!(rt.node_bounds[&left].2, 150.0);
        assert_eq!(rt.node_bounds[&leaf].2, 60.0);
        assert_eq!(rt.node_bounds[&leaf].3, 30.0);
        fn find<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children().iter().find_map(|child| find(child, id))
        }
        let left_node = find(tree.root(), left).expect("#left layout node");
        assert!(
            left_node.laid_out_after(epoch0),
            "#left must be laid out after the captured base epoch"
        );
        assert!(
            !left_node.laid_out_in_epoch(tree.epoch()),
            "#left must be reused in the last container round for the intermediate-epoch case"
        );
        assert_eq!(
            rt.view.boxes[&left].client_width, 150.0,
            "box metrics of a node laid out in an intermediate container round must refresh"
        );
        assert_delta_capture_matches_full(&mut rt);
    }

    #[test]
    fn measuring_a_constrained_dialog_uses_its_new_height_with_a_busy_page() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<div id="box" style="position:fixed; height:1100px; width:700px"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let id = rt.doc.get_element_by_id("box").unwrap();
        rt.view.begin_tick();
        rt.flush_element_layout(id);
        rt.view.layout_cost = Duration::from_millis(240);
        rt.view.pending_measurements = 0;
        let result = rt.eval_script(r#"
            var box = document.getElementById("box");
            box.style.maxHeight = "748px";
            var height = parseFloat(getComputedStyle(box).height);
            box.style.top = (748 - height) / 2 + "px";
            [height, box.getBoundingClientRect().top].join();
        "#).unwrap();
        assert_eq!(rt.val_to_string(&result), "748,0");
        assert_eq!(rt.view.positioned_measurements, 0);
    }

    #[test]
    fn inherited_size_remains_measurable_after_expensive_layout() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<div id="outer" style="--panel:160px"><div><div id="video" style="width:var(--panel);height:100px"></div></div></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let outer = rt.doc.get_element_by_id("outer").unwrap();
        let video = rt.doc.get_element_by_id("video").unwrap();
        assert_eq!(rt.view.pending_measurements, 3);
        rt.flush_element_layout(video);
        assert_eq!(rt.view.boxes[&video].client_width, 160.);
        rt.view.layout_cost = Duration::from_millis(200);
        rt.doc.set_attribute(outer, "style", "--panel:315px");
        rt.flush_element_layout(video);
        assert_eq!(rt.view.boxes[&video].client_width, 315.);
        assert_eq!(rt.view.pending_measurements, 2);
        rt.flush_element_layout(video);
        assert_eq!(rt.view.pending_measurements, 2);
        rt.view.begin_tick();
        assert_eq!(rt.view.pending_measurements, 3);
        assert_eq!(rt.view.layout_cost, Duration::ZERO);
    }

    #[test]
    fn get_computed_style_resolves_lazily_inside_display_none_and_datalist() {
        let mut html = String::from(
            r#"<style>
                #dl { color: rgb(20, 120, 200); font-size: 18px; --tag-bg: rgb(250, 240, 10); }
                #dl option.hi { background-color: var(--tag-bg); font-weight: 700; }
                #hidden-wrap { display: none; color: rgb(15, 160, 80); font-size: 24px; }
                #hidden-child { margin-left: 12px; }
            </style><datalist id="dl">"#,
        );
        for i in 0..300 {
            let cls = if i == 7 { " class=\"hi\" id=\"opt7\"" } else { "" };
            html.push_str(&format!("<option{cls}>Item {i}</option>"));
        }
        html.push_str(
            r#"</datalist><div id="hidden-wrap"><span id="hidden-child">Secret</span></div>"#,
        );
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        assert!(
            rt.view.styles.len() < 30,
            "display:none / datalist descendants must not bloat styles map, got {}",
            rt.view.styles.len()
        );
        let res = rt
            .eval_script(
                r#"
                var dl = getComputedStyle(document.getElementById('dl'));
                var opt = getComputedStyle(document.getElementById('opt7'));
                var child = getComputedStyle(document.getElementById('hidden-child'));
                [
                    dl.display,
                    opt.color,
                    opt.fontSize,
                    opt.backgroundColor,
                    opt.fontWeight,
                    child.color,
                    child.fontSize,
                    child.marginLeft
                ].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "none|rgb(20, 120, 200)|18px|rgb(250, 240, 10)|700|rgb(15, 160, 80)|24px|12px"
        );
    }
    #[test]
    fn incremental_forced_reflow_is_attributed_to_layout_and_skips_paint_only_work() {
        let mut html = String::from(
            "<style>\
               .box { width: 20px; height: 10px; color: rgb(10, 10, 10); }\
               .hot { width: 30px; }\
               .red { color: rgb(200, 10, 10); }\
             </style>",
        );
        for i in 0..200 {
            html.push_str(&format!("<div class='box' id='n{i}'>x</div>"));
        }
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let n0 = rt.doc.get_element_by_id("n0").unwrap();
        rt.flush_layout();
        rt.acknowledge_animation();
        let _ = rt.take_js_tick_telemetry();
        // Width change: incremental forced layout must report Layout time, not JS/rAF.
        rt.doc.set_attribute(n0, "class", "box hot");
        rt.flush_element_layout(n0);
        assert_eq!(rt.node_bounds[&n0].2, 30.0);
        let tick = rt.take_js_tick_telemetry();
        assert!(tick.forced_style_us > 0, "forced style must be attributed to Style");
        assert!(
            tick.forced_layout_us > 0,
            "incremental layout path must be attributed to Layout, got {tick:?}"
        );
        assert_eq!(tick.raf_us, 0);
        assert!(
            rt.view.cascade.last_recomputed() <= 4,
            "leaf class change should recompute a small delta, got {}",
            rt.view.cascade.last_recomputed()
        );

        // Paint-only class change: updates computed styles without moving boxes.
        let before = rt.node_bounds[&n0];
        let layout_ptr = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        let _ = rt.take_js_tick_telemetry();
        rt.doc.set_attribute(n0, "class", "box hot red");
        rt.flush_element_layout(n0);
        assert_eq!(
            rt.view.styles[&n0].color,
            ferrum_css::CssColor::rgb(200, 10, 10)
        );
        assert_eq!(rt.node_bounds[&n0], before);
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_ptr,
            "paint-only style change must not rebuild the layout tree"
        );
        assert!(rt.view.style_generation == Some(rt.doc.visual_generation));
    }

    #[test]
    fn paint_only_animations_do_not_block_incremental_layout() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes fade { from { opacity: 0.2; } to { opacity: 1; } }
                @keyframes grow { from { width: 10px; } to { width: 30px; } }
                #fade { width: 20px; height: 10px; animation: fade 1s linear infinite; }
                #grow { width: 10px; height: 10px; }
                #grow.active { animation: grow 1s linear infinite; }
                .t { transition: color 200ms linear; }
            </style><div id="fade"></div><div id="grow"></div><div id="t" class="t">x</div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let styles = (*rt.view.styles).clone();
        assert!(
            !rt.has_layout_affecting_animations(&styles),
            "opacity keyframe animation is paint-only"
        );
        assert!(!rt.has_full_layout_animations(&styles));

        let grow = rt.doc.get_element_by_id("grow").unwrap();
        rt.doc.set_attribute(grow, "class", "active");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let styles = (*rt.view.styles).clone();
        assert!(
            rt.has_layout_affecting_animations(&styles),
            "width keyframe animation affects geometry"
        );
        assert!(
            !rt.has_full_layout_animations(&styles),
            "width animation should stay on the incremental layout path"
        );
        assert!(!rt.animations_affect_font_metrics());
    }

    #[test]
    fn observer_class_storm_uses_delta_cascade_and_paint_only_layout() {
        let mut html = String::from(
            r#"<style>
               .wrap { width: 300px; }
               .card { width: 20px; height: 10px; background: rgb(255, 255, 255); }
               .card.hi { background: rgb(240, 240, 250); }
               .card .name { color: rgb(10, 10, 10); }
             </style><div class='wrap'>"#,
        );
        for i in 0..300 {
            html.push_str(&format!(
                "<div class='card' id='c{i}'><span class='name'>n{i}</span></div>"
            ));
        }
        html.push_str("</div>");
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.eval_script(
            r#"
             window.__entries = 0;
             var cards = Array.prototype.slice.call(document.querySelectorAll('.card'));
             var ro = new ResizeObserver(function (es) {
               window.__entries += es.length;
               for (var i = 0; i < es.length; i++) es[i].target.classList.toggle('hi');
             });
             cards.forEach(function (c) { ro.observe(c); });
            "#,
        )
        .unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let layout_ptr = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        let total_styles = rt.view.styles.len();
        assert!(total_styles > 600);
        // Initial ResizeObserver delivery toggles every card's paint-only class.
        rt.tick_timers_and_raf();
        let entries = rt.eval_script("window.__entries").unwrap();
        assert!(
            rt.val_to_string(&entries).parse::<usize>().unwrap() >= 300,
            "ResizeObserver callback must see all initial targets"
        );
        let hi = rt.eval_script("document.querySelectorAll('.card.hi').length").unwrap();
        assert_eq!(rt.val_to_string(&hi), "300");
        assert!(
            rt.view.cascade.last_recomputed() <= 301,
            "observer class storm should recompute changed cards only, got {} of {}",
            rt.view.cascade.last_recomputed(),
            total_styles
        );
        assert!(rt.view.cascade.last_recomputed() * 2 < total_styles);
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_ptr,
            "paint-only observer classes must not rebuild the layout tree"
        );
        assert!(!rt.pending_layout());
        assert!(!rt.view.observers.dirty);
    }

    #[test]
    fn budgeted_reads_see_sibling_and_checked_style_changes() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<!doctype html><style>
                  :root { --ink: rgb(1, 2, 3); --bg: rgb(250, 250, 250); }
                  body.flip { --ink: rgb(9, 8, 7); }
                  .item { color: var(--ink); background: var(--bg); }
                  .item .link { color: var(--ink); }
                  #box.hot .child { font-weight: 700; }
                  [data-state='on'] .child { padding-left: 7px; }
                  .x + .b { width: 33px; }
                  .x ~ .b .leaf { height: 21px; }
                  input:checked + label { color: rgb(5, 6, 7); }
                </style>
                <body>
                  <div id="box" class="item"><span class="child">c</span><span class="link">l</span></div>
                  <div id="a" class="a">a</div>
                  <div id="b" class="b">b<span class="leaf">x</span></div>
                  <input id="cb" type="checkbox"><label id="lb">L</label>
                </body>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                const byId = id => document.getElementById(id);
                const cs = id => getComputedStyle(byId(id));
                const out = [];
                out.push(cs('box').color, cs('box').backgroundColor);
                document.body.classList.add('flip');
                out.push(cs('box').color, cs('box').backgroundColor);
                document.documentElement.style.setProperty('--ink', 'rgb(4, 5, 6)');
                out.push(cs('box').color);
                document.body.classList.remove('flip');
                out.push(cs('box').color);
                byId('box').classList.add('hot');
                out.push(getComputedStyle(byId('box').firstElementChild).fontWeight);
                byId('box').dataset.state = 'on';
                out.push(getComputedStyle(byId('box').firstElementChild).paddingLeft);
                byId('a').className = 'x';
                out.push(cs('b').width, getComputedStyle(byId('b').firstElementChild).height);
                byId('cb').checked = true;
                out.push(cs('lb').color);
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "rgb(1, 2, 3)|rgb(250, 250, 250)|rgb(9, 8, 7)|rgb(250, 250, 250)|rgb(9, 8, 7)|rgb(4, 5, 6)|700|7px|33px|21px|rgb(5, 6, 7)"
        );
    }

    #[test]
    fn budgeted_reads_follow_inherited_state_and_sibling_updates_without_bypassing_budget() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<!doctype html><style>
                  body { margin: 0; }
                  #panel { --tone: rgb(10, 20, 30); width: 100px; height: 20px; }
                  #panel.alt { --tone: rgb(40, 50, 60); }
                  #inherit { color: var(--tone); }
                  .toggle + .target { background-color: rgb(1, 2, 3); }
                  .toggle.off + .target { background-color: rgb(4, 5, 6); }
                  input:disabled + label.state { color: rgb(7, 8, 9); }
                  .lead ~ .tail { height: 22px; }
                  .lead ~ .tail .deep { width: 44px; }
                  #unrelated { width: 55px; height: 10px; }
                </style>
                <body>
                  <div id="panel"><div id="inherit">x</div></div>
                  <div id="toggle" class="toggle off">t</div><div id="target" class="target">g</div>
                  <input id="state" type="checkbox"><label id="label" class="state">L</label>
                  <div id="lead" class="pre">l</div><div id="tail" class="tail"><span id="deep" class="deep">d</span></div>
                  <div id="unrelated"></div>
                </body>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                var byId = id => document.getElementById(id);
                var cs = id => getComputedStyle(byId(id));
                var out = [];
                byId('panel').classList.add('alt');
                out.push(cs('inherit').color);
                byId('toggle').classList.remove('off');
                out.push(cs('target').backgroundColor);
                byId('state').disabled = true;
                out.push(cs('label').color);
                byId('lead').className = 'lead';
                out.push(cs('tail').height, cs('deep').width);
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "rgb(40, 50, 60)|rgb(1, 2, 3)|rgb(7, 8, 9)|22px|44px"
        );
        assert_eq!(rt.view.pending_measurements, 2, "one forced layout allowed");
        let layout_ptr = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        let styles_ptr = Rc::as_ptr(&rt.view.styles);
        let pending = rt.view.pending_measurements;
        let repeat = rt
            .eval_script(
                r#"
                var byId = id => document.getElementById(id);
                var cs = id => getComputedStyle(byId(id));
                [cs('tail').height, cs('deep').width, cs('inherit').color].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&repeat), "22px|44px|rgb(40, 50, 60)");
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_ptr,
            "repeated queries must reuse the published layout"
        );
        assert_eq!(
            Rc::as_ptr(&rt.view.styles),
            styles_ptr,
            "repeated queries must reuse the cached style map"
        );
        assert_eq!(rt.view.pending_measurements, pending);

        // An unrelated geometry read is still refused once the turn budget is
        // exhausted, even while sibling rules exist.
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let unrelated = rt
            .eval_script(
                r#"
                var byId = id => document.getElementById(id);
                byId('panel').classList.remove('alt');
                getComputedStyle(byId('unrelated')).width
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&unrelated), "55px");
        assert_eq!(
            rt.view.pending_measurements, 3,
            "unrelated forced layout must stay blocked by the budget"
        );
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_ptr,
            "unrelated query must not rebuild the layout"
        );
    }

    #[test]
    fn budgeted_style_reads_observe_focus_and_focus_within() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    #field { color: rgb(1, 2, 3); outline-color: rgb(4, 5, 6); }
                    #field:focus { color: rgb(200, 10, 10); outline-color: rgb(20, 30, 40); }
                    #wrap { background-color: rgb(250, 250, 250); }
                    #wrap:focus-within { background-color: rgb(9, 8, 7); }
                </style><div id="wrap"><input id="field"></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                var field = document.getElementById('field');
                var wrap = document.getElementById('wrap');
                field.focus();
                [
                    getComputedStyle(field).color,
                    getComputedStyle(field).outlineColor,
                    getComputedStyle(wrap).backgroundColor
                ].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "rgb(200, 10, 10)|rgb(20, 30, 40)|rgb(9, 8, 7)"
        );
        assert_eq!(
            rt.view.pending_style_flushes,
            STYLE_FLUSH_BUDGET - 1,
            "one style-only flush spent; subsequent reads in the same generation reuse it"
        );
    }

    #[test]
    fn budgeted_style_reads_see_relational_has_changes() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    #box:has(.flag) .target { color: rgb(200, 10, 20); }
                    .target { color: rgb(1, 2, 3); }
                </style><div id="box"><span id="flag"></span><span id="target" class="target">t</span></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                var flag = document.getElementById('flag');
                var target = document.getElementById('target');
                var out = [];
                out.push(getComputedStyle(target).color);
                flag.className = 'flag';
                out.push(getComputedStyle(target).color);
                flag.className = '';
                out.push(getComputedStyle(target).color);
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "rgb(1, 2, 3)|rgb(200, 10, 20)|rgb(1, 2, 3)"
        );
        assert!(rt.view.pending_style_flushes < STYLE_FLUSH_BUDGET);
    }

    #[test]
    fn budgeted_style_flushes_are_bounded_for_shadow_dom_reads() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    .light { color: rgb(1, 2, 3); }
                    .light.hot { color: rgb(9, 8, 7); }
                </style><div id="host"><span id="light" class="light">x</span></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let host = rt.doc.get_element_by_id("host").unwrap();
        let shadow = rt
            .doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .unwrap();
        let slot = rt
            .doc
            .create_element("slot", ferrum_html::Namespace::Html, Vec::new());
        rt.doc.append_child(shadow, slot);
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let flushed = STYLE_FLUSH_BUDGET as usize;
        let iterations = flushed + 4;
        let script = format!(
            r#"
            var el = document.getElementById('light');
            var out = [];
            for (var i = 0; i < {iterations}; i++) {{
                el.classList.toggle('hot');
                out.push(getComputedStyle(el).color);
            }}
            out.join('|')
            "#
        );
        let res = rt.eval_script(&script).unwrap();
        let out = rt.val_to_string(&res);
        let parts: Vec<&str> = out.split('|').collect();
        assert_eq!(parts.len(), iterations);
        for i in 0..flushed {
            assert_eq!(parts[i], if i % 2 == 0 { "rgb(9, 8, 7)" } else { "rgb(1, 2, 3)" });
        }
        for value in &parts[flushed..] {
            assert_eq!(*value, parts[flushed - 1], "flushes must stop at the per-tick budget");
        }
        assert_eq!(rt.view.pending_style_flushes, 0);
        assert_ne!(
            rt.view.style_generation,
            Some(rt.doc.visual_generation),
            "later mutations wait for the next paint/tick"
        );
    }

    #[test]
    fn pending_style_layout_tracks_flow_siblings_height_and_display() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    body { margin: 0; }
                    #panel { height: 20px; width: 50px; color: rgb(1, 2, 3); }
                    #panel.tall { height: 40px; }
                    #next { height: 10px; }
                    #gone { height: 15px; }
                    #gone.off { display: none; }
                    #after { height: 12px; }
                </style><div id="panel"></div><div id="next"></div><div id="gone"></div><div id="after"></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                const top = id => Math.round(document.getElementById(id).getBoundingClientRect().top);
                const byId = id => document.getElementById(id);
                const out = [];
                out.push(top('next'), top('after'));
                byId('panel').classList.add('tall');
                getComputedStyle(byId('panel')).color;
                out.push(top('next'), top('after'));
                byId('gone').classList.add('off');
                getComputedStyle(byId('gone')).color;
                out.push(top('next'), top('after'));
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&res), "20|45|40|65|40|50");
    }

    #[test]
    fn pending_style_layout_isolated_fixed_node_keeps_flow_siblings() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    body { margin: 0; }
                    #fixed { position: fixed; top: 0; left: 0; width: 20px; height: 20px; color: rgb(1, 2, 3); }
                    #fixed.tall { height: 40px; }
                    #flow { height: 10px; }
                </style><div id="fixed"></div><div id="flow"></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let fixed_id = rt.doc.get_element_by_id("fixed").unwrap();
        rt.eval_script(
            r#"
            var f = document.getElementById('fixed');
            f.classList.add('tall');
            getComputedStyle(f).color;
            "#,
        )
        .unwrap();
        assert!(rt.view.pending_style_layout);
        assert!(
            !rt.view.pending_style_layout_all,
            "fixed out-of-flow change must not mark the whole flow dirty"
        );
        assert!(rt.view.pending_style_layout_nodes.contains(&fixed_id));
        let flow = rt
            .eval_script(
                r#"Math.round(document.getElementById('flow').getBoundingClientRect().top)"#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&flow), "0");
        assert_eq!(
            rt.view.pending_measurements, 3,
            "an isolated sibling must not consume the general measurement quota"
        );
        let fixed_height = rt
            .eval_script(
                r#"Math.round(document.getElementById('fixed').getBoundingClientRect().height)"#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&fixed_height), "40");
        assert_eq!(rt.view.pending_measurements, 2);
        assert_eq!(rt.view.pending_style_measurements, STYLE_MEASUREMENT_BUDGET);
    }

    #[test]
    fn pending_style_layout_absolute_shrink_inside_scroll_container_clamps_and_moves_siblings() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    body { margin: 0; }
                    #scroller { position: relative; width: 100px; height: 60px; overflow: auto; }
                    #abs { position: absolute; top: 100px; left: 0; width: 40px; height: 200px; }
                    #abs.short { height: 20px; }
                    #sibling { height: 30px; width: 40px; }
                </style><div id="scroller"><div id="abs"></div><div id="sibling"></div></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let scroller = rt.doc.get_element_by_id("scroller").unwrap();
        let abs = rt.doc.get_element_by_id("abs").unwrap();
        // Scroll near the bottom: the absolute child extends scrollable overflow.
        let before = rt
            .eval_script(
                r#"
                var sc = document.getElementById('scroller');
                sc.scrollTop = 100000;
                var sib = document.getElementById('sibling');
                [Math.round(sc.scrollHeight), Math.round(sc.scrollTop),
                 Math.round(sib.getBoundingClientRect().top)].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&before), "300|240|-240");
        // Style-only shrink of the absolute child must clamp scrollTop even
        // when the following read targets an unchanged flow sibling.
        rt.eval_script(
            r#"
            var abs = document.getElementById('abs');
            abs.classList.add('short');
            getComputedStyle(abs).color;
            "#,
        )
        .unwrap();
        assert!(
            rt.view.pending_style_layout_all,
            "an absolute change inside a scroll container is not isolated"
        );
        let after = rt
            .eval_script(
                r#"
                var sc = document.getElementById('scroller');
                var sib = document.getElementById('sibling');
                [Math.round(sc.scrollHeight), Math.round(sc.scrollTop),
                 Math.round(sib.getBoundingClientRect().top)].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&after), "120|60|-60");
        assert_eq!(rt.view.pending_measurements, 2);
        assert_eq!(rt.view.pending_style_measurements, STYLE_MEASUREMENT_BUDGET);
        assert_eq!(
            rt.view.offsets.get(&scroller).copied().unwrap_or_default(),
            60.
        );
        let _ = abs;
    }

    #[test]
    fn pending_style_layout_spends_reserved_quota_on_ancestor_and_descendant() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    body { margin: 0; }
                    #panel { height: 20px; padding-top: 10px; width: 100px; color: rgb(1, 2, 3); }
                    #panel.tall { height: 40px; padding-top: 30px; }
                    #panel.m1 { width: 101px; }
                    #panel.m2 { width: 102px; }
                    #panel.m3 { width: 103px; }
                    #child { height: 5px; }
                </style><div id="panel"><div id="child"></div></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                const byId = id => document.getElementById(id);
                const p = byId('panel'), c = byId('child'), b = document.body;
                const height = el => Math.round(el.getBoundingClientRect().height);
                const top = el => Math.round(el.getBoundingClientRect().top);
                const out = [height(b), top(c)];
                // Spend the three general forced-layout measurements.
                p.classList.add('m1'); p.getBoundingClientRect().width;
                p.classList.add('m2'); p.getBoundingClientRect().width;
                p.classList.add('m3'); p.getBoundingClientRect().width;
                p.classList.add('tall');
                getComputedStyle(p).color;
                out.push(height(b));
                p.classList.remove('tall');
                getComputedStyle(p).color;
                out.push(top(c));
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&res), "30|10|70|10");
        assert_eq!(rt.view.pending_measurements, 0);
        assert_eq!(
            rt.view.pending_style_measurements, 0,
            "ancestor + descendant reads must consume reserved style-layout quota"
        );
    }

    #[test]
    fn budgeted_reads_see_default_selected_and_select_option_state() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    option { color: rgb(1, 2, 3); }
                    option:checked { color: rgb(200, 10, 10); }
                </style><select id="sel"><option id="o1" selected>one</option><option id="o2">two</option></select>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                var s = document.getElementById('sel');
                var o1 = document.getElementById('o1');
                var o2 = document.getElementById('o2');
                var out = [getComputedStyle(o1).color, getComputedStyle(o2).color];
                s.selectedIndex = 1;
                out.push(getComputedStyle(o1).color, getComputedStyle(o2).color);
                o2.defaultSelected = false;
                out.push(getComputedStyle(o2).color);
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "rgb(200, 10, 10)|rgb(1, 2, 3)|rgb(1, 2, 3)|rgb(200, 10, 10)|rgb(1, 2, 3)"
        );
    }

    #[test]
    fn budgeted_reads_see_unmarked_in_place_option_state() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    option { color: rgb(1, 2, 3); }
                    option:checked { color: rgb(200, 10, 10); }
                </style><select id="sel"><option id="o1" selected>one</option></select>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let o1 = rt.doc.get_element_by_id("o1").unwrap();
        rt.flush_layout();
        let initial = rt
            .eval_script(r#"getComputedStyle(document.getElementById('o1')).color"#)
            .unwrap();
        assert_eq!(rt.val_to_string(&initial), "rgb(200, 10, 10)");
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        // Simulate an in-place `selected` write that bypasses DOM stamps.
        rt.doc.as_element_mut(o1).unwrap().selected = false;
        let res = rt
            .eval_script(r#"getComputedStyle(document.getElementById('o1')).color"#)
            .unwrap();
        assert_eq!(rt.val_to_string(&res), "rgb(1, 2, 3)");
    }

    #[test]
    fn budgeted_reads_see_mutation_deeper_than_ancestor_stamp_cap() {
        let mut doc = parse_html(
            r#"<style>
                body { margin: 0; }
                .deep { color: rgb(1, 2, 3); }
                .deep.hot { color: rgb(200, 10, 10); }
            </style><div id="root"></div>"#,
        );
        // The style cascade stops descending at depth 512, so #target sits at
        // exactly that depth and still receives `.deep`. The ancestor chain to
        // the Document root is longer than the old 512-step stamp cap, so this
        // also verifies that the mutation stamp reaches the root.
        let mut cur = doc.get_element_by_id("root").unwrap();
        for _ in 0..509 {
            let el = doc.create_element(
                "div",
                ferrum_html::Namespace::Html,
                vec![("class".to_owned(), "deep".to_owned())],
            );
            doc.append_child(cur, el);
            cur = el;
        }
        let target = doc.create_element(
            "span",
            ferrum_html::Namespace::Html,
            vec![
                ("id".to_owned(), "target".to_owned()),
                ("class".to_owned(), "deep".to_owned()),
            ],
        );
        doc.append_child(cur, target);
        let mut rt = JsRuntime::new(
            doc,
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let initial = rt
            .eval_script(r#"getComputedStyle(document.getElementById('target')).color"#)
            .unwrap();
        assert_eq!(rt.val_to_string(&initial), "rgb(1, 2, 3)");
        let root_stamp = rt.doc.subtree_mutation(rt.doc.root());
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let res = rt
            .eval_script(
                r#"
                var t = document.getElementById('target');
                var out = [getComputedStyle(t).color];
                t.classList.add('hot');
                out.push(getComputedStyle(t).color);
                out.join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "rgb(1, 2, 3)|rgb(200, 10, 10)"
        );
        assert_ne!(
            rt.doc.subtree_mutation(rt.doc.root()),
            root_stamp,
            "deep mutation stamps must reach the Document root"
        );
    }

    #[test]
    fn pending_style_layout_records_ancestors_deeper_than_old_128_cap() {
        let mut doc = parse_html("<!doctype html><html><body></body></html>");
        let body = doc.body().unwrap();
        let mut cur = body;
        for _ in 0..140 {
            let el = doc.create_element(
                "div",
                ferrum_html::Namespace::Html,
                vec![("class".to_owned(), "deep".to_owned())],
            );
            doc.append_child(cur, el);
            cur = el;
        }
        let leaf = doc.create_element(
            "div",
            ferrum_html::Namespace::Html,
            vec![("id".to_owned(), "leaf".to_owned())],
        );
        doc.append_child(cur, leaf);
        let mut rt = JsRuntime::new(
            doc,
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        rt.view.record_pending_style_layout(&rt.doc, leaf);
        assert!(rt.view.pending_style_layout);
        assert!(
            !rt.view.pending_style_layout_all,
            "140 ancestors fit the per-node reserved-quota sets"
        );
        assert!(
            rt.view.pending_style_layout_ancestors.contains(&body),
            "ancestors above the old 128-step cap must stay recorded"
        );
        assert!(rt.pending_style_layout_affects(body));
    }

    #[test]
    fn budgeted_style_reads_see_hover_interaction_without_dom_mutation() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    #item { color: rgb(1, 2, 3); width: 20px; height: 10px; }
                    #item:hover { color: rgb(9, 8, 7); width: 40px; }
                </style><div id="item"></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let item = rt.doc.get_element_by_id("item").unwrap();
        // Simulate the pointer path updating hover interaction before events
        // run: a synchronous handler must not reuse the pre-hover snapshot.
        rt.view.sources.interaction.hovered.insert(item);
        rt.view.invalidate_interaction_styles();
        let res = rt
            .eval_script(
                r#"
                var el = document.getElementById('item');
                [getComputedStyle(el).color,
                 Math.round(el.getBoundingClientRect().width)].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&res), "rgb(9, 8, 7)|40");
    }

    #[test]
    fn style_sheets_cache_invalidates_on_text_media_adoption_and_viewport() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style id="s">#t { color: rgb(1, 2, 3); }</style>
                <style id="dark" media="(prefers-color-scheme: dark)">#t { color: rgb(11, 12, 13); }</style>
                <style id="reduce" media="(prefers-reduced-motion: reduce)">#t { color: rgb(21, 22, 23); }</style>
                <div id="t"></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        // Keep the media-query inputs deterministic: `JsRuntime::new` seeds
        // `reduced_motion` from the host OS, which must not affect this test.
        rt.initialize_reduced_motion(false);
        rt.dark_mode = false;
        rt.flush_layout();
        rt.view.invalidate();
        rt.view.begin_tick();
        let color = |rt: &mut JsRuntime| {
            let v = rt
                .eval_script(r#"getComputedStyle(document.getElementById('t')).color"#)
                .unwrap();
            rt.val_to_string(&v)
        };
        // Force a style-only recompute without touching the document or
        // clearing the stylesheet cache directly, so a cache hit/miss depends
        // on the key inputs compared by `style_sheets`.
        let force_style = |rt: &mut JsRuntime| {
            rt.view.style_generation = None;
            rt.view.visual_generation = None;
            rt.view.layout_cost = Duration::ZERO;
            rt.view.pending_style_flushes = STYLE_FLUSH_BUDGET;
        };
        assert_eq!(color(&mut rt), "rgb(1, 2, 3)");

        // Inline <style> text mutation.
        rt.eval_script(r#"document.getElementById('s').textContent = '#t { color: rgb(9, 8, 7); }'"#)
            .unwrap();
        assert_eq!(color(&mut rt), "rgb(9, 8, 7)");

        // media attribute disables/re-enables the sheet.
        rt.eval_script(r#"document.getElementById('s').media = 'print'"#)
            .unwrap();
        assert_eq!(color(&mut rt), "rgb(0, 0, 0)");
        rt.eval_script(r#"document.getElementById('s').media = ''"#)
            .unwrap();
        assert_eq!(color(&mut rt), "rgb(9, 8, 7)");

        // Constructable adopted stylesheet.
        rt.eval_script(
            r#"
            var sh = new CSSStyleSheet();
            sh.replaceSync('#t { color: rgb(50, 60, 70); }');
            document.adoptedStyleSheets = [sh];
            "#,
        )
        .unwrap();
        assert_eq!(color(&mut rt), "rgb(50, 60, 70)");
        rt.eval_script("document.adoptedStyleSheets = [];").unwrap();
        assert_eq!(color(&mut rt), "rgb(9, 8, 7)");

        // Dark viewport input invalidates the cache key even when the
        // document generation is unchanged.
        rt.dark_mode = true;
        force_style(&mut rt);
        assert_eq!(color(&mut rt), "rgb(11, 12, 13)");
        rt.dark_mode = false;
        force_style(&mut rt);
        assert_eq!(color(&mut rt), "rgb(9, 8, 7)");

        // A reduced-motion switch likewise invalidates the cached sheets and
        // activates the `prefers-reduced-motion: reduce` sheet.
        rt.reduced_motion = true;
        force_style(&mut rt);
        assert_eq!(color(&mut rt), "rgb(21, 22, 23)");
        rt.reduced_motion = false;
        force_style(&mut rt);
        assert_eq!(color(&mut rt), "rgb(9, 8, 7)");

        // CSP policies bypass the cache and the policy check.
        rt.csp = Some(ferrum_net::CspPolicy::parse("style-src 'none'"));
        force_style(&mut rt);
        assert_eq!(color(&mut rt), "rgb(0, 0, 0)");
        rt.csp = None;
        force_style(&mut rt);
        assert_eq!(color(&mut rt), "rgb(9, 8, 7)");
    }

    #[test]
    fn budgeted_style_reads_bound_mutation_loops_on_a_long_list() {
        let mut html = String::from(
            "<style>\
             .item { color: rgb(1, 2, 3); background-color: rgb(250, 250, 250); }\
             .list.hot .item { color: rgb(9, 8, 7); }\
             </style><div id='list' class='list'>",
        );
        for i in 0..1000 {
            html.push_str(&format!("<div class='item' id='i{i}'>x</div>"));
        }
        html.push_str("</div>");
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        rt.view.begin_tick();
        rt.view.layout_cost = Duration::from_millis(200);
        let flushed = STYLE_FLUSH_BUDGET as usize;
        let iterations = flushed + 4;
        let script = format!(
            r#"
            var list = document.getElementById('list');
            var first = document.getElementById('i0');
            var out = [];
            for (var i = 0; i < {iterations}; i++) {{
                list.classList.toggle('hot');
                out.push(getComputedStyle(first).color);
            }}
            out.join('|')
            "#
        );
        let res = rt.eval_script(&script).unwrap();
        let out = rt.val_to_string(&res);
        let parts: Vec<&str> = out.split('|').collect();
        assert_eq!(parts.len(), iterations);
        for i in 0..flushed {
            assert_eq!(parts[i], if i % 2 == 0 { "rgb(9, 8, 7)" } else { "rgb(1, 2, 3)" });
        }
        for value in &parts[flushed..] {
            assert_eq!(
                *value, parts[flushed - 1],
                "long-list mutation loop must stop flushing after the budget"
            );
        }
        assert_eq!(rt.view.pending_style_flushes, 0);
        assert_ne!(rt.view.style_generation, Some(rt.doc.visual_generation));
    }

    #[test]
    fn reflow_labels_distinguish_observer_and_js_reads_with_styled_count() {
        assert_eq!(style_stage_detail(false, 6308), "Forced style (6308 styled)");
        assert_eq!(style_stage_detail(true, 42), "Observer style (42 styled)");
        assert_eq!(layout_stage_detail(false, 6308, ""), "Forced layout (6308 styled)");
        assert_eq!(
            layout_stage_detail(false, 6308, "incremental"),
            "Forced layout (6308 styled, incremental)"
        );
        assert_eq!(
            layout_stage_detail(true, 42, "paint-only"),
            "Observer layout (42 styled, paint-only)"
        );
    }

    /// A pure paint-only style change must be deferred as an in-place patch;
    /// `plan_update`/`apply_update` must not run (tree pointer and epoch stay
    /// identical) and the layout generation is unchanged.
    #[test]
    fn paint_only_class_toggle_does_not_call_plan_update() {
        let mut html = String::from(
            "<style>\
             .card { width: 40px; height: 20px; color: rgb(10, 10, 10); background: rgb(250, 250, 250); }\
             .card.hot { color: rgb(200, 10, 10); background: rgb(255, 240, 240); }\
             </style><body>",
        );
        for i in 0..80 {
            html.push_str(&format!("<div class='card' id='c{i}'>x</div>"));
        }
        html.push_str("</body>");
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let tree_ptr = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        let epoch = rt.view.layout.as_ref().unwrap().epoch();
        let layout_gen = rt.view.layout_generation;
        let c0 = rt.doc.get_element_by_id("c0").unwrap();
        let c1 = rt.doc.get_element_by_id("c1").unwrap();
        rt.doc.set_attribute(c0, "class", "card hot");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            tree_ptr,
            "paint-only change must keep the retained tree"
        );
        assert_eq!(
            rt.view.layout.as_ref().unwrap().epoch(),
            epoch,
            "paint-only change must not run plan_update/apply_update"
        );
        assert_eq!(rt.view.layout_generation, layout_gen);
        assert!(rt.view.pending_paint_styles.contains_key(&c0));
        assert_eq!(
            rt.view.styles[&c0].color,
            ferrum_css::CssColor::rgb(200, 10, 10)
        );
        // A second paint-only patch accumulates without invalidating the tree.
        rt.doc.set_attribute(c1, "class", "card hot");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        assert_eq!(Rc::as_ptr(rt.view.layout.as_ref().unwrap()), tree_ptr);
        assert_eq!(rt.view.layout.as_ref().unwrap().epoch(), epoch);
        assert_eq!(rt.view.pending_paint_styles.len(), 2);
        assert_eq!(
            rt.view.styles[&c1].background_color,
            ferrum_css::CssColor::rgb(255, 240, 240)
        );
    }

    /// `@container` feedback must update the tree incrementally: resizing the
    /// container re-cascades descendants and relayouts only changed boxes,
    /// while a subsequent paint-only class change runs neither layout nor
    /// `plan_update`.
    #[test]
    fn container_query_geometry_and_paint_only_updates_stay_incremental() {
        let html = r#"<style>
            body { margin: 0; }
            #c { container-type: inline-size; width: 200px; height: 80px; background: rgb(240, 240, 240); }
            #child { width: 50px; height: 20px; background: rgb(10, 20, 30); }
            @container (min-width: 300px) { #child { width: 150px; height: 30px; } }
            #child.hot { color: rgb(200, 10, 10); }
            #tail { height: 10px; }
        </style><div id="c"><div id="child">x</div></div><div id="tail"></div>"#;
        let mut rt = JsRuntime::new(
            parse_html(html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let c = rt.doc.get_element_by_id("c").unwrap();
        let child = rt.doc.get_element_by_id("child").unwrap();
        assert_eq!(rt.node_bounds[&child].2, 50.0);
        assert_eq!(rt.node_bounds[&child].3, 20.0);
        let tree_ptr = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        let epoch0 = rt.view.layout.as_ref().unwrap().epoch();

        rt.doc.set_attribute(
            c,
            "style",
            "container-type:inline-size;width:400px;height:80px;background:rgb(240,240,240)",
        );
        rt.flush_for_observers();
        rt.acknowledge_animation();
        assert_eq!(rt.node_bounds[&child].2, 150.0);
        assert_eq!(rt.node_bounds[&child].3, 30.0);
        let tree = rt.view.layout.as_ref().unwrap();
        assert_eq!(
            Rc::as_ptr(tree),
            tree_ptr,
            "container feedback must reuse the retained tree"
        );
        assert!(
            tree.epoch() > epoch0,
            "geometry pass must advance the layout epoch"
        );
        // The incremental result must match a cold rebuild from the final styles.
        let styles = (*rt.view.styles).clone();
        let vp_w = rt.viewport_size.0.max(120.0);
        let vp_h = rt.viewport_size.1.max(120.0);
        let cold = build_layout_tree(LayoutContext {
            doc: &rt.doc,
            styles: &styles,
            fonts: &mut rt.fonts,
            images: &rt.images,
            viewport_w: vp_w,
            viewport_h: vp_h,
        });
        assert_eq!(cold.node_bounds.len(), rt.node_bounds.len());
        for (id, r) in &cold.node_bounds {
            let got = rt
                .node_bounds
                .get(id)
                .unwrap_or_else(|| panic!("incremental bounds missing {id:?}"));
            assert!(
                (got.0 - r.x).abs() <= 1e-3
                    && (got.1 - r.y).abs() <= 1e-3
                    && (got.2 - r.width).abs() <= 1e-3
                    && (got.3 - r.height).abs() <= 1e-3,
                "bounds[{id:?}] {got:?} vs cold {:?}",
                (r.x, r.y, r.width, r.height)
            );
        }

        let epoch1 = rt.view.layout.as_ref().unwrap().epoch();
        rt.doc.set_attribute(child, "class", "hot");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            tree_ptr,
            "paint-only change on a @container page must keep the tree"
        );
        assert_eq!(
            rt.view.layout.as_ref().unwrap().epoch(),
            epoch1,
            "paint-only change on a @container page must not run plan_update"
        );
        assert!(rt.view.pending_paint_styles.contains_key(&child));
        assert_eq!(
            rt.view.styles[&child].color,
            ferrum_css::CssColor::rgb(200, 10, 10)
        );
    }

    #[test]
    fn about_blank_and_srcdoc_resolve_own_compat_mode_in_js_and_mirror_css() {
        // An initial about:blank document has no DOCTYPE and is quirks mode in
        // both standards and quirks parents (mode is never inherited). The
        // cloned visual-mirror document must preserve that resolved mode so
        // CSS on the mirror agrees with document.compatMode.
        let mut standards = JsRuntime::new(
            parse_html("<!doctype html><body></body>"),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        standards.connect_initial_blank_iframes();
        let v = standards
            .eval_script(
                r#"
                const f = document.createElement('iframe');
                window.__f = f;
                document.body.appendChild(f);
                const cd = f.contentDocument;
                cd.body.style.textAlign = 'center';
                const t = cd.createElement('table');
                const tb = cd.createElement('tbody');
                const tr = cd.createElement('tr');
                const td = cd.createElement('td');
                td.id = 'c';
                tr.appendChild(td);
                tb.appendChild(tr);
                t.appendChild(tb);
                cd.body.appendChild(t);
                [cd.compatMode, getComputedStyle(td).textAlign].join('|')
                "#
            )
            .unwrap();
        assert_eq!(standards.val_to_string(&v), "BackCompat|start");
        let frame = standards
            .doc
            .descendant_ids(standards.doc.root())
            .into_iter()
            .find(|&id| {
                standards
                    .doc
                    .as_element(id)
                    .is_some_and(|e| e.tag_name == "iframe")
            })
            .unwrap();
        let mirror = standards.clone_in_heap_frame_doc(frame).unwrap();
        let ct = mirror.doc.doc_content_type(mirror.doc.root()).to_owned();
        assert_eq!(
            mirror.doc.compat_mode(mirror.doc.root(), &ct),
            ferrum_html::CompatMode::Quirks
        );

        // A quirks parent yields the same child mode and CSS result.
        let mut quirks = JsRuntime::new(
            parse_html("<body></body>"),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        quirks.connect_initial_blank_iframes();
        let v = quirks
            .eval_script(
                r#"
                const f = document.createElement('iframe');
                window.__f = f;
                document.body.appendChild(f);
                const cd = f.contentDocument;
                cd.body.style.textAlign = 'center';
                const t = cd.createElement('table');
                const tb = cd.createElement('tbody');
                const tr = cd.createElement('tr');
                const td = cd.createElement('td');
                td.id = 'c';
                tr.appendChild(td);
                tb.appendChild(tr);
                t.appendChild(tb);
                cd.body.appendChild(t);
                [cd.compatMode, getComputedStyle(td).textAlign].join('|')
                "#
            )
            .unwrap();
        assert_eq!(quirks.val_to_string(&v), "BackCompat|start");
        let frame = quirks
            .doc
            .descendant_ids(quirks.doc.root())
            .into_iter()
            .find(|&id| {
                quirks
                    .doc
                    .as_element(id)
                    .is_some_and(|e| e.tag_name == "iframe")
            })
            .unwrap();
        let mirror = quirks.clone_in_heap_frame_doc(frame).unwrap();
        let ct = mirror.doc.doc_content_type(mirror.doc.root()).to_owned();
        assert_eq!(
            mirror.doc.compat_mode(mirror.doc.root(), &ct),
            ferrum_html::CompatMode::Quirks
        );

        // srcdoc documents are fixed to no-quirks even without a DOCTYPE,
        // regardless of the parent's mode.
        let v = standards
            .eval_script(
                r#"
                const g = document.createElement('iframe');
                g.srcdoc = '<p id="p">x</p>';
                document.body.appendChild(g);
                window.__g = g;
                ''
                "#
            )
            .unwrap();
        assert_eq!(standards.val_to_string(&v), "");
        standards.tick_timers_and_raf();
        let v = standards.eval_script("window.__g.contentDocument.compatMode").unwrap();
        assert_eq!(standards.val_to_string(&v), "CSS1Compat");
        let v = quirks
            .eval_script(
                r#"
                const g = document.createElement('iframe');
                g.srcdoc = '<p id="p">x</p>';
                document.body.appendChild(g);
                window.__g = g;
                ''
                "#
            )
            .unwrap();
        assert_eq!(quirks.val_to_string(&v), "");
        quirks.tick_timers_and_raf();
        let v = quirks.eval_script("window.__g.contentDocument.compatMode").unwrap();
        assert_eq!(quirks.val_to_string(&v), "CSS1Compat");
    }

    #[test]
    fn style_sources_cache_reuses_and_invalidates_for_css_text_cssom_adopted_and_media() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<html><head><style id="s">#a { color: rgb(1, 2, 3); }</style></head><body><div id="a">x</div></body></html>"#,
            ),
            Url::parse("https://css.example/").unwrap(),
            HttpClient::new(),
        );
        let vp = MediaViewport {
            width: 400.,
            height: 300.,
            dark_mode: false,
            reduced_motion: false,
        };
        let first = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        let second = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(Rc::ptr_eq(&first, &second), "unchanged inputs must hit the cache");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].rules.len(), 1);

        // Style text edit bumps layout_generation.
        let style = rt.doc.get_element_by_id("s").unwrap();
        rt.doc.set_text_content(style, "#a { color: rgb(4, 5, 6); width: 7px; }");
        let third = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&first, &third));
        assert_eq!(third[0].rules.len(), 1);
        assert_eq!(third[0].rules[0].declarations.len(), 2);

        // innerHTML of the head replaces the stylesheet nodes.
        let head = rt.doc.head().unwrap();
        rt.doc.set_inner_html(head, r#"<style>#a { height: 3px; }</style>"#);
        let fourth = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&third, &fourth));
        assert_eq!(fourth.len(), 1);
        assert_eq!(fourth[0].rules.len(), 1);

        // CSSOM insertRule / deleteRule / replaceSync.
        rt.eval_script("document.styleSheets[0].insertRule('#a { margin: 1px; }', 0)")
            .unwrap();
        let fifth = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&fourth, &fifth));
        assert_eq!(fifth[0].rules.len(), 2);
        rt.eval_script("document.styleSheets[0].deleteRule(0)").unwrap();
        let sixth = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&fifth, &sixth));
        assert_eq!(sixth[0].rules.len(), 1);
        rt.eval_script("document.styleSheets[0].replaceSync('#a { padding: 2px; }')")
            .unwrap();
        let seventh = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&sixth, &seventh));
        assert_eq!(seventh[0].rules.len(), 1);

        // Constructable adopted stylesheet changes the collected list.
        rt.eval_script(
            "var adopted = new CSSStyleSheet(); adopted.replaceSync('#a { opacity: 0.5; }'); \
             document.adoptedStyleSheets = [adopted];",
        )
        .unwrap();
        let eighth = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&seventh, &eighth));
        assert_eq!(eighth.len(), 2);
        // Editing the same adopted sheet text invalidates too.
        rt.eval_script("document.adoptedStyleSheets[0].replaceSync('#a { opacity: 0.75; }')")
            .unwrap();
        let adopted_edited = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&eighth, &adopted_edited));
        assert_eq!(adopted_edited.len(), 2);

        // Viewport/dark/reduced-motion are part of the cache key.
        let dark = rt.view.sources.collect_at(
            &rt.doc,
            true,
            None,
            MediaViewport {
                dark_mode: true,
                ..vp
            },
        );
        assert!(!Rc::ptr_eq(&adopted_edited, &dark));
        let motion = rt.view.sources.collect_at(
            &rt.doc,
            true,
            None,
            MediaViewport {
                reduced_motion: true,
                ..vp
            },
        );
        assert!(!Rc::ptr_eq(&dark, &motion));
        let narrow = rt.view.sources.collect_at(
            &rt.doc,
            true,
            None,
            MediaViewport {
                width: 200.,
                ..vp
            },
        );
        assert!(!Rc::ptr_eq(&motion, &narrow));

        // CSP: same raw text (new instance) is a cache hit without string
        // cloning; a different policy invalidates and filters inline sheets.
        let csp_allow = ferrum_net::CspPolicy::parse("style-src 'unsafe-inline'");
        let allowed = rt.view.sources.collect_at(&rt.doc, true, Some(&csp_allow), vp);
        let same_csp = ferrum_net::CspPolicy::parse("style-src 'unsafe-inline'");
        let allowed_again = rt.view.sources.collect_at(&rt.doc, true, Some(&same_csp), vp);
        assert!(
            Rc::ptr_eq(&allowed, &allowed_again),
            "equal CSP raw text must hit the cache"
        );
        assert_eq!(allowed.len(), 2);
        let csp_block = ferrum_net::CspPolicy::parse("style-src 'none'");
        let blocked = rt.view.sources.collect_at(&rt.doc, true, Some(&csp_block), vp);
        assert!(!Rc::ptr_eq(&allowed, &blocked));
        assert_eq!(blocked.len(), 1, "inline <style> blocked; adopted sheet remains");

        // Shadow tree presence is part of the key and clears the inline cache.
        let host = rt.doc.get_element_by_id("a").unwrap();
        rt.doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .expect("shadow root");
        let with_shadow = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&adopted_edited, &with_shadow));

        // forget_nodes (arena GC) drops the cache; next collect rebuilds it.
        let before_forget = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        rt.view
            .sources
            .forget_nodes(&std::collections::HashSet::from([host]));
        let after_forget = rt.view.sources.collect_at(&rt.doc, true, None, vp);
        assert!(!Rc::ptr_eq(&before_forget, &after_forget));
    }

    #[test]
    fn style_sources_cache_tracks_links_imports_external_revision_and_documents() {
        let mut doc = parse_html(
            r#"<html><head>
                <style id="s">@import url("imp.css"); #a { color: rgb(1, 2, 3); }</style>
                <link id="l1" rel="stylesheet" href="a.css">
                <link id="l2" rel="stylesheet" href="b.css">
            </head><body><div id="a">x</div></body></html>"#,
        );
        let style = doc.get_element_by_id("s").unwrap();
        let l1 = doc.get_element_by_id("l1").unwrap();
        let l2 = doc.get_element_by_id("l2").unwrap();
        let mut sheet_a = parse_stylesheet("#a { width: 1px; }");
        sheet_a.owner = Some((l1, "a.css".into()));
        let mut sheet_b = parse_stylesheet("#a { height: 2px; }");
        sheet_b.owner = Some((l2, "b.css".into()));
        let mut sheet_import = parse_stylesheet("#a { margin: 3px; }");
        sheet_import.owner = Some((style, "imp.css".into()));
        let a = Rc::new(sheet_a);
        let b = Rc::new(sheet_b);
        let import = Rc::new(sheet_import);
        let mut sources = StyleSources::default();
        let vp = MediaViewport::default();
        sources.set_external(&[(1, Rc::clone(&a)), (2, Rc::clone(&b)), (3, Rc::clone(&import))]);
        let first = sources.collect_at(&doc, true, None, vp);
        // @import + style + link l1 + link l2.
        assert_eq!(first.len(), 4);
        assert!(Rc::ptr_eq(&first, &sources.collect_at(&doc, true, None, vp)));

        // Reordering external stylesheets changes the revision and misses.
        let ext: Vec<_> = sources.external().to_vec();
        let mut swapped = ext.clone();
        swapped.swap(0, 1);
        sources.set_external(&swapped);
        let reordered = sources.collect_at(&doc, true, None, vp);
        assert!(!Rc::ptr_eq(&first, &reordered));
        // Same revision content hits again.
        assert!(Rc::ptr_eq(&reordered, &sources.collect_at(&doc, true, None, vp)));
        // ABA guard: replacing with a fresh pointer at the same slot/order
        // misses even if it was re-set to the old slice afterwards.
        let fresh = Rc::new(parse_stylesheet("#a { background: red; }"));
        sources.set_external(&[(1, fresh), (2, Rc::clone(&b)), (3, Rc::clone(&import))]);
        let replaced = sources.collect_at(&doc, true, None, vp);
        assert!(!Rc::ptr_eq(&reordered, &replaced));
        sources.set_external(&ext);
        let restored = sources.collect_at(&doc, true, None, vp);
        assert!(!Rc::ptr_eq(&replaced, &restored));

        // Link disabled/media/href/order/add attributes bump layout_generation
        // and recompute the list.
        doc.set_attribute(l1, "disabled", "");
        let disabled = sources.collect_at(&doc, true, None, vp);
        assert_eq!(disabled.len(), 3);
        doc.remove_attribute(l1, "disabled");
        doc.set_attribute(l2, "media", "(prefers-color-scheme: dark)");
        let light = sources.collect_at(&doc, true, None, vp);
        assert_eq!(light.len(), 3);
        let dark_vp = MediaViewport {
            dark_mode: true,
            ..vp
        };
        let dark = sources.collect_at(&doc, true, None, dark_vp);
        assert_eq!(dark.len(), 4);
        assert!(!Rc::ptr_eq(&light, &dark));
        doc.set_attribute(l2, "media", "");
        doc.set_attribute(l2, "href", "missing.css");
        let missing = sources.collect_at(&doc, true, None, vp);
        assert_eq!(missing.len(), 3);
        doc.set_attribute(l2, "href", "b.css");

        // @import media gate depends on the viewport too.
        doc.set_text_content(
            style,
            r#"@import url("imp.css") (prefers-color-scheme: dark); #a { color: rgb(1, 2, 3); }"#,
        );
        let import_light = sources.collect_at(&doc, true, None, vp);
        let import_dark = sources.collect_at(&doc, true, None, dark_vp);
        assert_eq!(import_dark.len(), import_light.len() + 1);

        // Link insertion + external push.
        let head = doc.head().unwrap();
        let l3 = doc.create_element(
            "link",
            ferrum_html::Namespace::Html,
            vec![
                ("rel".to_string(), "stylesheet".to_string()),
                ("href".to_string(), "c.css".to_string()),
            ],
        );
        doc.append_child(head, l3);
        let mut sheet_c = parse_stylesheet("#a { padding: 4px; }");
        sheet_c.owner = Some((l3, "c.css".into()));
        sources.push_external(4, Rc::new(sheet_c));
        let added = sources.collect_at(&doc, true, None, dark_vp);
        assert_eq!(added.len(), import_dark.len() + 1);

        // Adopted stylesheet list/text changes invalidate.
        let adopted = doc.create_element("style", ferrum_html::Namespace::Html, vec![]);
        doc.set_text_content(adopted, "#a { opacity: 0.25; }");
        doc.set_adopted_stylesheets(doc.root(), vec![adopted]);
        let with_adopted = sources.collect_at(&doc, true, None, dark_vp);
        assert_eq!(with_adopted.len(), added.len() + 1);
        assert!(!Rc::ptr_eq(&added, &with_adopted));

        // A different Document has a fresh arena epoch and must miss even with
        // identical style text (navigation / new runtime document).
        let doc2 = parse_html(
            r#"<html><head><style>#a { padding: 4px; }</style></head><body></body></html>"#,
        );
        let other_doc = sources.collect_at(&doc2, true, None, vp);
        assert!(!Rc::ptr_eq(&with_adopted, &other_doc));
    }

    #[test]
    fn stale_pending_paint_patches_are_dropped_before_pruning() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>.hot { color: rgb(200, 10, 10); }</style><body><div id="c">x</div></body>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let c = rt.doc.get_element_by_id("c").unwrap();
        rt.doc.set_attribute(c, "class", "hot");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        assert!(rt.view.pending_paint_styles.contains_key(&c));
        let provenance = rt
            .view
            .pending_paint_provenance
            .expect("pending provenance recorded");
        assert_eq!(provenance.doc_epoch, rt.doc.epoch.get());
        assert_eq!(provenance.layout_generation, rt.doc.layout_generation);
        assert_eq!(provenance.root, ferrum_layout::layout_root_dom(&rt.doc));

        // A structurally newer document invalidates the deferred patch: the
        // host flush must refuse it instead of pruning onto a stale tree.
        rt.doc.set_attribute(c, "data-x", "1");
        let mut layout = rt.view.layout.clone();
        assert!(
            !rt.flush_pending_paint_styles(&mut layout),
            "stale pending patches must be rejected"
        );
        assert!(rt.view.pending_paint_styles.is_empty());
        assert!(rt.view.layout.is_none(), "stale tree detached from the view");
        assert!(!rt.view.is_valid());
        // A fresh reflow rebuilds from the live cascade and applies the colour.
        rt.flush_for_observers();
        rt.acknowledge_animation();
        fn find_layout_node(
            node: &LayoutNode,
            id: NodeId,
        ) -> Option<&LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children().iter().find_map(|child| find_layout_node(child, id))
        }
        let tree = rt.view.layout.as_ref().expect("rebuilt tree");
        assert_eq!(
            find_layout_node(tree.root(), c).unwrap().style.color,
            ferrum_css::CssColor::rgb(200, 10, 10)
        );

        // Same document/generation but a different tree identity must also be
        // refused (tree epoch/pointer provenance).
        rt.doc.set_attribute(c, "class", "");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.doc.set_attribute(c, "class", "hot");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        assert!(rt.view.pending_paint_styles.contains_key(&c));
        let foreign = Rc::new((**rt.view.layout.as_ref().unwrap()).clone());
        let mut foreign_host = Some(foreign);
        assert!(
            !rt.flush_pending_paint_styles(&mut foreign_host),
            "pending patches prepared for another tree must be rejected"
        );
        assert!(rt.view.pending_paint_styles.is_empty());
        assert!(rt.view.layout.is_none());
    }

    #[test]
    fn custom_validity_invalidates_control_and_ancestor_form_styles() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<style>
                    #f:valid { color: rgb(1, 2, 3); }
                    #f:invalid { color: rgb(4, 5, 6); }
                    #i:valid { outline-color: rgb(7, 8, 9); }
                    #i:invalid { outline-color: rgb(10, 11, 12); }
                </style><div id="wrap"><form id="f"><input id="i"></form></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        let colors = |rt: &mut JsRuntime| {
            let v = rt
                .eval_script(
                    "[getComputedStyle(document.getElementById('i')).outlineColor, \
                      getComputedStyle(document.getElementById('f')).color].join('|')",
                )
                .unwrap();
            rt.val_to_string(&v)
        };
        assert_eq!(colors(&mut rt), "rgb(7, 8, 9)|rgb(1, 2, 3)");

        let dirty = rt.doc.dirty_generation;
        let visual = rt.doc.visual_generation;
        let style_generation = rt.view.style_generation;
        rt.eval_script("document.getElementById('i').setCustomValidity('bad')")
            .unwrap();
        assert_ne!(rt.doc.dirty_generation, dirty);
        assert_ne!(rt.doc.visual_generation, visual);
        assert_ne!(rt.view.style_generation, style_generation);
        assert_eq!(colors(&mut rt), "rgb(10, 11, 12)|rgb(4, 5, 6)");

        rt.eval_script("document.getElementById('i').setCustomValidity('')")
            .unwrap();
        assert_eq!(colors(&mut rt), "rgb(7, 8, 9)|rgb(1, 2, 3)");
    }

}
