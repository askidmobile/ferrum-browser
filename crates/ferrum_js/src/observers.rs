//! ResizeObserver and IntersectionObserver read one shared layout snapshot
//! per rendering update. Callbacks can change registration or invalidate
//! layout without recursively entering the renderer.
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::web_apis::{unwrap_dom_node, wrap_dom_node};
use crate::{ConsoleEntry, JsRuntime, LogLevel};
use ferrum_html::{Document, NodeId};
use ferrum_layout::{ClientBox, Rect};
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub(crate) struct Observations {
    pub(crate) active: Vec<ObjId>,
    /// Layout, viewport size, or ResizeObserver registration changed.
    pub dirty: bool,
    /// Scroll offsets or IntersectionObserver registration changed (box sizes unchanged).
    pub scroll_dirty: bool,
    /// Round-robin cursor so budgeted scroll frames never starve later observers.
    rr_cursor: usize,
    // A host with a presentation loop can paint the sampled geometry before
    // invoking script. Keep every crossing, even when several happen while
    // presentation-only scroll ticks precede the next document task.
    post_frame: bool,
    delivery: VecDeque<ObjId>,
    resume_resize: Option<(u64, usize)>,
}
impl Observations {
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.active.iter().chain(&self.delivery).copied()
    }
    pub fn pending(&self) -> bool {
        !self.delivery.is_empty() || (self.dirty || self.scroll_dirty) && !self.active.is_empty()
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &crate::value::HeapArena) {
        if realm == 0 {
            return;
        }
        self.active
            .retain(|id| heap.get(id.0).is_none_or(|o| o.realm != realm));
        self.delivery
            .retain(|id| heap.get(id.0).is_some_and(|o| o.realm != realm));
    }
}

#[derive(Clone, Copy)]
enum Margin {
    Px(f32),
    Percent(f32),
}
impl Margin {
    fn resolve(self, w: f32) -> f32 {
        match self {
            Self::Px(v) => v,
            Self::Percent(v) => v * w / 100.,
        }
    }
    fn css(self) -> String {
        match self {
            Self::Px(v) => format!("{v}px"),
            Self::Percent(v) => format!("{v}%"),
        }
    }
}
fn margins(raw: &str) -> Option<[Margin; 4]> {
    let mut values = Vec::new();
    for piece in raw.split_ascii_whitespace() {
        let lower = piece.to_ascii_lowercase();
        let p = lower.strip_suffix('%');
        let number = p
            .or_else(|| lower.strip_suffix("px"))?
            .parse::<f32>()
            .ok()
            .filter(|x| x.is_finite())?;
        values.push(if p.is_some() {
            Margin::Percent(number)
        } else {
            Margin::Px(number)
        });
        if values.len() > 4 {
            return None;
        }
    }
    match values.as_slice() {
        [t] => Some([*t; 4]),
        [t, r] => Some([*t, *r, *t, *r]),
        [t, r, b] => Some([*t, *r, *b, *r]),
        [t, r, b, l] => Some([*t, *r, *b, *l]),
        _ => None,
    }
}
#[derive(Clone)]
struct Intersection {
    root: Option<NodeId>,
    margins: [Margin; 4],
    thresholds: Vec<f64>,
}
#[derive(Clone, Copy, PartialEq)]
enum Measurement {
    Content,
    Border,
    Device,
}
#[derive(Clone, Copy, PartialEq)]
enum Previous {
    None,
    Size(f32, f32),
    Ratio(usize, bool),
}
#[derive(Clone)]
struct Target {
    node: NodeId,
    measure: Measurement,
    previous: Previous,
}
#[derive(Clone)]
pub struct IntersectionEntryData {
    pub time: f64,
    pub root_bounds: JsVal,
    pub bounding_client_rect: JsVal,
    pub intersection_rect: JsVal,
    pub is_intersecting: bool,
    pub intersection_ratio: f64,
    pub target: JsVal,
}

#[derive(Clone)]
enum Entry {
    Resize(NodeId, Rect, Rect),
    Intersection {
        time: f64,
        node: NodeId,
        root: Option<Rect>,
        bounds: Rect,
        intersection: Rect,
        visible: bool,
        ratio: f64,
    },
}
#[derive(Clone)]
pub struct Observer {
    pub callback: ObjId,
    intersection: Option<Intersection>,
    targets: Vec<Target>,
    pending: Vec<Entry>,
    queued: bool,
}

impl Observer {
    /// Visits every DOM node this observer keeps observable: its targets, the
    /// `IntersectionObserver` root, and the nodes of queued entries. The GC
    /// uses this from `JsRuntime::trace_dom_nodes` for every marked
    /// `LayoutObserver` instead of pinning every element while an observer
    /// exists. A disconnected `ResizeObserver` has neither targets nor pending
    /// entries; a disconnected `IntersectionObserver` still pins the nodes of
    /// its queued records until `takeRecords()` or notification consumes them.
    pub(crate) fn trace_nodes(&self, mut visit: impl FnMut(NodeId)) {
        if self.targets.is_empty()
            && self.pending.is_empty()
            && self
                .intersection
                .as_ref()
                .is_none_or(|info| info.root.is_none())
        {
            // Disconnected/unobserved observer: nothing observable to pin.
            return;
        }
        if let Some(info) = &self.intersection
            && let Some(root) = &info.root
        {
            visit(*root);
        }
        for target in &self.targets {
            visit(target.node);
        }
        for entry in &self.pending {
            match entry {
                Entry::Resize(node, _, _) => visit(*node),
                Entry::Intersection { node, .. } => visit(*node),
            }
        }
    }

    #[inline]
    /// Returns `true` when this observer observes `ancestor` itself, any
    /// descendant of `ancestor` (including across shadow/slot trees), or uses
    /// `ancestor` / a descendant as its `IntersectionObserver` root.
    pub(crate) fn observes_subtree(&self, doc: &ferrum_html::Document, ancestor: NodeId) -> bool {
        let has_shadows = doc.has_shadow_trees();
        let is_within = |mut cur: NodeId| -> bool {
            if cur == ancestor {
                return true;
            }
            if has_shadows {
                return doc.event_path(cur, true).contains(&ancestor);
            }
            let mut hops = 0usize;
            while let Some(p) = doc.nodes.get(cur.0).and_then(|n| n.parent) {
                if p == ancestor {
                    return true;
                }
                hops += 1;
                if hops >= 256 {
                    return false;
                }
                cur = p;
            }
            false
        };
        if self
            .intersection
            .as_ref()
            .and_then(|i| i.root)
            .is_some_and(is_within)
        {
            return true;
        }
        self.targets.iter().any(|t| is_within(t.node))
    }
}
fn receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && matches!(rt.heap[id.0].kind, ObjectKind::LayoutObserver(_))
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: invalid observer receiver"))
}

fn target(rt: &mut JsRuntime, args: &[JsVal]) -> Result<NodeId, JsVal> {
    if let Some(id) = args.first().and_then(|v| unwrap_dom_node(rt, v))
        && rt.doc.as_element(id).is_some()
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: expected Element"))
}

