//! CSS Layout Engine: Block, Inline (TrueType word-wrapping), Flexbox, CSS Grid,
//! HTML Table (`colspan` & auto-column sizing), Floats, and `relative`/`absolute`/`fixed` positioning.

use crate::box_model::*;
use crate::first_srcset_url;
use ferrum_css::*;
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_image::RgbaImage;
use ferrum_render::FontSystem;
use std::collections::HashMap;

pub struct LayoutContext<'a> {
    pub doc: &'a Document,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub fonts: &'a mut FontSystem,
    pub images: &'a HashMap<String, RgbaImage>,
    pub viewport_w: f32,
    pub viewport_h: f32,
}

struct LayoutSession<'a, 'b> {
    ctx: &'a mut LayoutContext<'b>,
    intrinsic_cache: HashMap<NodeId, f32>,
    depth: usize,
}

impl<'a, 'b> std::ops::Deref for LayoutSession<'a, 'b> {
    type Target = LayoutContext<'b>;
    fn deref(&self) -> &Self::Target {
        self.ctx
    }
}

impl<'a, 'b> std::ops::DerefMut for LayoutSession<'a, 'b> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.ctx
    }
}

pub fn build_layout_tree(mut ctx: LayoutContext<'_>) -> LayoutTree {
    let vw = ctx.viewport_w.max(100.0);
    let vh = ctx.viewport_h.max(100.0);

    let root_dom = ctx.doc.document_element().unwrap_or_else(|| ctx.doc.root());
    let root_style = ctx
        .styles
        .get(&root_dom)
        .cloned()
        .unwrap_or_else(|| ComputedStyle {
            display: Display::Block,
            ..ComputedStyle::default()
        });

    let mut session = LayoutSession {
        ctx: &mut ctx,
        intrinsic_cache: HashMap::with_capacity(256),
        depth: 0,
    };

    let mut root_box = LayoutNode::new(Some(root_dom), root_style);
    layout_block(&mut session, &mut root_box, 0.0, 0.0, vw, Rect {
        x: 0.0,
        y: 0.0,
        width: vw,
        height: vh,
    });

    let mut node_bounds = HashMap::new();
    let mut max_y = vh;
    record_bounds(&root_box, &mut node_bounds, &mut max_y);

    LayoutTree {
        root: root_box,
        viewport_width: vw,
        viewport_height: vh,
        content_height: max_y,
        node_bounds,
    }
}

fn record_bounds(ln: &LayoutNode, map: &mut HashMap<NodeId, Rect>, max_y: &mut f32) {
    let bb = ln.dims.border_box();
    if !ln.is_fixed {
        *max_y = max_y.max(bb.y + bb.height + ln.dims.margin.bottom);
    }
    if let Some(id) = ln.dom_node {
        map.entry(id).or_insert(bb);
    }
    for r in &ln.text_runs {
        if !ln.is_fixed {
            *max_y = max_y.max(r.rect.y + r.rect.height);
        }
        map.entry(r.style_node).or_insert(r.rect);
    }
    for c in &ln.children {
        record_bounds(c, map, max_y);
    }
}

fn resolve_edges(style: &ComputedStyle, containing_w: f32) -> (EdgeSizes, EdgeSizes, EdgeSizes) {
    let pad = EdgeSizes {
        top: style.padding_top.resolve_or(containing_w, 0.0).max(0.0),
        right: style.padding_right.resolve_or(containing_w, 0.0).max(0.0),
        bottom: style.padding_bottom.resolve_or(containing_w, 0.0).max(0.0),
        left: style.padding_left.resolve_or(containing_w, 0.0).max(0.0),
    };
    let bdr = EdgeSizes {
        top: style.border_top_width.max(0.0),
        right: style.border_right_width.max(0.0),
        bottom: style.border_bottom_width.max(0.0),
        left: style.border_left_width.max(0.0),
    };
    let mar = EdgeSizes {
        top: style.margin_top.resolve_or(containing_w, 0.0),
        right: style.margin_right.resolve_or(containing_w, 0.0),
        bottom: style.margin_bottom.resolve_or(containing_w, 0.0),
        left: style.margin_left.resolve_or(containing_w, 0.0),
    };
    (pad, bdr, mar)
}

fn resolve_box_width(
    style: &ComputedStyle,
    containing_w: f32,
    pad: &EdgeSizes,
    bdr: &EdgeSizes,
    mar: &mut EdgeSizes,
    shrink_to_fit: Option<f32>,
) -> f32 {
    let horiz_pb = pad.horizontal() + bdr.horizontal();
    let mut content_w = if let Some(explicit) = style.width.resolve(containing_w) {
        if style.box_sizing == BoxSizing::BorderBox {
            (explicit - horiz_pb).max(0.0)
        } else {
            explicit.max(0.0)
        }
    } else if let Some(fit_w) = shrink_to_fit {
        let raw_fit = (fit_w - horiz_pb - mar.horizontal()).max(0.0);
        // CSS2.1 §10.3.7: an abspos nowrap flex container's min-content width cannot wrap
        // below its preferred width, so don't clip it down to a narrow anchor containing block.
        let keep_unwrapped = style.position == Position::Absolute
            && (style.left.is_auto() || style.right.is_auto())
            && matches!(style.display, Display::Flex | Display::InlineFlex)
            && style.flex_wrap == FlexWrap::Nowrap;
        if keep_unwrapped {
            raw_fit
        } else {
            raw_fit.min((containing_w - horiz_pb - mar.horizontal()).max(0.0))
        }
    } else {
        (containing_w - horiz_pb - mar.horizontal()).max(0.0)
    };

    if let Some(min_w) = style.min_width.resolve(containing_w) {
        let mw = if style.box_sizing == BoxSizing::BorderBox {
            (min_w - horiz_pb).max(0.0)
        } else {
            min_w.max(0.0)
        };
        content_w = content_w.max(mw);
    }
    if let Some(max_w) = style.max_width.resolve(containing_w) {
        let xw = if style.box_sizing == BoxSizing::BorderBox {
            (max_w - horiz_pb).max(0.0)
        } else {
            max_w.max(0.0)
        };
        content_w = content_w.min(xw);
    }

    // Horizontal auto-margin centering for block boxes with constrained width
    let total_used = content_w + horiz_pb;
    let remaining = containing_w - total_used;
    if remaining > 0.0 && shrink_to_fit.is_none() {
        match (style.margin_left.is_auto(), style.margin_right.is_auto()) {
            (true, true) => {
                mar.left = remaining * 0.5;
                mar.right = remaining * 0.5;
            }
            (true, false) => {
                mar.left = (remaining - mar.right).max(0.0);
            }
            (false, true) => {
                mar.right = (remaining - mar.left).max(0.0);
            }
            _ => {}
        }
    }

    content_w
}

fn resolve_height_len(len: LengthVal, containing_h: f32) -> Option<f32> {
    match len {
        LengthVal::Percent(_) if containing_h <= 0.0 => None,
        LengthVal::Calc { percent, .. } if percent.abs() > 1e-6 && containing_h <= 0.0 => None,
        _ => len.resolve(containing_h),
    }
}

fn apply_explicit_height_constraints(
    style: &ComputedStyle,
    containing_h: f32,
    pad: &EdgeSizes,
    bdr: &EdgeSizes,
    auto_content_h: f32,
) -> f32 {
    let vert_pb = pad.vertical() + bdr.vertical();
    let mut h = if let Some(explicit) = resolve_height_len(style.height, containing_h) {
        if style.box_sizing == BoxSizing::BorderBox {
            (explicit - vert_pb).max(0.0)
        } else {
            explicit.max(0.0)
        }
    } else {
        auto_content_h.max(0.0)
    };

    // CSS2.1 §10.7: apply `max-height` first, then `min-height` (so `min-height` overrides `max-height`)
    if let Some(max_h) = resolve_height_len(style.max_height, containing_h) {
        let xh = if style.box_sizing == BoxSizing::BorderBox {
            (max_h - vert_pb).max(0.0)
        } else {
            max_h.max(0.0)
        };
        h = h.min(xh);
    }
    if let Some(min_h) = resolve_height_len(style.min_height, containing_h) {
        let mh = if style.box_sizing == BoxSizing::BorderBox {
            (min_h - vert_pb).max(0.0)
        } else {
            min_h.max(0.0)
        };
        h = h.max(mh);
    }
    h
}

fn is_out_of_flow(st: &ComputedStyle) -> bool {
    matches!(st.position, Position::Absolute | Position::Fixed)
}

/// Flattens `display: contents` wrapper elements so their children participate directly
/// in the parent's block/flex/grid/inline formatting context (CSS Display 3 §2.2).
fn collect_flow_children(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    parent_id: NodeId,
    depth: usize,
    out: &mut Vec<NodeId>,
) {
    if depth > 16 {
        return;
    }
    for cid in doc.children(parent_id) {
        if let NodeKind::Element(el) = &doc.nodes[cid.0].kind
            && let Some(st) = styles.get(&cid)
        {
            if st.display == Display::Contents {
                collect_flow_children(doc, styles, cid, depth + 1, out);
                continue;
            }
            // CSS2.1 §9.2.1.1: unwrap non-replaced inline wrappers containing block children
            // (e.g. Acid1 `<form style="display: inline"><p>...</p><p>...</p></form>`)
            if st.display == Display::Inline
                && st.float == FloatMode::None
                && !is_out_of_flow(st)
                && !matches!(
                    el.tag_name.as_str(),
                    "img" | "svg" | "canvas" | "input" | "textarea" | "select" | "button" | "object" | "br"
                )
                && doc.element_children(cid).iter().any(|&gc| {
                    styles.get(&gc).is_some_and(|gst| {
                        gst.float == FloatMode::None
                            && !is_out_of_flow(gst)
                            && matches!(
                                gst.display,
                                Display::Block
                                    | Display::ListItem
                                    | Display::Flex
                                    | Display::Grid
                                    | Display::Table
                            )
                    })
                })
            {
                collect_flow_children(doc, styles, cid, depth + 1, out);
                continue;
            }
        }
        out.push(cid);
    }
}

fn collect_element_flow_children(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    parent_id: NodeId,
    depth: usize,
    out: &mut Vec<NodeId>,
) {
    if depth > 16 {
        return;
    }
    for cid in doc.element_children(parent_id) {
        if styles.get(&cid).map(|s| s.display) == Some(Display::Contents) {
            collect_element_flow_children(doc, styles, cid, depth + 1, out);
        } else {
            out.push(cid);
        }
    }
}

fn is_inline_level_child(doc: &Document, styles: &HashMap<NodeId, ComputedStyle>, id: NodeId) -> bool {
    match &doc.nodes[id.0].kind {
        NodeKind::Text(t) => !t.is_empty(),
        NodeKind::Element(el) => {
            if el.tag_name == "br" {
                return true;
            }
            let Some(st) = styles.get(&id) else {
                return false;
            };
            if st.display == Display::None {
                return false;
            }
            if is_out_of_flow(st) || st.float != FloatMode::None {
                return false;
            }
            matches!(
                st.display,
                Display::Inline | Display::InlineBlock | Display::InlineFlex
            )
        }
        _ => false,
    }
}

fn is_replaced_or_atomic_inline(
    ctx: &LayoutContext<'_>,
    id: NodeId,
) -> bool {
    let Some(el) = ctx.doc.as_element(id) else {
        return false;
    };
    if el.tag_name == "object" {
        return el
            .get_attr("data")
            .is_some_and(|d| ctx.images.contains_key(d));
    }
    if matches!(
        el.tag_name.as_str(),
        "img" | "svg" | "canvas" | "input" | "button" | "textarea" | "select" | "iframe"
    ) {
        return true;
    }
    ctx.styles
        .get(&id)
        .map(|s| matches!(s.display, Display::InlineBlock | Display::InlineFlex))
        .unwrap_or(false)
}

