use ferrum_css::{CssColor, InteractionState, MediaViewport, compute_styles, parse_stylesheet};
use ferrum_html::parse_html;
use ferrum_image::{ImageResource, RgbaImage};
use ferrum_layout::{LayoutContext, PaintWebpageParams, Rect, build_layout_tree, paint_webpage};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;

const RED: u32 = 0xffff0000;
const WHITE: u32 = 0xffffffff;

fn paint(declarations: &str) -> impl Fn(usize, usize) -> u32 + use<> {
    let doc = parse_html("<!doctype html><body><div></div>");
    let css = format!("body{{margin:0}} div{{{declarations}}}");
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(&css)],
        MediaViewport {
            width: 128.,
            height: 96.,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let mut bitmap = RgbaImage::new(4, 2);
    for p in bitmap.data.chunks_exact_mut(4) {
        p.copy_from_slice(&[255, 0, 0, 255]);
    }
    let images = HashMap::from([("tile.png".into(), ImageResource::from(bitmap))]);
    let mut fonts = FontSystem::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        images: &images,
        fonts: &mut fonts,
        viewport_w: 128.,
        viewport_h: 96.,
    });
    let mut painter = Painter::new(128, 96);
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut HashMap::new(),
            viewport_rect: Rect {
                x: 0.,
                y: 0.,
                width: 128.,
                height: 96.,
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
    move |x, y| painter.pixels[y * 128 + x]
}

#[test]
fn cover_can_extend_from_zero_height_content_into_padding() {
    let at = paint(
        "width:40px;height:0;padding:5px 10px 35px;
        background:url(tile.png) left top / cover no-repeat;
        background-origin:content-box",
    );
    assert_eq!(at(9, 5), WHITE);
    assert_eq!(at(10, 5), RED);
    assert_eq!(at(49, 24), RED);
    assert_eq!(at(50, 24), WHITE);
    assert_eq!(at(10, 25), WHITE);
    let empty = paint(
        "width:0;height:0;padding:12px;background:url(tile.png) no-repeat;
        background-origin:content-box;background-size:cover",
    );
    assert_eq!(empty(12, 12), WHITE);
}

#[test]
fn space_distributes_bitmap_and_gradient_or_keeps_one_positioned_copy() {
    for image in ["url(tile.png)", "linear-gradient(red, red)"] {
        for width in [42, 18] {
            let at = paint(&format!(
                "width:{width}px;height:20px;background-image:{image};
                background-size:12px 8px;background-position:right bottom;
                background-repeat:space no-repeat"
            ));
            for y in 0..20 {
                for x in 0..width {
                    let covered = y >= 12 && if width == 42 { x % 15 < 12 } else { x >= 6 };
                    assert_eq!(
                        at(x, y),
                        if covered { RED } else { WHITE },
                        "{image}, {width}, {x},{y}"
                    );
                }
            }
        }
    }
}

#[test]
fn shorthand_respects_each_layer_clip_and_round_preserves_auto_ratio() {
    let at = paint(
        "width:20px;height:10px;padding:4px;border:2px solid transparent;
      background:linear-gradient(red, red) left top / 3px 5px repeat-y content-box,
                 linear-gradient(blue, blue) left top / 7px 2px repeat-x padding-box border-box;
      background-color:lime",
    );
    assert_eq!(at(0, 0), 0xff00ff00);
    assert_eq!(at(0, 2), 0xff0000ff);
    assert_eq!(at(31, 3), 0xff0000ff);
    assert_eq!(at(6, 5), 0xff00ff00);
    assert_eq!(at(6, 15), RED);
    assert_eq!(at(9, 15), 0xff00ff00);
    assert_eq!(at(6, 16), 0xff00ff00);
    let rounded = paint(
        "width:26px;height:20px;background:url(tile.png) left bottom / 10px auto round no-repeat",
    );
    for x in 0..26 {
        assert_eq!(rounded(x, 15), WHITE);
        assert_eq!(rounded(x, 16), RED);
        assert_eq!(rounded(x, 19), RED);
    }
}

