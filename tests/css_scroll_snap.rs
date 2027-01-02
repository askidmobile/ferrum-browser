//! Integration tests for CSS Scroll Snap and overscroll behavior (CSS-34):
//! computed CSSOM values, layout snap geometry (start/end/center, padding,
//! margin, proximity threshold, mandatory nearest, snap-stop), wheel scroll
//! snapping, root viewport snapping, programmatic `scrollTo`, and
//! `overscroll-behavior` scroll chaining.

use ferrum_browser::app::BrowserApp;
use ferrum_css::{compute_styles, parse_stylesheet, InteractionState, MediaViewport};
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_layout::{build_layout_tree, LayoutContext};
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
use ferrum_render::FontSystem;
use std::collections::HashMap;
use std::time::{Duration, Instant};

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
    vp: ferrum_layout::Rect,
}

impl Page {
    fn open(html: &str, width: u32, height: u32) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width,
            height,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(width, height, Some(&data_url(html)));
        let mut page = Self {
            app,
            window,
            vp: ferrum_layout::Rect {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
            },
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            page.app.tick(&mut page.window);
            page.app.render_and_present(&mut page.window);
            if !page.app.cur_tab().is_loading() && page.app.cur_tab().layout.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        page.app.tick(&mut page.window);
        page.app.render_and_present(&mut page.window);
        let (vw, vh) = {
            let tab = page.app.cur_tab();
            (tab.viewport_w, tab.viewport_h)
        };
        page.vp = ferrum_layout::Rect {
            x: 0.0,
            y: 0.0,
            width: vw,
            height: vh,
        };
        page
    }

    fn eval(&mut self, script: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().expect("tab JS runtime");
        let v = js
            .eval_script(script)
            .unwrap_or_else(|e| panic!("JS error: {e}"));
        js.val_to_string(&v)
    }

    fn pump(&mut self) {
        self.app.tick(&mut self.window);
        self.app.render_and_present(&mut self.window);
    }

    fn wheel(&mut self, x: f32, y: f32, dy: f32) {
        let vp = self.vp;
        self.app.cur_tab_mut().scroll_at(vp, x, y, 0.0, dy);
    }
}

fn make_rt(html: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

fn eval_str(rt: &mut JsRuntime, script: &str) -> String {
    let v = rt
        .eval_script(script)
        .unwrap_or_else(|e| panic!("JS error: {e}"));
    rt.val_to_string(&v)
}

#[test]
fn scroll_snap_and_overscroll_properties_reflect_in_cssom() {
    let mut rt = make_rt(
        r#"<!doctype html><html><head><style>
          #sc {
            scroll-snap-type: y mandatory;
            scroll-snap-align: center;
            scroll-snap-stop: always;
            scroll-padding: 10px 20px 30px 40px;
            scroll-margin-top: 7px;
            overscroll-behavior: contain none;
          }
          #vertical {
            writing-mode: vertical-rl;
            scroll-snap-type: block mandatory;
            scroll-snap-align: start end;
            scroll-padding-inline-start: 13px;
            scroll-margin-block-start: 5px;
            overscroll-behavior-inline: contain;
          }
          #bad {
            scroll-snap-type: none mandatory;
            scroll-snap-align: start end center;
            scroll-snap-stop: sometimes;
            scroll-margin-top: 10%;
            scroll-padding-top: -5px;
          }
        </style></head><body>
          <div id="sc"><div id="child"></div></div>
          <div id="vertical"></div>
          <div id="bad"></div>
        </body></html>"#,
    );
    let result = eval_str(
        &mut rt,
        r#"
        const cs = id => getComputedStyle(document.getElementById(id));
        const out = [];
        out.push(
          cs('sc').scrollSnapType, cs('sc').scrollSnapAlign, cs('sc').scrollSnapStop,
          cs('sc').scrollPaddingTop, cs('sc').scrollPaddingRight,
          cs('sc').scrollPaddingBottom, cs('sc').scrollPaddingLeft,
          cs('sc').scrollMarginTop, cs('sc').overscrollBehavior,
          cs('sc').overscrollBehaviorX, cs('sc').overscrollBehaviorY
        );
        out.push(
          cs('child').scrollSnapType, cs('child').scrollSnapAlign,
          cs('child').scrollSnapStop, cs('child').scrollPaddingTop,
          cs('child').scrollMarginTop, cs('child').overscrollBehavior
        );
        out.push(
          cs('vertical').scrollSnapType, cs('vertical').scrollSnapAlign,
          cs('vertical').scrollPaddingTop, cs('vertical').scrollPaddingInlineStart,
          cs('vertical').scrollMarginRight, cs('vertical').scrollMarginBlockStart,
          cs('vertical').overscrollBehavior, cs('vertical').overscrollBehaviorX,
          cs('vertical').overscrollBehaviorY
        );
        out.push(
          cs('bad').scrollSnapType, cs('bad').scrollSnapAlign,
          cs('bad').scrollSnapStop, cs('bad').scrollMarginTop,
          cs('bad').scrollPaddingTop
        );
        out.push(
          CSS.supports('scroll-snap-type', 'x proximity'),
          CSS.supports('scroll-snap-type', 'none mandatory'),
          CSS.supports('scroll-padding-top', 'calc(10px + 2%)'),
          CSS.supports('scroll-margin-top', 'calc(10px + 2%)'),
          CSS.supports('scroll-margin-top', '-5px')
        );
        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "y mandatory|center|always|10px|20px|30px|40px|7px|contain none|contain|none|\
none|none|normal|auto|0px|auto|\
block mandatory|start end|13px|13px|5px|5px|auto contain|auto|contain|\
none|none|normal|0px|auto|\
true|false|true|false|true"
    );
}

