//! CSSOM View. Bounds and scroll positions are kept in CSS pixels. Layout
//! publishes a new snapshot after reflow, scripts may scroll it synchronously.
mod refresh;
use crate::value::{JsVal, ObjId};
use crate::vm::JsRuntime;
use crate::web_apis::{unwrap_dom_node, wrap_dom_node};
use ferrum_css::{ComputedStyle, Position};
use ferrum_html::NodeId;
pub use refresh::StyleSources;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default)]
pub struct BoxMetrics {
    pub content_width: f32,
    pub content_height: f32,
    pub client_width: f32,
    pub client_height: f32,
    pub scroll_width: f32,
    pub scroll_left_min: f32,
    pub scroll_height: f32,
    pub scroll_top_min: f32,
    pub left: f32,
    pub top: f32,
    pub margin: ferrum_layout::EdgeSizes,
}

/// Provenance of deferred paint-only tree patches: the document arena, layout
/// generation and root/epoch of the exact layout tree they were computed for.
/// Applying them to any other snapshot could patch stale nodes or skip boxes
/// whose DOM ancestor chain changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingPaintProvenance {
    pub doc_epoch: u64,
    pub layout_generation: u64,
    pub root: NodeId,
    pub tree_epoch: u64,
    pub tree_ptr: usize,
}