fn observe(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let id = receiver(rt, &this)?;
    let node = target(rt, args)?;
    let mut measure = Measurement::Content;
    if matches!(&rt.heap[id.0].kind,ObjectKind::LayoutObserver(o) if o.intersection.is_none())
        && let Some(opts @ JsVal::Object(_)) = args.get(1)
    {
        let option = rt.get_prop(opts, "box")?;
        if !matches!(option, JsVal::Undefined) {
            measure = match rt.val_to_string(&option).as_str() {
                "border-box" => Measurement::Border,
                "content-box" => Measurement::Content,
                "device-pixel-content-box" => Measurement::Device,
                _ => return Err(rt.throw_str("TypeError: invalid box type")),
            }
        }
    }
    if let ObjectKind::LayoutObserver(o) = &mut rt.heap[id.0].kind {
        if let Some(current) = o.targets.iter_mut().find(|v| v.node == node) {
            if current.measure == measure {
                return Ok(JsVal::Undefined);
            }
            current.measure = measure;
            current.previous = Previous::None;
        } else {
            if o.targets.is_empty() {
                rt.view.observers.active.push(id);
            }
            o.targets.push(Target {
                node,
                measure,
                previous: Previous::None,
            });
        }
        if o.intersection.is_some() {
            rt.view.observers.scroll_dirty = true;
        } else {
            rt.view.observers.dirty = true;
        }
    }
    Ok(JsVal::Undefined)
}
fn remove(rt: &mut JsRuntime, this: JsVal, target: Option<NodeId>) -> Result<JsVal, JsVal> {
    let id = receiver(rt, &this)?;
    let mut idle = false;
    let mut no_pending = false;
    if let ObjectKind::LayoutObserver(o) = &mut rt.heap[id.0].kind {
        let intersection = o.intersection.is_some();
        match target {
            None => {
                // Both observers forget every observation. Only ResizeObserver
                // drops its active (sampled, undelivered) targets here;
                // IntersectionObserver keeps [[QueuedEntries]] so queued
                // records stay available through takeRecords().
                o.targets.clear();
                if !intersection {
                    o.pending.clear();
                }
            }
            Some(node) => {
                o.targets.retain(|t| t.node != node);
                if !intersection {
                    o.pending.retain(|entry| match entry {
                        Entry::Resize(n, _, _) | Entry::Intersection { node: n, .. } => *n != node,
                    });
                }
            }
        }
        if o.targets.is_empty() {
            // An observer without targets takes no part in layout updates.
            // IntersectionObserver keeps its queued records for takeRecords()
            // or notification after re-observing a target.
            if !intersection {
                o.pending.clear();
            }
            o.queued = false;
            idle = true;
        } else if o.pending.is_empty() {
            o.queued = false;
        }
        no_pending = o.pending.is_empty();
    }
    if idle {
        rt.view.observers.active.retain(|&n| n != id);
    }
    if idle || no_pending {
        rt.view.observers.delivery.retain(|&n| n != id);
    }
    Ok(JsVal::Undefined)
}

fn create(rt: &mut JsRuntime, args: &[JsVal], intersections: bool) -> Result<JsVal, JsVal> {
    let Some(&JsVal::Object(callback))=args.first().filter(|v|matches!(v,JsVal::Object(id) if matches!(rt.heap[id.0].kind,ObjectKind::Function(_)|ObjectKind::Proxy{..})))else{
        return Err(rt.throw_str("TypeError: observer callback must be callable"));
    };
    let name = if intersections {
        "IntersectionObserver"
    } else {
        "ResizeObserver"
    };
    let mut root_ref = JsVal::Null;
    let mut margin = [Margin::Px(0.); 4];
    let mut thresholds = Vec::new();
    let intersection = if intersections {
        if let Some(opts @ JsVal::Object(_)) = args.get(1) {
            let r = rt.get_prop(opts, "root")?;
            if !matches!(r, JsVal::Null | JsVal::Undefined) {
                if !unwrap_dom_node(rt, &r).is_some_and(|n| {
                    matches!(rt.doc.nodes[n.0].kind, ferrum_html::NodeKind::Document)
                        || rt.doc.as_element(n).is_some()
                }) {
                    return Err(rt.throw_str("TypeError: root must be a Document or Element"));
                }
                root_ref = r;
            }
            let m = rt.get_prop(opts, "rootMargin")?;
            if !matches!(m, JsVal::Undefined) {
                margin = margins(&rt.val_to_string(&m))
                    .ok_or_else(|| rt.throw_str("SyntaxError: invalid root margin"))?;
            }
            let t = rt.get_prop(opts, "threshold")?;
            if let JsVal::Object(_) = t {
                thresholds = rt
                    .iterable_to_vec(&t)?
                    .iter()
                    .map(JsVal::to_number)
                    .collect();
            } else if !matches!(t, JsVal::Undefined) {
                thresholds.push(t.to_number());
            }
        }
        if thresholds.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return Err(rt.throw_str("RangeError: threshold must be between 0 and 1"));
        }
        thresholds.sort_by(f64::total_cmp);
        if thresholds.is_empty() {
            thresholds.push(0.);
        }
        Some(Intersection {
            root: unwrap_dom_node(rt, &root_ref),
            thresholds: thresholds.clone(),
            margins: margin,
        })
    } else {
        None
    };
    let observer = Observer {
        callback,
        intersection,
        queued: false,
        targets: Vec::new(),
        pending: Vec::new(),
    };
    let proto = rt.dom_interfaces[name];
    let o = rt.alloc_obj(Some(proto), ObjectKind::LayoutObserver(Box::new(observer)));
    if intersections {
        rt.set_prop_raw(o, "root", root_ref);
        rt.set_prop_raw(
            o,
            "rootMargin",
            JsVal::str(margin.map(Margin::css).join(" ")),
        );
        let array = rt.alloc_array(thresholds.into_iter().map(JsVal::Number).collect());
        rt.set_prop_raw(o, "thresholds", JsVal::Object(array));
    }
    Ok(JsVal::Object(o))
}

fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let width = (a.x + a.width).min(b.x + b.width) - x;
    let height = a.bottom().min(b.bottom()) - y;
    if width < 0. || height < 0. {
        return None;
    }
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}
/// Depth is measured in the flattened tree. Reactions can resize other
/// elements, but another delivery within a frame must move down the tree.
fn depth(doc: &Document, mut node: NodeId) -> usize {
    let mut depth = 1;
    while let Some(parent) = doc.assigned_slot(node).or(doc.nodes[node.0].parent) {
        node = doc.shadow(parent).map_or(parent, |s| s.host);
        depth += 1;
        if depth > doc.nodes.len() {
            break;
        }
    }
    depth
}
#[derive(Default)]
struct ResizePass {
    after: usize,
    shallowest: Option<usize>,
    skipped: bool,
}