#[test]
fn layout_snap_solver_respects_padding_margin_proximity_and_stop() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #sc {
            position: absolute; left: 0; top: 0; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        .item { height: 100px; scroll-snap-align: start; }
        #b { height: 100px; margin-top: 30px; scroll-snap-align: end; scroll-snap-stop: always; }
        #c { height: 100px; margin-top: 70px; scroll-snap-align: start; }
        #tail { height: 600px; }
        #prox {
            position: absolute; left: 220px; top: 0; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y proximity;
        }
        #prox .p { height: 100px; scroll-snap-align: start; }
        #prox .spacer { height: 300px; }
    </style></head><body>
        <div id="sc">
            <div class="item"></div>
            <div id="b" class="item"></div>
            <div id="c"></div>
            <div id="tail"></div>
        </div>
        <div id="prox">
            <div class="p"></div>
            <div class="spacer"></div>
            <div class="p"></div>
            <div style="height:600px"></div>
        </div>
    </body></html>"#;
    let doc = parse_html(html);
    let sheet = parse_stylesheet(r#"
        body { margin: 0; }
        #sc { position: absolute; left: 0; top: 0; width: 200px; height: 200px; overflow: auto; scroll-snap-type: y mandatory; }
        .item { height: 100px; scroll-snap-align: start; }
        #b { height: 100px; margin-top: 30px; scroll-snap-align: end; scroll-snap-stop: always; }
        #c { height: 100px; margin-top: 70px; scroll-snap-align: start; }
        #tail { height: 600px; }
        #prox { position: absolute; left: 220px; top: 0; width: 200px; height: 200px; overflow: auto; scroll-snap-type: y proximity; }
        #prox .p { height: 100px; scroll-snap-align: start; }
        #prox .spacer { height: 300px; }
    "#);
    let styles = compute_styles(
        &doc,
        &[sheet],
        MediaViewport {
            width: 600.0,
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
        viewport_w: 600.0,
        viewport_h: 600.0,
    });
    let sc = doc.get_element_by_id("sc").unwrap();
    let prox = doc.get_element_by_id("prox").unwrap();
    // #item1 start=0; #b border 130..230 align end => 230-200 = 30;
    // #c border 300..400 align start => 300.
    assert!((tree.snap_scroll_offset(Some(sc), 1, 10.0, 0.0, 1.0, false) - 0.0).abs() < 0.5);
    assert!((tree.snap_scroll_offset(Some(sc), 1, 20.0, 0.0, 1.0, false) - 30.0).abs() < 0.5);
    assert!((tree.snap_scroll_offset(Some(sc), 1, 260.0, 0.0, 1.0, false) - 300.0).abs() < 0.5);
    // scroll-snap-stop: always stops at the first always-snap area passed
    // (30px) when jumping past it; normal snapping picks the nearest (300px).
    assert!(
        (tree.snap_scroll_offset(Some(sc), 1, 500.0, 0.0, 1.0, true) - 30.0).abs() < 0.5,
        "always stop must catch #b's snap position"
    );
    assert!(
        (tree.snap_scroll_offset(Some(sc), 1, 500.0, 0.0, 1.0, false) - 300.0).abs() < 0.5
    );
    // Proximity uses half the snapport (200 / 2 = 100px): 150px and 250px do
    // not snap, 350px snaps to the second area at 400px.
    assert!((tree.snap_scroll_offset(Some(prox), 1, 150.0, 0.0, 1.0, false) - 150.0).abs() < 0.5);
    assert!((tree.snap_scroll_offset(Some(prox), 1, 250.0, 0.0, 1.0, false) - 250.0).abs() < 0.5);
    assert!((tree.snap_scroll_offset(Some(prox), 1, 350.0, 0.0, 1.0, false) - 400.0).abs() < 0.5);
}