#[derive(Default)]
pub struct View {
    pub sources: StyleSources,
    pub cascade: ferrum_css::style::StyleCache,
    pub text_layout: ferrum_layout::layout::TextLayoutCache,
    generation: Option<u64>,
    visual_generation: Option<u64>,
    style_generation: Option<u64>,
    layout_generation: Option<u64>,
    pub(crate) capture_epoch: u64,
    prepared: bool,
    layout_cost: std::time::Duration,
    /// A style-only flush changed a layout-affecting property after the last
    /// published layout snapshot. Forced layout reads must still be allowed
    /// through the per-turn measurement budget until the next capture.
    pending_style_layout: bool,
    /// Nodes whose layout-affecting style changed in a style-only flush since
    /// the last published layout, plus their flat ancestors. Used so an
    /// unrelated geometry read does not consume the per-turn measurement quota
    /// reserved for style-layout changes.
    pending_style_layout_nodes: HashSet<NodeId>,
    pending_style_layout_ancestors: HashSet<NodeId>,
    /// Set when too many nodes changed for exact tracking; treated as related.
    pending_style_layout_all: bool,
    pending_measurements: u8,
    /// Separate per-turn allowance for forced style-only recomputes after the
    /// style/layout time budget is exhausted. Bounds mutation -> read loops
    /// on long lists and shadow trees instead of recomputing on every read.
    pending_style_flushes: u8,
    /// Extra geometry measurements reserved for nodes whose style-only flush
    /// changed a layout-affecting property, so unrelated reads cannot consume
    /// the general measurement quota.
    pending_style_measurements: u8,
    positioned_measurements: u8,
    overflow_measurements: u8,
    pub(crate) observers: crate::observers::Observations,
    pub layout: Option<Rc<ferrum_layout::LayoutTree>>,
    projected: std::cell::RefCell<Option<Projection>>,
    child_projected: std::cell::RefCell<HashMap<u16, Projection>>,
    pub styles: Rc<HashMap<NodeId, ComputedStyle>>,
    /// Weak handle to the style map the retained `layout` tree was built
    /// with. Script-only style flushes refresh `styles` without a relayout,
    /// so incremental updates must diff against THIS map to see those
    /// changes. Kept weak on purpose: an extra strong reference would break
    /// the paint-only fast paths that count `Rc` holders of `styles`.
    pub layout_styles: std::rc::Weak<HashMap<NodeId, ComputedStyle>>,
    /// The host tab's image-layout revision, synced each tick so forced
    /// (script) relayouts and paint relayouts compare equal fingerprints.
    pub images_layout_revision: u64,
    pub(crate) fallback_styles: HashMap<NodeId, ComputedStyle>,
    pub(crate) fallback_key: Option<(u64, Option<NodeId>)>,
    pub svg_sprites: Rc<ferrum_image::svg::SvgSprites>,
    pub boxes: HashMap<NodeId, BoxMetrics>,
    /// Relative propagated scroll extents of the last capture, keyed by DOM
    /// node (relative to the box's border origin so translation is invariant).
    scroll_extents: HashMap<NodeId, ferrum_layout::ScrollExtent>,
    /// Layout epoch of the tree the previous capture was built from.
    captured_epoch: Option<u64>,
    pub offsets_x: HashMap<NodeId, f32>,
    pub offsets: HashMap<NodeId, f32>,
    pub pending_elements: HashSet<NodeId>,
    pub content_size: (f32, f32),
    pending_target: Option<(NodeId, Alignment)>,
    /// Set when the script-side snapshot (`layout`/`styles`) was updated with
    /// animated paint layers (copy-on-write fork). The host adopts the fork
    /// instead of rebuilding layout.
    forked: bool,
    /// Paint-only style patches computed while the layout tree was shared with
    /// the host tab. Applied to the tree when the host adopts the snapshot,
    /// avoiding a deep tree clone on every paint-only geometry read.
    pending_paint_styles: HashMap<NodeId, ComputedStyle>,
    /// Provenance of `pending_paint_styles` (doc epoch/layout generation/root
    /// and the exact tree epoch). Checked before any pruned patch walk.
    pending_paint_provenance: Option<PendingPaintProvenance>,
    /// True when `prepared` carries a paint-only snapshot whose tree styles
    /// still need the pending patches applied by the host.
    paint_only_prepared: bool,
}
impl View {
    /// Drops derived per-node caches for DOM slots reclaimed by the arena GC.
    pub(crate) fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.boxes.retain(|node, _| !freed.contains(node));
        self.offsets_x.retain(|node, _| !freed.contains(node));
        self.offsets.retain(|node, _| !freed.contains(node));
        self.pending_elements.retain(|node| !freed.contains(node));
        self.fallback_styles.retain(|node, _| !freed.contains(node));
        self.pending_paint_styles.retain(|node, _| !freed.contains(node));
        self.scroll_extents.retain(|node, _| !freed.contains(node));
        if self
            .pending_target
            .is_some_and(|(node, _)| freed.contains(&node))
        {
            self.pending_target = None;
        }
        if self
            .fallback_key
            .as_ref()
            .is_some_and(|(_, node)| node.is_some_and(|node| freed.contains(&node)))
        {
            self.fallback_key = None;
        }
        if let Some(styles) = Rc::get_mut(&mut self.styles) {
            styles.retain(|node, _| !freed.contains(node));
        }
        if freed.len() <= 4096 {
            let ids: Vec<NodeId> = freed.iter().copied().collect();
            self.text_layout.remove_entries(&ids);
        }
        self.sources.forget_nodes(freed);
        self.projected.borrow_mut().take();
        self.child_projected.borrow_mut().clear();
    }

    /// Returns `true` once after the script runtime forked the layout snapshot
    /// to apply animated layers synchronously.
    pub fn take_forked(&mut self) -> bool {
        std::mem::take(&mut self.forked)
    }

    pub fn is_valid(&self) -> bool {
        self.generation.is_some()
    }

    pub fn sync_paint_styles(
        &mut self,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        generation: u64,
        visual_generation: u64,
        layout_generation: u64,
    ) {
        self.styles = styles;
        self.fallback_styles.clear();
        self.fallback_key = None;
        self.generation = Some(generation);
        self.visual_generation = Some(visual_generation);
        self.style_generation = Some(visual_generation);
        self.layout_generation = Some(layout_generation);
        self.pending_style_layout = false;
        self.pending_style_layout_nodes.clear();
        self.pending_style_layout_ancestors.clear();
        self.pending_style_layout_all = false;
    }

    /// Invalidate the style snapshot when hover/active/focus interaction state
    /// changed without a DOM mutation. Layout generations are dropped too so
    /// geometry reads cannot reuse a layout built with the old interaction.
    pub fn invalidate_interaction_styles(&mut self) {
        self.style_generation = None;
        self.visual_generation = None;
        self.fallback_styles.clear();
        self.fallback_key = None;
        self.prepared = false;
        self.paint_only_prepared = false;
    }

    /// Mark the script-side style/layout snapshot as synchronized after
    /// `apply_hover_styles` patched the retained tree in place.
    pub fn mark_interaction_styles_synced(
        &mut self,
        visual_generation: u64,
        layout_generation: u64,
    ) {
        self.style_generation = Some(visual_generation);
        self.visual_generation = Some(visual_generation);
        self.layout_generation = Some(layout_generation);
    }

    pub(crate) fn scroll_axes(&self) -> ferrum_layout::ScrollAxes<'_> {
        ferrum_layout::ScrollAxes { x: &self.offsets_x, y: &self.offsets }
    }

    pub fn scroll_limits(&self, id: NodeId) -> (f32, f32) {
        let (Some(s), Some(m)) = (self.styles.get(&id), self.boxes.get(&id)) else {
            return (0., 0.);
        };
        m.limits(s)
    }
}
impl BoxMetrics {
    fn limits(&self, s: &ComputedStyle) -> (f32, f32) {
        (
            if !scrollable(s.overflow_x) {
                0.
            } else if self.scroll_left_min < 0. {
                self.scroll_left_min
            } else {
                (self.scroll_width - self.client_width).max(0.)
            },
            if !scrollable(s.overflow_y) {
                0.
            } else if self.scroll_top_min < 0. {
                self.scroll_top_min
            } else {
                (self.scroll_height - self.client_height).max(0.)
            },
        )
    }
}
#[derive(Clone, Copy)]
struct Alignment {
    block: Block,
    inline: Block,
    nearest_container: bool,
}
#[derive(Clone, Copy)]
enum Block {
    Start,
    End,
    Center,
    Nearest,
}
impl Block {
    fn reversed(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::End => Self::Start,
            other => other,
        }
    }
    fn delta(self, start: f32, end: f32, extent: f32) -> f32 {
        match self {
            Self::Start => start,
            Self::End => end - extent,
            Self::Center => (start + end - extent) * 0.5,
            Self::Nearest => {
                if (start >= 0. && end <= extent) || (start < 0. && end > extent) {
                    0.
                } else if start.abs() < (end - extent).abs() {
                    start
                } else {
                    end - extent
                }
            }
        }
    }
}
fn num(v: &JsVal) -> f32 {
    let n = v.to_number() as f32;
    if n.is_finite() { n } else { 0. }
}
fn fixed(rt: &JsRuntime, id: NodeId) -> bool {
    rt.view
        .styles
        .get(&id)
        .is_some_and(|s| s.position == Position::Fixed)
}
struct Projection {
    tree: std::rc::Weak<ferrum_layout::LayoutTree>,
    scroll: (f32, f32),
    offsets: HashMap<NodeId, f32>,
    offsets_x: HashMap<NodeId, f32>,
    boxes: HashMap<NodeId, ferrum_layout::ClientBox>,
}
fn node_realm(rt: &JsRuntime, id: NodeId) -> u16 {
    let owner = rt
        .doc
        .nodes
        .get(id.0)
        .map_or(rt.doc.root(), |n| n.owner_doc);
    if owner == rt.doc.root() {
        0
    } else {
        rt.realms.active_realm_for_doc(owner).unwrap_or(0)
    }
}
fn document_element_of(doc: &ferrum_html::Document, id: NodeId) -> Option<NodeId> {
    let owner = doc.nodes.get(id.0)?.owner_doc;
    doc.child_ids(owner).find(|&c| doc.as_element(c).is_some())
}
fn is_document_element(doc: &ferrum_html::Document, id: NodeId) -> bool {
    let Some(owner) = doc.nodes.get(id.0).map(|n| n.owner_doc) else {
        return false;
    };
    doc.nodes[id.0].parent == Some(owner) && document_element_of(doc, id) == Some(id)
}
fn is_document_body(doc: &ferrum_html::Document, id: NodeId) -> bool {
    doc.as_element(id).is_some_and(|e| e.tag_name == "body")
        && doc.nodes[id.0]
            .parent
            .is_some_and(|p| is_document_element(doc, p))
}
fn child_mirror_scroll_maps(
    rt: &JsRuntime,
    live_to_mirror: &HashMap<NodeId, NodeId>,
) -> (HashMap<NodeId, f32>, HashMap<NodeId, f32>) {
    let mut mirror_off_x = HashMap::new();
    let mut mirror_off_y = HashMap::new();
    for (&live, &v) in &rt.view.offsets_x {
        if let Some(&mirror) = live_to_mirror.get(&live) {
            mirror_off_x.insert(mirror, v);
        }
    }
    for (&live, &v) in &rt.view.offsets {
        if let Some(&mirror) = live_to_mirror.get(&live) {
            mirror_off_y.insert(mirror, v);
        }
    }
    (mirror_off_x, mirror_off_y)
}