fn intrinsic_replaced_size(
    ctx: &mut LayoutContext<'_>,
    node_id: NodeId,
    style: &ComputedStyle,
    containing_w: f32,
    containing_h: f32,
) -> Option<(f32, f32)> {
    let el = ctx.doc.as_element(node_id)?;
    let tag = el.tag_name.as_str();

    let (nat_w, nat_h) = match tag {
        "iframe" => (300.0, 150.0),
        "object" => {
            if let Some(data) = el.get_attr("data")
                && let Some(img) = ctx.images.get(data)
            {
                (img.width as f32, img.height as f32)
            } else {
                return None;
            }
        }
        "canvas" => {
            if let Some(surf) = ctx.doc.canvas_surfaces.get(&node_id) {
                (surf.width as f32, surf.height as f32)
            } else {
                (300.0, 150.0)
            }
        }
        "img" => {
            let src = el.get_attr("src").unwrap_or("");
            let img_opt = ctx.images.get(src).or_else(|| {
                el.get_attr("srcset")
                    .and_then(first_srcset_url)
                    .and_then(|u| ctx.images.get(u))
            });
            if let Some(img) = img_opt {
                (img.width as f32, img.height as f32)
            } else {
                let aw = el
                    .get_attr("width")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(28.0);
                let ah = el
                    .get_attr("height")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(22.0);
                (aw, ah)
            }
        }
        "svg" => {
            let mut w = el.get_attr("width").and_then(|s| s.trim_end_matches("px").parse::<f32>().ok());
            let mut h = el.get_attr("height").and_then(|s| s.trim_end_matches("px").parse::<f32>().ok());
            if (w.is_none() || h.is_none())
                && let Some(vb) = el.get_attr("viewBox")
            {
                let nums: Vec<f32> = vb
                    .split(|c: char| c.is_ascii_whitespace() || c == ',')
                    .filter_map(|x| x.parse::<f32>().ok())
                    .collect();
                if nums.len() >= 4 {
                    w = w.or(Some(nums[2]));
                    h = h.or(Some(nums[3]));
                }
            }
            (w.unwrap_or(24.0), h.unwrap_or(24.0))
        }
        "input" => {
            let itype = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            match itype.as_str() {
                "checkbox" | "radio" => (16.0, 16.0),
                "submit" | "button" | "reset" => {
                    let label = if !el.input_value.is_empty() {
                        el.input_value.as_str()
                    } else {
                        "Submit"
                    };
                    let tw = ctx.fonts.measure_text(
                        label,
                        &style.font_family,
                        style.font_size,
                        style.font_weight,
                        style.italic,
                        style.letter_spacing,
                    );
                    (tw + 20.0, style.font_size + 12.0)
                }
                "hidden" => return Some((0.0, 0.0)),
                _ => {
                    let size_chars = el
                        .get_attr("size")
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(20.0);
                    (size_chars * style.font_size * 0.56 + 16.0, style.font_size + 12.0)
                }
            }
        }
        "textarea" => {
            let cols = el
                .get_attr("cols")
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(30.0);
            let rows = el
                .get_attr("rows")
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(3.0);
            (cols * style.font_size * 0.55 + 16.0, rows * style.line_height + 12.0)
        }
        "select" => {
            let txt = ctx.doc.text_content(node_id);
            let first_opt = txt.lines().find(|l| !l.trim().is_empty()).unwrap_or("Select");
            let tw = ctx.fonts.measure_text(
                first_opt.trim(),
                &style.font_family,
                style.font_size,
                style.font_weight,
                style.italic,
                0.0,
            );
            (tw.clamp(80.0, 240.0) + 28.0, style.font_size + 12.0)
        }
        "button" => {
            let label = ctx.doc.text_content(node_id);
            let clean = collapse_whitespace(&label);
            if !clean.is_empty() && ctx.doc.element_children(node_id).is_empty() {
                let tw = ctx.fonts.measure_text(
                    &clean,
                    &style.font_family,
                    style.font_size,
                    style.font_weight,
                    style.italic,
                    style.letter_spacing,
                );
                (tw, style.line_height)
            } else {
                return None;
            }
        }
        _ => return None,
    };

    let horiz_pb = style.padding_left.resolve_or(containing_w, 0.0)
        + style.padding_right.resolve_or(containing_w, 0.0)
        + style.border_left_width
        + style.border_right_width;
    let vert_pb = style.padding_top.resolve_or(containing_w, 0.0)
        + style.padding_bottom.resolve_or(containing_w, 0.0)
        + style.border_top_width
        + style.border_bottom_width;

    let exp_w = style.width.resolve(containing_w).map(|w| {
        if style.box_sizing == BoxSizing::BorderBox {
            (w - horiz_pb).max(0.0)
        } else {
            w.max(0.0)
        }
    });
    let exp_h = resolve_height_len(style.height, containing_h).map(|h| {
        if style.box_sizing == BoxSizing::BorderBox {
            (h - vert_pb).max(0.0)
        } else {
            h.max(0.0)
        }
    });

    let aspect = if nat_h > 0.01 { nat_w / nat_h } else { 1.0 };
    let (mut w, mut h) = match (exp_w, exp_h) {
        (Some(ew), Some(eh)) => (ew, eh),
        (Some(ew), None) => {
            if matches!(tag, "img" | "svg" | "canvas" | "object") && aspect > 0.01 {
                (ew, ew / aspect)
            } else {
                (ew, (nat_h - vert_pb).max(16.0))
            }
        }
        (None, Some(eh)) => {
            if matches!(tag, "img" | "svg" | "canvas" | "object") {
                (eh * aspect, eh)
            } else if matches!(tag, "input" | "textarea" | "select") {
                ((nat_w - horiz_pb).max(16.0), eh)
            } else {
                (nat_w, eh)
            }
        }
        (None, None) => {
            if matches!(tag, "input" | "textarea" | "select") {
                ((nat_w - horiz_pb).max(12.0), (nat_h - vert_pb).max(12.0))
            } else {
                (nat_w, nat_h)
            }
        }
    };

    if let Some(max_w) = style.max_width.resolve(containing_w) {
        let mw = if style.box_sizing == BoxSizing::BorderBox {
            (max_w - horiz_pb).max(0.0)
        } else {
            max_w.max(0.0)
        };
        if w > mw && mw > 0.0 {
            if matches!(tag, "img" | "svg" | "canvas") && exp_h.is_none() && w > 0.01 {
                h *= mw / w;
            }
            w = mw;
        }
    }
    if let Some(max_h) = resolve_height_len(style.max_height, containing_h) {
        let mh = if style.box_sizing == BoxSizing::BorderBox {
            (max_h - vert_pb).max(0.0)
        } else {
            max_h.max(0.0)
        };
        if h > mh && mh > 0.0 {
            if matches!(tag, "img" | "svg" | "canvas") && exp_w.is_none() && h > 0.01 {
                w *= mh / h;
            }
            h = mh;
        }
    }

    Some((w.max(0.0), h.max(0.0)))
}

fn is_css_collapsible_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

fn measure_intrinsic_width(ctx: &mut LayoutSession<'_, '_>, node_id: NodeId) -> f32 {
    measure_intrinsic_width_inner(ctx, node_id, true)
}

fn measure_intrinsic_width_inner(
    ctx: &mut LayoutSession<'_, '_>,
    node_id: NodeId,
    is_root: bool,
) -> f32 {
    if ctx.depth > 256 {
        return 0.0;
    }
    let Some(st) = ctx.styles.get(&node_id).cloned() else {
        return 0.0;
    };
    if st.display == Display::None {
        return 0.0;
    }
    // Skip out-of-flow descendants when measuring an ancestor, WITHOUT poisoning the cache
    // so the out-of-flow element itself can still be shrink-wrapped when `is_root == true`!
    if !is_root && is_out_of_flow(&st) {
        return 0.0;
    }
    if let Some(&cached) = ctx.intrinsic_cache.get(&node_id) {
        return cached;
    }
    let (pad, bdr, mar) = resolve_edges(&st, ctx.viewport_w);
    let extra = pad.horizontal() + bdr.horizontal() + mar.horizontal();

    let (vw, vh) = (ctx.viewport_w, ctx.viewport_h);
    // CSS Sizing Level 3 §4.1: percentage widths cannot resolve against an indefinite
    // intrinsic container (e.g. `<svg style="width: 100%; height: 38px">` inside an auto-width flex item).
    let st_intr = if matches!(st.width, LengthVal::Percent(_)) {
        let mut s = st.clone();
        s.width = LengthVal::Auto;
        s
    } else {
        st.clone()
    };
    if let Some((rw, _)) = intrinsic_replaced_size(ctx, node_id, &st_intr, vw, vh) {
        let w = rw + extra;
        ctx.intrinsic_cache.insert(node_id, w);
        return w;
    }
    // CSS2.1 §10.2: `width` does not apply to non-replaced `display: inline` elements
    // unless floated or out-of-flow (which compute `display: block` per §9.7).
    let width_applies = st.display != Display::Inline
        || st.float != FloatMode::None
        || is_out_of_flow(&st);
    let definite_w = match st.width {
        LengthVal::Percent(_) if !is_root => None,
        LengthVal::Calc { percent, .. } if !is_root && percent.abs() > 1e-6 => None,
        _ => st.width.resolve(ctx.viewport_w),
    };
    if width_applies && let Some(ew) = definite_w {
        let w = if st.box_sizing == BoxSizing::BorderBox {
            ew + mar.horizontal()
        } else {
            ew + extra
        };
        ctx.intrinsic_cache.insert(node_id, w);
        return w;
    }

    ctx.depth += 1;
    let mut sum_inline = 0.0f32;
    let mut max_block = 0.0f32;
    let mut children = Vec::new();
    collect_flow_children(ctx.doc, ctx.styles, node_id, 0, &mut children);
    for child in children {
        match &ctx.doc.nodes[child.0].kind {
            NodeKind::Text(t) => {
                let clean = collapse_whitespace(t);
                if !clean.is_empty() {
                    sum_inline += ctx.fonts.measure_text(
                        &clean,
                        &st.font_family,
                        st.font_size,
                        st.font_weight,
                        st.italic,
                        st.letter_spacing,
                    );
                }
            }
            NodeKind::Element(_) => {
                let cw = measure_intrinsic_width_inner(ctx, child, false);
                let is_row_flex = matches!(st.display, Display::Flex | Display::InlineFlex)
                    && matches!(
                        st.flex_direction,
                        FlexDirection::Row | FlexDirection::RowReverse
                    );
                if is_inline_level_child(ctx.doc, ctx.styles, child) || is_row_flex {
                    sum_inline += cw + st.column_gap;
                } else {
                    max_block = max_block.max(cw);
                }
            }
            _ => {}
        }
    }
    ctx.depth -= 1;
    let mut result = sum_inline.max(max_block) + extra;
    if width_applies && !matches!(st.max_width, LengthVal::Percent(_))
        && let Some(xw) = st.max_width.resolve(ctx.viewport_w)
    {
        let cap = if st.box_sizing == BoxSizing::BorderBox {
            xw + mar.horizontal()
        } else {
            xw + extra
        };
        result = result.min(cap);
    }
    if width_applies && !matches!(st.min_width, LengthVal::Percent(_))
        && let Some(mw) = st.min_width.resolve(ctx.viewport_w)
    {
        let floor = if st.box_sizing == BoxSizing::BorderBox {
            mw + mar.horizontal()
        } else {
            mw + extra
        };
        result = result.max(floor);
    }
    ctx.intrinsic_cache.insert(node_id, result);
    result
}

fn layout_block(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    pos_cb: Rect,
) {
    if ctx.depth > 256 {
        return;
    }
    ctx.depth += 1;
    layout_box_internal(ctx, ln, origin_x, origin_y, containing_w, pos_cb, None);
    ctx.depth -= 1;
}