#[test]
fn inherited_shadows_keep_current_color_distinct_from_an_equal_literal() {
    let doc = parse_html("<div><p id='child' style='color:limegreen'>child</p></div>");
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(
            "
        div { color:red; box-shadow:2px 3px currentColor, 4px 5px, 6px 7px red }
        p { box-shadow:inherit; border:1px solid currentColor; border-left-color:red }",
        )],
        MediaViewport::default(),
        &InteractionState::default(),
    );
    let child = &styles[&doc.get_element_by_id("child").unwrap()];
    let green = CssColor::rgb(50, 205, 50);
    let red = CssColor::rgb(255, 0, 0);
    let colors: Vec<_> = child.box_shadows.iter().map(|s| s.color).collect();
    assert_eq!(colors, [green, green, red]);
    assert_eq!(child.border_top_color, green);
    assert_eq!(child.border_left_color, red);
}

fn paint_doc(html: &str, css: &str, w: usize, h: usize) -> impl Fn(usize, usize) -> u32 + use<> {
    let doc = parse_html(html);
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(css)],
        MediaViewport {
            width: w as f32,
            height: h as f32,
            ..Default::default()
        },
        &InteractionState::default(),
    );
    let images = HashMap::new();
    let mut fonts = FontSystem::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        images: &images,
        fonts: &mut fonts,
        viewport_w: w as f32,
        viewport_h: h as f32,
    });
    let mut painter = Painter::new(w as u32, h as u32);
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut HashMap::new(),
            viewport_rect: Rect {
                x: 0.,
                y: 0.,
                width: w as f32,
                height: h as f32,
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
    move |x, y| painter.pixels[y * w + x]
}

#[test]
fn root_background_preserves_positioning_area_while_extending_paint_to_canvas() {
    // Non-repeating root gradient sized to html's 100x100 box must NOT stretch across the 200px canvas.
    let at = paint_doc(
        "<!doctype html><html><body></body></html>",
        "html{width:100px;height:100px;background:linear-gradient(to right,red,blue) no-repeat}body{margin:0}",
        200,
        150,
    );
    let rgb = |px: u32| (((px >> 16) & 0xff) as i32, ((px >> 8) & 0xff) as i32, (px & 0xff) as i32);
    let (r0, g0, b0) = rgb(at(2, 50));
    assert!(r0 > 240 && g0 < 10 && b0 < 15, "left edge should be red: {:?}", (r0, g0, b0));
    let (rm, gm, bm) = rgb(at(50, 50));
    assert!(
        (rm - 127).abs() <= 10 && gm < 10 && (bm - 127).abs() <= 10,
        "midpoint at x=50 should be purple (not stretched across 200px): {:?}",
        (rm, gm, bm)
    );
    let (r98, g98, b98) = rgb(at(98, 50));
    assert!(r98 < 15 && g98 < 10 && b98 > 240, "right edge at x=98 should be blue: {:?}", (r98, g98, b98));
    assert_eq!(at(150, 50), WHITE, "x=150 outside 100px no-repeat root image must remain canvas white");
    assert_eq!(at(50, 120), WHITE, "y=120 outside 100px no-repeat root image must remain canvas white");

    // Repeating root background tiles across the entire canvas anchored at html's (10,10) origin.
    let rep = paint_doc(
        "<!doctype html><html><body></body></html>",
        "html{width:40px;height:40px;margin:10px;background:linear-gradient(to right,red 50%,blue 50%) repeat}body{margin:0}",
        200,
        150,
    );
    assert_eq!(rep(15, 15), RED, "inside first half of root box should be red");
    assert_eq!(rep(35, 15), 0xff0000ff, "inside second half of root box should be blue");
    assert_eq!(rep(55, 15), RED, "tiled past root box right edge should repeat anchored to root origin");
    assert_eq!(rep(5, 15), 0xff0000ff, "tiled left of root margin should repeat seamlessly");
    assert_eq!(rep(15, 100), RED, "tiled below root box height should cover canvas");
}

