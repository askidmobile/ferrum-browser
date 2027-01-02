//! CSS-22 scrollbars: computed style/inheritance, classic gutter reservation,
//! `scrollbar-color` / `color-scheme` painting, RTL, WebKit pseudo-elements and
//! hit-testing against the client box.

use ferrum_css::style::{ColorScheme, ScrollbarGutter, ScrollbarWidth};
use ferrum_css::{
    compute_styles, parse_stylesheet, ComputedStyle, CssColor, InteractionState, MediaViewport,
};
use ferrum_html::{parse_html, Document, NodeId};
use ferrum_layout::{
    build_layout_tree, hit_test_webpage, paint_webpage, LayoutContext, LayoutTree, PaintWebpageParams,
    Rect, ScrollAxes,
};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;

struct Rendered {
    doc: Document,
    styles: HashMap<NodeId, ComputedStyle>,
    layout: LayoutTree,
    painter: Painter,
}

fn render_at(html: &str, width: f32, height: f32, viewport_dark: bool) -> Rendered {
    let doc = parse_html(html);
    let mut sheets = Vec::new();
    for nid in doc.descendants(doc.root()) {
        if let Some(el) = doc.as_element(nid)
            && el.tag_name == "style"
        {
            sheets.push(parse_stylesheet(&doc.text_content(nid)));
        }
    }
    let styles = compute_styles(
        &doc,
        &sheets,
        MediaViewport {
            width,
            height,
            dark_mode: viewport_dark,
            reduced_motion: false,
        },
        &InteractionState::default(),
    );
    let mut fonts = FontSystem::new();
    let images = HashMap::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        fonts: &mut fonts,
        images: &images,
        viewport_w: width,
        viewport_h: height,
    });
    let mut painter = Painter::new(width as u32, height as u32);
    let mut svg_cache = HashMap::new();
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            svg_cache: &mut svg_cache,
            frame_surfaces: None,
            viewport_rect: Rect {
                x: 0.,
                y: 0.,
                width,
                height,
            },
            scroll_x: 0.,
            scroll_y: 0.,
            zoom: 1.,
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
    Rendered {
        doc,
        styles,
        layout,
        painter,
    }
}

fn render(html: &str) -> Rendered {
    render_at(html, 160., 120., false)
}

fn rgb(p: &Painter, x: i32, y: i32) -> [u8; 3] {
    let [_, r, g, b] = p.pixels[y as usize * p.width as usize + x as usize].to_be_bytes();
    [r, g, b]
}

fn content_box(r: &Rendered, id: NodeId) -> Rect {
    let empty_x = HashMap::new();
    let empty_y = HashMap::new();
    let axes = ScrollAxes {
        x: &empty_x,
        y: &empty_y,
    };
    r.layout
        .client_boxes_for((0., 0.), &axes, &[id])
        .get(&id)
        .expect("client box")
        .content
}

fn id_of(r: &Rendered, name: &str) -> NodeId {
    r.doc.get_element_by_id(name).expect(name)
}

#[test]
fn scrollbar_properties_parse_validate_and_inherit_like_chrome() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="parent" style="scrollbar-color: rgb(255, 0, 0) rgb(0, 0, 255); scrollbar-width: thin; scrollbar-gutter: stable both-edges">
            <div id="child"><div id="grandchild"></div></div>
        </div>
        <div id="dark" style="color-scheme: dark"></div>
        <div id="both" style="color-scheme: light dark"></div>
        </body></html>"#,
    );
    let parent = &page.styles[&id_of(&page, "parent")];
    assert_eq!(
        parent.scrollbar_color,
        Some((CssColor::rgb(255, 0, 0), CssColor::rgb(0, 0, 255)))
    );
    assert_eq!(parent.scrollbar_width, ScrollbarWidth::Thin);
    assert_eq!(parent.scrollbar_gutter, ScrollbarGutter::BothEdges);
    // `scrollbar-color` and `color-scheme` inherit; `scrollbar-width` and
    // `scrollbar-gutter` do not.
    let child = &page.styles[&id_of(&page, "child")];
    assert_eq!(child.scrollbar_color, parent.scrollbar_color);
    assert_eq!(child.scrollbar_width, ScrollbarWidth::Auto);
    assert_eq!(child.scrollbar_gutter, ScrollbarGutter::Auto);
    let dark = &page.styles[&id_of(&page, "dark")];
    assert_eq!(dark.color_scheme, ColorScheme::Dark);
    assert!(dark.dark_color_scheme);
    let both = &page.styles[&id_of(&page, "both")];
    assert_eq!(both.color_scheme, ColorScheme::LightDark);
    assert!(!both.dark_color_scheme);
    let both_dark = render_at(
        "<!doctype html><div id='both' style='color-scheme: light dark'></div>",
        80.,
        40.,
        true,
    );
    assert!(both_dark.styles[&id_of(&both_dark, "both")].dark_color_scheme);

    assert!(ferrum_css::validate_property_value("scrollbar-color", "auto").is_some());
    assert!(
        ferrum_css::validate_property_value("scrollbar-color", "rgb(1, 2, 3) #00ff00").is_some()
    );
    assert!(ferrum_css::validate_property_value("scrollbar-color", "red").is_none());
    assert!(ferrum_css::validate_property_value("scrollbar-gutter", "stable both-edges").is_some());
    assert!(ferrum_css::validate_property_value("scrollbar-gutter", "both-edges").is_none());
    assert!(ferrum_css::is_supported_css_property("scrollbar-color"));
    assert!(ferrum_css::is_supported_css_property("scrollbar-gutter"));
}