pub(crate) fn rect(rt: &JsRuntime, id: NodeId) -> Option<(f32, f32, f32, f32)> {
    let &(mut x, mut y, w, h) = rt.node_bounds.get(&id)?;
    let realm = node_realm(rt, id);
    let scroll = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
    // An absolute descendant can skip a DOM ancestor's scrollport when
    // its containing block is outside that ancestor. Use actual placements
    // for this case and retain the direct path for ordinary flow boxes.
    let has_x = !rt.view.offsets_x.is_empty();
    let projected = |s: &ComputedStyle| {
        s.position == Position::Sticky
            || s.transforms.active()
            || (has_x && s.position == Position::Absolute)
    };
    if rt.view.styles.get(&id).is_some_and(projected) {
        return projected_rect(rt, id, realm);
    }
    let next_parent = |node: NodeId| {
        rt.doc
            .assigned_slot(node)
            .or(rt.doc.nodes[node.0].parent)
            .or_else(|| rt.doc.shadow(node).map(|r| r.host))
    };
    if fixed(rt, id) {
        let mut cur = next_parent(id);
        while let Some(n) = cur {
            if rt.view.styles.get(&n).is_some_and(|s| s.transforms.active()) {
                return projected_rect(rt, id, realm);
            }
            cur = next_parent(n);
        }
        return Some((x, y, w, h));
    }
    let mut cur = next_parent(id);
    while let Some(n) = cur {
        if rt.view.styles.get(&n).is_some_and(projected) {
            return projected_rect(rt, id, realm);
        }
        if has_x {
            x -= rt.view.offsets_x.get(&n).copied().unwrap_or_default();
        }
        y -= rt.view.offsets.get(&n).copied().unwrap_or_default();
        if fixed(rt, n) {
            let mut anc = next_parent(n);
            while let Some(a) = anc {
                if rt.view.styles.get(&a).is_some_and(|s| s.transforms.active()) {
                    return projected_rect(rt, id, realm);
                }
                anc = next_parent(a);
            }
            return Some((x, y, w, h));
        }
        cur = next_parent(n);
    }
    x -= scroll.0;
    y -= scroll.1;
    Some((x, y, w, h))
}

