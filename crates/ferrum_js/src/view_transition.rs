//! Same-document View Transitions (`document.startViewTransition`).
//!
//! Old/new snapshots are real rasterized crops of the rendered viewport. The
//! generated `::view-transition*` pseudo-tree styles are resolved from the UA
//! and author stylesheets; painting cross-fades and transforms those snapshots
//! on top of the live page until the transition finishes or is skipped.
use crate::value::{ObjectKind, PromiseState, ReactionTarget};
use crate::web_apis::unwrap_dom_node;
use crate::{JsRuntime, JsVal, ObjId};
use ferrum_css::matrix::Affine;
use ferrum_css::style::ComputedStyle;
use ferrum_css::{Display, MediaViewport, UnitContext};
use ferrum_html::{NodeId, NodeKind};
use ferrum_image::RgbaImage;
use ferrum_layout::{paint_webpage, paint_webpage_filtered, PaintWebpageParams, Rect};
use ferrum_render::Painter;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

#[derive(Clone)]
struct Participant {
    rect: Rect,
    image_rect: Rect,
    image: Arc<RgbaImage>,
}

struct Captured {
    participants: HashMap<String, Participant>,
    order: Vec<String>,
    named_nodes: HashSet<NodeId>,
    duplicate: bool,
}

impl Captured {
    fn empty() -> Self {
        Self {
            participants: HashMap::new(),
            order: Vec::new(),
            named_nodes: HashSet::new(),
            duplicate: false,
        }
    }
}

fn ordered_participant_names(old: &Captured, new: &Captured) -> Vec<String> {
    let mut out = Vec::with_capacity(old.order.len() + new.order.len());
    let mut seen: HashSet<&str> = HashSet::new();
    if old.participants.contains_key("root") || new.participants.contains_key("root") {
        out.push("root".to_owned());
        seen.insert("root");
    }
    for name in &new.order {
        if name != "root" && seen.insert(name.as_str()) {
            out.push(name.clone());
        }
    }
    for name in &old.order {
        if name != "root" && seen.insert(name.as_str()) {
            out.push(name.clone());
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    PendingUpdate,
    WaitingAsync,
    Animating,
}

struct Transition {
    update_cb: Option<ObjId>,
    update_done: ObjId,
    ready: ObjId,
    finished: ObjId,
    types: ObjId,
    old: Captured,
    new: Option<Captured>,
    styles: Option<ferrum_css::ViewTransitionStyles>,
    phase: Phase,
    skipped: bool,
    visuals: bool,
    start_ms: f64,
    duration_ms: f64,
    viewport: (f32, f32),
    waiting_promise: Option<ObjId>,
}

#[derive(Default)]
pub(crate) struct State {
    transitions: HashMap<ObjId, Transition>,
    pending_steps: VecDeque<ObjId>,
    type_sets: HashMap<ObjId, Vec<String>>,
    /// A transition overlay was (or is) visible; the next host paint must be
    /// a full repaint so no stale overlay pixels remain after it ends.
    full_paint_pending: bool,
}

impl State {
    pub(crate) fn busy(&self) -> bool {
        !self.transitions.is_empty() || !self.pending_steps.is_empty()
    }

    pub(crate) fn roots(&self) -> Vec<ObjId> {
        let mut out = Vec::new();
        for (&id, t) in &self.transitions {
            out.push(id);
            if let Some(cb) = t.update_cb {
                out.push(cb);
            }
            out.push(t.update_done);
            out.push(t.ready);
            out.push(t.finished);
            out.push(t.types);
            if let Some(p) = t.waiting_promise {
                out.push(p);
            }
        }
        out.extend(self.pending_steps.iter().copied());
        out.extend(self.type_sets.keys().copied());
        out
    }

    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &crate::value::HeapArena) {
        let live = |id: ObjId| heap.get(id.0).is_some_and(|o| o.realm == realm);
        self.transitions.retain(|&id, t| {
            !live(id) && t.waiting_promise.is_none_or(|p| !live(p))
        });
        self.pending_steps.retain(|&id| !live(id));
        self.type_sets.retain(|&id, _| !live(id));
    }
}

fn rgba_from_u32(px: u32) -> [u8; 4] {
    [
        ((px >> 16) & 0xFF) as u8,
        ((px >> 8) & 0xFF) as u8,
        (px & 0xFF) as u8,
        ((px >> 24) & 0xFF) as u8,
    ]
}

fn crop_painter(painter: &Painter, rect: Rect) -> Option<ParticipantImage> {
    let x0 = rect.x.floor().max(0.0) as i32;
    let y0 = rect.y.floor().max(0.0) as i32;
    let x1 = (rect.x + rect.width).ceil().min(painter.width as f32) as i32;
    let y1 = (rect.y + rect.height).ceil().min(painter.height as f32) as i32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let width = (x1 - x0) as u32;
    let height = (y1 - y0) as u32;
    let mut image = RgbaImage::new(width, height);
    let stride = painter.width as usize;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let px = painter.pixels[(y0 as usize + y) * stride + (x0 as usize + x)];
            let [r, g, b, a] = rgba_from_u32(px);
            let i = (y * width as usize + x) * 4;
            image.data[i] = r;
            image.data[i + 1] = g;
            image.data[i + 2] = b;
            image.data[i + 3] = a;
        }
    }
    Some(ParticipantImage {
        rect: Rect {
            x: x0 as f32,
            y: y0 as f32,
            width: width as f32,
            height: height as f32,
        },
        image: Arc::new(image),
    })
}

struct ParticipantImage {
    rect: Rect,
    image: Arc<RgbaImage>,
}

fn full_viewport_image(painter: &Painter) -> Arc<RgbaImage> {
    let mut image = RgbaImage::new(painter.width, painter.height);
    for (i, &px) in painter.pixels.iter().enumerate() {
        let [r, g, b, a] = rgba_from_u32(px);
        image.data[i * 4] = r;
        image.data[i * 4 + 1] = g;
        image.data[i * 4 + 2] = b;
        image.data[i * 4 + 3] = a;
    }
    Arc::new(image)
}