#[test]
fn scrollbar_width_none_hides_thumb_and_keeps_scroll_range() {
    let html = |width| {
        format!(
            r#"<!doctype html><html><body style="margin:0">
            <div id="port" style="width:100px;height:60px;overflow-y:scroll;scrollbar-width:{width};background:rgb(238,238,255)">
                <div style="height:300px"></div>
            </div></body></html>"#
        )
    };
    let auto = render(&html("auto"));
    let none = render(&html("none"));
    let bg = [238, 238, 255];
    assert_ne!(rgb(&auto.painter, 95, 10), bg, "default overlay thumb paints");
    assert_eq!(rgb(&none.painter, 95, 10), bg, "scrollbar-width:none hides the thumb");
    let none_port = id_of(&none, "port");
    let limits = none
        .layout
        .node_wheel_scroll_limits(none_port)
        .expect("scroll limits");
    assert!(limits.1 >= 200., "hidden scrollbar must not remove scrolling: {limits:?}");
}

#[test]
fn scrollbar_thin_overlay_uses_narrower_thumb() {
    let html = |width| {
        format!(
            r#"<!doctype html><html><body style="margin:0">
            <div id="port" style="width:100px;height:60px;overflow-y:scroll;scrollbar-width:{width};background:rgb(238,238,255)">
                <div style="height:300px"></div>
            </div></body></html>"#
        )
    };
    let auto = render(&html("auto"));
    let thin = render(&html("thin"));
    let bg = [238, 238, 255];
    // 5 px overlay thumb occupies x=92..97; thin 3 px occupies x=94..97.
    assert_ne!(rgb(&auto.painter, 92, 10), bg);
    assert_eq!(rgb(&thin.painter, 92, 10), bg);
    assert_ne!(rgb(&thin.painter, 95, 10), bg);
    assert_eq!(
        thin.styles[&id_of(&thin, "port")].scrollbar_width,
        ScrollbarWidth::Thin
    );
}

#[test]
fn classic_gutter_reserves_client_width_and_paints_thumb_and_track() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" style="width:120px;height:80px;overflow-y:scroll;scrollbar-gutter:stable;
             scrollbar-color: rgb(255, 0, 0) rgb(0, 0, 255);background:rgb(238,238,255)">
            <div id="row" style="width:100%;height:400px"></div>
        </div>
        </body></html>"#,
    );
    let port = id_of(&page, "port");
    let row = id_of(&page, "row");
    let box_port = content_box(&page, port);
    assert!((box_port.width - 105.).abs() < 0.01, "client content width 105, got {}", box_port.width);
    assert!((content_box(&page, row).width - 105.).abs() < 0.01);
    // Border box keeps the declared 120 px; the 15 px strip is outside the padding box.
    assert!((page.layout.node_bounds[&port].width - 120.).abs() < 0.01);
    // 15 px gutter at x=105..120: track blue, thumb red at the top.
    assert_eq!(rgb(&page.painter, 112, 60), [0, 0, 255]);
    assert_eq!(rgb(&page.painter, 112, 10), [255, 0, 0]);
    assert_eq!(rgb(&page.painter, 5, 10), [238, 238, 255]);
}