fn projected_rect(rt: &JsRuntime, id: NodeId, realm: u16) -> Option<(f32, f32, f32, f32)> {
    let scroll = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
    if realm == 0 {
        let tree = rt.view.layout.as_ref()?;
        // Fast O(1) path via `placement_cache`: avoids walking all nodes and
        // allocating a full `HashMap<NodeId, ClientBox>` on every scroll frame.
        if let Some(b) = tree.node_border_box_in_viewport(
            id,
            scroll.0,
            scroll.1,
            Some(&rt.view.scroll_axes()),
        ) {
            return Some((b.x, b.y, b.width, b.height));
        }
        let mut cache = rt.view.projected.borrow_mut();
        if cache.as_ref().is_none_or(|v| {
            v.scroll != scroll
                || v.offsets != rt.view.offsets
                || v.offsets_x != rt.view.offsets_x
                || !std::rc::Weak::ptr_eq(&v.tree, &Rc::downgrade(tree))
        }) {
            *cache = Some(Projection {
                tree: Rc::downgrade(tree),
                scroll,
                offsets: rt.view.offsets.clone(),
                offsets_x: rt.view.offsets_x.clone(),
                boxes: tree.client_boxes(scroll, &rt.view.scroll_axes()),
            });
        }
        let b = cache.as_ref()?.boxes.get(&id)?.bounds;
        return Some((b.x, b.y, b.width, b.height));
    }
    let (tree, live_to_mirror) = rt.realms.layout_tree_for(realm)?;
    let &mirror_id = live_to_mirror.get(&id)?;
    let (mirror_off_x, mirror_off_y) = child_mirror_scroll_maps(rt, live_to_mirror);
    let mut cache = rt.view.child_projected.borrow_mut();
    let stale = cache.get(&realm).is_none_or(|v| {
        v.scroll != scroll
            || v.offsets != mirror_off_y
            || v.offsets_x != mirror_off_x
            || !std::rc::Weak::ptr_eq(&v.tree, &Rc::downgrade(tree))
    });
    if stale {
        let axes = ferrum_layout::ScrollAxes {
            x: &mirror_off_x,
            y: &mirror_off_y,
        };
        let boxes = tree.client_boxes(scroll, &axes);
        cache.insert(
            realm,
            Projection {
                tree: Rc::downgrade(tree),
                scroll,
                offsets: mirror_off_y,
                offsets_x: mirror_off_x,
                boxes,
            },
        );
    }
    let b = cache.get(&realm)?.boxes.get(&mirror_id)?.bounds;
    Some((b.x, b.y, b.width, b.height))
}
fn offset_parent(rt: &JsRuntime, id: NodeId) -> Option<NodeId> {
    if fixed(rt, id) || !rt.node_bounds.contains_key(&id) || is_document_body(&rt.doc, id) {
        return None;
    }
    rt.doc.ancestors(id).into_iter().find(|p| {
        rt.view
            .styles
            .get(p)
            .is_some_and(|s| s.position != Position::Static)
            || rt
                .doc
                .as_element(*p)
                .is_some_and(|e| matches!(e.tag_name.as_str(), "body" | "table" | "td" | "th"))
    })
}
fn metrics(rt: &JsRuntime, id: NodeId) -> BoxMetrics {
    if is_document_element(&rt.doc, id) {
        let realm = node_realm(rt, id);
        let vp = rt.realms.viewport_size_resolved(realm, rt.viewport_size);
        let content = if realm == 0 {
            rt.view.content_size
        } else {
            rt.realms.content_size_for(realm)
        };
        return BoxMetrics {
            client_width: vp.0,
            client_height: vp.1,
            scroll_width: content.0.max(vp.0),
            scroll_height: content.1.max(vp.1),
            ..BoxMetrics::default()
        };
    }
    if let Some(m) = rt.view.boxes.get(&id) {
        return *m;
    }
    let (_, _, w, h) = rt.node_bounds.get(&id).copied().unwrap_or_default();
    BoxMetrics {
        client_width: w,
        client_height: h,
        scroll_width: w,
        scroll_height: h,
        ..BoxMetrics::default()
    }
}
pub(crate) fn get(rt: &mut JsRuntime, id: NodeId, k: &str) -> Option<JsVal> {
    if !matches!(
        k,
        "offsetParent"
            | "offsetWidth"
            | "offsetHeight"
            | "scrollTop"
            | "scrollLeft"
            | "scrollHeight"
            | "scrollWidth"
            | "clientHeight"
            | "clientWidth"
            | "clientLeft"
            | "clientTop"
            | "offsetLeft"
            | "offsetTop"
    ) {
        return None;
    }
    if rt.doc.as_element(id).is_none() {
        return None;
    }
    if matches!(k, "scrollTop" | "scrollLeft") {
        // When layout is already up to date on the main document, `scrollTop`/`scrollLeft`
        // can return immediately without re-scanning animations or building box metrics.
        if rt.pending_layout() || !crate::web_apis::is_connected_to_main_doc(&rt.doc, id) {
            rt.flush_element_layout(id);
        }
        let (x, y) = position(rt, Some(id));
        return Some(JsVal::Number(if k == "scrollLeft" { x } else { y } as f64));
    }
    rt.flush_box_metric(id, k);
    let m = metrics(rt, id);
    let b = rt.node_bounds.get(&id).copied().unwrap_or_default();
    let val = match k {
        "offsetParent" => {
            return Some(
                offset_parent(rt, id)
                    .map(|p| wrap_dom_node(rt, p))
                    .unwrap_or(JsVal::Null),
            );
        }
        "offsetLeft" | "offsetTop" => {
            let (px, py) = offset_parent(rt, id)
                .and_then(|p| {
                    let m = metrics(rt, p);
                    rt.node_bounds.get(&p).map(|r| (r.0 + m.left, r.1 + m.top))
                })
                .unwrap_or_default();
            if k == "offsetLeft" {
                b.0 - px
            } else {
                b.1 - py
            }
        }
        "offsetWidth" => b.2,
        "offsetHeight" => b.3,
        "scrollWidth" => m.scroll_width,
        "scrollHeight" => m.scroll_height,
        "clientWidth" => m.client_width,
        "clientHeight" => m.client_height,
        "clientLeft" => m.left,
        "clientTop" => m.top,
        "scrollTop" | "scrollLeft" => {
            let (x, y) = position(rt, Some(id));
            return Some(JsVal::Number(if k == "scrollLeft" { x } else { y } as f64));
        }
        _ => return None,
    };
    Some(JsVal::Number(val.round() as f64))
}
fn position(rt: &JsRuntime, id: Option<NodeId>) -> (f32, f32) {
    if let Some(id) = id {
        if is_document_element(&rt.doc, id) {
            return rt.realms.scroll_pos_for(node_realm(rt, id), rt.scroll_pos);
        }
        (
            rt.view.offsets_x.get(&id).copied().unwrap_or_default(),
            rt.view.offsets.get(&id).copied().unwrap_or_default(),
        )
    } else {
        rt.scroll_pos
    }
}
pub(super) fn scrollable(overflow: ferrum_css::style::Overflow) -> bool {
    use ferrum_css::style::Overflow;
    matches!(overflow, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
}

fn update_offset(map: &mut HashMap<NodeId, f32>, id: NodeId, value: f32) -> bool {
    if (map.get(&id).copied().unwrap_or_default() - value).abs() <= 0.01 {
        return false;
    }
    if value != 0. {
        map.insert(id, value);
    } else {
        map.remove(&id);
    }
    true
}
fn scroll_to(rt: &mut JsRuntime, id: Option<NodeId>, x: f32, y: f32) {
    rt.view_changed();
    if let Some(id) = id
        && !is_document_element(&rt.doc, id)
    {
        // Inline scripts can scroll before the first paint or immediately
        // after a resize. Clamp against the same snapshot as scrollHeight.
        rt.flush_element_layout(id);
        let (limit_x, limit_y) = rt.view.scroll_limits(id);
        let mut tx = x.clamp(limit_x.min(0.), limit_x.max(0.));
        let mut ty = y.clamp(limit_y.min(0.), limit_y.max(0.));
        let snap_enabled = rt
            .view
            .styles
            .get(&id)
            .is_some_and(|st| st.scroll_snap_type.axis != ferrum_css::ScrollSnapAxis::None);
        if snap_enabled
            && let Some(layout) = rt.view.layout.clone()
        {
            let cur_x = rt.view.offsets_x.get(&id).copied().unwrap_or(0.);
            let cur_y = rt.view.offsets.get(&id).copied().unwrap_or(0.);
            tx = layout
                .snap_scroll_offset(Some(id), 0, tx, cur_x, (tx - cur_x).signum(), false)
                .clamp(limit_x.min(0.), limit_x.max(0.));
            ty = layout
                .snap_scroll_offset(Some(id), 1, ty, cur_y, (ty - cur_y).signum(), false)
                .clamp(limit_y.min(0.), limit_y.max(0.));
        }
        let moved_x = update_offset(&mut rt.view.offsets_x, id, tx);
        let moved_y = update_offset(&mut rt.view.offsets, id, ty);
        if moved_x || moved_y {
            rt.view.pending_elements.insert(id);
            rt.notify_scroll_changed();
        }
    } else {
        let target_realm = id.map_or(rt.realms.current, |nid| node_realm(rt, nid));
        if target_realm != 0 {
            rt.flush_child_realm_layout(target_realm);
        }
        let vp = rt.realms.viewport_size_resolved(target_realm, rt.viewport_size);
        let content = if target_realm == 0 {
            rt.view.content_size
        } else {
            rt.realms.content_size_for(target_realm)
        };
        let mut x = x.max(0.);
        let mut y = y.max(0.);
        if content.1 > 0. {
            x = x.min((content.0 - vp.0).max(0.));
            y = y.min((content.1 - vp.1).max(0.));
        }
        if target_realm == 0
            && let Some(layout) = rt.view.layout.clone()
            && layout.root().style.scroll_snap_type.axis != ferrum_css::ScrollSnapAxis::None
        {
            let cur = position(rt, None);
            let snap_x = layout.snap_scroll_offset(None, 0, x, cur.0, (x - cur.0).signum(), false);
            let snap_y = layout.snap_scroll_offset(None, 1, y, cur.1, (y - cur.1).signum(), false);
            x = snap_x.max(0.);
            y = snap_y.max(0.);
            if content.1 > 0. {
                x = x.min((content.0 - vp.0).max(0.));
                y = y.min((content.1 - vp.1).max(0.));
            }
        }
        let previous = rt.realms.scroll_pos_for(target_realm, rt.scroll_pos);
        rt.realms
            .set_scroll_pos_for(target_realm, (x, y), &mut rt.scroll_pos);
        rt.realms
            .set_pending_scroll_for(target_realm, Some((x, y)), &mut rt.pending_scroll);
        if previous != (x, y) {
            rt.notify_scroll_changed();
        }
    }
}
pub(crate) fn set(rt: &mut JsRuntime, id: NodeId, key: &str, v: &JsVal) -> bool {
    if !matches!(key, "scrollTop" | "scrollLeft") {
        return false;
    }
    if rt.pending_layout() || !crate::web_apis::is_connected_to_main_doc(&rt.doc, id) {
        rt.flush_element_layout(id);
    }
    let (x, y) = position(rt, Some(id));
    let (x, y) = if key == "scrollTop" {
        (x, num(v))
    } else {
        (num(v), y)
    };
    scroll_to(rt, Some(id), x, y);
    true
}
fn scroll(
    rt: &mut JsRuntime,
    id: Option<NodeId>,
    args: &[JsVal],
    relative: bool,
) -> Result<JsVal, JsVal> {
    if let Some(id) = id {
        rt.flush_element_layout(id);
    }
    let (x, y) = position(rt, id);
    let (fallback_x, fallback_y) = if relative { (0., 0.) } else { (x, y) };
    let (a, b) = if let Some(v @ JsVal::Object(_)) = args.first() {
        let left = rt.get_prop(v, "left")?;
        let top = rt.get_prop(v, "top")?;
        (
            if matches!(left, JsVal::Undefined) {
                fallback_x
            } else {
                num(&left)
            },
            if matches!(top, JsVal::Undefined) {
                fallback_y
            } else {
                num(&top)
            },
        )
    } else {
        (
            args.first().map(num).unwrap_or(fallback_x),
            args.get(1).map(num).unwrap_or(fallback_y),
        )
    };
    let (nx, ny) = if relative { (x + a, y + b) } else { (a, b) };
    scroll_to(rt, id, nx, ny);
    Ok(JsVal::Undefined)
}
fn reveal(rt: &mut JsRuntime, id: NodeId, alignment: Alignment) {
    let Some((mut x, mut y, w, h)) = rt.node_bounds.get(&id).copied() else {
        return;
    };
    if fixed(rt, id) {
        return;
    }
    for p in rt.doc.ancestors(id) {
        if is_document_element(&rt.doc, p) {
            break;
        }
        if rt
            .view
            .styles
            .get(&p)
            .is_some_and(|s| scrollable(s.overflow_x) || scrollable(s.overflow_y))
            && let Some(b) = rt.node_bounds.get(&p)
        {
            let m = metrics(rt, p);
            let (px, py) = position(rt, Some(p));
            let left = x - px - b.0 - m.left;
            let top = y - py - b.1 - m.top;
            let inline = if rt.view.styles[&p].direction_rtl {
                alignment.inline.reversed()
            } else {
                alignment.inline
            };
            let dx = inline.delta(left, left + w, m.client_width);
            let dy = alignment.block.delta(top, top + h, m.client_height);
            scroll_to(rt, Some(p), px + dx, py + dy);
            let (sx, sy) = position(rt, Some(p));
            x -= sx;
            y -= sy;
            if alignment.nearest_container {
                return;
            }
        }
        if fixed(rt, p) {
            return;
        }
    }
    let realm = node_realm(rt, id);
    let scroll = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
    let vp = rt.realms.viewport_size_resolved(realm, rt.viewport_size);
    let left = x - scroll.0;
    let top = y - scroll.1;
    let dx = alignment.inline.delta(left, left + w, vp.0);
    let dy = alignment.block.delta(top, top + h, vp.1);
    let target = if realm == 0 { None } else { document_element_of(&rt.doc, id) };
    scroll_to(rt, target, scroll.0 + dx, scroll.1 + dy);
}
impl JsRuntime {
    /// DOM mutations and viewport changes are independent. A resize
    /// event must not see dimensions from the previous viewport.
    pub fn resize_viewport(&mut self, size:(f32,f32),dark:bool) {
        self.viewport_size=size;
        self.dark_mode=dark;
        self.view.invalidate();
        self.view.begin_tick();
        self.view.observers.dirty = true;
    }

    /// Mark scroll-dependent observers (IntersectionObserver) dirty without
    /// re-running ResizeObserver when box dimensions have not changed.
    pub fn view_changed(&mut self) {
        self.view.observers.scroll_dirty = true;
    }
    pub fn after_layout(&mut self) {
        self.realms.invalidate_all_layouts();
        self.view.observers.dirty = true;
        if let Some((id, block)) = self.view.pending_target.take() {
            if !self.node_bounds.contains_key(&id) {
                self.flush_element_layout(id);
            }
            reveal(self, id, block)
        }
    }
}
pub(crate) fn install_window(rt: &mut JsRuntime) {
    for name in ["scroll", "scrollTo"] {
        rt.set_global_fn(name, |rt, _, args| scroll(rt, None, args, false));
    }
    rt.set_global_fn("scrollBy", |rt, _, args| scroll(rt, None, args, true));
}
pub(crate) fn install_elements(rt: &mut JsRuntime, proto: ObjId) {
    for name in ["scroll", "scrollTo"] {
        rt.set_native_method(proto, name, |rt, this, args| {
            let Some(id) = unwrap_dom_node(rt, &this) else {
                return Err(rt.throw_str("TypeError: Invalid scroll receiver"));
            };
            scroll(rt, Some(id), args, false)
        });
    }
    rt.set_native_method(proto, "scrollBy", |rt, this, args| {
        let Some(id) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Invalid scroll receiver"));
        };
        scroll(rt, Some(id), args, true)
    });
    rt.set_native_method(proto, "scrollIntoView", |rt, this, args| {
        let Some(id) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let mut inline = Block::Nearest;
        let mut nearest_container = false;
        let block = match args.first() {
            Some(JsVal::Bool(false)) => Block::End,
            Some(v @ JsVal::Object(_)) => {
                let val = rt.get_prop(v, "block")?;
                let inline_val = rt.get_prop(v, "inline")?;
                inline = match rt.val_to_string(&inline_val).as_str() {
                    "start" => Block::Start,
                    "center" => Block::Center,
                    "end" => Block::End,
                    _ => Block::Nearest,
                };
                let container = rt.get_prop(v, "container")?;
                nearest_container = rt.val_to_string(&container) == "nearest";
                match rt.val_to_string(&val).as_str() {
                    "end" => Block::End,
                    "center" => Block::Center,
                    "nearest" => Block::Nearest,
                    _ => Block::Start,
                }
            }
            _ => Block::Start,
        };
        let alignment = Alignment { block, inline, nearest_container };
        rt.flush_element_layout(id);
        let is_main = node_realm(rt, id) == 0;
        if (is_main && rt.dom_mutated) || !rt.node_bounds.contains_key(&id) {
            rt.view.pending_target = Some((id, alignment));
        }
        if rt.node_bounds.contains_key(&id) {
            reveal(rt, id, alignment);
        }
        Ok(JsVal::Undefined)
    });
}

