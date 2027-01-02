//! Display Tree Painter (stacking-context `z-index` aware, viewport-culled,
//! supporting `<canvas>` 2D/WebGL surfaces, `<svg>`, `<img>`, and form controls)
//! and accurate coordinate Hit-Testing.

use crate::box_model::{ElementScroll, LayoutNode, LayoutTree, PseudoOrigin, Rect, SearchMatch};
use crate::stacking::{Phase, PlacedView, Placement, mapped};
use ferrum_css::matrix::Affine;
use ferrum_css::ComputedStyle;
use ferrum_html::{Document, NodeId};
use ferrum_image::svg::InlineSvg;
use ferrum_image::RgbaImage;
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;
mod background;

/// Paints a computed style's background (color, gradients, images) into an
/// arbitrary box; used by native form-control pseudo-element painting.
pub(crate) fn paint_box_background(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    bounds: Rect,
    radii: [f32; 4],
    opacity: f32,
    style: &ComputedStyle,
) {
    let z = params.zoom.max(0.1);
    let ref_w = (bounds.width / z).max(0.0);
    let border = crate::box_model::EdgeSizes {
        top: style.border_top_width,
        right: style.border_right_width,
        bottom: style.border_bottom_width,
        left: style.border_left_width,
    };
    let padding = crate::box_model::EdgeSizes {
        top: style.padding_top.resolve_or(ref_w, 0.0).max(0.0),
        right: style.padding_right.resolve_or(ref_w, 0.0).max(0.0),
        bottom: style.padding_bottom.resolve_or(ref_w, 0.0).max(0.0),
        left: style.padding_left.resolve_or(ref_w, 0.0).max(0.0),
    };
    background::paint(
        painter,
        params,
        bounds,
        radii,
        [border, padding],
        opacity,
        style,
        true,
    );
}

/// Cache key for rasterized inline `<svg>` elements:
/// `(node, pixel_w, pixel_h, current_color, css_viewport_w_bits, css_viewport_h_bits)`.
pub type SvgCacheKey = (NodeId, u32, u32, [u8; 4], u32, u32);

pub struct PaintWebpageParams<'a> {
    pub doc: &'a Document,
    pub layout: &'a LayoutTree,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub images: &'a HashMap<String, ferrum_image::ImageResource>,
    pub frame_surfaces: Option<&'a HashMap<NodeId, RgbaImage>>,
    pub svg_cache: &'a mut HashMap<SvgCacheKey, RgbaImage>,
    pub viewport_rect: Rect,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    /// Monotonic page/JS timeline in milliseconds used by native animations
    /// such as indeterminate `<progress>`.
    pub animation_time_ms: f64,
    pub focused_node: Option<NodeId>,
    pub caret_visible: bool,
    /// Page-space caret rectangle for a focused contenteditable editing host.
    pub caret_rect: Option<Rect>,
    pub search_matches: &'a [SearchMatch],
    pub active_match_idx: Option<usize>,
    pub selection_rects: &'a [Rect],
    pub inspected_node: Option<NodeId>,
    pub elem_scroll_y: Option<&'a dyn ElementScroll>,
}

/// Paints the rendered webpage into `painter` within `params.viewport_rect`.
pub fn paint_webpage(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: PaintWebpageParams<'_>,
) {
    paint_webpage_clipped(painter, fonts, params, None);
}

/// Paints the rendered webpage into `painter`, optionally clipping to `dirty_rect`
/// (in painter pixel coordinates) while preserving full-viewport layout coordinates.
pub fn paint_webpage_clipped(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: PaintWebpageParams<'_>,
    dirty_rect: Option<Rect>,
) {
    paint_with_sprites(None, painter, fonts, params, dirty_rect)
}

struct PaintNodeFilter {
    skip: std::collections::HashSet<NodeId>,
    only_subtree: Option<NodeId>,
}

std::thread_local! {
    static NODE_FILTER: std::cell::RefCell<Option<PaintNodeFilter>> =
        const { std::cell::RefCell::new(None) };
}

fn is_in_subtree(doc: &Document, mut node: NodeId, root: NodeId) -> bool {
    let mut steps = 0usize;
    loop {
        if node == root {
            return true;
        }
        let Some(parent) = doc.nodes.get(node.0).and_then(|n| n.parent) else {
            return false;
        };
        node = parent;
        steps += 1;
        if steps > 512 {
            return false;
        }
    }
}

/// Paints the webpage while excluding `skip` subtrees and optionally
/// restricting rendering to `only_subtree` (used to isolate View Transition
/// participant snapshots from ancestor snapshots).
pub fn paint_webpage_filtered(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: PaintWebpageParams<'_>,
    skip: &std::collections::HashSet<NodeId>,
    only_subtree: Option<NodeId>,
) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            NODE_FILTER.with(|cell| *cell.borrow_mut() = None);
        }
    }
    NODE_FILTER.with(|cell| {
        *cell.borrow_mut() = Some(PaintNodeFilter {
            skip: skip.clone(),
            only_subtree,
        });
    });
    let _reset = Reset;
    paint_webpage(painter, fonts, params);
}

/// Runs `f` while suppressing painting of `skip` subtrees (used during active
/// View Transitions to hide live participating elements beneath the overlay).
pub fn with_paint_skip_nodes<R>(
    skip: &std::collections::HashSet<NodeId>,
    f: impl FnOnce() -> R,
) -> R {
    if skip.is_empty() {
        return f();
    }
    struct Restore(Option<PaintNodeFilter>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            NODE_FILTER.with(|cell| *cell.borrow_mut() = prev);
        }
    }
    let prev = NODE_FILTER.with(|cell| {
        cell.borrow_mut().replace(PaintNodeFilter {
            skip: skip.clone(),
            only_subtree: None,
        })
    });
    let _restore = Restore(prev);
    f()
}

pub fn paint_with_sprites(
    sprites: Option<&ferrum_image::svg::SvgSprites>,
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: PaintWebpageParams<'_>,
    dirty_rect: Option<Rect>,
) {
    match dirty_rect {
        Some(dr) => paint_dirty_rects_with_sprites(sprites, painter, fonts, params, &[dr]),
        None => {
            let vp = params.viewport_rect;
            paint_dirty_rects_with_sprites(sprites, painter, fonts, params, &[vp]);
        }
    }
}

/// Paints multiple disjoint/merged `dirty_rects` in a single `layout.placements(...)` pass,
/// eliminating redundant per-rect layout placement tree walks during partial/scroll repaints.
pub fn paint_dirty_rects_with_sprites(
    sprites: Option<&ferrum_image::svg::SvgSprites>,
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: PaintWebpageParams<'_>,
    dirty_rects: &[Rect],
) {
    paint_plane(sprites, painter, fonts, params, dirty_rects, None);
}

