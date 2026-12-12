//! Display Tree Painter (stacking-context `z-index` aware, viewport-culled,
//! supporting `<canvas>` 2D/WebGL surfaces, `<svg>`, `<img>`, and form controls)
//! and accurate coordinate Hit-Testing.

use crate::box_model::{LayoutNode, LayoutTree, Rect, SearchMatch};
use crate::first_srcset_url;
use ferrum_css::{ComputedStyle, CssColor, Display, FloatMode, Position};
use ferrum_html::{Document, NodeId};
use ferrum_image::svg::decode_svg_sized;
use ferrum_image::RgbaImage;
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;

pub struct PaintWebpageParams<'a> {
    pub doc: &'a Document,
    pub layout: &'a LayoutTree,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub images: &'a HashMap<String, RgbaImage>,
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
    mut params: PaintWebpageParams<'_>,
) {
    let vp = params.viewport_rect;
    painter.push_clip(vp.x, vp.y, vp.width, vp.height);

    // 1. Paint root `<html>` / `<body>` canvas background across full viewport
    let mut canvas_bg = [255, 255, 255, 255];
    if let Some(html_id) = params.doc.document_element() {
        if let Some(st) = params.styles.get(&html_id) {
            if st.background_color.a > 0 {
                canvas_bg = st.background_color.to_rgba_array();
            }
        }
    }
    if canvas_bg == [255, 255, 255, 255] {
        if let Some(body_id) = params.doc.body() {
            if let Some(st) = params.styles.get(&body_id) {
                if st.background_color.a > 0 {
                    canvas_bg = st.background_color.to_rgba_array();
                }
            }
        }
    }
    painter.fill_rect(vp.x, vp.y, vp.width, vp.height, canvas_bg);

    // 2. Paint normal, floated, inline, positioned & viewport-pinned fixed layers in CSS2.1 Appendix E stacking order
    let layout_ref = params.layout;
    paint_node_pass(painter, fonts, &mut params, &layout_ref.root, 1.0, false, 0.0);

    // 4. Paint `Ctrl+F` search match highlights
    let z = params.zoom;
    for (idx, m) in params.search_matches.iter().enumerate() {
        let sx = if m.is_fixed {
            vp.x + m.rect.x * z
        } else {
            vp.x + m.rect.x * z - params.scroll_x
        };
        let sy = if m.is_fixed {
            vp.y + m.rect.y * z
        } else {
            vp.y + m.rect.y * z - params.scroll_y
        };
        let col = if Some(idx) == params.active_match_idx {
            [249, 115, 22, 160]
        } else {
            [250, 204, 21, 130]
        };
        painter.fill_rounded_rect(
            sx,
            sy,
            m.rect.width * z,
            m.rect.height * z,
            [3.0; 4],
            col,
        );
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

fn has_fixed_descendant(ln: &LayoutNode) -> bool {
    ln.children
        .iter()
        .any(|c| c.is_fixed || has_fixed_descendant(c))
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

#[allow(clippy::too_many_arguments)]
fn paint_node_pass(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: &mut PaintWebpageParams<'_>,
    ln: &LayoutNode,
    inherited_opacity: f32,
    in_fixed_subtree: bool,
    extra_scroll_y: f32,
) {
    let entering_fixed = !in_fixed_subtree && ln.is_fixed;
    let in_fixed_subtree = in_fixed_subtree || ln.is_fixed;
    let base_extra_sy = if entering_fixed { 0.0 } else { extra_scroll_y };
    let opacity = (inherited_opacity * ln.style.opacity).clamp(0.0, 1.0);
    if opacity <= 0.002 {
        return;
    }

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

    // Fast vertical viewport culling for normal-flow nodes without `position: fixed` descendants
    let can_cull = ln.children.is_empty()
        || (ln.style.overflow_hidden && !has_fixed_descendant(ln));
    if can_cull && (sy + sh < vp.y - 64.0 || sy > vp.y + vp.height + 64.0) {
        return;
    }

    // CSS Positioned Layout §3: viewport-fixed subtrees escape ancestor `overflow: hidden` clips
    if entering_fixed {
        painter.push_viewport_clip(vp.x, vp.y, vp.width, vp.height);
    }

    let radii = [
        ln.style.border_radius[0] * z,
        ln.style.border_radius[1] * z,
        ln.style.border_radius[2] * z,
        ln.style.border_radius[3] * z,
    ];

    if !ln.style.visibility_hidden {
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

        // 2. Background color / gradient / image (skip duplicate root `<html>` solid bg & `background-clip: text`)
        let is_doc_root = params.doc.document_element() == ln.dom_node;
        if !is_doc_root
            && !ln.style.has_mask_image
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
        if !ln.style.background_clip_text
            && let Some(grad) = &ln.style.background_gradient
        {
            let stops: Vec<(f32, [u8; 4])> = grad
                .stops
                .iter()
                .map(|&(p, c)| (p, c.with_opacity(opacity).to_rgba_array()))
                .collect();
            painter.fill_linear_gradient_rounded(sx, sy, sw, sh, radii, grad.angle_deg, &stops);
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
        if let Some(bg_url) = &ln.style.background_image_url {
            if let Some(img) = params.images.get(bg_url) {
                // CSS Backgrounds & Borders §3.7: default `background-origin` is `padding-box`
                let bl = ln.style.border_left_width * z;
                let bt = ln.style.border_top_width * z;
                let br = ln.style.border_right_width * z;
                let bb_w = ln.style.border_bottom_width * z;
                let px = sx + bl;
                let py = sy + bt;
                let pw = (sw - bl - br).max(0.0);
                let ph = (sh - bt - bb_w).max(0.0);
                let iw = (img.width as f32) * z;
                let ih = (img.height as f32) * z;
                if pw > 0.0 && ph > 0.0 && iw > 0.0 && ih > 0.0 {
                    let (orig_x, orig_y, area_w, area_h) = if ln.style.background_fixed {
                        (vp.x, vp.y, vp.width, vp.height)
                    } else {
                        (px, py, pw, ph)
                    };
                    let (dw, dh) = if ln.style.background_size_fit {
                        (area_w, area_h)
                    } else {
                        (iw, ih)
                    };
                    let ix = match ln.style.background_pos_x {
                        ferrum_css::BgPos::Ratio(r) => orig_x + (area_w - dw) * r,
                        ferrum_css::BgPos::Px(p) => orig_x + p * z,
                    };
                    let iy = match ln.style.background_pos_y {
                        ferrum_css::BgPos::Ratio(r) => orig_y + (area_h - dh) * r,
                        ferrum_css::BgPos::Px(p) => orig_y + p * z,
                    };
                    painter.push_clip(px, py, pw, ph);
                    if ln.style.background_no_repeat || ln.style.background_size_fit {
                        painter.draw_image(ix, iy, dw, dh, radii, img, opacity);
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
                                    painter.draw_image(tx, ty, dw, dh, [0.0; 4], img, opacity);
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
            }
        }

        // 3. Replaced elements (`<canvas>`, `<img>`, `<svg>`, `<input>`, `<textarea>`, `<select>`)
        if let Some(dom_id) = ln.dom_node {
            paint_replaced_element(
                painter,
                fonts,
                params,
                dom_id,
                ln,
                in_fixed_subtree,
                base_extra_sy,
                radii,
                opacity,
            );
        }

        // 4. Borders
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

    let local_sy = ln
        .dom_node
        .and_then(|id| params.elem_scroll_y.and_then(|m| m.get(&id).copied()))
        .unwrap_or(0.0);
    let child_extra_sy = base_extra_sy + local_sy;

    if ln.style.overflow_hidden {
        painter.push_clip(sx, sy, sw, sh);
    }

    // 6. Paint inline text runs
    if !ln.style.visibility_hidden {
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

            if ry + rh < vp.y - 32.0 || ry > vp.y + vp.height + 32.0 {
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
                    .and_then(|g| g.stops.iter().find(|(_, c)| c.a > 0 && (c.r > 20 || c.g > 20 || c.b > 20)))
                    .or_else(|| grad_opt.and_then(|g| g.stops.first()))
                    .map(|(_, c)| c.with_opacity(opacity).to_rgba_array())
                    .unwrap_or([92, 62, 232, (255.0 * opacity).round() as u8])
            } else {
                run.style.color.with_opacity(opacity).to_rgba_array()
            };
            if let Some((sdx, sdy, scol)) = run.style.text_shadow {
                let sc = scol.with_opacity(opacity).to_rgba_array();
                painter.draw_text(
                    fonts,
                    rx + sdx * z,
                    base_y + sdy * z,
                    &run.text,
                    &run.style.font_family,
                    run.style.font_size * z,
                    run.style.font_weight,
                    run.style.italic,
                    run.style.letter_spacing * z,
                    sc,
                );
            }
            let drawn_w = painter.draw_text(
                fonts,
                rx,
                base_y,
                &run.text,
                &run.style.font_family,
                run.style.font_size * z,
                run.style.font_weight,
                run.style.italic,
                run.style.letter_spacing * z,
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

    // 7. Sort children by CSS2.1 Appendix E painting order:
    //    negative z-index -> normal blocks -> floats -> inline/inline-block -> z-index 0 positioned -> positive z-index
    if ln.children.len() <= 1 {
        for c in &ln.children {
            paint_node_pass(painter, fonts, params, c, opacity, in_fixed_subtree, child_extra_sy);
        }
    } else {
        let parent_supports_static_z = matches!(
            ln.style.display,
            Display::Flex | Display::InlineFlex | Display::Grid
        );
        let mut order: Vec<(i32, u8, usize)> = ln
            .children
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let is_pos = c.style.position != Position::Static;
                let z_applies = is_pos || parent_supports_static_z;
                let z_ord = if z_applies && c.style.has_z_index {
                    c.style.z_index
                } else {
                    effective_unscoped_pos_z(c, 0)
                };
                let layer: u8 = if z_applies && z_ord < 0 {
                    0
                } else if z_ord > 0 {
                    5
                } else if is_pos {
                    4
                } else if c.style.float != FloatMode::None {
                    2
                } else if matches!(
                    c.style.display,
                    Display::Inline | Display::InlineBlock | Display::InlineFlex
                ) || c.style.height == ferrum_css::LengthVal::Px(0.0) && !c.children.is_empty()
                {
                    3
                } else {
                    1
                };
                (z_ord, layer, i)
            })
            .collect();
        order.sort_by_key(|&(z_ord, layer, idx)| (z_ord, layer, idx));
        for (_, _, idx) in order {
            paint_node_pass(
                painter,
                fonts,
                params,
                &ln.children[idx],
                opacity,
                in_fixed_subtree,
                child_extra_sy,
            );
        }
    }

    // Subtle overlay scrollbar thumb for `overflow-y: auto | scroll` containers with overflowing content
    if ln.style.overflow_y_scrollable && sh > 36.0 && sw > 24.0 {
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

    if ln.style.overflow_hidden {
        painter.pop_clip();
    }
    if entering_fixed {
        painter.pop_clip();
    }
}

/// CSS2.1 Appendix E: a non-stacking-context container (`z-index: auto`) with
/// positive-`z-index` positioned/fixed descendants elevates above `z-index: auto` siblings
/// (e.g. Apple `.tile-content` containing `.tile-copy-wrapper { z-index: 2 }`, or Google
/// `.LSCOAf { height: 0; overflow: hidden }` containing fixed `.vUd4jb { z-index: 9997 }`).
/// Note: `overflow: hidden` alone does NOT establish a CSS stacking context!
fn effective_unscoped_pos_z(node: &LayoutNode, depth: usize) -> i32 {
    if depth > 6 {
        return 0;
    }
    if node.style.position != Position::Static && node.style.has_z_index {
        return node.style.z_index;
    }
    if node.style.opacity < 0.999
        || node.style.background_color.a > 0
        || node.style.background_image_url.is_some()
    {
        return 0;
    }
    let mut max_z = 0i32;
    for child in &node.children {
        let cz = effective_unscoped_pos_z(child, depth + 1);
        if cz > max_z {
            max_z = cz;
        }
    }
    max_z
}

#[allow(clippy::too_many_arguments)]
fn paint_replaced_element(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: &mut PaintWebpageParams<'_>,
    dom_id: NodeId,
    ln: &LayoutNode,
    in_fixed: bool,
    extra_scroll_y: f32,
    radii: [f32; 4],
    opacity: f32,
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

    match el.tag_name.as_str() {
        "canvas" => {
            if let Some(surf) = params.doc.canvas_surfaces.get(&dom_id) {
                painter.draw_rgba_buffer(
                    cx,
                    cy,
                    cw,
                    ch,
                    radii,
                    &surf.rgba,
                    surf.width,
                    surf.height,
                    opacity,
                );
            }
        }
        "object" => {
            let data = el.get_attr("data").unwrap_or("");
            if let Some(img) = params.images.get(data) {
                painter.draw_image(cx, cy, cw, ch, radii, img, opacity);
            }
        }
        "img" => {
            let src = el.get_attr("src").unwrap_or("");
            let img_opt = params.images.get(src).or_else(|| {
                el.get_attr("srcset")
                    .and_then(first_srcset_url)
                    .and_then(|u| params.images.get(u))
            });
            if let Some(img) = img_opt {
                let iw = img.width.max(1) as f32;
                let ih = img.height.max(1) as f32;
                match ln.style.object_fit {
                    ferrum_css::ObjectFit::Contain | ferrum_css::ObjectFit::ScaleDown if cw > 0.5 && ch > 0.5 => {
                        let mut scale = (cw / iw).min(ch / ih);
                        if ln.style.object_fit == ferrum_css::ObjectFit::ScaleDown {
                            scale = scale.min(z);
                        }
                        let dw = iw * scale;
                        let dh = ih * scale;
                        let dx = cx + (cw - dw) * 0.5;
                        let dy = cy + (ch - dh) * 0.5;
                        painter.push_clip(cx, cy, cw, ch);
                        painter.draw_image(dx, dy, dw, dh, radii, img, opacity);
                        painter.pop_clip();
                    }
                    ferrum_css::ObjectFit::Cover if cw > 0.5 && ch > 0.5 => {
                        let scale = (cw / iw).max(ch / ih);
                        let dw = iw * scale;
                        let dh = ih * scale;
                        let dx = cx + (cw - dw) * 0.5;
                        let dy = cy + (ch - dh) * 0.5;
                        painter.push_clip(cx, cy, cw, ch);
                        painter.draw_image(dx, dy, dw, dh, radii, img, opacity);
                        painter.pop_clip();
                    }
                    _ => {
                        painter.draw_image(cx, cy, cw, ch, radii, img, opacity);
                    }
                }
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
            if !params.svg_cache.contains_key(&key) {
                let xml = params.doc.outer_html(dom_id);
                if let Ok(img) = decode_svg_sized(
                    xml.as_bytes(),
                    Some(tw),
                    Some(th),
                    ln.style.color.to_rgba_array(),
                ) {
                    params.svg_cache.insert(key, img);
                }
            }
            if let Some(img) = params.svg_cache.get(&key) {
                painter.draw_image(cx, cy, cw, ch, radii, img, opacity);
            }
        }
        "input" => {
            let itype = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            match itype.as_str() {
                "checkbox" => {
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
                    if el.checked {
                        painter.fill_rounded_rect(bx, by, bw, bh, [4.0; 4], [37, 99, 235, 255]);
                        painter.stroke_svg_icon(
                            "M 5 12 L 10 17 L 19 7",
                            bx + 1.0,
                            by + 1.0,
                            bw - 2.0,
                            24.0,
                            2.0,
                            [255, 255, 255, 255],
                        );
                    }
                }
                "radio" => {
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
                    painter.stroke_rounded_border(
                        bx,
                        by,
                        bw,
                        bh,
                        [bw * 0.5; 4],
                        [1.5; 4],
                        [[148, 163, 184, 255]; 4],
                    );
                    if el.checked {
                        painter.fill_rounded_rect(
                            bx + bw * 0.25,
                            by + bh * 0.25,
                            bw * 0.5,
                            bh * 0.5,
                            [bw * 0.25; 4],
                            [37, 99, 235, 255],
                        );
                    }
                }
                "submit" | "button" | "reset" => {
                    let label = if !el.input_value.is_empty() {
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
                _ => {
                    painter.push_clip(cx, cy, cw, ch);
                    let fs = ln.style.font_size * z;
                    let (asc, desc) =
                        fonts.font_vertical_metrics(&ln.style.font_family, fs, 400, false);
                    let glyph_h = (asc + desc).max(fs);
                    let base_y = cy + ((ch - glyph_h) * 0.5).max(0.0) + asc;

                    let display_val = if itype == "password" {
                        "•".repeat(el.input_value.chars().count())
                    } else {
                        el.input_value.clone()
                    };
                    let caret_col = if ln.style.color.a > 20 {
                        let mut c = ln.style.color.with_opacity(opacity).to_rgba_array();
                        c[3] = c[3].max(230);
                        c
                    } else {
                        [37, 99, 235, 255]
                    };
                    let caret_w = (1.8 * z).max(1.5);
                    let caret_h = (fs * 1.15).max(12.0).min(ch.max(fs));
                    let caret_y = cy + ((ch - caret_h) * 0.5).max(0.0);

                    if !display_val.is_empty() {
                        let tw_est = fonts.measure_text(
                            &display_val,
                            &ln.style.font_family,
                            fs,
                            400,
                            false,
                            0.0,
                        );
                        let h_scroll = if params.focused_node == Some(dom_id)
                            && cw > 12.0
                            && tw_est > cw - 8.0
                        {
                            tw_est - (cw - 8.0)
                        } else {
                            0.0
                        };
                        let tw = painter.draw_text(
                            fonts,
                            cx + 2.0 - h_scroll,
                            base_y,
                            &display_val,
                            &ln.style.font_family,
                            fs,
                            400,
                            false,
                            0.0,
                            ln.style.color.with_opacity(opacity).to_rgba_array(),
                        );
                        if params.focused_node == Some(dom_id) && params.caret_visible {
                            painter.fill_rect(
                                cx + 2.5 + tw - h_scroll,
                                caret_y,
                                caret_w,
                                caret_h,
                                caret_col,
                            );
                        }
                    } else {
                        if let Some(ph) = el.get_attr("placeholder") {
                            let muted = CssColor::rgba(148, 163, 184, 230)
                                .with_opacity(opacity)
                                .to_rgba_array();
                            painter.draw_text(
                                fonts,
                                cx + 4.0,
                                base_y,
                                ph,
                                &ln.style.font_family,
                                fs,
                                400,
                                false,
                                0.0,
                                muted,
                            );
                        }
                        if params.focused_node == Some(dom_id) && params.caret_visible {
                            painter.fill_rect(cx + 1.0, caret_y, caret_w, caret_h, caret_col);
                        }
                    }
                    painter.pop_clip();
                }
            }
        }
        "textarea" => {
            painter.push_clip(cx, cy, cw, ch);
            let fs = ln.style.font_size * z;
            let lh = (ln.style.line_height * z).max(fs * 1.15);
            let (asc, desc) =
                fonts.font_vertical_metrics(&ln.style.font_family, fs, 400, false);
            let glyph_h = (asc + desc).max(fs);
            let top_pad = ((lh.min(ch) - glyph_h) * 0.5).max(0.0);
            let caret_col = if ln.style.color.a > 20 {
                let mut c = ln.style.color.with_opacity(opacity).to_rgba_array();
                c[3] = c[3].max(230);
                c
            } else {
                [37, 99, 235, 255]
            };
            let caret_w = (1.8 * z).max(1.5);
            let caret_h = glyph_h.max(12.0).min(ch.max(fs));

            if !el.input_value.is_empty() {
                let col = ln.style.color.with_opacity(opacity).to_rgba_array();
                let mut last_line_idx = 0usize;
                let mut last_line_w = 0.0f32;
                for (i, line) in el.input_value.split('\n').enumerate() {
                    let drawn_w = if !line.is_empty() {
                        painter.draw_text(
                            fonts,
                            cx + 2.0,
                            cy + (i as f32) * lh + top_pad + asc,
                            line,
                            &ln.style.font_family,
                            fs,
                            400,
                            false,
                            0.0,
                            col,
                        )
                    } else {
                        0.0
                    };
                    last_line_idx = i;
                    last_line_w = drawn_w;
                }
                if params.focused_node == Some(dom_id) && params.caret_visible {
                    let caret_y = cy
                        + (last_line_idx as f32) * lh
                        + ((lh.min(ch) - caret_h) * 0.5).max(0.0);
                    let caret_x =
                        (cx + 2.5 + last_line_w).min((cx + cw - caret_w - 1.0).max(cx + 1.0));
                    painter.fill_rect(caret_x, caret_y, caret_w, caret_h, caret_col);
                }
            } else {
                if let Some(ph) = el.get_attr("placeholder").filter(|s| !s.is_empty()) {
                    for (i, line) in ph.split('\n').enumerate() {
                        painter.draw_text(
                            fonts,
                            cx + 4.0,
                            cy + (i as f32) * lh + top_pad + asc,
                            line,
                            &ln.style.font_family,
                            fs,
                            400,
                            false,
                            0.0,
                            [148, 163, 184, 220],
                        );
                    }
                }
                if params.focused_node == Some(dom_id) && params.caret_visible {
                    let caret_y = cy + ((lh.min(ch) - caret_h) * 0.5).max(0.0);
                    painter.fill_rect(cx + 1.0, caret_y, caret_w, caret_h, caret_col);
                }
            }
            painter.pop_clip();
        }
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
    let vp_local_x = (screen_x - viewport_rect.x) / zoom.max(0.1);
    let vp_local_y = (screen_y - viewport_rect.y) / zoom.max(0.1);
    let page_x = (screen_x - viewport_rect.x + scroll_x) / zoom.max(0.1);
    let page_y = (screen_y - viewport_rect.y + scroll_y) / zoom.max(0.1);

    // 1. Test `position: fixed` subtrees first (they sit on top in viewport space)
    if let Some((nid, bb)) = hit_fixed_recursive(&layout.root, vp_local_x, vp_local_y, elem_scroll_y) {
        return Some(enrich_hit(doc, nid, vp_local_x - bb.x, vp_local_y - bb.y));
    }

    // 2. Test normal & positioned page flow in reverse paint order
    if let Some((nid, bb)) = hit_flow_recursive(&layout.root, page_x, page_y, false, elem_scroll_y) {
        return Some(enrich_hit(doc, nid, page_x - bb.x, page_y - bb.y));
    }

    None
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
    let vp_local_x = (screen_x - viewport_rect.x) / zoom.max(0.1);
    let vp_local_y = (screen_y - viewport_rect.y) / zoom.max(0.1);
    let page_x = (screen_x - viewport_rect.x + scroll_x) / zoom.max(0.1);
    let page_y = (screen_y - viewport_rect.y + scroll_y) / zoom.max(0.1);

    if let Some(res) =
        find_scrollable_fixed_recursive(&layout.root, vp_local_x, vp_local_y, elem_scroll_y)
    {
        return Some(res);
    }
    find_scrollable_flow_recursive(&layout.root, page_x, page_y, false, elem_scroll_y)
}

fn find_scrollable_fixed_recursive(
    ln: &LayoutNode,
    vx: f32,
    vy: f32,
    elem_scroll_y: Option<&HashMap<NodeId, f32>>,
) -> Option<(NodeId, f32)> {
    if ln.is_fixed {
        return find_scrollable_flow_recursive(ln, vx, vy, true, elem_scroll_y);
    }
    for c in ln.children.iter().rev() {
        if let Some(res) = find_scrollable_fixed_recursive(c, vx, vy, elem_scroll_y) {
            return Some(res);
        }
    }
    None
}

fn find_scrollable_flow_recursive(
    ln: &LayoutNode,
    px: f32,
    py: f32,
    allow_fixed: bool,
    elem_scroll_y: Option<&HashMap<NodeId, f32>>,
) -> Option<(NodeId, f32)> {
    if (ln.is_fixed && !allow_fixed) || ln.style.visibility_hidden {
        return None;
    }
    let bb = ln.dims.border_box();
    if ln.style.overflow_hidden && !bb.contains(px, py) {
        return None;
    }
    let local_sy = ln
        .dom_node
        .and_then(|id| elem_scroll_y.and_then(|m| m.get(&id).copied()))
        .unwrap_or(0.0);
    let child_py = py + local_sy;
    for c in ln.children.iter().rev() {
        if let Some(hit) = find_scrollable_flow_recursive(c, px, child_py, allow_fixed, elem_scroll_y) {
            return Some(hit);
        }
    }
    if ln.style.overflow_y_scrollable
        && bb.contains(px, py)
        && let Some(nid) = ln.dom_node
    {
        let max_s = (scrollable_content_bottom(ln) - bb.bottom()).max(0.0);
        if max_s > 1.0 {
            return Some((nid, max_s));
        }
    }
    None
}

fn hit_fixed_recursive(
    ln: &LayoutNode,
    vx: f32,
    vy: f32,
    elem_scroll_y: Option<&HashMap<NodeId, f32>>,
) -> Option<(NodeId, Rect)> {
    if ln.is_fixed {
        return hit_flow_recursive(ln, vx, vy, true, elem_scroll_y);
    }
    for c in ln.children.iter().rev() {
        if let Some(res) = hit_fixed_recursive(c, vx, vy, elem_scroll_y) {
            return Some(res);
        }
    }
    None
}

fn hit_flow_recursive(
    ln: &LayoutNode,
    px: f32,
    py: f32,
    allow_fixed: bool,
    elem_scroll_y: Option<&HashMap<NodeId, f32>>,
) -> Option<(NodeId, Rect)> {
    if ln.is_fixed && !allow_fixed {
        return None;
    }
    if ln.style.visibility_hidden {
        return None;
    }
    let bb = ln.dims.border_box();
    if ln.style.overflow_hidden && !bb.contains(px, py) {
        return None;
    }

    let local_sy = ln
        .dom_node
        .and_then(|id| elem_scroll_y.and_then(|m| m.get(&id).copied()))
        .unwrap_or(0.0);
    let child_py = py + local_sy;

    // Check children in reverse z-index / source order (CSS Flexbox §5.4 & Grid §5.4:
    // `z-index` also applies to static-positioned flex and grid items!)
    let parent_supports_static_z = matches!(
        ln.style.display,
        Display::Flex | Display::InlineFlex | Display::Grid
    );
    let mut order: Vec<(i32, usize)> = ln
        .children
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let z_applies = c.style.position != Position::Static || parent_supports_static_z;
            let z_ord = if z_applies && c.style.has_z_index {
                c.style.z_index
            } else {
                0
            };
            (z_ord, i)
        })
        .collect();
    order.sort_by_key(|&(z_ord, idx)| (z_ord, idx));

    for &(_, idx) in order.iter().rev() {
        if let Some(hit) = hit_flow_recursive(&ln.children[idx], px, child_py, allow_fixed, elem_scroll_y) {
            return Some(hit);
        }
    }

    if ln.style.pointer_events_none {
        return None;
    }

    // Check inline text runs (great for inline `<a href>` links!), ignoring anonymous `NodeId(0)` runs
    for run in ln.text_runs.iter().rev() {
        if run.style_node != NodeId(0) && run.rect.contains(px, child_py) {
            return Some((run.style_node, run.rect));
        }
    }

    if bb.contains(px, py) {
        if let Some(id) = ln.dom_node {
            return Some((id, bb));
        }
    }
    None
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
            if matches!(el.tag_name.as_str(), "input" | "textarea" | "select")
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
        link_href,
        link_node,
        form_input,
        cursor_pointer,
        offset_x,
        offset_y,
    }
}
