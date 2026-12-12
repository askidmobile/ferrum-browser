//! Scratch-built CSS Layout Engine, Display Painter, and Hit-Tester for Ferrum Browser.

pub mod box_model;
pub mod layout;
pub mod paint_and_hit;

pub use box_model::{
    Dimensions, EdgeSizes, LayoutNode, LayoutTree, Rect, SearchMatch, TextRun,
};
pub use layout::{build_layout_tree, LayoutContext};
pub use paint_and_hit::{hit_test_webpage, paint_webpage, HitResult, PaintWebpageParams};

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
}