fn layout_box_internal(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    mut pos_cb: Rect,
    shrink_to_fit: Option<f32>,
) {
    let (pad, bdr, mut mar) = resolve_edges(&ln.style, containing_w);

    // Check if this is a replaced element (`<img>`, `<canvas>`, `<svg>`, `<input>`, etc.)
    if let Some(dom_id) = ln.dom_node {
        if let Some((rw, rh)) =
            intrinsic_replaced_size(ctx, dom_id, &ln.style, containing_w, pos_cb.height)
        {
            // Apply horizontal `margin: auto` centering for block-level replaced elements (`svg { display: block; margin: auto; }`)
            if ln.style.display == Display::Block && shrink_to_fit.is_none() {
                let total_used = rw + pad.horizontal() + bdr.horizontal();
                let remaining = containing_w - total_used;
                if remaining > 0.0 {
                    match (ln.style.margin_left.is_auto(), ln.style.margin_right.is_auto()) {
                        (true, true) => {
                            mar.left = remaining * 0.5;
                            mar.right = remaining * 0.5;
                        }
                        (true, false) => {
                            mar.left = (remaining - mar.right).max(0.0);
                        }
                        (false, true) => {
                            mar.right = (remaining - mar.left).max(0.0);
                        }
                        _ => {}
                    }
                }
            }
            ln.dims.padding = pad;
            ln.dims.border = bdr;
            ln.dims.margin = mar;
            ln.dims.content = Rect {
                x: origin_x + mar.left + bdr.left + pad.left,
                y: origin_y + mar.top + bdr.top + pad.top,
                width: rw,
                height: rh,
            };
            // `<button>` text run if simple text button
            if ctx.doc.as_element(dom_id).map(|e| e.tag_name.as_str()) == Some("button") {
                let label = collapse_whitespace(&ctx.doc.text_content(dom_id));
                if !label.is_empty() {
                    let (asc, _) = ctx.fonts.font_vertical_metrics(
                        &ln.style.font_family,
                        ln.style.font_size,
                        ln.style.font_weight,
                        ln.style.italic,
                    );
                    let tw = ctx.fonts.measure_text(
                        &label,
                        &ln.style.font_family,
                        ln.style.font_size,
                        ln.style.font_weight,
                        ln.style.italic,
                        ln.style.letter_spacing,
                    );
                    let tx = ln.dims.content.x + ((rw - tw) * 0.5).max(0.0);
                    let ty = ln.dims.content.y + ((rh - ln.style.line_height) * 0.5).max(0.0);
                    ln.text_runs.push(TextRun {
                        text_node: dom_id,
                        style_node: dom_id,
                        style: ln.style.clone(),
                        rect: Rect {
                            x: tx,
                            y: ty,
                            width: tw,
                            height: ln.style.line_height,
                        },
                        baseline_y: ty + asc,
                        text: label,
                        inline_bg: None,
                    });
                }
            }
            apply_relative_offset(ln, containing_w, pos_cb.height);
            if !is_out_of_flow(&ln.style) {
                apply_transform_offset(ln);
            }
            return;
        }
    }

    let eff_shrink = if shrink_to_fit.is_none() && ln.style.width_fit_content {
        ln.dom_node.map(|id| measure_intrinsic_width(ctx, id))
    } else {
        shrink_to_fit
    };
    let content_w = resolve_box_width(&ln.style, containing_w, &pad, &bdr, &mut mar, eff_shrink);
    let content_x = origin_x + mar.left + bdr.left + pad.left;
    let content_y = origin_y + mar.top + bdr.top + pad.top;

    ln.dims.padding = pad;
    ln.dims.border = bdr;
    ln.dims.margin = mar;
    ln.dims.content = Rect {
        x: content_x,
        y: content_y,
        width: content_w,
        height: 0.0,
    };

    let parent_cb_h = pos_cb.height;
    // CSS Box Sizing Level 4: compute definite preferred height from `aspect-ratio` when `height: auto`
    let aspect_content_h = if ln.style.height.is_auto()
        && let Some(ar) = ln.style.aspect_ratio
        && ar > 0.0
        && content_w > 0.0
    {
        let raw_h = if ln.style.box_sizing == BoxSizing::BorderBox {
            let bb_w = content_w + pad.horizontal() + bdr.horizontal();
            ((bb_w / ar) - pad.vertical() - bdr.vertical()).max(0.0)
        } else {
            (content_w / ar).max(0.0)
        };
        Some(apply_explicit_height_constraints(
            &ln.style,
            parent_cb_h,
            &pad,
            &bdr,
            raw_h,
        ))
    } else {
        None
    };

    let own_definite_h = resolve_height_len(ln.style.height, parent_cb_h)
        .map(|eh| {
            if ln.style.box_sizing == BoxSizing::BorderBox {
                (eh - pad.vertical() - bdr.vertical()).max(0.0)
            } else {
                eh.max(0.0)
            }
        })
        .or(aspect_content_h);

    let establishes_pos_cb = ln.style.position != Position::Static;
    if establishes_pos_cb {
        pos_cb = Rect {
            x: content_x - pad.left,
            y: content_y - pad.top,
            width: content_w + pad.horizontal(),
            height: own_definite_h.map(|h| h + pad.vertical()).unwrap_or(0.0),
        };
    }

    let child_cb_h = own_definite_h.unwrap_or(0.0);
    let child_pos_cb = if establishes_pos_cb {
        pos_cb
    } else {
        Rect {
            height: child_cb_h,
            ..pos_cb
        }
    };

    // Dispatch formatting context based on `display`
    let auto_h = match ln.style.display {
        Display::Flex | Display::InlineFlex => layout_flex_children(ctx, ln, child_pos_cb),
        Display::Grid => layout_grid_children(ctx, ln, child_pos_cb),
        Display::Table => layout_table_children(ctx, ln, child_pos_cb),
        _ => layout_block_and_inline_children(ctx, ln, child_pos_cb),
    };

    let effective_auto_h = if let Some(ah) = aspect_content_h {
        if ln.style.overflow_hidden {
            ah
        } else {
            ah.max(auto_h)
        }
    } else {
        auto_h
    };
    ln.dims.content.height = apply_explicit_height_constraints(
        &ln.style,
        parent_cb_h,
        &pad,
        &bdr,
        effective_auto_h,
    );

    // HTML/Blink `<button>` vertically centers its normal-flow contents inside its content box
    if let Some(dom_id) = ln.dom_node
        && matches!(ln.style.display, Display::InlineBlock | Display::Block)
        && ctx.doc.as_element(dom_id).map(|e| e.tag_name.as_str()) == Some("button")
        && ln.dims.content.height > auto_h + 0.5
    {
        let dy = (ln.dims.content.height - auto_h) * 0.5;
        for c in &mut ln.children {
            c.translate_subtree(0.0, dy);
        }
        for r in &mut ln.text_runs {
            r.rect.y += dy;
            r.baseline_y += dy;
        }
    }

    if establishes_pos_cb {
        pos_cb = ln.dims.padding_box();
    }

    // Position out-of-flow (`absolute` / `fixed`) direct children (flattening `display: contents`!)
    // & positioned `::after` pseudo-elements
    if let Some(dom_id) = ln.dom_node {
        let mut oop_children = Vec::new();
        collect_element_flow_children(ctx.doc, ctx.styles, dom_id, 0, &mut oop_children);
        for child_id in oop_children {
            let Some(cst) = ctx.styles.get(&child_id).cloned() else {
                continue;
            };
            if let Some(ref ap) = cst.after_positioned {
                let mut pst = ComputedStyle::default();
                pst.display = Display::Block;
                pst.position = Position::Absolute;
                pst.background_color = ap.background_color;
                pst.color = ap.color;
                pst.font_family = ap.font_family.clone();
                pst.font_size = ap.font_size;
                pst.line_height = ap.line_height;
                let (asc, _) = ctx.fonts.font_vertical_metrics(
                    &pst.font_family,
                    pst.font_size,
                    pst.font_weight,
                    false,
                );
                let tw = ctx.fonts.measure_text(
                    &ap.content,
                    &pst.font_family,
                    pst.font_size,
                    pst.font_weight,
                    false,
                    0.0,
                );
                let px = pos_cb.x + ap.left.unwrap_or(0.0);
                let py = pos_cb.y + ap.top.unwrap_or(0.0);
                let pw = tw.max(pst.font_size);
                let ph = pst.line_height.max(pst.font_size);
                let mut pnode = LayoutNode::new(None, pst.clone());
                pnode.dims.content = Rect {
                    x: px,
                    y: py,
                    width: pw,
                    height: ph,
                };
                pnode.text_runs.push(TextRun {
                    text_node: child_id,
                    style_node: child_id,
                    style: pst,
                    rect: Rect {
                        x: px,
                        y: py,
                        width: pw,
                        height: ph,
                    },
                    baseline_y: py + asc.min(ph),
                    text: ap.content.clone(),
                    inline_bg: None,
                });
                ln.children.push(pnode);
            }
            if cst.display == Display::None || !is_out_of_flow(&cst) {
                continue;
            }
            let has_transform = !matches!(ln.style.transform_tx, LengthVal::Px(v) if v.abs() < 0.01)
                || !matches!(ln.style.transform_ty, LengthVal::Px(v) if v.abs() < 0.01);
            let cb = if cst.position == Position::Fixed && !has_transform {
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: ctx.viewport_w,
                    height: ctx.viewport_h,
                }
            } else {
                pos_cb
            };
            let fit = if cst.width.is_auto() && (cst.left.is_auto() || cst.right.is_auto()) {
                Some(measure_intrinsic_width(ctx, child_id))
            } else {
                None
            };
            let avail_w = if !cst.left.is_auto() && !cst.right.is_auto() && cst.width.is_auto() {
                (cb.width
                    - cst.left.resolve_or(cb.width, 0.0)
                    - cst.right.resolve_or(cb.width, 0.0))
                .max(0.0)
            } else {
                cb.width
            };

            let mut abs_style = cst.clone();
            // CSS2.1 §10.6.4: non-replaced abspos/fixed element with `height: auto` and both
            // `top` and `bottom` specified (e.g. `inset: 0`) stretches between them.
            let stretched_inset_h = if cst.height.is_auto()
                && intrinsic_replaced_size(ctx, child_id, &cst, avail_w, cb.height).is_none()
                && let (Some(t), Some(b)) = (cst.top.resolve(cb.height), cst.bottom.resolve(cb.height))
            {
                let (apad, abdr, amar) = resolve_edges(&cst, cb.width);
                let avail_h = (cb.height - t - b - amar.vertical()).max(0.0);
                Some(if cst.box_sizing == BoxSizing::BorderBox {
                    avail_h
                } else {
                    (avail_h - apad.vertical() - abdr.vertical()).max(0.0)
                })
            } else {
                None
            };
            if let Some(h_val) = stretched_inset_h {
                abs_style.height = LengthVal::Px(h_val);
            }

            let mut abs_node = LayoutNode::new(Some(child_id), abs_style);
            if cst.position == Position::Fixed && has_transform {
                abs_node.is_fixed = false;
            }
            layout_box_internal(ctx, &mut abs_node, cb.x, cb.y, avail_w, cb, fit);
            abs_node.style.height = cst.height;
            let bb = abs_node.dims.border_box();
            let is_flex_parent = matches!(ln.style.display, Display::Flex | Display::InlineFlex);
            let is_flex_row = matches!(
                ln.style.flex_direction,
                FlexDirection::Row | FlexDirection::RowReverse
            );
            let target_x = if let Some(l) = cst.left.resolve(cb.width) {
                cb.x + l + abs_node.dims.margin.left
            } else if let Some(r) = cst.right.resolve(cb.width) {
                cb.x + cb.width - r - bb.width - abs_node.dims.margin.right
            } else if is_flex_parent {
                // CSS Flexbox §4.1: static position of abspos child inside a flex container
                let free_x = (ln.dims.content.width - bb.width).max(0.0);
                let off_x = if is_flex_row {
                    match ln.style.justify_content {
                        JustifyContent::Center => free_x * 0.5,
                        JustifyContent::FlexEnd => free_x,
                        _ => 0.0,
                    }
                } else {
                    match cst.align_self.unwrap_or(ln.style.align_items) {
                        AlignItems::Center => free_x * 0.5,
                        AlignItems::FlexEnd => free_x,
                        _ => 0.0,
                    }
                };
                content_x + off_x + abs_node.dims.margin.left
            } else {
                cb.x + abs_node.dims.margin.left
            };
            let target_y = if let Some(t) = cst.top.resolve(cb.height) {
                cb.y + t + abs_node.dims.margin.top
            } else if let Some(b) = cst.bottom.resolve(cb.height) {
                cb.y + cb.height - b - bb.height - abs_node.dims.margin.bottom
            } else if is_flex_parent {
                // CSS Flexbox §4.1: static position of abspos child inside a flex container
                let free_y = (ln.dims.content.height - bb.height).max(0.0);
                let off_y = if is_flex_row {
                    match cst.align_self.unwrap_or(ln.style.align_items) {
                        AlignItems::Center => free_y * 0.5,
                        AlignItems::FlexEnd => free_y,
                        _ => 0.0,
                    }
                } else {
                    match ln.style.justify_content {
                        JustifyContent::Center => free_y * 0.5,
                        JustifyContent::FlexEnd => free_y,
                        _ => 0.0,
                    }
                };
                content_y + off_y + abs_node.dims.margin.top
            } else {
                content_y + auto_h + abs_node.dims.margin.top
            };
            let cur_bb = abs_node.dims.border_box();
            abs_node.translate_subtree(target_x - cur_bb.x, target_y - cur_bb.y);
            apply_transform_offset(&mut abs_node);
            ln.children.push(abs_node);
        }
    }

    apply_relative_offset(ln, containing_w, parent_cb_h);
    if !is_out_of_flow(&ln.style) {
        apply_transform_offset(ln);
    }
}

fn apply_transform_offset(ln: &mut LayoutNode) {
    let bb = ln.dims.border_box();
    let tx = ln.style.transform_tx.resolve_or(bb.width, 0.0);
    let ty = ln.style.transform_ty.resolve_or(bb.height, 0.0);
    if tx.abs() > 0.01 || ty.abs() > 0.01 {
        ln.rel_dy += ty;
        ln.translate_subtree(tx, ty);
    }
}

fn apply_relative_offset(ln: &mut LayoutNode, cw: f32, ch: f32) {
    if matches!(ln.style.position, Position::Relative | Position::Sticky) {
        let dx = if let Some(l) = ln.style.left.resolve(cw) {
            l
        } else if let Some(r) = ln.style.right.resolve(cw) {
            -r
        } else {
            0.0
        };
        let dy = if let Some(t) = ln.style.top.resolve(ch) {
            t
        } else if let Some(b) = ln.style.bottom.resolve(ch) {
            -b
        } else {
            0.0
        };
        ln.rel_dy = dy;
        ln.translate_subtree(dx, dy);
    }
}