#[test]
fn classic_both_axes_paint_horizontal_vertical_and_corner() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" style="width:120px;height:80px;overflow:scroll;scrollbar-gutter:stable;
             scrollbar-color: rgb(255, 0, 0) rgb(0, 0, 255);background:rgb(238,238,255)">
            <div style="width:300px;height:400px"></div>
        </div>
        </body></html>"#,
    );
    let port = id_of(&page, "port");
    let client = content_box(&page, port);
    assert!((client.width - 105.).abs() < 0.01, "{}", client.width);
    assert!((client.height - 65.).abs() < 0.01, "{}", client.height);
    assert_eq!(rgb(&page.painter, 112, 10), [255, 0, 0], "vertical thumb");
    assert_eq!(rgb(&page.painter, 112, 60), [0, 0, 255], "vertical track");
    assert_eq!(rgb(&page.painter, 20, 70), [255, 0, 0], "horizontal thumb");
    assert_eq!(rgb(&page.painter, 70, 70), [0, 0, 255], "horizontal track");
    assert_eq!(rgb(&page.painter, 112, 70), [0, 0, 255], "corner painted");
}

#[test]
fn webkit_scrollbar_pseudos_style_thickness_thumb_track_and_corner() {
    let page = render(
        r#"<!doctype html><html><head><style>
        #ws::-webkit-scrollbar { width: 20px; height: 20px; }
        #ws::-webkit-scrollbar-thumb { background: #123456; }
        #ws::-webkit-scrollbar-track { background: #abcdef; }
        #ws::-webkit-scrollbar-corner { background: #00ff00; }
        </style></head><body style="margin:0">
        <div id="ws" style="width:120px;height:80px;overflow:scroll;background:rgb(238,238,255)">
            <div style="width:300px;height:400px"></div>
        </div>
        </body></html>"#,
    );
    let ws = id_of(&page, "ws");
    let style = &page.styles[&ws];
    assert_eq!(style.webkit_scrollbar.width, Some(20.));
    assert_eq!(style.webkit_scrollbar.height, Some(20.));
    assert_eq!(style.webkit_scrollbar.thumb_color, Some(CssColor::rgb(0x12, 0x34, 0x56)));
    assert_eq!(style.webkit_scrollbar.track_color, Some(CssColor::rgb(0xab, 0xcd, 0xef)));
    assert_eq!(style.webkit_scrollbar.corner_color, Some(CssColor::rgb(0, 0xff, 0)));
    let client = content_box(&page, ws);
    assert!((client.width - 100.).abs() < 0.01, "{}", client.width);
    assert!((client.height - 60.).abs() < 0.01, "{}", client.height);
    assert_eq!(rgb(&page.painter, 110, 10), [0x12, 0x34, 0x56], "thumb");
    assert_eq!(rgb(&page.painter, 110, 45), [0xab, 0xcd, 0xef], "track");
    assert_eq!(rgb(&page.painter, 110, 70), [0, 0xff, 0], "corner");
    assert_eq!(rgb(&page.painter, 10, 70), [0x12, 0x34, 0x56], "horizontal thumb");
}

#[test]
fn scrollbar_gutter_stable_both_edges_and_hidden_reserve_space() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="both" style="width:120px;height:40px;overflow-y:auto;scrollbar-gutter:stable both-edges;background:rgb(238,238,255)">
            <div id="both_row" style="width:100%;height:10px;background:red"></div>
        </div>
        <div id="hidden" style="width:120px;height:40px;overflow:hidden;scrollbar-gutter:stable;background:rgb(238,238,255)">
            <div id="hidden_row" style="width:100%;height:10px"></div>
        </div>
        </body></html>"#,
    );
    let both = id_of(&page, "both");
    let both_box = content_box(&page, both);
    assert!((both_box.width - 90.).abs() < 0.01, "both-edges content 90: {}", both_box.width);
    assert!((both_box.x - 15.).abs() < 0.01, "content starts after left gutter: {}", both_box.x);
    assert!((content_box(&page, id_of(&page, "both_row")).width - 90.).abs() < 0.01);
    // No overflow -> no scrollbar painted, only the empty gutters.
    assert_eq!(rgb(&page.painter, 5, 10), [238, 238, 255]);
    assert_eq!(rgb(&page.painter, 112, 10), [238, 238, 255]);
    assert_eq!(rgb(&page.painter, 60, 5), [255, 0, 0]);
    let hidden = id_of(&page, "hidden");
    let hidden_box = content_box(&page, hidden);
    assert!((hidden_box.width - 105.).abs() < 0.01, "overflow:hidden + stable reserves: {}", hidden_box.width);
}