#[test]
fn wheel_scroll_snaps_to_align_margin_and_padding_positions() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #stage {
            position: absolute; left: 0; top: 0; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory; background: #eee;
        }
        .item { height: 200px; scroll-snap-align: start; }
        #item2 { scroll-margin-top: 30px; }
        #tail { height: 400px; }
        #pad {
            position: absolute; left: 210px; top: 0; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
            scroll-padding-top: 20px;
        }
        #pad .item { scroll-margin-top: 0px; }
        #center {
            position: absolute; left: 420px; top: 0; width: 160px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        #center .spacer { height: 100px; }
        #center .area { height: 100px; scroll-snap-align: center; }
        #center .tail { height: 500px; }
    </style>
    <div id="stage">
        <div class="item" id="item1"></div>
        <div class="item" id="item2"></div>
        <div class="item"></div>
        <div id="tail"></div>
    </div>
    <div id="pad">
        <div class="item"></div>
        <div class="item"></div>
        <div class="item"></div>
        <div id="tail"></div>
    </div>
    <div id="center">
        <div class="spacer"></div>
        <div class="area"></div>
        <div class="tail"></div>
    </div>"#;
    let mut page = Page::open(html, 620, 420);
    let sc_top = |page: &mut Page| -> f32 {
        page.eval("document.getElementById('stage').scrollTop")
            .parse()
            .unwrap_or(0.0)
    };
    let pad_top = |page: &mut Page| -> f32 {
        page.eval("document.getElementById('pad').scrollTop")
            .parse()
            .unwrap_or(0.0)
    };
    let center_top = |page: &mut Page| -> f32 {
        page.eval("document.getElementById('center').scrollTop")
            .parse()
            .unwrap_or(0.0)
    };

    // Snap positions: item1 start=0, item2 start=(200 - 30 margin)=170,
    // item3 start=400. Wheel 150 from 0 snaps to 170.
    page.wheel(100.0, 100.0, 150.0);
    page.pump();
    assert!((sc_top(&mut page) - 170.0).abs() < 1.0, "wheel snap to margin-adjusted start");
    page.wheel(100.0, 100.0, 230.0);
    page.pump();
    assert!((sc_top(&mut page) - 400.0).abs() < 1.0, "next wheel snaps to next area");

    // scroll-padding-top: 20px shifts item starts to -20 (clamped 0), 180, 380.
    page.wheel(310.0, 100.0, 170.0);
    page.pump();
    assert!((pad_top(&mut page) - 180.0).abs() < 1.0, "scroll-padding offsets the snap port");

    // Centered area at 100..200 in a 200px port aligns center-to-center at 50.
    page.wheel(480.0, 100.0, 40.0);
    page.pump();
    assert!((center_top(&mut page) - 50.0).abs() < 1.0, "scroll-snap-align: center");
}