fn layout_block_and_inline_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
) -> f32 {
    let Some(dom_id) = ln.dom_node else {
        return 0.0;
    };
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;

    let mut raw_kids = Vec::new();
    collect_flow_children(ctx.doc, ctx.styles, dom_id, 0, &mut raw_kids);
    let mut cursor_y = 0.0f32;
    let mut prev_margin_bottom = 0.0f32;
    let mut has_prev_block = false;
    let mut inline_batch: Vec<NodeId> = Vec::new();
    let mut li_counter = 0usize;

    // Emit block-level `::before` pseudo-element (e.g. Acid2 `.nose div div:before`)
    if let Some(ref b_st) = ln.style.before_block {
        let mut pbox = LayoutNode::new(None, (**b_st).clone());
        layout_block(ctx, &mut pbox, cx, cy + cursor_y, cw, pos_cb);
        let pmb = pbox.dims.margin_box();
        prev_margin_bottom = pbox.dims.margin.bottom;
        cursor_y = (pmb.y - cy) + pmb.height;
        has_prev_block = true;
        ln.children.push(pbox);
    }

    let mut left_float_bottom = 0.0f32;
    let mut right_float_bottom = 0.0f32;
    let mut left_float_x = 0.0f32;
    let mut right_float_x = cw;

    let flush_inline = |ctx: &mut LayoutSession<'_, '_>,
                        ln: &mut LayoutNode,
                        batch: &mut Vec<NodeId>,
                        cur_y: &mut f32,
                        prev_mb: &mut f32,
                        has_prev: &mut bool| {
        if batch.is_empty() {
            return;
        }
        let items = std::mem::take(batch);
        // Skip purely ASCII-whitespace inline batches between blocks (preserve `\u{00A0}` `&nbsp;`!)
        let only_ws = items.iter().all(|&id| match &ctx.doc.nodes[id.0].kind {
            NodeKind::Text(t) => t.chars().all(is_css_collapsible_ws),
            _ => false,
        });
        if only_ws {
            return;
        }
        let used_h = layout_inline_run_group(ctx, ln, &items, cx, cy + *cur_y, cw, pos_cb);
        *cur_y += used_h;
        *prev_mb = 0.0;
        *has_prev = true;
    };

    for child_id in raw_kids {
        if is_inline_level_child(ctx.doc, ctx.styles, child_id) {
            inline_batch.push(child_id);
            continue;
        }

        let Some(cst) = ctx.styles.get(&child_id).cloned() else {
            continue;
        };
        if cst.display == Display::None || is_out_of_flow(&cst) {
            continue;
        }

        // Handle inline-adjacent `float: left | right` (without breaking an open inline line
        // when `clear: none`, per CSS2.1 §9.5 — e.g. Acid3 `#instructions span`)
        if cst.float != FloatMode::None && cst.clear == ClearMode::None {
            if cursor_y >= left_float_bottom {
                left_float_x = 0.0;
            }
            if cursor_y >= right_float_bottom {
                right_float_x = cw;
            }
            let fit_w = measure_intrinsic_width(ctx, child_id).min(cw);
            let mut fbox = LayoutNode::new(Some(child_id), cst.clone());
            layout_box_internal(ctx, &mut fbox, cx, cy + cursor_y, cw, pos_cb, Some(fit_w));
            let mb = fbox.dims.margin_box();
            if cst.float == FloatMode::Left {
                if left_float_x + mb.width > right_float_x && left_float_x > 0.0 {
                    cursor_y = left_float_bottom;
                    left_float_x = 0.0;
                    if cursor_y >= right_float_bottom {
                        right_float_x = cw;
                    }
                }
                let dx = (cx + left_float_x) - mb.x;
                let dy = (cy + cursor_y) - mb.y;
                fbox.translate_subtree(dx, dy);
                left_float_x += mb.width;
                left_float_bottom = left_float_bottom.max(cursor_y + mb.height);
            } else {
                if right_float_x - mb.width < left_float_x && right_float_x < cw {
                    cursor_y = right_float_bottom;
                    right_float_x = cw;
                    if cursor_y >= left_float_bottom {
                        left_float_x = 0.0;
                    }
                }
                right_float_x -= mb.width;
                let dx = (cx + right_float_x) - mb.x;
                let dy = (cy + cursor_y) - mb.y;
                fbox.translate_subtree(dx, dy);
                right_float_bottom = right_float_bottom.max(cursor_y + mb.height);
            }
            ln.children.push(fbox);
            continue;
        }

        flush_inline(
            ctx,
            ln,
            &mut inline_batch,
            &mut cursor_y,
            &mut prev_margin_bottom,
            &mut has_prev_block,
        );

        // Handle CSS `clear`
        let clear_target = match cst.clear {
            ClearMode::Left => left_float_bottom,
            ClearMode::Right => right_float_bottom,
            ClearMode::Both => left_float_bottom.max(right_float_bottom),
            ClearMode::None => 0.0,
        };
        let cleared_float = cst.clear != ClearMode::None && clear_target > 0.0;
        if cleared_float {
            cursor_y = cursor_y.max(clear_target);
        }

        if cursor_y >= left_float_bottom {
            left_float_x = 0.0;
        }
        if cursor_y >= right_float_bottom {
            right_float_x = cw;
        }

        // Handle `float: left | right`
        if cst.float != FloatMode::None {
            let fit_w = measure_intrinsic_width(ctx, child_id).min(cw);
            let mut fbox = LayoutNode::new(Some(child_id), cst.clone());
            layout_box_internal(ctx, &mut fbox, cx, cy + cursor_y, cw, pos_cb, Some(fit_w));
            let mb = fbox.dims.margin_box();
            if cst.float == FloatMode::Left {
                if left_float_x + mb.width > right_float_x && left_float_x > 0.0 {
                    cursor_y = left_float_bottom;
                    left_float_x = 0.0;
                    if cursor_y >= right_float_bottom {
                        right_float_x = cw;
                    }
                }
                let dx = (cx + left_float_x) - mb.x;
                let dy = (cy + cursor_y) - mb.y;
                fbox.translate_subtree(dx, dy);
                left_float_x += mb.width;
                left_float_bottom = left_float_bottom.max(cursor_y + mb.height);
            } else {
                if right_float_x - mb.width < left_float_x && right_float_x < cw {
                    cursor_y = right_float_bottom;
                    right_float_x = cw;
                    if cursor_y >= left_float_bottom {
                        left_float_x = 0.0;
                    }
                }
                right_float_x -= mb.width;
                let dx = (cx + right_float_x) - mb.x;
                let dy = (cy + cursor_y) - mb.y;
                fbox.translate_subtree(dx, dy);
                right_float_bottom = right_float_bottom.max(cursor_y + mb.height);
            }
            ln.children.push(fbox);
            continue;
        }

        // Normal block child with vertical sibling margin collapsing
        let child_mt = cst.margin_top.resolve_or(cw, 0.0);
        let collapsed_offset = if has_prev_block {
            if child_mt >= 0.0 && prev_margin_bottom >= 0.0 {
                child_mt.max(prev_margin_bottom) - prev_margin_bottom
            } else {
                child_mt
            }
        } else {
            0.0
        };

        let mut cbox = LayoutNode::new(Some(child_id), cst.clone());
        // CSS2.1 §8.3.1: first in-flow block child's positive top margin collapses into
        // parent's positive top margin when parent has no top border/padding and is not a BFC.
        let parent_can_collapse_top = !has_prev_block
            && ln.dims.border.top == 0.0
            && ln.dims.padding.top == 0.0
            && ln.dims.margin.top > 0.0
            && ln.style.float == FloatMode::None
            && !is_out_of_flow(&ln.style)
            && !ln.style.overflow_hidden
            && !matches!(
                ln.style.display,
                Display::InlineBlock | Display::TableCell | Display::Flex | Display::Grid
            );
        let child_start_y = if cleared_float {
            // CSS2.1 §9.5.2: clearance puts the element's border-top edge at `clear_target`
            clear_target - child_mt
        } else if has_prev_block {
            cursor_y - child_mt + collapsed_offset
        } else if parent_can_collapse_top && child_mt > 0.0 {
            cursor_y - child_mt.min(ln.dims.margin.top)
        } else {
            cursor_y
        };
        let mut slot_x = cx;
        let mut slot_w = cw;
        let has_box_chrome = cst.background_color.a > 0
            || cst.border_top_width > 0.0
            || cst.border_right_width > 0.0
            || cst.border_bottom_width > 0.0
            || cst.border_left_width > 0.0;
        let avoids_floats = cst.overflow_hidden
            || matches!(
                cst.display,
                Display::Table | Display::Flex | Display::InlineFlex | Display::Grid
            )
            || (cst.width.is_auto() && !has_box_chrome);
        if avoids_floats && child_start_y < left_float_bottom && left_float_x > 0.0 {
            let l_used = left_float_x;
            if slot_w - l_used >= 40.0 {
                slot_x += l_used;
                slot_w -= l_used;
            }
        }
        if avoids_floats && child_start_y < right_float_bottom && right_float_x < cw {
            let r_used = cw - right_float_x;
            if slot_w - r_used >= 40.0 {
                slot_w -= r_used;
            }
        }
        layout_block(ctx, &mut cbox, slot_x, cy + child_start_y, slot_w, pos_cb);

        // CSS2.1 §9.5: propagate floats from non-BFC block children (e.g. Acid1 `<ul>`, `<dl>`)
        // up to the enclosing BFC so sibling floats and `clear` see them accurately.
        let child_is_bfc = cbox.style.float != FloatMode::None
            || is_out_of_flow(&cbox.style)
            || cbox.style.overflow_hidden
            || matches!(
                cbox.style.display,
                Display::InlineBlock | Display::TableCell | Display::Flex | Display::Grid
            );
        if !child_is_bfc {
            for fc in &cbox.children {
                if fc.style.float == FloatMode::None {
                    continue;
                }
                let fmb = fc.dims.margin_box();
                let fy_top = fmb.y - cy;
                let fy_bot = (fmb.y + fmb.height) - cy;
                if fc.style.float == FloatMode::Left {
                    let fx_right = (fmb.x + fmb.width - cx).max(0.0);
                    if fy_top > cursor_y + 0.5 {
                        cursor_y = fy_top;
                        left_float_x = fx_right;
                    } else if fy_bot > left_float_bottom - 0.5 {
                        left_float_x = left_float_x.max(fx_right);
                    }
                    left_float_bottom = left_float_bottom.max(fy_bot);
                } else if fc.style.float == FloatMode::Right {
                    let fx_left = (fmb.x - cx).max(0.0);
                    if fy_top > cursor_y + 0.5 {
                        cursor_y = fy_top;
                        right_float_x = fx_left;
                    } else if fy_bot > right_float_bottom - 0.5 {
                        right_float_x = right_float_x.min(fx_left);
                    }
                    right_float_bottom = right_float_bottom.max(fy_bot);
                }
            }
        }

        if cst.display == Display::ListItem && cst.list_style_type != ListStyleType::None {
            li_counter += 1;
            let marker_str = match cst.list_style_type {
                ListStyleType::Disc => String::from("•"),
                ListStyleType::Circle => String::from("◦"),
                ListStyleType::Square => String::from("▪"),
                ListStyleType::Decimal => format!("{li_counter}."),
                ListStyleType::None => String::new(),
            };
            let (asc, _) = ctx.fonts.font_vertical_metrics(
                &cst.font_family,
                cst.font_size,
                cst.font_weight,
                false,
            );
            let mw = ctx.fonts.measure_text(
                &marker_str,
                &cst.font_family,
                cst.font_size,
                cst.font_weight,
                false,
                0.0,
            );
            cbox.list_marker = Some((
                cbox.dims.border_box().x - mw - 7.0,
                cbox.dims.content.y + asc,
                marker_str,
            ));
        }

        let c_bb = cbox.dims.border_box();
        prev_margin_bottom = cbox.dims.margin.bottom;
        // CSS2.1 §9.4.3: relative positioning offset does not affect normal-flow cursor_y.
        // Keep `cursor_y` monotonic when a non-BFC child propagated a lower wrapped float row.
        let next_cursor_y = ((c_bb.y - cbox.rel_dy) + c_bb.height + cbox.dims.margin.bottom) - cy;
        cursor_y = if !child_is_bfc && c_bb.height <= 0.5 && cursor_y > next_cursor_y {
            cursor_y
        } else {
            next_cursor_y
        };
        has_prev_block = true;
        ln.children.push(cbox);
    }

    flush_inline(
        ctx,
        ln,
        &mut inline_batch,
        &mut cursor_y,
        &mut prev_margin_bottom,
        &mut has_prev_block,
    );

    // Emit block-level `::after` pseudo-element (e.g. Acid2 `.nose div :after`)
    if let Some(ref a_st) = ln.style.after_block {
        let mut pbox = LayoutNode::new(None, (**a_st).clone());
        let child_mt = a_st.margin_top.resolve_or(cw, 0.0);
        let start_y = if has_prev_block {
            cursor_y - child_mt + if child_mt >= 0.0 && prev_margin_bottom >= 0.0 {
                child_mt.max(prev_margin_bottom) - prev_margin_bottom
            } else {
                child_mt
            }
        } else {
            cursor_y
        };
        layout_block(ctx, &mut pbox, cx, cy + start_y, cw, pos_cb);
        let pmb = pbox.dims.margin_box();
        cursor_y = (pmb.y - cy) + pmb.height;
        ln.children.push(pbox);
    }

    let establishes_bfc = ln.style.float != FloatMode::None
        || is_out_of_flow(&ln.style)
        || ln.style.overflow_hidden
        || matches!(
            ln.style.display,
            Display::InlineBlock | Display::TableCell | Display::Flex | Display::Grid
        );
    if establishes_bfc {
        cursor_y.max(left_float_bottom).max(right_float_bottom)
    } else {
        cursor_y
    }
}

// ============================================================================
// Inline Formatting Context (TrueType Word-Wrapping & Inline-Block Alignment)
// ============================================================================

enum InlineAtom {
    Word {
        text_node: NodeId,
        style_node: NodeId,
        style: ComputedStyle,
        text: String,
        width: f32,
        ascent: f32,
        line_h: f32,
        leading_space: f32,
        inline_bg: Option<[u8; 4]>,
    },
    LineBreak,
    AtomicBox(LayoutNode),
}