#[test]
fn scrollbar_color_inherits_and_color_scheme_selects_palette() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="parent" style="scrollbar-color: rgb(255, 0, 0) rgb(0, 0, 255)">
            <div id="child" style="width:120px;height:80px;overflow-y:scroll;scrollbar-gutter:stable;background:rgb(238,238,255)">
                <div style="height:400px"></div>
            </div>
        </div>
        </body></html>"#,
    );
    assert_eq!(rgb(&page.painter, 112, 10), [255, 0, 0]);
    assert_eq!(rgb(&page.painter, 112, 60), [0, 0, 255]);

    let dark = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" style="width:120px;height:80px;overflow-y:scroll;scrollbar-gutter:stable;
             color-scheme:dark;background:black">
            <div style="height:400px"></div>
        </div></body></html>"#,
    );
    let port = id_of(&dark, "port");
    assert!(dark.styles[&port].dark_color_scheme);
    assert_eq!(dark.styles[&port].color_scheme, ColorScheme::Dark);
    assert_eq!(rgb(&dark.painter, 112, 10), [159, 159, 159], "dark thumb");
    assert_eq!(rgb(&dark.painter, 112, 60), [44, 44, 44], "dark track");

    let light = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" style="width:120px;height:80px;overflow-y:scroll;scrollbar-gutter:stable;
             color-scheme:light;background:black">
            <div style="height:400px"></div>
        </div></body></html>"#,
    );
    assert_eq!(rgb(&light.painter, 112, 10), [139, 139, 139], "light thumb");
    assert_eq!(rgb(&light.painter, 112, 60), [252, 252, 252], "light track");
}

#[test]
fn rtl_classic_scrollbar_sits_on_the_left_and_shifts_content() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" dir="rtl" style="width:120px;height:80px;overflow-y:scroll;scrollbar-gutter:stable;
             scrollbar-color: rgb(255, 0, 0) rgb(0, 0, 255);background:rgb(238,238,255)">
            <div style="height:400px"></div>
        </div>
        </body></html>"#,
    );
    let port = id_of(&page, "port");
    let client = content_box(&page, port);
    assert!((client.width - 105.).abs() < 0.01, "{}", client.width);
    assert!((client.x - 15.).abs() < 0.01, "content shifted right of left strip: {}", client.x);
    assert_eq!(rgb(&page.painter, 7, 10), [255, 0, 0], "left thumb");
    assert_eq!(rgb(&page.painter, 7, 60), [0, 0, 255], "left track");
    assert_eq!(rgb(&page.painter, 112, 30), [238, 238, 255], "right side is content");
}

#[test]
fn hit_testing_respects_the_reserved_scrollbar_strip() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" style="width:120px;height:80px;overflow-y:scroll;scrollbar-gutter:stable;background:rgb(238,238,255)">
            <div id="row" style="width:100%;height:400px;background:rgb(10,20,30)"></div>
        </div>
        </body></html>"#,
    );
    let port = id_of(&page, "port");
    let row = id_of(&page, "row");
    let vp = Rect {
        x: 0.,
        y: 0.,
        width: 160.,
        height: 120.,
    };
    let inside = hit_test_webpage(&page.doc, &page.layout, vp, 50., 20., 0., 0., 1.)
        .expect("content hit");
    assert_eq!(inside.node, row);
    let strip = hit_test_webpage(&page.doc, &page.layout, vp, 112., 20., 0., 0., 1.)
        .expect("scrollbar strip hit");
    assert_eq!(strip.node, port, "content is clipped before the reserved scrollbar strip");
}

#[test]
fn horizontal_auto_scrollbar_paints_with_stable_vertical_gutter() {
    let page = render(
        r#"<!doctype html><html><body style="margin:0">
        <div id="port" style="width:120px;height:80px;overflow-x:auto;overflow-y:auto;scrollbar-gutter:stable;
             scrollbar-color: rgb(255, 0, 0) rgb(0, 0, 255);background:rgb(238,238,255)">
            <div style="width:400px;height:40px"></div>
        </div>
        </body></html>"#,
    );
    let port = id_of(&page, "port");
    let client = content_box(&page, port);
    assert!((client.width - 105.).abs() < 0.01, "vertical gutter reserved: {}", client.width);
    assert!((client.height - 80.).abs() < 0.01, "no classic bottom strip: {}", client.height);
    // Horizontal auto scrollbar falls back to an overlay strip at y = 72..77
    // inside the padding box without painting into the reserved vertical gutter.
    assert_eq!(rgb(&page.painter, 15, 74), [255, 0, 0], "horizontal overlay thumb");
    assert_ne!(rgb(&page.painter, 112, 74), [255, 0, 0], "gutter must stay clear of horizontal thumb");
}