#[test]
fn root_viewport_snaps_for_scroll_by_and_script_scroll_to() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        html { scroll-snap-type: y mandatory; }
        section { height: 200px; scroll-snap-align: start; }
        #tail { height: 1200px; }
    </style>
    <section id="s1"></section><section id="s2"></section>
    <section id="s3"></section><section id="s4"></section>
    <div id="tail"></div>"#;
    let mut page = Page::open(html, 600, 400);
    // Page-level snap positions are 0, 200, 400, 600.
    page.app.cur_tab_mut().scroll_by(0.0, 130.0);
    let y = page.app.cur_tab().scroll_y;
    assert!((y - 200.0).abs() < 1.0, "scroll_by snaps root to nearest 200px section, got {y}");

    let js_y = page.eval("window.scrollTo(0, 350); window.scrollY");
    let parsed: f32 = js_y.parse().unwrap_or(-1.0);
    assert!(
        (parsed - 400.0).abs() < 1.0,
        "window.scrollTo snaps to the nearest snap position, got {js_y}"
    );
    page.pump();
    let y2 = page.app.cur_tab().scroll_y;
    assert!((y2 - 400.0).abs() < 1.0, "tab adopts snapped JS scroll, got {y2}");
}

#[test]
fn overscroll_behavior_contain_blocks_wheel_chaining_to_the_root() {
    let template = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #page { height: 2000px; }
        #inner {
            width: 150px; height: 100px;
            overflow: auto; overscroll-behavior: %BEHAVIOR%;
        }
        #ic { height: 400px; }
    </style><div id="inner"><div id="ic"></div></div><div id="page"></div>"#;
    let mut contained = Page::open(&template.replace("%BEHAVIOR%", "contain"), 500, 400);
    contained.wheel(40.0, 60.0, 450.0);
    contained.pump();
    let inner_y = |page: &mut Page| -> f32 {
        page.eval("document.getElementById('inner').scrollTop")
            .parse()
            .unwrap_or(0.0)
    };
    assert!((inner_y(&mut contained) - 300.0).abs() < 1.0, "inner clamps at its 300px range");
    assert_eq!(contained.app.cur_tab().scroll_y, 0.0);
    contained.wheel(40.0, 60.0, 120.0);
    contained.pump();
    assert!(
        contained.app.cur_tab().scroll_y < 0.5,
        "overscroll-behavior: contain must not chain to the document"
    );
    assert!((inner_y(&mut contained) - 300.0).abs() < 1.0);

    let mut chained = Page::open(&template.replace("%BEHAVIOR%", "auto"), 500, 400);
    chained.wheel(40.0, 60.0, 450.0);
    chained.pump();
    assert!((inner_y(&mut chained) - 300.0).abs() < 1.0);
    assert_eq!(chained.app.cur_tab().scroll_y, 0.0);
    chained.wheel(40.0, 60.0, 120.0);
    chained.pump();
    let root_y = chained.app.cur_tab().scroll_y;
    assert!(
        root_y >= 119.0,
        "overscroll-behavior: auto lets the remaining wheel chain to the root, got {root_y}"
    );
}

#[test]
fn small_wheel_delta_escapes_mandatory_snap_point() {
    let inner_html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        section { height: 200px; scroll-snap-align: start; }
    </style><div id="sc"><section></section><section></section><section></section></div>"#;
    let mut page = Page::open(inner_html, 400, 300);
    let top = |p: &mut Page| -> f32 {
        p.eval("document.getElementById('sc').scrollTop").parse().unwrap_or(-1.0)
    };
    page.wheel(50.0, 50.0, 40.0);
    page.pump();
    assert!((top(&mut page) - 200.0).abs() < 1.0, "small forward wheel escapes 0 -> 200, got {}", top(&mut page));
    page.wheel(50.0, 50.0, 40.0);
    page.pump();
    assert!((top(&mut page) - 400.0).abs() < 1.0, "small forward wheel escapes 200 -> 400, got {}", top(&mut page));
    page.wheel(50.0, 50.0, -40.0);
    page.pump();
    assert!((top(&mut page) - 200.0).abs() < 1.0, "small backward wheel escapes 400 -> 200, got {}", top(&mut page));

    let root_html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        html { scroll-snap-type: y mandatory; }
        section { height: 200px; scroll-snap-align: start; }
    </style><section></section><section></section><section></section>"#;
    let mut root = Page::open(root_html, 400, 400);
    root.wheel(50.0, 50.0, 40.0);
    root.pump();
    assert!((root.app.cur_tab().scroll_y - 200.0).abs() < 1.0, "root wheel escapes 0 -> 200");
    root.wheel(50.0, 50.0, -40.0);
    root.pump();
    assert!((root.app.cur_tab().scroll_y - 0.0).abs() < 1.0, "root wheel escapes 200 -> 0");
}