fn collect_inline_atoms(
    ctx: &mut LayoutSession<'_, '_>,
    nodes: &[NodeId],
    inherited_style_node: NodeId,
    inherited_style: &ComputedStyle,
    inline_bg: Option<[u8; 4]>,
    containing_w: f32,
    pos_cb: Rect,
    out: &mut Vec<InlineAtom>,
) {
    for &nid in nodes {
        match &ctx.doc.nodes[nid.0].kind {
            NodeKind::Text(raw_text) => {
                let transformed = apply_text_transform(raw_text, inherited_style.text_transform);
                let (asc, _) = ctx.fonts.font_vertical_metrics(
                    &inherited_style.font_family,
                    inherited_style.font_size,
                    inherited_style.font_weight,
                    inherited_style.italic,
                );
                let sp_w = ctx.fonts.measure_text(
                    " ",
                    &inherited_style.font_family,
                    inherited_style.font_size,
                    inherited_style.font_weight,
                    inherited_style.italic,
                    inherited_style.letter_spacing,
                );

                if matches!(inherited_style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap) {
                    for (li, line_str) in transformed.split('\n').enumerate() {
                        if li > 0 {
                            out.push(InlineAtom::LineBreak);
                        }
                        let clean = line_str.trim_end_matches('\r').replace('\t', "    ");
                        if !clean.is_empty() {
                            if inherited_style.white_space == WhiteSpace::Pre {
                                let w = ctx.fonts.measure_text(
                                    &clean,
                                    &inherited_style.font_family,
                                    inherited_style.font_size,
                                    inherited_style.font_weight,
                                    inherited_style.italic,
                                    inherited_style.letter_spacing,
                                );
                                out.push(InlineAtom::Word {
                                    text_node: nid,
                                    style_node: inherited_style_node,
                                    style: inherited_style.clone(),
                                    text: clean,
                                    width: w,
                                    ascent: asc,
                                    line_h: inherited_style.line_height,
                                    leading_space: 0.0,
                                    inline_bg,
                                });
                            } else {
                                push_wrappable_words(
                                    ctx,
                                    &clean,
                                    nid,
                                    inherited_style_node,
                                    inherited_style,
                                    asc,
                                    sp_w,
                                    inline_bg,
                                    containing_w,
                                    out,
                                );
                            }
                        }
                    }
                } else {
                    push_wrappable_words(
                        ctx,
                        &transformed,
                        nid,
                        inherited_style_node,
                        inherited_style,
                        asc,
                        sp_w,
                        inline_bg,
                        containing_w,
                        out,
                    );
                }
            }
            NodeKind::Element(el) => {
                if el.tag_name == "br" {
                    out.push(InlineAtom::LineBreak);
                    continue;
                }
                let Some(cst) = ctx.styles.get(&nid).cloned() else {
                    continue;
                };
                if cst.display == Display::None
                    || is_out_of_flow(&cst)
                    || cst.float != FloatMode::None
                {
                    continue;
                }

                if cst.display == Display::Contents {
                    let kids = ctx.doc.children(nid);
                    collect_inline_atoms(ctx, &kids, nid, &cst, inline_bg, containing_w, pos_cb, out);
                    continue;
                }

                if is_replaced_or_atomic_inline(ctx, nid)
                    || !matches!(cst.display, Display::Inline)
                {
                    let fit = if cst.width.is_auto() {
                        Some(measure_intrinsic_width(ctx, nid).min(containing_w))
                    } else {
                        None
                    };
                    let mut abox = LayoutNode::new(Some(nid), cst);
                    layout_box_internal(ctx, &mut abox, 0.0, 0.0, containing_w, pos_cb, fit);
                    out.push(InlineAtom::AtomicBox(abox));
                    continue;
                }

                let child_bg = if cst.background_color.a > 0 {
                    Some(cst.background_color.to_rgba_array())
                } else {
                    inline_bg
                };

                if let Some(before) = &cst.before_content
                    && !cst.before_out_of_flow
                {
                    let (asc, _) = ctx.fonts.font_vertical_metrics(
                        &cst.font_family,
                        cst.font_size,
                        cst.font_weight,
                        cst.italic,
                    );
                    let w = ctx.fonts.measure_text(
                        before,
                        &cst.font_family,
                        cst.font_size,
                        cst.font_weight,
                        cst.italic,
                        cst.letter_spacing,
                    );
                    out.push(InlineAtom::Word {
                        text_node: nid,
                        style_node: nid,
                        style: cst.clone(),
                        text: before.clone(),
                        width: w,
                        ascent: asc,
                        line_h: cst.line_height,
                        leading_space: 0.0,
                        inline_bg: child_bg,
                    });
                }

                let extra_left = (cst.margin_left.resolve_or(containing_w, 0.0).max(0.0)
                    + cst.padding_left.resolve_or(containing_w, 0.0).max(0.0))
                .min(200.0);
                let extra_right = (cst.margin_right.resolve_or(containing_w, 0.0).max(0.0)
                    + cst.padding_right.resolve_or(containing_w, 0.0).max(0.0))
                .min(200.0);
                if extra_left > 0.5 && !out.is_empty() {
                    out.push(InlineAtom::Word {
                        text_node: nid,
                        style_node: nid,
                        style: cst.clone(),
                        text: String::new(),
                        width: extra_left,
                        ascent: 0.0,
                        line_h: 0.0,
                        leading_space: 0.0,
                        inline_bg: None,
                    });
                }

                let kids = ctx.doc.children(nid);
                collect_inline_atoms(ctx, &kids, nid, &cst, child_bg, containing_w, pos_cb, out);

                if let Some(after) = &cst.after_content
                    && !cst.after_out_of_flow
                {
                    let (asc, _) = ctx.fonts.font_vertical_metrics(
                        &cst.font_family,
                        cst.font_size,
                        cst.font_weight,
                        cst.italic,
                    );
                    let w = ctx.fonts.measure_text(
                        after,
                        &cst.font_family,
                        cst.font_size,
                        cst.font_weight,
                        cst.italic,
                        cst.letter_spacing,
                    );
                    out.push(InlineAtom::Word {
                        text_node: nid,
                        style_node: nid,
                        style: cst.clone(),
                        text: after.clone(),
                        width: w,
                        ascent: asc,
                        line_h: cst.line_height,
                        leading_space: 0.0,
                        inline_bg: child_bg,
                    });
                }
                if extra_right > 0.5 {
                    out.push(InlineAtom::Word {
                        text_node: nid,
                        style_node: nid,
                        style: cst.clone(),
                        text: String::new(),
                        width: extra_right,
                        ascent: 0.0,
                        line_h: 0.0,
                        leading_space: 0.0,
                        inline_bg: None,
                    });
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_wrappable_words(
    ctx: &mut LayoutContext<'_>,
    raw: &str,
    text_node: NodeId,
    style_node: NodeId,
    st: &ComputedStyle,
    asc: f32,
    sp_w: f32,
    inline_bg: Option<[u8; 4]>,
    max_line_w: f32,
    out: &mut Vec<InlineAtom>,
) {
    let starts_with_ws = raw.starts_with(is_css_collapsible_ws);
    let ends_with_ws = raw.ends_with(is_css_collapsible_ws);
    let words: Vec<&str> = raw
        .split(is_css_collapsible_ws)
        .filter(|w| !w.is_empty())
        .collect();

    if words.is_empty() {
        // Preserve inter-element whitespace node (e.g. `<b>Hacker News</b> <span>new</span>`)
        if !raw.is_empty() && !out.is_empty() {
            out.push(InlineAtom::Word {
                text_node,
                style_node,
                style: st.clone(),
                text: String::new(),
                width: 0.0,
                ascent: asc,
                line_h: st.line_height,
                leading_space: sp_w,
                inline_bg: None,
            });
        }
        return;
    }

    for (idx, word) in words.iter().enumerate() {
        let lead = if idx > 0 || (starts_with_ws && !out.is_empty()) {
            sp_w
        } else {
            0.0
        };
        let w = ctx.fonts.measure_text(
            word,
            &st.font_family,
            st.font_size,
            st.font_weight,
            st.italic,
            st.letter_spacing,
        );

        // Break super-long unbroken tokens (like 150-char URLs) if wider than container
        if w > max_line_w && max_line_w > st.font_size * 3.0 && st.white_space != WhiteSpace::Nowrap {
            let mut chunk = String::new();
            let mut first_chunk = true;
            for ch in word.chars() {
                chunk.push(ch);
                let cw = ctx.fonts.measure_text(
                    &chunk,
                    &st.font_family,
                    st.font_size,
                    st.font_weight,
                    st.italic,
                    st.letter_spacing,
                );
                if cw > max_line_w * 0.92 && chunk.chars().count() > 1 {
                    let last = chunk.pop().unwrap();
                    let w_fit = ctx.fonts.measure_text(
                        &chunk,
                        &st.font_family,
                        st.font_size,
                        st.font_weight,
                        st.italic,
                        st.letter_spacing,
                    );
                    out.push(InlineAtom::Word {
                        text_node,
                        style_node,
                        style: st.clone(),
                        text: std::mem::take(&mut chunk),
                        width: w_fit,
                        ascent: asc,
                        line_h: st.line_height,
                        leading_space: if first_chunk { lead } else { 0.0 },
                        inline_bg,
                    });
                    first_chunk = false;
                    chunk.push(last);
                }
            }
            if !chunk.is_empty() {
                let cw = ctx.fonts.measure_text(
                    &chunk,
                    &st.font_family,
                    st.font_size,
                    st.font_weight,
                    st.italic,
                    st.letter_spacing,
                );
                out.push(InlineAtom::Word {
                    text_node,
                    style_node,
                    style: st.clone(),
                    text: chunk,
                    width: cw,
                    ascent: asc,
                    line_h: st.line_height,
                    leading_space: if first_chunk { lead } else { 0.0 },
                    inline_bg,
                });
            }
        } else {
            out.push(InlineAtom::Word {
                text_node,
                style_node,
                style: st.clone(),
                text: (*word).to_owned(),
                width: w,
                ascent: asc,
                line_h: st.line_height,
                leading_space: lead,
                inline_bg,
            });
        }
    }

    if ends_with_ws {
        // Attach trailing space hint if followed immediately by another inline atom
        out.push(InlineAtom::Word {
            text_node,
            style_node,
            style: st.clone(),
            text: String::new(),
            width: 0.0,
            ascent: asc,
            line_h: st.line_height,
            leading_space: sp_w,
            inline_bg: None,
        });
    }
}

fn layout_inline_run_group(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[NodeId],
    start_x: f32,
    start_y: f32,
    avail_w: f32,
    pos_cb: Rect,
) -> f32 {
    let parent_dom = parent.dom_node.unwrap_or(NodeId(0));
    let mut atoms = Vec::new();
    collect_inline_atoms(
        ctx,
        items,
        parent_dom,
        &parent.style,
        None,
        avail_w,
        pos_cb,
        &mut atoms,
    );
    if atoms.is_empty() {
        return 0.0;
    }

    struct PlacedItem {
        x_rel: f32,
        atom: InlineAtom,
    }

    let nowrap = parent.style.white_space == WhiteSpace::Nowrap;
    let align = parent.style.text_align;

    let mut lines: Vec<(Vec<PlacedItem>, f32, f32, f32)> = Vec::new();
    let mut cur_line: Vec<PlacedItem> = Vec::new();
    let mut pen_x = 0.0f32;
    let mut pending_space = 0.0f32;
    let mut max_ascent = parent.style.font_size * 0.8;
    let mut max_line_h = parent.style.line_height;

    let finish_line = |lines: &mut Vec<(Vec<PlacedItem>, f32, f32, f32)>,
                       cur: &mut Vec<PlacedItem>,
                       pen_x: &mut f32,
                       pending_sp: &mut f32,
                       asc: &mut f32,
                       lh: &mut f32,
                       def_fs: f32,
                       def_lh: f32| {
        lines.push((std::mem::take(cur), *pen_x, *asc, *lh));
        *pen_x = 0.0;
        *pending_sp = 0.0;
        *asc = def_fs * 0.8;
        *lh = def_lh;
    };

    for atom in atoms {
        match atom {
            InlineAtom::LineBreak => {
                finish_line(
                    &mut lines,
                    &mut cur_line,
                    &mut pen_x,
                    &mut pending_space,
                    &mut max_ascent,
                    &mut max_line_h,
                    parent.style.font_size,
                    parent.style.line_height,
                );
            }
            InlineAtom::Word {
                leading_space,
                ref text,
                width,
                ascent,
                line_h,
                ..
            } => {
                if text.is_empty() {
                    if !cur_line.is_empty() {
                        pending_space = pending_space.max(leading_space + width);
                    }
                    continue;
                }
                let sp = if cur_line.is_empty() {
                    0.0
                } else {
                    pending_space.max(leading_space)
                };
                if !nowrap && !cur_line.is_empty() && pen_x + sp + width > avail_w + 0.5 {
                    finish_line(
                        &mut lines,
                        &mut cur_line,
                        &mut pen_x,
                        &mut pending_space,
                        &mut max_ascent,
                        &mut max_line_h,
                        parent.style.font_size,
                        parent.style.line_height,
                    );
                } else {
                    pen_x += sp;
                }
                pending_space = 0.0;
                max_ascent = max_ascent.max(ascent);
                max_line_h = max_line_h.max(line_h);
                let x_rel = pen_x;
                pen_x += width;
                cur_line.push(PlacedItem { x_rel, atom });
            }
            InlineAtom::AtomicBox(b) => {
                let mb = b.dims.margin_box();
                let sp = if cur_line.is_empty() { 0.0 } else { pending_space };
                if !nowrap && !cur_line.is_empty() && pen_x + sp + mb.width > avail_w + 0.5 {
                    finish_line(
                        &mut lines,
                        &mut cur_line,
                        &mut pen_x,
                        &mut pending_space,
                        &mut max_ascent,
                        &mut max_line_h,
                        parent.style.font_size,
                        parent.style.line_height,
                    );
                } else {
                    pen_x += sp;
                }
                pending_space = 0.0;
                if b.style.vertical_align_px != 0.0 {
                    let va_top = (mb.height + b.style.vertical_align_px).max(mb.height);
                    max_ascent = max_ascent.max(va_top);
                    max_line_h = max_line_h.max(va_top);
                } else {
                    max_ascent = max_ascent.max(mb.height);
                    max_line_h = max_line_h.max(mb.height);
                }
                let x_rel = pen_x;
                pen_x += mb.width;
                cur_line.push(PlacedItem {
                    x_rel,
                    atom: InlineAtom::AtomicBox(b),
                });
            }
        }
    }

    if !cur_line.is_empty() {
        lines.push((cur_line, pen_x, max_ascent, max_line_h));
    }

    let mut line_y = start_y;
    for (items_in_line, line_w, line_asc, line_h) in lines {
        let align_offset = match align {
            TextAlign::Center => ((avail_w - line_w) * 0.5).max(0.0),
            TextAlign::Right => (avail_w - line_w).max(0.0),
            _ => 0.0,
        };
        let half_leading = ((line_h - line_asc * 1.25) * 0.5).max(0.0);
        let baseline_y = line_y + half_leading + line_asc;

        for placed in items_in_line {
            let abs_x = start_x + align_offset + placed.x_rel;
            match placed.atom {
                InlineAtom::Word {
                    text_node,
                    style_node,
                    style,
                    text,
                    width,
                    line_h: w_lh,
                    inline_bg,
                    ..
                } => {
                    parent.text_runs.push(TextRun {
                        text_node,
                        style_node,
                        style,
                        rect: Rect {
                            x: abs_x,
                            y: line_y,
                            width,
                            height: w_lh.min(line_h),
                        },
                        baseline_y,
                        text,
                        inline_bg,
                    });
                }
                InlineAtom::AtomicBox(mut abox) => {
                    let mb = abox.dims.margin_box();
                    let target_y = if abox.style.vertical_align_px != 0.0 {
                        baseline_y - abox.style.vertical_align_px - mb.height
                    } else if abox.style.vertical_align_bottom {
                        line_y + line_h - mb.height
                    } else {
                        // CSS2.1 default `vertical-align: baseline`
                        baseline_y - mb.height
                    };
                    abox.translate_subtree(abs_x - mb.x, target_y - mb.y);
                    parent.children.push(abox);
                }
                InlineAtom::LineBreak => {}
            }
        }
        line_y += line_h;
    }

    line_y - start_y
}

// ============================================================================
// Flexbox Formatting Context
// ============================================================================

fn layout_flex_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
) -> f32 {
    let Some(dom_id) = ln.dom_node else {
        return 0.0;
    };
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let is_row = matches!(
        ln.style.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let reverse = matches!(
        ln.style.flex_direction,
        FlexDirection::RowReverse | FlexDirection::ColumnReverse
    );
    let main_gap = if is_row {
        ln.style.column_gap
    } else {
        ln.style.row_gap
    };
    let cross_gap = if is_row {
        ln.style.row_gap
    } else {
        ln.style.column_gap
    };

    // Collect normal-flow flex items (elements + non-empty text nodes), flattening `display: contents`
    let mut raw_flex_kids = Vec::new();
    collect_flow_children(ctx.doc, ctx.styles, dom_id, 0, &mut raw_flex_kids);
    let mut item_ids: Vec<NodeId> = Vec::new();
    for cid in raw_flex_kids {
        match &ctx.doc.nodes[cid.0].kind {
            NodeKind::Element(_) => {
                if let Some(st) = ctx.styles.get(&cid) {
                    if st.display != Display::None && !is_out_of_flow(st) {
                        item_ids.push(cid);
                    }
                }
            }
            NodeKind::Text(t) if !t.trim().is_empty() => item_ids.push(cid),
            _ => {}
        }
    }
    if item_ids.is_empty() {
        return 0.0;
    }
    // CSS Flexbox §5.4: sort items stably by `order`
    if item_ids.iter().any(|id| ctx.styles.get(id).is_some_and(|s| s.order != 0)) {
        item_ids.sort_by_key(|id| ctx.styles.get(id).map(|s| s.order).unwrap_or(0));
    }
    if reverse {
        item_ids.reverse();
    }

    if is_row {
        // Measure base widths of flex items
        struct RowItem {
            id: NodeId,
            style: ComputedStyle,
            base_outer_w: f32,
            grow: f32,
            shrink: f32,
        }
        let mut items = Vec::with_capacity(item_ids.len());
        for id in item_ids {
            if matches!(ctx.doc.nodes[id.0].kind, NodeKind::Text(_)) {
                let txt = collapse_whitespace(&ctx.doc.text_content(id));
                let tw = ctx.fonts.measure_text(
                    &txt,
                    &ln.style.font_family,
                    ln.style.font_size,
                    ln.style.font_weight,
                    ln.style.italic,
                    ln.style.letter_spacing,
                );
                items.push(RowItem {
                    id,
                    style: ComputedStyle::inherit_from(&ln.style),
                    base_outer_w: tw,
                    grow: 0.0,
                    shrink: 1.0,
                });
            } else {
                let cst = ctx.styles[&id].clone();
                let (pad, bdr, mar) = resolve_edges(&cst, cw);
                let pb_m = pad.horizontal() + bdr.horizontal() + mar.horizontal();
                let mut base_w = if let Some(fb) = cst.flex_basis.resolve(cw) {
                    if cst.box_sizing == BoxSizing::BorderBox {
                        fb + mar.horizontal()
                    } else {
                        fb + pb_m
                    }
                } else if let Some(ew) = cst.width.resolve(cw) {
                    if cst.box_sizing == BoxSizing::BorderBox {
                        ew + mar.horizontal()
                    } else {
                        ew + pb_m
                    }
                } else {
                    measure_intrinsic_width(ctx, id)
                };
                if let Some(xw) = cst.max_width.resolve(cw) {
                    let cap = if cst.box_sizing == BoxSizing::BorderBox {
                        xw + mar.horizontal()
                    } else {
                        xw + pb_m
                    };
                    base_w = base_w.min(cap);
                }
                if let Some(mw) = cst.min_width.resolve(cw) {
                    let floor = if cst.box_sizing == BoxSizing::BorderBox {
                        mw + mar.horizontal()
                    } else {
                        mw + pb_m
                    };
                    base_w = base_w.max(floor);
                }
                items.push(RowItem {
                    id,
                    base_outer_w: base_w.max(0.0),
                    grow: cst.flex_grow,
                    shrink: cst.flex_shrink,
                    style: cst,
                });
            }
        }

        // Partition into flex lines (`nowrap` vs `wrap`)
        let mut flex_lines: Vec<Vec<RowItem>> = Vec::new();
        let mut cur_line: Vec<RowItem> = Vec::new();
        let mut cur_w = 0.0f32;

        for item in items {
            let add_gap = if cur_line.is_empty() { 0.0 } else { main_gap };
            if ln.style.flex_wrap == FlexWrap::Wrap
                && !cur_line.is_empty()
                && cur_w + add_gap + item.base_outer_w > cw + 0.5
            {
                flex_lines.push(std::mem::take(&mut cur_line));
                cur_w = item.base_outer_w;
                cur_line.push(item);
            } else {
                cur_w += add_gap + item.base_outer_w;
                cur_line.push(item);
            }
        }
        if !cur_line.is_empty() {
            flex_lines.push(cur_line);
        }

        let explicit_cross = if !ln.style.height.is_auto() || ln.style.aspect_ratio.is_some() {
            let raw = if ln.style.position != Position::Static {
                (pos_cb.height - ln.dims.padding.vertical()).max(0.0)
            } else {
                pos_cb.height
            };
            if raw > 0.0 { Some(raw) } else { None }
        } else {
            None
        };
        let mut line_y = cy;

        for (line_idx, fline) in flex_lines.iter().enumerate() {
            if line_idx > 0 {
                line_y += cross_gap;
            }
            let gaps_total = main_gap * (fline.len().saturating_sub(1) as f32);
            let sum_base: f32 = fline.iter().map(|i| i.base_outer_w).sum();
            let free = cw - sum_base - gaps_total;
            let sum_grow: f32 = fline.iter().map(|i| i.grow).sum();
            let sum_shrink_weight: f32 = fline.iter().map(|i| i.shrink * i.base_outer_w.max(1.0)).sum();

            let mut line_boxes: Vec<LayoutNode> = Vec::with_capacity(fline.len());
            let mut line_cross_h = 0.0f32;

            for item in fline {
                let mut target_outer_w = item.base_outer_w;
                if free > 0.0 && sum_grow > 0.0 {
                    target_outer_w += free * (item.grow / sum_grow);
                } else if free < 0.0 && sum_shrink_weight > 0.0 {
                    let ratio = (item.shrink * item.base_outer_w.max(1.0)) / sum_shrink_weight;
                    target_outer_w = (target_outer_w + free * ratio).max(0.0);
                }

                if matches!(ctx.doc.nodes[item.id.0].kind, NodeKind::Text(_)) {
                    let mut tbox = LayoutNode::new(None, item.style.clone());
                    let used_h = layout_inline_run_group(
                        ctx,
                        &mut tbox,
                        &[item.id],
                        0.0,
                        0.0,
                        target_outer_w.max(1.0),
                        pos_cb,
                    );
                    if let Some(pdom) = ln.dom_node {
                        for tr in &mut tbox.text_runs {
                            if tr.style_node == NodeId(0) {
                                tr.style_node = pdom;
                            }
                        }
                    }
                    tbox.dims.content.width = target_outer_w;
                    tbox.dims.content.height = used_h;
                    line_cross_h = line_cross_h.max(used_h);
                    line_boxes.push(tbox);
                } else {
                    let mut ibox = LayoutNode::new(Some(item.id), item.style.clone());
                    let (_, _, imar) = resolve_edges(&item.style, cw);
                    let forced_bb_w = (target_outer_w - imar.horizontal()).max(0.0);
                    let mut forced_style = item.style.clone();
                    forced_style.width = LengthVal::Px(forced_bb_w);
                    forced_style.box_sizing = BoxSizing::BorderBox;
                    // CSS Flexbox §9.4: stretched single-line column flex item (`justify-content: center`,
                    // e.g. Yandex Market hero banner `.TVqqb`) receives definite cross height before inner layout.
                    let item_align = item.style.align_self.unwrap_or(ln.style.align_items);
                    let stretched_flex_col_h = flex_lines.len() == 1
                        && item_align == AlignItems::Stretch
                        && item.style.height.is_auto()
                        && matches!(item.style.display, Display::Flex | Display::InlineFlex)
                        && matches!(
                            item.style.flex_direction,
                            FlexDirection::Column | FlexDirection::ColumnReverse
                        )
                        && item.style.justify_content != JustifyContent::FlexStart;
                    if stretched_flex_col_h && let Some(ec) = explicit_cross {
                        forced_style.height = LengthVal::Px((ec - imar.vertical()).max(0.0));
                    }
                    // CSS Flexbox §8.1: flex items resolve `auto` main margins during flex line
                    // distribution below, NOT via block horizontal centering in `resolve_box_width`!
                    if forced_style.margin_left.is_auto() {
                        forced_style.margin_left = LengthVal::zero();
                    }
                    if forced_style.margin_right.is_auto() {
                        forced_style.margin_right = LengthVal::zero();
                    }
                    ibox.style = forced_style;
                    layout_block(ctx, &mut ibox, 0.0, 0.0, cw, pos_cb);
                    ibox.style.width = item.style.width;
                    ibox.style.height = item.style.height;
                    ibox.style.box_sizing = item.style.box_sizing;
                    ibox.style.margin_left = item.style.margin_left;
                    ibox.style.margin_right = item.style.margin_right;
                    line_cross_h = line_cross_h.max(ibox.dims.margin_box().height);
                    line_boxes.push(ibox);
                }
            }

            if flex_lines.len() == 1 {
                if let Some(ec) = explicit_cross {
                    // CSS Flexbox §9.4: single-line container with definite cross size fixes line cross height
                    line_cross_h = ec;
                }
            }

            let actual_used: f32 = line_boxes.iter().map(|b| b.dims.margin_box().width).sum::<f32>()
                + gaps_total;
            let rem = (cw - actual_used).max(0.0);
            let auto_margin_count: usize = line_boxes
                .iter()
                .map(|b| {
                    usize::from(b.style.margin_left.is_auto())
                        + usize::from(b.style.margin_right.is_auto())
                })
                .sum();
            let auto_margin_unit = if auto_margin_count > 0 && rem > 0.0 {
                rem / auto_margin_count as f32
            } else {
                0.0
            };
            let n = line_boxes.len();
            let (mut cur_x, extra_gap) = if auto_margin_count > 0 {
                // CSS Flexbox §8.1: `auto` main-axis margins absorb free space instead of `justify-content`
                (cx, 0.0)
            } else {
                match ln.style.justify_content {
                    JustifyContent::FlexStart => (cx, 0.0),
                    JustifyContent::FlexEnd => (cx + rem, 0.0),
                    JustifyContent::Center => (cx + rem * 0.5, 0.0),
                    JustifyContent::SpaceBetween if n > 1 => (cx, rem / (n - 1) as f32),
                    JustifyContent::SpaceAround if n > 0 => {
                        let g = rem / n as f32;
                        (cx + g * 0.5, g)
                    }
                    JustifyContent::SpaceEvenly if n > 0 => {
                        let g = rem / (n + 1) as f32;
                        (cx + g, g)
                    }
                    _ => (cx, 0.0),
                }
            };

            for mut ibox in line_boxes {
                if ibox.style.margin_left.is_auto() {
                    cur_x += auto_margin_unit;
                }
                let align = ibox.style.align_self.unwrap_or(ln.style.align_items);
                if align == AlignItems::Stretch && ibox.style.height.is_auto() {
                    let extra_v = ibox.dims.padding.vertical()
                        + ibox.dims.border.vertical()
                        + ibox.dims.margin.vertical();
                    let target_h = (line_cross_h - extra_v).max(0.0);
                    let stretched = if explicit_cross.is_some() && ibox.style.overflow_hidden {
                        target_h
                    } else {
                        target_h.max(ibox.dims.content.height)
                    };
                    ibox.dims.content.height = stretched;
                }
                let mb = ibox.dims.margin_box();
                let y_off = match align {
                    AlignItems::FlexEnd => (line_cross_h - mb.height).max(0.0),
                    AlignItems::Center => ((line_cross_h - mb.height) * 0.5).max(0.0),
                    _ => 0.0,
                };
                ibox.translate_subtree(cur_x - mb.x, (line_y + y_off) - mb.y);
                cur_x += mb.width + main_gap + extra_gap;
                if ibox.style.margin_right.is_auto() {
                    cur_x += auto_margin_unit;
                }
                ln.children.push(ibox);
            }

            line_y += line_cross_h;
        }

        line_y - cy
    } else {
        // `flex-direction: column | column-reverse`
        let mut col_boxes: Vec<LayoutNode> = Vec::with_capacity(item_ids.len());
        for id in item_ids {
            if matches!(ctx.doc.nodes[id.0].kind, NodeKind::Text(_)) {
                let mut tbox = LayoutNode::new(None, ComputedStyle::inherit_from(&ln.style));
                let h = layout_inline_run_group(ctx, &mut tbox, &[id], 0.0, 0.0, cw, pos_cb);
                if let Some(pdom) = ln.dom_node {
                    for tr in &mut tbox.text_runs {
                        if tr.style_node == NodeId(0) {
                            tr.style_node = pdom;
                        }
                    }
                }
                tbox.dims.content.width = cw;
                tbox.dims.content.height = h;
                col_boxes.push(tbox);
            } else {
                let cst = ctx.styles[&id].clone();
                let align = cst.align_self.unwrap_or(ln.style.align_items);
                let fit = if align != AlignItems::Stretch && cst.width.is_auto() {
                    Some(measure_intrinsic_width(ctx, id).min(cw))
                } else {
                    None
                };
                let mut ibox = LayoutNode::new(Some(id), cst);
                layout_box_internal(ctx, &mut ibox, 0.0, 0.0, cw, pos_cb, fit);
                // CSS Flexbox §9.4: stretched replaced item (`<img style="object-fit: contain; height: 100%">`)
                // inside a column flex container stretches across the cross axis so `object-fit` centers cleanly!
                if align == AlignItems::Stretch
                    && ibox.style.width.is_auto()
                    && ibox.style.object_fit != ferrum_css::ObjectFit::Fill
                {
                    let extra_h = ibox.dims.padding.horizontal()
                        + ibox.dims.border.horizontal()
                        + ibox.dims.margin.horizontal();
                    let stretched_w = (cw - extra_h).max(ibox.dims.content.width);
                    ibox.dims.content.width = stretched_w;
                }
                col_boxes.push(ibox);
            }
        }

        let gaps = main_gap * (col_boxes.len().saturating_sub(1) as f32);
        let total_h: f32 = col_boxes
            .iter()
            .map(|b| b.dims.margin_box().height)
            .sum::<f32>()
            + gaps;

        let container_h = ln.style.height.resolve(pos_cb.height).unwrap_or(total_h);
        let rem = (container_h - total_h).max(0.0);
        let sum_grow: f32 = col_boxes.iter().map(|b| b.style.flex_grow).sum();

        let n = col_boxes.len();
        let (mut cur_y, extra_gap) = if rem > 0.0 && sum_grow > 0.0 {
            (cy, 0.0)
        } else {
            match ln.style.justify_content {
                JustifyContent::FlexStart => (cy, 0.0),
                JustifyContent::FlexEnd => (cy + rem, 0.0),
                JustifyContent::Center => (cy + rem * 0.5, 0.0),
                JustifyContent::SpaceBetween if n > 1 => (cy, rem / (n - 1) as f32),
                JustifyContent::SpaceAround if n > 0 => {
                    let g = rem / n as f32;
                    (cy + g * 0.5, g)
                }
                JustifyContent::SpaceEvenly if n > 0 => {
                    let g = rem / (n + 1) as f32;
                    (cy + g, g)
                }
                _ => (cy, 0.0),
            }
        };

        for mut ibox in col_boxes {
            if rem > 0.0 && sum_grow > 0.0 && ibox.style.flex_grow > 0.0 {
                ibox.dims.content.height += rem * (ibox.style.flex_grow / sum_grow);
            }
            let mb = ibox.dims.margin_box();
            let align = ibox.style.align_self.unwrap_or(ln.style.align_items);
            let x_off = match align {
                AlignItems::FlexEnd => (cw - mb.width).max(0.0),
                AlignItems::Center => ((cw - mb.width) * 0.5).max(0.0),
                _ => 0.0,
            };
            ibox.translate_subtree((cx + x_off) - mb.x, cur_y - mb.y);
            cur_y += ibox.dims.margin_box().height + main_gap + extra_gap;
            ln.children.push(ibox);
        }

        (cur_y - cy - main_gap - extra_gap).max(0.0)
    }
}

// ============================================================================
// CSS Grid Formatting Context
// ============================================================================

fn layout_grid_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
) -> f32 {
    let Some(dom_id) = ln.dom_node else {
        return 0.0;
    };
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let col_gap = ln.style.column_gap;
    let row_gap = ln.style.row_gap;

    let mut raw_grid_kids = Vec::new();
    collect_element_flow_children(ctx.doc, ctx.styles, dom_id, 0, &mut raw_grid_kids);
    let items: Vec<NodeId> = raw_grid_kids
        .into_iter()
        .filter(|&id| {
            ctx.styles
                .get(&id)
                .map(|s| s.display != Display::None && !is_out_of_flow(s))
                .unwrap_or(false)
        })
        .collect();
    if items.is_empty() {
        return 0.0;
    }

    // Helper to resolve named grid lines (e.g. `col-chat-start / col-chat-end`) against `[names]`
    let resolve_named_line = |line_names: &[Vec<String>], target: &str| -> Option<usize> {
        for (idx, names) in line_names.iter().enumerate() {
            if names.iter().any(|n| n == target) {
                return Some(idx);
            }
        }
        None
    };
    let resolve_named_range = |line_names: &[Vec<String>],
                               named: &Option<(String, Option<String>)>|
     -> Option<(usize, usize)> {
        let (start_name, end_opt) = named.as_ref()?;
        let s = resolve_named_line(line_names, start_name)?;
        let e = if let Some(en) = end_opt {
            resolve_named_line(line_names, en).unwrap_or(s + 1)
        } else {
            s + 1
        };
        Some((s, e.max(s + 1)))
    };

    // Pre-compute area map & track count so `min-content`/`auto` tracks can measure their assigned items
    let has_named_areas = !ln.style.grid_template_areas.is_empty();
    let has_explicit_pos = has_named_areas
        || !ln.style.grid_template_rows.is_empty()
        || items.iter().any(|id| {
            let s = &ctx.styles[id];
            s.grid_column.is_some()
                || s.grid_row.is_some()
                || s.grid_col_named.is_some()
                || s.grid_row_named.is_some()
        });

    let mut area_rects: HashMap<&str, (usize, usize, usize, usize)> = HashMap::new();
    for (ri, row) in ln.style.grid_template_areas.iter().enumerate() {
        for (ci, name) in row.iter().enumerate() {
            if name == "." {
                continue;
            }
            let e = area_rects
                .entry(name.as_str())
                .or_insert((ci, ci + 1, ri, ri + 1));
            e.0 = e.0.min(ci);
            e.1 = e.1.max(ci + 1);
            e.2 = e.2.min(ri);
            e.3 = e.3.max(ri + 1);
        }
    }

    // Resolve grid column track widths
    let col_widths: Vec<f32> = if let Some(min_px) = ln.style.grid_auto_fit_min {
        let cols = (((cw + col_gap) / (min_px + col_gap)).floor() as usize).max(1);
        let w = ((cw - col_gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(10.0);
        vec![w; cols]
    } else if !ln.style.grid_template_columns.is_empty() {
        let tracks = &ln.style.grid_template_columns;
        let t_len = tracks.len();
        let gaps = col_gap * (t_len.saturating_sub(1) as f32);
        let mut fixed_sum = 0.0f32;
        let mut fr_sum = 0.0f32;
        let mut resolved = vec![0.0f32; t_len];
        let has_fr_track = tracks
            .iter()
            .any(|t| matches!(t, GridTrack::Fr(_) | GridTrack::MaxCapFr(_)));

        // Estimate per-column intrinsic size for `MinContent` tracks (and `Auto` tracks paired with `fr`!)
        let mut min_col_sizes = vec![0.0f32; t_len];
        let needs_intrinsic_col = tracks
            .iter()
            .any(|t| *t == GridTrack::MinContent || (has_fr_track && *t == GridTrack::Auto));
        if needs_intrinsic_col {
            for (idx, &cid) in items.iter().enumerate() {
                let cst = &ctx.styles[&cid];
                let col_range = if let Some(ref area) = cst.grid_area
                    && let Some(&(ac0, ac1, _, _)) = area_rects.get(area.as_str())
                {
                    (ac0.min(t_len - 1), ac1.min(t_len))
                } else if let Some((gc0, gc1)) = cst
                    .grid_column
                    .or_else(|| resolve_named_range(&ln.style.grid_col_line_names, &cst.grid_col_named))
                {
                    (gc0.min(t_len - 1), gc1.min(t_len))
                } else {
                    let c0 = idx % t_len;
                    (c0, c0 + 1)
                };
                if col_range.1 == col_range.0 + 1
                    && (tracks[col_range.0] == GridTrack::MinContent
                        || (has_fr_track && tracks[col_range.0] == GridTrack::Auto))
                {
                    let item_w = measure_intrinsic_width(ctx, cid).min(cw * 0.5);
                    min_col_sizes[col_range.0] = min_col_sizes[col_range.0].max(item_w);
                }
            }
        }

        for (i, &t) in tracks.iter().enumerate() {
            match t {
                GridTrack::Px(p) => {
                    resolved[i] = p;
                    fixed_sum += p;
                }
                GridTrack::Percent(pct) => {
                    let p = cw * (pct / 100.0);
                    resolved[i] = p;
                    fixed_sum += p;
                }
                GridTrack::Calc { px, percent } => {
                    let p = (cw * (percent / 100.0) + px).max(0.0);
                    resolved[i] = p;
                    fixed_sum += p;
                }
                GridTrack::MinContent => {
                    resolved[i] = min_col_sizes[i];
                    fixed_sum += min_col_sizes[i];
                }
                GridTrack::Auto if has_fr_track => {
                    resolved[i] = min_col_sizes[i];
                    fixed_sum += min_col_sizes[i];
                }
                GridTrack::Fr(fr) => fr_sum += fr,
                GridTrack::MaxCapFr(_) | GridTrack::Auto => fr_sum += 1.0,
            }
        }
        let rem = (cw - fixed_sum - gaps).max(0.0);
        if fr_sum > 0.0 {
            for (i, &t) in tracks.iter().enumerate() {
                match t {
                    GridTrack::Fr(fr) => resolved[i] = rem * (fr / fr_sum),
                    GridTrack::MaxCapFr(cap) => resolved[i] = (rem * (1.0 / fr_sum)).min(cap),
                    GridTrack::Auto if !has_fr_track => resolved[i] = rem * (1.0 / fr_sum),
                    _ => {}
                }
            }
        }
        resolved
    } else if ln.style.grid_auto_flow_column {
        items
            .iter()
            .map(|&cid| measure_intrinsic_width(ctx, cid).min(cw).max(1.0))
            .collect()
    } else {
        vec![cw]
    };

    let num_cols = col_widths.len().max(1);

    if has_explicit_pos {
        // Compute column x-offsets
        let mut col_xs = Vec::with_capacity(num_cols);
        let mut acc_x = cx;
        for &w in &col_widths {
            col_xs.push(acc_x);
            acc_x += w + col_gap;
        }

        #[derive(Clone, Copy)]
        struct PlacedGrid {
            id: NodeId,
            c0: usize,
            c1: usize,
            r0: usize,
            r1: usize,
        }
        // Pass 1: Place explicitly positioned items first & mark occupied cells, then auto-place remaining items
        let mut placements: Vec<Option<PlacedGrid>> = vec![None; items.len()];
        let mut occupied: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
        let mut max_row = ln
            .style
            .grid_template_areas
            .len()
            .max(ln.style.grid_template_rows.len())
            .max(1);

        for (idx, &cid) in items.iter().enumerate() {
            let cst = &ctx.styles[&cid];
            let resolved_col = cst
                .grid_column
                .or_else(|| resolve_named_range(&ln.style.grid_col_line_names, &cst.grid_col_named));
            let resolved_row = cst
                .grid_row
                .or_else(|| resolve_named_range(&ln.style.grid_row_line_names, &cst.grid_row_named));
            if let Some(ref area) = cst.grid_area
                && let Some(&(ac0, ac1, ar0, ar1)) = area_rects.get(area.as_str())
            {
                let c0 = ac0.min(num_cols - 1);
                let c1 = ac1.min(num_cols).max(c0 + 1);
                let r0 = ar0;
                let r1 = ar1.max(r0 + 1);
                for r in r0..r1 {
                    for c in c0..c1 {
                        occupied.insert((c, r));
                    }
                }
                max_row = max_row.max(r1);
                placements[idx] = Some(PlacedGrid { id: cid, c0, c1, r0, r1 });
            } else if resolved_col.is_some() && resolved_row.is_some() {
                let (gc0, gc1) = resolved_col.unwrap();
                let (gr0, gr1) = resolved_row.unwrap();
                let c0 = gc0.min(num_cols - 1);
                let c1 = gc1.min(num_cols).max(c0 + 1);
                let r0 = gr0;
                let r1 = gr1.max(r0 + 1);
                for r in r0..r1 {
                    for c in c0..c1 {
                        occupied.insert((c, r));
                    }
                }
                max_row = max_row.max(r1);
                placements[idx] = Some(PlacedGrid { id: cid, c0, c1, r0, r1 });
            }
        }

        let mut auto_idx = 0usize;
        for (idx, &cid) in items.iter().enumerate() {
            if placements[idx].is_some() {
                continue;
            }
            let cst = &ctx.styles[&cid];
            let resolved_col = cst
                .grid_column
                .or_else(|| resolve_named_range(&ln.style.grid_col_line_names, &cst.grid_col_named));
            let resolved_row = cst
                .grid_row
                .or_else(|| resolve_named_range(&ln.style.grid_row_line_names, &cst.grid_row_named));
            let (c0, c1, r0, r1) = if let Some((gc0, gc1)) = resolved_col {
                let c0 = gc0.min(num_cols - 1);
                let c1 = gc1.min(num_cols).max(c0 + 1);
                let mut r0 = 0usize;
                while (c0..c1).any(|c| occupied.contains(&(c, r0))) && r0 < 1024 {
                    r0 += 1;
                }
                (c0, c1, r0, r0 + 1)
            } else if let Some((gr0, gr1)) = resolved_row {
                let r0 = gr0;
                let r1 = gr1.max(r0 + 1);
                let mut c0 = 0usize;
                while c0 < num_cols && (r0..r1).any(|r| occupied.contains(&(c0, r))) {
                    c0 += 1;
                }
                let c0 = c0.min(num_cols - 1);
                (c0, c0 + 1, r0, r1)
            } else {
                while occupied.contains(&(auto_idx % num_cols, auto_idx / num_cols)) && auto_idx < 4096 {
                    auto_idx += 1;
                }
                let c0 = auto_idx % num_cols;
                let r0 = auto_idx / num_cols;
                auto_idx += 1;
                (c0, c0 + 1, r0, r0 + 1)
            };
            for r in r0..r1 {
                for c in c0..c1 {
                    occupied.insert((c, r));
                }
            }
            max_row = max_row.max(r1);
            placements[idx] = Some(PlacedGrid { id: cid, c0, c1, r0, r1 });
        }
        let placements: Vec<PlacedGrid> = placements.into_iter().flatten().collect();

        // Pre-seed explicit non-`fr` `grid-template-rows` track heights (`Px`, `Percent`, `Calc`)
        let container_h = if pos_cb.height > 0.0 {
            if ln.style.position != Position::Static {
                (pos_cb.height - ln.dims.padding.vertical()).max(0.0)
            } else {
                pos_cb.height
            }
        } else {
            0.0
        };
        let mut row_heights = vec![0.0f32; max_row];
        let mut row_is_explicit = vec![false; max_row];
        let mut row_is_fr = vec![0.0f32; max_row];
        let mut fr_r_total = 0.0f32;
        if !ln.style.grid_template_rows.is_empty() {
            let rtracks = &ln.style.grid_template_rows;
            for (i, &rt) in rtracks.iter().enumerate() {
                if i >= max_row {
                    break;
                }
                match rt {
                    GridTrack::Px(p) => {
                        row_heights[i] = p;
                        row_is_explicit[i] = true;
                    }
                    GridTrack::Percent(pct) if container_h > 0.0 => {
                        row_heights[i] = container_h * (pct / 100.0);
                        row_is_explicit[i] = true;
                    }
                    GridTrack::Calc { px, percent } if container_h > 0.0 => {
                        row_heights[i] = (container_h * (percent / 100.0) + px).max(0.0);
                        row_is_explicit[i] = true;
                    }
                    GridTrack::Fr(fr) if fr > 0.0 => {
                        row_is_fr[i] = fr;
                        fr_r_total += fr;
                    }
                    _ => {}
                }
            }
        }

        // First lay out items in non-`fr` single rows so `auto` row heights are known BEFORE distributing `1fr`!
        let mut laid_out: Vec<Option<(LayoutNode, usize, usize)>> = (0..placements.len()).map(|_| None).collect();
        for (idx, p) in placements.iter().enumerate() {
            let spans_fr = (p.r0..p.r1).any(|r| row_is_fr[r] > 0.0);
            if spans_fr {
                continue;
            }
            let span_w: f32 = col_widths[p.c0..p.c1].iter().sum::<f32>()
                + col_gap * ((p.c1 - p.c0).saturating_sub(1) as f32);
            let explicit_span_h: f32 = row_heights[p.r0..p.r1].iter().sum::<f32>()
                + row_gap * ((p.r1 - p.r0).saturating_sub(1) as f32);
            let item_cb = if explicit_span_h > 0.0 {
                Rect {
                    height: explicit_span_h,
                    ..pos_cb
                }
            } else {
                pos_cb
            };
            let cst = ctx.styles[&p.id].clone();
            let mut cbox = LayoutNode::new(Some(p.id), cst);
            layout_block(ctx, &mut cbox, col_xs[p.c0], cy, span_w, item_cb);
            let h = cbox.dims.margin_box().height;
            if p.r1 == p.r0 + 1 {
                if !row_is_explicit[p.r0] {
                    row_heights[p.r0] = row_heights[p.r0].max(h);
                }
            } else if (p.r0..p.r1).any(|r| !row_is_explicit[r]) {
                let cur_span: f32 = row_heights[p.r0..p.r1].iter().sum::<f32>();
                if h > cur_span {
                    row_heights[p.r1 - 1] += h - cur_span;
                }
            }
            laid_out[idx] = Some((cbox, p.r0, p.r1));
        }

        // Now distribute remaining container height across `fr` row tracks (e.g. `auto 1fr auto`!)
        if container_h > 0.0 && fr_r_total > 0.0 {
            let used_non_fr: f32 = row_heights
                .iter()
                .enumerate()
                .filter(|&(i, _)| row_is_fr[i] <= 0.0)
                .map(|(_, &h)| h)
                .sum();
            let gaps_r = row_gap * (max_row.saturating_sub(1) as f32);
            let rem_r = (container_h - used_non_fr - gaps_r).max(0.0);
            for i in 0..max_row {
                if row_is_fr[i] > 0.0 {
                    row_heights[i] = rem_r * (row_is_fr[i] / fr_r_total);
                    row_is_explicit[i] = true;
                }
            }
        }

        // Lay out remaining items (spanning `fr` rows, e.g. `Standalone-Sidebar` spanning `row-all-start/row-all-end`)
        for (idx, p) in placements.iter().enumerate() {
            if laid_out[idx].is_some() {
                continue;
            }
            let span_w: f32 = col_widths[p.c0..p.c1].iter().sum::<f32>()
                + col_gap * ((p.c1 - p.c0).saturating_sub(1) as f32);
            let explicit_span_h: f32 = row_heights[p.r0..p.r1].iter().sum::<f32>()
                + row_gap * ((p.r1 - p.r0).saturating_sub(1) as f32);
            let item_cb = if explicit_span_h > 0.0 {
                Rect {
                    height: explicit_span_h,
                    ..pos_cb
                }
            } else {
                pos_cb
            };
            let mut cst = ctx.styles[&p.id].clone();
            let orig_h = cst.height;
            // Grid item default `align-self: stretch` gives full row-span height when `height: auto`
            // and row span is definite (e.g. `Standalone-Sidebar` spanning `row-all-start / row-all-end`)
            if explicit_span_h > 0.0
                && cst.height.is_auto()
                && cst.align_self.unwrap_or(ln.style.align_items) == AlignItems::Stretch
            {
                cst.height = LengthVal::Px(explicit_span_h);
            }
            let mut cbox = LayoutNode::new(Some(p.id), cst);
            layout_block(ctx, &mut cbox, col_xs[p.c0], cy, span_w, item_cb);
            cbox.style.height = orig_h;
            let h = cbox.dims.margin_box().height;
            if p.r1 == p.r0 + 1 && !row_is_explicit[p.r0] {
                row_heights[p.r0] = row_heights[p.r0].max(h);
            }
            laid_out[idx] = Some((cbox, p.r0, p.r1));
        }

        let mut row_ys = Vec::with_capacity(max_row);
        let mut acc_y = cy;
        for &rh in &row_heights {
            row_ys.push(acc_y);
            if rh > 0.0 {
                acc_y += rh + row_gap;
            }
        }

        for (mut cbox, r0, _r1) in laid_out.into_iter().flatten() {
            let dy = row_ys[r0] - cy;
            if dy.abs() > 0.01 {
                cbox.translate_subtree(0.0, dy);
            }
            ln.children.push(cbox);
        }

        return (acc_y - cy - row_gap).max(0.0);
    }

    let mut cur_y = cy;

    for row_chunk in items.chunks(num_cols) {
        let mut row_boxes = Vec::with_capacity(row_chunk.len());
        let mut row_h = 0.0f32;
        let row_track_sum: f32 = row_chunk
            .iter()
            .enumerate()
            .map(|(i, _)| col_widths[i])
            .sum::<f32>()
            + col_gap * (row_chunk.len().saturating_sub(1) as f32);
        let rem_x = (cw - row_track_sum).max(0.0);
        let mut col_x = match ln.style.justify_content {
            JustifyContent::Center => cx + rem_x * 0.5,
            JustifyContent::FlexEnd => cx + rem_x,
            _ => cx,
        };

        for (col_idx, &cid) in row_chunk.iter().enumerate() {
            let track_w = col_widths[col_idx];
            let cst = ctx.styles[&cid].clone();
            let mut cbox = LayoutNode::new(Some(cid), cst);
            layout_block(ctx, &mut cbox, col_x, cur_y, track_w, pos_cb);
            row_h = row_h.max(cbox.dims.margin_box().height);
            row_boxes.push(cbox);
            col_x += track_w + col_gap;
        }

        // Stretch equal-height grid cards in the row when height is `auto`
        for mut cbox in row_boxes {
            if cbox.style.height.is_auto() && ln.style.align_items == AlignItems::Stretch {
                let extra = cbox.dims.padding.vertical()
                    + cbox.dims.border.vertical()
                    + cbox.dims.margin.vertical();
                cbox.dims.content.height = (row_h - extra).max(cbox.dims.content.height);
            }
            ln.children.push(cbox);
        }

        cur_y += row_h + row_gap;
    }

    (cur_y - cy - row_gap).max(0.0)
}

// ============================================================================
// HTML Table Formatting Context (`<table>`, `<tr>`, `<td>`, `<th>`, `colspan`)
// ============================================================================

fn layout_table_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
) -> f32 {
    let Some(table_id) = ln.dom_node else {
        return 0.0;
    };
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let avail_w = ln.dims.content.width;
    let spacing = if ln.style.border_collapse {
        0.0
    } else {
        ln.style.border_spacing
    };

    // Gather all rows (`<tr>`) and anonymous table rows (direct non-row children in `display: table`)
    struct CellEntry {
        id: NodeId,
        colspan: usize,
    }
    let mut grid_rows: Vec<(Option<NodeId>, Vec<CellEntry>)> = Vec::new();
    let mut anon_cells: Vec<CellEntry> = Vec::new();

    let flush_anon = |anon: &mut Vec<CellEntry>, rows: &mut Vec<(Option<NodeId>, Vec<CellEntry>)>| {
        if !anon.is_empty() {
            rows.push((None, std::mem::take(anon)));
        }
    };

    for child in ctx.doc.element_children(table_id) {
        let Some(cst) = ctx.styles.get(&child) else {
            continue;
        };
        if cst.display == Display::None {
            continue;
        }
        let tag = ctx.doc.as_element(child).map(|e| e.tag_name.as_str());
        if cst.display == Display::TableRow || tag == Some("tr") {
            flush_anon(&mut anon_cells, &mut grid_rows);
            let mut cells = Vec::new();
            for cell_id in ctx.doc.element_children(child) {
                let Some(st) = ctx.styles.get(&cell_id) else {
                    continue;
                };
                if st.display == Display::None {
                    continue;
                }
                let colspan = ctx
                    .doc
                    .get_attribute(cell_id, "colspan")
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, 32);
                cells.push(CellEntry {
                    id: cell_id,
                    colspan,
                });
            }
            grid_rows.push((Some(child), cells));
        } else if cst.display == Display::TableRowGroup
            || matches!(tag, Some("thead" | "tbody" | "tfoot"))
        {
            flush_anon(&mut anon_cells, &mut grid_rows);
            for tr in ctx.doc.element_children(child) {
                if ctx
                    .styles
                    .get(&tr)
                    .map(|s| s.display != Display::None)
                    .unwrap_or(false)
                {
                    let mut cells = Vec::new();
                    for cell_id in ctx.doc.element_children(tr) {
                        let Some(st) = ctx.styles.get(&cell_id) else {
                            continue;
                        };
                        if st.display == Display::None {
                            continue;
                        }
                        let colspan = ctx
                            .doc
                            .get_attribute(cell_id, "colspan")
                            .and_then(|s| s.trim().parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, 32);
                        cells.push(CellEntry {
                            id: cell_id,
                            colspan,
                        });
                    }
                    grid_rows.push((Some(tr), cells));
                }
            }
        } else {
            // CSS2.1 §17.2.1: anonymous table-row & table-cell around direct non-row children
            // (e.g. Acid2 `ul { display: table } li { display: table-cell | table | list-item }`)
            anon_cells.push(CellEntry {
                id: child,
                colspan: 1,
            });
        }
    }
    flush_anon(&mut anon_cells, &mut grid_rows);

    let mut num_cols = 0usize;
    for (_, cells) in &grid_rows {
        let sum: usize = cells.iter().map(|c| c.colspan).sum();
        num_cols = num_cols.max(sum);
    }
    if num_cols == 0 {
        return 0.0;
    }

    // Measure intrinsic preferred width & track explicit fixed-px columns (CSS2.1 §17.5.2.2)
    let mut col_pref = vec![0.0f32; num_cols];
    let mut col_is_fixed = vec![false; num_cols];
    for (_, cells) in &grid_rows {
        let mut c_idx = 0usize;
        for cell in cells {
            let w = measure_intrinsic_width(ctx, cell.id).max(1.0);
            if cell.colspan == 1
                && c_idx < num_cols
                && let Some(cst) = ctx.styles.get(&cell.id)
                && matches!(cst.width, LengthVal::Px(_))
            {
                col_is_fixed[c_idx] = true;
            }
            let per_col = w / (cell.colspan as f32);
            for k in 0..cell.colspan {
                if c_idx + k < num_cols {
                    col_pref[c_idx + k] = col_pref[c_idx + k].max(per_col);
                }
            }
            c_idx += cell.colspan;
        }
    }

    let total_spacing = spacing * ((num_cols + 1) as f32);
    let usable_w = (avail_w - total_spacing).max(num_cols as f32 * 4.0);
    let pref_sum: f32 = col_pref.iter().sum::<f32>().max(1.0);

    let table_has_explicit_w = !ln.style.width.is_auto();
    let target_sum = if table_has_explicit_w || pref_sum > usable_w {
        usable_w
    } else {
        pref_sum
    };

    let col_widths: Vec<f32> = if target_sum > pref_sum + 0.5 {
        // Keep fixed-px columns at their explicit width and distribute surplus to auto columns
        let flex_sum: f32 = col_pref
            .iter()
            .enumerate()
            .filter(|&(i, _)| !col_is_fixed[i])
            .map(|(_, &p)| p)
            .sum();
        if flex_sum > 0.5 {
            let extra = target_sum - pref_sum;
            col_pref
                .iter()
                .enumerate()
                .map(|(i, &p)| {
                    if col_is_fixed[i] {
                        p
                    } else {
                        p + extra * (p / flex_sum)
                    }
                })
                .collect()
        } else {
            col_pref
                .iter()
                .map(|&p| (p / pref_sum) * target_sum)
                .collect()
        }
    } else {
        col_pref
            .iter()
            .map(|&p| (p / pref_sum) * target_sum)
            .collect()
    };

    if !table_has_explicit_w && pref_sum < usable_w {
        ln.dims.content.width = target_sum + total_spacing;
    }

    let table_cellpadding = ctx
        .doc
        .get_attribute(table_id, "cellpadding")
        .and_then(|s| s.trim().trim_end_matches("px").parse::<f32>().ok());

    let mut cur_y = cy + spacing;
    for (tr_id_opt, cells) in grid_rows {
        let tr_style = tr_id_opt
            .and_then(|id| ctx.styles.get(&id).cloned())
            .unwrap_or_default();
        let mut tr_box = LayoutNode::new(tr_id_opt, tr_style);
        let mut col_idx = 0usize;
        let mut col_x = cx + spacing;
        let mut row_h = 0.0f32;

        for cell in cells {
            let span = cell.colspan.min(num_cols - col_idx);
            let cell_w: f32 = col_widths[col_idx..col_idx + span].iter().sum::<f32>()
                + spacing * (span.saturating_sub(1) as f32);

            let mut cst = ctx.styles[&cell.id].clone();
            // HTML `cellpadding` acts as a presentational default; never clobber explicit author CSS padding
            if let Some(cp) = table_cellpadding {
                if cst.padding_top == LengthVal::Px(1.0) {
                    cst.padding_top = LengthVal::Px(cp);
                }
                if cst.padding_right == LengthVal::Px(1.0) {
                    cst.padding_right = LengthVal::Px(cp);
                }
                if cst.padding_bottom == LengthVal::Px(1.0) {
                    cst.padding_bottom = LengthVal::Px(cp);
                }
                if cst.padding_left == LengthVal::Px(1.0) {
                    cst.padding_left = LengthVal::Px(cp);
                }
            }
            let mut cbox = LayoutNode::new(Some(cell.id), cst);
            cbox.style.width = LengthVal::Px(cell_w);
            cbox.style.box_sizing = BoxSizing::BorderBox;
            layout_block(ctx, &mut cbox, col_x, cur_y, cell_w, pos_cb);
            row_h = row_h.max(cbox.dims.border_box().height);
            tr_box.children.push(cbox);

            col_x += cell_w + spacing;
            col_idx += span;
        }

        // Equalize cell heights across the row
        for cbox in &mut tr_box.children {
            let extra = cbox.dims.padding.vertical() + cbox.dims.border.vertical();
            cbox.dims.content.height = (row_h - extra).max(cbox.dims.content.height);
        }

        tr_box.dims.content = Rect {
            x: cx + spacing,
            y: cur_y,
            width: (col_x - cx - spacing).max(0.0),
            height: row_h,
        };
        ln.children.push(tr_box);
        cur_y += row_h + spacing;
    }

    (cur_y - cy).max(0.0)
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn apply_text_transform(s: &str, tt: TextTransform) -> String {
    match tt {
        TextTransform::None => s.to_owned(),
        TextTransform::Uppercase => s.to_uppercase(),
        TextTransform::Lowercase => s.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(s.len());
            let mut cap_next = true;
            for ch in s.chars() {
                if ch.is_whitespace() {
                    cap_next = true;
                    out.push(ch);
                } else if cap_next {
                    for u in ch.to_uppercase() {
                        out.push(u);
                    }
                    cap_next = false;
                } else {
                    out.push(ch);
                }
            }
            out
        }
    }
}