/// Split a layout validated by `independent_root_plane` into its scrolling
/// backing and fixed foreground. A foreground pass preserves the backing.
pub fn paint_plane(
    sprites: Option<&ferrum_image::svg::SvgSprites>,
    painter: &mut Painter,
    fonts: &mut FontSystem,
    mut params: PaintWebpageParams<'_>,
    dirty_rects: &[Rect],
    fixed: Option<bool>,
) {
    if dirty_rects.is_empty() {
        return;
    }
    let vp = params.viewport_rect;
    if vp.width <= 0.0 || vp.height <= 0.0 {
        return;
    }
    let mut clips = Vec::with_capacity(dirty_rects.len());
    for dr in dirty_rects {
        let x0 = vp.x.max(dr.x);
        let y0 = vp.y.max(dr.y);
        let x1 = (vp.x + vp.width).min(dr.x + dr.width);
        let y1 = (vp.y + vp.height).min(dr.y + dr.height);
        if x1 > x0 && y1 > y0 {
            clips.push(Rect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            });
        }
    }
    if clips.is_empty() {
        return;
    }

    // 1. Resolve root `<html>` / `<body>` canvas background once across all dirty rects
    //    (CSS Backgrounds & Borders 3 §2.11.2: when `<html>` has no background,
    //    propagate `<body>`'s background to the root canvas so it sits behind
    //    negative `z-index` stacking contexts in the root!).
    let html_id = params.doc.document_element();
    let body_id = params.doc.body();
    let html_st = html_id.and_then(|id| params.styles.get(&id));
    let body_st = body_id.and_then(|id| params.styles.get(&id));
    let default_canvas = if html_st.is_some_and(|st| st.dark_color_scheme) {
        [30, 30, 30, 255]
    } else {
        [255, 255, 255, 255]
    };
    let has_bg = |st: &ComputedStyle| -> bool {
        st.background_color.a > 0
            || st.background_image_url.is_some()
            || st.background_gradient.is_some()
            || st.background_layers
                .iter()
                .any(|l| !matches!(l.image, ferrum_css::BackgroundLayerImage::None))
    };
    let (canvas_source_st, body_propagated_to_canvas) = if let Some(hst) = html_st
        && has_bg(hst)
    {
        (Some(hst), false)
    } else if let Some(bst) = body_st
        && has_bg(bst)
    {
        (Some(bst), true)
    } else {
        (None, false)
    };
    let mut canvas_bg = default_canvas;
    if let Some(st) = canvas_source_st
        && st.background_color.a > 0
    {
        let fg = st.background_color.to_rgba_array();
        if fg[3] == 255 {
            canvas_bg = fg;
        } else {
            let a = fg[3] as u32;
            let inv = 255 - a;
            canvas_bg = [
                ((fg[0] as u32 * a + default_canvas[0] as u32 * inv + 127) / 255) as u8,
                ((fg[1] as u32 * a + default_canvas[1] as u32 * inv + 127) / 255) as u8,
                ((fg[2] as u32 * a + default_canvas[2] as u32 * inv + 127) / 255) as u8,
                255,
            ];
        }
    }
    let is_fullscreen_non_root = params
        .doc
        .fullscreen
        .last()
        .is_some_and(|&top| html_id != Some(top));
    if is_fullscreen_non_root {
        canvas_bg = [0, 0, 0, 255];
    }

    // 2. Compute `layout.placements(...)` ONCE for the entire frame across all dirty rects!
    let layout_ref = params.layout;
    let scale = params.zoom.max(0.1);
    let height = if fixed == Some(false) && painter.is_recording() {
        vp.height / scale
    } else {
        layout_ref.viewport_height
    };
    let placed = layout_ref.placements_for_band(
        params.scroll_x / scale,
        params.scroll_y / scale,
        params.elem_scroll_y,
        height,
    );
    let skip_body_bg = body_propagated_to_canvas && !is_fullscreen_non_root;
    let skip_html_bg =
        !body_propagated_to_canvas && !is_fullscreen_non_root && canvas_source_st.is_some();
    let elem_scroll_empty = params
        .elem_scroll_y
        .is_none_or(|m| m.vertical().is_empty() && m.horizontal().is_none());

    let canvas_bg_origin = if !is_fullscreen_non_root
        && let Some(cst) = canvas_source_st
        && (cst.background_image_url.is_some()
            || cst.background_gradient.is_some()
            || cst
                .background_layers
                .iter()
                .any(|l| !matches!(l.image, ferrum_css::BackgroundLayerImage::None)))
    {
        let (origin_bounds, origin_edges) = if let Some(&root_idx) =
            html_id.and_then(|id| layout_ref.dom_to_index.get(&id))
        {
            let root_place = placed.get(root_idx);
            let root_ln = root_place.node;
            let bb = root_ln.dims.border_box();
            let sx = vp.x + (bb.x - root_place.x_scroll) * scale;
            let sy = if root_place.fixed {
                vp.y + (bb.y - root_place.extra_y) * scale
            } else {
                vp.y + (bb.y - root_place.extra_y) * scale - params.scroll_y
            };
            (
                Rect {
                    x: sx,
                    y: sy,
                    width: bb.width * scale,
                    height: bb.height * scale,
                },
                [root_ln.dims.border, root_ln.dims.padding],
            )
        } else {
            let cw = (layout_ref.viewport_width * scale).max(vp.width);
            let ch = (layout_ref.content_height * scale).max(vp.height);
            (
                Rect {
                    x: vp.x - params.scroll_x,
                    y: vp.y - params.scroll_y,
                    width: cw,
                    height: ch,
                },
                Default::default(),
            )
        };
        Some((cst, origin_bounds, origin_edges))
    } else {
        None
    };

    // The caret color depends only on the host content around the caret, not
    // on the dirty clip: resolve it once per frame before the clip loop.
    let caret_color = if params.caret_visible {
        params.caret_rect.map(|caret| {
            crate::content_editable::content_editable_caret_color(
                params.layout,
                params.doc,
                params.styles,
                params.focused_node,
                caret,
            )
        })
    } else {
        None
    };

    let isolating_subtree = NODE_FILTER
        .with(|cell| cell.borrow().as_ref().is_some_and(|f| f.only_subtree.is_some()));
    for clip_vp in clips {
        painter.push_clip(clip_vp.x, clip_vp.y, clip_vp.width, clip_vp.height);
        if fixed != Some(true) && !isolating_subtree {
            painter.fill_rect(clip_vp.x, clip_vp.y, clip_vp.width, clip_vp.height, canvas_bg);
        }
        if fixed != Some(true)
            && !isolating_subtree
            && let Some((cst, origin_bounds, origin_edges)) = canvas_bg_origin
        {
            background::paint_canvas(
                painter,
                &params,
                origin_bounds,
                origin_edges,
                clip_vp,
                1.0,
                cst,
            );
        }

        let mut svg = InlineSvg::new(params.doc, params.styles).with_sprites(sprites);
        paint_placed_clip(
            painter,
            fonts,
            &mut params,
            &mut svg,
            layout_ref,
            &placed,
            vp,
            scale,
            html_id,
            body_id,
            skip_body_bg,
            skip_html_bg,
            elem_scroll_empty,
            fixed,
            caret_color,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_placed_clip(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: &mut PaintWebpageParams<'_>,
    svg: &mut InlineSvg<'_>,
    layout_ref: &LayoutTree,
    placed: &PlacedView<'_>,
    vp: Rect,
    scale: f32,
    html_id: Option<NodeId>,
    body_id: Option<NodeId>,
    skip_body_bg: bool,
    skip_html_bg: bool,
    elem_scroll_empty: bool,
    fixed: Option<bool>,
    caret_color: Option<[u8; 4]>,
) {
    let base_clip = painter.current_clip();
    let mut layers = crate::effects::Layers::default();
    let mut skip_until = 0;
    let mut only_until = 0;
    let candidates = layout_ref.paint_candidates(
        &placed,
        params.scroll_x / scale,
        params.scroll_y / scale,
        scale,
        Rect {
            x: base_clip.x0 as f32,
            y: base_clip.y0 as f32,
            width: (base_clip.x1 - base_clip.x0).max(0) as f32,
            height: (base_clip.y1 - base_clip.y0).max(0) as f32,
        },
        vp,
    );
    let n_steps = layout_ref.plan.len();
    let mut cand_pos = 0usize;
    let mut full_pos = 0usize;
    loop {
        let index = match &candidates {
            Some(list) => {
                if cand_pos >= list.len() {
                    break;
                }
                let i = list[cand_pos] as usize;
                cand_pos += 1;
                i
            }
            None => {
                if full_pos >= n_steps {
                    break;
                }
                let i = full_pos;
                full_pos += 1;
                i
            }
        };
        let step = &layout_ref.plan[index];
        if index < skip_until {
            continue;
        }
        let filter_action = NODE_FILTER.with(|cell| {
            let borrow = cell.borrow();
            let Some(filter) = borrow.as_ref() else {
                return 0u8;
            };
            let dom_opt = placed.node(step.index).dom_node;
            if let Some(dom) = dom_opt {
                if filter
                    .skip
                    .iter()
                    .any(|&skip_id| is_in_subtree(params.doc, dom, skip_id))
                {
                    return 2u8;
                }
                if let Some(root) = filter.only_subtree {
                    if dom == root {
                        only_until = only_until.max(step.group_end as usize);
                    } else if !is_in_subtree(params.doc, dom, root) {
                        return 1u8;
                    }
                }
            } else if filter.only_subtree.is_some() && index >= only_until {
                return 1u8;
            }
            0u8
        });
        if filter_action == 2 {
            skip_until = step.group_end as usize;
            continue;
        }
        if filter_action == 1 {
            continue;
        }
        if !layers.is_empty() {
            layers.finish(painter, index, scale);
        }
        let layers_empty = layers.is_empty();
        // Skip entire off-screen stacking groups in O(1) when not inside an offscreen layer.
        if layers_empty && elem_scroll_empty && step.cull_y_min <= step.cull_y_max {
            let top = vp.y + step.cull_y_min * scale - params.scroll_y - 48.0;
            let bot = vp.y + step.cull_y_max * scale - params.scroll_y + 48.0;
            if bot < base_clip.y0 as f32 || top > base_clip.y1 as f32 {
                skip_until = step.group_end as usize;
                continue;
            }
        }
        let item = placed.item(step.index);
        if fixed.is_some_and(|want| want != item.fixed) {
            continue;
        }
        let sn = &layout_ref.static_nodes[step.index];
        let fast_no_layer = layers_empty
            && item.local == Affine::IDENTITY
            && (step.group_end as usize <= index
                || (item.opacity >= 1.0 && !sn.has_filter
                    && placed.node(step.index).style.mask_gradients.is_none()));
        let mut backdrop_applied = false;
        let (place, cur_vp, image_transform) = if fast_no_layer {
            if item.opacity <= 0.002 || item.clip.width <= 0. || item.clip.height <= 0. {
                continue;
            }
            let clip = item.clip;
            let eff_x0 = ((vp.x + clip.x * scale).floor() as i32).max(base_clip.x0);
            let eff_y0 = ((vp.y + clip.y * scale).floor() as i32).max(base_clip.y0);
            let eff_x1 = ((vp.x + (clip.x + clip.width) * scale).ceil() as i32).min(base_clip.x1);
            let eff_y1 = ((vp.y + (clip.y + clip.height) * scale).ceil() as i32).min(base_clip.y1);
            if eff_x1 <= eff_x0 || eff_y1 <= eff_y0 {
                continue;
            }
            let ln = placed.node(step.index);
            if step.phase == Phase::Text {
                if ln.style.visibility_hidden || ln.text_runs.is_empty() {
                    continue;
                }
                if let Some(tb) = ln.text_bounds {
                    let child_extra_sy = item.extra_y + item.local_y;
                    let tx = vp.x + (tb.x - item.x_scroll - item.local_x) * scale;
                    let ty = if item.fixed {
                        vp.y + (tb.y - child_extra_sy) * scale
                    } else {
                        vp.y + (tb.y - child_extra_sy) * scale - params.scroll_y
                    };
                    let tw = tb.width * scale;
                    let th = tb.height * scale;
                    let pad = 48.0 * scale.max(1.0);
                    if ty + th + pad < eff_y0 as f32
                        || ty - pad > eff_y1 as f32
                        || tx + tw + pad < eff_x0 as f32
                        || tx - pad > eff_x1 as f32
                    {
                        continue;
                    }
                }
            } else {
                let bb = sn.border_box;
                let sx = vp.x + (bb.x - item.x_scroll) * scale;
                let sy = if item.fixed {
                    vp.y + (bb.y - item.extra_y) * scale
                } else {
                    vp.y + (bb.y - item.extra_y) * scale - params.scroll_y
                };
                let sw = bb.width * scale;
                let sh = bb.height * scale;
                let (mut ml, mut mr, mut mt, mut mb) = (4.0f32, 4.0f32, 4.0f32, 4.0f32);
                if let Some(lmr) = ln.list_marker_rect() {
                    ml = ml.max((bb.x - lmr.x).max(128.0) * scale);
                    mr = mr.max((lmr.right() - bb.right()).max(0.0) * scale);
                    mt = mt.max((bb.y - lmr.y).max(32.0) * scale);
                    mb = mb.max((lmr.bottom() - bb.bottom()).max(32.0) * scale);
                }
                if ln.style.outline_visible && ln.style.outline_width > 0.0 {
                    let oe = (ln.style.outline_width + ln.style.outline_offset.max(0.0)) * scale + 2.0;
                    ml = ml.max(oe);
                    mr = mr.max(oe);
                    mt = mt.max(oe);
                    mb = mb.max(oe);
                }
                for sh_spec in &ln.style.box_shadows {
                    if !sh_spec.inset {
                        let p = (sh_spec.blur.max(0.5) * 1.6 + sh_spec.spread.max(0.0)) * scale + 2.0;
                        ml = ml.max(p - sh_spec.offset_x * scale);
                        mr = mr.max(p + sh_spec.offset_x * scale);
                        mt = mt.max(p - sh_spec.offset_y * scale);
                        mb = mb.max(p + sh_spec.offset_y * scale);
                    }
                }
                if sy + sh + mb < eff_y0 as f32
                    || sy - mt > eff_y1 as f32
                    || sx + sw + mr < eff_x0 as f32
                    || sx - ml > eff_x1 as f32
                {
                    continue;
                }
            }
            (placed.get(step.index), vp, Affine::IDENTITY)
        } else {
            let mut place = placed.get(step.index);
            let outer = layers.viewport(vp);
            let direct = step.phase == Phase::Box && direct_image(&place, &params);
            let Some(opacity) = layers.begin(painter, &placed, &layout_ref.plan, index, outer, scale, direct) else {
                skip_until = step.group_end as usize;
                continue;
            };
            backdrop_applied = layers.backdrop_applied_for(step.index);
            place.opacity = opacity;
            let cur_vp = layers.viewport(vp);
            let image_transform = if direct {
                place.local.in_space(cur_vp.x, cur_vp.y, scale)
            } else {
                if place.local != Affine::IDENTITY {
                    place.clip = place.source_clip();
                    place.curved_parent = None;
                    place.shape_parent = None;
                }
                Affine::IDENTITY
            };
            let clip = place.clip;
            if place.opacity <= 0.002 || clip.width <= 0. || clip.height <= 0. {
                continue;
            }
            let cur_clip = painter.current_clip();
            let eff_x0 = ((cur_vp.x + clip.x * scale).floor() as i32).max(cur_clip.x0);
            let eff_y0 = ((cur_vp.y + clip.y * scale).floor() as i32).max(cur_clip.y0);
            let eff_x1 = ((cur_vp.x + (clip.x + clip.width) * scale).ceil() as i32).min(cur_clip.x1);
            let eff_y1 = ((cur_vp.y + (clip.y + clip.height) * scale).ceil() as i32).min(cur_clip.y1);
            if eff_x1 <= eff_x0 || eff_y1 <= eff_y0 {
                continue;
            }
            if image_transform == Affine::IDENTITY {
                let ln = place.node;
                if step.phase == Phase::Text {
                    if ln.style.visibility_hidden || ln.text_runs.is_empty() {
                        continue;
                    }
                    if let Some(tb) = ln.text_bounds {
                        let child_extra_sy = place.extra_y + place.local_y;
                        let tx = cur_vp.x + (tb.x - place.x_scroll - place.local_x) * scale;
                        let ty = if place.fixed {
                            cur_vp.y + (tb.y - child_extra_sy) * scale
                        } else {
                            cur_vp.y + (tb.y - child_extra_sy) * scale - params.scroll_y
                        };
                        let tw = tb.width * scale;
                        let th = tb.height * scale;
                        let pad = 48.0 * scale.max(1.0);
                        if ty + th + pad < eff_y0 as f32
                            || ty - pad > eff_y1 as f32
                            || tx + tw + pad < eff_x0 as f32
                            || tx - pad > eff_x1 as f32
                        {
                            continue;
                        }
                    }
                } else {
                    let bb = ln.dims.border_box();
                    let sx = cur_vp.x + (bb.x - place.x_scroll) * scale;
                    let sy = if place.fixed {
                        cur_vp.y + (bb.y - place.extra_y) * scale
                    } else {
                        cur_vp.y + (bb.y - place.extra_y) * scale - params.scroll_y
                    };
                    let sw = bb.width * scale;
                    let sh = bb.height * scale;
                    let (mut ml, mut mr, mut mt, mut mb) = (4.0f32, 4.0f32, 4.0f32, 4.0f32);
                    if let Some(lmr) = ln.list_marker_rect() {
                        ml = ml.max((bb.x - lmr.x).max(128.0) * scale);
                        mr = mr.max((lmr.right() - bb.right()).max(0.0) * scale);
                        mt = mt.max((bb.y - lmr.y).max(32.0) * scale);
                        mb = mb.max((lmr.bottom() - bb.bottom()).max(32.0) * scale);
                    }
                    if ln.style.outline_visible && ln.style.outline_width > 0.0 {
                        let oe = (ln.style.outline_width + ln.style.outline_offset.max(0.0)) * scale + 2.0;
                        ml = ml.max(oe);
                        mr = mr.max(oe);
                        mt = mt.max(oe);
                        mb = mb.max(oe);
                    }
                    for sh_spec in &ln.style.box_shadows {
                        if !sh_spec.inset {
                            let p = (sh_spec.blur.max(0.5) * 1.6 + sh_spec.spread.max(0.0)) * scale + 2.0;
                            ml = ml.max(p - sh_spec.offset_x * scale);
                            mr = mr.max(p + sh_spec.offset_x * scale);
                            mt = mt.max(p - sh_spec.offset_y * scale);
                            mb = mb.max(p + sh_spec.offset_y * scale);
                        }
                    }
                    if sy + sh + mb < eff_y0 as f32
                        || sy - mt > eff_y1 as f32
                        || sx + sw + mr < eff_x0 as f32
                        || sx - ml > eff_x1 as f32
                    {
                        continue;
                    }
                }
            }
            (place, cur_vp, image_transform)
        };
        params.viewport_rect = cur_vp;
        let clip = place.clip;
        painter.push_clip(
            cur_vp.x + clip.x * scale,
            cur_vp.y + clip.y * scale,
            clip.width * scale,
            clip.height * scale,
        );
        let mut ancestor = place.curved_parent;
        let mut count = 0;
        while let Some(idx) = ancestor {
            let parent = placed.get(idx);
            let (r, radii) = parent.overflow_curve();
            painter.push_rounded_clip(
                cur_vp.x + r.x * scale,
                cur_vp.y + r.y * scale,
                r.width * scale,
                r.height * scale,
                radii.map(|v| v * scale),
            );
            count += 1;
            ancestor = parent.curved_parent;
        }
        let mut shape_anc = place.shape_parent;
        while let Some(idx) = shape_anc {
            let parent = placed.get(idx);
            if !layers.is_deferred_shape(idx)
                && let Some((r, shape)) = parent.clip_path_shape()
            {
                painter.push_clip_shape(
                    cur_vp.x + r.x * scale,
                    cur_vp.y + r.y * scale,
                    r.width * scale,
                    r.height * scale,
                    shape.mapped(cur_vp.x, cur_vp.y, scale),
                );
                count += 1;
            }
            shape_anc = parent.shape_parent;
        }
        if sn.has_shape_clip
            && !layers.is_deferred_shape(step.index)
            && let Some((r, shape)) = place.clip_path_shape()
        {
            painter.push_clip_shape(
                cur_vp.x + r.x * scale,
                cur_vp.y + r.y * scale,
                r.width * scale,
                r.height * scale,
                shape.mapped(cur_vp.x, cur_vp.y, scale),
            );
            count += 1;
        }
        paint_node_pass(
            painter,
            fonts,
            params,
            svg,
            &place,
            step.phase,
            image_transform,
            (skip_body_bg && body_id == place.node.dom_node)
                || (skip_html_bg && html_id == place.node.dom_node),
            sn,
            backdrop_applied,
        );
        for _ in 0..count {
            painter.pop_clip();
        }
        painter.pop_clip();
    }
    if !layers.is_empty() {
        layers.finish(painter, layout_ref.plan.len(), scale);
    }
    params.viewport_rect = vp;

    // 4. Paint `Ctrl+F` search match highlights
    let z = params.zoom;
    for (idx, m) in params.search_matches.iter().enumerate() {
        let mut dx = vp.x - if m.is_fixed { 0. } else { params.scroll_x };
        let mut dy = vp.y - if m.is_fixed { 0. } else { params.scroll_y };
        let mut clips = 0;
        for id in &m.containers {
            if let Some(r) = params.layout.node_bounds.get(id) {
                painter.push_clip(dx + r.x * z, dy + r.y * z, r.width * z, r.height * z);
                clips += 1;
            }
            if let Some(offsets) = params.elem_scroll_y {
                dx -= offsets.horizontal().and_then(|m| m.get(id)).copied().unwrap_or(0.) * z;
                dy -= offsets.vertical().get(id).copied().unwrap_or(0.) * z;
            }
        }
        let col = if Some(idx) == params.active_match_idx {
            [249, 115, 22, 160]
        } else {
            [250, 204, 21, 130]
        };
        for r in std::iter::once(&m.rect).chain(&m.continuation) {
            if dy + r.bottom() * z < vp.y || dy + r.y * z > vp.bottom() { continue; }
            painter.fill_rounded_rect(dx + r.x * z, dy + r.y * z,
                r.width * z, r.height * z, [3.0; 4], col);
        }
        for _ in 0..clips { painter.pop_clip(); }
    }

    // 5. Paint Webpage Drag Text-Selection Highlights
    for sr in params.selection_rects {
        let sx = vp.x + sr.x * z - params.scroll_x;
        let sy = vp.y + sr.y * z - params.scroll_y;
        painter.fill_rounded_rect(
            sx,
            sy,
            sr.width * z,
            sr.height * z,
            [2.0; 4],
            [59, 130, 246, 95],
        );
    }

    // 5b. Paint the focused contenteditable caret
    if params.caret_visible
        && let Some(caret) = params.caret_rect
        && let Some(color) = caret_color
    {
        let sx = vp.x + caret.x * z - params.scroll_x;
        let sy = vp.y + caret.y * z - params.scroll_y;
        painter.fill_rect(
            sx,
            sy,
            (caret.width * z).max(1.5),
            caret.height * z,
            color,
        );
    }

    // 6. Paint DevTools Inspected Element Box Overlay
    if let Some(insp_id) = params.inspected_node
        && let Some(r) = params.layout.node_bounds.get(&insp_id)
    {
        let sx = vp.x + r.x * z - params.scroll_x;
        let sy = vp.y + r.y * z - params.scroll_y;
        let sw = r.width * z;
        let sh = r.height * z;
        painter.fill_rect(sx, sy, sw, sh, [59, 130, 246, 48]);
        painter.stroke_rounded_border(sx, sy, sw, sh, [0.0; 4], [1.5; 4], [[59, 130, 246, 220]; 4]);
    }

    painter.pop_clip();
}

/// Plain photographs can be sampled at the final device scale directly.
/// Avoid filtering the same image twice, especially for small hover zooms.
fn direct_image(place:&Placement<'_>, params:&PaintWebpageParams<'_>)->bool {
    let m=place.local;
    if m==Affine::IDENTITY || m.b!=0. || m.c!=0. || m.a<=0. || m.d<=0. || !m.finite(){return false;}
    let ln=place.node;
    let st=&ln.style;
    ln.children.is_empty() && ln.text_runs.is_empty() && st.filters.is_none()
        && st.background_color.a==0 && st.background_gradient.is_none() && st.background_image_url.is_none()
        && !st.has_mask_image && !st.has_clip_path && st.box_shadows.is_empty() && !st.has_border_radius()
        && ln.dims.border.horizontal()==0. && ln.dims.border.vertical()==0.
        && ln.dom_node.is_some_and(|id| {
            params.doc.as_element(id).is_some_and(|el|el.tag_name=="img")
                && crate::responsive::current_image(params.doc,id).is_some_and(|(src,_)|params.images.contains_key(src))
        })
}

#[allow(clippy::too_many_arguments)]
fn paint_node_pass(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: &mut PaintWebpageParams<'_>,
    svg: &mut InlineSvg<'_>,
    place: &Placement<'_>,
    phase: Phase,
    image_transform: Affine,
    skip_propagated_body_bg: bool,
    geometry: &crate::stacking::StaticNode,
    backdrop_applied: bool,
) {
    let ln = place.node;
    let opacity = place.opacity;
    let in_fixed_subtree = place.fixed;
    let base_extra_sy = place.extra_y;
    let z = params.zoom;
    let vp = params.viewport_rect;
    let bb = ln.dims.border_box();

    let sx = vp.x + (bb.x - place.x_scroll) * z;
    let sy = if in_fixed_subtree {
        vp.y + (bb.y - base_extra_sy) * z
    } else {
        vp.y + (bb.y - base_extra_sy) * z - params.scroll_y
    };
    let sw = bb.width * z;
    let sh = bb.height * z;

    let visible = painter.current_clip();
    if phase != Phase::Text && image_transform==Affine::IDENTITY
        && (sy + sh < visible.y0 as f32 - 64.0 || sy > visible.y1 as f32 + 64.0) {
        return;
    }
    let raw_radii = ln.style.resolved_border_radius(bb.width, bb.height);
    let radii = [
        raw_radii[0] * z,
        raw_radii[1] * z,
        raw_radii[2] * z,
        raw_radii[3] * z,
    ];

    if phase == Phase::Box && !ln.style.visibility_hidden {
        // 0. `backdrop-filter` samples the already-painted backdrop before
        //    the element's own shadows/background/border/content paint on top.
        if !backdrop_applied
            && let Some(filters) = &ln.style.backdrop_filters
        {
            crate::effects::backdrop::apply(
                painter, sx, sy, sw, sh, radii, filters, z,
            );
        }
        // 1. Box shadows
        for sh_spec in &ln.style.box_shadows {
            if !sh_spec.inset {
                painter.draw_box_shadow(
                    sx,
                    sy,
                    sw,
                    sh,
                    radii,
                    sh_spec.offset_x * z,
                    sh_spec.offset_y * z,
                    sh_spec.blur * z,
                    sh_spec.spread * z,
                    (if sh_spec.current_color { ln.style.color } else { sh_spec.color })
                        .with_opacity(opacity).to_rgba_array(),
                );
            }
        }

        // 2. Background color / gradient / image (skip duplicate root `<html>` / propagated `<body>` bg & `background-clip: text`)
        let is_doc_root = params.doc.document_element() == ln.dom_node;
        if !skip_propagated_body_bg {
            background::paint(
                painter,
                params,
                Rect { x: sx, y: sy, width: sw, height: sh },
                radii,
                [ln.dims.border, ln.dims.padding],
                opacity,
                &ln.style,
                !is_doc_root && ln.style.mask_image_url.is_none(),
            );
        }
        if let Some(mask_url) = &ln.style.mask_image_url {
            if let Some(mask_img) = params.images.get(mask_url) {
                let tint = if ln.style.background_color.a > 0 {
                    ln.style.background_color
                } else {
                    ln.style.color
                }
                .with_opacity(opacity)
                .to_rgba_array();
                let mw = sw.max((mask_img.width as f32) * z);
                let mh = sh.max((mask_img.height as f32) * z);
                // Preserve icon aspect ratio centered inside box
                let aspect = (mask_img.width as f32) / (mask_img.height.max(1) as f32);
                let (dw, dh) = if sw > 0.5 && sh > 0.5 {
                    let s = (sw / (mask_img.width as f32)).min(sh / (mask_img.height as f32));
                    ((mask_img.width as f32) * s, (mask_img.height as f32) * s)
                } else {
                    let side = mw.min(mh).min(24.0 * z);
                    (side, side / aspect.max(0.1))
                };
                let mx = sx + (sw - dw) * 0.5;
                let my = sy + (sh - dh) * 0.5;
                painter.draw_masked_image(mx, my, dw, dh, mask_img, tint);
            }
        }
        if let Some(content_url) = &ln.style.content_url
            && let Some(img) = params.images.get(content_url)
        {
            let cb = ln.dims.content;
            let cx = vp.x + (cb.x - place.x_scroll) * z;
            let cy = if in_fixed_subtree {
                vp.y + (cb.y - base_extra_sy) * z
            } else {
                vp.y + (cb.y - base_extra_sy) * z - params.scroll_y
            };
            let cw = if cb.width > 0.5 {
                cb.width * z
            } else {
                (img.width as f32) * z
            };
            let ch = if cb.height > 0.5 {
                cb.height * z
            } else {
                (img.height as f32) * z
            };
            if cw > 0.5 && ch > 0.5 {
                painter.draw_image_resource(cx, cy, cw, ch, radii, img, opacity);
            }
        }

        // 3. Replaced elements (`<canvas>`, `<img>`, `<svg>`, `<input>`, `<textarea>`, `<select>`)
        //    Block-level in-flow replaced elements defer replaced foreground painting
        //    to `Phase::Replaced` (`Layer::Inline`, CSS 2.2 Appendix E §E.2 Step 7).
        if !geometry.has_deferred_replaced
            && let Some(dom_id) = ln.dom_node
        {
            paint_replaced_element(
                painter,
                fonts,
                params,
                svg,
                dom_id,
                ln,
                in_fixed_subtree,
                place.x_scroll,
                base_extra_sy,
                radii,
                opacity,
                image_transform,
            );
        }

        // 4. Borders
        if ln.style.border_top_width > 0.05
            || ln.style.border_right_width > 0.05
            || ln.style.border_bottom_width > 0.05
            || ln.style.border_left_width > 0.05
        {
            let bwidths = [
                ln.style.border_top_width * z,
                ln.style.border_right_width * z,
                ln.style.border_bottom_width * z,
                ln.style.border_left_width * z,
            ];
            let bcolors = [
                ln.style.border_top_color.with_opacity(opacity).to_rgba_array(),
                ln.style.border_right_color.with_opacity(opacity).to_rgba_array(),
                ln.style.border_bottom_color.with_opacity(opacity).to_rgba_array(),
                ln.style.border_left_color.with_opacity(opacity).to_rgba_array(),
            ];
            painter.stroke_rounded_border(sx, sy, sw, sh, radii, bwidths, bcolors);
        }

        if ln.dom_node.is_some()
            && ln.dom_node == params.focused_node
            && !ln.style.outline_none
            && !(ln.style.outline_visible && ln.style.outline_width > 0.)
            && ln.style.outline_width > 0.
        {
            painter.stroke_rounded_border(
                sx - 1.0,
                sy - 1.0,
                sw + 2.0,
                sh + 2.0,
                radii,
                [2.0; 4],
                [[59, 130, 246, 200]; 4],
            );
        }

        // 5. List marker (`•` / `1.`)
        if let Some((mx, my, ref marker)) = ln.list_marker {
            let msx = vp.x + (mx - place.x_scroll) * z;
            let msy = if in_fixed_subtree {
                vp.y + (my - base_extra_sy) * z
            } else {
                vp.y + (my - base_extra_sy) * z - params.scroll_y
            };
            painter.draw_text(
                fonts,
                msx,
                msy,
                marker,
                &ln.style.font_family,
                ln.style.font_size * z,
                ln.style.font_weight,
                false,
                0.0,
                ln.style.color.with_opacity(opacity).to_rgba_array(),
            );
        }
    }

    if phase == Phase::Replaced && !ln.style.visibility_hidden {
        if let Some(dom_id) = ln.dom_node {
            paint_replaced_element(
                painter,
                fonts,
                params,
                svg,
                dom_id,
                ln,
                in_fixed_subtree,
                place.x_scroll,
                base_extra_sy,
                radii,
                opacity,
                image_transform,
            );
        }
        return;
    }

    let local_sy = place.local_y;
    let child_extra_sy = base_extra_sy + local_sy;

    let clip_inner = ln.style.overflow_hidden && matches!(phase, Phase::Text | Phase::Scrollbar);
    if clip_inner {
        let (mut r, clip_radii) = place.overflow_curve();
        if phase == Phase::Scrollbar {
            let sb = ln.dims.scrollbar;
            r.x -= sb.left;
            r.y -= sb.top;
            r.width += sb.left + sb.right;
            r.height += sb.top + sb.bottom;
        }
        painter.push_rounded_clip(vp.x + r.x * z, vp.y + r.y * z, r.width * z,
            r.height * z, clip_radii.map(|v| v * z));
    }

    // 6. Paint inline text runs
    if phase == Phase::Text && !ln.style.visibility_hidden {
        for run in &ln.text_runs {
            let rx = vp.x + (run.rect.x - place.x_scroll - place.local_x) * z;
            let ry = if in_fixed_subtree {
                vp.y + (run.rect.y - child_extra_sy) * z
            } else {
                vp.y + (run.rect.y - child_extra_sy) * z - params.scroll_y
            };
            let rw = run.rect.width * z;
            let rh = run.rect.height * z;

            if ry + rh < visible.y0 as f32 - 32.0
                || ry > visible.y1 as f32 + 32.0
                || rx + rw < visible.x0 as f32 - 32.0
                || rx > visible.x1 as f32 + 32.0
            {
                continue;
            }

            if let Some(mut ibg) = run.inline_bg {
                ibg[3] = ((ibg[3] as f32) * opacity).round() as u8;
                painter.fill_rounded_rect(rx - 1.0, ry, rw + 2.0, rh, [2.0; 4], ibg);
            }

            let base_y = if in_fixed_subtree {
                vp.y + (run.baseline_y - child_extra_sy) * z
            } else {
                vp.y + (run.baseline_y - child_extra_sy) * z - params.scroll_y
            };
            let col = if run.style.color.a == 0
                && (run.style.background_clip_text || ln.style.background_clip_text)
            {
                // For `background-clip: text; color: transparent`, pick a visible stop from the gradient
                let grad_opt = run
                    .style
                    .background_gradient
                    .as_ref()
                    .or(ln.style.background_gradient.as_ref());
                grad_opt
                    .and_then(|layers| layers.first())
                    .and_then(|g| g.colors().find(|c| c.a > 0 && (c.r > 20 || c.g > 20 || c.b > 20))
                        .or_else(|| g.colors().next()))
                    .map(|c| c.with_opacity(opacity).to_rgba_array())
                    .unwrap_or([92, 62, 232, (255.0 * opacity).round() as u8])
            } else {
                run.style.color.with_opacity(opacity).to_rgba_array()
            };
            if run.vertical {
                if let Some((sdx, sdy, scol)) = run.style.text_shadow {
                    let sc = scol.with_opacity(opacity).to_rgba_array();
                    painter.draw_vertical_styled_text(
                        fonts,
                        rx + sdx * z,
                        ry + sdy * z,
                        rw,
                        &run.text,
                        &run.style,
                        z,
                        sc,
                        run.vertical_rotated,
                        run.vertical_ccw,
                    );
                }
                let drawn_h = painter.draw_vertical_styled_text(
                    fonts,
                    rx,
                    ry,
                    rw,
                    &run.text,
                    &run.style,
                    z,
                    col,
                    run.vertical_rotated,
                    run.vertical_ccw,
                );
                let line_thick = (run.style.font_size * z * 0.07).max(1.0);
                if run.style.underline {
                    painter.fill_rect(
                        rx + rw - 2.0 * z,
                        ry,
                        line_thick,
                        drawn_h.max(rh),
                        col,
                    );
                }
                if run.style.line_through {
                    painter.fill_rect(
                        rx + rw * 0.5,
                        ry,
                        line_thick,
                        drawn_h.max(rh),
                        col,
                    );
                }
            } else {
                if let Some((sdx, sdy, scol)) = run.style.text_shadow {
                    let sc = scol.with_opacity(opacity).to_rgba_array();
                    painter.draw_styled_text(
                        fonts,
                        rx + sdx * z,
                        base_y + sdy * z,
                        &run.text,
                        &run.style, z,
                        sc,
                    );
                }
                let drawn_w = painter.draw_styled_text(
                    fonts,
                    rx,
                    base_y,
                    &run.text,
                    &run.style, z,
                    col,
                );

                let line_thick = (run.style.font_size * z * 0.07).max(1.0);
                if run.style.underline {
                    painter.fill_rect(
                        rx,
                        base_y + (run.style.font_size * z * 0.12).max(1.5),
                        drawn_w.max(rw),
                        line_thick,
                        col,
                    );
                }
                if run.style.line_through {
                    painter.fill_rect(
                        rx,
                        base_y - run.style.font_size * z * 0.3,
                        drawn_w.max(rw),
                        line_thick,
                        col,
                    );
                }
            }
        }
    }

    // CSS 2.2 Appendix E §E.2 Step 10: outlines paint after floats and inline content.
    if phase == Phase::Outline
        && !ln.style.visibility_hidden
        && ln.style.outline_visible
        && ln.style.outline_width > 0.
        && (sw > 0. || sh > 0.)
    {
        let width = ln.style.outline_width * z;
        let expand = width + ln.style.outline_offset * z;
        let color = ln
            .style
            .outline_color
            .unwrap_or(ln.style.color)
            .with_opacity(opacity)
            .to_rgba_array();
        let corners = radii.map(|r| {
            if r > 0. && sw > 0. && sh > 0. {
                (r + expand).max(0.)
            } else {
                0.
            }
        });
        painter.stroke_rounded_border(
            sx - expand,
            sy - expand,
            sw + 2. * expand,
            sh + 2. * expand,
            corners,
            [width; 4],
            [color; 4],
        );
    }

    if phase == Phase::Scrollbar && sh > 16. && sw > 16. {
        paint_scrollbars(painter, ln, place, geometry, sx, sy, local_sy, z);
    }

    if clip_inner {
        painter.pop_clip();
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_scrollbars(
    painter: &mut Painter,
    ln: &LayoutNode,
    place: &Placement<'_>,
    geometry: &crate::stacking::StaticNode,
    sx: f32,
    sy: f32,
    local_sy: f32,
    z: f32,
) {
    let (limit_x, limit_y) = geometry.scroll_limits;
    let (axes_x, axes_y) = ln.style.scrollbar_axes();
    let classic_active = ln.style.classic_scrollbar_active();
    let (mut show_x, mut show_y) = ln.overlay_scrollbars(geometry.scroll_limits);
    if classic_active {
        show_x |= axes_x
            && matches!(ln.style.overflow_x, ferrum_css::style::Overflow::Scroll);
        show_y |= axes_y
            && matches!(ln.style.overflow_y, ferrum_css::style::Overflow::Scroll);
    }
    let (thumb_color, track_color) = ln.style.scrollbar_colors();
    let corner_color = ln.style.scrollbar_corner_color();
    let sb = ln.dims.scrollbar;
    let pad_box = ln.dims.padding_box();
    let pad_w = pad_box.width * z;
    let pad_h = pad_box.height * z;
    let pad_x = sx + (ln.dims.border.left + sb.left) * z;
    let pad_y = sy + (ln.dims.border.top + sb.top) * z;
    let custom = ln.style.scrollbar_color.is_some()
        || ln.style.webkit_scrollbar.thumb_color.is_some()
        || ln.style.webkit_scrollbar.track_color.is_some();
    let classic = sb.left > 0. || sb.right > 0. || sb.bottom > 0.;
    let mut overlay_x = show_x;
    let mut overlay_y = show_y;
    if classic {
        let inner_x0 = pad_x - sb.left * z;
        let inner_x1 = pad_x + pad_w + sb.right * z;
        let inner_y1 = pad_y + pad_h + sb.bottom * z;
        let end_left = ln.style.direction_rtl;
        let v_strip_w = (if end_left { sb.left } else { sb.right }) * z;
        let v_strip_x = if end_left { inner_x0 } else { inner_x1 - v_strip_w };
        let h_strip_h = sb.bottom * z;
        let h_strip_y = inner_y1 - h_strip_h;
        let (hx0, hx1) = if v_strip_w > 0. {
            if end_left {
                (inner_x0 + v_strip_w, inner_x1)
            } else {
                (inner_x0, inner_x1 - v_strip_w)
            }
        } else {
            (inner_x0, inner_x1)
        };
        let vertical = show_y && v_strip_w > 0.5 && pad_h > 24.;
        let horizontal = show_x && h_strip_h > 0.5 && pad_w > 24.;
        if vertical && track_color[3] > 0 {
            painter.fill_rect(v_strip_x, pad_y, v_strip_w, pad_h, track_color);
        }
        if horizontal && track_color[3] > 0 {
            painter.fill_rect(hx0, h_strip_y, (hx1 - hx0).max(0.), h_strip_h, track_color);
        }
        if v_strip_w > 0.5
            && h_strip_h > 0.5
            && (vertical || horizontal)
            && corner_color[3] > 0
        {
            painter.fill_rect(v_strip_x, h_strip_y, v_strip_w, h_strip_h, corner_color);
        }
        let inset = 2.0 * z;
        let radius = [3.0 * z; 4];
        let thumb = |viewport: f32, limit: f32, current: f32, track: f32, start: f32| {
            let avail = (track - 2. * inset).max(1.);
            let length = (viewport / (viewport + limit.abs()).max(0.001) * avail)
                .clamp((20.0 * z).min(avail), avail);
            let fraction = ((current - limit.min(0.)) / limit.abs().max(0.001)).clamp(0., 1.);
            (start + inset + fraction * (avail - length), length)
        };
        if vertical && thumb_color[3] > 0 {
            let viewport = pad_box.height.max(0.01);
            let (offset, length) = thumb(viewport, limit_y, local_sy, pad_h, pad_y);
            painter.fill_rounded_rect(
                v_strip_x + inset,
                offset,
                (v_strip_w - 2. * inset).max(1.),
                length,
                radius,
                thumb_color,
            );
        }
        if horizontal && thumb_color[3] > 0 {
            let viewport = pad_box.width.max(0.01);
            let (offset, length) = thumb(viewport, limit_x, place.local_x, hx1 - hx0, hx0);
            painter.fill_rounded_rect(
                offset,
                h_strip_y + inset,
                length,
                (h_strip_h - 2. * inset).max(1.),
                radius,
                thumb_color,
            );
        }
        overlay_x = show_x && h_strip_h <= 0.5;
        overlay_y = show_y && v_strip_w <= 0.5;
        if !overlay_x && !overlay_y {
            return;
        }
    }
    // Overlay mode: compact translucent thumbs inside the padding box.
    let x = pad_x;
    let y = pad_y;
    let width = pad_w;
    let height = pad_h;
    let vertical = overlay_y && height > 36. && width > 16.;
    let horizontal = overlay_x && width > 36. && height > 16.;
    let thin = ln.style.scrollbar_width == ferrum_css::style::ScrollbarWidth::Thin;
    let thickness = if thin { 3. } else { 5. };
    let inset = if horizontal && vertical { thickness + 2. } else { 0. };
    let thumb = |client: f32, limit: f32, current: f32| {
        let track = (client * z - 8. - inset).max(1.);
        let length = (client / (client + limit.abs()) * track).clamp(24f32.min(track), track);
        let fraction = ((current - limit.min(0.)) / limit.abs()).clamp(0., 1.);
        (4. + fraction * (track - length), length)
    };
    let mut color = thumb_color;
    if !custom {
        color[3] = color[3].min(150);
    }
    if vertical {
        let (offset, length) = thumb(pad_box.height, limit_y, local_sy);
        let vx = if ln.style.direction_rtl {
            x + 3.
        } else {
            x + width - thickness - 3.
        };
        painter.fill_rounded_rect(vx, y + offset, thickness, length, [thickness * 0.5; 4], color);
    }
    if horizontal {
        let (offset, length) = thumb(pad_box.width, limit_x, place.local_x);
        painter.fill_rounded_rect(
            x + offset,
            y + height - thickness - 3.,
            length,
            thickness,
            [thickness * 0.5; 4],
            color,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_replaced_element(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: &mut PaintWebpageParams<'_>,
    svg: &mut InlineSvg<'_>,
    dom_id: NodeId,
    ln: &LayoutNode,
    in_fixed: bool,
    scroll_x_css: f32,
    extra_scroll_y: f32,
    radii: [f32; 4],
    opacity: f32,
    image_transform: Affine,
) {
    let Some(el) = params.doc.as_element(dom_id) else {
        return;
    };
    let z = params.zoom;
    let vp = params.viewport_rect;
    let cb = ln.dims.content;
    let cx = vp.x + (cb.x - scroll_x_css) * z;
    let cy = if in_fixed {
        vp.y + (cb.y - extra_scroll_y) * z
    } else {
        vp.y + (cb.y - extra_scroll_y) * z - params.scroll_y
    };
    let cw = cb.width * z;
    let ch = cb.height * z;
    let content = Rect{x:cx,y:cy,width:cw,height:ch};

    match el.tag_name.as_str() {
        "iframe" => {
            if let Some(surface) = params.frame_surfaces.and_then(|frames| frames.get(&dom_id)) {
                painter.draw_image(cx, cy, cw, ch, radii, surface, opacity);
            }
        }
        "audio" | "video" => {
            crate::media::paint(painter,fonts,params,dom_id,&ln.style,
                Rect{x:cx,y:cy,width:cw,height:ch},radii,opacity);
        }
        "canvas" => {
            if let Some(surf) = params.doc.canvas_surfaces.get(&dom_id)
                && !surf.rgba.is_empty()
            {
                let dst = crate::replaced::fit(&ln.style, content, (surf.width,surf.height), z, 1.);
                painter.push_rounded_clip(cx,cy,cw,ch,radii);
                painter.draw_rgba_buffer(
                    dst.x, dst.y, dst.width, dst.height, [0.;4],
                    &surf.rgba, surf.width, surf.height, opacity,
                );
                painter.pop_clip();
            }
        }
        "object" => {
            let data = el.get_attr("data").unwrap_or("");
            if let Some(img) = params.images.get(data) {
                painter.draw_image_resource(cx, cy, cw, ch, radii, img, opacity);
            }
        }
        "img" => {
            let (src, density) = crate::responsive::current_image(params.doc,dom_id).unwrap_or(("",1.));
            let img_opt = params.images.get(src);
            if let Some(img) = img_opt {
                let dst = crate::replaced::fit(&ln.style, content, (img.width,img.height), z, density);
                let dst = mapped(dst, image_transform);
                let clip = mapped(content, image_transform);
                painter.push_rounded_clip(clip.x,clip.y,clip.width,clip.height,radii);
                painter.draw_image_resource(dst.x,dst.y,dst.width,dst.height,[0.;4],img,opacity);
                painter.pop_clip();
            } else if cw >= 16.0 && ch >= 14.0 {
                painter.fill_rounded_rect(cx, cy, cw, ch, radii, [226, 232, 240, 120]);
                if let Some(alt) = el.get_attr("alt").filter(|a| !a.is_empty()) {
                    painter.push_clip(cx + 2.0, cy + 2.0, cw - 4.0, ch - 4.0);
                    painter.draw_text(
                        fonts,
                        cx + 4.0,
                        cy + 14.0,
                        alt,
                        &ln.style.font_family,
                        12.0 * z,
                        400,
                        false,
                        0.0,
                        [100, 116, 139, 220],
                    );
                    painter.pop_clip();
                }
            }
        }
        "svg" => {
            let tw = (cw.round() as u32).clamp(1, 1024);
            let th = (ch.round() as u32).clamp(1, 1024);
            let current_color = ln.style.color.to_rgba_array();
            let norm_bits = |v: f32| if v == 0.0 { 0.0_f32.to_bits() } else { v.to_bits() };
            let key = (
                dom_id,
                tw,
                th,
                current_color,
                norm_bits(cb.width),
                norm_bits(cb.height),
            );
            if !params.svg_cache.contains_key(&key)
                && let Some(img) = svg.image_for_viewport(
                    dom_id, tw, th, current_color, (cb.width, cb.height),
                )
            {
                // Bound retained RGBA across an arbitrarily long scroll.
                if params.svg_cache.len() >= 4096
                    || params.svg_cache.len() >= 16 && params.svg_cache.values()
                        .map(|v| v.data.len()).sum::<usize>() + img.data.len() > 64 << 20
                {
                    params.svg_cache.clear();
                }
                params.svg_cache.insert(key, img);
            }
            if let Some(img) = params.svg_cache.get(&key) {
                painter.draw_image(cx, cy, cw, ch, radii, img, opacity);
            }
        }
        "input" => {
            let itype = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            match itype.as_str() {
                "checkbox" => {
                    if !ln.style.appearance_none {
                        let bb = ln.dims.border_box();
                        let bx = vp.x + (bb.x - scroll_x_css) * z;
                        let by = if in_fixed {
                            vp.y + (bb.y - extra_scroll_y) * z
                        } else {
                            vp.y + (bb.y - extra_scroll_y) * z - params.scroll_y
                        };
                        let bw = bb.width * z;
                        let bh = bb.height * z;
                        let a = (255.0 * opacity).round().clamp(0.0, 255.0) as u8;
                        let accent = ln
                            .style
                            .accent_color
                            .map(|c| c.with_opacity(opacity).to_rgba_array())
                            .unwrap_or([37, 99, 235, a]);
                        if el.checked || el.indeterminate {
                            let r = if radii.iter().any(|&v| v > 0.0) {
                                radii
                            } else {
                                [(bw.min(bh) * 0.22).clamp(2.5 * z, 6.0 * z); 4]
                            };
                            painter.fill_rounded_rect(bx, by, bw, bh, r, accent);
                            let side = bw.min(bh);
                            let icon_sz = (side - 2.0 * z).max(1.0);
                            let ix = bx + (bw - icon_sz) * 0.5;
                            let iy = by + (bh - icon_sz) * 0.5;
                            let stroke = (side / 16.0 * 2.2).clamp(1.6 * z, 6.0 * z);
                            // An indeterminate checkbox paints a horizontal dash
                            // instead of the check mark, even if `checked` is set.
                            let path = if el.indeterminate {
                                "M 5 12 L 19 12"
                            } else {
                                "M 5 12 L 10 17 L 19 7"
                            };
                            painter.stroke_svg_icon(
                                path,
                                ix,
                                iy,
                                icon_sz,
                                24.0,
                                stroke,
                                [255, 255, 255, a],
                            );
                        } else {
                            let r = if radii.iter().any(|&v| v > 0.0) {
                                radii
                            } else {
                                [3.0 * z; 4]
                            };
                            if ln.style.background_color.a == 0 {
                                let fill = if ln.style.dark_color_scheme {
                                    [43, 43, 43, a]
                                } else {
                                    [255, 255, 255, a]
                                };
                                painter.fill_rounded_rect(bx, by, bw, bh, r, fill);
                            }
                            if ln.style.border_top_width <= 0.05
                                && ln.style.border_right_width <= 0.05
                                && ln.style.border_bottom_width <= 0.05
                                && ln.style.border_left_width <= 0.05
                            {
                                let border_col = if ln.style.dark_color_scheme {
                                    [154, 160, 166, a]
                                } else {
                                    [100, 116, 139, a]
                                };
                                painter.stroke_rounded_border(
                                    bx,
                                    by,
                                    bw,
                                    bh,
                                    r,
                                    [1.0 * z; 4],
                                    [border_col; 4],
                                );
                            }
                        }
                    }
                }
                "radio" => {
                    if !ln.style.appearance_none {
                        let bb = ln.dims.border_box();
                        let bx = vp.x + (bb.x - scroll_x_css) * z;
                        let by = if in_fixed {
                            vp.y + (bb.y - extra_scroll_y) * z
                        } else {
                            vp.y + (bb.y - extra_scroll_y) * z - params.scroll_y
                        };
                        let bw = bb.width * z;
                        let bh = bb.height * z;
                        let a = (255.0 * opacity).round().clamp(0.0, 255.0) as u8;
                        let accent = ln
                            .style
                            .accent_color
                            .map(|c| c.with_opacity(opacity).to_rgba_array())
                            .unwrap_or([37, 99, 235, a]);
                        if ln.style.background_color.a == 0 {
                            let fill = if ln.style.dark_color_scheme {
                                [43, 43, 43, a]
                            } else {
                                [255, 255, 255, a]
                            };
                            painter.fill_rounded_rect(
                                bx,
                                by,
                                bw,
                                bh,
                                [bw * 0.5; 4],
                                fill,
                            );
                        }
                        let ring = if el.checked {
                            accent
                        } else if ln.style.dark_color_scheme {
                            [154, 160, 166, a]
                        } else {
                            [148, 163, 184, a]
                        };
                        painter.stroke_rounded_border(
                            bx,
                            by,
                            bw,
                            bh,
                            [bw * 0.5; 4],
                            [1.5 * z; 4],
                            [ring; 4],
                        );
                        if el.checked {
                            painter.fill_rounded_rect(
                                bx + bw * 0.25,
                                by + bh * 0.25,
                                bw * 0.5,
                                bh * 0.5,
                                [bw * 0.25; 4],
                                accent,
                            );
                        }
                    }
                }
                "image" => {
                    if let Some(src) = el.get_attr("src")
                        && let Some(img) = params.images.get(src)
                    {
                        let dst =
                            crate::replaced::fit(&ln.style, content, (img.width, img.height), z, 1.0);
                        let dst = mapped(dst, image_transform);
                        let clip = mapped(content, image_transform);
                        painter.push_rounded_clip(
                            clip.x,
                            clip.y,
                            clip.width,
                            clip.height,
                            radii,
                        );
                        painter.draw_image_resource(
                            dst.x,
                            dst.y,
                            dst.width,
                            dst.height,
                            [0.0; 4],
                            img,
                            opacity,
                        );
                        painter.pop_clip();
                    } else if cw >= 16.0 && ch >= 14.0 {
                        painter.fill_rounded_rect(cx, cy, cw, ch, radii, [226, 232, 240, 120]);
                        if let Some(alt) = el.get_attr("alt").filter(|a| !a.is_empty()) {
                            painter.push_clip(cx + 2.0, cy + 2.0, cw - 4.0, ch - 4.0);
                            painter.draw_text(
                                fonts,
                                cx + 4.0,
                                cy + 14.0,
                                alt,
                                &ln.style.font_family,
                                12.0 * z,
                                400,
                                false,
                                0.0,
                                [100, 116, 139, 220],
                            );
                            painter.pop_clip();
                        }
                    }
                }
                "submit" | "button" | "reset" => {
                    let label = if itype == "button" || el.get_attr("value").is_some() || !el.input_value.is_empty() {
                        el.input_value.as_str()
                    } else if itype == "reset" {
                        "Reset"
                    } else {
                        "Submit"
                    };
                    let fs = ln.style.font_size * z;
                    let (asc, _) =
                        fonts.font_vertical_metrics(&ln.style.font_family, fs, ln.style.font_weight, false);
                    let tw = fonts.measure_text(label, &ln.style.font_family, fs, ln.style.font_weight, false, 0.0);
                    painter.draw_text(
                        fonts,
                        cx + ((cw - tw) * 0.5).max(0.0),
                        cy + ((ch - fs) * 0.5).max(0.0) + asc,
                        label,
                        &ln.style.font_family,
                        fs,
                        ln.style.font_weight,
                        false,
                        0.0,
                        ln.style.color.with_opacity(opacity).to_rgba_array(),
                    );
                }
                "hidden" => {}
                "range" => crate::controls::paint_range(
                    painter,
                    params,
                    dom_id,
                    ln,
                    el,
                    Rect { x: cx, y: cy, width: cw, height: ch },
                    opacity,
                ),
                _ => crate::controls::paint(painter, fonts, params, dom_id, ln,
                    Rect { x: cx, y: cy, width: cw, height: ch }, opacity),
            }
        }
        "progress" => crate::controls::paint_progress(
            painter,
            params,
            dom_id,
            ln,
            el,
            Rect { x: cx, y: cy, width: cw, height: ch },
            opacity,
        ),
        "meter" => crate::controls::paint_meter(
            painter,
            params,
            dom_id,
            ln,
            el,
            Rect { x: cx, y: cy, width: cw, height: ch },
            opacity,
        ),
        "textarea" => crate::controls::paint(painter, fonts, params, dom_id, ln,
            Rect { x: cx, y: cy, width: cw, height: ch }, opacity),
        "select" => {
            let fs = ln.style.font_size * z;
            let (asc, desc) = fonts.font_vertical_metrics(
                &ln.style.font_family,
                fs,
                ln.style.font_weight,
                ln.style.italic,
            );
            let glyph_h = (asc - desc).max(fs);
            let pad = (ch - glyph_h) * 0.5;
            let top_bleed = (-pad).clamp(0.0, ln.dims.padding.top.max(0.0) * z);
            let bot_bleed = (-pad).clamp(0.0, ln.dims.padding.bottom.max(0.0) * z);
            let clip_y = cy - top_bleed;
            let clip_h = ch + top_bleed + bot_bleed;
            painter.push_clip(cx, clip_y, cw, clip_h);
            let txt = crate::controls::select_display_label(params.doc, params.styles, dom_id, el);
            let col = ln.style.color.with_opacity(opacity).to_rgba_array();
            let rtl = ln.style.direction_rtl;
            let native = !ln.style.appearance_none;
            let arrow_reserve = if native { (20.0 * z).min(cw) } else { 0.0 };
            let pad_start = if rtl {
                ln.dims.padding.right
            } else {
                ln.dims.padding.left
            };
            let start_inset = if native && pad_start < 1.0 { 4.0 * z } else { 0.0 };
            let text_clip_x = if rtl { cx + arrow_reserve } else { cx };
            let text_clip_w = (cw - arrow_reserve).max(0.0);
            if text_clip_w > 0.0 && !txt.is_empty() {
                let text_w = fonts.measure_style(&txt, &ln.style) * z;
                let avail_w = (text_clip_w - start_inset).max(0.0);
                let align_dx = match ln.style.text_align.physical(rtl) {
                    ferrum_css::TextAlign::Center => (avail_w - text_w).max(0.0) * 0.5,
                    ferrum_css::TextAlign::Right => (avail_w - text_w).max(0.0),
                    _ => 0.0,
                };
                let text_x = if rtl {
                    text_clip_x + align_dx
                } else {
                    text_clip_x + start_inset + align_dx
                };
                painter.push_clip(text_clip_x, clip_y, text_clip_w, clip_h);
                painter.draw_styled_text(
                    fonts,
                    text_x,
                    cy + pad + asc,
                    &txt,
                    &ln.style,
                    z,
                    col,
                );
                painter.pop_clip();
            }
            if native && cw >= 8.0 * z {
                let icon_sz = (14.0 * z).min(cw);
                let icon_x = if rtl {
                    cx + 2.0 * z
                } else {
                    cx + (cw - icon_sz - 2.0 * z).max(0.0)
                };
                painter.stroke_svg_icon(
                    "M 6 9 L 12 15 L 18 9",
                    icon_x,
                    cy + (ch - icon_sz) * 0.5,
                    icon_sz,
                    24.0,
                    (1.6 * z).max(1.0),
                    col,
                );
            }
            painter.pop_clip();
        }
        _ => {}
    }
}

// ============================================================================
// Coordinate Hit Testing
// ============================================================================

#[derive(Debug, Clone)]
pub struct HitResult {
    pub node: NodeId,
    pub link_href: Option<String>,
    pub link_node: Option<NodeId>,
    pub form_input: Option<NodeId>,
    pub cursor_pointer: bool,
    pub media_action: Option<crate::MediaAction>,
    /// Coordinates relative to the hit element's border box (`offsetX`, `offsetY` for WebGL/Canvas mouse events!)
    pub offset_x: f32,
    pub offset_y: f32,
}

#[allow(clippy::too_many_arguments)]
pub fn hit_test_webpage(
    doc: &Document,
    layout: &LayoutTree,
    viewport_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
) -> Option<HitResult> {
    hit_test_webpage_scrolled(
        doc,
        layout,
        viewport_rect,
        screen_x,
        screen_y,
        scroll_x,
        scroll_y,
        zoom,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn hit_test_webpage_scrolled(
    doc: &Document,
    layout: &LayoutTree,
    viewport_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    elem_scroll_y: Option<&dyn ElementScroll>,
) -> Option<HitResult> {
    hit_test_webpage_styled(
        doc,
        layout,
        None,
        None,
        viewport_rect,
        screen_x,
        screen_y,
        scroll_x,
        scroll_y,
        zoom,
        elem_scroll_y,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn hit_test_webpage_styled(
    doc: &Document,
    layout: &LayoutTree,
    styles: Option<&HashMap<NodeId, ComputedStyle>>,
    sprites: Option<&ferrum_image::svg::SvgSprites>,
    viewport_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    elem_scroll_y: Option<&dyn ElementScroll>,
) -> Option<HitResult> {
    if !viewport_rect.contains(screen_x, screen_y) {
        return None;
    }
    let scale = zoom.max(0.1);
    let placed = layout.placements(scroll_x/scale,scroll_y/scale,elem_scroll_y);
    let x = (screen_x-viewport_rect.x)/scale;
    let y = (screen_y-viewport_rect.y)/scale;
    let empty_styles = HashMap::new();
    let style_map = styles.unwrap_or(&empty_styles);
    let mut svg = InlineSvg::new(doc, style_map).with_sprites(sprites);
    let (index, nid, bb) = front_hit_with_svg(layout, &placed, x, y, Some((doc, &mut svg)))?;
    // When a generated `::before`/`::after` pseudo-box is hit, keep it for hit
    // selection but resolve event offsets against the originating element's own
    // layout box and transform so `offsetX`/`offsetY` stay owner-relative.
    let (offset_index, offset_bb) = if placed.node(index).dom_node.is_none()
        && placed.node(index).pseudo_origin.is_some()
    {
        if let Some(owner_idx) = layout.plan.iter().rev().find_map(|s| {
            (matches!(s.phase, Phase::Box | Phase::Replaced)
                && placed.node(s.index).dom_node == Some(nid))
            .then_some(s.index)
        }) {
            let owner_ln = placed.node(owner_idx);
            let owner_it = placed.item(owner_idx);
            let raw_bb = owner_ln.dims.border_box();
            let owner_bb = Rect {
                x: raw_bb.x - owner_it.x_scroll,
                y: raw_bb.y - owner_it.y_scroll,
                ..raw_bb
            };
            (owner_idx, owner_bb)
        } else if let Some((text_idx, run_rect)) = layout.plan.iter().rev().find_map(|s| {
            if s.phase != Phase::Text {
                return None;
            }
            let tln = placed.node(s.index);
            let tit = placed.item(s.index);
            tln.text_runs.iter().find(|r| r.style_node == nid).map(|r| {
                (
                    s.index,
                    Rect {
                        x: r.rect.x - tit.x_scroll - tit.local_x,
                        y: r.rect.y - tit.y_scroll - tit.local_y,
                        ..r.rect
                    },
                )
            })
        }) {
            (text_idx, run_rect)
        } else {
            (index, bb)
        }
    } else {
        (index, bb)
    };
    let world = placed.item(offset_index).world;
    let (ox, oy) = if world == Affine::IDENTITY {
        (x, y)
    } else {
        world.inverse()?.point(x, y)
    };
    let mut hit = enrich_hit(doc, styles, nid, ox - offset_bb.x, oy - offset_bb.y);
    if placed.node(index).dom_node == Some(nid)
        && let Some(el) = doc.as_element(nid)
        && matches!(el.tag_name.as_str(), "audio" | "video")
        && el.get_attr("controls").is_some()
    {
        let dims = &placed.node(index).dims;
        let content = dims.content;
        let border = dims.border_box();
        hit.media_action = Some(crate::media::hit(
            content.width,
            content.height,
            hit.offset_x + border.x - content.x,
            hit.offset_y + border.y - content.y,
        ));
        hit.cursor_pointer = true;
    }
    Some(hit)
}

fn front_hit(layout: &LayoutTree, placed: &PlacedView<'_>, x: f32, y: f32) -> Option<(usize, NodeId, Rect)> {
    front_hit_with_svg(layout, placed, x, y, None)
}

fn front_hit_with_svg(
    layout: &LayoutTree,
    placed: &PlacedView<'_>,
    x: f32,
    y: f32,
    svg: Option<(&Document, &mut InlineSvg<'_>)>,
) -> Option<(usize, NodeId, Rect)> {
    let mut result = None;
    visit_hits(layout, placed, x, y, svg, false, |i, id, r| {
        result = Some((i, id, r));
        true
    });
    result
}

fn visit_hits(
    layout: &LayoutTree,
    placed: &PlacedView<'_>,
    screen_x: f32,
    screen_y: f32,
    mut svg: Option<(&Document, &mut InlineSvg<'_>)>,
    all_svg_hits: bool,
    mut visit: impl FnMut(usize, NodeId, Rect) -> bool,
) {
    fn rounded(r: Rect, radii: [f32; 4], x: f32, y: f32) -> bool {
        if radii.iter().all(|&v| v <= 0.) {
            r.contains(x, y)
        } else {
            ferrum_render::canvas::RoundedClip::new(r.x, r.y, r.width, r.height, radii).contains(x, y)
        }
    }
    'step: for step in layout.plan.iter().rev() {
        let ln = placed.node(step.index);
        let sn = &layout.static_nodes[step.index];
        // Generated `::before`/`::after` boxes have no own DOM node, but per CSS/DOM
        // pointer hit-testing they target their originating element (e.g., stretched
        // `a::after { position: absolute; inset: 0 }` card overlays).
        let hit_dom_node = ln.dom_node.or_else(|| ln.pseudo_origin.map(PseudoOrigin::owner));
        let is_svg_replaced = ((sn.has_deferred_replaced && step.phase == Phase::Replaced)
            || (!sn.has_deferred_replaced && step.phase == Phase::Box))
            && ln.dom_node.is_some_and(|id| {
                svg.as_ref()
                    .is_some_and(|(doc, _)| doc.as_element(id).is_some_and(|e| e.tag_name == "svg"))
            });
        match step.phase {
            Phase::Box | Phase::Replaced => {
                if ((ln.style.visibility_hidden || ln.style.pointer_events_none)
                    && !is_svg_replaced)
                    || hit_dom_node.is_none()
                {
                    continue;
                }
            }
            Phase::Text => {
                if ln.text_runs.is_empty() {
                    continue;
                }
            }
            Phase::Scrollbar | Phase::Outline => continue,
        }
        let it = placed.item(step.index);
        let (x, y) = if it.world == Affine::IDENTITY {
            (screen_x, screen_y)
        } else {
            let Some(inverse) = it.world.inverse() else {
                continue;
            };
            inverse.point(screen_x, screen_y)
        };
        let raw_bb = ln.dims.border_box();
        let bb = Rect {
            x: raw_bb.x - it.x_scroll,
            y: raw_bb.y - it.y_scroll,
            ..raw_bb
        };
        match step.phase {
            Phase::Box | Phase::Replaced => {
                if !bb.contains(x, y) {
                    continue;
                }
            }
            Phase::Text => {
                if let Some(tb) = ln.text_bounds {
                    let tr = Rect {
                        x: tb.x - it.x_scroll - it.local_x,
                        y: tb.y - it.y_scroll - it.local_y,
                        ..tb
                    };
                    if !tr.contains(x, y) {
                        continue;
                    }
                }
            }
            Phase::Scrollbar | Phase::Outline => continue,
        }
        // Each overflow clip belongs to the plane of its ancestor, not
        // that of the transformed content passing underneath it.
        let sn = &layout.static_nodes[step.index];
        if sn.has_shape_clip
            && let Some((_, shape)) = placed.get(step.index).clip_path_shape()
            && !shape.contains(x, y)
        {
            continue 'step;
        }
        if it.plane_parent.is_none() && it.local == Affine::IDENTITY {
            let clip = it.clip;
            if clip.width <= 0. || clip.height <= 0. || !clip.contains(x, y) {
                continue 'step;
            }
            let mut ancestor = it.curved_parent;
            while let Some(idx) = ancestor {
                let parent = placed.get(idx);
                let (r, radii) = parent.overflow_curve();
                if !rounded(r, radii, x, y) {
                    continue 'step;
                }
                ancestor = parent.curved_parent;
            }
            let mut shape_anc = it.shape_parent;
            while let Some(idx) = shape_anc {
                let parent = placed.get(idx);
                if let Some((_, shape)) = parent.clip_path_shape()
                    && !shape.contains(x, y)
                {
                    continue 'step;
                }
                shape_anc = parent.shape_parent;
            }
        } else {
            let mut plane = it;
            let (mut px, mut py) = (x, y);
            loop {
                (px, py) = plane.local.point(px, py);
                let clip = plane.clip;
                if clip.width <= 0. || clip.height <= 0. || !clip.contains(px, py) {
                    continue 'step;
                }
                let mut ancestor = plane.curved_parent;
                while let Some(idx) = ancestor {
                    let parent = placed.get(idx);
                    let (r, radii) = parent.overflow_curve();
                    if !rounded(r, radii, px, py) {
                        continue 'step;
                    }
                    ancestor = parent.curved_parent;
                }
                let mut shape_anc = plane.shape_parent;
                while let Some(idx) = shape_anc {
                    let parent = placed.get(idx);
                    if let Some((_, shape)) = parent.clip_path_shape()
                        && !shape.contains(px, py)
                    {
                        continue 'step;
                    }
                    shape_anc = parent.shape_parent;
                }
                let Some(outer) = plane.plane_parent else {
                    break;
                };
                plane = placed.item(outer);
            }
        }
        let inside = |r: Rect, radii: [f32; 4]| rounded(r, radii, x, y);
        match step.phase {
            Phase::Text => {
                if ln.style.overflow_hidden {
                    let item = placed.get(step.index);
                    let (r, radii) = item.overflow_curve();
                    if !inside(r, radii) {
                        continue;
                    }
                }
                for run in ln.text_runs.iter().rev() {
                    if run.style_node == NodeId(0)
                        || run.style.visibility_hidden
                        || run.style.pointer_events_none
                    {
                        continue;
                    }
                    let rect = Rect {
                        x: run.rect.x - it.x_scroll - it.local_x,
                        y: run.rect.y - it.y_scroll - it.local_y,
                        ..run.rect
                    };
                    if rect.contains(x, y) && visit(step.index, run.style_node, rect) {
                        return;
                    }
                }
            }
            Phase::Box | Phase::Replaced
                if inside(bb, ln.style.resolved_border_radius(bb.width, bb.height)) =>
            {
                if let Some(id) = hit_dom_node {
                    if is_svg_replaced
                        && let Some((_, inline_svg)) = svg.as_mut()
                    {
                        let content = ln.dims.content;
                        let border = ln.dims.border_box();
                        let local_x = (x - bb.x) + (border.x - content.x);
                        let local_y = (y - bb.y) + (border.y - content.y);
                        if local_x >= 0.0
                            && local_x <= content.width
                            && local_y >= 0.0
                            && local_y <= content.height
                        {
                            if all_svg_hits {
                                for child_id in inline_svg
                                    .hit_test_all(id, content.width, content.height, local_x, local_y)
                                {
                                    if visit(step.index, child_id, bb) {
                                        return;
                                    }
                                }
                            } else if let Some(child_id) =
                                inline_svg.hit_test(id, content.width, content.height, local_x, local_y)
                                && visit(step.index, child_id, bb)
                            {
                                return;
                            }
                        }
                        if !ln.style.pointer_events_none
                            && !ln.style.visibility_hidden
                            && visit(step.index, id, bb)
                        {
                            return;
                        }
                    } else if visit(step.index, id, bb) {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
}

impl LayoutTree {
    /// CSSOM View uses the same boxes and clips as native mouse input.
    pub fn elements_from_point(&self, x:f32, y:f32, scroll:(f32,f32),
        offsets:&dyn ElementScroll, first:bool)->Vec<NodeId> {
        let mut ids=Vec::new();
        if !x.is_finite() || !y.is_finite() || x<0. || y<0. || x>=self.viewport_width || y>=self.viewport_height {
            return ids;
        }
        let placed=self.placements(scroll.0,scroll.1,Some(offsets));
        let mut seen=std::collections::HashSet::new();
        visit_hits(self,&placed,x,y,None,false,|_,id,_|{
            if seen.insert(id){ids.push(id);}
            first
        });
        if (ids.is_empty() || !first) && let Some(root)=self.root.dom_node
            && seen.insert(root) {ids.push(root);}
        ids
    }

    /// CSSOM View `elementFromPoint`/`elementsFromPoint` with SVG child hit-testing.
    #[allow(clippy::too_many_arguments)]
    pub fn elements_from_point_in_doc(
        &self,
        doc: &Document,
        styles: &HashMap<NodeId, ComputedStyle>,
        svg_sprites: Option<&ferrum_image::svg::SvgSprites>,
        x: f32,
        y: f32,
        scroll: (f32, f32),
        offsets: &dyn ElementScroll,
        first: bool,
    ) -> Vec<NodeId> {
        let mut ids = Vec::new();
        if !x.is_finite()
            || !y.is_finite()
            || x < 0.
            || y < 0.
            || x >= self.viewport_width
            || y >= self.viewport_height
        {
            return ids;
        }
        let placed = self.placements(scroll.0, scroll.1, Some(offsets));
        let mut seen = std::collections::HashSet::new();
        let mut svg = InlineSvg::new(doc, styles).with_sprites(svg_sprites);
        visit_hits(self, &placed, x, y, Some((doc, &mut svg)), !first, |_, id, _| {
            if seen.insert(id) {
                ids.push(id);
            }
            first
        });
        if (ids.is_empty() || !first)
            && let Some(root) = self.root.dom_node
            && seen.insert(root)
        {
            ids.push(root);
        }
        ids
    }
}

/// Finds the deepest scrollable (`overflow-y: auto | scroll`) element under `(screen_x, screen_y)`
/// whose content height exceeds its box height, returning `(container_node_id, max_scroll_y_css_px)`.
#[allow(clippy::too_many_arguments)]
pub fn find_scrollable_container_at(
    layout: &LayoutTree,
    viewport_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    elem_scroll_y: Option<&dyn ElementScroll>,
) -> Option<(NodeId, f32)> {
    if !viewport_rect.contains(screen_x, screen_y) {
        return None;
    }
    let scale = zoom.max(0.1);
    let placed = layout.placements(scroll_x/scale,scroll_y/scale,elem_scroll_y);
    let x=(screen_x - viewport_rect.x)/scale;
    let y=(screen_y - viewport_rect.y)/scale;
    let (mut index,_,_) = front_hit(layout,&placed,x,y)?;
    // Only bubble to ancestors of the frontmost target, never through
    // an unrelated overlay to a scroller behind it.
    loop {
        let ln = placed.node(index);
        if ln.style.overflow_y_scrollable && let Some(id) = ln.dom_node {
            let max_s = layout.static_nodes[index].scroll_limits.1;
            if max_s.abs() > 1. {
                return Some((id, max_s));
            }
        }
        index = placed.item(index).parent?;
    }
}

impl LayoutTree {
    /// Test a vertical range of possible wheel hits on a previously
    /// validated root plane. Ignore occlusion and clips deliberately:
    /// every box that could become the top hit has to be safe. Fixed
    /// boxes remain at their viewport position throughout the gesture.
    pub fn root_wheel_band(
        &self,
        page: (f32, f32),
        zoom: f32,
        cursor: (f32, f32),
        distance: f32,
        mut permits: impl FnMut(NodeId) -> bool,
    ) -> bool {
        let z = zoom.max(0.1);
        let placed = self.placements(page.0 / z, page.1 / z, None);
        let (x, y) = (cursor.0 / z, cursor.1 / z);
        for (idx, sn) in self.static_nodes.iter().enumerate() {
            let node = placed.node(idx);
            let item = placed.item(idx);
            let radius = if item.fixed { 0. } else { distance / z };
            let intersects = |mut r: Rect, dx: f32, dy: f32| {
                r.x -= dx;
                r.y -= dy;
                let bounds = mapped(r, item.world);
                !(bounds.right() < x - 1.
                    || bounds.x > x + 1.
                    || bounds.bottom() < y - radius - 1.
                    || bounds.y > y + radius + 1.)
            };
            let mut hit = false;
            if let Some(id) = node
                .dom_node
                .or_else(|| node.pseudo_origin.map(PseudoOrigin::owner))
                && intersects(sn.border_box, item.x_scroll, item.y_scroll)
            {
                if !permits(id) {
                    return false;
                }
                hit = true;
            }
            for run in &node.text_runs {
                if run.style_node != NodeId(0)
                    && intersects(
                        run.rect,
                        item.x_scroll + item.local_x,
                        item.y_scroll + item.local_y,
                    )
                {
                    if !permits(run.style_node) {
                        return false;
                    }
                    hit = true;
                }
            }
            // Both directions have to reach the document. An inner
            // scrollport can accept the opposite direction at its edge.
            if hit
                && [-1., 1.]
                    .into_iter()
                    .any(|dy| self.wheel_targets_from_index(&placed, idx, z, (0., dy))[1].is_some())
            {
                return false;
            }
        }
        true
    }

    fn wheel_targets_from_index(
        &self,
        placed: &PlacedView<'_>,
        mut index: usize,
        zoom: f32,
        delta: (f32, f32),
    ) -> [Option<(NodeId, f32)>; 2] {
        use ferrum_css::style::Overflow;
        let mut targets = [None, None];
        let mut need_x = delta.0.abs() > 0.01;
        let mut need_y = delta.1.abs() > 0.01;
        while need_x || need_y {
            let node = placed.node(index);
            let try_x = need_x
                && node.style.overflow_hidden
                && matches!(node.style.overflow_x, Overflow::Scroll | Overflow::Auto);
            let try_y = need_y && node.style.overflow_y_scrollable;
            if (try_x || try_y)
                && let Some(id) = node.dom_node
            {
                let (max_x, max_y) = self.static_nodes[index].scroll_limits;
                let item = placed.item(index);
                for (axis, enabled, current, limit, d, need) in [
                    (0, try_x, item.local_x, max_x, delta.0, &mut need_x),
                    (1, try_y, item.local_y, max_y, delta.1, &mut need_y),
                ] {
                    if !enabled {
                        continue;
                    }
                    let blocking = node.style.overscroll_behavior_on_axis(axis)
                        != ferrum_css::OverscrollBehavior::Auto;
                    if limit == 0. && !blocking {
                        continue;
                    }
                    let low = limit.min(0.);
                    let high = limit.max(0.);
                    let proposed = (current + d / zoom).clamp(low, high);
                    if (proposed - current).abs() > 0.01 {
                        targets[axis] = Some((id, proposed));
                        *need = false;
                    } else if blocking || node.is_fixed {
                        // Consume the wheel axis at this boundary so a
                        // containing/parent scrollport does not chain.
                        targets[axis] = Some((id, current));
                        *need = false;
                    }
                }
            }
            let Some(parent) = placed.item(index).parent else {
                break;
            };
            index = parent;
        }
        targets
    }

    /// Resolve both wheel axes with one hit test. An exhausted inner axis
    /// can bubble to a scrollable ancestor without moving the other axis.
    /// Returns wheel-scrollable limits `(max_x, max_y)` for `id`, matching
    /// `wheel_targets_from_index` (`0.0` on axes whose overflow is not wheel-scrollable).
    pub fn node_wheel_scroll_limits(&self, id: NodeId) -> Option<(f32, f32)> {
        let &index = self.dom_to_index.get(&id)?;
        let sn = &self.static_nodes[index];
        let (lim_x, lim_y) = sn.scroll_limits;
        Some((
            if sn.wheel_scroll_x { lim_x } else { 0.0 },
            if sn.wheel_scroll_y { lim_y } else { 0.0 },
        ))
    }

    pub fn wheel_targets(
        &self,
        viewport: Rect,
        point: (f32, f32),
        page: (f32, f32),
        zoom: f32,
        offsets: &dyn ElementScroll,
        delta: (f32, f32),
    ) -> [Option<(NodeId, f32)>; 2] {
        if !viewport.contains(point.0, point.1) {
            return [None, None];
        }
        let z = zoom.max(0.1);
        let placed = self.placements(page.0 / z, page.1 / z, Some(offsets));
        let (x, y) = ((point.0 - viewport.x) / z, (point.1 - viewport.y) / z);
        let Some((index, _, _)) = front_hit(self, &placed, x, y) else {
            return [None, None];
        };
        self.wheel_targets_from_index(&placed, index, z, delta)
    }

    /// Perform both wheel event hit-testing and scrollable-target resolution
    /// using a single `PlacedView` and hit-test traversal.
    #[allow(clippy::too_many_arguments)]
    pub fn wheel_hit_and_targets(
        &self,
        doc: &Document,
        styles: &HashMap<NodeId, ComputedStyle>,
        sprites: Option<&ferrum_image::svg::SvgSprites>,
        viewport: Rect,
        point: (f32, f32),
        page: (f32, f32),
        zoom: f32,
        offsets: &dyn ElementScroll,
        delta: (f32, f32),
    ) -> (Option<(NodeId, f32, f32)>, [Option<(NodeId, f32)>; 2]) {
        if !viewport.contains(point.0, point.1) {
            return (None, [None, None]);
        }
        let z = zoom.max(0.1);
        let placed = self.placements(page.0 / z, page.1 / z, Some(offsets));
        let (x, y) = ((point.0 - viewport.x) / z, (point.1 - viewport.y) / z);
        let mut svg = InlineSvg::new(doc, styles).with_sprites(sprites);
        let Some((index, nid, bb)) =
            front_hit_with_svg(self, &placed, x, y, Some((doc, &mut svg)))
        else {
            return (None, [None, None]);
        };
        let world = placed.item(index).world;
        let hit = if world == Affine::IDENTITY {
            Some((nid, x - bb.x, y - bb.y))
        } else {
            world
                .inverse()
                .map(|inv| {
                    let (lx, ly) = inv.point(x, y);
                    (nid, lx - bb.x, ly - bb.y)
                })
        };
        let targets = self.wheel_targets_from_index(&placed, index, z, delta);
        (hit, targets)
    }
}

fn enrich_hit(
    doc: &Document,
    styles: Option<&HashMap<NodeId, ComputedStyle>>,
    hit_node: NodeId,
    offset_x: f32,
    offset_y: f32,
) -> HitResult {
    let mut link_href = None;
    let mut link_node = None;
    let mut form_input = None;
    let mut cursor_pointer = styles
        .and_then(|map| map.get(&hit_node))
        .is_some_and(|st| st.cursor_pointer);

    // Activation targets follow the composed event path (DOM Standard
    // "dispatch", activation target): a light-DOM node distributed into a
    // shadow slot activates the wrapper (a/label/button/summary) in the
    // shadow tree that receives it. `event_path(node, true)` yields the
    // assigned slot, the shadow-tree elements, the shadow root's host and
    // the host's light-tree ancestors in nearest-first order.
    let mut chain = vec![hit_node];
    chain.extend(doc.event_path(hit_node, true));

    for &nid in &chain {
        if let Some(el) = doc.as_element(nid) {
            if el.tag_name == "a" && link_href.is_none() {
                if let Some(h) = el.get_attr("href").or_else(|| el.get_attr("xlink:href")) {
                    link_href = Some(h.to_owned());
                    link_node = Some(nid);
                    cursor_pointer = true;
                }
            }
            if matches!(el.tag_name.as_str(), "button" | "summary") {
                cursor_pointer = true;
            }
            if matches!(el.tag_name.as_str(), "input" | "textarea" | "select" | "button" | "summary")
                && form_input.is_none()
            {
                form_input = Some(nid);
                let itype = el.get_attr("type").unwrap_or("text");
                if el.tag_name == "select"
                    || matches!(itype, "submit" | "button" | "reset" | "checkbox" | "radio" | "range")
                {
                    cursor_pointer = true;
                }
            } else if el.tag_name == "label" && form_input.is_none() {
                // HTML `<label for="id">` or wrapping `<label><input></label>` forwards click focus!
                // The label's control stays inside the label's own tree (Chrome 159
                // measurement: a light label never resolves an input inside a shadow root).
                if let Some(target_id) = el.get_attr("for") {
                    let root = doc.tree_root(nid);
                    let tree_root = matches!(doc.nodes[root.0].kind, ferrum_html::NodeKind::Document)
                        || doc.shadow(root).is_some();
                    if tree_root {
                        let found = if root == doc.root() {
                            doc.get_element_by_id(target_id)
                        } else {
                            doc.descendants(root).into_iter().find(|&n| {
                                doc.as_element(n)
                                    .is_some_and(|e| e.id.as_deref() == Some(target_id))
                            })
                        };
                        form_input = found.filter(|&nid| {
                            doc.as_element(nid).is_some_and(|e| {
                                matches!(e.tag_name.as_str(), "input" | "textarea" | "select" | "button")
                            })
                        });
                    }
                } else {
                    for desc in doc.descendants(nid) {
                        if let Some(del) = doc.as_element(desc)
                            && matches!(del.tag_name.as_str(), "input" | "textarea" | "select" | "button")
                        {
                            form_input = Some(desc);
                            break;
                        }
                    }
                }
            }
        }
    }

    HitResult {
        node: hit_node,
        media_action: None,
        link_href,
        link_node,
        form_input,
        cursor_pointer,
        offset_x,
        offset_y,
    }
}
