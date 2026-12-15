//! Display Tree Painter (stacking-context `z-index` aware, viewport-culled,
//! supporting `<canvas>` 2D/WebGL surfaces, `<svg>`, `<img>`, and form controls)
//! and accurate coordinate Hit-Testing.

use crate::box_model::{LayoutNode, LayoutTree, Rect, SearchMatch};
use crate::stacking::{Phase, PlacedView, Placement, mapped};
use ferrum_css::matrix::Affine;
use ferrum_css::ComputedStyle;
use ferrum_html::{Document, NodeId};
use ferrum_image::svg::InlineSvg;
use ferrum_image::RgbaImage;
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;

pub struct PaintWebpageParams<'a> {
    pub doc: &'a Document,
    pub layout: &'a LayoutTree,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub images: &'a HashMap<String, ferrum_image::ImageResource>,
    pub frame_surfaces: Option<&'a HashMap<NodeId, RgbaImage>>,
    pub svg_cache: &'a mut HashMap<(NodeId, u32, u32), RgbaImage>,
    pub viewport_rect: Rect,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub focused_node: Option<NodeId>,
    pub caret_visible: bool,
    pub search_matches: &'a [SearchMatch],
    pub active_match_idx: Option<usize>,
    pub selection_rects: &'a [Rect],
    pub inspected_node: Option<NodeId>,
    pub elem_scroll_y: Option<&'a HashMap<NodeId, f32>>,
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
    mut params: PaintWebpageParams<'_>,
    dirty_rect: Option<Rect>,
) {
    let vp = params.viewport_rect;
    let clip_vp = match dirty_rect {
        Some(dr) => {
            let x0 = vp.x.max(dr.x);
            let y0 = vp.y.max(dr.y);
            let x1 = (vp.x + vp.width).min(dr.x + dr.width);
            let y1 = (vp.y + vp.height).min(dr.y + dr.height);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            Rect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            }
        }
        None => vp,
    };
    painter.push_clip(clip_vp.x, clip_vp.y, clip_vp.width, clip_vp.height);

    // 1. Paint root `<html>` / `<body>` canvas background across clipped viewport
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
    painter.fill_rect(clip_vp.x, clip_vp.y, clip_vp.width, clip_vp.height, canvas_bg);

    // 2. Paint normal, floated, inline, positioned & viewport-pinned fixed layers in CSS2.1 Appendix E stacking order
    let layout_ref = params.layout;
    let mut svg = InlineSvg::new(params.doc, params.styles);

    let scale = params.zoom.max(0.1);
    let placed = layout_ref.placements(params.scroll_x / scale, params.scroll_y / scale, params.elem_scroll_y);

    // If `<body>`'s background propagated to the root canvas and includes a
    // gradient or image, paint it onto the canvas BEFORE the display list so
    // `z-index: -1` descendants appear in front of it.
    let skip_body_bg = body_propagated_to_canvas && !is_fullscreen_non_root;
    if skip_body_bg
        && let Some(bst) = body_st
        && (bst.background_image_url.is_some()
            || bst.background_gradient.is_some()
            || bst
                .background_layers
                .iter()
                .any(|l| !matches!(l.image, ferrum_css::BackgroundLayerImage::None)))
    {
        let cw = (layout_ref.viewport_width * scale).max(vp.width);
        let ch = (layout_ref.content_height * scale).max(vp.height);
        paint_bg_images(
            painter,
            &params,
            vp,
            vp.x - params.scroll_x,
            vp.y - params.scroll_y,
            cw,
            ch,
            [0.0; 4],
            scale,
            1.0,
            [0.0; 4],
            bst,
        );
    }
    let elem_scroll_empty = params.elem_scroll_y.is_none_or(|m| m.is_empty());
    let base_clip = painter.current_clip();
    let mut layers = crate::effects::Layers::default();
    let mut skip_until = 0;
    for (index, step) in layout_ref.plan.iter().enumerate() {
        if index < skip_until {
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
        let sn = &layout_ref.static_nodes[step.index];
        let fast_no_layer = layers_empty
            && item.local == Affine::IDENTITY
            && (step.group_end as usize <= index || (item.opacity >= 1.0 && !sn.has_filter));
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
                    let tx = if item.fixed {
                        vp.x + tb.x * scale
                    } else {
                        vp.x + tb.x * scale - params.scroll_x
                    };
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
                let sx = if item.fixed {
                    vp.x + bb.x * scale
                } else {
                    vp.x + bb.x * scale - params.scroll_x
                };
                let sy = if item.fixed {
                    vp.y + (bb.y - item.extra_y) * scale
                } else {
                    vp.y + (bb.y - item.extra_y) * scale - params.scroll_y
                };
                let sw = bb.width * scale;
                let sh = bb.height * scale;
                let (mut ml, mut mr, mut mt, mut mb) = (4.0f32, 4.0f32, 4.0f32, 4.0f32);
                if ln.list_marker.is_some() {
                    ml = ml.max(128.0 * scale);
                    mt = mt.max(32.0 * scale);
                    mb = mb.max(32.0 * scale);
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
            place.opacity = opacity;
            let cur_vp = layers.viewport(vp);
            let image_transform = if direct {
                place.local.in_space(cur_vp.x, cur_vp.y, scale)
            } else {
                if place.local != Affine::IDENTITY {
                    place.clip = place.source_clip();
                    place.curved_parent = None;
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
                        let tx = if place.fixed {
                            cur_vp.x + tb.x * scale
                        } else {
                            cur_vp.x + tb.x * scale - params.scroll_x
                        };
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
                    let sx = if place.fixed {
                        cur_vp.x + bb.x * scale
                    } else {
                        cur_vp.x + bb.x * scale - params.scroll_x
                    };
                    let sy = if place.fixed {
                        cur_vp.y + (bb.y - place.extra_y) * scale
                    } else {
                        cur_vp.y + (bb.y - place.extra_y) * scale - params.scroll_y
                    };
                    let sw = bb.width * scale;
                    let sh = bb.height * scale;
                    let (mut ml, mut mr, mut mt, mut mb) = (4.0f32, 4.0f32, 4.0f32, 4.0f32);
                    if ln.list_marker.is_some() {
                        ml = ml.max(128.0 * scale);
                        mt = mt.max(32.0 * scale);
                        mb = mb.max(32.0 * scale);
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
        paint_node_pass(
            painter,
            fonts,
            &mut params,
            &mut svg,
            &place,
            step.phase,
            image_transform,
            skip_body_bg && body_id == place.node.dom_node,
            sn.has_deferred_replaced,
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
        let dx = vp.x - if m.is_fixed { 0. } else { params.scroll_x };
        let mut dy = vp.y - if m.is_fixed { 0. } else { params.scroll_y };
        let mut clips = 0;
        for id in &m.containers {
            if let Some(r) = params.layout.node_bounds.get(id) {
                painter.push_clip(dx + r.x * z, dy + r.y * z, r.width * z, r.height * z);
                clips += 1;
            }
            dy -= params.elem_scroll_y.and_then(|m| m.get(id)).copied().unwrap_or(0.) * z;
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

fn scrollable_content_bottom(ln: &LayoutNode) -> f32 {
    let mut max_b = ln.dims.border_box().bottom();
    for r in &ln.text_runs {
        if r.rect.bottom() > max_b {
            max_b = r.rect.bottom();
        }
    }
    for c in &ln.children {
        if c.is_fixed {
            continue;
        }
        let cb = if c.style.overflow_hidden {
            c.dims.border_box().bottom()
        } else {
            scrollable_content_bottom(c)
        };
        if cb > max_b {
            max_b = cb;
        }
    }
    max_b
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
        && !st.has_mask_image && st.box_shadows.is_empty() && st.border_radius==[0.;4]
        && ln.dims.border.horizontal()==0. && ln.dims.border.vertical()==0.
        && ln.dom_node.is_some_and(|id| {
            params.doc.as_element(id).is_some_and(|el|el.tag_name=="img")
                && crate::responsive::current_image(params.doc,id).is_some_and(|(src,_)|params.images.contains_key(src))
        })
}

#[allow(clippy::too_many_arguments)]
fn paint_bg_image_layer(
    painter: &mut Painter,
    vp: Rect,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
    radii: [f32; 4],
    z: f32,
    opacity: f32,
    borders: [f32; 4],
    img: &ferrum_image::ImageResource,
    bg_size: ferrum_css::BgSize,
    pos_x: ferrum_css::BgPos,
    pos_y: ferrum_css::BgPos,
    no_repeat: bool,
    fixed: bool,
) {
    // CSS Backgrounds & Borders §3.7: default `background-origin` is `padding-box`
    let [bl, bt, br, bb_w] = borders;
    let px = sx + bl;
    let py = sy + bt;
    let pw = (sw - bl - br).max(0.0);
    let ph = (sh - bt - bb_w).max(0.0);
    let iw = (img.width as f32) * z;
    let ih = (img.height as f32) * z;
    if pw <= 0.0 || ph <= 0.0 || iw <= 0.0 || ih <= 0.0 {
        return;
    }
    let (orig_x, orig_y, area_w, area_h) = if fixed {
        (vp.x, vp.y, vp.width, vp.height)
    } else {
        (px, py, pw, ph)
    };
    let (dw, dh) = match bg_size {
        ferrum_css::BgSize::Auto => (iw, ih),
        ferrum_css::BgSize::Cover => {
            let s = (area_w / iw).max(area_h / ih);
            (iw * s, ih * s)
        }
        ferrum_css::BgSize::Contain => {
            let s = (area_w / iw).min(area_h / ih);
            (iw * s, ih * s)
        }
        ferrum_css::BgSize::Dims(wx, hy) => {
            let rw = match wx {
                ferrum_css::BgDim::Auto => None,
                ferrum_css::BgDim::Px(p) => Some(p * z),
                ferrum_css::BgDim::Percent(pct) => Some(area_w * (pct / 100.0)),
                ferrum_css::BgDim::Calc { px, percent } => {
                    Some((px * z + area_w * (percent / 100.0)).max(0.0))
                }
            };
            let rh = match hy {
                ferrum_css::BgDim::Auto => None,
                ferrum_css::BgDim::Px(p) => Some(p * z),
                ferrum_css::BgDim::Percent(pct) => Some(area_h * (pct / 100.0)),
                ferrum_css::BgDim::Calc { px, percent } => {
                    Some((px * z + area_h * (percent / 100.0)).max(0.0))
                }
            };
            match (rw, rh) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w * (ih / iw)),
                (None, Some(h)) => (h * (iw / ih), h),
                (None, None) => (iw, ih),
            }
        }
    };
    if dw <= 0.5 || dh <= 0.5 {
        return;
    }
    let ix = match pos_x {
        ferrum_css::BgPos::Ratio(r) => orig_x + (area_w - dw) * r,
        ferrum_css::BgPos::Px(p) => orig_x + p * z,
        ferrum_css::BgPos::Calc { px, ratio } => orig_x + px * z + (area_w - dw) * ratio,
    };
    let iy = match pos_y {
        ferrum_css::BgPos::Ratio(r) => orig_y + (area_h - dh) * r,
        ferrum_css::BgPos::Px(p) => orig_y + p * z,
        ferrum_css::BgPos::Calc { px, ratio } => orig_y + px * z + (area_h - dh) * ratio,
    };
    let inset = [
        bl.max(bt),
        br.max(bt),
        br.max(bb_w),
        bl.max(bb_w),
    ];
    let limit = (sw.min(sh) * 0.5).max(0.0);
    let mut inner_radii = radii;
    for (r, edge) in inner_radii.iter_mut().zip(inset) {
        *r = (r.min(limit) - edge).max(0.0);
    }
    if inner_radii.iter().any(|&r| r > 0.0) {
        painter.push_rounded_clip(px, py, pw, ph, inner_radii);
    } else {
        painter.push_clip(px, py, pw, ph);
    }
    if no_repeat || matches!(bg_size, ferrum_css::BgSize::Cover) {
        painter.draw_image(ix, iy, dw, dh, [0.0; 4], img.for_display(dw, dh), opacity);
    } else {
        // Tile background cleanly across padding-box aligned to `(ix, iy)`
        let mut start_x = ix + ((px - ix) / dw).floor() * dw;
        let mut start_y = iy + ((py - iy) / dh).floor() * dh;
        while start_x > px {
            start_x -= dw;
        }
        while start_y > py {
            start_y -= dh;
        }
        if dw <= 2.0 && dh <= 2.0 && img.width == 1 && img.height == 1 {
            // Fast path for 1x1 solid color PNG tiles (e.g. Acid2 `.forehead`)
            let rgba = [
                img.data[0],
                img.data[1],
                img.data[2],
                ((img.data[3] as f32) * opacity).round() as u8,
            ];
            painter.fill_rect(px, py, pw, ph, rgba);
        } else {
            let mut ty = start_y;
            let mut rows_drawn = 0usize;
            while ty < py + ph && rows_drawn < 512 {
                let mut tx = start_x;
                let mut cols_drawn = 0usize;
                while tx < px + pw && cols_drawn < 512 {
                    painter.draw_image(
                        tx,
                        ty,
                        dw,
                        dh,
                        [0.0; 4],
                        img.for_display(dw, dh),
                        opacity,
                    );
                    tx += dw;
                    cols_drawn += 1;
                }
                ty += dh;
                rows_drawn += 1;
            }
        }
    }
    painter.pop_clip();
}

#[allow(clippy::too_many_arguments)]
fn paint_bg_images(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    vp: Rect,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
    radii: [f32; 4],
    z: f32,
    opacity: f32,
    borders: [f32; 4],
    style: &ComputedStyle,
) {
    if style.background_clip_text || z <= 0.0 {
        return;
    }
    if !style.background_layers.is_empty() {
        for layer in style.background_layers.iter().rev() {
            match &layer.image {
                ferrum_css::BackgroundLayerImage::Gradient(grad) => {
                    let fill = grad.resolve(sw / z, sh / z);
                    if let Some(solid) = fill.solid() {
                        painter.fill_rounded_rect(
                            sx,
                            sy,
                            sw,
                            sh,
                            radii,
                            solid.with_opacity(opacity).to_rgba_array(),
                        );
                    } else {
                        painter.fill_shaded_rounded(
                            sx,
                            sy,
                            sw,
                            sh,
                            radii,
                            fill.varies_x(),
                            fill.varies_y(),
                            |x, y| fill.sample(x / z, y / z).with_opacity(opacity).to_rgba_array(),
                        );
                    }
                }
                ferrum_css::BackgroundLayerImage::Url(bg_url) => {
                    if let Some(img) = params.images.get(bg_url) {
                        paint_bg_image_layer(
                            painter,
                            vp,
                            sx,
                            sy,
                            sw,
                            sh,
                            radii,
                            z,
                            opacity,
                            borders,
                            img,
                            layer.size,
                            layer.pos_x,
                            layer.pos_y,
                            layer.no_repeat,
                            layer.fixed,
                        );
                    }
                }
                ferrum_css::BackgroundLayerImage::None => {}
            }
        }
    } else {
        if let Some(layers) = &style.background_gradient {
            for grad in layers.iter().rev() {
                let fill = grad.resolve(sw / z, sh / z);
                if let Some(solid) = fill.solid() {
                    painter.fill_rounded_rect(
                        sx,
                        sy,
                        sw,
                        sh,
                        radii,
                        solid.with_opacity(opacity).to_rgba_array(),
                    );
                } else {
                    painter.fill_shaded_rounded(
                        sx,
                        sy,
                        sw,
                        sh,
                        radii,
                        fill.varies_x(),
                        fill.varies_y(),
                        |x, y| fill.sample(x / z, y / z).with_opacity(opacity).to_rgba_array(),
                    );
                }
            }
        }
        if let Some(bg_url) = &style.background_image_url
            && let Some(img) = params.images.get(bg_url)
        {
            paint_bg_image_layer(
                painter,
                vp,
                sx,
                sy,
                sw,
                sh,
                radii,
                z,
                opacity,
                borders,
                img,
                style.background_size,
                style.background_pos_x,
                style.background_pos_y,
                style.background_no_repeat,
                style.background_fixed,
            );
        }
    }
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
    has_deferred_replaced: bool,
) {
    let ln = place.node;
    let opacity = place.opacity;
    let in_fixed_subtree = place.fixed;
    let base_extra_sy = place.extra_y;
    let z = params.zoom;
    let vp = params.viewport_rect;
    let bb = ln.dims.border_box();

    let sx = if in_fixed_subtree {
        vp.x + bb.x * z
    } else {
        vp.x + bb.x * z - params.scroll_x
    };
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
    let radii = [
        ln.style.border_radius[0] * z,
        ln.style.border_radius[1] * z,
        ln.style.border_radius[2] * z,
        ln.style.border_radius[3] * z,
    ];

    if phase == Phase::Box && !ln.style.visibility_hidden {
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
                    sh_spec.color.with_opacity(opacity).to_rgba_array(),
                );
            }
        }

        // 2. Background color / gradient / image (skip duplicate root `<html>` / propagated `<body>` bg & `background-clip: text`)
        let is_doc_root = params.doc.document_element() == ln.dom_node;
        if !is_doc_root
            && !skip_propagated_body_bg
            && ln.style.mask_image_url.is_none()
            && !ln.style.background_clip_text
            && ln.style.background_color.a > 0
        {
            painter.fill_rounded_rect(
                sx,
                sy,
                sw,
                sh,
                radii,
                ln.style.background_color.with_opacity(opacity).to_rgba_array(),
            );
        }
        if !skip_propagated_body_bg {
            paint_bg_images(
                painter,
                params,
                vp,
                sx,
                sy,
                sw,
                sh,
                radii,
                z,
                opacity,
                [
                    ln.style.border_left_width * z,
                    ln.style.border_top_width * z,
                    ln.style.border_right_width * z,
                    ln.style.border_bottom_width * z,
                ],
                &ln.style,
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
            let cx = if in_fixed_subtree {
                vp.x + cb.x * z
            } else {
                vp.x + cb.x * z - params.scroll_x
            };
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
                painter.draw_image(cx, cy, cw, ch, radii, img.for_display(cw, ch), opacity);
            }
        }

        // 3. Replaced elements (`<canvas>`, `<img>`, `<svg>`, `<input>`, `<textarea>`, `<select>`)
        //    Block-level in-flow replaced elements defer replaced foreground painting
        //    to `Phase::Replaced` (`Layer::Inline`, CSS 2.2 Appendix E §E.2 Step 7).
        if !has_deferred_replaced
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

        // Focus ring on focused `<input>` / `<textarea>` / `<button>` unless `outline: none`
        if ln.dom_node.is_some()
            && ln.dom_node == params.focused_node
            && !ln.style.outline_none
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
            let msx = if in_fixed_subtree {
                vp.x + mx * z
            } else {
                vp.x + mx * z - params.scroll_x
            };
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
        let (r, clip_radii) = place.overflow_curve();
        painter.push_rounded_clip(vp.x + r.x * z, vp.y + r.y * z, r.width * z,
            r.height * z, clip_radii.map(|v| v * z));
    }

    // 6. Paint inline text runs
    if phase == Phase::Text && !ln.style.visibility_hidden {
        for run in &ln.text_runs {
            let rx = if in_fixed_subtree {
                vp.x + run.rect.x * z
            } else {
                vp.x + run.rect.x * z - params.scroll_x
            };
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

    if phase == Phase::Scrollbar && sh > 36.0 && sw > 24.0 {
        let max_s = (scrollable_content_bottom(ln) - bb.bottom()).max(0.0);
        if max_s > 4.0 {
            let total_h = (bb.height + max_s).max(1.0);
            let track_h = (sh - 8.0).max(20.0);
            let thumb_h = ((bb.height / total_h) * track_h).clamp(24.0, track_h);
            let frac = (local_sy / max_s).clamp(0.0, 1.0);
            let thumb_y = sy + 4.0 + frac * (track_h - thumb_h);
            painter.fill_rounded_rect(
                sx + sw - 8.0,
                thumb_y,
                5.0,
                thumb_h,
                [2.5; 4],
                [100, 116, 139, 150],
            );
        }
    }

    if clip_inner {
        painter.pop_clip();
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
    let cx = if in_fixed {
        vp.x + cb.x * z
    } else {
        vp.x + cb.x * z - params.scroll_x
    };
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
                painter.draw_image(cx, cy, cw, ch, radii, img.for_display(cw, ch), opacity);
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
                painter.draw_image(dst.x,dst.y,dst.width,dst.height,[0.;4],img.for_display(dst.width,dst.height),opacity);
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
            let key = (dom_id, tw, th);
            if !params.svg_cache.contains_key(&key)
                && let Some(img) = svg.image(dom_id, tw, th, ln.style.color.to_rgba_array())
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
                        let bx = if in_fixed {
                            vp.x + bb.x * z
                        } else {
                            vp.x + bb.x * z - params.scroll_x
                        };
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
                        if el.checked {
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
                            painter.stroke_svg_icon(
                                "M 5 12 L 10 17 L 19 7",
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
                        let bx = if in_fixed {
                            vp.x + bb.x * z
                        } else {
                            vp.x + bb.x * z - params.scroll_x
                        };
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
                        painter.draw_image(
                            dst.x,
                            dst.y,
                            dst.width,
                            dst.height,
                            [0.0; 4],
                            img.for_display(dst.width, dst.height),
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
                    let label = if el.get_attr("value").is_some() || !el.input_value.is_empty() {
                        el.input_value.as_str()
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
                _ => crate::controls::paint(painter, fonts, params, dom_id, ln,
                    Rect { x: cx, y: cy, width: cw, height: ch }, opacity),
            }
        }
        "textarea" => crate::controls::paint(painter, fonts, params, dom_id, ln,
            Rect { x: cx, y: cy, width: cw, height: ch }, opacity),
        "select" => {
            painter.push_clip(cx, cy, cw, ch);
            let fs = ln.style.font_size * z;
            let (asc, _) = fonts.font_vertical_metrics(&ln.style.font_family, fs, 400, false);
            let mut txt = String::new();
            let mut first_opt = String::new();
            for child_id in params.doc.element_children(dom_id) {
                if let Some(opt_el) = params.doc.as_element(child_id)
                    && opt_el.tag_name == "option"
                {
                    let label = params.doc.text_content(child_id).trim().to_owned();
                    if first_opt.is_empty() && !label.is_empty() {
                        first_opt = label.clone();
                    }
                    let opt_val = opt_el.get_attr("value").unwrap_or(&label);
                    if (!el.input_value.is_empty() && opt_val == el.input_value)
                        || (el.input_value.is_empty() && opt_el.get_attr("selected").is_some())
                    {
                        txt = label;
                        break;
                    }
                }
            }
            if txt.is_empty() {
                txt = if !first_opt.is_empty() {
                    first_opt
                } else if !el.input_value.is_empty() {
                    el.input_value.clone()
                } else {
                    params
                        .doc
                        .text_content(dom_id)
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("")
                        .trim()
                        .to_owned()
                };
            }
            painter.draw_text(
                fonts,
                cx + 2.0,
                cy + ((ch - fs) * 0.5).max(0.0) + asc,
                &txt,
                &ln.style.font_family,
                fs,
                400,
                false,
                0.0,
                ln.style.color.with_opacity(opacity).to_rgba_array(),
            );
            painter.stroke_svg_icon(
                "M 6 9 L 12 15 L 18 9",
                cx + cw - 16.0,
                cy + (ch - 14.0) * 0.5,
                14.0,
                24.0,
                1.6,
                ln.style.color.to_rgba_array(),
            );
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
    elem_scroll_y: Option<&HashMap<NodeId, f32>>,
) -> Option<HitResult> {
    if !viewport_rect.contains(screen_x, screen_y) {
        return None;
    }
    let scale = zoom.max(0.1);
    let placed = layout.placements(scroll_x/scale,scroll_y/scale,elem_scroll_y);
    let x = (screen_x-viewport_rect.x)/scale;
    let y = (screen_y-viewport_rect.y)/scale;
    let (index, nid, bb) = front_hit(layout, &placed, x, y)?;
    let world = placed.item(index).world;
    let (x, y) = if world == Affine::IDENTITY {
        (x, y)
    } else {
        world.inverse()?.point(x, y)
    };
    let mut hit = enrich_hit(doc, nid, x - bb.x, y - bb.y);
    if let Some(el) = doc.as_element(nid)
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
    let mut result = None;
    visit_hits(layout, placed, x, y, |i, id, r| {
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
        match step.phase {
            Phase::Box | Phase::Replaced => {
                if ln.style.visibility_hidden || ln.style.pointer_events_none || ln.dom_node.is_none() {
                    continue;
                }
            }
            Phase::Text => {
                if ln.text_runs.is_empty() {
                    continue;
                }
            }
            Phase::Scrollbar => continue,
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
                        x: tb.x - it.x_scroll,
                        y: tb.y - it.y_scroll - it.local_y,
                        ..tb
                    };
                    if !tr.contains(x, y) {
                        continue;
                    }
                }
            }
            Phase::Scrollbar => continue,
        }
        // Each overflow clip belongs to the plane of its ancestor, not
        // that of the transformed content passing underneath it.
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
                        x: run.rect.x - it.x_scroll,
                        y: run.rect.y - it.y_scroll - it.local_y,
                        ..run.rect
                    };
                    if rect.contains(x, y) && visit(step.index, run.style_node, rect) {
                        return;
                    }
                }
            }
            Phase::Box | Phase::Replaced if inside(bb, ln.style.border_radius) => {
                if let Some(id) = ln.dom_node && visit(step.index, id, bb) {
                    return;
                }
            }
            _ => {}
        }
    }
}

impl LayoutTree {
    /// CSSOM View uses the same boxes and clips as native mouse input.
    pub fn elements_from_point(&self, x:f32, y:f32, scroll:(f32,f32),
        offsets:&HashMap<NodeId,f32>, first:bool)->Vec<NodeId> {
        let mut ids=Vec::new();
        if !x.is_finite() || !y.is_finite() || x<0. || y<0. || x>=self.viewport_width || y>=self.viewport_height {
            return ids;
        }
        let placed=self.placements(scroll.0,scroll.1,Some(offsets));
        let mut seen=std::collections::HashSet::new();
        visit_hits(self,&placed,x,y,|_,id,_|{
            if seen.insert(id){ids.push(id);}
            first
        });
        if (ids.is_empty() || !first) && let Some(root)=self.root.dom_node
            && seen.insert(root) {ids.push(root);}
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
    elem_scroll_y: Option<&HashMap<NodeId, f32>>,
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
            let bb = ln.dims.border_box();
            let max_s = (scrollable_content_bottom(ln) - bb.bottom()).max(0.);
            if max_s > 1. {
                return Some((id, max_s));
            }
        }
        index = placed.item(index).parent?;
    }
}

fn enrich_hit(doc: &Document, hit_node: NodeId, offset_x: f32, offset_y: f32) -> HitResult {
    let mut link_href = None;
    let mut link_node = None;
    let mut form_input = None;
    let mut cursor_pointer = false;

    let mut chain = vec![hit_node];
    chain.extend(doc.ancestors(hit_node));

    for &nid in &chain {
        if let Some(el) = doc.as_element(nid) {
            if el.tag_name == "a" && link_href.is_none() {
                if let Some(h) = el.get_attr("href") {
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
                if matches!(itype, "submit" | "button" | "reset" | "checkbox" | "radio") {
                    cursor_pointer = true;
                }
            } else if el.tag_name == "label" && form_input.is_none() {
                // HTML `<label for="id">` or wrapping `<label><input></label>` forwards click focus!
                if let Some(target_id) = el.get_attr("for") {
                    if let Some(tid) = doc.get_element_by_id(target_id) {
                        form_input = Some(tid);
                    }
                } else {
                    for desc in doc.descendants(nid) {
                        if let Some(del) = doc.as_element(desc)
                            && matches!(del.tag_name.as_str(), "input" | "textarea" | "select")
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
