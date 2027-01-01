//! Paint order (CSS 2.2 Appendix E). Keep the layout tree in document order.
//! The same display list drives drawing, picking and wheel targeting.
use crate::box_model::{ElementScroll, LayoutNode, LayoutTree, Rect, ScrollExtent};
use ferrum_css::{Display, FloatMode, Position, matrix::Affine};
use ferrum_css::style::Overflow;
use ferrum_html::NodeId;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    Box,
    Replaced,
    Text,
    Outline,
    Scrollbar,
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct Step {
    pub index: usize,
    pub phase: Phase,
    /// Exclusive end of this stacking group, only set on its first step.
    pub group_end: u32,
    /// Nesting depth of the stacking group that owns this step. The root
    /// group has depth 0; steps inside stacking contexts (positioned,
    /// z-index, opacity, transforms, filters, etc.) have depth >= 1 and stay
    /// in the always-painted candidate list.
    pub group_depth: u16,
    /// Conservative page-space Y range `[cull_y_min, cull_y_max]` covering all
    /// steps in `first..group_end` when `cull_y_min <= cull_y_max`.
    pub cull_y_min: f32,
    pub cull_y_max: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StaticNode {
    pub parent: Option<usize>,
    pub clip_parent: Option<usize>,
    pub abs_cb: Option<usize>,
    pub fixed_cb: Option<usize>,
    pub opacity: f32,
    pub position: Position,
    pub node_is_fixed: bool,
    pub is_sticky_or_fixed_subtree: bool,
    pub has_transform: bool,
    pub has_filter: bool,
    pub has_backdrop_filter: bool,
    pub has_deferred_replaced: bool,
    pub has_overflow_hidden: bool,
    pub clips_both_axes: bool,
    pub has_curved_overflow: bool,
    pub has_self_clip: bool,
    pub has_shape_clip: bool,
    pub defer_clip_after_filter: bool,
    pub is_top_layer: bool,
    pub has_children: bool,
    pub text_within_border: bool,
    pub has_outset_paint: bool,
    pub has_list_marker: bool,
    pub dom_node: Option<NodeId>,
    pub border_box: Rect,
    pub padding_box: Rect,
    pub content_box: Rect,
    /// Whether horizontal / vertical wheel scrolling is allowed on this box.
    pub wheel_scroll_x: bool,
    pub wheel_scroll_y: bool,
    /// Signed horizontal range and nonnegative vertical range in CSS pixels.
    pub scroll_limits: (f32, f32),
}

pub(crate) struct PreparedPlan {
    pub steps: Vec<Step>,
    pub static_nodes: Vec<StaticNode>,
    pub dom_to_index: HashMap<NodeId, usize>,
}

#[derive(Debug, Clone, Copy)]
struct StepCullInfo {
    /// `Some((y_min, y_max))` when this node's box + shadows + marker can be
    /// page-Y culled in normal document scroll (not fixed, sticky, transformed,
    /// or inside an inner scrollable ancestor).
    box_y: Option<(f32, f32)>,
    text_y: Option<(f32, f32)>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Layer {
    Background,
    Negative(i32),
    Block,
    Float,
    Inline,
    Positioned,
    Positive(i32),
    Scrollbar,
    TopLayer(usize),
}
#[derive(Clone, Copy)]
enum Item {
    Paint(Step),
    Group(usize),
}

#[derive(Default)]
struct Planner<'a> {
    count: usize,
    groups: Vec<Vec<(Layer, Item)>>,
    static_nodes: Vec<StaticNode>,
    dom_to_index: HashMap<NodeId, usize>,
    cull_info: Vec<StepCullInfo>,
    modal_dialogs: &'a [NodeId],
}
impl Planner<'_> {
    fn group(&mut self) -> usize {
        let n = self.groups.len();
        self.groups.push(Vec::new());
        n
    }
    fn paint(&mut self, group: usize, index: usize, phase: Phase, layer: Layer) {
        self.groups[group].push((
            layer,
            Item::Paint(Step {
                index,
                phase,
                group_end: 0,
                group_depth: 0,
                cull_y_min: f32::INFINITY,
                cull_y_max: f32::NEG_INFINITY,
            }),
        ));
    }
    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        node: &LayoutNode,
        parent: Option<usize>,
        outer: usize,
        flow: usize,
        item: bool,
        inherited_opacity: f32,
        abs_cb: Option<usize>,
        fixed_cb: Option<usize>,
        non_cullable_ancestor: bool,
        sticky_or_fixed_ancestor: bool,
        measure_for_parent: bool,
    ) -> ScrollExtent {
        let index = self.count;
        self.count += 1;
        let style = &node.style;
        let opacity = (inherited_opacity * style.opacity).clamp(0., 1.);
        let has_transform = style.transforms.active();
        let has_filter = style.filters.is_some();
        let has_backdrop_filter = style.has_backdrop_filter;
        let has_overflow_hidden = style.overflow_hidden;
        let clips_both_axes = has_overflow_hidden && !single_axis_clip(style);
        let has_curved_overflow = clips_both_axes && style.has_border_radius();
        let has_self_clip = style.clip_inset.is_some()
            || style.clip_path.is_some()
            || (style.clip_rect.is_some()
                && matches!(style.position, Position::Absolute | Position::Fixed));
        let has_shape_clip = style.clip_path.is_some();
        let defer_clip_after_filter = has_filter && has_shape_clip;
        let top_layer_order = node
            .dom_node
            .and_then(|id| self.modal_dialogs.iter().position(|&m| m == id));
        let is_top_layer = top_layer_order.is_some();
        let clip_parent = if is_top_layer {
            None
        } else {
            match style.position {
                Position::Fixed => fixed_cb,
                Position::Absolute => abs_cb,
                _ => parent,
            }
        };
        let border_box = node.dims.border_box();
        let text_within_border = node.text_bounds.is_none_or(|tb| {
            tb.x >= border_box.x - 1.0
                && tb.y >= border_box.y - 1.0
                && tb.right() <= border_box.right() + 1.0
                && tb.bottom() <= border_box.bottom() + 1.0
        });
        let has_list_marker = node.list_marker.is_some();
        let has_outset_paint = style.box_shadows.iter().any(|sh| !sh.inset)
            || (style.outline_visible && style.outline_width > 0.0)
            || style.text_shadow.is_some()
            || has_list_marker
            || ((border_box.width <= 0.5 || border_box.height <= 0.5)
                && (style.mask_image_url.is_some() || style.content_url.is_some()));
        let padding_box = node.dims.padding_box();
        let content_box = node.dims.content;
        if let Some(id) = node.dom_node {
            self.dom_to_index.entry(id).or_insert(index);
        }
        let is_sticky_or_fixed_subtree = sticky_or_fixed_ancestor
            || node.is_fixed
            || style.position == Position::Sticky;

        let positioned = style.position != Position::Static;
        let has_z = style.has_z_index && (positioned || item);
        let stacking = is_top_layer || style.creates_stacking_context(item);
        let establishes_cb = style.establishes_containing_block();
        let group_layer = if index == 0 {
            None
        } else if let Some(ord) = top_layer_order {
            // HTML / CSS Position 4 Top Layer: modal `<dialog>` always paints in
            // the root stacking context above every non-top-layer z-index/fixed element.
            Some((0, Layer::TopLayer(ord)))
        } else if positioned || stacking {
            let z = if has_z { style.z_index } else { 0 };
            let layer = match z.cmp(&0) {
                std::cmp::Ordering::Less => Layer::Negative(z),
                std::cmp::Ordering::Equal => Layer::Positioned,
                std::cmp::Ordering::Greater => Layer::Positive(z),
            };
            Some((outer, layer))
        } else if !item && style.float != FloatMode::None {
            Some((flow, Layer::Float))
        } else if item || style.display.is_inline_outside() {
            Some((flow, Layer::Inline))
        } else {
            None
        };
        // CSS 2.2 Appendix E §E.2 Steps 4 & 7: for an in-flow, non-positioned,
        // non-floated block-level replaced element (`img { display: block }`),
        // its own background/border paints in Step 4 (`Layer::Block`), while its
        // replaced foreground content paints atomically in Step 7 (`Layer::Inline`),
        // above overlapping sibling block backgrounds.
        let has_deferred_replaced = group_layer.is_none()
            && index != 0
            && node.dom_node.is_some()
            && node.children.is_empty()
            && node.natural_height.is_none()
            && matches!(
                style.display,
                Display::Block | Display::FlowRoot | Display::ListItem | Display::FlowRootListItem
            );

        self.static_nodes.push(StaticNode {
            parent,
            clip_parent,
            abs_cb,
            fixed_cb,
            opacity,
            position: style.position,
            node_is_fixed: node.is_fixed,
            is_sticky_or_fixed_subtree,
            has_transform,
            has_filter,
            has_backdrop_filter,
            has_deferred_replaced,
            has_overflow_hidden,
            clips_both_axes,
            has_curved_overflow,
            has_self_clip,
            has_shape_clip,
            defer_clip_after_filter,
            is_top_layer,
            has_children: !node.children.is_empty(),
            text_within_border,
            has_outset_paint,
            has_list_marker,
            dom_node: node.dom_node,
            border_box,
            padding_box,
            content_box,
            wheel_scroll_x: has_overflow_hidden
                && matches!(style.overflow_x, Overflow::Auto | Overflow::Scroll),
            wheel_scroll_y: style.overflow_y_scrollable,
            scroll_limits: (0., 0.),
        });

        let non_cullable = non_cullable_ancestor
            || is_top_layer
            || node.is_fixed
            || matches!(style.position, Position::Fixed | Position::Sticky)
            || has_transform
            || has_filter
            || has_backdrop_filter
            || style.overflow_y_scrollable;
        let step_cull = if non_cullable {
            StepCullInfo {
                box_y: None,
                text_y: None,
            }
        } else {
            let mut mt = 4.0f32;
            let mut mb = 4.0f32;
            if let Some(lmr) = node.list_marker_rect() {
                mt = mt.max((border_box.y - lmr.y).max(32.0));
                mb = mb.max((lmr.bottom() - border_box.bottom()).max(32.0));
            }
            if style.outline_visible && style.outline_width > 0.0 {
                let oe = style.outline_width + style.outline_offset.max(0.0) + 2.0;
                mt = mt.max(oe);
                mb = mb.max(oe);
            }
            for sh_spec in &style.box_shadows {
                if !sh_spec.inset {
                    let p = sh_spec.blur.max(0.5) * 1.6 + sh_spec.spread.max(0.0) + 2.0;
                    mt = mt.max(p - sh_spec.offset_y);
                    mb = mb.max(p + sh_spec.offset_y);
                }
            }
            let box_y = Some((border_box.y - mt, border_box.y + border_box.height + mb));
            let text_y = node
                .text_bounds
                .map(|tb| (tb.y - 48.0, tb.y + tb.height + 48.0))
                .or(box_y);
            StepCullInfo { box_y, text_y }
        };
        self.cull_info.push(step_cull);

        // An auto-z positioned box, float or inline-block keeps its own normal
        // flow together. Its positioned descendants still belong to 'outer'.
        let flow = if let Some((parent_g, layer)) = group_layer {
            let group = self.group();
            self.groups[parent_g].push((layer, Item::Group(group)));
            group
        } else {
            flow
        };
        let outer = if stacking { flow } else { outer };
        let bg = if index == 0 || group_layer.is_some() {
            Layer::Background
        } else {
            Layer::Block
        };
        self.paint(flow, index, Phase::Box, bg);
        if has_deferred_replaced {
            self.paint(flow, index, Phase::Replaced, Layer::Inline);
        }
        if !node.text_runs.is_empty() {
            self.paint(flow, index, Phase::Text, Layer::Inline);
        }
        let child_abs_cb = if positioned || establishes_cb {
            Some(index)
        } else {
            abs_cb
        };
        let child_fixed_cb = if establishes_cb {
            Some(index)
        } else {
            fixed_cb
        };
        let items = matches!(
            style.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        );
        // Ordinary empty leaves contribute exactly their border. A grid can
        // still have overflowing tracks even with no children or text.
        let has_content = !node.children.is_empty() || !node.text_runs.is_empty()
            || matches!(style.display, Display::Grid | Display::InlineGrid);
        let scroller = has_content && (style.overflow_y_scrollable || style.overflow_hidden
            && matches!(style.overflow_x, Overflow::Auto | Overflow::Scroll));
        let scroll_after = scroller.then(|| self.groups[outer].len());
        // Fold overflow into the same post-order walk used to construct the
        // display list. Each box is visited exactly once even for deep chains
        // of nested scrollports. Plain pages skip the measurement entirely.
        let measure = scroller || (measure_for_parent && has_content && !node.is_fixed
            && (!has_overflow_hidden || single_axis_clip(style)));
        let mut visit_child = |child: &LayoutNode| {
            self.visit(
                child,
                Some(index),
                outer,
                flow,
                items,
                opacity,
                child_abs_cb,
                child_fixed_cb,
                non_cullable,
                is_sticky_or_fixed_subtree,
                measure,
            )
        };
        let extent = if measure {
            node.scroll_content_extent(&mut visit_child)
        } else {
            for child in &node.children {
                visit_child(child);
            }
            border_box.into()
        };
        if style.outline_visible && style.outline_width > 0. {
            self.paint(flow, index, Phase::Outline, Layer::Inline);
        }
        if let Some(first) = scroll_after {
            self.static_nodes[index].scroll_limits = (
                node.horizontal_scroll_limit(extent),
                node.vertical_scroll_limit(extent),
            );
            let (group, layer) = self.scrollbar_slot(index, flow, outer, first);
            self.paint(group, index, Phase::Scrollbar, layer);
        }
        if measure && measure_for_parent {
            node.propagated_scroll_extent(extent)
        } else {
            border_box.into()
        }
    }

    /// A positioned scroller with auto z-index groups its in-flow contents,
    /// but positioned descendants may paint in the enclosing context. Keep
    /// the thumb above those descendants and below later, unrelated overlays.
    fn scrollbar_slot(&self, index: usize, flow: usize, outer: usize, first: usize) -> (usize, Layer) {
        let local = (flow, Layer::Scrollbar);
        if flow == outer {
            return local;
        }
        let mut top = None;
        for &(layer, item) in &self.groups[outer][first..] {
            if !matches!(layer, Layer::Positioned | Layer::Positive(_))
                || top.is_some_and(|prev| prev >= layer)
            {
                continue;
            }
            // Groups have not been sorted yet, so the first step is the
            // group's own box. A viewport-fixed descendant can bypass the
            // scroller entirely and must not lift the thumb with it.
            let child = match item {
                Item::Paint(step) => step.index,
                Item::Group(group) => match self.groups[group].first() {
                    Some((_, Item::Paint(step))) => step.index,
                    _ => continue,
                },
            };
            let mut parent = self.static_nodes[child].clip_parent;
            while let Some(p) = parent.filter(|&p| p > index) {
                parent = self.static_nodes[p].clip_parent;
            }
            if parent == Some(index) {
                top = Some(layer);
            }
        }
        top.map_or(local, |layer| (outer, layer))
    }

    fn emit(
        &self,
        group: usize,
        output: &mut Vec<Step>,
        depth: u16,
    ) -> Option<(f32, f32)> {
        let first = output.len();
        let mut all_cullable = true;
        let mut y_min = f32::INFINITY;
        let mut y_max = f32::NEG_INFINITY;
        for &(_, item) in &self.groups[group] {
            match item {
                Item::Paint(mut step) => {
                    step.group_depth = depth;
                    let info = self.cull_info[step.index];
                    let bounds = if step.phase == Phase::Text {
                        info.text_y
                    } else {
                        info.box_y
                    };
                    if let Some((mn, mx)) = bounds {
                        y_min = y_min.min(mn);
                        y_max = y_max.max(mx);
                    } else {
                        all_cullable = false;
                    }
                    output.push(step);
                }
                Item::Group(child) => {
                    if let Some((mn, mx)) = self.emit(child, output, depth.saturating_add(1)) {
                        y_min = y_min.min(mn);
                        y_max = y_max.max(mx);
                    } else {
                        all_cullable = false;
                    }
                }
            }
        }
        let end = output.len();
        if first < end {
            output[first].group_end = end as u32;
            if all_cullable && end - first >= 4 && y_min <= y_max {
                output[first].cull_y_min = y_min;
                output[first].cull_y_max = y_max;
            }
        }
        (all_cullable && y_min <= y_max).then_some((y_min, y_max))
    }
}