fn resolve_transition_name(rt: &JsRuntime, node: NodeId, raw: &str) -> Option<String> {
    if raw.eq_ignore_ascii_case("none") || raw.is_empty() {
        return None;
    }
    if raw.eq_ignore_ascii_case("auto") {
        let el = rt.doc.as_element(node)?;
        let id = el.get_attr("id")?.trim();
        if id.is_empty() || id.eq_ignore_ascii_case("none") {
            return None;
        }
        return Some(id.to_owned());
    }
    Some(raw.to_owned())
}

fn is_ancestor(rt: &JsRuntime, ancestor: NodeId, mut node: NodeId) -> bool {
    let mut steps = 0usize;
    while let Some(parent) = rt.doc.nodes.get(node.0).and_then(|n| n.parent) {
        if parent == ancestor {
            return true;
        }
        node = parent;
        steps += 1;
        if steps > 512 {
            break;
        }
    }
    false
}

fn ink_overflow_rect(painter: &Painter, border: Rect) -> Rect {
    let w = painter.width as i32;
    let h = painter.height as i32;
    let mut x0 = border.x.floor().clamp(0.0, w as f32) as i32;
    let mut y0 = border.y.floor().clamp(0.0, h as f32) as i32;
    let mut x1 = border.right().ceil().clamp(0.0, w as f32) as i32;
    let mut y1 = border.bottom().ceil().clamp(0.0, h as f32) as i32;
    let stride = painter.width as usize;
    for y in 0..h as usize {
        let row = &painter.pixels[y * stride..(y + 1) * stride];
        let mut first = None;
        let mut last = 0usize;
        for (x, &px) in row.iter().enumerate() {
            if (px >> 24) != 0 {
                if first.is_none() {
                    first = Some(x);
                }
                last = x;
            }
        }
        if let Some(fx) = first {
            let yi = y as i32;
            x0 = x0.min(fx as i32);
            x1 = x1.max(last as i32 + 1);
            y0 = y0.min(yi);
            y1 = y1.max(yi + 1);
        }
    }
    Rect {
        x: x0 as f32,
        y: y0 as f32,
        width: (x1 - x0).max(0) as f32,
        height: (y1 - y0).max(0) as f32,
    }
}

fn capture(rt: &mut JsRuntime) -> Captured {
    let (vw, vh) = rt.viewport_size;
    if !(vw.is_finite() && vh.is_finite()) || vw < 1.0 || vh < 1.0 {
        return Captured::empty();
    }
    let w = vw.round().clamp(1.0, 8192.0) as u32;
    let h = vh.round().clamp(1.0, 8192.0) as u32;
    if u64::from(w) * u64::from(h) > 16_000_000 {
        return Captured::empty();
    }
    let Some(tree) = rt.layout_with_pending_paint_styles() else {
        return Captured::empty();
    };
    let scroll = rt.realms.scroll_pos_for(0, rt.scroll_pos);
    let mut svg_cache = HashMap::new();
    let axes = ferrum_layout::ScrollAxes {
        x: &rt.view.offsets_x,
        y: &rt.view.offsets,
    };
    let animation_time_ms = rt.now_ms();
    let document_element = rt.doc.document_element();
    let root_is_named_root = document_element
        .and_then(|id| {
            let st = rt.view.styles.get(&id)?;
            if matches!(st.display, Display::None | Display::Contents) {
                return None;
            }
            resolve_transition_name(rt, id, st.view_transition_name.as_deref()?)
        })
        .is_some_and(|name| name == "root");
    let mut raw: Vec<(String, NodeId)> = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    if root_is_named_root {
        counts.insert("root".to_owned(), 1);
    }
    let root_doc = rt.doc.root();
    for (&node, style) in rt.view.styles.iter() {
        if rt.doc.nodes.get(node.0).is_none_or(|n| n.owner_doc != root_doc) {
            continue;
        }
        if matches!(style.display, Display::None | Display::Contents) {
            continue;
        }
        let Some(raw_name) = style.view_transition_name.as_deref() else {
            continue;
        };
        let Some(name) = resolve_transition_name(rt, node, raw_name) else {
            continue;
        };
        if Some(node) == document_element && name == "root" {
            continue;
        }
        *counts.entry(name.clone()).or_insert(0) += 1;
        raw.push((name, node));
    }
    let duplicate = counts.values().any(|&count| count > 1);
    let named_nodes: HashSet<NodeId> = raw
        .iter()
        .map(|(_, node)| *node)
        .collect();

    let mut painter = Painter::new(w, h);
    painter.clear([255, 255, 255, 255]);
    if root_is_named_root {
        let params = PaintWebpageParams {
            doc: &rt.doc,
            layout: &tree,
            styles: &rt.view.styles,
            images: &rt.images,
            frame_surfaces: (!rt.frame_surfaces.is_empty()).then_some(&rt.frame_surfaces),
            svg_cache: &mut svg_cache,
            viewport_rect: Rect {
                x: 0.0,
                y: 0.0,
                width: vw,
                height: vh,
            },
            scroll_x: scroll.0,
            scroll_y: scroll.1,
            zoom: 1.0,
            animation_time_ms,
            focused_node: None,
            caret_visible: false,
            caret_rect: None,
            search_matches: &[],
            active_match_idx: None,
            selection_rects: &[],
            inspected_node: None,
            elem_scroll_y: Some(&axes),
        };
        if named_nodes.is_empty() {
            paint_webpage(&mut painter, &mut rt.fonts, params);
        } else {
            paint_webpage_filtered(&mut painter, &mut rt.fonts, params, &named_nodes, None);
        }
    }
    let mut participants = HashMap::new();
    let mut order = Vec::with_capacity(raw.len() + usize::from(root_is_named_root));
    if root_is_named_root {
        let root_image = full_viewport_image(&painter);
        let root_rect = Rect {
            x: 0.0,
            y: 0.0,
            width: w as f32,
            height: h as f32,
        };
        participants.insert(
            "root".to_owned(),
            Participant {
                rect: root_rect,
                image_rect: root_rect,
                image: root_image,
            },
        );
        order.push("root".to_owned());
    }
    let paint_orders = tree.paint_order_map(&named_nodes);
    raw.sort_by(|(na, ida), (nb, idb)| {
        let oa = if root_is_named_root && na == "root" {
            0
        } else {
            paint_orders.get(ida).copied().unwrap_or(usize::MAX)
        };
        let ob = if root_is_named_root && nb == "root" {
            0
        } else {
            paint_orders.get(idb).copied().unwrap_or(usize::MAX)
        };
        (oa, na.as_str()).cmp(&(ob, nb.as_str()))
    });
    for (name, node) in raw {
        if root_is_named_root && name == "root" {
            continue;
        }
        let Some(border) = tree.node_border_box_in_viewport(
            node,
            scroll.0,
            scroll.1,
            Some(&axes),
        ) else {
            continue;
        };
        let other_named: HashSet<NodeId> = named_nodes
            .iter()
            .copied()
            .filter(|&id| id != node && !is_ancestor(rt, id, node))
            .collect();
        let image = if let Some(mut node_painter) = Painter::transparent(w, h) {
            let params = PaintWebpageParams {
                doc: &rt.doc,
                layout: &tree,
                styles: &rt.view.styles,
                images: &rt.images,
                frame_surfaces: (!rt.frame_surfaces.is_empty()).then_some(&rt.frame_surfaces),
                svg_cache: &mut svg_cache,
                viewport_rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: vw,
                    height: vh,
                },
                scroll_x: scroll.0,
                scroll_y: scroll.1,
                zoom: 1.0,
                animation_time_ms,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: Some(&axes),
            };
            paint_webpage_filtered(
                &mut node_painter,
                &mut rt.fonts,
                params,
                &other_named,
                Some(node),
            );
            let capture_rect = ink_overflow_rect(&node_painter, border);
            crop_painter(&node_painter, capture_rect)
        } else {
            crop_painter(&painter, border)
        };
        let Some(image) = image else {
            continue;
        };
        if !participants.contains_key(&name) {
            order.push(name.clone());
            participants.insert(
                name,
                Participant {
                    rect: border,
                    image_rect: image.rect,
                    image: image.image,
                },
            );
        }
    }
    Captured {
        participants,
        order,
        named_nodes,
        duplicate,
    }
}