#[test]
fn oversized_mandatory_snap_area_allows_free_scrolling_inside() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        #tall { height: 600px; scroll-snap-align: start; }
        #next { height: 300px; scroll-snap-align: start; }
    </style><div id="sc"><div id="tall"></div><div id="next"></div></div>"#;
    let mut page = Page::open(html, 400, 300);
    let top = |p: &mut Page| -> f32 {
        p.eval("document.getElementById('sc').scrollTop").parse().unwrap_or(-1.0)
    };
    page.wheel(50.0, 50.0, 40.0);
    page.pump();
    assert!(
        (top(&mut page) - 40.0).abs() < 1.0,
        "scrolling inside oversized snap area must not snap back to 0, got {}",
        top(&mut page)
    );
    page.eval("document.getElementById('sc').scrollTo(0, 250); 0");
    page.pump();
    assert!(
        (top(&mut page) - 250.0).abs() < 1.0,
        "scrollTo inside oversized snap area must stay at 250, got {}",
        top(&mut page)
    );
}

#[test]
fn layout_snap_solver_flips_start_end_for_reversed_axes() {
    let css = r#"
        body { margin: 0; }
        #vrl {
            position: absolute; left: 0; top: 0; width: 200px; height: 100px;
            overflow: auto; writing-mode: vertical-rl; scroll-snap-type: block mandatory;
        }
        #s1 { width: 200px; height: 100px; scroll-snap-align: start; }
        #s2 { width: 100px; height: 100px; scroll-snap-align: start; }
        #gap { width: 100px; height: 100px; }
        #s3 { width: 100px; height: 100px; scroll-snap-align: end; }
        #tail { width: 200px; height: 100px; }
    "#;
    let html = format!(
        r#"<!doctype html><html><head><style>{css}</style></head><body>
        <div id="vrl">
            <div id="s1"></div>
            <div id="s2"></div>
            <div id="gap"></div>
            <div id="s3"></div>
            <div id="tail"></div>
        </div></body></html>"#
    );
    let doc = parse_html(&html);
    let sheet = parse_stylesheet(css);
    let styles = compute_styles(
        &doc,
        &[sheet],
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
    let vrl = doc.get_element_by_id("vrl").unwrap();
    // In vertical-rl (block flows right-to-left):
    // #s1 [0..200] start => 0; #s2 [-100..0] start => right edge aligns to 200 (-200);
    // #s3 [-300..-200] end => left edge aligns to 0 (-300).
    let s2_snap = tree.snap_scroll_offset(Some(vrl), 0, -180.0, 0.0, -1.0, false);
    assert!(
        (s2_snap - (-200.0)).abs() < 0.5,
        "vertical-rl block start must align right edge (-200), got {s2_snap}"
    );
    let s3_snap = tree.snap_scroll_offset(Some(vrl), 0, -320.0, 0.0, -1.0, false);
    assert!(
        (s3_snap - (-300.0)).abs() < 0.5,
        "vertical-rl block end must align left edge (-300), got {s3_snap}"
    );
}