impl Observer {
    fn gather(
        &mut self,
        doc: &Document,
        client: &HashMap<NodeId, ClientBox>,
        viewport: Rect,
        pass: &mut ResizePass,
        time: f64,
    ) {
        let mut root = viewport;
        let mut connected = true;
        if let Some(info) = &self.intersection {
            if let Some(node) = info
                .root
                .filter(|&n| !matches!(doc.nodes[n.0].kind, ferrum_html::NodeKind::Document))
            {
                if let Some(boxes) = client.get(&node) {
                    root = boxes.bounds;
                } else {
                    connected = false;
                }
            }
            if connected {
                let [t, r, b, l] = info.margins.map(|m| m.resolve(root.width));
                root = Rect {
                    x: root.x - l,
                    y: root.y - t,
                    width: root.width + l + r,
                    height: root.height + t + b,
                };
            }
        }
        for target in &mut self.targets {
            let node = target.node;
            let pos = client.get(&node);
            let bounds = pos.map(|p| p.bounds).unwrap_or_default();
            if let Some(info) = &self.intersection {
                let descendant = info.root.is_none_or(|r| {
                    matches!(doc.nodes[r.0].kind, ferrum_html::NodeKind::Document)
                        && doc.host_including_root(node) == r
                        || doc.ancestors(node).contains(&r)
                });
                let intersection = if connected
                    && descendant
                    && let Some(pos) = pos
                {
                    let mut overlap_rect = overlap(root, bounds);
                    if let Some(clip) = pos.clip {
                        overlap_rect = overlap_rect.and_then(|r| overlap(r, clip));
                    }
                    overlap_rect
                } else {
                    None
                };
                let visible = intersection.is_some();
                let rect = intersection.unwrap_or_default();
                let area = bounds.width * bounds.height;
                let ratio = if area > 0. {
                    ((rect.width * rect.height / area) as f64).clamp(0., 1.)
                } else if visible {
                    1.
                } else {
                    0.
                };
                let threshold = info.thresholds.partition_point(|v| *v <= ratio);
                let state = Previous::Ratio(threshold, visible);
                let entry_root = connected.then_some(root);
                if target.previous != state {
                    target.previous = state;
                    self.pending.push(Entry::Intersection {
                        time,
                        node,
                        root: entry_root,
                        bounds,
                        intersection: rect,
                        visible,
                        ratio,
                    });
                }
            } else {
                let bounds = pos.map(|p| p.border).unwrap_or_default();
                let mut content = pos.map(|p| p.content).unwrap_or_default();
                content.x -= bounds.x;
                content.y -= bounds.y;
                let measured = match target.measure {
                    Measurement::Content => Previous::Size(content.width, content.height),
                    Measurement::Border => Previous::Size(bounds.width, bounds.height),
                    Measurement::Device => {
                        Previous::Size(content.width.round(), content.height.round())
                    }
                };
                if target.previous == Previous::None && measured == Previous::Size(0., 0.) {
                    target.previous = measured;
                } else if target.previous != measured {
                    let d = depth(doc, node);
                    if d <= pass.after {
                        pass.skipped = true;
                        continue;
                    }
                    pass.shallowest = Some(pass.shallowest.map_or(d, |old| old.min(d)));
                    target.previous = measured;
                    self.pending.push(Entry::Resize(node, bounds, content));
                }
            }
        }
    }
}
fn rect(rt: &mut JsRuntime, r: Rect) -> JsVal {
    crate::geometry::readonly_rect(
        rt,
        [r.x as f64, r.y as f64, r.width as f64, r.height as f64],
    )
}
fn object(rt: &mut JsRuntime, name: &str) -> ObjId {
    rt.alloc_obj(Some(rt.dom_interfaces[name]), ObjectKind::Ordinary)
}
fn entry(rt: &mut JsRuntime, entry: Entry) -> JsVal {
    match entry {
        Entry::Resize(node, bounds, content) => {
            let id = object(rt, "ResizeObserverEntry");
            let content_rect = rect(rt, content);
            rt.set_prop_raw(id, "contentRect", content_rect);
            for (key, mut r) in [
                ("contentBoxSize", content),
                ("borderBoxSize", bounds),
                ("devicePixelContentBoxSize", content),
            ] {
                let size = object(rt, "ResizeObserverSize");
                if key == "devicePixelContentBoxSize" {
                    r.width = r.width.round();
                    r.height = r.height.round();
                }
                rt.set_prop_raw(size, "inlineSize", JsVal::Number(r.width as f64));
                rt.set_prop_raw(size, "blockSize", JsVal::Number(r.height as f64));
                let items = rt.alloc_array(vec![JsVal::Object(size)]);
                rt.set_prop_raw(id, key, JsVal::Object(items));
            }
            let wrapped = wrap_dom_node(rt, node);
            rt.set_prop_raw(id, "target", wrapped);
            JsVal::Object(id)
        }
        Entry::Intersection {
            time,
            node,
            root,
            bounds,
            intersection,
            visible,
            ratio,
        } => {
            let root_bounds = root.map_or(JsVal::Null, |r| rect(rt, r));
            let bounding_client_rect = rect(rt, bounds);
            let intersection_rect = rect(rt, intersection);
            let target = wrap_dom_node(rt, node);
            let proto = rt.dom_interfaces["IntersectionObserverEntry"];
            let id = rt.alloc_obj(
                Some(proto),
                ObjectKind::IntersectionObserverEntry(Box::new(IntersectionEntryData {
                    time,
                    root_bounds,
                    bounding_client_rect,
                    intersection_rect,
                    is_intersecting: visible,
                    intersection_ratio: ratio,
                    target,
                })),
            );
            JsVal::Object(id)
        }
    }
}
fn take(rt: &mut JsRuntime, id: ObjId) -> JsVal {
    let ObjectKind::LayoutObserver(o) = &mut rt.heap[id.0].kind else {
        return JsVal::Undefined;
    };
    let entries = std::mem::take(&mut o.pending)
        .into_iter()
        .map(|e| entry(rt, e))
        .collect();
    JsVal::Object(rt.alloc_array(entries))
}
fn broadcast(
    rt: &mut JsRuntime,
    intersection: bool,
    pass: &mut ResizePass,
    deadline: Option<f64>,
    already_ran: bool,
) -> (bool, bool) {
    let mut main_nodes = Vec::new();
    let mut child_nodes: HashMap<u16, Vec<NodeId>> = HashMap::new();
    for &id in &rt.view.observers.active {
        let obs_realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        if !rt.is_live_context_realm(obs_realm) {
            continue;
        }
        if let ObjectKind::LayoutObserver(o) = &rt.heap[id.0].kind
            && o.intersection.is_some() == intersection
        {
            let mut push_node = |n: NodeId| {
                if let Some(r) = rt.realms.connected_realm_for_node(&rt.doc, n) {
                    child_nodes.entry(r).or_default().push(n);
                } else {
                    main_nodes.push(n);
                }
            };
            if let Some(info) = &o.intersection
                && let Some(root) = info
                    .root
                    .filter(|&n| !matches!(rt.doc.nodes[n.0].kind, ferrum_html::NodeKind::Document))
            {
                push_node(root);
            }
            for target in &o.targets {
                push_node(target.node);
            }
        }
    }
    if main_nodes.is_empty() && child_nodes.is_empty() {
        return (false, false);
    }
    // Ensure every child realm with observed targets has an up-to-date layout tree.
    let child_realms: Vec<u16> = child_nodes.keys().copied().collect();
    for r in &child_realms {
        rt.flush_child_realm_layout(*r);
    }
    let mut boxes: HashMap<NodeId, ClientBox> = HashMap::new();
    if !main_nodes.is_empty()
        && let Some(tree) = rt.view.layout.as_ref()
    {
        main_nodes.sort_unstable_by_key(|n| n.0);
        main_nodes.dedup();
        let main_scroll = rt.realms.scroll_pos_for(0, rt.scroll_pos);
        boxes.extend(tree.client_boxes_for(main_scroll, &rt.view.scroll_axes(), &main_nodes));
    }
    for (realm, mut live_nodes) in child_nodes {
        live_nodes.sort_unstable_by_key(|n| n.0);
        live_nodes.dedup();
        let Some((child_tree, live_to_mirror)) = rt.realms.layout_tree_for(realm) else {
            continue;
        };
        let mut mirror_nodes = Vec::with_capacity(live_nodes.len());
        let mut pairs = Vec::with_capacity(live_nodes.len());
        for live in live_nodes {
            if let Some(&mirror) = live_to_mirror.get(&live) {
                mirror_nodes.push(mirror);
                pairs.push((live, mirror));
            }
        }
        if mirror_nodes.is_empty() {
            continue;
        }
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
        let axes = ferrum_layout::ScrollAxes {
            x: &mirror_off_x,
            y: &mirror_off_y,
        };
        let child_scroll = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
        let mapped = child_tree.client_boxes_for(child_scroll, &axes, &mirror_nodes);
        for (live, mirror) in pairs {
            if let Some(&cb) = mapped.get(&mirror) {
                boxes.insert(live, cb);
            }
        }
    }
    let mut callbacks = Vec::new();
    let time = rt.now_ms();
    for &id in &rt.view.observers.active {
        let obs_realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        if !rt.is_live_context_realm(obs_realm) {
            continue;
        }
        let vp_realm = if let ObjectKind::LayoutObserver(o) = &rt.heap[id.0].kind {
            if o.intersection.is_some() != intersection {
                continue;
            }
            o.intersection
                .as_ref()
                .and_then(|i| i.root)
                .and_then(|r| rt.realms.connected_realm_for_node(&rt.doc, r))
                .or_else(|| {
                    o.targets
                        .first()
                        .and_then(|t| rt.realms.connected_realm_for_node(&rt.doc, t.node))
                })
                .unwrap_or(obs_realm)
        } else {
            continue;
        };
        let vp_size = rt.realms.viewport_size_resolved(vp_realm, rt.viewport_size);
        let viewport = Rect {
            x: 0.,
            y: 0.,
            width: vp_size.0,
            height: vp_size.1,
        };
        if let ObjectKind::LayoutObserver(o) = &mut rt.heap[id.0].kind {
            o.gather(&rt.doc, &boxes, viewport, pass, time);
            if o.pending.is_empty() {
                continue;
            }
            if intersection && rt.view.observers.post_frame {
                if !o.queued {
                    o.queued = true;
                    rt.view.observers.delivery.push_back(id);
                }
            } else {
                callbacks.push((obs_realm, id, o.callback));
            }
        }
    }
    let mut ran = false;
    let mut deferred = false;
    let n_cb = callbacks.len();
    let start = if deadline.is_some() && n_cb > 1 {
        rt.view.observers.rr_cursor % n_cb
    } else {
        0
    };
    for step in 0..n_cb {
        let idx = (start + step) % n_cb;
        let (obs_realm, id, callback) = callbacks[idx];
        if crate::interrupt::requested() {
            break;
        }
        if rt.agent_checkpoint_pending()
            || ((ran || already_ran)
                && (crate::interrupt::yield_requested()
                    || deadline.is_some_and(|d| rt.now_ms() >= d)))
        {
            deferred = true;
            break;
        }
        if !rt.is_live_context_realm(obs_realm) {
            continue;
        }
        if !rt.view.observers.active.contains(&id) {
            // An earlier callback disconnected or unobserved the last target
            // of this observer after sampling; its queued records stay for
            // takeRecords() or a later delivery after re-observing.
            continue;
        }
        if !matches!(&rt.heap[id.0].kind, ObjectKind::LayoutObserver(o) if !o.pending.is_empty()) {
            continue;
        }
        if deadline.is_some() && n_cb > 1 {
            rt.view.observers.rr_cursor = (idx + 1) % n_cb;
        }
        invoke(rt, obs_realm, id, callback, intersection);
        ran = true;
    }
    (ran, deferred)
}