fn transition_duration_ms(styles: &ferrum_css::ViewTransitionStyles) -> f64 {
    let mut max = 0.0f64;
    let mut consider = |style: &ComputedStyle| {
        let Some(motion) = style.motion.as_deref() else {
            return;
        };
        for spec in motion.animations().iter() {
            let end = spec.timing.end();
            let value = if end.is_finite() {
                end
            } else {
                spec.timing.duration
            };
            if value > max {
                max = value;
            }
        }
    };
    consider(&styles.root);
    for group in styles.groups.values() {
        consider(&group.group);
        consider(&group.image_pair);
        consider(&group.old);
        consider(&group.new);
    }
    max.clamp(0.0, 60_000.0)
}

fn sample_pseudo(
    style: &ComputedStyle,
    keyframes: &HashMap<String, Arc<[ferrum_css::motion::Frame]>>,
    elapsed_ms: f64,
    viewport: (f32, f32),
) -> ComputedStyle {
    let mut out = style.clone();
    let Some(motion) = style.motion.as_deref() else {
        return out;
    };
    let specs = motion.animations();
    for spec in specs.iter() {
        if spec.paused || spec.name.eq_ignore_ascii_case("none") || spec.name.is_empty() {
            continue;
        }
        let Some(frames) = keyframes.get(&spec.name) else {
            continue;
        };
        let mut timing = spec.timing.clone();
        let easing = std::mem::replace(&mut timing.easing, "linear".into());
        let Some((progress, _)) = timing.sample(elapsed_ms) else {
            continue;
        };
        let ctx = UnitContext {
            font_size: out.font_size,
            root_font_size: 16.0,
            viewport_w: viewport.0,
            viewport_h: viewport.1,
            container: None,
        };
        for (key, val) in
            ferrum_css::motion::sample(&frames[..], progress, &out, ctx, Some(easing.as_str()))
        {
            val.apply(&key, &mut out);
        }
    }
    out
}

fn group_progress(style: &ComputedStyle, elapsed_ms: f64) -> f64 {
    let Some(motion) = style.motion.as_deref() else {
        return 1.0;
    };
    let specs = motion.animations();
    let Some(spec) = specs.first() else {
        return 1.0;
    };
    spec.timing
        .sample(elapsed_ms)
        .map(|(progress, _)| progress)
        .unwrap_or(1.0)
}

fn transforms_affine(style: &ComputedStyle, width: f32, height: f32) -> Affine {
    if !style.transforms.active() {
        return Affine::IDENTITY;
    }
    let (px, py) = style.transforms.pivot(width, height);
    let matrix = style.transforms.resolve(width, height);
    let pre = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: -px,
        f: -py,
    };
    let post = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: px,
        f: py,
    };
    post * matrix * pre
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    let t = t.clamp(0.0, 1.0);
    Rect {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
        width: (a.width + (b.width - a.width) * t).max(0.0),
        height: (a.height + (b.height - a.height) * t).max(0.0),
    }
}