#[test]
fn wheel_scroll_enforces_scroll_snap_stop_always() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        .a { height: 200px; scroll-snap-align: start; }
        #stop { height: 200px; scroll-snap-align: start; scroll-snap-stop: always; }
        .tail { height: 400px; }
    </style><div id="sc"><div class="a"></div><div id="stop"></div><div class="a"></div><div class="tail"></div></div>"#;
    let mut page = Page::open(html, 400, 300);
    let top = |p: &mut Page| -> f32 {
        p.eval("document.getElementById('sc').scrollTop").parse().unwrap_or(-1.0)
    };
    page.wheel(50.0, 50.0, 450.0);
    page.pump();
    assert!(
        (top(&mut page) - 200.0).abs() < 1.0,
        "wheel must stop at intermediate scroll-snap-stop: always area (200), got {}",
        top(&mut page)
    );

    let root_html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        html { scroll-snap-type: y mandatory; }
        section { height: 200px; scroll-snap-align: start; }
        #stop { scroll-snap-stop: always; }
    </style><section></section><section id="stop"></section><section></section><section></section>"#;
    let mut root = Page::open(root_html, 400, 400);
    root.wheel(50.0, 50.0, 450.0);
    root.pump();
    assert!(
        (root.app.cur_tab().scroll_y - 200.0).abs() < 1.0,
        "root wheel must stop at intermediate scroll-snap-stop: always area (200), got {}",
        root.app.cur_tab().scroll_y
    );
}

#[test]
fn smooth_wheel_impulse_advances_mandatory_snap_section() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        section { height: 200px; scroll-snap-align: start; }
    </style><div id="sc"><section></section><section></section><section></section></div>"#;
    let mut page = Page::open(html, 400, 300);
    page.app.cur_tab_mut().set_smooth_wheel_enabled(true);
    page.wheel(50.0, 50.0, 40.0);
    let mut now = Instant::now();
    for _ in 0..80 {
        now += Duration::from_millis(20);
        if !page.app.cur_tab_mut().advance_smooth_scroll(now)
            && !page.app.cur_tab().has_active_smooth_scroll()
        {
            break;
        }
    }
    page.pump();
    let top: f32 = page
        .eval("document.getElementById('sc').scrollTop")
        .parse()
        .unwrap_or(-1.0);
    assert!(
        (top - 200.0).abs() < 1.0,
        "smooth 40px wheel impulse on 200px mandatory snap container must advance to 200, got {top}"
    );
}

#[test]
fn snap_align_uses_container_writing_mode_not_area_writing_mode() {
    let css = r#"
        body { margin: 0; }
        #sc {
            position: absolute; left: 0; top: 0; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        #spacer { height: 200px; }
        #area {
            writing-mode: vertical-rl;
            width: 200px; height: 100px;
            scroll-snap-align: start none;
        }
        #tail { height: 400px; }
    "#;
    let html = format!(
        r#"<!doctype html><html><head><style>{css}</style></head><body>
        <div id="sc"><div id="spacer"></div><div id="area"></div><div id="tail"></div></div>
        </body></html>"#
    );
    let doc = parse_html(&html);
    let sheet = parse_stylesheet(css);
    let styles = compute_styles(
        &doc,
        &[sheet],
        MediaViewport {
            width: 400.0,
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
        viewport_w: 400.0,
        viewport_h: 400.0,
    });
    let sc = doc.get_element_by_id("sc").unwrap();
    // Container is horizontal-tb, so `scroll-snap-align: start none` maps
    // `start` to the container's block (Y) axis even though #area is vertical-rl.
    let snapped = tree.snap_scroll_offset(Some(sc), 1, 20.0, 0.0, 1.0, false);
    assert!(
        (snapped - 200.0).abs() < 0.5,
        "vertical-rl child with 'start none' in horizontal y-mandatory scroller must snap to 200, got {snapped}"
    );
}