pub(crate) fn prepare(root: &LayoutNode, modal_dialogs: &[NodeId]) -> PreparedPlan {
    let mut planner = Planner {
        modal_dialogs,
        ..Planner::default()
    };
    let root_group = planner.group();
    planner.visit(root, None, root_group, root_group, false, 1.0, None, None, false, false, false);
    for group in &mut planner.groups {
        group.sort_by_key(|&(layer, _)| layer);
    }
    let mut steps = Vec::with_capacity(planner.count);
    let _ = planner.emit(root_group, &mut steps, 0);
    PreparedPlan {
        steps,
        static_nodes: planner.static_nodes,
        dom_to_index: planner.dom_to_index,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Placement<'a> {
    pub node: &'a LayoutNode,
    clip_parent: Option<usize>,
    pub fixed: bool,
    pub extra_y: f32,
    pub local_x: f32,
    pub local_y: f32,
    pub opacity: f32,
    /// Ancestor clip, in CSS pixels relative to the viewport.
    pub clip: Rect,
    /// Nearest ancestor with a curved overflow clip. Each link points back
    /// into the same flat placement array, avoiding a per-node allocation.
    pub curved_parent: Option<usize>,
    /// Nearest ancestor with a non-rectangular `clip-path` shape in this plane.
    pub shape_parent: Option<usize>,
    /// Local plane -> parent plane, then local plane -> viewport.
    /// Translation has already shifted layout coordinates.
    pub local: Affine,
    pub world: Affine,
    pub x_scroll: f32,
    pub y_scroll: f32,
}
pub(crate) fn mapped(r: Rect, m: Affine) -> Rect {
    if m == Affine::IDENTITY {
        return r;
    }
    let (x, y) = m.point(r.x, r.y);
    let (a, b) = (m.a * r.width, m.b * r.width);
    let (c, d) = (m.c * r.height, m.d * r.height);
    Rect {
        x: x + a.min(0.) + c.min(0.),
        y: y + b.min(0.) + d.min(0.),
        width: a.abs() + c.abs(),
        height: b.abs() + d.abs(),
    }
}
// CSS Overflow §3.1: 'clip' paired with 'visible' clips only one axis
// without rounding that edge or establishing a new scrolling box.
fn single_axis_clip(style: &ferrum_css::ComputedStyle) -> bool {
    matches!((style.overflow_x, style.overflow_y),
        (Overflow::Clip, Overflow::Visible) | (Overflow::Visible, Overflow::Clip))
}

fn overflow_bounds(style: &ferrum_css::ComputedStyle, padding: Rect, outer: Rect) -> Rect {
    match (style.overflow_x, style.overflow_y) {
        (Overflow::Clip, Overflow::Visible) => Rect { y: outer.y, height: outer.height, ..padding },
        (Overflow::Visible, Overflow::Clip) => Rect { x: outer.x, width: outer.width, ..padding },
        _ => padding,
    }
}

impl Placement<'_> {
    pub fn source_clip(&self) -> Rect {
        self.local
            .inverse()
            .map(|m| mapped(self.clip, m))
            .unwrap_or_default()
    }
    pub fn overflow_curve(&self) -> (Rect, [f32; 4]) {
        let dims = &self.node.dims;
        if single_axis_clip(&self.node.style) {
            let bounds = self.client_rect(dims.padding_box());
            return (overflow_bounds(&self.node.style, bounds, self.source_clip()), [0.; 4]);
        }
        let b = dims.border;
        let inset = [
            b.left.max(b.top),
            b.right.max(b.top),
            b.right.max(b.bottom),
            b.left.max(b.bottom),
        ];
        let outer = dims.border_box();
        let limit = (outer.width.min(outer.height) * 0.5).max(0.);
        let mut radii = self
            .node
            .style
            .resolved_border_radius(outer.width, outer.height);
        for (r, edge) in radii.iter_mut().zip(inset) {
            *r = (r.min(limit) - edge).max(0.);
        }
        (self.client_rect(dims.padding_box()), radii)
    }

    pub fn clip_path_shape(&self) -> Option<(Rect, ferrum_render::canvas::ClipShape)> {
        let cp = self.node.style.clip_path.as_deref()?;
        let bb = self.client_rect(self.node.dims.border_box());
        match cp {
            ferrum_css::ClipPath::Inset { edges, round } => {
                let t = edges[0].resolve_or(bb.height, 0.0);
                let r = edges[1].resolve_or(bb.width, 0.0);
                let b = edges[2].resolve_or(bb.height, 0.0);
                let l = edges[3].resolve_or(bb.width, 0.0);
                let rect = Rect {
                    x: bb.x + l,
                    y: bb.y + t,
                    width: (bb.width - l - r).max(0.0),
                    height: (bb.height - t - b).max(0.0),
                };
                let basis = rect.width.min(rect.height).max(0.0);
                let radii = [
                    round[0].resolve_or(basis, 0.0).max(0.0),
                    round[1].resolve_or(basis, 0.0).max(0.0),
                    round[2].resolve_or(basis, 0.0).max(0.0),
                    round[3].resolve_or(basis, 0.0).max(0.0),
                ];
                Some((
                    rect,
                    ferrum_render::canvas::ClipShape::Rounded(
                        ferrum_render::canvas::RoundedClip::new(
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                            radii,
                        ),
                    ),
                ))
            }
            ferrum_css::ClipPath::Circle { radius, cx, cy } => {
                let cx_px = cx.resolve_or(bb.width, bb.width * 0.5);
                let cy_px = cy.resolve_or(bb.height, bb.height * 0.5);
                let r_px = match radius {
                    ferrum_css::LengthVal::Auto => cx_px
                        .abs()
                        .min((bb.width - cx_px).abs())
                        .min(cy_px.abs())
                        .min((bb.height - cy_px).abs()),
                    ferrum_css::LengthVal::None => cx_px
                        .abs()
                        .max((bb.width - cx_px).abs())
                        .max(cy_px.abs())
                        .max((bb.height - cy_px).abs()),
                    other => {
                        let ref_len =
                            bb.width.hypot(bb.height) * std::f32::consts::FRAC_1_SQRT_2;
                        other.resolve_or(ref_len, bb.width.min(bb.height) * 0.5)
                    }
                }
                .max(0.0);
                let abs_cx = bb.x + cx_px;
                let abs_cy = bb.y + cy_px;
                let bounds = Rect {
                    x: abs_cx - r_px,
                    y: abs_cy - r_px,
                    width: 2.0 * r_px,
                    height: 2.0 * r_px,
                };
                Some((
                    bounds,
                    ferrum_render::canvas::ClipShape::Circle {
                        cx: abs_cx,
                        cy: abs_cy,
                        r: r_px,
                    },
                ))
            }
            ferrum_css::ClipPath::Polygon { evenodd, points: pts } => {
                if pts.len() < 3 {
                    return Some((
                        Rect::default(),
                        ferrum_render::canvas::ClipShape::Polygon {
                            evenodd: *evenodd,
                            points: Vec::new(),
                        },
                    ));
                }
                let mut resolved = Vec::with_capacity(pts.len());
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for (px, py) in pts {
                    let x = bb.x + px.resolve_or(bb.width, 0.0);
                    let y = bb.y + py.resolve_or(bb.height, 0.0);
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    resolved.push((x, y));
                }
                let bounds = Rect {
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(0.0),
                    height: (max_y - min_y).max(0.0),
                };
                Some((
                    bounds,
                    ferrum_render::canvas::ClipShape::Polygon {
                        evenodd: *evenodd,
                        points: resolved,
                    },
                ))
            }
        }
    }

    pub fn client_rect(&self, mut rect: Rect) -> Rect {
        rect.x -= self.x_scroll;
        rect.y -= self.y_scroll;
        rect
    }
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct PlacedItem {
    pub parent: Option<usize>,
    pub clip_parent: Option<usize>,
    pub fixed: bool,
    pub extra_y: f32,
    pub local_x: f32,
    pub local_y: f32,
    pub opacity: f32,
    pub clip: Rect,
    pub curved_parent: Option<usize>,
    pub shape_parent: Option<usize>,
    pub local: Affine,
    pub world: Affine,
    pub plane_parent: Option<usize>,
    pub x_scroll: f32,
    pub y_scroll: f32,
}

#[derive(Debug, Clone)]
pub(crate) struct PaintBandCache {
    scale_bits: u32,
    band_size: f32,
    /// Step count the cache was built for; a mismatch forces a rebuild.
    plan_len: usize,
    /// Step positions (indices into `LayoutTree::plan`) bucketed by the
    /// vertical page-space band of their box/text bounds. Scroll and zoom
    /// changes only alter the queried bands; they never rebuild this index.
    bands: Vec<Vec<u32>>,
    always: Vec<u32>,
    #[cfg(test)]
    build_id: u64,
}

#[cfg(test)]
static PAINT_BAND_BUILD_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
fn next_paint_band_build_id() -> u64 {
    PAINT_BAND_BUILD_SEQ
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .wrapping_add(1)
}

impl PaintBandCache {
    fn query(
        &self,
        scroll_y: f32,
        scale: f32,
        clip: Rect,
        vp: Rect,
        total: usize,
    ) -> Option<Vec<u32>> {
        let y_lo = scroll_y + (clip.y - vp.y) / scale;
        let y_hi = scroll_y + (clip.bottom() - vp.y) / scale;
        let b0 = ((y_lo / self.band_size).floor() as i64).clamp(0, self.bands.len() as i64) as usize;
        let b1 = ((y_hi / self.band_size).floor() as i64).clamp(0, self.bands.len() as i64) as usize;
        let mut out: Vec<u32> = self.always.clone();
        if self.bands.is_empty() || b0 >= self.bands.len() {
            // Only the always list can paint inside this range.
            if out.len() * 8 >= total * 7 {
                return None;
            }
            out.sort_unstable();
            return Some(out);
        }
        let hi = b1.min(self.bands.len() - 1);
        for band in b0..=hi {
            let list = &self.bands[band];
            if !list.is_empty() {
                out = merge_sorted(out, list);
            }
        }
        if out.len() * 8 >= total * 7 {
            return None;
        }
        Some(out)
    }
}

fn merge_sorted(a: Vec<u32>, b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            out.push(a[i]);
            i += 1;
        } else if b[j] < a[i] {
            out.push(b[j]);
            j += 1;
        } else {
            out.push(a[i]);
            i += 1;
            j += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

#[derive(Debug, Default)]
pub(crate) struct PlacementCache {
    pub valid: bool,
    scroll_x_bits: u32,
    scroll_y_bits: u32,
    horizontal_entries: Vec<(NodeId, u32)>,
    scroll_entries: Vec<(NodeId, u32)>,
    pub items: Vec<PlacedItem>,
    views: Vec<View>,
    /// Cached node references in `static_nodes` order, mirroring the items
    /// above. Index 0 (the inline `LayoutTree::root`) is stored as null: the
    /// root moves with its `LayoutTree`, while every other node lives in a
    /// heap `children` buffer that only structural changes (which always
    /// invalidate this cache) can reallocate. Dereferenced only through a
    /// shared borrow of the owning tree.
    nodes: Vec<*const LayoutNode>,
}

impl Clone for PlacementCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

// SAFETY: the raw node pointers target `LayoutNode`s of the tree owned by
// the same `LayoutTree` as this cache. Tree mutation happens only through
// `&mut self` on the owning thread, and moving the tree moves its nodes, so
// sending the cache alongside the tree keeps every pointer valid.
unsafe impl Send for PlacementCache {}

pub(crate) struct PlacedView<'a> {
    nodes: Vec<&'a LayoutNode>,
    items: std::cell::Ref<'a, [PlacedItem]>,
}

/// Pre-order node references mirroring `static_nodes` order.
fn collect_node_refs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a LayoutNode>) {
    out.push(node);
    for child in &node.children {
        collect_node_refs(child, out);
    }
}