fn draw_snapshot(
    painter: &mut Painter,
    vp_rect: Rect,
    scale: f32,
    image: &RgbaImage,
    dest: Rect,
    local: Affine,
    opacity: f32,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.001
        || dest.width <= 0.0
        || dest.height <= 0.0
        || image.width == 0
        || image.height == 0
    {
        return;
    }
    let scale = scale.max(0.05);
    if local == Affine::IDENTITY {
        let px = vp_rect.x + dest.x * scale;
        let py = vp_rect.y + dest.y * scale;
        painter.draw_rgba_buffer_with_opacity(
            px,
            py,
            dest.width * scale,
            dest.height * scale,
            [0.0; 4],
            &image.data,
            image.width,
            image.height,
            false,
            opacity,
        );
        return;
    }
    let translate = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: dest.x,
        f: dest.y,
    };
    let affine = translate * local;
    let Some(inv) = affine.inverse() else {
        return;
    };
    let corners = [
        affine.point(0.0, 0.0),
        affine.point(dest.width, 0.0),
        affine.point(dest.width, dest.height),
        affine.point(0.0, dest.height),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let px = vp_rect.x + cx * scale;
        let py = vp_rect.y + cy * scale;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    let x0 = min_x.floor().max(0.0) as i32;
    let y0 = min_y.floor().max(0.0) as i32;
    let x1 = max_x.ceil().min(painter.width as f32) as i32;
    let y1 = max_y.ceil().min(painter.height as f32) as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let iw = image.width as f32;
    let ih = image.height as f32;
    for py in y0..y1 {
        for px in x0..x1 {
            let vx = (px as f32 + 0.5 - vp_rect.x) / scale;
            let vy = (py as f32 + 0.5 - vp_rect.y) / scale;
            let (lx, ly) = inv.point(vx, vy);
            if lx < 0.0 || ly < 0.0 || lx > dest.width || ly > dest.height {
                continue;
            }
            let u = ((lx / dest.width * iw).floor() as i32).clamp(0, image.width as i32 - 1)
                as usize;
            let v = ((ly / dest.height * ih).floor() as i32).clamp(0, image.height as i32 - 1)
                as usize;
            let idx = (v * image.width as usize + u) * 4;
            let data = &image.data;
            let alpha = (data[idx + 3] as f32 * opacity).round() as u8;
            if alpha == 0 {
                continue;
            }
            painter.blend_px(px, py, data[idx], data[idx + 1], data[idx + 2], alpha);
        }
    }
}

struct SnapshotSample<'a> {
    image: &'a RgbaImage,
    offset_x: f32,
    offset_y: f32,
    draw_w: f32,
    draw_h: f32,
    inv: Affine,
    opacity: f32,
}

fn prepare_snapshot_sample<'a>(
    vp_rect: Rect,
    scale: f32,
    image: &'a RgbaImage,
    base_rect: Rect,
    dest: Rect,
    local: Affine,
    opacity: f32,
) -> Option<(SnapshotSample<'a>, [f32; 4])> {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.001
        || dest.width <= 0.0
        || dest.height <= 0.0
        || image.width == 0
        || image.height == 0
    {
        return None;
    }
    let scale = scale.max(0.05);
    let translate = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: base_rect.x,
        f: base_rect.y,
    };
    let affine = translate * local;
    let inv = affine.inverse()?;
    let ox = dest.x - base_rect.x;
    let oy = dest.y - base_rect.y;
    let corners = [
        affine.point(ox, oy),
        affine.point(ox + dest.width, oy),
        affine.point(ox + dest.width, oy + dest.height),
        affine.point(ox, oy + dest.height),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let px = vp_rect.x + cx * scale;
        let py = vp_rect.y + cy * scale;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Some((
        SnapshotSample {
            image,
            offset_x: ox,
            offset_y: oy,
            draw_w: dest.width,
            draw_h: dest.height,
            inv,
            opacity,
        },
        [min_x, min_y, max_x, max_y],
    ))
}