fn invoke(rt: &mut JsRuntime, obs_realm: u16, id: ObjId, callback: ObjId, intersection: bool) {
    let obs_kind = if intersection {
        "IntersectionObserver"
    } else {
        "ResizeObserver"
    };
    rt.with_perf_stage(
        crate::vm::PerfStage::JsMicrotasksObs,
        move |rt| rt.fn_perf_detail(callback, obs_kind),
        |rt| {
            rt.with_realm(obs_realm, |rt| {
                let this = JsVal::Object(id);
                let events = take(rt, id);
                rt.install_budget(rt.task_budget());
                if let Err(err) = rt.call_function(callback, this.clone(), &[events, this]) {
                    let msg = rt.format_console_val(&err, 0);
                    rt.push_console_entry(ConsoleEntry {
                        level: LogLevel::Error,
                        text: format!("Observer: {msg}"),
                    });
                }
                rt.drain_microtasks();
            });
        },
    );
}

impl JsRuntime {
    /// Enable a separate observer task between rendering opportunities.
    /// Hosts which drive the VM without presenting frames deliver inline.
    pub fn use_post_frame_intersections(&mut self) {
        self.view.observers.post_frame = true;
    }
}

pub(crate) fn deliver_after_frame(rt: &mut JsRuntime) -> bool {
    if rt.view.observers.delivery.is_empty() {
        return false;
    }
    // Share the frame budget with the rest of the turn; a spent budget
    // still allows at most one starved delivery, then stops.
    let end = rt.now_ms() + rt.frame_budget_ms().clamp(0.0, 2.0);
    let mut ran = false;
    while !rt.agent_checkpoint_pending()
        && !crate::interrupt::requested()
        && !crate::interrupt::yield_requested()
        && (!ran || rt.now_ms() < end)
    {
        let Some(id) = rt.view.observers.delivery.pop_front() else {
            break;
        };
        let realm = rt.heap[id.0].realm;
        let active = rt.view.observers.active.contains(&id);
        let ObjectKind::LayoutObserver(o) = &mut rt.heap[id.0].kind else {
            continue;
        };
        o.queued = false;
        if !active || o.pending.is_empty() {
            // A disconnected observer keeps its queued records for
            // takeRecords(); an empty batch means takeRecords() consumed it.
            continue;
        }
        let callback = o.callback;
        if rt.is_live_context_realm(realm) {
            invoke(rt, realm, id, callback, true);
            ran = true;
        }
    }
    ran
}

/// Run after animation callbacks, before presentation. A mutation in a
/// callback invalidates the snapshot used to compute intersection entries.
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    // Every observer flush gets a bounded slice between callbacks, capped by
    // the remaining frame budget. Post-frame intersections use the same
    // slice; scroll frames pass their tighter budget explicitly.
    tick_with_budget(rt, Some(4.0))
}

