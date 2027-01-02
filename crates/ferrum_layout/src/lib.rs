//! Scratch-built CSS Layout Engine, Display Painter, and Hit-Tester for Ferrum Browser.

pub mod box_model;
mod content_editable;
mod controls;
mod effects;
mod media;
mod leading;
pub use leading::{resolve_line_heights, resolve_line_heights_cached};
pub use media::MediaAction;
mod responsive;
mod replaced;
mod scroll_snap;
pub use responsive::select_image_source;
mod stacking;
pub use stacking::ClientBox;
mod find;
mod flex;
pub use controls::{
    indeterminate_progress_paints_animation, measure_text_control, paint_select_popup,
    range_fraction_at_point, range_hit_at_point, select_popup_geometry,
    select_popup_geometry_for_anchor, select_popup_hit_item, text_control_offset, SelectPopup,
    SelectPopupEntry, SelectPopupGeometry,
};
pub use content_editable::{
    ContentEditableGeometry, content_editable_caret_color, content_editable_caret_rect,
    content_editable_caret_rect_at, content_editable_offset, content_editable_vertical_step,
};
pub mod layout;
pub mod paint_and_hit;

pub use box_model::{
    LayoutFingerprint,

    Dimensions, EdgeSizes, ElementScroll, LayoutNode, LayoutTree, PseudoOrigin, Rect, ScrollAxes,
    ScrollExtent, SearchMatch, TextRun,
};
pub use layout::{
    apply_update, build_layout_tree, compute_fingerprint, is_paint_only_change,
    is_paint_or_layer_only_change, layout_root_dom, plan_update, update_layout_tree,
    InnerScrollBlitSpec, LayoutContext, ScrollBlitFixedPlan, UpdatePlan,
};
pub use paint_and_hit::{
    find_scrollable_container_at, hit_test_webpage, hit_test_webpage_scrolled,
    hit_test_webpage_styled, paint_dirty_rects_with_sprites, paint_webpage, paint_webpage_clipped,
    paint_webpage_filtered, with_paint_skip_nodes, HitResult, PaintWebpageParams, SvgCacheKey,
    paint_plane,
};