#[test]
fn google_notched_input_outline_has_no_vertical_seam_or_bottom_step() {
    let html = r#"<!doctype html><html><body>
      <div class="pad"></div>
      <div class="field">
        <label class="lbl">
          <input id="id" class="inp" type="text">
          <div class="outline">
            <div class="lead"></div>
            <div class="notch">Телефон или электронный адрес</div>
            <div class="trail"></div>
          </div>
        </label>
      </div>
    </body></html>"#;
    let css = r#"
      html { box-sizing: border-box; }
      *, :before, :after { box-sizing: inherit; }
      body { margin: 0; background: #fff; font-family: Arial, sans-serif; line-height: 1.4286; }
      .pad { height: 20.5px; }
      .field { position: relative; width: 370px; margin: 0 20px; }
      .lbl { display: flex; align-items: center; overflow: hidden; width: 100%; }
      .inp { width: 100%; height: 56px; border: none; outline: none; background: transparent; padding: 0 14px; font-size: 16px; }
      .outline { position: absolute; top: 0; left: 0; width: 100%; height: 100%; display: flex; align-items: stretch; pointer-events: none; }
      .lead, .notch, .trail { border: 1px solid rgb(218,220,224); }
      .lead { width: 8px; border-right: none; border-top-left-radius: 4px; border-bottom-left-radius: 4px; }
      .notch { border-top: none; border-left: none; border-right: none; font-size: 12px; margin: -6px 0 0; padding: 0 6px; white-space: nowrap; }
      .trail { flex-grow: 1; border-left: none; border-top-right-radius: 4px; border-bottom-right-radius: 4px; }
      .inp:focus + .outline .lead,
      .inp:focus + .outline .notch,
      .inp:focus + .outline .trail { border-color: rgb(26,115,232); border-width: 2px; }
    "#;
    let doc = parse_html(html);
    let inp_id = doc.get_element_by_id("id").unwrap();
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(css)],
        MediaViewport { width: 420., height: 120., ..Default::default() },
        &InteractionState { focused: Some(inp_id), ..Default::default() },
    );
    let images = HashMap::new();
    let mut fonts = FontSystem::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        images: &images,
        fonts: &mut fonts,
        viewport_w: 420.,
        viewport_h: 120.,
    });
    let mut painter = Painter::new(420, 120);
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut HashMap::new(),
            viewport_rect: Rect { x: 0., y: 0., width: 420., height: 120. },
            scroll_x: 0.,
            scroll_y: 0.,
            zoom: 1.,
            animation_time_ms: 0.0,
            focused_node: Some(inp_id),
            caret_visible: false,
            caret_rect: None,
            search_matches: &[],
            active_match_idx: None,
            selection_rects: &[],
            inspected_node: None,
            elem_scroll_y: None,
        },
    );
    let px = |x: usize, y: usize| painter.pixels[y * 420 + x];

    // Interior between left border (x=20..22) and right border (x=388..390) at mid-height (y=48)
    // must be completely white with zero phantom vertical seam between `.notch` and `.trail`.
    for x in 24..386 {
        assert_eq!(px(x, 48), WHITE, "unexpected interior seam pixel at x={x}, y=48");
    }

    // Bottom border rows around y=74..79 must match across leading (x=25), notch (x=80), trailing (x=320).
    let mut saw_blue = false;
    for y in 72..80 {
        let a = px(25, y);
        let b = px(80, y);
        let c = px(320, y);
        if a != WHITE {
            saw_blue = true;
        }
        assert_eq!(a, b, "leading vs notch bottom border mismatch at y={y}");
        assert_eq!(b, c, "notch vs trailing bottom border mismatch at y={y}");
    }
    assert!(saw_blue, "expected focused blue bottom border around y=74..78");
}