impl<'a> PlacedView<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    pub fn node(&self, index: usize) -> &'a LayoutNode {
        self.nodes[index]
    }

    #[inline]
    pub fn item(&self, index: usize) -> PlacedItem {
        self.items[index]
    }

    #[inline]
    pub fn get(&self, index: usize) -> Placement<'a> {
        let it = self.items[index];
        Placement {
            node: self.nodes[index],
            clip_parent: it.clip_parent,
            fixed: it.fixed,
            extra_y: it.extra_y,
            local_x: it.local_x,
            local_y: it.local_y,
            opacity: it.opacity,
            clip: it.clip,
            curved_parent: it.curved_parent,
            shape_parent: it.shape_parent,
            local: it.local,
            world: it.world,
            x_scroll: it.x_scroll,
            y_scroll: it.y_scroll,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct View {
    plane_parent: Option<usize>,
    clip: Rect,
    curved_parent: Option<usize>,
    shape_parent: Option<usize>,
    scrollport: Rect,
    fixed: bool,
    extra_y: f32,
    opacity: f32,
    scroll_x: f32,
    scroll_y: f32,
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Rect {
        x,
        y,
        width: ((a.x + a.width).min(b.x + b.width) - x).max(0.),
        height: (a.bottom().min(b.bottom()) - y).max(0.),
    }
}

fn scroll_matches(cached: &[(NodeId, u32)], scroll: Option<&HashMap<NodeId, f32>>) -> bool {
    match scroll {
        None => cached.is_empty(),
        Some(map) if map.is_empty() => cached.is_empty(),
        Some(map) => {
            if cached.len() != map.len() {
                return false;
            }
            cached
                .iter()
                .all(|&(id, bits)| map.get(&id).is_some_and(|v| v.to_bits() == bits))
        }
    }
}

impl LayoutTree {
    pub(crate) fn invalidate_placements(&self) {
        let mut cache = self.placement_cache.borrow_mut();
        cache.valid = false;
        cache.nodes.clear();
        self.paint_bands.borrow_mut().take();
    }

    /// Drops the cached node pointers while keeping the placed items. Called
    /// by `&mut self` tree traversals: their writes into the node tree would
    /// invalidate the shared-reference provenance of those pointers even when
    /// geometry is unchanged. The next placement hit re-derives them with
    /// fresh provenance without rebuilding the items. The band index only
    /// stores step indices and vertical ranges, so callers keep it unless a
    /// stacking/geometry/classification change invalidates it explicitly.
    pub(crate) fn invalidate_placement_nodes(&self) {
        self.placement_cache.borrow_mut().nodes.clear();
    }

    /// Returns sorted positions into `LayoutTree::plan` for steps that may
    /// paint inside `clip` (painter pixel coordinates). Root-level
    /// effect-free boxes/text outside the clip's vertical page bands are
    /// skipped; stacking groups, transforms, filters, fixed/sticky subtrees
    /// and everything unproven stay in the always list. `None` means the
    /// caller should walk the full plan.
    ///
    /// The exclusive `group_end` position of a group may itself be culled,
    /// so painters must close finished layers by `end <= index` (see
    /// `effects::Layers::finish`) instead of waiting for that exact step.
    pub(crate) fn paint_candidates(
        &self,
        placed: &PlacedView<'_>,
        _scroll_x: f32,
        scroll_y: f32,
        scale: f32,
        clip: Rect,
        vp: Rect,
    ) -> Option<Vec<u32>> {
        let n = self.static_nodes.len();
        if n < 256
            || self.plan.len() != n
            || placed.items.len() != n
            || !(scale > 0.0)
            || !scale.is_finite()
        {
            return None;
        }
        let key_scale = scale.to_bits();
        {
            let cache = self.paint_bands.borrow();
            if let Some(c) = cache.as_ref()
                && c.scale_bits == key_scale
                && c.plan_len == n
            {
                return c.query(scroll_y, scale, clip, vp, n);
            }
        }
        // Build: index simple root-level steps into 256 CSS-px vertical
        // bands keyed by page-space Y. Stacking groups (group_depth > 0),
        // fixed/sticky/transformed/filtered/outset-painted nodes and all
        // other uncertain cases stay in the always list. Scroll changes only
        // re-query these page-space bands; the index is reused between frames.
        const BAND: f32 = 256.0;
        let mut always: Vec<u32> = Vec::new();
        let mut ranged: Vec<(u32, i32, i32)> = Vec::new();
        for (pos, step) in self.plan.iter().enumerate() {
            let index = step.index;
            let Some(sn) = self.static_nodes.get(index) else {
                return None;
            };
            let item = placed.item(index);
            let node = placed.node(index);
            let simple = step.group_depth == 0
                && step.group_end == 0
                && matches!(
                    step.phase,
                    Phase::Box | Phase::Text | Phase::Replaced | Phase::Outline | Phase::Scrollbar
                )
                && item.local == Affine::IDENTITY
                && item.opacity >= 1.0
                && !item.fixed
                && !sn.node_is_fixed
                && sn.position != Position::Sticky
                && !sn.is_sticky_or_fixed_subtree
                && !sn.is_top_layer
                && !sn.has_transform
                && !sn.has_filter
                && !sn.has_backdrop_filter
                && !sn.has_outset_paint
                && !sn.has_curved_overflow
                && item.local_x == 0.0
                && item.local_y == 0.0
                && node.style.mask_gradients.is_none()
                && node.style.box_shadows.is_empty()
                && node.style.text_shadow.is_none()
                && !node.style.outline_visible;
            if !simple {
                always.push(pos as u32);
                continue;
            }
            let (y0, y1) = if step.phase == Phase::Text {
                let Some(tb) = node.text_bounds else {
                    always.push(pos as u32);
                    continue;
                };
                (tb.y - item.extra_y, tb.y - item.extra_y + tb.height)
            } else {
                let bb = sn.border_box;
                (bb.y - item.extra_y, bb.y - item.extra_y + bb.height)
            };
            let pad = 48.0 / scale.min(1.0) + 8.0;
            let b0 = (((y0 - pad) / BAND).floor() as i32).max(0);
            let b1 = (((y1 + pad) / BAND).floor() as i32).max(0);
            if b1 - b0 > 24 {
                always.push(pos as u32);
            } else {
                ranged.push((pos as u32, b0, b1));
            }
        }
        let max_band = ranged.iter().map(|&(_, _, b1)| b1 + 1).max().unwrap_or(0) as usize;
        if max_band > 16_384 {
            return None;
        }
        let mut bands: Vec<Vec<u32>> = vec![Vec::new(); max_band];
        for (idx, b0, b1) in ranged {
            for band in b0..=b1 {
                bands[band as usize].push(idx);
            }
        }
        let cache = PaintBandCache {
            scale_bits: key_scale,
            always,
            bands,
            band_size: BAND,
            plan_len: n,
            #[cfg(test)]
            build_id: next_paint_band_build_id(),
        };
        let result = cache.query(scroll_y, scale, clip, vp, n);
        *self.paint_bands.borrow_mut() = Some(cache);
        result
    }

    /// Computes or reuses cached `PlacedItem`s for `(x, y, scroll)` using a
    /// cache-friendly linear scan over `self.static_nodes` (zero recursive
    /// tree walk or heap allocation on scroll; 0ms hit when scroll is unchanged).
    pub(crate) fn placements(
        &self,
        x: f32,
        y: f32,
        offsets: Option<&dyn ElementScroll>,
    ) -> PlacedView<'_> {
        self.placements_for_band(x, y, offsets, self.viewport_height)
    }

    /// Extend only the outer clip of a recorded document plane. A larger
    /// clip must never be reused for hit testing or normal viewport paint.
    pub(crate) fn placements_for_band(
        &self,
        x: f32,
        y: f32,
        offsets: Option<&dyn ElementScroll>,
        height: f32,
    ) -> PlacedView<'_> {
        let extended = height > self.viewport_height;
        let scroll = offsets.map(ElementScroll::vertical);
        let horizontal = offsets.and_then(ElementScroll::horizontal);
        let n = self.static_nodes.len();
        let mut nodes = Vec::with_capacity(n);
        let xb = x.to_bits();
        let yb = y.to_bits();
        {
            let mut cache = self.placement_cache.borrow_mut();
            let hit = !extended && cache.valid
                && cache.items.len() == n
                && cache.scroll_x_bits == xb
                && cache.scroll_y_bits == yb
                && scroll_matches(&cache.horizontal_entries, horizontal)
                && scroll_matches(&cache.scroll_entries, scroll);
            if hit {
                if cache.nodes.is_empty() {
                    // A mutable traversal dropped the cached pointers (their
                    // shared-reference provenance); re-derive them from the
                    // geometry-invariant tree without rebuilding the items.
                    collect_node_refs(&self.root, &mut nodes);
                    cache.nodes = nodes.iter().map(|node| *node as *const LayoutNode).collect();
                } else {
                    // Placement-cache hit: reuse the cached node references
                    // instead of walking the tree. Index 0 is the inline
                    // `LayoutTree::root`, never stored (its address moves with
                    // the tree); entries from index 1 point into heap
                    // `children` buffers that stay put until the next
                    // structural rebuild, which always invalidates this cache.
                    nodes.push(&self.root);
                    nodes.extend(cache.nodes.iter().skip(1).map(|p| unsafe { &**p }));
                    debug_assert_eq!(nodes.len(), n);
                }
            } else {
                // The band index is keyed by page-space Y, not viewport
                // scroll, so scrolling or extending the viewport clip keeps
                // it. Element-scroll offsets change the page-space Y of
                // descendants (and band simplicity), and a node-count change
                // means the plan/geometry was rebuilt: drop it then.
                let keep_bands = cache.items.len() == n
                    && scroll_matches(&cache.horizontal_entries, horizontal)
                    && scroll_matches(&cache.scroll_entries, scroll);
                if !keep_bands {
                    self.paint_bands.borrow_mut().take();
                }
                collect_node_refs(&self.root, &mut nodes);
                let viewport = Rect {
                    x: 0.,
                    y: 0.,
                    width: self.viewport_width,
                    height: self.viewport_height.max(height),
                };
                let root_view = View {
                    plane_parent: None,
                    clip: viewport,
                    curved_parent: None,
                    shape_parent: None,
                    scrollport: viewport,
                    fixed: false,
                    extra_y: 0.,
                    opacity: 1.,
                    scroll_x: x,
                    scroll_y: y,
                };
                let has_elem_scroll = scroll.is_some_and(|m| !m.is_empty());

                cache.items.clear();
                cache.items.reserve(n);
                cache.views.clear();
                cache.views.resize(n, root_view);

                for (index, sn) in self.static_nodes.iter().enumerate() {
                    // CSS Masking 1: `clip-path` clips all non-top-layer descendants in the
                    // element's subtree, including out-of-flow `absolute`/`fixed` descendants
                    // whose positioning containing block lies outside the clipped ancestor.
                    let dom_shape_parent = sn.parent.and_then(|p| cache.views[p].shape_parent);
                    let mut view = if matches!(sn.position, Position::Absolute | Position::Fixed) {
                        let cb = if sn.position == Position::Fixed {
                            sn.fixed_cb
                        } else {
                            sn.abs_cb
                        };
                        if let Some(outer_idx) = cb {
                            View {
                                opacity: sn.opacity,
                                shape_parent: dom_shape_parent.or(cache.views[outer_idx].shape_parent),
                                ..cache.views[outer_idx]
                            }
                        } else {
                            let mut v = match sn.parent {
                                Some(p) => cache.views[p],
                                None => root_view,
                            };
                            v.opacity = sn.opacity;
                            v.clip = viewport;
                            v.curved_parent = None;
                            v.shape_parent = dom_shape_parent;
                            v.extra_y = 0.;
                            v.scroll_x = if v.fixed { 0. } else { x };
                            v.scrollport = viewport;
                            v
                        }
                    } else {
                        match sn.parent {
                            Some(p) => {
                                let mut v = cache.views[p];
                                v.opacity = sn.opacity;
                                v
                            }
                            None => View {
                                opacity: sn.opacity,
                                ..root_view
                            },
                        }
                    };
                    if sn.is_top_layer {
                        view.plane_parent = None;
                        view.fixed = true;
                        view.scroll_x = 0.;
                        view.clip = viewport;
                        view.curved_parent = None;
                        view.shape_parent = None;
                        view.extra_y = 0.;
                        view.scrollport = viewport;
                    } else if sn.node_is_fixed {
                        view.fixed = true;
                        view.scroll_x = 0.;
                        view.clip = viewport;
                        view.curved_parent = None;
                        view.shape_parent = dom_shape_parent;
                        view.extra_y = 0.;
                        view.scrollport = viewport;
                    }
                    let root_y = if view.fixed { 0. } else { view.scroll_y };
                    if sn.position == Position::Sticky
                        && let Some(idx) = sn.parent
                    {
                        let node = nodes[index];
                        let bb = sn.border_box;
                        let parent_box = self.static_nodes[idx].content_box;
                        let current_top = bb.y - root_y - view.extra_y;
                        let port = view.scrollport;
                        let current_left = bb.x - view.scroll_x;
                        if let Some(left) = node.style.left.resolve(port.width) {
                            let delta = (port.x + left - current_left).max(0.);
                            let room = (parent_box.right() - bb.right() - node.dims.margin.right).max(0.);
                            view.scroll_x -= delta.min(room);
                        } else if let Some(right) = node.style.right.resolve(port.width) {
                            let delta = (current_left + bb.width - port.right() + right).max(0.);
                            let room = (bb.x - parent_box.x - node.dims.margin.left).max(0.);
                            view.scroll_x += delta.min(room);
                        }
                        if let Some(top) = node.style.top.resolve(port.height) {
                            let delta = (port.y + top - current_top).max(0.);
                            let room = (parent_box.bottom() - bb.bottom() - node.dims.margin.bottom).max(0.);
                            view.extra_y -= delta.min(room);
                        } else if let Some(bottom) = node.style.bottom.resolve(port.height) {
                            let delta = (current_top + bb.height - port.bottom() + bottom).max(0.);
                            view.extra_y +=
                                delta.min((bb.y - parent_box.y - node.dims.margin.top).max(0.));
                        }
                    }
                    let x_scroll = view.scroll_x;
                    let local_x = horizontal
                        .and_then(|map| sn.dom_node.and_then(|id| map.get(&id).copied()))
                        .unwrap_or(0.);
                    let local_y = if has_elem_scroll {
                        sn.dom_node
                            .and_then(|id| scroll.unwrap().get(&id).copied())
                            .unwrap_or(0.)
                    } else {
                        0.
                    };
                    let y_scroll = root_y + view.extra_y;
                    let local = if sn.has_transform {
                        let node = nodes[index];
                        let bb = sn.border_box;
                        let (ox, oy) = node.style.transforms.pivot(bb.width, bb.height);
                        let m = node.style.transforms.resolve(bb.width, bb.height);
                        Affine { e: 0., f: 0., ..m }
                            .in_space(bb.x + ox - x_scroll, bb.y + oy - y_scroll, 1.)
                    } else {
                        Affine::IDENTITY
                    };
                    let world = if let Some(i) = view.plane_parent {
                        cache.items[i].world * local
                    } else {
                        local
                    };
                    let self_clip = if sn.has_self_clip {
                        let node = nodes[index];
                        let bb = sn.border_box;
                        let mut box_clip = Rect {
                            x: bb.x - x_scroll,
                            y: bb.y - y_scroll,
                            width: bb.width,
                            height: bb.height,
                        };
                        if let Some(cr) = &node.style.clip_rect
                            && matches!(sn.position, Position::Absolute | Position::Fixed)
                        {
                            let t = cr[0].resolve(bb.height).unwrap_or(0.0);
                            let r = cr[1].resolve(bb.width).unwrap_or(bb.width);
                            let b = cr[2].resolve(bb.height).unwrap_or(bb.height);
                            let l = cr[3].resolve(bb.width).unwrap_or(0.0);
                            box_clip = intersect(
                                box_clip,
                                Rect {
                                    x: (bb.x - x_scroll) + l,
                                    y: (bb.y - y_scroll) + t,
                                    width: (r - l).max(0.0),
                                    height: (b - t).max(0.0),
                                },
                            );
                        }
                        if !sn.defer_clip_after_filter {
                            if let Some(ci) = &node.style.clip_inset {
                                let t = ci[0].resolve_or(bb.height, 0.0);
                                let r = ci[1].resolve_or(bb.width, 0.0);
                                let b = ci[2].resolve_or(bb.height, 0.0);
                                let l = ci[3].resolve_or(bb.width, 0.0);
                                box_clip = intersect(
                                    box_clip,
                                    Rect {
                                        x: (bb.x - x_scroll) + l,
                                        y: (bb.y - y_scroll) + t,
                                        width: (bb.width - l - r).max(0.0),
                                        height: (bb.height - t - b).max(0.0),
                                    },
                                );
                            } else if let Some(cp) = node.style.clip_path.as_deref() {
                                match cp {
                                    ferrum_css::ClipPath::Inset { edges: ci, .. } => {
                                        let t = ci[0].resolve_or(bb.height, 0.0);
                                        let r = ci[1].resolve_or(bb.width, 0.0);
                                        let b = ci[2].resolve_or(bb.height, 0.0);
                                        let l = ci[3].resolve_or(bb.width, 0.0);
                                        box_clip = intersect(
                                            box_clip,
                                            Rect {
                                                x: (bb.x - x_scroll) + l,
                                                y: (bb.y - y_scroll) + t,
                                                width: (bb.width - l - r).max(0.0),
                                                height: (bb.height - t - b).max(0.0),
                                            },
                                        );
                                    }
                                    ferrum_css::ClipPath::Circle { radius, cx, cy } => {
                                        let cx_px = cx.resolve_or(bb.width, bb.width * 0.5);
                                        let cy_px = cy.resolve_or(bb.height, bb.height * 0.5);
                                        let r_px = match radius {
                                            ferrum_css::LengthVal::Auto => cx_px
                                                .abs()
                                                .min((bb.width - cx_px).abs())
                                                .min(cy_px.abs())
                                                .min((bb.height - cy_px).abs()),
                                            ferrum_css::LengthVal::None => cx_px
                                                .abs()
                                                .max((bb.width - cx_px).abs())
                                                .max(cy_px.abs())
                                                .max((bb.height - cy_px).abs()),
                                            other => {
                                                let ref_len = bb.width.hypot(bb.height)
                                                    * std::f32::consts::FRAC_1_SQRT_2;
                                                other.resolve_or(ref_len, bb.width.min(bb.height) * 0.5)
                                            }
                                        }
                                        .max(0.0);
                                        box_clip = intersect(
                                            box_clip,
                                            Rect {
                                                x: (bb.x - x_scroll) + cx_px - r_px,
                                                y: (bb.y - y_scroll) + cy_px - r_px,
                                                width: 2.0 * r_px,
                                                height: 2.0 * r_px,
                                            },
                                        );
                                    }
                                    ferrum_css::ClipPath::Polygon { points: pts, .. }
                                        if !pts.is_empty() =>
                                    {
                                        let mut min_x = f32::INFINITY;
                                        let mut min_y = f32::INFINITY;
                                        let mut max_x = f32::NEG_INFINITY;
                                        let mut max_y = f32::NEG_INFINITY;
                                        for (px, py) in pts {
                                            let x = px.resolve_or(bb.width, 0.0);
                                            let y = py.resolve_or(bb.height, 0.0);
                                            min_x = min_x.min(x);
                                            min_y = min_y.min(y);
                                            max_x = max_x.max(x);
                                            max_y = max_y.max(y);
                                        }
                                        box_clip = intersect(
                                            box_clip,
                                            Rect {
                                                x: (bb.x - x_scroll) + min_x,
                                                y: (bb.y - y_scroll) + min_y,
                                                width: (max_x - min_x).max(0.0),
                                                height: (max_y - min_y).max(0.0),
                                            },
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Some(box_clip)
                    } else {
                        None
                    };
                    if let Some(sc) = self_clip {
                        if sc.width <= 0.0 || sc.height <= 0.0 {
                            view.clip = Rect::default();
                        } else if local == Affine::IDENTITY {
                            view.clip = intersect(view.clip, sc);
                        }
                    }
                    let item = PlacedItem {
                        local,
                        world,
                        plane_parent: view.plane_parent,
                        parent: sn.parent,
                        clip_parent: sn.clip_parent,
                        fixed: view.fixed,
                        extra_y: view.extra_y,
                        local_x,
                        local_y,
                        opacity: view.opacity,
                        clip: view.clip,
                        curved_parent: view.curved_parent,
                        shape_parent: view.shape_parent,
                        x_scroll,
                        y_scroll,
                    };
                    cache.items.push(item);

                    if sn.has_children {
                        if local != Affine::IDENTITY {
                            view.clip = local
                                .inverse()
                                .map(|m| mapped(view.clip, m))
                                .unwrap_or_default();
                            if let Some(sc) = self_clip {
                                view.clip = intersect(view.clip, sc);
                            }
                            view.plane_parent = Some(index);
                            view.curved_parent = None;
                            view.shape_parent = None;
                        }
                        if sn.has_shape_clip {
                            view.shape_parent = Some(index);
                        }
                        if sn.has_overflow_hidden {
                            let style = &nodes[index].style;
                            let mut bb = sn.padding_box;
                            bb.x -= x_scroll;
                            bb.y -= y_scroll;
                            view.clip = intersect(view.clip, overflow_bounds(style, bb, view.clip));
                            if sn.has_curved_overflow {
                                view.curved_parent = Some(index);
                            }
                            if !matches!(style.overflow_x, Overflow::Clip | Overflow::Visible) {
                                view.scrollport.x = bb.x;
                                view.scrollport.width = bb.width;
                            }
                            if !matches!(style.overflow_y, Overflow::Clip | Overflow::Visible) {
                                view.scrollport.y = bb.y;
                                view.scrollport.height = bb.height;
                            }
                        }
                        view.scroll_x += local_x;
                        view.extra_y += local_y;
                        cache.views[index] = view;
                    }
                }

                cache.scroll_x_bits = xb;
                cache.scroll_y_bits = yb;
                cache.horizontal_entries.clear();
                if let Some(map) = horizontal {
                    cache.horizontal_entries
                        .extend(map.iter().map(|(&id, &v)| (id, v.to_bits())));
                }
                cache.scroll_entries.clear();
                if let Some(map) = scroll {
                    cache
                        .scroll_entries
                        .extend(map.iter().map(|(&id, &v)| (id, v.to_bits())));
                }
                // Keep the node references for placement-cache hits. Index 0
                // stays null: the root is an inline field of `LayoutTree`.
                cache.nodes = nodes.iter().map(|node| *node as *const LayoutNode).collect();
                cache.valid = !extended;
            }
        }
        let items = std::cell::Ref::map(self.placement_cache.borrow(), |c| c.items.as_slice());
        PlacedView { nodes, items }
    }

    /// Returns the viewport CSS-pixel bounding rect of `node_id` (expanded by 4 px
    /// for border/AA coverage) suitable for clipped partial repaints:
    /// - `Some(empty_rect)` when the node is zero-sized or scrolled completely outside the viewport
    /// - `None` when the node is absent from layout or inside a CSS `filter` layer where halos may bleed outside.
    pub fn node_viewport_rect(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<Rect> {
        self.node_viewport_rect_with_outset(node_id, scroll_x, scroll_y, elem_scroll_y, [0.0; 4])
    }

    /// Returns the viewport CSS-pixel bounding rect of `node_id` expanded in local
    /// element coordinates by `outset = [left, top, right, bottom]` BEFORE projecting
    /// through `it.world` (plus 4 px of viewport AA padding) and clamping to
    /// `[0..viewport_width] x [0..viewport_height]`, so scaled/rotated or offscreen boxes
    /// casting an outset `box-shadow` or `outline` produce exact viewport dirty rects.
    pub fn node_viewport_rect_with_outset(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
        outset: [f32; 4],
    ) -> Option<Rect> {
        let &index = self.dom_to_index.get(&node_id)?;
        // If any ancestor applies a CSS `filter`, blur/shadow halos can bleed outside the node box.
        let mut cur = Some(index);
        while let Some(i) = cur {
            let sn = self.static_nodes.get(i)?;
            if sn.has_filter {
                return None;
            }
            cur = sn.parent;
        }
        let xb = scroll_x.to_bits();
        let yb = scroll_y.to_bits();
        let item = {
            let cache = self.placement_cache.borrow();
            let hit = cache.valid
                && cache.items.len() == self.static_nodes.len()
                && cache.scroll_x_bits == xb
                && cache.scroll_y_bits == yb
                && scroll_matches(&cache.horizontal_entries, elem_scroll_y.and_then(ElementScroll::horizontal))
                && scroll_matches(&cache.scroll_entries, elem_scroll_y.map(ElementScroll::vertical));
            if hit {
                Some(cache.items[index])
            } else {
                None
            }
        };
        let it = match item {
            Some(it) => it,
            None => self.placements(scroll_x, scroll_y, elem_scroll_y).item(index),
        };
        let mut border = self.static_nodes[index].border_box;
        if border.width <= 0.0 && border.height <= 0.0 {
            return Some(Rect::default());
        }
        border.x -= it.x_scroll;
        border.y -= it.y_scroll;
        border.width = border.width.max(0.0);
        border.height = border.height.max(0.0);
        let ol = outset[0].max(0.0);
        let ot = outset[1].max(0.0);
        let or = outset[2].max(0.0);
        let ob = outset[3].max(0.0);
        let expanded = Rect {
            x: border.x - ol,
            y: border.y - ot,
            width: border.width + ol + or,
            height: border.height + ot + ob,
        };
        if expanded.width <= 0.0 || expanded.height <= 0.0 {
            return Some(Rect::default());
        }
        let r = mapped(expanded, it.world);
        if r.width <= 0.0 || r.height <= 0.0 {
            return Some(Rect::default());
        }
        let pad = 4.0f32;
        let x0 = (r.x - pad).max(0.0);
        let y0 = (r.y - pad).max(0.0);
        let x1 = (r.x + r.width + pad).min(self.viewport_width);
        let y1 = (r.y + r.height + pad).min(self.viewport_height);
        if x1 <= x0 || y1 <= y0 {
            return Some(Rect::default());
        }
        Some(Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// Returns the viewport CSS-pixel rect covering `node_id` through every
    /// angle of a pure rotation about its transform origin (including the
    /// identity transform), evaluated in the actual placement plane with
    /// parent transforms applied. Returns `None` for non-rotational
    /// transforms or filtered ancestors, so motion capture keeps its
    /// conservative outset fallback and can safely skip or reject the node.
    pub fn node_rotation_viewport_rect(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<Rect> {
        let &index = self.dom_to_index.get(&node_id)?;
        let mut cur = Some(index);
        while let Some(i) = cur {
            let sn = self.static_nodes.get(i)?;
            if sn.has_filter {
                return None;
            }
            cur = sn.parent;
        }
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        let node = placed.node(index);
        let item = placed.item(index);
        let sn = self.static_nodes.get(index)?;
        let mut border = sn.border_box;
        if border.width <= 0.0 && border.height <= 0.0 {
            return Some(Rect::default());
        }
        border.x -= item.x_scroll;
        border.y -= item.y_scroll;
        border.width = border.width.max(0.0);
        border.height = border.height.max(0.0);
        let transform = node
            .style
            .transforms
            .resolve(sn.border_box.width, sn.border_box.height);
        let rotation_only = transform.finite()
            && transform.e.abs() <= 1e-4
            && transform.f.abs() <= 1e-4
            && (transform.a * transform.a + transform.b * transform.b - 1.0).abs() <= 1e-4
            && (transform.c * transform.c + transform.d * transform.d - 1.0).abs() <= 1e-4
            && (transform.a * transform.c + transform.b * transform.d).abs() <= 1e-4
            && (transform.a * transform.d - transform.b * transform.c - 1.0).abs() <= 1e-4;
        if !rotation_only {
            return None;
        }
        let parent_world = item
            .plane_parent
            .map_or(Affine::IDENTITY, |parent| placed.item(parent).world);
        if !parent_world.finite() {
            return None;
        }
        let (origin_x, origin_y) = node
            .style
            .transforms
            .pivot(sn.border_box.width, sn.border_box.height);
        let pivot_x = border.x + origin_x;
        let pivot_y = border.y + origin_y;
        let reach_x = (pivot_x - border.x)
            .abs()
            .max((border.right() - pivot_x).abs());
        let reach_y = (pivot_y - border.y)
            .abs()
            .max((border.bottom() - pivot_y).abs());
        let radius = reach_x.hypot(reach_y);
        if !radius.is_finite() {
            return None;
        }
        // Parent zoom/rotation/scale is already linear in placement space.
        // Map the pivot and scale the swept disk conservatively through its
        // linear part; a non-uniform parent scale becomes an ellipse whose
        // axis-aligned bounds follow from the row norms.
        let (center_x, center_y) = parent_world.point(pivot_x, pivot_y);
        let half_w = radius * parent_world.a.hypot(parent_world.c);
        let half_h = radius * parent_world.b.hypot(parent_world.d);
        if !center_x.is_finite()
            || !center_y.is_finite()
            || !half_w.is_finite()
            || !half_h.is_finite()
        {
            return None;
        }
        let pad = 4.0f32;
        let x0 = (center_x - half_w - pad).max(0.0);
        let y0 = (center_y - half_h - pad).max(0.0);
        let x1 = (center_x + half_w + pad).min(self.viewport_width);
        let y1 = (center_y + half_h + pad).min(self.viewport_height);
        if x1 <= x0 || y1 <= y0 {
            return Some(Rect::default());
        }
        Some(Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// Returns the first paint-plan index of each requested DOM node so callers
    /// such as View Transitions preserve actual stacking/`z-index` paint order.
    pub fn paint_order_map(
        &self,
        ids: &std::collections::HashSet<NodeId>,
    ) -> std::collections::HashMap<NodeId, usize> {
        let mut out = std::collections::HashMap::with_capacity(ids.len());
        let mut idx_to_dom = std::collections::HashMap::with_capacity(ids.len());
        for &id in ids {
            if let Some(&ni) = self.dom_to_index.get(&id) {
                idx_to_dom.insert(ni, id);
            }
        }
        for (pos, step) in self.plan.iter().enumerate() {
            if let Some(&dom) = idx_to_dom.get(&step.index) {
                out.entry(dom).or_insert(pos);
            }
        }
        out
    }

    /// Exact viewport CSS-pixel border box of `node_id` (no padding expansion,
    /// works even under CSS `filter` and transforms) for control popups and dragging.
    pub fn node_border_box_in_viewport(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<Rect> {
        let &index = self.dom_to_index.get(&node_id)?;
        let xb = scroll_x.to_bits();
        let yb = scroll_y.to_bits();
        let cached = {
            let cache = self.placement_cache.borrow();
            let hit = cache.valid
                && cache.items.len() == self.static_nodes.len()
                && cache.scroll_x_bits == xb
                && cache.scroll_y_bits == yb
                && scroll_matches(
                    &cache.horizontal_entries,
                    elem_scroll_y.and_then(ElementScroll::horizontal),
                )
                && scroll_matches(&cache.scroll_entries, elem_scroll_y.map(ElementScroll::vertical));
            if hit { Some(cache.items[index]) } else { None }
        };
        let it = match cached {
            Some(it) => it,
            None => self.placements(scroll_x, scroll_y, elem_scroll_y).item(index),
        };
        let mut border = self.static_nodes[index].border_box;
        border.x -= it.x_scroll;
        border.y -= it.y_scroll;
        Some(mapped(border, it.world))
    }

    /// Returns `(border_box_in_parent_scroll_plane, parent_world_transform)` for
    /// `node_id` so animation culling can evaluate the union of all keyframe
    /// transforms without getting trapped offscreen by a transient transform pass.
    pub fn node_border_box_and_parent_world(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<(Rect, Affine)> {
        let &index = self.dom_to_index.get(&node_id)?;
        let sn = self.static_nodes[index];
        let parent_plane = if sn.is_top_layer {
            None
        } else if sn.node_is_fixed {
            sn.fixed_cb
        } else if sn.position == Position::Absolute {
            sn.abs_cb
        } else {
            sn.parent
        };
        let xb = scroll_x.to_bits();
        let yb = scroll_y.to_bits();
        let cached = {
            let cache = self.placement_cache.borrow();
            let hit = cache.valid
                && cache.items.len() == self.static_nodes.len()
                && cache.scroll_x_bits == xb
                && cache.scroll_y_bits == yb
                && scroll_matches(
                    &cache.horizontal_entries,
                    elem_scroll_y.and_then(ElementScroll::horizontal),
                )
                && scroll_matches(&cache.scroll_entries, elem_scroll_y.map(ElementScroll::vertical));
            if hit {
                let it = cache.items[index];
                let pw = parent_plane.map_or(Affine::IDENTITY, |pi| cache.items[pi].world);
                Some((it, pw))
            } else {
                None
            }
        };
        let (it, parent_world) = match cached {
            Some(v) => v,
            None => {
                let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
                let it = placed.item(index);
                let pw = parent_plane.map_or(Affine::IDENTITY, |pi| placed.item(pi).world);
                (it, pw)
            }
        };
        let mut border = sn.border_box;
        border.x -= it.x_scroll;
        border.y -= it.y_scroll;
        Some((border, parent_world))
    }

    /// Exact local content box (scrolled in layout plane), node style, and world
    /// transform of `node_id` for inverse-mapping pointer coordinates onto controls.
    pub(crate) fn node_control_placement(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<(Rect, Affine, bool)> {
        let &index = self.dom_to_index.get(&node_id)?;
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        let it = placed.item(index);
        let ln = placed.node(index);
        let mut content = ln.dims.content;
        content.x -= it.x_scroll;
        content.y -= it.y_scroll;
        Some((content, it.world, ln.style.direction_rtl))
    }

    /// Inverse-maps viewport CSS coordinates `(vx, vy)` into `node_id`'s local
    /// border-box offset `(offset_x, offset_y)`, matching `hit_test` even under
    /// reflecting, rotating, or scaling CSS transforms.
    pub fn viewport_point_to_node_offset(
        &self,
        node_id: NodeId,
        vx: f32,
        vy: f32,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<(f32, f32)> {
        let &index = self.dom_to_index.get(&node_id)?;
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        let it = placed.item(index);
        let (lx, ly) = if it.world == Affine::IDENTITY {
            (vx, vy)
        } else {
            it.world.inverse()?.point(vx, vy)
        };
        let raw_bb = placed.node(index).dims.border_box();
        let bb_x = raw_bb.x - it.x_scroll;
        let bb_y = raw_bb.y - it.y_scroll;
        Some((lx - bb_x, ly - bb_y))
    }

    /// Returns the viewport CSS-pixel padding-box rect of an overflow-clipped
    /// scroll container at `(scroll_x, scroll_y, elem_scroll_y)`. This is the
    /// region whose pixels change when that container's own scroll offset moves.
    pub fn scrollport_viewport_rect(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<Rect> {
        let &index = self.dom_to_index.get(&node_id)?;
        let sn = self.static_nodes.get(index)?;
        if !sn.has_overflow_hidden || self.node_has_filter_in_chain(node_id) {
            return None;
        }
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        let it = placed.item(index);
        if it.opacity <= 0.002 || it.clip.width <= 0.0 || it.clip.height <= 0.0 {
            return None;
        }
        let mut r = sn.padding_box;
        r.x -= it.x_scroll;
        r.y -= it.y_scroll;
        let r = mapped(r, it.world);
        if r.width <= 0.0 || r.height <= 0.0 {
            return None;
        }
        let x0 = (r.x - 2.0).max(0.0);
        let y0 = (r.y - 2.0).max(0.0);
        let x1 = (r.x + r.width + 2.0).min(self.viewport_width);
        let y1 = (r.y + r.height + 2.0).min(self.viewport_height);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// Returns `true` when any node in the layout tree uses `background-attachment: fixed`,
    /// which cannot be shifted with a pure vertical scroll-blit.
    pub fn has_fixed_background(&self) -> bool {
        fn visit(node: &LayoutNode) -> bool {
            if node.style.background_fixed
                || node.style.background_layers.iter().any(|l| l.fixed)
            {
                return true;
            }
            node.children.iter().any(visit)
        }
        visit(&self.root)
    }

    /// Returns viewport CSS-pixel rects (expanded for shadows/borders) covering
    /// every `position: fixed` and `position: sticky` subtree at `(scroll_x, scroll_y)`,
    /// suitable for dirty-rect overlays after a vertical scroll-blit.
    pub fn fixed_or_sticky_rects(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Vec<Rect> {
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        let mut rects = Vec::new();
        for (index, sn) in self.static_nodes.iter().enumerate() {
            if !sn.is_sticky_or_fixed_subtree {
                continue;
            }
            let it = placed.item(index);
            if it.opacity <= 0.002 || it.clip.width <= 0.0 || it.clip.height <= 0.0 {
                continue;
            }
            let mut bb = sn.border_box;
            bb.x -= it.x_scroll;
            bb.y -= it.y_scroll;
            let r = mapped(bb, it.world);
            if r.width <= 0.0 || r.height <= 0.0 {
                continue;
            }
            let node = placed.node(index);
            let mut pad = 4.0f32;
            for sh in &node.style.box_shadows {
                if !sh.inset {
                    pad = pad.max(
                        sh.offset_x.abs().max(sh.offset_y.abs())
                            + sh.blur.max(0.5) * 1.6
                            + sh.spread.max(0.0)
                            + 2.0,
                    );
                }
            }
            let x0 = (r.x - pad).max(0.0);
            let y0 = (r.y - pad).max(0.0);
            let x1 = (r.x + r.width + pad).min(self.viewport_width);
            let y1 = (r.y + r.height + pad).min(self.viewport_height);
            if x1 > x0 && y1 > y0 {
                rects.push(Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                });
            }
        }
        rects
    }
}

/// Geometry after sticky and fixed offsets, in viewport CSS pixels. Clipping
/// excludes the viewport so that IntersectionObserver rootMargin may enlarge it.
#[derive(Clone, Copy, Debug)]
pub struct ClientBox {
    /// Visual border bounds for CSSOM View and intersection queries.
    pub bounds: Rect,
    /// Untransformed dimensions used for ResizeObserver.
    pub border: Rect,
    pub clip: Option<Rect>,
    pub content: Rect,
}
impl LayoutTree {
    pub fn client_boxes(
        &self,
        scroll: (f32, f32),
        offsets: &dyn ElementScroll,
    ) -> HashMap<NodeId, ClientBox> {
        let boxes = self.placements(scroll.0, scroll.1, Some(offsets));
        let mut result = HashMap::with_capacity(self.node_bounds.len());
        let mut clips: Vec<Option<Rect>> = Vec::with_capacity(boxes.len());
        for idx in 0..boxes.len() {
            let place = boxes.get(idx);
            let ln = place.node;
            let ancestor = if ln.is_fixed {
                None
            } else {
                place.clip_parent.and_then(|i| clips[i])
            };
            let border = place.client_rect(ln.dims.border_box());
            let bounds = mapped(border, place.world);
            if let Some(id) = ln.dom_node {
                result.insert(
                    id,
                    ClientBox {
                        bounds,
                        border,
                        clip: ancestor,
                        content: place.client_rect(ln.dims.content),
                    },
                );
            }
            let clip = if ln.style.overflow_hidden {
                // Observer root margins may extend beyond the viewport.
                // Keep the free axis open until the observer clips it.
                let extent = Rect { x: -1e9, y: -1e9, width: 2e9, height: 2e9 };
                let local = overflow_bounds(&ln.style, place.client_rect(ln.dims.padding_box()), extent);
                let padding = mapped(local, place.world);
                Some(ancestor.map_or(padding, |prev| intersect(padding, prev)))
            } else {
                ancestor
            };
            clips.push(clip);
            for run in &ln.text_runs {
                if run.style_node == NodeId(0) || Some(run.style_node) == ln.dom_node {
                    continue;
                }
                if let Some(r) = self.node_bounds.get(&run.style_node) {
                    result.entry(run.style_node).or_insert_with(|| {
                        let mut rect = place.client_rect(*r);
                        rect.x -= place.local_x;
                        rect.y -= place.local_y;
                        ClientBox {
                            bounds: mapped(rect, place.world),
                            border: rect,
                            content: rect,
                            clip,
                        }
                    });
                }
            }
        }
        result
    }

    /// Same values as `client_boxes`, restricted to `nodes`: uses `dom_to_index` + the
    /// `clip_parent` chain (O(depth) per node) on the cached placements; nodes without
    /// their own box (inline text-run elements) fall back to one scan of text runs.
    pub fn client_boxes_for(
        &self,
        scroll: (f32, f32),
        offsets: &dyn ElementScroll,
        nodes: &[NodeId],
    ) -> HashMap<NodeId, ClientBox> {
        if nodes.is_empty() {
            return HashMap::new();
        }
        let boxes = self.placements(scroll.0, scroll.1, Some(offsets));
        let mut result = HashMap::with_capacity(nodes.len());
        let mut clip_cache: HashMap<usize, Option<Rect>> = HashMap::new();
        let mut chain: Vec<usize> = Vec::new();
        let compute_self_clip = |start: usize,
                                 cache: &mut HashMap<usize, Option<Rect>>,
                                 chain: &mut Vec<usize>|
         -> Option<Rect> {
            chain.clear();
            let mut cur = Some(start);
            let mut acc: Option<Rect> = None;
            while let Some(i) = cur {
                if let Some(&cached) = cache.get(&i) {
                    acc = cached;
                    break;
                }
                chain.push(i);
                if boxes.node(i).is_fixed {
                    break;
                }
                cur = boxes.item(i).clip_parent;
            }
            for &i in chain.iter().rev() {
                let place = boxes.get(i);
                let ln = place.node;
                if ln.style.overflow_hidden {
                    let extent = Rect {
                        x: -1e9,
                        y: -1e9,
                        width: 2e9,
                        height: 2e9,
                    };
                    let local =
                        overflow_bounds(&ln.style, place.client_rect(ln.dims.padding_box()), extent);
                    let padding = mapped(local, place.world);
                    acc = Some(acc.map_or(padding, |prev| intersect(padding, prev)));
                }
                cache.insert(i, acc);
            }
            acc
        };

        let mut missing_inline: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
        for &id in nodes {
            if result.contains_key(&id) {
                continue;
            }
            if let Some(&idx) = self.dom_to_index.get(&id) {
                let place = boxes.get(idx);
                let ln = place.node;
                let ancestor = if ln.is_fixed {
                    None
                } else {
                    place
                        .clip_parent
                        .and_then(|p| compute_self_clip(p, &mut clip_cache, &mut chain))
                };
                let border = place.client_rect(ln.dims.border_box());
                let bounds = mapped(border, place.world);
                result.insert(
                    id,
                    ClientBox {
                        bounds,
                        border,
                        clip: ancestor,
                        content: place.client_rect(ln.dims.content),
                    },
                );
            } else if self.node_bounds.contains_key(&id) {
                missing_inline.insert(id);
            }
        }

        if !missing_inline.is_empty() {
            for idx in 0..boxes.len() {
                let ln = boxes.node(idx);
                if ln.text_runs.is_empty() {
                    continue;
                }
                let mut self_clip_computed: Option<Option<Rect>> = None;
                for run in &ln.text_runs {
                    if run.style_node == NodeId(0)
                        || Some(run.style_node) == ln.dom_node
                        || !missing_inline.contains(&run.style_node)
                    {
                        continue;
                    }
                    if let Some(r) = self.node_bounds.get(&run.style_node) {
                        let place = boxes.get(idx);
                        let clip = *self_clip_computed
                            .get_or_insert_with(|| compute_self_clip(idx, &mut clip_cache, &mut chain));
                        let mut rect = place.client_rect(*r);
                        rect.x -= place.local_x;
                        rect.y -= place.local_y;
                        result.insert(
                            run.style_node,
                            ClientBox {
                                bounds: mapped(rect, place.world),
                                border: rect,
                                content: rect,
                                clip,
                            },
                        );
                        missing_inline.remove(&run.style_node);
                        if missing_inline.is_empty() {
                            return result;
                        }
                    }
                }
            }
        }

        result
    }

    /// Map selected portions of text runs from page coordinates to client
    /// coordinates, using the same placement as painting. Range rectangles
    /// remain measurable outside a scrollport and are therefore not clipped.
    pub fn selected_text_rects(
        &self,
        scroll: (f32, f32),
        offsets: &dyn ElementScroll,
        mut select: impl FnMut(&crate::TextRun) -> Option<Rect>,
    ) -> Vec<(NodeId, Rect)> {
        let boxes = self.placements(scroll.0, scroll.1, Some(offsets));
        let mut out = Vec::new();
        for index in 0..boxes.len() {
            for run in &boxes.node(index).text_runs {
                if let Some(fragment) = select(run) {
                    let place = boxes.get(index);
                    let mut rect = place.client_rect(fragment);
                    rect.x -= place.local_x;
                    rect.y -= place.local_y;
                    out.push((run.text_node, mapped(rect, place.world)));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        LayoutContext, PaintWebpageParams, Rect, build_layout_tree, hit_test_webpage,
        paint_webpage,
    };
    use ferrum_css::{InteractionState, MediaViewport, compute_styles, parse_stylesheet};
    use ferrum_html::{Namespace, NodeId, ShadowRoot, parse_html};
    use ferrum_image::{ImageResource, RgbaImage};
    use ferrum_render::{FontSystem, Painter};
    use std::collections::HashMap;

    fn solid_img(w: u32, h: u32, rgba: [u8; 4]) -> ImageResource {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set_pixel(x, y, rgba);
            }
        }
        ImageResource::from(img)
    }

    fn render_scene(
        html: &str,
        css: &str,
        images: &HashMap<String, ImageResource>,
        w: u32,
        h: u32,
    ) -> (ferrum_html::Document, crate::LayoutTree, Painter) {
        render_scene_scrolled(html, css, images, w, h, 0.0)
    }

    fn render_scene_scrolled(
        html: &str,
        css: &str,
        images: &HashMap<String, ImageResource>,
        w: u32,
        h: u32,
        scroll_y: f32,
    ) -> (ferrum_html::Document, crate::LayoutTree, Painter) {
        let doc = parse_html(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: w as f32,
                height: h as f32,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images,
            viewport_w: w as f32,
            viewport_h: h as f32,
        });
        let mut painter = Painter::new(w, h);
        let mut svg_cache = HashMap::new();
        paint_webpage(
            &mut painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                styles: &styles,
                layout: &tree,
                images,
                frame_surfaces: None,
                svg_cache: &mut svg_cache,
                viewport_rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: w as f32,
                    height: h as f32,
                },
                scroll_x: 0.0,
                scroll_y,
                zoom: 1.0,
                animation_time_ms: 0.0,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );
        (doc, tree, painter)
    }

    fn rgb_at(p: &Painter, x: usize, y: usize) -> (u8, u8, u8) {
        let px = p.pixels[y * p.width as usize + x];
        (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
    }

    #[test]
    fn scrollbar_covers_positioned_content_but_not_a_later_overlay() {
        for z in ["", "z-index:3"] {
            let html = format!(r#"<body style="margin:0">
                <div style="position:relative;width:100px;height:100px;overflow:auto">
                    <div style="height:200px"></div>
                    <div style="position:absolute;inset:0;background:aqua;{z}"></div>
                </div>
                <div style="position:absolute;left:0;top:20px;width:100px;height:10px;background:red;{z}"></div>
            </body>"#);
            let (_, _, painter) = render_scene(&html, "", &HashMap::new(), 160, 160);
            assert_eq!(rgb_at(&painter, 80, 12), (0, 255, 255));
            let thumb = rgb_at(&painter, 94, 12);
            assert!(thumb.0 > 20 && thumb.1 < 240 && thumb.2 > 150, "{z}: {thumb:?}");
            assert_eq!(rgb_at(&painter, 94, 25), (255, 0, 0), "{z}");
        }
    }

    #[test]
    fn viewport_fixed_descendant_does_not_raise_the_scrollbar() {
        let html = r#"<body style="margin:0">
            <div style="position:relative;width:100px;height:100px;overflow:auto">
                <div style="height:200px"></div>
                <div style="position:fixed;left:0;top:0;width:100px;height:50px;background:red;z-index:5"></div>
            </div>
        </body>"#;
        let (_, _, painter) = render_scene(html, "", &HashMap::new(), 160, 160);
        assert_eq!(rgb_at(&painter, 94, 15), (255, 0, 0));
    }

    #[test]
    fn negative_z_image_inside_stacking_modal_stays_visible_behind_translucent_grid() {
        let mut images = HashMap::new();
        // Vivid orange-red photo representing the puzzle image layer
        images.insert("/puzzle.png".into(), solid_img(150, 150, [240, 80, 30, 255]));

        let triggers = [
            "transform: translate3d(0,0,0)",
            "will-change: transform",
            "contain: layout paint",
            "backdrop-filter: blur(4px)",
            "clip-path: inset(0 round 8px)",
            "mix-blend-mode: multiply",
            "perspective: 500px",
            "transform-style: preserve-3d",
            "isolation: isolate",
            "z-index: 0",
        ];

        for trigger in triggers {
            let html = r#"<html><body style="margin:0;background:#888">
                <div class="card">
                    <div class="stage">
                        <img class="photo" src="/puzzle.png">
                        <div class="grid">
                            <button class="tile"></button>
                            <button class="tile"></button>
                            <button class="tile"></button>
                            <button class="tile"></button>
                            <button class="tile"></button>
                            <button class="tile selected"></button>
                            <button class="tile"></button>
                            <button class="tile"></button>
                            <button class="tile"></button>
                        </div>
                    </div>
                </div>
            </body></html>"#;
            let css = format!(
                r#"
                * {{ box-sizing: border-box; }}
                .card {{
                    position: relative;
                    width: 170px;
                    height: 170px;
                    padding: 10px;
                    background: #ffffff;
                    border-radius: 8px;
                    {trigger};
                }}
                .stage {{ position: relative; width: 150px; height: 150px; }}
                .photo {{
                    position: absolute;
                    inset: 0;
                    width: 100%;
                    height: 100%;
                    z-index: -1;
                }}
                .grid {{
                    display: grid;
                    grid-template-columns: repeat(3, 50px);
                    grid-template-rows: repeat(3, 50px);
                    width: 150px;
                    height: 150px;
                }}
                .tile {{
                    background: transparent;
                    border: none;
                    padding: 0;
                    margin: 0;
                }}
                .tile.selected {{
                    background: rgba(59, 130, 246, 0.4);
                    border: 1px solid #2563eb;
                }}
                "#
            );
            let (_, _, painter) = render_scene(html, &css, &images, 200, 200);
            // Tile (0,0) center at (10 + 25, 10 + 25) = (35, 35) must show vivid orange-red image, NOT white!
            let unselected = rgb_at(&painter, 35, 35);
            assert_eq!(
                unselected,
                (240, 80, 30),
                "trigger `{trigger}`: unselected tile hid negative-z image behind white card (got {unselected:?})"
            );
            // Selected tile (row=1, col=2) center at (10 + 125, 10 + 75) = (135, 85) must blend blue over orange, NOT over white!
            let selected = rgb_at(&painter, 135, 85);
            assert!(
                selected.0 > 130 && selected.0 < 190 && selected.2 > 100 && selected.2 < 140,
                "trigger `{trigger}`: selected tile should blend blue over orange image, got {selected:?}"
            );
        }
    }

    #[test]
    fn body_propagated_bg_paints_behind_negative_z_and_block_replaced_above_sibling_bg() {
        let mut images = HashMap::new();
        images.insert("/duck.png".into(), solid_img(60, 60, [20, 180, 90, 255]));

        // 1. Body's opaque white background propagates to the root canvas behind z-index: -1
        let html_neg = r#"<html><body style="margin:0;background:#ffffff">
            <div style="position:absolute;top:10px;left:10px;width:50px;height:50px;z-index:-1;background:#ef4444"></div>
        </body></html>"#;
        let (_, _, painter) = render_scene(html_neg, "", &images, 120, 120);
        assert_eq!(
            rgb_at(&painter, 30, 30),
            (0xEF, 0x44, 0x44),
            "z-index: -1 child must paint in front of propagated body canvas background"
        );

        // 2. CSS 2.2 Appendix E Step 7 > Step 4: block-level replaced <img> paints above overlapping sibling block bg
        let html_img = r#"<html><body style="margin:0">
            <img id="pic" src="/duck.png" style="display:block;width:60px;height:60px">
            <div id="cover" style="margin-top:-60px;width:60px;height:60px;background:#ffffff"></div>
        </body></html>"#;
        let (doc, tree, painter2) = render_scene(html_img, "", &images, 120, 120);
        assert_eq!(
            rgb_at(&painter2, 30, 30),
            (20, 180, 90),
            "display:block <img> replaced content must paint above overlapping sibling block background"
        );
        let hit = hit_test_webpage(
            &doc,
            &tree,
            Rect { x: 0.0, y: 0.0, width: 120.0, height: 120.0 },
            30.0,
            30.0,
            0.0,
            0.0,
            1.0,
        )
        .expect("should hit block-level replaced img");
        assert_eq!(hit.node, doc.get_element_by_id("pic").unwrap());
    }

    #[test]
    fn appearance_none_checkbox_grid_stays_transparent_over_image() {
        let mut images = HashMap::new();
        images.insert("/img.png".into(), solid_img(90, 90, [220, 40, 120, 255]));
        let html = r#"<html><body style="margin:0;background:#fff">
            <div style="position:relative;width:90px;height:90px">
                <img src="/img.png" style="position:absolute;inset:0;width:100%;height:100%">
                <div style="position:relative;display:grid;grid-template-columns:repeat(3,30px);grid-template-rows:repeat(3,30px)">
                    <input type="checkbox" style="appearance:none;width:30px;height:30px;margin:0">
                    <input type="checkbox" style="appearance:none;width:30px;height:30px;margin:0;background:rgba(59,130,246,0.5)">
                </div>
            </div>
        </body></html>"#;
        let (_, _, painter) = render_scene(html, "", &images, 120, 120);
        // Unchecked appearance:none checkbox without explicit background must show magenta image underneath
        assert_eq!(rgb_at(&painter, 15, 15), (220, 40, 120));
        // Semi-transparent blue checkbox blends over magenta image (R ~ 140, B ~ 183)
        let blended = rgb_at(&painter, 45, 15);
        assert!(blended.0 > 120 && blended.0 < 160 && blended.2 > 160 && blended.2 < 205);
    }

    #[test]
    fn mask_gradient_preserves_bg_before_pseudo_negative_z_and_fixed_sticky_rects() {
        let mut images = HashMap::new();
        images.insert("/tile.png".into(), solid_img(40, 40, [16, 185, 129, 255]));
        let html = r#"<html><body style="margin:0;background:#fff">
            <div id="hdr" style="position:fixed;top:0;left:0;width:200px;height:20px;background:#111"></div>
            <div id="mg" style="margin-top:25px;width:40px;height:40px;background:#10b981;mask-image:linear-gradient(black,transparent)"></div>
            <div id="card" class="card"></div>
            <div style="height:200px"><div id="stk" style="position:sticky;top:20px;height:15px;background:#333"></div></div>
        </body></html>"#;
        let css = r#"
            .card {
                position: relative;
                width: 40px;
                height: 40px;
                background: #ffffff;
                will-change: transform;
            }
            .card::before {
                content: "";
                position: absolute;
                inset: 0;
                z-index: -1;
                background-image: url('/tile.png');
                background-size: cover;
            }
        "#;
        let (_, tree, painter) = render_scene(html, css, &images, 200, 200);
        // Sample the 40px alpha ramp at pixel centers. The solid background
        // is visible through the mask and blends progressively into white.
        assert_eq!(rgb_at(&painter, 20, 25), (19, 186, 130));
        assert_eq!(rgb_at(&painter, 20, 45), (139, 221, 194));
        assert_eq!(rgb_at(&painter, 20, 64), (252, 254, 254));
        // ::before with z-index: -1 inside will-change: transform white card stays visible
        assert_eq!(rgb_at(&painter, 20, 85), (16, 185, 129));
        // fixed_or_sticky_rects returns both fixed and sticky overlays
        let rects = tree.fixed_or_sticky_rects(0.0, 0.0, None);
        assert!(rects.len() >= 2, "expected fixed and sticky rects, got {}", rects.len());
        assert!(!tree.has_fixed_background());
    }

    #[test]
    fn wave3_inset_centering_button_stretch_top_layer_clip_and_accent_color() {
        let images = HashMap::new();
        let mut doc = parse_html(
            r#"<html><body style="margin:0;background:#fff">
                <div id="stage" style="position:relative;width:200px;height:120px">
                    <div id="centered" style="position:absolute;inset:0;margin:auto;width:80px;height:40px;background:#1d4ed8"></div>
                    <button id="pe_btn" style="position:absolute;inset:30px 20px;margin:0;border:0;background:#dc2626">OK</button>
                    <div id="shield" style="position:absolute;inset:0;pointer-events:none;z-index:5"></div>
                </div>
                <div id="fit_wrap" style="width:200px">
                    <div id="fit_box" style="width:fit-content;margin:0 auto;height:20px"><div style="width:60px;height:20px"></div></div>
                </div>
                <div style="position:relative;width:48px;height:48px;background:#111111">
                    <input id="clipped_cb" type="checkbox" style="position:absolute;inset:0;width:48px;height:48px;margin:0;clip:rect(0,0,0,0);clip-path:inset(50%)">
                </div>
                <input id="green_cb" type="checkbox" checked style="width:20px;height:20px;margin:0;accent-color:#16a34a">
                <aside id="sidebar" style="position:fixed;top:80px;left:55px;width:45px;height:60px;z-index:99999;background:#202124"></aside>
                <div style="transform:translateX(10px);overflow:hidden;width:10px;height:10px">
                    <dialog id="modal" style="width:120px;height:60px;padding:0;border:0;background:#00ff00"></dialog>
                </div>
                <div style="position:fixed;top:0;right:0;width:20px;height:20px;overflow-y:auto">
                    <div style="height:2000px"></div>
                </div>
            </body></html>"#,
        );
        let modal_id = doc.get_element_by_id("modal").unwrap();
        doc.show_modal_dialog(modal_id);

        let styles = compute_styles(
            &doc,
            &[parse_stylesheet("")],
            MediaViewport { width: 240.0, height: 220.0, dark_mode: false, reduced_motion: false },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 240.0,
            viewport_h: 220.0,
        });

        // 1. `inset: 0; margin: auto` centers both horizontally AND vertically
        let c = tree.node_bounds[&doc.get_element_by_id("centered").unwrap()];
        assert!((c.x - 60.0).abs() <= 1.0 && (c.y - 40.0).abs() <= 1.0, "centered={c:?}");

        // 2. `<button style="position:absolute; inset:30px 20px">` stretches to 160x60 AND receives click through pointer-events:none shield
        let pb = tree.node_bounds[&doc.get_element_by_id("pe_btn").unwrap()];
        assert!((pb.x - 20.0).abs() <= 1.0 && (pb.y - 30.0).abs() <= 1.0 && (pb.width - 160.0).abs() <= 1.0 && (pb.height - 60.0).abs() <= 1.0, "pe_btn={pb:?}");
        let hit = hit_test_webpage(
            &doc,
            &tree,
            Rect { x: 0.0, y: 0.0, width: 240.0, height: 220.0 },
            150.0,
            60.0,
            0.0,
            0.0,
            1.0,
        )
        .expect("click should pass through pointer-events:none shield");
        assert_eq!(hit.node, doc.get_element_by_id("pe_btn").unwrap());

        // 3. Normal-flow `width: fit-content; margin: 0 auto` centers horizontally
        let fb = tree.node_bounds[&doc.get_element_by_id("fit_box").unwrap()];
        assert!((fb.x - 70.0).abs() <= 1.0 && (fb.width - 60.0).abs() <= 1.0, "fit_box={fb:?}");

        // 4. `position: fixed` modal subtree with 2000px child must NOT inflate document content_height!
        assert!(tree.content_height <= 240.0, "fixed modal inflated content_height to {}", tree.content_height);

        // 5. Modal `<dialog>` centers in viewport (240x220 -> x=60, y=80) and paints ABOVE z:99999 fixed sidebar
        let mb = tree.node_bounds[&modal_id];
        assert!((mb.x - 60.0).abs() <= 1.0 && (mb.y - 80.0).abs() <= 1.0, "modal={mb:?}");

        let mut painter = Painter::new(240, 220);
        let mut svg_cache = HashMap::new();
        paint_webpage(
            &mut painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                styles: &styles,
                layout: &tree,
                images: &images,
                frame_surfaces: None,
                svg_cache: &mut svg_cache,
                viewport_rect: Rect { x: 0.0, y: 0.0, width: 240.0, height: 220.0 },
                scroll_x: 0.0,
                scroll_y: 0.0,
                zoom: 1.0,
                animation_time_ms: 0.0,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );

        // Modal green (#00ff00) at (70, 90) directly over z:99999 fixed sidebar (x=55..100, y=80..140)
        assert_eq!(rgb_at(&painter, 70, 90), (0, 255, 0));

        // 6. Clipped 48x48 checkbox (`clip: rect(0,0,0,0); clip-path: inset(50%)`) paints NOTHING over #111111 box!
        let cb_rect = tree.node_bounds[&doc.get_element_by_id("clipped_cb").unwrap()];
        assert_eq!(
            rgb_at(&painter, (cb_rect.x + 24.0) as usize, (cb_rect.y + 24.0) as usize),
            (0x11, 0x11, 0x11),
            "clipped checkbox must not paint white square"
        );

        // 7. Checked checkbox with `accent-color: #16a34a` paints green!
        let gcb = tree.node_bounds[&doc.get_element_by_id("green_cb").unwrap()];
        assert_eq!(
            rgb_at(&painter, (gcb.x + 2.0) as usize, (gcb.y + 2.0) as usize),
            (0x16, 0xa3, 0x4a),
            "accent-color checkbox must paint green"
        );
    }

    #[test]
    fn clip_path_circle_polygon_and_rounded_inset_clip_paint_and_hit_testing() {
        let html = r#"<html><body style="margin:0;background:#ffffff">
            <div id="circ" style="position:absolute;left:0;top:0;width:100px;height:100px;background:#ff0000;clip-path:circle(50% at 50% 50%)"></div>
            <div id="poly" style="position:absolute;left:100px;top:0;width:100px;height:100px;background:#0000ff;clip-path:polygon(0 0, 100% 0, 0 100%)"></div>
            <div id="parent_clip" style="position:absolute;left:0;top:100px;width:100px;height:100px;clip-path:circle(50% at 50% 50%)">
                <div id="child_fill" style="width:100px;height:100px;background:#00ff00"></div>
            </div>
            <div id="inset_round" style="position:absolute;left:100px;top:100px;width:100px;height:100px;background:#ff00ff;clip-path:inset(10px round 30px)"></div>
            <div id="scaled_parent" style="position:absolute;left:0;top:200px;width:100px;height:100px;clip-path:circle(50% at 50% 50%)">
                <div id="scaled_child" style="width:100px;height:100px;background:#ff0000;transform:scale(0.5)"></div>
            </div>
            <div id="outer_rel" style="position:relative;left:100px;top:200px;width:100px;height:100px">
                <div id="static_clip_abs" style="width:100px;height:100px;clip-path:circle(50% at 50% 50%)">
                    <div id="abs_child" style="position:absolute;left:0;top:0;width:100px;height:100px;background:#ff8800"></div>
                </div>
            </div>
            <div id="static_clip_fix" style="position:absolute;left:0;top:300px;width:100px;height:100px;clip-path:circle(50% at 50% 50%)">
                <div id="fix_child" style="position:fixed;left:0;top:300px;width:100px;height:100px;background:#0088ff"></div>
            </div>
            <div id="evenodd_hole" style="position:absolute;left:100px;top:300px;width:100px;height:100px;background:#aa00ff;clip-path:polygon(evenodd, 0 0, 100% 0, 100% 100%, 0 100%, 0 0, 25% 25%, 75% 25%, 75% 75%, 25% 75%, 25% 25%)"></div>
            <div id="filtered_clip" style="position:absolute;left:0;top:400px;width:100px;height:100px;clip-path:circle(20px at 50% 50%);filter:drop-shadow(45px 0px 0px #0000ff)">
                <div id="filtered_src" style="position:absolute;left:0;top:40px;width:10px;height:20px;background:#ff0000"></div>
            </div>
        </body></html>"#;
        let doc = parse_html(html);
        let styles = compute_styles(
            &doc,
            &[parse_stylesheet("")],
            MediaViewport { width: 200.0, height: 500.0, dark_mode: false, reduced_motion: false },
            &InteractionState::default(),
        );
        let images = HashMap::new();
        let mut fonts = FontSystem::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 200.0,
            viewport_h: 500.0,
        });
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 500.0 };
        let mut painter = Painter::new(200, 500);
        let mut svg_cache = HashMap::new();
        paint_webpage(
            &mut painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                styles: &styles,
                layout: &tree,
                images: &images,
                frame_surfaces: None,
                svg_cache: &mut svg_cache,
                viewport_rect: vp,
                scroll_x: 0.0,
                scroll_y: 0.0,
                zoom: 1.0,
                animation_time_ms: 0.0,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );
        let hit_at = |x: f32, y: f32| {
            hit_test_webpage(&doc, &tree, vp, x, y, 0.0, 0.0, 1.0).map(|h| h.node)
        };
        let circ = doc.get_element_by_id("circ").unwrap();
        let poly = doc.get_element_by_id("poly").unwrap();
        let parent_clip = doc.get_element_by_id("parent_clip").unwrap();
        let child_fill = doc.get_element_by_id("child_fill").unwrap();
        let inset_round = doc.get_element_by_id("inset_round").unwrap();

        // 1. circle(50% at 50% 50%): center (50,50) painted & hit; corner (95,95) excluded.
        assert_eq!(rgb_at(&painter, 50, 50), (255, 0, 0));
        assert_eq!(rgb_at(&painter, 95, 95), (255, 255, 255));
        assert_eq!(hit_at(50.0, 50.0), Some(circ));
        assert_ne!(hit_at(95.0, 95.0), Some(circ));

        // 2. polygon(0 0, 100% 0, 0 100%): upper-left (120,20) painted & hit; lower-right (180,80) excluded.
        assert_eq!(rgb_at(&painter, 120, 20), (0, 0, 255));
        assert_eq!(rgb_at(&painter, 180, 80), (255, 255, 255));
        assert_eq!(hit_at(120.0, 20.0), Some(poly));
        assert_ne!(hit_at(180.0, 80.0), Some(poly));

        // 3. Descendant clipped by ancestor circle: center (50,150) green & hits child; corner (95,195) white & misses both.
        assert_eq!(rgb_at(&painter, 50, 150), (0, 255, 0));
        assert_eq!(rgb_at(&painter, 95, 195), (255, 255, 255));
        assert_eq!(hit_at(50.0, 150.0), Some(child_fill));
        assert_ne!(hit_at(95.0, 195.0), Some(child_fill));
        assert_ne!(hit_at(95.0, 195.0), Some(parent_clip));

        // 4. inset(10px round 30px): center (150,150) magenta & hits; rounded corner cutout (112,112) white & misses.
        assert_eq!(rgb_at(&painter, 150, 150), (255, 0, 255));
        assert_eq!(rgb_at(&painter, 112, 112), (255, 255, 255));
        assert_eq!(hit_at(150.0, 150.0), Some(inset_round));
        assert_ne!(hit_at(112.0, 112.0), Some(inset_round));

        // 5. Transformed child inside circle-clipped parent: scale(0.5) maps [0,100]^2 -> [25,75]^2,
        //    so (26, 226) is inside both the scaled child and the parent's circle (not clipped in untransformed space!).
        let scaled_child = doc.get_element_by_id("scaled_child").unwrap();
        assert_eq!(rgb_at(&painter, 26, 226), (255, 0, 0));
        assert_eq!(rgb_at(&painter, 50, 250), (255, 0, 0));
        assert_eq!(rgb_at(&painter, 95, 295), (255, 255, 255));
        assert_eq!(hit_at(26.0, 226.0), Some(scaled_child));
        assert_ne!(hit_at(95.0, 295.0), Some(scaled_child));

        // 6. Out-of-flow `position: absolute` child whose containing block lies outside the
        //    statically positioned `clip-path: circle(50%)` parent must still be clipped.
        let abs_child = doc.get_element_by_id("abs_child").unwrap();
        assert_eq!(rgb_at(&painter, 150, 250), (255, 0x88, 0));
        assert_eq!(rgb_at(&painter, 195, 295), (255, 255, 255));
        assert_eq!(hit_at(150.0, 250.0), Some(abs_child));
        assert_ne!(hit_at(195.0, 295.0), Some(abs_child));

        // 7. Out-of-flow `position: fixed` child inside `clip-path: circle(50%)` parent must still be clipped.
        let fix_child = doc.get_element_by_id("fix_child").unwrap();
        assert_eq!(rgb_at(&painter, 50, 350), (0, 0x88, 255));
        assert_eq!(rgb_at(&painter, 95, 395), (255, 255, 255));
        assert_eq!(hit_at(50.0, 350.0), Some(fix_child));
        assert_ne!(hit_at(95.0, 395.0), Some(fix_child));

        // 8. `polygon(evenodd, ...)` with same-winding outer and inner contours leaves the center hole transparent & non-interactive.
        let evenodd_hole = doc.get_element_by_id("evenodd_hole").unwrap();
        assert_eq!(rgb_at(&painter, 110, 350), (0xaa, 0, 255));
        assert_eq!(rgb_at(&painter, 150, 350), (255, 255, 255));
        assert_eq!(hit_at(110.0, 350.0), Some(evenodd_hole));
        assert_ne!(hit_at(150.0, 350.0), Some(evenodd_hole));

        // 9. `clip-path` + `filter: drop-shadow(...)`: child outside circle still casts its shadow
        //    into the circle, while the child itself outside the circle is clipped away after filtering.
        let filtered_src = doc.get_element_by_id("filtered_src").unwrap();
        assert_eq!(rgb_at(&painter, 5, 450), (255, 255, 255));
        assert_eq!(rgb_at(&painter, 50, 450), (0, 0, 255));
        assert_ne!(hit_at(5.0, 450.0), Some(filtered_src));
    }

    #[test]
    fn client_boxes_for_matches_client_boxes() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="outer" style="width:200px;height:120px;overflow:auto">
                <div id="inner" style="width:180px;height:80px;overflow:hidden;padding:5px">
                    <div id="target" style="width:100px;height:200px">
                        <span id="inline">hello world</span>
                    </div>
                    <div id="fixed_in_clip" style="position:fixed;left:10px;top:15px;width:40px;height:30px"></div>
                </div>
                <div style="height:400px"></div>
            </div>
            <div id="shifted" style="transform:translate(12px, 8px);width:60px;height:50px"></div>
        </body></html>"#;
        let images = HashMap::new();
        let (doc, tree, _) = render_scene(html, "", &images, 320, 240);
        let outer = doc.get_element_by_id("outer").unwrap();
        let inner = doc.get_element_by_id("inner").unwrap();
        let target = doc.get_element_by_id("target").unwrap();
        let inline = doc.get_element_by_id("inline").unwrap();
        let fixed = doc.get_element_by_id("fixed_in_clip").unwrap();
        let shifted = doc.get_element_by_id("shifted").unwrap();

        let mut offsets_y = HashMap::new();
        offsets_y.insert(outer, 35.0);
        let offsets_x = HashMap::new();
        let axes = crate::ScrollAxes { x: &offsets_x, y: &offsets_y };
        let scroll = (4.0, 10.0);

        let full = tree.client_boxes(scroll, &axes);
        let queried = [outer, inner, target, inline, fixed, shifted];
        let partial = tree.client_boxes_for(scroll, &axes, &queried);
        assert_eq!(partial.len(), queried.len());
        let eq_rect = |a: Rect, b: Rect| {
            (a.x - b.x).abs() < 1e-3
                && (a.y - b.y).abs() < 1e-3
                && (a.width - b.width).abs() < 1e-3
                && (a.height - b.height).abs() < 1e-3
        };
        for id in queried {
            let a = full[&id];
            let b = partial[&id];
            assert!(eq_rect(a.bounds, b.bounds), "bounds mismatch for {id:?}: {a:?} vs {b:?}");
            assert!(eq_rect(a.border, b.border), "border mismatch for {id:?}: {a:?} vs {b:?}");
            assert!(eq_rect(a.content, b.content), "content mismatch for {id:?}: {a:?} vs {b:?}");
            match (a.clip, b.clip) {
                (None, None) => {}
                (Some(ca), Some(cb)) => {
                    assert!(eq_rect(ca, cb), "clip mismatch for {id:?}: {ca:?} vs {cb:?}");
                }
                _ => panic!("clip presence mismatch for {id:?}: {:?} vs {:?}", a.clip, b.clip),
            }
        }
        assert!(tree.client_boxes_for(scroll, &axes, &[]).is_empty());
    }

    #[test]
    fn outline_offscreen_layer_not_clipped_and_paints_over_child_content() {
        let html = r#"<!doctype html><html><body style="margin:0;background:#fff">
            <div id="layer" style="margin:20px;width:40px;height:40px;background:#00f;opacity:0.5;outline:10px solid #0f0"></div>
            <div id="parent" style="margin:20px;width:60px;height:40px;outline:6px solid #00ff00;outline-offset:-6px">
                <div style="width:60px;height:40px;background:#ff0000"></div>
            </div>
            <div id="host" style="display:contents"></div>
        </body></html>"#;
        let css = r#"
            #host::after { content: "x"; position: absolute; left: 10px; top: 150px; width: 20px; height: 20px; background: #0000ff; }
        "#;
        let images = HashMap::new();
        let (_, _, painter) = render_scene(html, css, &images, 200, 200);
        // 1. Offscreen opacity layer outline outside border-box (at x=15, y=40 -> 5px outside left edge x=20).
        let (r, g, b) = rgb_at(&painter, 15, 40);
        assert!(g > 200 && r < 180 && b < 180, "opacity layer outline was clipped: rgb=({r},{g},{b})");
        // 2. Parent's negative-offset outline paints ON TOP of child's red background (at x=23, y=100).
        assert_eq!(rgb_at(&painter, 23, 100), (0, 255, 0));
        // 3. `display: contents` element still generates out-of-flow `::after` box (at x=15, y=155).
        assert_eq!(rgb_at(&painter, 15, 155), (0, 0, 255));
    }

    #[test]
    fn first_line_rewraps_and_updates_line_height_and_flattened_float_pseudo_floats() {
        // 1. Enlarged `::first-line` must re-wrap overflow words onto line 1 with base style
        //    and advance line 1's Y coordinate below line 0's enlarged height (zero overlap).
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="fl" style="width:90px;font-size:16px;line-height:20px">alpha beta gamma</div>
            <div id="wrap" style="width:200px"><span id="dc" style="display:contents"></span><span id="beside">hello</span></div>
        </body></html>"#;
        let css = r#"
            #fl::first-line { font-size: 36px; line-height: 44px; letter-spacing: 6px; }
            #dc::before { content: ""; display: block; float: left; width: 50px; height: 50px; background: #00aa00; }
        "#;
        let images = HashMap::new();
        let (doc, tree, _) = render_scene(html, css, &images, 300, 300);

        fn find_node(
            n: &crate::LayoutNode,
            id: ferrum_html::NodeId,
        ) -> Option<&crate::LayoutNode> {
            if n.dom_node == Some(id) {
                return Some(n);
            }
            n.children.iter().find_map(|c| find_node(c, id))
        }

        let fl_id = doc.get_element_by_id("fl").unwrap();
        let fl_node = find_node(&tree.root, fl_id).unwrap();
        assert!(fl_node.text_runs.len() >= 2, "expected multiple runs in #fl");
        let first_y = fl_node.text_runs[0].rect.y;
        assert!((fl_node.text_runs[0].style.font_size - 36.0).abs() < 0.1);
        let wrapped = fl_node
            .text_runs
            .iter()
            .find(|r| r.rect.y > first_y + 1.0)
            .expect("enlarged ::first-line must wrap remaining words onto a second line");
        assert!(
            (wrapped.style.font_size - 16.0).abs() < 0.1,
            "wrapped line 1 must revert to base font-size 16px, got {}",
            wrapped.style.font_size
        );
        assert!(
            wrapped.rect.y >= first_y + 40.0,
            "line 1 y={} must clear enlarged line 0 (y={} + ~44px)",
            wrapped.rect.y,
            first_y
        );

        // 2. Flattened floating `::before` on `display: contents` must place following text
        //    alongside the 50px float rather than pushing it below y=50px.
        let wrap_id = doc.get_element_by_id("wrap").unwrap();
        let wrap_node = find_node(&tree.root, wrap_id).unwrap();
        let run = wrap_node
            .text_runs
            .iter()
            .find(|r| r.text.contains("hello"))
            .expect("expected 'hello' run inside #wrap");
        assert!(
            run.rect.x >= wrap_node.dims.content.x + 49.0,
            "expected 'hello' beside 50px float, got x={} (wrap.x={})",
            run.rect.x,
            wrap_node.dims.content.x
        );
        assert!(
            run.rect.y < wrap_node.dims.content.y + 20.0,
            "expected 'hello' on top line beside float, got y={} (wrap.y={})",
            run.rect.y,
            wrap_node.dims.content.y
        );
    }

    #[test]
    fn first_line_not_repeated_after_block_child_and_atomic_pseudo_keeps_aspect_ratio() {
        let html = r#"<!doctype html><html><body style="margin:0;background:#fff">
            <div id="p" style="font-size:16px;color:#000">before<div>middle</div>after</div>
            <div id="sq"></div>
        </body></html>"#;
        let css = r#"
            #p::first-line { color: #ff0000; font-size: 30px; }
            #p::first-letter { font-size: 40px; }
            #sq::before { content: ""; display: inline-block; width: 40px; aspect-ratio: 1; background: #ff0000; }
        "#;
        let images = HashMap::new();
        let (doc, tree, painter) = render_scene(html, css, &images, 200, 200);

        fn find_node(
            n: &crate::LayoutNode,
            id: ferrum_html::NodeId,
        ) -> Option<&crate::LayoutNode> {
            if n.dom_node == Some(id) {
                return Some(n);
            }
            n.children.iter().find_map(|c| find_node(c, id))
        }

        let p_node = find_node(&tree.root, doc.get_element_by_id("p").unwrap()).unwrap();
        let before_first = p_node
            .text_runs
            .iter()
            .find(|r| r.text == "b")
            .expect("expected 'b' ::first-letter run");
        let after_run = p_node
            .text_runs
            .iter()
            .find(|r| r.text == "after")
            .expect("expected intact 'after' run (not split by ::first-letter)");
        assert!((before_first.style.font_size - 40.0).abs() < 0.1);
        assert!(
            (after_run.style.font_size - 16.0).abs() < 0.1,
            "after-block batch must not inherit ::first-line font-size 30px, got {}",
            after_run.style.font_size
        );
        assert_eq!(after_run.style.color, ferrum_css::CssColor::rgb(0, 0, 0));

        // Atomic `inline-block` pseudo-element with `width: 40px; aspect-ratio: 1` must be 40x40 red.
        let sq_node = find_node(&tree.root, doc.get_element_by_id("sq").unwrap()).unwrap();
        let pb = sq_node.children.first().expect("expected ::before atomic box");
        assert!((pb.dims.content.width - 40.0).abs() < 0.1);
        assert!((pb.dims.content.height - 40.0).abs() < 0.1);
        let px_x = (pb.dims.content.x + 20.0) as usize;
        let px_y = (pb.dims.content.y + 20.0) as usize;
        assert_eq!(rgb_at(&painter, px_x, px_y), (255, 0, 0));
    }

    #[test]
    fn paint_only_style_patch_keeps_band_index_and_stacking_change_drops_it() {
        let mut html = String::from("<body style=\"margin:0\">");
        for i in 0..300 {
            html.push_str(&format!(
                "<div id='n{i}' style='height:4px;background:rgb(10,20,30)'></div>"
            ));
        }
        html.push_str("</body>");
        let doc = parse_html(&html);
        let sheet = parse_stylesheet("body{margin:0}");
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 400.,
                height: 1600.,
                ..Default::default()
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let mut tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 1600.,
        });
        let clip = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 1600.,
        };
        let placed_len = {
            let placed = tree.placements(0., 0., None);
            let _ = tree.paint_candidates(&placed, 0., 0., 1.0, clip, clip);
            placed.len()
        };
        assert!(
            tree.paint_bands.borrow().is_some(),
            "band index must be built for a large simple tree"
        );
        let id = doc.get_element_by_id("n0").unwrap();
        let mut style = styles[&id].clone();
        style.color = ferrum_css::CssColor::rgb(200, 10, 10);
        let mut changed = HashMap::new();
        changed.insert(id, style);
        assert!(
            tree.paint_style_prune_set(&doc, &changed).is_some(),
            "small paint patch must take the pruned walk"
        );
        tree.update_paint_styles_pruned(&doc, &changed);
        assert!(
            tree.paint_bands.borrow().is_some(),
            "pruned paint-only color patch must keep the band index"
        );
        let placed_after = tree.placements(0., 0., None);
        assert_eq!(
            placed_after.len(),
            placed_len,
            "pruned paint patch must invalidate placement pointers and rebuild placements"
        );
        drop(placed_after);
        let id2 = doc.get_element_by_id("n1").unwrap();
        let mut style2 = styles[&id2].clone();
        style2.opacity = 0.5;
        let mut changed2 = HashMap::new();
        changed2.insert(id2, style2);
        tree.update_paint_styles_pruned(&doc, &changed2);
        assert!(
            tree.paint_bands.borrow().is_none(),
            "pruned opacity/stacking change must drop the band index"
        );
    }

    #[test]
    fn pruned_paint_style_patch_updates_only_target_and_ancestor_boxes() {
        let mut html = String::from("<body style=\"margin:0\">");
        for i in 0..40 {
            html.push_str(&format!(
                "<div id='card{i}' style='padding:1px 0;border-bottom:1px solid #ddd'>\
                 a<span class='name' style='font-weight:600'>n{i}</span>\
                 b<span class='meta'>m{i}</span>c<a class='link' href='#l{i}'>l{i}</a></div>"
            ));
        }
        html.push_str("</body>");
        let doc = parse_html(&html);
        let sheet = parse_stylesheet(
            "body{margin:0}.meta{color:#111}#card3::before{content:\"P\";display:block;color:rgb(7,8,9)}",
        );
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 400.,
                height: 800.,
                ..Default::default()
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let mut tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 800.,
        });
        // A leaf `.meta` recolor must reach its own box and the block box that
        // holds its text run (the card), while untouched cards keep old styles.
        let target = doc.get_element_by_id("card3").unwrap();
        let target_meta = doc
            .element_children(target)
            .into_iter()
            .find(|&id| {
                doc.as_element(id)
                    .and_then(|el| el.get_attr("class"))
                    .is_some_and(|c| c == "meta")
            })
            .expect("meta span");
        let untouched = doc.get_element_by_id("card30").unwrap();
        let mut new_meta = styles[&target_meta].clone();
        new_meta.color = ferrum_css::CssColor::rgb(200, 10, 10);
        let mut changed = HashMap::new();
        changed.insert(target_meta, new_meta);
        // The card block itself also changes paint colour (own box) and owns a
        // generated `::before` box reached through its `pseudo_origin` anchor.
        let mut new_card = styles[&target].clone();
        new_card.background_color = ferrum_css::CssColor::rgb(1, 2, 3);
        changed.insert(target, new_card);
        let prune = tree
            .paint_style_prune_set(&doc, &changed)
            .expect("small paint patch must take the pruned walk");
        assert!(prune.contains(&target));
        assert!(prune.contains(&target_meta));
        assert!(!prune.contains(&untouched), "untouched subtree must be pruned");
        tree.update_paint_styles_pruned(&doc, &changed);
        fn run_color(
            node: &crate::box_model::LayoutNode,
            style_node: ferrum_html::NodeId,
        ) -> Option<ferrum_css::CssColor> {
            if let Some(run) = node
                .text_runs
                .iter()
                .find(|run| run.style_node == style_node)
            {
                return Some(run.style.color);
            }
            node.children
                .iter()
                .find_map(|c| run_color(c, style_node))
        }
        fn box_color(
            node: &crate::box_model::LayoutNode,
            id: ferrum_html::NodeId,
        ) -> Option<ferrum_css::CssColor> {
            if node.dom_node == Some(id) {
                return Some(node.style.color);
            }
            node.children.iter().find_map(|c| box_color(c, id))
        }
        // Inline spans carry no box of their own: their text run lives on the
        // card block and must get the new color from the changed map.
        assert_eq!(
            run_color(&tree.root, target_meta),
            Some(ferrum_css::CssColor::rgb(200, 10, 10))
        );
        // The card block's own style changed and was applied to its box.
        assert_eq!(
            box_color(&tree.root, target),
            Some(styles[&target].color)
        );
        assert_eq!(
            find_paint_node(&tree.root, target).unwrap().style.background_color,
            ferrum_css::CssColor::rgb(1, 2, 3)
        );
        // The generated `::before` box of the changed owner is preserved by
        // the pruned walk (it is anchored via `pseudo_origin`).
        assert!(
            has_pseudo_before(&tree.root, target),
            "generated ::before box must survive pruned update"
        );
        // An unrelated card keeps its old style (and was not visited).
        assert_eq!(
            box_color(&tree.root, untouched),
            Some(styles[&untouched].color)
        );
    }

    fn find_paint_node<'a>(
        node: &'a crate::box_model::LayoutNode,
        id: NodeId,
    ) -> Option<&'a crate::box_model::LayoutNode> {
        if node.dom_node == Some(id) {
            return Some(node);
        }
        node.children.iter().find_map(|c| find_paint_node(c, id))
    }

    fn run_style_color(
        node: &crate::box_model::LayoutNode,
        style_node: NodeId,
    ) -> Option<ferrum_css::CssColor> {
        if let Some(run) = node
            .text_runs
            .iter()
            .find(|run| run.style_node == style_node && !run.text.trim().is_empty())
        {
            return Some(run.style.color);
        }
        node.children
            .iter()
            .find_map(|c| run_style_color(c, style_node))
    }

    fn has_pseudo_before(node: &crate::box_model::LayoutNode, owner: NodeId) -> bool {
        if node.pseudo_origin == Some(crate::PseudoOrigin::Before(owner)) {
            return true;
        }
        node.children.iter().any(|c| has_pseudo_before(c, owner))
    }

    fn compare_paint_trees(
        full: &crate::box_model::LayoutNode,
        pruned: &crate::box_model::LayoutNode,
        path: &str,
    ) {
        assert_eq!(full.dom_node, pruned.dom_node, "{path}: dom_node");
        assert_eq!(
            full.pseudo_origin, pruned.pseudo_origin,
            "{path}: pseudo_origin"
        );
        assert!(
            full.style == pruned.style,
            "{path}: box style diverged between full and pruned walk"
        );
        assert_eq!(
            full.text_runs.len(),
            pruned.text_runs.len(),
            "{path}: text run count"
        );
        for (i, (a, b)) in full.text_runs.iter().zip(&pruned.text_runs).enumerate() {
            assert_eq!(a.style_node, b.style_node, "{path}/run{i}: style_node");
            assert_eq!(a.text, b.text, "{path}/run{i}: text");
            assert!(a.style == b.style, "{path}/run{i}: run style diverged");
        }
        assert_eq!(
            full.children.len(),
            pruned.children.len(),
            "{path}: child count"
        );
        for (i, (a, b)) in full.children.iter().zip(&pruned.children).enumerate() {
            compare_paint_trees(a, b, &format!("{path}/{i}"));
        }
    }

    #[test]
    fn pruned_paint_patch_matches_full_walk_for_rich_tree_shapes() {
        let css = r#"
            body { margin: 0; }
            #card1 { width: 180px; color: rgb(10, 10, 10); background: rgb(250, 250, 250); }
            #card1.hot { color: rgb(200, 10, 10); background: rgb(255, 240, 240); }
            #meta1 { color: rgb(1, 2, 3); }
            #meta1.hot { color: rgb(0, 100, 200); }
            #meta2.hot { background-color: rgb(30, 40, 50); }
            #pre1::before { content: "P"; display: block; color: rgb(4, 5, 6); background: rgb(7, 8, 9); }
            #pre1.hot::before { color: rgb(220, 30, 40); }
            #rtl1 { direction: rtl; color: rgb(9, 9, 9); }
            #rtl1.hot { color: rgb(11, 22, 33); }
            #anon { color: rgb(12, 13, 14); }
            #anon.hot { color: rgb(44, 55, 66); }
            #shared { color: rgb(20, 20, 20); }
            #shared.hot { color: rgb(99, 88, 77); }
            #card1.hot #meta1 { font-weight: 700; }
        "#;
        let mut html = String::from(r#"<!doctype html><html><body>
            <div id="card1" class="card">alpha<span id="meta1">m1</span><span id="meta2">m2</span></div>
            <div id="pre1">p</div>
            <div id="rtl1">אבג</div>
            <div id="anon">text <span>inline</span> tail</div>
            <div id="shared" class="s">shared</div>
            <div id="untouched">stay</div>
            <div id="idle">idle</div>"#);
        // Filler blocks keep the changed set well below the full-walk
        // threshold so the small-change pruned path is actually selected.
        for _ in 0..160 {
            html.push_str("<div>f</div>");
        }
        html.push_str("</body></html>");
        let mut doc = parse_html(&html);
        let sheet = parse_stylesheet(css);
        let vp = MediaViewport {
            width: 400.,
            height: 400.,
            ..Default::default()
        };
        let old_styles = compute_styles(&doc, &[sheet.clone()], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &old_styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 400.,
        });
        for id in ["card1", "meta1", "meta2", "pre1", "rtl1", "anon", "shared"] {
            let nid = doc.get_element_by_id(id).unwrap();
            let cls = doc
                .as_element(nid)
                .and_then(|el| el.get_attr("class"))
                .unwrap_or("")
                .to_owned();
            let next = if cls.is_empty() {
                "hot".to_owned()
            } else {
                format!("{cls} hot")
            };
            doc.set_attribute(nid, "class", &next);
        }
        let new_styles = compute_styles(&doc, &[sheet], vp, &InteractionState::default());
        let mut changed = HashMap::new();
        for (&id, st) in new_styles.iter() {
            let Some(old) = old_styles.get(&id) else {
                continue;
            };
            // Compare by value: two compute passes wrap equal style data in
            // distinct Arc allocations, so `same_data` would mark every node.
            if old != st {
                changed.insert(id, st.clone());
            }
        }
        assert!(
            changed.len() >= 6,
            "expected several changed paint styles, got {}",
            changed.len()
        );
        // A same-data entry must be a no-op in both walks.
        let untouched = doc.get_element_by_id("untouched").unwrap();
        changed.insert(untouched, old_styles[&untouched].clone());
        let prune = tree
            .paint_style_prune_set(&doc, &changed)
            .unwrap_or_else(|| {
                panic!(
                    "small paint change must take the pruned walk: changed={} dom={} root_ok={} shadow={} contents={}",
                    changed.len(),
                    tree.dom_to_index.len(),
                    tree.root.dom_node == Some(crate::layout::layout_root_dom(&doc)),
                    doc.has_shadow_trees(),
                    changed
                        .values()
                        .any(|s| s.display == ferrum_css::Display::Contents),
                )
            });
        let card1 = doc.get_element_by_id("card1").unwrap();
        let idle = doc.get_element_by_id("idle").unwrap();
        let shared = doc.get_element_by_id("shared").unwrap();
        assert!(prune.contains(&card1));
        assert!(prune.contains(&shared));
        assert!(prune.contains(&untouched));
        assert!(!prune.contains(&idle), "unmentioned subtree must be pruned");
        let mut full = tree.clone();
        let mut pruned = tree.clone();
        full.update_paint_styles(&changed);
        pruned.update_paint_styles_pruned(&doc, &changed);
        compare_paint_trees(full.root(), pruned.root(), "root");
        assert_eq!(
            find_paint_node(pruned.root(), card1).unwrap().style.color,
            ferrum_css::CssColor::rgb(200, 10, 10)
        );
        let meta1 = doc.get_element_by_id("meta1").unwrap();
        assert_eq!(
            run_style_color(pruned.root(), meta1),
            Some(ferrum_css::CssColor::rgb(0, 100, 200))
        );
        // A descendant rule changed too: the `meta1` run carries the bold
        // weight inside the same pruned pass.
        let meta_run = find_paint_node(pruned.root(), card1)
            .unwrap()
            .text_runs
            .iter()
            .find(|r| r.style_node == meta1 && !r.text.trim().is_empty())
            .expect("meta1 text run");
        assert_eq!(
            meta_run.style.font_weight, 700,
            "descendant selector change must reach its text run"
        );
        // A second changed node shares the body ancestor with the first and
        // must not be skipped by the ancestor set.
        assert_eq!(
            find_paint_node(pruned.root(), shared).unwrap().style.color,
            ferrum_css::CssColor::rgb(99, 88, 77)
        );
        let pre1 = doc.get_element_by_id("pre1").unwrap();
        assert!(
            has_pseudo_before(pruned.root(), pre1),
            "generated ::before box must survive pruning"
        );
        let rtl1 = doc.get_element_by_id("rtl1").unwrap();
        let rtl_node = find_paint_node(pruned.root(), rtl1).unwrap();
        assert!(
            rtl_node
                .text_runs
                .iter()
                .any(|r| r.style.direction_rtl && r.style.color == ferrum_css::CssColor::rgb(11, 22, 33)),
            "rtl direction and updated color must be preserved"
        );
        let anon = doc.get_element_by_id("anon").unwrap();
        assert_eq!(
            run_style_color(pruned.root(), anon),
            Some(ferrum_css::CssColor::rgb(44, 55, 66))
        );
        assert!(
            find_paint_node(pruned.root(), untouched)
                .unwrap()
                .style
                .same_data(&old_styles[&untouched]),
            "same-data entry must not clone or change the untouched box"
        );
    }

    #[test]
    fn pruned_paint_patch_falls_back_for_display_contents_and_shadow_trees() {
        let vp = MediaViewport {
            width: 400.,
            height: 300.,
            ..Default::default()
        };
        // display: contents flattening disables pruning.
        let fillers = "<div>f</div>".repeat(80);
        let doc = parse_html(&format!(
            r#"<body style="margin:0"><div id="dc" style="display:contents"><span id="dcc">x</span></div>{fillers}</body>"#
        ));
        let styles = compute_styles(&doc, &[], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 300.,
        });
        let dc = doc.get_element_by_id("dc").unwrap();
        let dcc = doc.get_element_by_id("dcc").unwrap();
        let mut child_only = HashMap::new();
        let mut child_style = styles[&dcc].clone();
        child_style.color = ferrum_css::CssColor::rgb(0, 128, 0);
        child_only.insert(dcc, child_style.clone());
        assert!(
            tree.paint_style_prune_set(&doc, &child_only).is_some(),
            "the fixture must be large enough to select pruning for a plain leaf change"
        );
        let mut changed = child_only;
        let mut dc_style = styles[&dc].clone();
        dc_style.color = ferrum_css::CssColor::rgb(0, 128, 0);
        changed.insert(dc, dc_style);
        assert!(
            tree.paint_style_prune_set(&doc, &changed).is_none(),
            "display: contents changed node must fall back to the full walk"
        );
        let mut full = tree.clone();
        let mut pruned = tree.clone();
        full.update_paint_styles(&changed);
        pruned.update_paint_styles_pruned(&doc, &changed);
        compare_paint_trees(full.root(), pruned.root(), "dc");
        assert_eq!(
            run_style_color(pruned.root(), dcc),
            Some(ferrum_css::CssColor::rgb(0, 128, 0))
        );
        // Any shadow tree disables pruning as well. Fillers keep the changed
        // set below the small-change heuristic so only the shadow tree can
        // force the full walk.
        let mut doc = parse_html(&format!(
            r#"<body style="margin:0"><div id="host"></div><div id="light">L</div>{fillers}</body>"#
        ));
        let host = doc.get_element_by_id("host").unwrap();
        let shadow = doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .expect("shadow root");
        let slot = doc.create_element("slot", Namespace::Html, Vec::new());
        doc.append_child(shadow, slot);
        let styles = compute_styles(&doc, &[], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 300.,
        });
        assert!(
            tree.dom_to_index.len() > 8,
            "fixture must be large enough to select pruning without shadow trees"
        );
        let light = doc.get_element_by_id("light").unwrap();
        let mut changed = HashMap::new();
        let mut st = styles[&light].clone();
        st.color = ferrum_css::CssColor::rgb(50, 60, 70);
        changed.insert(light, st);
        assert!(
            tree.paint_style_prune_set(&doc, &changed).is_none(),
            "shadow trees must disable the pruned walk"
        );
        let mut pruned = tree.clone();
        pruned.update_paint_styles_pruned(&doc, &changed);
        assert_eq!(
            run_style_color(pruned.root(), light),
            Some(ferrum_css::CssColor::rgb(50, 60, 70))
        );
    }

    #[test]
    fn pruned_paint_patch_falls_back_for_deep_dom_chains() {
        // The HTML parser caps markup nesting, so build the deep chain
        // programmatically to exceed the pruned walk's 512-ancestor budget.
        let mut doc = parse_html("<body style=\"margin:0\"><div id=\"outer\"></div></body>");
        let outer = doc.get_element_by_id("outer").unwrap();
        let depth = 520usize;
        let mut parent = outer;
        let mut deepest = outer;
        for i in 0..depth {
            let id = format!("s{i}");
            let el = doc.create_element(
                "div",
                Namespace::Html,
                vec![("id".to_string(), id)],
            );
            doc.append_child(parent, el);
            parent = el;
            deepest = el;
        }
        let text = doc.create_text("deep");
        doc.append_child(deepest, text);
        let vp = MediaViewport {
            width: 400.,
            height: 300.,
            ..Default::default()
        };
        let styles = compute_styles(&doc, &[parse_stylesheet("body{margin:0} div{min-height:1px}")], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let mut tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 300.,
        });
        let mut changed = HashMap::new();
        // Cascade and layout both cap nesting below 512, so the deepest node
        // is outside the cascade map; clone the shallow ancestor's snapshot
        // for it to exercise the prune walk's own depth budget.
        let mut st = styles[&outer].clone();
        st.color = ferrum_css::CssColor::rgb(220, 20, 20);
        changed.insert(deepest, st);
        // Also change the shallow ancestor that does have a laid-out box: the
        // full-walk fallback must still apply it while the deep chain forces
        // prune=None.
        let mut outer_style = styles[&outer].clone();
        outer_style.color = ferrum_css::CssColor::rgb(33, 44, 55);
        changed.insert(outer, outer_style);
        assert!(
            tree.dom_to_index.len() > changed.len() * 8,
            "fixture must clear the small-change heuristic so the depth budget is the fallback trigger"
        );
        assert!(
            tree.paint_style_prune_set(&doc, &changed).is_none(),
            "chains longer than 512 ancestors must fall back to the full walk"
        );
        tree.update_paint_styles_pruned(&doc, &changed);
        assert_eq!(
            find_paint_node(tree.root(), outer).unwrap().style.color,
            ferrum_css::CssColor::rgb(33, 44, 55)
        );
    }

    #[test]
    fn pruned_paint_patch_visits_anonymous_table_boxes() {
        let fillers = "<div>f</div>".repeat(80);
        let doc = parse_html(&format!(
            r#"<body style="margin:0"><div style="display:table"><div id="cell" style="display:table-cell">cell text</div></div>{fillers}</body>"#
        ));
        let vp = MediaViewport {
            width: 400.,
            height: 300.,
            ..Default::default()
        };
        let styles = compute_styles(&doc, &[], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 300.,
        });
        fn has_anonymous(node: &crate::box_model::LayoutNode) -> bool {
            (node.dom_node.is_none() && node.pseudo_origin.is_none())
                || node.children.iter().any(has_anonymous)
        }
        // Nested `display:table-cell` wrappers produce both an anonymous
        // table row and anonymous cells besides the outer anonymous table.
        let mut anonymous_table_rows = 0usize;
        fn count_anonymous_table_rows(node: &crate::box_model::LayoutNode, count: &mut usize) {
            if node.dom_node.is_none() && node.style.display == ferrum_css::Display::TableRow {
                *count += 1;
            }
            for child in &node.children {
                count_anonymous_table_rows(child, count);
            }
        }
        count_anonymous_table_rows(tree.root(), &mut anonymous_table_rows);
        assert!(
            has_anonymous(tree.root()),
            "table fixture must produce an anonymous wrapper box"
        );
        assert!(
            anonymous_table_rows >= 1,
            "table fixture must produce an anonymous row box"
        );
        let cell = doc.get_element_by_id("cell").unwrap();
        let mut changed = HashMap::new();
        let mut st = styles[&cell].clone();
        st.color = ferrum_css::CssColor::rgb(77, 88, 99);
        changed.insert(cell, st);
        assert!(tree.paint_style_prune_set(&doc, &changed).is_some());
        let mut full = tree.clone();
        let mut pruned = tree.clone();
        full.update_paint_styles(&changed);
        pruned.update_paint_styles_pruned(&doc, &changed);
        compare_paint_trees(full.root(), pruned.root(), "anon");
        assert_eq!(
            run_style_color(pruned.root(), cell),
            Some(ferrum_css::CssColor::rgb(77, 88, 99))
        );
    }

    #[test]
    fn paint_band_cache_filters_candidates_and_is_reused_across_scroll_frames() {
        let mut html = String::from("<body style=\"margin:0;background:#fff\">");
        for i in 0..300 {
            html.push_str(&format!(
                "<div id='n{i}' style='height:20px;background:rgb(10,20,30)'></div>"
            ));
        }
        html.push_str(
            "<div id='fixed' style='position:fixed;top:5px;left:5px;width:20px;height:20px;background:red'></div>\
             <div id='tf' style='transform:translateX(4px);width:20px;height:20px;background:blue'></div></body>",
        );
        let doc = parse_html(&html);
        let sheet = parse_stylesheet("body{margin:0}");
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 400.,
                height: 300.,
                ..Default::default()
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.,
            viewport_h: 300.,
        });
        let n = tree.static_nodes.len();
        assert!(n >= 300);
        let pos_of = |id: ferrum_html::NodeId| -> usize {
            let node_idx = *tree
                .dom_to_index
                .get(&id)
                .unwrap_or_else(|| panic!("missing node {id:?}"));
            tree.plan
                .iter()
                .position(|step| step.index == node_idx)
                .expect("node missing from paint plan")
        };
        let n0 = pos_of(doc.get_element_by_id("n0").unwrap());
        let n150 = pos_of(doc.get_element_by_id("n150").unwrap());
        let fixed = pos_of(doc.get_element_by_id("fixed").unwrap());
        let tf = pos_of(doc.get_element_by_id("tf").unwrap());
        let clip = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 300.,
        };
        let band_stats = |tree: &crate::LayoutTree| -> (u64, usize, usize, usize, usize) {
            let cache = tree.paint_bands.borrow();
            let c = cache.as_ref().expect("band cache");
            (
                c.build_id,
                c.plan_len,
                c.bands.len(),
                c.bands.iter().map(Vec::len).sum(),
                c.always.len(),
            )
        };

        let placed0 = tree.placements(0., 0., None);
        let list0 = tree
            .paint_candidates(&placed0, 0., 0., 1.0, clip, clip)
            .expect("filtered candidates expected for a large simple tree");
        assert!(list0.contains(&(n0 as u32)), "top row must be a candidate");
        assert!(list0.contains(&(fixed as u32)), "fixed overlay must stay in always list");
        assert!(list0.contains(&(tf as u32)), "transformed layer must stay in always list");
        assert!(
            !list0.contains(&(n150 as u32)),
            "far row must be skipped by the vertical band filter"
        );
        assert!(
            list0.len() * 2 < n,
            "band filter must skip most of the 300-row page ({} of {n})",
            list0.len()
        );
        let candidates: std::collections::HashSet<u32> = list0.iter().copied().collect();
        for (pos, step) in tree.plan.iter().enumerate() {
            if candidates.contains(&(pos as u32)) {
                continue;
            }
            assert_eq!(step.group_depth, 0, "culled step {pos} belongs to a stacking group");
            assert_eq!(step.group_end, 0, "culled step {pos} is a group head");
            let sn = &tree.static_nodes[step.index];
            let item = placed0.item(step.index);
            let node = placed0.node(step.index);
            assert!(
                !sn.node_is_fixed
                    && !sn.is_sticky_or_fixed_subtree
                    && sn.position != ferrum_css::Position::Sticky
                    && !sn.is_top_layer
                    && !sn.has_transform
                    && !sn.has_filter
                    && !sn.has_outset_paint
                    && item.local == ferrum_css::matrix::Affine::IDENTITY
                    && item.opacity >= 1.0
                    && node.style.mask_gradients.is_none()
                    && node.style.box_shadows.is_empty()
                    && node.style.text_shadow.is_none()
                    && !node.style.outline_visible,
                "conservative step {pos} must stay in the always list"
            );
            let (y0, y1) = if step.phase == crate::stacking::Phase::Text {
                let tb = node.text_bounds.expect("simple text step has bounds");
                (tb.y, tb.y + tb.height)
            } else {
                let bb = sn.border_box;
                (bb.y, bb.y + bb.height)
            };
            assert!(
                y1 + 56.0 < 0.0 || y0 - 56.0 > 300.0,
                "culled step {pos} overlaps the clip's vertical range ({y0}..{y1})"
            );
        }
        drop(placed0);
        let (build0, plan_len0, bands_len0, entries0, always0) = band_stats(&tree);

        // Scrolling re-computes placements but must reuse the page-space
        // band index: same build id and unchanged storage.
        let mut last_build = build0;
        for (step, scroll_y) in [300., 1500., 3000., 4500., 6000.0f32].into_iter().enumerate() {
            let placed = tree.placements(0., scroll_y, None);
            let list = tree
                .paint_candidates(&placed, 0., scroll_y, 1.0, clip, clip)
                .unwrap_or_else(|| panic!("candidates missing at scroll_y={scroll_y}"));
            assert!(
                list.contains(&(fixed as u32)),
                "fixed overlay must remain a candidate at step {step}"
            );
            let (build, plan_len, bands_len, entries, always) = band_stats(&tree);
            assert_eq!(build, last_build, "band cache must not rebuild on scroll frame {step}");
            assert_eq!((plan_len, bands_len, entries, always), (plan_len0, bands_len0, entries0, always0));
            last_build = build;
            if scroll_y > 4500. {
                let n299 = pos_of(doc.get_element_by_id("n299").unwrap());
                assert!(list.contains(&(n299 as u32)), "bottom row must be visible near page end");
                assert!(!list.contains(&(n0 as u32)), "top row must be culled near page end");
            }
        }

        // Zoom changes the band padding scale: rebuild once, then reuse.
        let placed = tree.placements(0., 0., None);
        let zoomed = tree
            .paint_candidates(&placed, 0., 0., 1.5, clip, clip)
            .expect("band filter must work at non-unit zoom");
        assert!(zoomed.contains(&(n0 as u32)));
        let (build_zoom, _, _, _, _) = band_stats(&tree);
        assert_ne!(build_zoom, last_build, "zoom change must rebuild the padded index");
        let _ = tree.paint_candidates(&placed, 0., 0., 1.5, clip, clip);
        assert_eq!(band_stats(&tree).0, build_zoom, "same zoom must reuse the index");

        // The full (non-pruned) paint-style path used by the host must keep the
        // band index for a plain colour change and only drop placement pointers.
        let n5 = doc.get_element_by_id("n5").unwrap();
        let mut changed = HashMap::new();
        let mut st = styles[&n5].clone();
        st.background_color = ferrum_css::CssColor::rgb(1, 2, 3);
        changed.insert(n5, st);
        let mut full = tree.clone();
        full.update_paint_styles(&changed);
        assert!(
            full.paint_bands.borrow().is_some(),
            "full paint-style update must keep the band index for a colour change"
        );
        let placed = full.placements(0., 0., None);
        assert!(!full.plan.is_empty(), "paint plan must survive the colour patch");
        let list = full
            .paint_candidates(&placed, 0., 0., 1.0, clip, clip)
            .expect("band filter must remain usable after a full paint update");
        let n5_idx = *full
            .dom_to_index
            .get(&n5)
            .expect("changed node stays in the paint plan");
        let n5_pos = full
            .plan
            .iter()
            .position(|step| step.index == n5_idx)
            .expect("changed node has a paint step");
        assert!(
            list.contains(&(n5_pos as u32)),
            "changed node must stay a paint candidate after the full update"
        );
    }

    #[test]
    fn band_culled_group_end_still_composites_the_trailing_offscreen_layer() {
        // >256 one-step nodes enable the band index, which requires
        // `plan.len() == static_nodes.len()`. The root negative-z opacity
        // group is emitted right after the html Background and before every
        // Block step. Its exclusive `group_end` position is the body Box at
        // page y=0, which the band filter culls at scroll_y=2500. The offscreen
        // layer opened at the group head must still be composited; otherwise
        // every later block paints into a surface that is never flushed.
        let css = "html,body{margin:0} body{height:0} .f{height:10px} \
                   #overlay{position:absolute;left:10px;top:2600px;width:60px;height:40px;\
                   z-index:-1;opacity:0.5;background:rgb(255,0,0)}";
        let mut large = String::from("<!doctype html><html><body><div id='overlay'></div>");
        for i in 0..300 {
            if i == 260 {
                large.push_str("<div class='f' style='background:rgb(0,128,0)'></div>");
            } else {
                large.push_str("<div class='f'></div>");
            }
        }
        large.push_str("</body></html>");
        // Fewer than 256 nodes -> `paint_candidates` returns None and the full
        // plan walk paints the same visual scene.
        let reference = "<!doctype html><html><body><div id='overlay'></div>\
            <div style='height:2600px'></div>\
            <div style='height:10px;background:rgb(0,128,0)'></div>\
            <div style='height:390px'></div></body></html>";
        let (doc, tree, painter) =
            render_scene_scrolled(&large, css, &HashMap::new(), 200, 300, 2500.0);
        let overlay = doc.get_element_by_id("overlay").unwrap();
        let overlay_index = tree.dom_to_index[&overlay];
        assert_eq!(tree.plan.len(), tree.static_nodes.len());
        assert!(tree.static_nodes.len() >= 256);
        let group_head = tree
            .plan
            .iter()
            .position(|step| step.index == overlay_index && step.group_end > 0)
            .expect("overlay must be a root stacking group head");
        let group_end = tree.plan[group_head].group_end as usize;
        assert!(group_end < tree.plan.len(), "group must have following steps");
        let vp = Rect { x: 0., y: 0., width: 200., height: 300. };
        let placed = tree.placements(0., 2500.0, None);
        let candidates = tree
            .paint_candidates(&placed, 0., 2500.0, 1.0, vp, vp)
            .expect("band filter expected for a large simple tree");
        assert!(
            candidates.contains(&(group_head as u32)),
            "group head stays in the always list"
        );
        assert!(
            !candidates.contains(&(group_end as u32)),
            "step at group_end must be band-culled to reproduce the layer leak"
        );
        let (_, _, full) =
            render_scene_scrolled(reference, css, &HashMap::new(), 200, 300, 2500.0);
        assert_eq!(
            painter.pixels, full.pixels,
            "band-filtered paint must match the full-plan walk"
        );
        // Green block row at page y 2600..2610 -> viewport y 100..110 and the
        // semi-transparent red overlay behind it at y 100..140, x 10..70.
        assert_eq!(rgb_at(&painter, 20, 105), (0, 128, 0));
        assert_eq!(rgb_at(&painter, 150, 105), (0, 128, 0));
        assert_eq!(rgb_at(&painter, 150, 115), (255, 255, 255));
        let (r, g, b) = rgb_at(&painter, 20, 115);
        assert!(r > 240, "overlay red channel {r}");
        assert!(
            (100..=160).contains(&g) && (100..=160).contains(&b),
            "overlay must blend over white, got {g},{b}"
        );
    }
}