#[test]
fn transformed_snap_target_uses_post_transform_bounds() {
    let css = r#"
        html, body { margin: 0; padding: 0; }
        #sc {
            position: relative; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        #t {
            position: absolute; left: 0; top: 200px; width: 200px; height: 100px;
            transform: scaleY(2); transform-origin: center;
            scroll-snap-align: start;
        }
        #tail { height: 600px; }
        #anc_sc {
            position: relative; width: 200px; height: 200px;
            overflow: auto; scroll-snap-type: y mandatory;
        }
        #wrap {
            position: absolute; left: 0; top: 200px; width: 200px; height: 100px;
            transform: scaleY(2); transform-origin: center;
        }
        #inner {
            width: 200px; height: 50px;
            scroll-snap-align: start;
        }
        #anc_tail { height: 600px; }
    "#;
    let html = format!(
        r#"<!doctype html><html><head><style>{css}</style></head><body>
        <div id="sc"><div id="t"></div><div id="tail"></div></div>
        <div id="anc_sc"><div id="wrap"><div id="inner"></div></div><div id="anc_tail"></div></div>
        </body></html>"#
    );
    let doc = parse_html(&html);
    let sheet = parse_stylesheet(css);
    let styles = compute_styles(
        &doc,
        &[sheet],
        MediaViewport {
            width: 400.0,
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
        viewport_w: 400.0,
        viewport_h: 600.0,
    });
    let sc = doc.get_element_by_id("sc").unwrap();
    // 100px target at top:200 scaled 2x around center (y=250) occupies 150..350.
    let snapped = tree.snap_scroll_offset(Some(sc), 1, 180.0, 0.0, 1.0, false);
    assert!(
        (snapped - 150.0).abs() < 0.5,
        "scaleY(2) snap target must snap to 150, got {snapped}"
    );
    let anc_sc = doc.get_element_by_id("anc_sc").unwrap();
    let anc_snapped = tree.snap_scroll_offset(Some(anc_sc), 1, 180.0, 0.0, 1.0, false);
    assert!(
        (anc_snapped - 150.0).abs() < 0.5,
        "ancestor scaleY(2) must transform child snap target to 150, got {anc_snapped}"
    );
}

#[test]
fn smooth_wheel_first_step_finish_snaps_and_rtl_gutter_sets_client_left() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            position: absolute; left: 0; top: 0; width: 100px; height: 100px;
            overflow-y: auto; scroll-snap-type: y mandatory;
        }
        .s { height: 100px; scroll-snap-align: start; }
        #rtl {
            position: absolute; left: 120px; top: 0; width: 100px; height: 100px;
            direction: rtl; overflow-y: scroll; scrollbar-gutter: stable;
            border: 0; padding: 0;
        }
        #both_ltr {
            position: absolute; left: 240px; top: 0; width: 100px; height: 100px;
            direction: ltr; overflow-y: auto; scrollbar-gutter: stable both-edges;
            border: 0; padding: 0;
        }
        #both_rtl {
            position: absolute; left: 360px; top: 0; width: 100px; height: 100px;
            direction: rtl; overflow-y: auto; scrollbar-gutter: stable both-edges;
            border: 0; padding: 0;
        }
    </style>
    <div id="sc"><div class="s"></div><div class="s"></div><div class="s"></div></div>
    <div id="rtl"><div style="height:300px"></div></div>
    <div id="both_ltr"><div style="height:50px"></div></div>
    <div id="both_rtl"><div style="height:50px"></div></div>"#;
    let mut page = Page::open(html, 500, 200);
    page.app.cur_tab_mut().set_smooth_wheel_enabled(true);
    // A 1px forward smooth wheel impulse finishing immediately on step 1 runs the
    // directional completion snap and advances to the next mandatory snap point (100px)
    // instead of remaining stuck at 1px.
    page.wheel(50.0, 50.0, 1.0);
    page.pump();
    let sc_top: f32 = page
        .eval("document.getElementById('sc').scrollTop")
        .parse()
        .unwrap_or(-1.0);
    assert!(
        (sc_top - 100.0).abs() < 0.5,
        "1px smooth wheel finishing on step 1 must snap forward to 100, got {sc_top}"
    );
    let gutters = page.eval(
        "['rtl','both_ltr','both_rtl'].map(id => { const el = document.getElementById(id); \
          return el.clientLeft + ':' + el.clientWidth + ':' + el.offsetWidth; }).join('|')",
    );
    assert_eq!(gutters, "15:85:100|15:70:100|15:70:100");
}