/// Extracts the first candidate URL from an HTML `srcset` attribute (handling `data:` URIs safely).
pub fn first_srcset_url(srcset: &str) -> Option<&str> {
    let s = srcset.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with("data:") {
        return s.split_whitespace().next();
    }
    s.split(',')
        .next()
        .and_then(|entry| entry.split_whitespace().next())
        .filter(|u| !u.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_css::{compute_styles, parse_stylesheet, InteractionState, MediaViewport};
    use ferrum_html::parse_html;
    use ferrum_render::FontSystem;
    use std::collections::HashMap;

    #[test]
    fn constrained_grid_contains_percent_height_items_and_respects_auto_margins() {
        let doc = parse_html(r#"<body style="margin:0"><main style="height:900px">
            <div id="grid" style="display:grid;height:calc(100% - 300px);max-height:290px">
              <div id="cell" style="grid-area:1/1;height:100%;max-height:230px;margin-top:auto">
                <div id="spacer" style="height:100%"></div>
              </div>
            </div><div id="next" style="height:30px"></div>
            <section style="height:50%;display:flex;flex-direction:column;justify-content:flex-end">
               <div id="end" style="height:30px"></div>
            </section></main></body>"#);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport { width: 1400.0, height: 1000.0, ..MediaViewport::default() },
            &InteractionState::default(),
        );
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut FontSystem::new(),
            images: &HashMap::new(),
            viewport_w: 1400.0,
            viewport_h: 1000.0,
        });
        let rect = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(rect("grid").height, 290.0);
        assert_eq!(rect("cell").y - rect("grid").y, 60.0);
        assert_eq!(rect("spacer").height, 230.0);
        assert_eq!(rect("spacer").bottom(), rect("next").y);
        assert_eq!(rect("end").bottom(), rect("next").bottom() + 450.0);
    }

    #[test]
    fn test_flexbox_grid_table_and_hit_test() {
        let html = r#"
        <html><body>
            <div id="row" style="display: flex; gap: 20px; width: 420px;">
                <div id="left" style="flex: 1; height: 50px; background: #3b82f6;">A</div>
                <div id="right" style="flex: 1; height: 50px; background: #10b981;">
                    <a id="lnk" href="https://example.com">Click Here</a>
                </div>
            </div>
            <div id="grid" style="display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; width: 320px;">
                <div style="height: 30px;">1</div>
                <div style="height: 30px;">2</div>
                <div style="height: 30px;">3</div>
            </div>
            <table><tr><td>Cell1</td><td>Cell2</td></tr></table>
        </body></html>"#;

        let doc = parse_html(html);
        let sheet = parse_stylesheet("");
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 800.0,
                height: 600.0,
                dark_mode: false,
                reduced_motion: false,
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
            viewport_w: 800.0,
            viewport_h: 600.0,
        });

        let left_id = doc.get_element_by_id("left").unwrap();
        let right_id = doc.get_element_by_id("right").unwrap();
        let l_rect = tree.node_bounds[&left_id];
        let r_rect = tree.node_bounds[&right_id];
        assert!((l_rect.width - 200.0).abs() < 1.0);
        assert!((r_rect.width - 200.0).abs() < 1.0);
        assert!(r_rect.x > l_rect.x + 210.0);

        let lnk_id = doc.get_element_by_id("lnk").unwrap();
        let lnk_rect = tree.node_bounds[&lnk_id];
        let hit = hit_test_webpage(
            &doc,
            &tree,
            Rect {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            lnk_rect.x + 4.0,
            lnk_rect.y + 4.0,
            0.0,
            0.0,
            1.0,
        )
        .expect("Should hit link");
        assert_eq!(hit.link_href.as_deref(), Some("https://example.com"));
        assert!(hit.cursor_pointer);
    }

    #[test]
    fn test_fixed_escapes_overflow_hidden_and_inner_scroll_hit_test() {
        let html = r#"
        <html><body style="margin:0;overflow:hidden;">
            <div style="height:0;overflow:hidden;">
                <div id="modal" style="position:fixed;top:0;left:0;right:0;bottom:0;overflow-y:auto;background:#112233;">
                    <div style="height:500px;">Spacer</div>
                    <button id="okbtn" style="display:inline-flex;width:160px;height:40px;align-items:center;justify-content:center;">Accept All</button>
                </div>
            </div>
        </body></html>"#;

        let doc = parse_html(html);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 600.0,
                height: 400.0,
                dark_mode: false,
                reduced_motion: false,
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
            viewport_w: 600.0,
            viewport_h: 400.0,
        });

        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 400.0,
        };

        // 1. Fixed element inside `height:0; overflow:hidden` ancestor must paint visibly!
        let mut painter = ferrum_render::Painter::new(600, 400);
        let mut svg_cache = HashMap::new();
        paint_webpage(
            &mut painter,
            &mut fonts,
            PaintWebpageParams {
                frame_surfaces: None,
                doc: &doc,
                layout: &tree,
                styles: &styles,
                images: &images,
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
        let center_px = painter.pixels[200 * 600 + 300];
        let r = (center_px >> 16) & 0xFF;
        let g = (center_px >> 8) & 0xFF;
        let b = center_px & 0xFF;
        assert_eq!((r, g, b), (0x11, 0x22, 0x33), "position:fixed must escape ancestor height:0 overflow:hidden");

        // 2. Scrollable fixed modal must be discoverable and shift hit-testing onto the inline-flex button!
        let modal_id = doc.get_element_by_id("modal").unwrap();
        let btn_id = doc.get_element_by_id("okbtn").unwrap();
        let (found_cid, max_scroll) =
            find_scrollable_container_at(&tree, vp, 100.0, 100.0, 0.0, 0.0, 1.0, None)
                .expect("Should find scrollable fixed modal");
        assert_eq!(found_cid, modal_id);
        assert!(max_scroll >= 100.0, "expected max_scroll >= 100, got {max_scroll}");

        let btn_rect = tree.node_bounds[&btn_id];
        let mut elem_scroll = HashMap::new();
        elem_scroll.insert(modal_id, max_scroll);
        let hit = hit_test_webpage_scrolled(
            &doc,
            &tree,
            vp,
            btn_rect.x + btn_rect.width * 0.5,
            (btn_rect.y - max_scroll) + btn_rect.height * 0.5,
            0.0,
            0.0,
            1.0,
            Some(&elem_scroll),
        )
        .expect("Should hit scrolled flex button");
        assert_eq!(hit.node, btn_id, "Clicking flex text run must hit button, not NodeId(0)");
    }

    #[test]
    fn test_input_image_multilayer_bg_appearance_none_and_centered_auto_grid() {
        let html = r#"<!doctype html><html><head><style>
            * { box-sizing: border-box; }
            body { margin: 0; padding: 0; background: #ffffff; }
            .center-flex { display: flex; flex-direction: column; align-items: center; width: 300px; }
            .auto-grid { display: grid; grid-template-columns: repeat(3, 60px); grid-template-rows: 60px; gap: 6px; }
            .auto-tile { background-color: #22c55e; }
            .multi {
                width: 60px; height: 60px;
                background-image: url('/top.png'), url('/bot.png');
                background-size: 20px 20px, cover;
                background-position: center, center;
                background-repeat: no-repeat, no-repeat;
            }
            .chk {
                appearance: none;
                width: 40px; height: 40px; margin: 0; border: 0;
                background-image: url('/bot.png'); background-size: cover;
            }
            .pseudo-host::before {
                content: "";
                display: inline-block;
                width: 24px;
                height: 24px;
                background-color: #10b981;
            }
        </style></head><body>
            <div class="center-flex">
                <div id="grid" class="auto-grid">
                    <div class="auto-tile"></div>
                    <div class="auto-tile"></div>
                    <div class="auto-tile"></div>
                </div>
            </div>
            <input id="imgbtn" type="image" src="/bot.png" style="width:40px;height:40px;display:block;">
            <input id="chk" type="checkbox" class="chk" checked>
            <div id="multi" class="multi"></div>
            <div id="ph" class="pseudo-host"></div>
        </body></html>"#;
        let mut doc = parse_html(html);
        // Ensure checked state is reflected on the checkbox element
        let chk_id = doc.get_element_by_id("chk").unwrap();
        if let Some(el) = doc.as_element_mut(chk_id) {
            el.checked = true;
        }
        let css = doc.text_content(doc.get_elements_by_tag_name(doc.root(), "style")[0]);
        let sheet = parse_stylesheet(&css);
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport { width: 400.0, height: 400.0, dark_mode: false, reduced_motion: false },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let mut images = HashMap::new();
        let mut bot = ferrum_image::RgbaImage::new(4, 4);
        let mut top = ferrum_image::RgbaImage::new(4, 4);
        for y in 0..4 {
            for x in 0..4 {
                bot.set_pixel(x, y, [0xE1, 0x1D, 0x48, 0xFF]); // vivid rose-red
                top.set_pixel(x, y, [0x25, 0x63, 0xEB, 0xFF]); // vivid blue
            }
        }
        images.insert("/bot.png".into(), ferrum_image::ImageResource::from(bot));
        images.insert("/top.png".into(), ferrum_image::ImageResource::from(top));

        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.0,
            viewport_h: 400.0,
        });

        // 1. Centered width:auto CSS Grid must measure 3*60 + 2*6 = 192px and center at x = (300-192)/2 = 54px!
        let grid_rect = tree.node_bounds[&doc.get_element_by_id("grid").unwrap()];
        assert!((grid_rect.width - 192.0).abs() < 1.0, "grid width should be 192, got {}", grid_rect.width);
        assert!((grid_rect.x - 54.0).abs() < 1.0, "grid x should be centered at 54, got {}", grid_rect.x);

        let mut painter = ferrum_render::Painter::new(400, 400);
        let mut svg_cache = HashMap::new();
        paint_webpage(
            &mut painter,
            &mut fonts,
            PaintWebpageParams {
                frame_surfaces: None,
                doc: &doc,
                layout: &tree,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                viewport_rect: Rect { x: 0.0, y: 0.0, width: 400.0, height: 400.0 },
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

        let sample = |r: Rect, dx: f32, dy: f32| -> (u8, u8, u8) {
            let x = (r.x + dx).round() as usize;
            let y = (r.y + dy).round() as usize;
            let px = painter.pixels[y * 400 + x];
            (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
        };

        // 2. <input type="image"> paints rose-red image, not blank white
        let imgbtn_rect = tree.node_bounds[&doc.get_element_by_id("imgbtn").unwrap()];
        assert_eq!(sample(imgbtn_rect, 20.0, 20.0), (0xE1, 0x1D, 0x48));

        // 3. Checked appearance:none checkbox paints its rose-red background-image, not native blue checkmark
        let chk_rect = tree.node_bounds[&chk_id];
        assert_eq!(sample(chk_rect, 20.0, 20.0), (0xE1, 0x1D, 0x48));

        // 4. Multi-layer background-image: edge shows bottom rose-red cover, center shows top blue 20x20
        let multi_rect = tree.node_bounds[&doc.get_element_by_id("multi").unwrap()];
        assert_eq!(sample(multi_rect, 5.0, 5.0), (0xE1, 0x1D, 0x48));
        assert_eq!(sample(multi_rect, 30.0, 30.0), (0x25, 0x63, 0xEB));

        // 5. Empty-content inline-block ::before pseudo-element renders emerald box
        let ph_rect = tree.node_bounds[&doc.get_element_by_id("ph").unwrap()];
        assert_eq!(sample(ph_rect, 10.0, 10.0), (0x10, 0xB9, 0x81));
    }

    #[test]
    fn placement_cache_node_viewport_rect_and_clipped_paint_match_full_paint() {
        let doc = parse_html(
            r#"<body style="margin:0;background:#ffffff">
                <div id="fixed" style="position:fixed;top:0;left:0;width:400px;height:30px;background:#1e293b"></div>
                <div style="height:200px">
                    <div id="sticky" style="position:sticky;top:30px;height:20px;background:#3b82f6"></div>
                </div>
                <div id="target" style="margin-top:40px;margin-left:20px;width:120px;height:80px;background:#e11d48"></div>
                <div id="filtered_wrap" style="filter:blur(2px)">
                    <div id="filtered" style="width:60px;height:40px;background:#10b981"></div>
                </div>
                <div id="far" style="margin-top:900px;width:100px;height:50px;background:#f59e0b"></div>
            </body>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 400.0,
                height: 300.0,
                ..MediaViewport::default()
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
            viewport_w: 400.0,
            viewport_h: 300.0,
        });
        let offsets = HashMap::new();
        let target_id = doc.get_element_by_id("target").unwrap();
        let filtered_id = doc.get_element_by_id("filtered").unwrap();
        let far_id = doc.get_element_by_id("far").unwrap();
        let sticky_id = doc.get_element_by_id("sticky").unwrap();

        // Repeated calls with same scroll hit placement cache; new scroll recomputes sticky accurately.
        let boxes0 = tree.client_boxes((0.0, 0.0), &offsets);
        let boxes0_again = tree.client_boxes((0.0, 0.0), &offsets);
        assert_eq!(boxes0[&sticky_id].bounds.y, boxes0_again[&sticky_id].bounds.y);
        let boxes_scrolled = tree.client_boxes((0.0, 60.0), &offsets);
        assert!((boxes_scrolled[&sticky_id].bounds.y - 30.0).abs() < 1.0);

        // node_viewport_rect: visible target, filtered returns None, off-screen returns empty Some.
        let target_vr = tree.node_viewport_rect(target_id, 0.0, 60.0, None).unwrap();
        assert!(target_vr.width > 120.0 && target_vr.height > 80.0);
        assert!(tree.node_viewport_rect(filtered_id, 0.0, 0.0, None).is_none());
        let far_vr = tree.node_viewport_rect(far_id, 0.0, 0.0, None).unwrap();
        assert_eq!(far_vr.width, 0.0);
        assert_eq!(far_vr.height, 0.0);

        // Clipped repaint on a sentinel-filled buffer matches full repaint inside dirty_rect
        // and leaves every pixel outside dirty_rect untouched.
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut full_painter = ferrum_render::Painter::new(400, 300);
        let mut svg_cache = HashMap::new();
        paint_webpage(
            &mut full_painter,
            &mut fonts,
            PaintWebpageParams {
                frame_surfaces: None,
                doc: &doc,
                layout: &tree,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                viewport_rect: vp,
                scroll_x: 0.0,
                scroll_y: 60.0,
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
        let sentinel = 0xFF12_3456u32;
        let mut clipped_painter = ferrum_render::Painter::new(400, 300);
        clipped_painter.pixels.fill(sentinel);
        let dirty = Rect { x: 16.0, y: 176.0, width: 128.0, height: 88.0 };
        paint_webpage_clipped(
            &mut clipped_painter,
            &mut fonts,
            PaintWebpageParams {
                frame_surfaces: None,
                doc: &doc,
                layout: &tree,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                viewport_rect: vp,
                scroll_x: 0.0,
                scroll_y: 60.0,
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
            Some(dirty),
        );
        for py in 0..300usize {
            for px in 0..400usize {
                let inside = px >= 16 && px < 144 && py >= 176 && py < 264;
                if inside {
                    assert_eq!(
                        clipped_painter.pixels[py * 400 + px],
                        full_painter.pixels[py * 400 + px],
                        "mismatch inside dirty rect at ({px},{py})"
                    );
                } else {
                    assert_eq!(
                        clipped_painter.pixels[py * 400 + px],
                        sentinel,
                        "outside dirty rect modified at ({px},{py})"
                    );
                }
            }
        }
    }
}