pub(crate) fn install_document(rt: &mut JsRuntime) {
    let doc = rt.dom_interfaces["Document"];
    rt.set_native_method(doc, "elementFromPoint", |rt, this, args| {
        points(rt, this, args, true)
    });
    rt.set_native_method(doc, "elementsFromPoint", |rt, this, args| {
        points(rt, this, args, false)
    });
}
fn points(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], first: bool) -> Result<JsVal, JsVal> {
    let [x, y, ..] = args else {
        return Err(rt.throw_str("TypeError: expected two coordinates"));
    };
    let x = x.to_number() as f32;
    let y = y.to_number() as f32;
    let receiver = unwrap_dom_node(rt, &this);
    let target_realm = match receiver {
        Some(nid) if nid == rt.doc.root() => Some(0u16),
        Some(nid) => rt.realms.active_realm_for_doc(nid).or_else(|| {
            rt.doc
                .shadow(nid)
                .and_then(|_| rt.realms.connected_realm_for_node(&rt.doc, nid))
        }),
        None => Some(rt.realms.current),
    };
    let Some(realm) = target_realm else {
        return Ok(if first {
            JsVal::Null
        } else {
            JsVal::Object(rt.alloc_array(Vec::new()))
        });
    };
    let ids: Vec<NodeId> = if realm == 0 {
        rt.flush_layout();
        let scroll = rt.realms.scroll_pos_for(0, rt.scroll_pos);
        rt.view
            .layout
            .as_ref()
            .map(|tree| {
                tree.elements_from_point_in_doc(
                    &rt.doc,
                    &rt.view.styles,
                    Some(&rt.view.svg_sprites),
                    x,
                    y,
                    scroll,
                    &rt.view.scroll_axes(),
                    first,
                )
            })
            .unwrap_or_default()
    } else {
        rt.flush_child_realm_layout(realm);
        let scroll = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
        if let Some((
            tree,
            live_to_mirror,
            mirror_to_live,
            mirror_doc,
            mirror_styles,
            mirror_sprites,
        )) = rt.realms.hit_test_layout_for(realm)
        {
            let (mirror_off_x, mirror_off_y) = child_mirror_scroll_maps(rt, live_to_mirror);
            let axes = ferrum_layout::ScrollAxes {
                x: &mirror_off_x,
                y: &mirror_off_y,
            };
            let mirror_ids = if let (Some(mdoc), Some(mstyles)) = (mirror_doc, mirror_styles) {
                tree.elements_from_point_in_doc(
                    mdoc,
                    mstyles,
                    mirror_sprites.map(|s| s.as_ref()),
                    x,
                    y,
                    scroll,
                    &axes,
                    first,
                )
            } else {
                tree.elements_from_point(x, y, scroll, &axes, first)
            };
            mirror_ids
                .into_iter()
                .filter_map(|mid| mirror_to_live.get(&mid).copied())
                .collect()
        } else {
            Vec::new()
        }
    };
    let mut values = Vec::with_capacity(ids.len());
    for id in ids {
        if rt.doc.as_element(id).is_some() {
            let val = wrap_dom_node(rt, id);
            if first {
                return Ok(val);
            }
            values.push(val);
        }
    }
    Ok(if first {
        JsVal::Null
    } else {
        JsVal::Object(rt.alloc_array(values))
    })
}