/// Budgeted observer flush used by normal frames (`Some(4.0)`) and active
/// scroll gestures (`Some(0.5..=2.0)`): delivers ready ResizeObserver /
/// IntersectionObserver callbacks within the slice and the remaining frame
/// budget, and cleanly defers the rest of the queue to the next frame.
pub(crate) fn tick_with_budget(rt: &mut JsRuntime, budget_ms: Option<f64>) -> bool {
    if rt.view.observers.active.is_empty()
        || crate::interrupt::requested()
        || rt.agent_checkpoint_pending()
    {
        return false;
    }
    if rt.animation_changed() && !rt.pending_layout() {
        // Transform animations move observed boxes without a layout pass:
        // refresh the animated geometry and schedule an intersection check.
        let mut related = Vec::new();
        for &id in &rt.view.observers.active {
            if let ObjectKind::LayoutObserver(o) = &rt.heap[id.0].kind {
                if let Some(root) = o.intersection.as_ref().and_then(|i| i.root) {
                    related.push(root);
                }
                related.extend(o.targets.iter().map(|t| t.node));
            }
        }
        if related.iter().any(|&n| rt.sync_animated_layers(Some(n))) {
            rt.view.observers.scroll_dirty = true;
        }
    }
    if !rt.view.observers.dirty && !rt.view.observers.scroll_dirty && !rt.pending_layout() {
        return false;
    }
    let start = std::time::Instant::now();
    let normal_frame = budget_ms.is_none_or(|b| b >= 4.0);
    let now = rt.now_ms();
    let frame_deadline = now + rt.frame_budget_ms();
    let deadline = match budget_ms {
        Some(b) => Some((now + b).min(frame_deadline)),
        None if frame_deadline.is_finite() => Some(frame_deadline),
        None => None,
    };
    let mut ran = false;
    // Resize feedback may require another geometry snapshot. On the desktop
    // carry the depth threshold across slices only while the generation is
    // unchanged. A newer mutation starts a new observation opportunity.
    let mut after = rt
        .view
        .observers
        .resume_resize
        .take()
        .filter(|(generation, _)| *generation == rt.doc.visual_generation)
        .map_or(0, |(_, depth)| depth);
    let mut reflows = 0;
    // Also bound pathological trees and long callback chains. Deferred
    // changes stay dirty and will be considered on the next frame.
    for _ in 0..32 {
        if crate::interrupt::requested() {
            return ran;
        }
        if rt.agent_checkpoint_pending() || (ran && crate::interrupt::yield_requested()) {
            rt.view.observers.dirty = true;
            return ran;
        }
        let layout_pending = rt.pending_layout();
        if layout_pending || rt.view.layout.is_none() {
            reflows += 1;
            rt.flush_for_observers();
            if rt.pending_layout() {
                return ran;
            }
        }
        let check_resize = rt.view.observers.dirty || layout_pending;
        rt.view.observers.dirty = false;
        rt.view.observers.scroll_dirty = false;
        let mut pass = ResizePass {
            after,
            ..Default::default()
        };
        if check_resize {
            let (r_ran, r_def) = broadcast(rt, false, &mut pass, deadline, ran);
            ran |= r_ran;
            if r_def {
                rt.view.observers.dirty = true;
                rt.view.observers.scroll_dirty = true;
                return ran;
            }
            if let Some(depth) = pass.shallowest {
                after = depth;
                if !rt.pending_layout() && !rt.view.observers.dirty {
                    let (i_ran, i_def) = broadcast(rt, true, &mut pass, deadline, ran);
                    if i_def {
                        rt.view.observers.scroll_dirty = true;
                    }
                    return i_ran || ran;
                }
                // Once callbacks have mutated the document, complete the
                // snapshot update even when the soft callback deadline has
                // passed: deferring it leaves `view.prepared` stale and makes
                // the next paint redo the same cascade/layout. The 80 ms wall
                // guard and the two-reflow threshold still bound the loop.
                let must_flush_callback =
                    normal_frame && ran && rt.pending_layout() && reflows == 0;
                let exceeded = (!must_flush_callback
                    && deadline.is_some_and(|d| rt.now_ms() >= d))
                    || (rt.view.observers.post_frame && reflows >= 2)
                    || start.elapsed().as_millis() > 80
                    || crate::interrupt::yield_requested();
                if exceeded {
                    if rt.view.observers.post_frame {
                        rt.view.observers.resume_resize = Some((rt.doc.visual_generation, after));
                    }
                    break;
                }
                continue;
            }
            if pass.skipped {
                rt.view.observers.dirty = true;
                let message = "ResizeObserver loop completed with undelivered notifications.";
                rt.install_budget(rt.task_budget());
                let ev = crate::events::create_as(rt, "ErrorEvent", "error", true);
                rt.set_prop_raw(ev, "message", JsVal::str(message));
                rt.set_prop_raw(ev, "cancelable", JsVal::Bool(true));
                if !crate::events::dispatch_dom(rt, None, ev) {
                    rt.push_console_entry(ConsoleEntry {
                        level: LogLevel::Error,
                        text: message.into(),
                    });
                }
                rt.drain_microtasks();
                ran = true;
                if rt.pending_layout() {
                    return ran;
                }
            }
        }
        let (i_ran, i_def) = broadcast(rt, true, &mut pass, deadline, ran);
        if i_def {
            rt.view.observers.scroll_dirty = true;
        }
        return i_ran || ran;
    }
    rt.view.observers.dirty = true;
    ran
}
fn intersection_entry_getter<const FIELD: u8>(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::IntersectionObserverEntry(data) = &rt.heap[id.0].kind
    {
        return Ok(match FIELD {
            0 => JsVal::Number(data.time),
            1 => data.root_bounds.clone(),
            2 => data.bounding_client_rect.clone(),
            3 => data.intersection_rect.clone(),
            4 => JsVal::Bool(data.is_intersecting),
            5 => JsVal::Number(data.intersection_ratio),
            _ => data.target.clone(),
        });
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    for name in [
        "ResizeObserverEntry",
        "ResizeObserverSize",
        "IntersectionObserverEntry",
        "ResizeObserver",
        "IntersectionObserver",
    ] {
        let proto = rt.alloc_plain_obj();
        let ctor = match name {
            "ResizeObserver" => rt.alloc_native_fn(name, |rt, _, args| create(rt, args, false)),
            "IntersectionObserver" => {
                rt.alloc_native_fn(name, |rt, _, args| create(rt, args, true))
            }
            _ => rt.alloc_native_fn(name, |rt, _, _| {
                Err(rt.throw_str("TypeError: Illegal constructor"))
            }),
        };
        rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
        rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        rt.set_global(name, JsVal::Object(ctor));
        rt.dom_interfaces.insert(name, proto);
        if name == "IntersectionObserverEntry" {
            let getters: [(&str, &'static str, crate::value::NativeFn); 7] = [
                ("time", "get time", intersection_entry_getter::<0>),
                ("rootBounds", "get rootBounds", intersection_entry_getter::<1>),
                (
                    "boundingClientRect",
                    "get boundingClientRect",
                    intersection_entry_getter::<2>,
                ),
                (
                    "intersectionRect",
                    "get intersectionRect",
                    intersection_entry_getter::<3>,
                ),
                (
                    "isIntersecting",
                    "get isIntersecting",
                    intersection_entry_getter::<4>,
                ),
                (
                    "intersectionRatio",
                    "get intersectionRatio",
                    intersection_entry_getter::<5>,
                ),
                ("target", "get target", intersection_entry_getter::<6>),
            ];
            for (prop, gname, func) in getters {
                let g = rt.alloc_native_fn(gname, func);
                rt.heap[g.0].constructible = false;
                rt.heap[proto.0].accessor(prop, g, true, true);
            }
        }
        if name.ends_with("Observer") {
            rt.set_native_method(proto, "observe", observe);
            rt.set_native_method(proto, "unobserve", |rt, this, args| {
                let node = target(rt, args)?;
                remove(rt, this, Some(node))
            });
            rt.set_native_method(proto, "disconnect", |rt, this, _| remove(rt, this, None));
            if name == "IntersectionObserver" {
                rt.set_native_method(proto, "takeRecords", |rt, this, _| {
                    let id = receiver(rt, &this)?;
                    let obs_realm = rt.heap[id.0].realm;
                    Ok(rt.with_realm(obs_realm, |rt| take(rt, id)))
                });
            }
            crate::web_apis::idl::finish(rt, name, None, 1, "observe unobserve", "");
        } else {
            crate::web_apis::idl::finish(rt, name, None, 0, "", "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::rc::Rc;

    fn publish_layout(rt: &mut JsRuntime) {
        let vp = ferrum_css::MediaViewport {
            width: rt.viewport_size.0,
            height: rt.viewport_size.1,
            dark_mode: false,
            reduced_motion: false,
        };
        let styles = Rc::new(ferrum_css::compute_styles(
            &rt.doc,
            &[],
            vp,
            &ferrum_css::InteractionState::default(),
        ));
        let images = HashMap::new();
        let tree = Rc::new(ferrum_layout::build_layout_tree(ferrum_layout::LayoutContext {
            doc: &rt.doc,
            styles: &styles,
            fonts: &mut rt.fonts,
            images: &images,
            viewport_w: vp.width,
            viewport_h: vp.height,
        }));
        rt.view
            .capture(&rt.doc, &mut rt.node_bounds, &tree, styles, &mut rt.fonts);
        rt.view.layout = Some(tree);
        rt.after_layout();
    }

    #[test]
    fn post_frame_callback_mutations_flush_before_tick_returns() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="a" style="width:80px;height:20px"></div><div id="b" style="width:80px;height:20px"></div>
        </body></html>"#;
        let doc = ferrum_html::parse_html(html);
        let mut rt = JsRuntime::new(
            doc,
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.use_post_frame_intersections();
        rt.eval_script(
            r#"
            var box = document.getElementById('a');
            var fired = 0;
            window.__fired = function () { return fired; };
            new ResizeObserver(function (entries) {
                if (fired++ > 0) return;
                // Exceed the 4 ms post-frame observer callback budget.
                var t = performance.now();
                while (performance.now() - t < 8) {}
                document.getElementById('b').style.width = '120px';
            }).observe(box);
            "#,
        )
        .unwrap();
        assert!(tick(&mut rt));
        let a = rt.doc.get_element_by_id("a").unwrap();
        let b = rt.doc.get_element_by_id("b").unwrap();
        assert_eq!(rt.node_bounds[&a].2, 80.0);
        assert_eq!(rt.node_bounds[&b].2, 120.0);
        assert!(
            !rt.pending_layout(),
            "a callback mutation after the soft deadline must still be flushed before tick returns"
        );
        assert!(!rt.view.observers.dirty);
    }

    #[test]
    fn io_fires_on_scroll_and_ro_skips_pure_scroll_but_fires_on_resize() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="ro_box" style="width:120px;height:60px"></div>
            <div style="height:600px"></div>
            <div id="io_box" style="width:100px;height:80px"></div>
        </body></html>"#;
        let doc = ferrum_html::parse_html(html);
        let mut rt = JsRuntime::new(
            doc,
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);

        rt.eval_script(
            r#"
            window.__io = [];
            window.__ro = [];
            new IntersectionObserver(entries => {
                for (const e of entries) window.__io.push(e.isIntersecting);
            }).observe(document.getElementById('io_box'));
            new ResizeObserver(entries => {
                for (const e of entries) window.__ro.push(Math.round(e.contentRect.height));
            }).observe(document.getElementById('ro_box'));
            "#,
        )
        .unwrap();

        let eval_str = |rt: &mut JsRuntime, src: &str| -> String {
            let v = rt.eval_script(src).unwrap();
            rt.val_to_string(&v)
        };

        // Initial delivery: IO sees offscreen (false), RO sees initial height (60).
        assert!(tick(&mut rt));
        assert_eq!(eval_str(&mut rt, "window.__io.join(',')"), "false");
        assert_eq!(eval_str(&mut rt, "window.__ro.join(',')"), "60");
        assert!(!rt.view.observers.dirty);
        assert!(!rt.view.observers.scroll_dirty);

        // Pure scroll notification: sets scroll_dirty only (not dirty), IO fires, RO does not.
        rt.scroll_pos = (0.0, 500.0);
        rt.view_changed();
        assert!(!rt.view.observers.dirty);
        assert!(rt.view.observers.scroll_dirty);
        assert!(tick(&mut rt));
        assert_eq!(eval_str(&mut rt, "window.__io.join(',')"), "false,true");
        assert_eq!(eval_str(&mut rt, "window.__ro.join(',')"), "60");

        // Real resize: update element style & republish layout -> RO fires with new height.
        rt.eval_script("document.getElementById('ro_box').style.height = '140px';")
            .unwrap();
        publish_layout(&mut rt);
        assert!(rt.view.observers.dirty);
        assert!(tick(&mut rt));
        assert_eq!(eval_str(&mut rt, "window.__ro.join(',')"), "60,140");
    }

    fn install_advance_clock(rt: &mut JsRuntime) {
        rt.set_global_fn("advanceClockMs", |rt, _, args| {
            let ms = match args.first() {
                Some(JsVal::Number(n)) => n.clamp(0.0, 1000.0),
                _ => 1.0,
            };
            rt.start_instant -= std::time::Duration::from_secs_f64(ms / 1000.0);
            Ok(JsVal::Undefined)
        });
    }

    #[test]
    fn observer_flush_budget_splits_callbacks_without_losing_entries() {
        let mut html = String::from("<!doctype html><body style=\"margin:0\">");
        for i in 0..10 {
            html.push_str(&format!(
                "<div id='ob{i}' style='width:{}px;height:10px'></div>",
                20 + i
            ));
        }
        html.push_str("</body>");
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(&html),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        install_advance_clock(&mut rt);
        publish_layout(&mut rt);
        rt.eval_script(
            r#"
            window.__run = [];
            for (let i = 0; i < 10; i++) {
                new ResizeObserver(() => {
                    window.__run.push(i);
                    advanceClockMs(1);
                }).observe(document.getElementById('ob' + i));
            }
            "#,
        )
        .unwrap();
        let run_len = |rt: &mut JsRuntime| -> usize {
            let v = rt.eval_script("window.__run.length").unwrap();
            rt.val_to_string(&v).parse().unwrap()
        };
        // Even without post-frame mode the observer flush gets a bounded
        // slice between callbacks rather than draining the whole queue.
        tick(&mut rt);
        let first = run_len(&mut rt);
        assert!(
            first > 0 && first < 10,
            "one observer tick must share the budget between callbacks, ran {first}/10"
        );
        for _ in 0..4 {
            if run_len(&mut rt) == 10 {
                break;
            }
            tick(&mut rt);
        }
        assert_eq!(run_len(&mut rt), 10);
        // Round-robin slices may reorder the batch across frames, but every
        // observer callback must run exactly once.
        let order = rt
            .eval_script("window.__run.slice().sort((a, b) => a - b).join(',')")
            .unwrap();
        assert_eq!(rt.val_to_string(&order), "0,1,2,3,4,5,6,7,8,9");
    }

    #[test]
    fn observer_queue_does_not_drain_after_a_spent_frame_budget() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body style="margin:0">
                <div id="a" style="width:40px;height:10px"></div>
                <div id="b" style="width:50px;height:10px"></div>
                </body>"#,
            ),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        install_advance_clock(&mut rt);
        publish_layout(&mut rt);
        rt.eval_script(
            r#"
            window.__seen = [];
            new ResizeObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            }).observe(document.getElementById('a'));
            new ResizeObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            }).observe(document.getElementById('b'));
            setTimeout(() => advanceClockMs(20), 0);
            "#,
        )
        .unwrap();
        let seen = |rt: &mut JsRuntime| -> String {
            let v = rt.eval_script("window.__seen.join(',')").unwrap();
            rt.val_to_string(&v)
        };
        rt.tick_timers_and_raf();
        let first = seen(&mut rt);
        let count = first.split(',').filter(|s| !s.is_empty()).count();
        assert!(
            count <= 1,
            "observer queue must not drain after the frame budget is spent, ran [{first}]"
        );
        assert!(
            rt.view.observers.dirty,
            "deferred observers must stay dirty for the next frame"
        );
        for _ in 0..6 {
            let now = seen(&mut rt);
            if now == "a,b" || now == "b,a" {
                break;
            }
            rt.tick_timers_and_raf();
        }
        let all = seen(&mut rt);
        assert!(
            all == "a,b" || all == "b,a",
            "deferred observer callbacks must both run later, got [{all}]"
        );
    }

    #[test]
    fn intersection_disconnect_preserves_queued_records_for_take_records_and_gc() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html("<body style=\"margin:0\"></body>"),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.use_post_frame_intersections();
        let target = rt
            .doc
            .create_element("div", ferrum_html::Namespace::Html, vec![]);
        let wrapper = wrap_dom_node(&mut rt, target);
        rt.set_global("pendingTarget", wrapper);
        rt.eval_script(
            r#"
            window.__runs = 0;
            globalThis.__io = new IntersectionObserver(() => { window.__runs++; });
            __io.observe(pendingTarget);
            pendingTarget = null;
            "#,
        )
        .unwrap();
        // Sampling records an entry for the detached target and queues the
        // post-frame delivery without invoking the callback yet.
        let _ = tick(&mut rt);
        assert_eq!(rt.view.observers.active.len(), 1);
        assert_eq!(rt.view.observers.delivery.len(), 1);
        let observer_id = rt.view.observers.active[0];
        match &rt.heap[observer_id.0].kind {
            ObjectKind::LayoutObserver(o) => {
                assert!(
                    !o.pending.is_empty(),
                    "the sampled batch must be stored on the observer"
                );
            }
            _ => panic!("observer object has wrong kind"),
        }
        // The sampled pending entry pins the target while the observer is live.
        rt.collect_garbage();
        assert!(rt.doc.contains(target));
        // disconnect() removes observations and cancels automatic delivery,
        // but keeps [[QueuedEntries]] for takeRecords().
        rt.eval_script("__io.disconnect();").unwrap();
        assert!(rt.view.observers.active.is_empty());
        assert!(rt.view.observers.delivery.is_empty());
        assert!(!deliver_after_frame(&mut rt));
        let runs = rt.eval_script("window.__runs").unwrap();
        assert_eq!(
            rt.val_to_string(&runs),
            "0",
            "disconnect must prevent automatic delivery of queued records"
        );
        rt.collect_garbage();
        assert!(
            rt.doc.contains(target),
            "queued IntersectionObserver records must pin their target until consumed"
        );
        // takeRecords() returns the queued record and clears the queue.
        rt.eval_script("window.__entries = __io.takeRecords().length;")
            .unwrap();
        let entries = rt.eval_script("window.__entries").unwrap();
        assert_eq!(
            rt.val_to_string(&entries),
            "1",
            "queued records must survive disconnect() until takeRecords()"
        );
        // A retained disconnected observer with an emptied queue pins nothing.
        rt.collect_garbage();
        assert!(
            !rt.doc.contains(target),
            "disconnect with an empty queue must not keep the old target alive"
        );
        rt.eval_script("window.__again = __io.takeRecords().length;")
            .unwrap();
        let again = rt.eval_script("window.__again").unwrap();
        assert_eq!(
            rt.val_to_string(&again),
            "0",
            "takeRecords() must clear the queue"
        );
        rt.eval_script("__io = null;").unwrap();
    }

    #[test]
    fn intersection_unobserve_keeps_queued_records_for_take_records() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body style="margin:0">
                <div id="a" style="width:40px;height:10px"></div>
                <div id="b" style="width:40px;height:10px"></div>
                </body>"#,
            ),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.use_post_frame_intersections();
        rt.eval_script(
            r#"
            window.__seen = [];
            globalThis.__io = new IntersectionObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            });
            __io.observe(document.getElementById('a'));
            __io.observe(document.getElementById('b'));
            "#,
        )
        .unwrap();
        let _ = tick(&mut rt);
        // Both targets were sampled into the queued batch. IntersectionObserver
        // unobserve() removes only the registration; already queued records for
        // that target and the other target remain available to takeRecords().
        rt.eval_script(
            r#"
            __io.unobserve(document.getElementById('a'));
            window.__taken = __io.takeRecords().map(e => e.target.id).join(',');
            window.__empty = __io.takeRecords().length;
            "#,
        )
        .unwrap();
        let taken = rt.eval_script("window.__taken").unwrap();
        assert_eq!(
            rt.val_to_string(&taken),
            "a,b",
            "unobserve() must not drop already queued IntersectionObserver records"
        );
        let empty = rt.eval_script("window.__empty").unwrap();
        assert_eq!(rt.val_to_string(&empty), "0", "takeRecords() must clear the queue");
        assert_eq!(
            rt.view.observers.active.len(),
            1,
            "the observer still observes b"
        );
        assert!(!deliver_after_frame(&mut rt));
        assert!(rt.view.observers.delivery.is_empty());
        let seen = rt.eval_script("window.__seen.join(',')").unwrap();
        assert_eq!(
            rt.val_to_string(&seen),
            "",
            "records consumed by takeRecords() must not be delivered again"
        );
    }

    #[test]
    fn intersection_disconnect_inside_callback_keeps_records_without_delivery() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body style="margin:0">
                <div id="a" style="width:40px;height:10px"></div>
                <div id="b" style="width:40px;height:10px"></div>
                <div id="x" style="width:40px;height:10px"></div>
                </body>"#,
            ),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.eval_script(
            r#"
            window.__seen = [];
            window.__driverRuns = 0;
            globalThis.__io = null;
            window.__driver = new IntersectionObserver(() => {
                window.__driverRuns++;
                __io.disconnect();
            });
            __driver.observe(document.getElementById('x'));
            globalThis.__io = new IntersectionObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            });
            __io.observe(document.getElementById('a'));
            __io.observe(document.getElementById('b'));
            "#,
        )
        .unwrap();
        // The driver callback runs after both observers sampled their entries
        // at the same depth, and before __io's callback: disconnect() keeps
        // the queued records for takeRecords() without delivering them.
        let _ = tick(&mut rt);
        let driver_runs = rt.eval_script("window.__driverRuns").unwrap();
        assert_eq!(
            rt.val_to_string(&driver_runs),
            "1",
            "the driver callback must run before the disconnected observer"
        );
        let seen = rt.eval_script("window.__seen.join(',')").unwrap();
        assert_eq!(
            rt.val_to_string(&seen),
            "",
            "a callback disconnect after sampling must prevent automatic delivery"
        );
        assert!(rt.view.observers.delivery.is_empty());
        let taken = rt
            .eval_script("__io.takeRecords().map(e => e.target.id).join(',')")
            .unwrap();
        assert_eq!(
            rt.val_to_string(&taken),
            "a,b",
            "records sampled before the callback disconnect must survive for takeRecords()"
        );
        assert_eq!(
            rt.view.observers.active.len(),
            1,
            "the disconnected observer must leave layout updates"
        );
        let x = rt.doc.get_element_by_id("x").unwrap();
        let remaining_id = rt.view.observers.active[0];
        match &rt.heap[remaining_id.0].kind {
            ObjectKind::LayoutObserver(o) => {
                assert!(
                    o.targets.iter().any(|t| t.node == x),
                    "only the still-observing driver remains active"
                );
            }
            _ => panic!("observer object has wrong kind"),
        }
        assert!(!deliver_after_frame(&mut rt));
        assert!(rt.view.observers.delivery.is_empty());
    }

    #[test]
    fn intersection_queued_records_deliver_with_new_entries_after_observe() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body style="margin:0">
                <div id="a" style="width:40px;height:10px"></div>
                <div id="b" style="width:40px;height:10px"></div>
                </body>"#,
            ),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.use_post_frame_intersections();
        rt.eval_script(
            r#"
            window.__seen = [];
            globalThis.__io = new IntersectionObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            });
            __io.observe(document.getElementById('a'));
            "#,
        )
        .unwrap();
        let _ = tick(&mut rt);
        assert_eq!(rt.view.observers.delivery.len(), 1);
        // Removing the last target takes the observer out of layout updates
        // but keeps its queued record.
        rt.eval_script("__io.unobserve(document.getElementById('a'));")
            .unwrap();
        assert!(rt.view.observers.active.is_empty());
        assert!(rt.view.observers.delivery.is_empty());
        assert!(!deliver_after_frame(&mut rt));
        rt.eval_script("__io.observe(document.getElementById('b'));")
            .unwrap();
        assert_eq!(rt.view.observers.active.len(), 1);
        let _ = tick(&mut rt);
        assert!(deliver_after_frame(&mut rt));
        let seen = rt.eval_script("window.__seen.join(',')").unwrap();
        assert_eq!(
            rt.val_to_string(&seen),
            "a,b",
            "a queued record from before unobserve() must be delivered with the new target's entry"
        );

        // The same delivery happens after disconnect(): an already queued
        // record survives and joins a newly sampled entry after re-observing.
        rt.scroll_pos = (0.0, 100.0);
        rt.view_changed();
        let _ = tick(&mut rt);
        assert_eq!(rt.view.observers.delivery.len(), 1);
        rt.eval_script("__io.disconnect();").unwrap();
        assert!(rt.view.observers.active.is_empty());
        assert!(rt.view.observers.delivery.is_empty());
        rt.scroll_pos = (0.0, 0.0);
        rt.view_changed();
        rt.eval_script("__io.observe(document.getElementById('a'));")
            .unwrap();
        assert_eq!(rt.view.observers.active.len(), 1);
        let _ = tick(&mut rt);
        assert!(deliver_after_frame(&mut rt));
        let seen = rt.eval_script("window.__seen.join(',')").unwrap();
        assert_eq!(
            rt.val_to_string(&seen),
            "a,b,b,a",
            "a queued record from before disconnect() must be delivered with the new target's entry"
        );
        assert!(!deliver_after_frame(&mut rt));
        assert!(rt.view.observers.delivery.is_empty());
        assert!(!tick(&mut rt), "the queue must not be left scheduled");
    }

    #[test]
    fn resize_unobserve_drops_only_that_targets_pending_entries() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body style="margin:0">
                <div id="a" style="width:40px;height:10px"></div>
                <div id="b" style="width:40px;height:10px"></div>
                <div id="x" style="width:40px;height:10px"></div>
                </body>"#,
            ),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.eval_script(
            r#"
            window.__seen = [];
            globalThis.__driver = new ResizeObserver(() => {
                __ro.unobserve(document.getElementById('a'));
            });
            __driver.observe(document.getElementById('x'));
            globalThis.__ro = new ResizeObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            });
            __ro.observe(document.getElementById('a'));
            __ro.observe(document.getElementById('b'));
            "#,
        )
        .unwrap();
        // The driver callback runs after both observers have sampled their
        // entries but before __ro's callback: unobserve(a) drops only a's
        // already-sampled active entry, leaving b's entry to deliver. A hidden
        // page lifts the frame budget so the second callback is not deferred.
        rt.page_visible = false;
        let _ = tick_with_budget(&mut rt, None);
        let seen = rt.eval_script("window.__seen.join(',')").unwrap();
        assert_eq!(
            rt.val_to_string(&seen),
            "b",
            "only the still-observed target may deliver"
        );
    }

    #[test]
    fn resize_disconnect_clears_pending_entries_and_observations_without_callbacks() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body style="margin:0">
                <div id="a" style="width:40px;height:10px"></div>
                <div id="b" style="width:40px;height:10px"></div>
                <div id="x" style="width:40px;height:10px"></div>
                </body>"#,
            ),
            ferrum_net::Url::parse("https://example.test/").unwrap(),
            ferrum_net::HttpClient::new(),
        );
        rt.viewport_size = (400.0, 300.0);
        publish_layout(&mut rt);
        rt.eval_script(
            r#"
            window.__seen = [];
            globalThis.__driver = new ResizeObserver(() => {
                __ro.disconnect();
            });
            __driver.observe(document.getElementById('x'));
            globalThis.__ro = new ResizeObserver(es => {
                for (const e of es) window.__seen.push(e.target.id);
            });
            __ro.observe(document.getElementById('a'));
            __ro.observe(document.getElementById('b'));
            "#,
        )
        .unwrap();
        let a = rt.doc.get_element_by_id("a").unwrap();
        let ro_id = rt
            .view
            .observers
            .active
            .iter()
            .copied()
            .find(|id| {
                matches!(&rt.heap[id.0].kind, ObjectKind::LayoutObserver(o)
                    if o.targets.iter().any(|t| t.node == a))
            })
            .expect("the second ResizeObserver must be active");
        // The driver callback runs after __ro sampled a and b but before its
        // callback: disconnect() drops its targets and already-sampled active
        // entries, so the callback never runs.
        rt.page_visible = false;
        let _ = tick_with_budget(&mut rt, None);
        let seen = rt.eval_script("window.__seen.join(',')").unwrap();
        assert_eq!(rt.val_to_string(&seen), "");
        assert!(!rt.view.observers.active.contains(&ro_id));
        assert_eq!(rt.view.observers.active.len(), 1);
        assert!(rt.view.observers.delivery.is_empty());
        match &rt.heap[ro_id.0].kind {
            ObjectKind::LayoutObserver(o) => {
                assert!(o.targets.is_empty());
                assert!(o.pending.is_empty());
                assert!(!o.queued);
            }
            _ => panic!("observer object has wrong kind"),
        }
    }
}
