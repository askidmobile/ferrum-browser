//! Scratch-built CSS Layout Engine, Display Painter, and Hit-Tester for Ferrum Browser.

pub mod box_model;
pub mod layout;
pub mod paint_and_hit;

pub use box_model::{
    Dimensions, EdgeSizes, LayoutNode, LayoutTree, Rect, SearchMatch, TextRun,
};
pub use layout::{build_layout_tree, LayoutContext};
pub use paint_and_hit::{
    find_scrollable_container_at, hit_test_webpage, hit_test_webpage_scrolled, paint_webpage,
    HitResult, PaintWebpageParams,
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
                doc: &doc,
                layout: &tree,
                styles: &styles,
                images: &images,
                svg_cache: &mut svg_cache,
                viewport_rect: vp,
                scroll_x: 0.0,
                scroll_y: 0.0,
                zoom: 1.0,
                focused_node: None,
                caret_visible: false,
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
}