fn sample_premul(sample: &SnapshotSample<'_>, vx: f32, vy: f32) -> (f32, f32, f32, f32) {
    let (gx, gy) = sample.inv.point(vx, vy);
    let lx = gx - sample.offset_x;
    let ly = gy - sample.offset_y;
    if lx < 0.0 || ly < 0.0 || lx > sample.draw_w || ly > sample.draw_h {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let iw = sample.image.width as f32;
    let ih = sample.image.height as f32;
    let u = ((lx / sample.draw_w * iw).floor() as i32)
        .clamp(0, sample.image.width as i32 - 1) as usize;
    let v = ((ly / sample.draw_h * ih).floor() as i32)
        .clamp(0, sample.image.height as i32 - 1) as usize;
    let idx = (v * sample.image.width as usize + u) * 4;
    let data = &sample.image.data;
    let a = (data[idx + 3] as f32 / 255.0) * sample.opacity;
    (
        (data[idx] as f32 / 255.0) * a,
        (data[idx + 1] as f32 / 255.0) * a,
        (data[idx + 2] as f32 / 255.0) * a,
        a,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_image_pair_cross_fade(
    painter: &mut Painter,
    vp_rect: Rect,
    scale: f32,
    base_rect: Rect,
    old: Option<(&RgbaImage, Rect, Affine, f32)>,
    new: Option<(&RgbaImage, Rect, Affine, f32)>,
    pair_alpha: f32,
) {
    let pair_alpha = pair_alpha.clamp(0.0, 1.0);
    if pair_alpha <= 0.001 {
        return;
    }
    let old_prepared = old.and_then(|(img, dest, local, alpha)| {
        prepare_snapshot_sample(vp_rect, scale, img, base_rect, dest, local, alpha)
    });
    let new_prepared = new.and_then(|(img, dest, local, alpha)| {
        prepare_snapshot_sample(vp_rect, scale, img, base_rect, dest, local, alpha)
    });
    let (Some((old_s, old_b)), Some((new_s, new_b))) = (old_prepared, new_prepared) else {
        if let Some((img, dest, local, alpha)) = old {
            let shift = Affine {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: dest.x - base_rect.x,
                f: dest.y - base_rect.y,
            };
            draw_snapshot(
                painter,
                vp_rect,
                scale,
                img,
                Rect {
                    x: base_rect.x,
                    y: base_rect.y,
                    width: dest.width,
                    height: dest.height,
                },
                local * shift,
                pair_alpha * alpha,
            );
        }
        if let Some((img, dest, local, alpha)) = new {
            let shift = Affine {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: dest.x - base_rect.x,
                f: dest.y - base_rect.y,
            };
            draw_snapshot(
                painter,
                vp_rect,
                scale,
                img,
                Rect {
                    x: base_rect.x,
                    y: base_rect.y,
                    width: dest.width,
                    height: dest.height,
                },
                local * shift,
                pair_alpha * alpha,
            );
        }
        return;
    };
    let scale = scale.max(0.05);
    let min_x = old_b[0].min(new_b[0]).max(vp_rect.x);
    let min_y = old_b[1].min(new_b[1]).max(vp_rect.y);
    let max_x = old_b[2].max(new_b[2]).min(vp_rect.right());
    let max_y = old_b[3].max(new_b[3]).min(vp_rect.bottom());
    let x0 = min_x.floor().max(0.0) as i32;
    let y0 = min_y.floor().max(0.0) as i32;
    let x1 = max_x.ceil().min(painter.width as f32) as i32;
    let y1 = max_y.ceil().min(painter.height as f32) as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    // Isolated image-pair cross-fade: combine old and new using clamped
    // premultiplied plus-lighter, then source-over the pair onto the page.
    for py in y0..y1 {
        let vy = (py as f32 + 0.5 - vp_rect.y) / scale;
        for px in x0..x1 {
            let vx = (px as f32 + 0.5 - vp_rect.x) / scale;
            let (or, og, ob, oa) = sample_premul(&old_s, vx, vy);
            let (nr, ng, nb, na) = sample_premul(&new_s, vx, vy);
            let out_a = (oa + na).min(1.0);
            if out_a <= 1e-4 {
                continue;
            }
            let final_a = (out_a * pair_alpha * 255.0).round() as u8;
            if final_a == 0 {
                continue;
            }
            let out_r = ((or + nr).min(1.0) / out_a).clamp(0.0, 1.0);
            let out_g = ((og + ng).min(1.0) / out_a).clamp(0.0, 1.0);
            let out_b = ((ob + nb).min(1.0) / out_a).clamp(0.0, 1.0);
            painter.blend_px(
                px,
                py,
                (out_r * 255.0).round() as u8,
                (out_g * 255.0).round() as u8,
                (out_b * 255.0).round() as u8,
                final_a,
            );
        }
    }
}

fn paint_transition(
    painter: &mut Painter,
    vp_rect: Rect,
    scale: f32,
    t: &Transition,
    now_ms: f64,
) {
    let Some(styles) = &t.styles else {
        return;
    };
    let Some(new) = &t.new else {
        return;
    };
    let old = &t.old;
    let elapsed = (now_ms - t.start_ms).max(0.0);
    let keyframes = &styles.keyframes;
    let root_style = sample_pseudo(&styles.root, keyframes, elapsed, t.viewport);
    if root_style.display == Display::None {
        return;
    }
    let root_alpha = root_style.opacity.clamp(0.0, 1.0);
    let bg = root_style.background_color.to_rgba_array();
    if bg[3] > 0 && root_alpha > 0.001 {
        let a = (bg[3] as f32 * root_alpha).round() as u8;
        painter.fill_rect(
            vp_rect.x,
            vp_rect.y,
            vp_rect.width,
            vp_rect.height,
            [bg[0], bg[1], bg[2], a],
        );
    }
    let names = ordered_participant_names(old, new);
    for name in names {
        let old_p = old.participants.get(&name);
        let new_p = new.participants.get(&name);
        let Some(pseudo) = styles.groups.get(&name) else {
            continue;
        };
        let old_rect = old_p.map(|p| p.rect);
        let new_rect = new_p.map(|p| p.rect);
        let base_rect = match (old_rect, new_rect) {
            (Some(o), Some(n)) => {
                let progress = group_progress(&pseudo.group, elapsed);
                lerp_rect(o, n, progress as f32)
            }
            (Some(o), None) => o,
            (None, Some(n)) => n,
            (None, None) => continue,
        };
        if base_rect.width <= 0.0 || base_rect.height <= 0.0 {
            continue;
        }
        let group_style = sample_pseudo(&pseudo.group, keyframes, elapsed, t.viewport);
        let pair_style = sample_pseudo(&pseudo.image_pair, keyframes, elapsed, t.viewport);
        if group_style.display == Display::None || pair_style.display == Display::None {
            continue;
        }
        let old_style = sample_pseudo(&pseudo.old, keyframes, elapsed, t.viewport);
        let new_style = sample_pseudo(&pseudo.new, keyframes, elapsed, t.viewport);
        let group_m = transforms_affine(&group_style, base_rect.width, base_rect.height);
        let pair_m = transforms_affine(&pair_style, base_rect.width, base_rect.height);
        let group_alpha = root_alpha
            * group_style.opacity.clamp(0.0, 1.0)
            * pair_style.opacity.clamp(0.0, 1.0);
        let mapped_dest = |p: &Participant| {
            let sx = base_rect.width / p.rect.width.max(0.001);
            let sy = base_rect.height / p.rect.height.max(0.001);
            Rect {
                x: base_rect.x + (p.image_rect.x - p.rect.x) * sx,
                y: base_rect.y + (p.image_rect.y - p.rect.y) * sy,
                width: p.image_rect.width * sx,
                height: p.image_rect.height * sy,
            }
        };
        let old_layer = old_p
            .filter(|_| old_style.display != Display::None && !old_style.visibility_hidden)
            .map(|p| {
                let old_m = transforms_affine(&old_style, base_rect.width, base_rect.height);
                (
                    p.image.as_ref(),
                    mapped_dest(p),
                    group_m * pair_m * old_m,
                    old_style.opacity.clamp(0.0, 1.0),
                )
            });
        let new_layer = new_p
            .filter(|_| new_style.display != Display::None && !new_style.visibility_hidden)
            .map(|p| {
                let new_m = transforms_affine(&new_style, base_rect.width, base_rect.height);
                (
                    p.image.as_ref(),
                    mapped_dest(p),
                    group_m * pair_m * new_m,
                    new_style.opacity.clamp(0.0, 1.0),
                )
            });
        draw_image_pair_cross_fade(
            painter,
            vp_rect,
            scale,
            base_rect,
            old_layer,
            new_layer,
            group_alpha,
        );
    }
}

impl JsRuntime {
    pub fn has_active_view_transition(&self) -> bool {
        self.view_transition.transitions.values().any(|t| {
            t.phase == Phase::Animating && t.visuals && !t.skipped
        })
    }

    /// True while a view-transition overlay is visible or until the next host
    /// paint has cleared the area it covered.
    pub fn view_transition_needs_full_paint(&self) -> bool {
        self.has_active_view_transition() || self.view_transition.full_paint_pending
    }

    pub fn clear_view_transition_full_paint(&mut self) {
        self.view_transition.full_paint_pending = false;
    }

    /// Returns DOM nodes participating in an active animating view transition
    /// (excluding the root element when it holds the implicit `root` name) so
    /// the host suppresses their live paint while the transition overlay runs.
    pub fn view_transition_suppressed_nodes(&self) -> HashSet<NodeId> {
        let mut out = HashSet::new();
        for t in self.view_transition.transitions.values() {
            if t.phase != Phase::Animating || !t.visuals || t.skipped {
                continue;
            }
            if let Some(new) = &t.new {
                out.extend(new.named_nodes.iter().copied());
            }
        }
        out
    }

    /// Paints the active view-transition overlay above the already painted
    /// page. `vp_rect` is the webpage viewport in painter pixels.
    pub fn paint_view_transition(&self, painter: &mut Painter, vp_rect: Rect, scale: f32) {
        if self.view_transition.transitions.is_empty() {
            return;
        }
        let now = self.now_ms();
        painter.push_clip(vp_rect.x, vp_rect.y, vp_rect.width, vp_rect.height);
        for t in self.view_transition.transitions.values() {
            if t.phase != Phase::Animating || !t.visuals || t.skipped {
                continue;
            }
            paint_transition(painter, vp_rect, scale, t, now);
        }
        painter.pop_clip();
    }
}

fn abort_error(rt: &mut JsRuntime) -> JsVal {
    crate::errors::dom(rt, "AbortError", "View transition was skipped", None)
}

fn invalid_state_error(rt: &mut JsRuntime, message: &str) -> JsVal {
    crate::errors::dom(rt, "InvalidStateError", message, None)
}

fn create_type_set(rt: &mut JsRuntime) -> ObjId {
    let proto = rt
        .dom_interfaces
        .get("ViewTransitionTypeSet")
        .copied()
        .unwrap_or(rt.object_proto);
    let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    if rt.view_transition.type_sets.len() >= 64
        && let Some(oldest) = rt.view_transition.type_sets.keys().next().copied()
    {
        rt.view_transition.type_sets.remove(&oldest);
    }
    rt.view_transition.type_sets.entry(obj).or_default();
    obj
}

fn start_view_transition(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(doc_node) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if !matches!(
        rt.doc.nodes.get(doc_node.0).map(|n| &n.kind),
        Some(NodeKind::Document)
    ) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    let update_cb = match args.first() {
        None | Some(JsVal::Undefined) | Some(JsVal::Null) => None,
        Some(JsVal::Object(id)) if rt.is_callable(*id) => Some(*id),
        Some(_) => {
            return Err(rt.throw_str(
                "TypeError: startViewTransition callback must be a function",
            ));
        }
    };
    // Starting a new transition skips any previous one.
    rt.view_transition.full_paint_pending = true;
    let existing: Vec<ObjId> = rt.view_transition.transitions.keys().copied().collect();
    for id in existing {
        skip_transition_by_id(rt, id);
    }
    let update_done = rt.create_promise(PromiseState::Pending);
    let ready = rt.create_promise(PromiseState::Pending);
    let finished = rt.create_promise(PromiseState::Pending);
    let types = create_type_set(rt);
    let viewport = (
        rt.viewport_size.0.max(1.0),
        rt.viewport_size.1.max(1.0),
    );
    rt.view.invalidate();
    rt.flush_for_observers();
    let old = capture(rt);
    let proto = rt.dom_interfaces["ViewTransition"];
    let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.set_hidden(obj, "@@vt_update_done", JsVal::Object(update_done));
    rt.set_hidden(obj, "@@vt_ready", JsVal::Object(ready));
    rt.set_hidden(obj, "@@vt_finished", JsVal::Object(finished));
    rt.set_hidden(obj, "@@vt_types", JsVal::Object(types));
    let transition = Transition {
        update_cb,
        update_done,
        ready,
        finished,
        types,
        old,
        new: None,
        styles: None,
        phase: Phase::PendingUpdate,
        skipped: false,
        visuals: false,
        start_ms: 0.0,
        duration_ms: 0.0,
        viewport,
        waiting_promise: None,
    };
    rt.view_transition.transitions.insert(obj, transition);
    rt.view_transition.pending_steps.push_back(obj);
    let cb = rt.alloc_native_fn("runViewTransitionUpdate", run_update_callback);
    rt.enqueue_callback_microtask(cb);
    Ok(JsVal::Object(obj))
}

fn run_update_callback(
    rt: &mut JsRuntime,
    _: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let mut id = None;
    while let Some(next) = rt.view_transition.pending_steps.pop_front() {
        if rt
            .view_transition
            .transitions
            .get(&next)
            .is_some_and(|t| t.phase == Phase::PendingUpdate)
        {
            id = Some(next);
            break;
        }
    }
    let Some(id) = id else {
        return Ok(JsVal::Undefined);
    };
    let cb = {
        let Some(t) = rt.view_transition.transitions.get_mut(&id) else {
            return Ok(JsVal::Undefined);
        };
        t.phase = Phase::WaitingAsync;
        t.update_cb.take()
    };
    let result = if let Some(cb) = cb {
        rt.call_function(cb, JsVal::Undefined, &[])
    } else {
        Ok(JsVal::Undefined)
    };
    let result = match result {
        Ok(value @ JsVal::Object(_)) => match rt.promise_resolve_checked(value) {
            Ok(pid) => {
                let state = match &rt.heap[pid.0].kind {
                    ObjectKind::Promise(p) => match &p.state {
                        PromiseState::Fulfilled(v) => Some(Ok(v.clone())),
                        PromiseState::Rejected(e) => Some(Err(e.clone())),
                        PromiseState::Pending => None,
                    },
                    _ => None,
                };
                if let Some(outcome) = state {
                    if let Some(t) = rt.view_transition.transitions.remove(&id) {
                        post_callback(rt, id, t, outcome);
                    }
                    return Ok(JsVal::Undefined);
                }
                if let Some(t) = rt.view_transition.transitions.get_mut(&id) {
                    t.phase = Phase::WaitingAsync;
                    t.waiting_promise = Some(pid);
                }
                rt.attach_reaction(
                    pid,
                    None,
                    None,
                    ReactionTarget::ViewTransition(id),
                );
                return Ok(JsVal::Undefined);
            }
            Err(err) => Err(err),
        },
        other => other,
    };
    if let Some(t) = rt.view_transition.transitions.remove(&id) {
        post_callback(rt, id, t, result);
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn on_async_settled(rt: &mut JsRuntime, id: ObjId, result: Result<JsVal, JsVal>) {
    if let Some(mut t) = rt.view_transition.transitions.remove(&id) {
        t.waiting_promise = None;
        post_callback(rt, id, t, result);
    }
}

fn post_callback(
    rt: &mut JsRuntime,
    id: ObjId,
    mut t: Transition,
    result: Result<JsVal, JsVal>,
) {
    match result {
        Ok(value) => {
            rt.settle_promise(t.update_done, value, false);
        }
        Err(err) => {
            rt.settle_promise(t.update_done, err.clone(), true);
            rt.settle_promise(t.ready, err.clone(), true);
            rt.settle_promise(t.finished, err, true);
            return;
        }
    }
    if t.skipped {
        let err = abort_error(rt);
        rt.settle_promise(t.ready, err, true);
        rt.settle_promise(t.finished, JsVal::Undefined, false);
        rt.view_transition.full_paint_pending = true;
        rt.animations.mark_scroll_dirty();
        return;
    }
    rt.view.invalidate();
    rt.flush_for_observers();
    let new = capture(rt);
    if t.old.duplicate || new.duplicate {
        let err = invalid_state_error(
            rt,
            "Duplicate view-transition-name values prevent the view transition",
        );
        rt.settle_promise(t.ready, err, true);
        rt.settle_promise(t.finished, JsVal::Undefined, false);
        t.new = Some(new);
        rt.view_transition.full_paint_pending = true;
        rt.animations.mark_scroll_dirty();
        return;
    }
    let names = ordered_participant_names(&t.old, &new);
    let vp = MediaViewport {
        width: t.viewport.0,
        height: t.viewport.1,
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    };
    let sheets = rt
        .view
        .sources
        .collect_at(&rt.doc, rt.scripting_enabled, rt.csp.as_ref(), vp);
    let sheet_refs: Vec<&ferrum_css::Stylesheet> =
        sheets.iter().map(|sheet| sheet.as_ref()).collect();
    let root_style = rt
        .doc
        .document_element()
        .and_then(|html| rt.view.styles.get(&html).cloned())
        .unwrap_or_default();
    let styles =
        ferrum_css::compute_view_transition_styles(&sheet_refs, vp, &root_style, &names);
    let duration = transition_duration_ms(&styles);
    t.duration_ms = duration;
    t.styles = Some(styles);
    t.new = Some(new);
    let has_visuals = !rt.reduced_motion
        && (!t.old.participants.is_empty()
            || t.new.as_ref().is_some_and(|n| !n.participants.is_empty()));
    t.visuals = has_visuals;
    if !has_visuals || duration <= 0.0 {
        rt.settle_promise(t.ready, JsVal::Undefined, false);
        rt.settle_promise(t.finished, JsVal::Undefined, false);
        rt.view_transition.full_paint_pending = true;
        rt.animations.mark_scroll_dirty();
        return;
    }
    t.phase = Phase::Animating;
    t.start_ms = rt.now_ms();
    rt.settle_promise(t.ready, JsVal::Undefined, false);
    rt.view_transition.full_paint_pending = true;
    rt.animations.mark_scroll_dirty();
    rt.view_transition.transitions.insert(id, t);
}

fn skip_transition_by_id(rt: &mut JsRuntime, id: ObjId) {
    let Some(mut t) = rt.view_transition.transitions.remove(&id) else {
        return;
    };
    let already_skipped = t.skipped;
    t.skipped = true;
    match t.phase {
        Phase::Animating => {
            let err = abort_error(rt);
            rt.settle_promise(t.ready, err, true);
            rt.settle_promise(t.finished, JsVal::Undefined, false);
            rt.view_transition.full_paint_pending = true;
            rt.animations.mark_scroll_dirty();
        }
        Phase::PendingUpdate | Phase::WaitingAsync => {
            if !already_skipped {
                let err = abort_error(rt);
                rt.settle_promise(t.ready, err, true);
            }
            rt.view_transition.transitions.insert(id, t);
        }
    }
}

fn transition_get(rt: &mut JsRuntime, this: &JsVal, key: &str) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = this
        && let Some(value) = rt.get_hidden(*id, key)
    {
        return Ok(value);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn get_update_done(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transition_get(rt, &this, "@@vt_update_done")
}

fn get_ready(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transition_get(rt, &this, "@@vt_ready")
}

fn get_finished(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transition_get(rt, &this, "@@vt_finished")
}

fn get_types(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transition_get(rt, &this, "@@vt_types")
}

fn skip_transition_method(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = this {
        if rt.view_transition.transitions.contains_key(&id) {
            skip_transition_by_id(rt, id);
            return Ok(JsVal::Undefined);
        }
        if rt.get_hidden(id, "@@vt_types").is_some() {
            return Ok(JsVal::Undefined);
        }
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn type_set_id(rt: &JsRuntime, this: &JsVal) -> Option<ObjId> {
    if let JsVal::Object(id) = this
        && rt.view_transition.type_sets.contains_key(id)
    {
        Some(*id)
    } else {
        None
    }
}

fn type_set_get_size(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let len = rt.view_transition.type_sets.get(&id).map_or(0, Vec::len);
    Ok(JsVal::Number(len as f64))
}

fn type_set_add(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        let value = rt.val_to_string(arg);
        if !value.is_empty() {
            values.push(value);
        }
    }
    if let Some(set) = rt.view_transition.type_sets.get_mut(&id) {
        for value in values {
            if !set.contains(&value) {
                set.push(value);
            }
        }
    }
    Ok(JsVal::Undefined)
}

fn type_set_delete(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let value = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
    let removed = rt
        .view_transition
        .type_sets
        .get_mut(&id)
        .is_some_and(|set| {
            let before = set.len();
            set.retain(|item| item != &value);
            set.len() != before
        });
    Ok(JsVal::Bool(removed))
}

fn type_set_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let value = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
    let has = rt
        .view_transition
        .type_sets
        .get(&id)
        .is_some_and(|set| set.iter().any(|item| item == &value));
    Ok(JsVal::Bool(has))
}

fn type_set_clear(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if let Some(set) = rt.view_transition.type_sets.get_mut(&id) {
        set.clear();
    }
    Ok(JsVal::Undefined)
}

fn type_set_toggle(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let value = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
    let force = args.get(1).map(|v| v.to_bool());
    let mut result = false;
    if let Some(set) = rt.view_transition.type_sets.get_mut(&id) {
        let present = set.iter().any(|item| item == &value);
        let want = force.unwrap_or(!present);
        if want {
            if !present {
                set.push(value);
            }
            result = true;
        } else {
            set.retain(|item| item != &value);
            result = false;
        }
    }
    Ok(JsVal::Bool(result))
}

fn type_set_values(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let list: Vec<JsVal> = rt
        .view_transition
        .type_sets
        .get(&id)
        .map(|set| set.iter().map(|s| JsVal::str(s)).collect())
        .unwrap_or_default();
    Ok(JsVal::Object(rt.alloc_array(list)))
}

fn type_set_entries(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let list: Vec<String> = rt
        .view_transition
        .type_sets
        .get(&id)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let pair = rt.alloc_array(vec![JsVal::str(&item), JsVal::str(&item)]);
        out.push(JsVal::Object(pair));
    }
    Ok(JsVal::Object(rt.alloc_array(out)))
}

fn type_set_for_each(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(id) = type_set_id(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let Some(JsVal::Object(cb)) = args.first() else {
        return Ok(JsVal::Undefined);
    };
    let cb = *cb;
    if !rt.is_callable(cb) {
        return Err(rt.throw_str("TypeError: callback is not a function"));
    }
    let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let list: Vec<String> = rt
        .view_transition
        .type_sets
        .get(&id)
        .cloned()
        .unwrap_or_default();
    let receiver = JsVal::Object(id);
    for item in list {
        let value = JsVal::str(&item);
        rt.call_function(cb, this_arg.clone(), &[value.clone(), value, receiver.clone()])?;
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn install(rt: &mut JsRuntime) {
    // ViewTransitionTypeSet is a set-like helper; keep it on a shared
    // prototype without exposing a constructible global.
    let ts_proto = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
    rt.set_hidden(ts_proto, "@@toStringTag", JsVal::str("ViewTransitionTypeSet"));
    rt.dom_interfaces.insert("ViewTransitionTypeSet", ts_proto);
    rt.native_getter(ts_proto, "size", "get size", type_set_get_size);
    rt.set_native_method(ts_proto, "add", type_set_add);
    rt.set_native_method(ts_proto, "delete", type_set_delete);
    rt.set_native_method(ts_proto, "has", type_set_has);
    rt.set_native_method(ts_proto, "clear", type_set_clear);
    rt.set_native_method(ts_proto, "toggle", type_set_toggle);
    rt.set_native_method(ts_proto, "values", type_set_values);
    rt.set_native_method(ts_proto, "keys", type_set_values);
    rt.set_native_method(ts_proto, "entries", type_set_entries);
    rt.set_native_method(ts_proto, "forEach", type_set_for_each);

    let (_, proto) = crate::channels::interface(
        rt,
        "ViewTransition",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    rt.native_getter(proto, "updateCallbackDone", "get updateCallbackDone", get_update_done);
    rt.native_getter(proto, "ready", "get ready", get_ready);
    rt.native_getter(proto, "finished", "get finished", get_finished);
    rt.native_getter(proto, "types", "get types", get_types);
    rt.set_native_method(proto, "skipTransition", skip_transition_method);
    if let Some(&doc) = rt.dom_interfaces.get("Document") {
        rt.set_native_method(doc, "startViewTransition", start_view_transition);
    }
}

/// Advances transition play state; called from the VM frame ticks.
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if rt.view_transition.transitions.is_empty() {
        return false;
    }
    let now = rt.now_ms();
    let ids: Vec<ObjId> = rt.view_transition.transitions.keys().copied().collect();
    let mut finished = Vec::new();
    let mut animating = false;
    for id in ids {
        if let Some(t) = rt.view_transition.transitions.get(&id)
            && t.phase == Phase::Animating
        {
            if t.skipped || !t.visuals || now - t.start_ms >= t.duration_ms {
                finished.push(id);
            } else {
                animating = true;
            }
        }
    }
    let had_finished = !finished.is_empty();
    for id in finished {
        if let Some(t) = rt.view_transition.transitions.remove(&id) {
            rt.view_transition.full_paint_pending = true;
            rt.settle_promise(t.finished, JsVal::Undefined, false);
        }
    }
    if animating || had_finished {
        rt.animations.mark_scroll_dirty();
    }
    animating || had_finished
}