#[test]
fn select_respects_appearance_none_and_measures_widest_option_not_concatenation() {
    let options: String = [
        "беларуская",
        "български",
        "кыргызча",
        "қазақ тілі",
        "македонски",
        "Русский",
        "English (United Kingdom)",
        "Español (Latinoamérica)",
        "Português (Brasil)",
        "Deutsch",
        "Français",
        "Italiano",
    ]
    .iter()
    .map(|l| {
        if *l == "Русский" {
            format!("<option selected>{l}</option>")
        } else {
            format!("<option>{l}</option>")
        }
    })
    .collect();
    let html = format!(
        r#"<!doctype html><html><body>
          <div class="row">
            <select id="custom" class="custom">{options}<option style="display:none">Very Long Hidden Option That Must Not Bloat Width At All</option></select>
            <select id="native" class="native"><option selected>OK</option><option>Longer</option></select>
          </div>
          <footer class="footer">
            <div class="lang"><select id="lang" class="custom">{options}</select></div>
            <ul class="links"><li><a class="lnk">Справка</a></li><li><a class="lnk">Конфиденциальность</a></li><li><a class="lnk">Условия</a></li></ul>
          </footer>
        </body></html>"#
    );
    let css = r#"
      html { box-sizing: border-box; }
      *, :before, :after { box-sizing: inherit; }
      body { margin: 0; background: #fff; font-family: Arial, sans-serif; }
      .custom {
        appearance: none;
        background-color: transparent;
        border: none;
        color: rgb(95,99,104);
        font-size: 12px;
        line-height: 16px;
        padding: 16px 24px 16px 16px;
      }
      .native {
        color: rgb(20,20,20);
        background-color: #fff;
        border: none;
        font-size: 12px;
        line-height: 16px;
        width: 100px;
        height: 28px;
      }
      .footer { display: flex; flex-wrap: wrap; justify-content: space-between; width: 450px; font-size: 12px; }
      .lang { margin-left: -16px; margin-right: 16px; }
      .links { list-style: none; margin: 0 -16px; padding: 0; }
      .links li { display: inline-block; }
      .lnk { display: inline-block; line-height: 16px; padding: 16px; }
    "#;
    let doc = parse_html(&html);
    let custom_id = doc.get_element_by_id("custom").unwrap();
    let native_id = doc.get_element_by_id("native").unwrap();
    let lang_id = doc.get_element_by_id("lang").unwrap();
    let styles = compute_styles(
        &doc,
        &[parse_stylesheet(css)],
        MediaViewport { width: 500., height: 220., ..Default::default() },
        &InteractionState::default(),
    );
    let images = HashMap::new();
    let mut fonts = FontSystem::new();
    let layout = build_layout_tree(LayoutContext {
        doc: &doc,
        styles: &styles,
        images: &images,
        fonts: &mut fonts,
        viewport_w: 500.,
        viewport_h: 220.,
    });
    let custom_rect = layout.node_bounds[&custom_id];
    let native_rect = layout.node_bounds[&native_id];
    let lang_rect = layout.node_bounds[&lang_id];

    // Widest visible option (~135px) + 40px padding must be well below the old 268px clamped concatenation,
    // and must NOT be bloated by the hidden `<option style="display:none">`.
    assert!(
        custom_rect.width > 120.0 && custom_rect.width < 220.0,
        "appearance:none select width should track widest visible option + padding, got {:?}",
        custom_rect
    );
    // Content height = 16px (line-height) + 32px vertical padding = 48px.
    assert!(
        (custom_rect.height - 48.0).abs() < 1.0,
        "select with padding:16px and line-height:16px must be 48px tall, got {:?}",
        custom_rect
    );
    assert!(
        (lang_rect.width - custom_rect.width).abs() < 0.5,
        "footer language select should match custom select width"
    );

    let mut painter = Painter::new(500, 220);
    paint_webpage(
        &mut painter,
        &mut fonts,
        PaintWebpageParams {
            doc: &doc,
            layout: &layout,
            styles: &styles,
            images: &images,
            frame_surfaces: None,
            svg_cache: &mut HashMap::new(),
            viewport_rect: Rect { x: 0., y: 0., width: 500., height: 220. },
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
    let px = |x: usize, y: usize| painter.pixels[y * 500 + x];

    // On `appearance: none` select (no background-image), the right half (where the native chevron
    // used to be painted) must remain completely white.
    let cx0 = (custom_rect.x + custom_rect.width * 0.65) as usize;
    let cx1 = (custom_rect.x + custom_rect.width) as usize;
    let cy0 = custom_rect.y as usize;
    let cy1 = (custom_rect.y + custom_rect.height) as usize;
    for y in cy0..cy1 {
        for x in cx0..cx1 {
            assert_eq!(
                px(x, y),
                WHITE,
                "appearance:none select must not paint native dropdown arrow at ({x}, {y})"
            );
        }
    }

    // On default-appearance select, the native chevron MUST be painted on the right side.
    let nx0 = (native_rect.x + native_rect.width - 20.0) as usize;
    let nx1 = (native_rect.x + native_rect.width) as usize;
    let ny0 = native_rect.y as usize;
    let ny1 = (native_rect.y + native_rect.height) as usize;
    let mut chevron_pixels = 0usize;
    for y in ny0..ny1 {
        for x in nx0..nx1 {
            if px(x, y) != WHITE {
                chevron_pixels += 1;
            }
        }
    }
    assert!(
        chevron_pixels > 5,
        "native select must still paint dropdown chevron (found {chevron_pixels} pixels)"
    );
}
