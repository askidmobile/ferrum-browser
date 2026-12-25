//! Regression tests for tracked visual fixtures.
//!
//! Google legacy fixtures (`tools/perf_fixtures/google/legacy_{light,dark}.html`)
//! are checked against Chrome 159.0.8154.113 measured at viewport 1308x748,
//! DPR 1 (`Emulation.setDeviceMetricsOverride`, local fixture server). Geometry
//! tolerance is ±1 px; computed-style values match exactly, including Blink's
//! legacy `-webkit-center`/`-webkit-left` `text-align` aliases produced by
//! presentational attributes and `<center>`.
//!
//! SmartCaptcha `TaskImage` (`tools/visual_fixtures/smartcaptcha_task_image.html`)
//! exercises the full image → canvas → `source-in` → computed CSS-variable
//! color → `fillRect` → painted page pixel flow.
//!
//! Fixtures are local/synthetic snapshots; no live network or user profile is
//! used. Every Google legacy fixture `src`/CSS `url()` is a relative local path
//! (missing local sprite included); `al_icon.png` is the local stand-in for
//! Google's former gstatic launcher icon.

use ferrum_browser::app::BrowserApp;
use ferrum_net::Url;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn open(url: &str, width: u32, height: u32) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width,
            height,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(width, height, Some(url));
        let mut page = Self { app, window };
        page.settle();
        page
    }

    fn open_google_fixture(file: &str, dark_mode: bool) -> Self {
        let mut window = PlatformWindow::new_headless(WindowConfig {
            width: 1320,
            height: 860,
            ..Default::default()
        });
        let mut app = BrowserApp::new_isolated(1320, 860, Some("about:blank"));
        if app.storage.settings.dark_mode != dark_mode {
            app.toggle_theme(&mut window);
        }
        let url = Url::parse(&format!("file:///tools/perf_fixtures/google/{file}")).unwrap();
        app.tabs[app.active_tab].navigate(url, true, &mut app.storage);
        let mut page = Self { app, window };
        page.settle();
        page
    }

    fn settle(&mut self) {
        let start = Instant::now();
        let mut settled = 0usize;
        while start.elapsed() < Duration::from_secs(10) {
            self.app.tick(&mut self.window);
            if self.app.needs_redraw {
                self.app.render_and_present(&mut self.window);
            }
            if self.app.cur_tab().is_loading() {
                settled = 0;
            } else {
                settled += 1;
                if settled >= 5 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            !self.app.cur_tab().is_loading(),
            "navigation did not settle"
        );
        self.app.tick(&mut self.window);
        if self.app.needs_redraw {
            self.app.render_and_present(&mut self.window);
        }
    }

    fn eval(&mut self, src: &str) -> String {
        let js = self
            .app
            .cur_tab_mut()
            .js
            .as_mut()
            .expect("tab JS runtime");
        let value = js
            .eval_script(src)
            .unwrap_or_else(|e| panic!("JS error: {e}\nSource:\n{src}"));
        let out = js.val_to_string(&value);
        self.app.tick(&mut self.window);
        out
    }

    fn pixel(&self, x: f32, y: f32) -> u32 {
        let vp = self.app.chrome_layout.webpage_viewport;
        let px = (vp.x + x).round() as usize;
        let py = (vp.y + y).round() as usize;
        self.app.painter.pixels[py * self.app.painter.width as usize + px] & 0xffffff
    }
}

/// Serializes geometry plus the computed-style subset used by the Chrome
/// metrics probe. Line layout:
/// `name|x|y|w|h|box-sizing|padT|padR|padB|padL|borT|borR|borB|borL|borStyle|
///  radius|font-size|line-height|text-align|display|position|background|
///  color|vertical-align|mT|mR|mB|mL|font-family`
const GOOGLE_PROBE_JS: &str = r#"
(function(){
  function m(name, sel){
    var e=document.querySelector(sel);
    if(!e) return name+'=MISSING';
    var r=e.getBoundingClientRect(), c=getComputedStyle(e);
    return [name,r.x.toFixed(2),r.y.toFixed(2),r.width.toFixed(2),r.height.toFixed(2),
      c.boxSizing,c.paddingTop,c.paddingRight,c.paddingBottom,c.paddingLeft,
      c.borderTopWidth,c.borderRightWidth,c.borderBottomWidth,c.borderLeftWidth,c.borderTopStyle,
      c.borderRadius,c.fontSize,c.lineHeight,c.textAlign,c.display,c.position,
      c.backgroundColor,c.color,c.verticalAlign,
      c.marginTop,c.marginRight,c.marginBottom,c.marginLeft,c.fontFamily].join('|');
  }
  return [
    'viewport='+innerWidth+'x'+innerHeight+'@'+devicePixelRatio,
    m('q','input[name=q]'),
    m('tia','img[src*="tia"]'),
    m('ds','form .ds'),
    m('table','form table'),
    m('tdcenter','form table td:nth-child(2)'),
    m('tdright','form table td:nth-child(3)'),
    m('btnG','input[name=btnG]'),
    m('btnI','input[name=btnI]'),
    m('lsbb','.lsbb'),
    m('adv','form a[href*="advanced_search"]'),
    m('body','body'),
    m('center','center')
  ].join('\n');
})()
"#;

#[derive(Debug)]
struct ElementMetrics {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    styles: Vec<String>,
}

fn parse_google_metrics(raw: &str) -> std::collections::HashMap<String, ElementMetrics> {
    let mut out = std::collections::HashMap::new();
    for line in raw.lines() {
        if line.starts_with("viewport=") {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        assert_eq!(fields.len(), 1 + 4 + 24, "unexpected field count in {line}");
        let f = |i: usize| fields[i].parse::<f32>().unwrap();
        out.insert(
            fields[0].to_string(),
            ElementMetrics {
                x: f(1),
                y: f(2),
                w: f(3),
                h: f(4),
                styles: fields[5..].iter().map(|s| s.to_string()).collect(),
            },
        );
    }
    out
}

fn style_field(metrics: &ElementMetrics, index: usize) -> String {
    metrics.styles[index].clone()
}

const STYLE_NAMES: [&str; 24] = [
    "box-sizing",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-style",
    "border-radius",
    "font-size",
    "line-height",
    "text-align",
    "display",
    "position",
    "background-color",
    "color",
    "vertical-align",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "font-family",
];

struct ExpectedElement {
    name: &'static str,
    /// X offset relative to the search input (viewport width-independent).
    rel_x: Option<f32>,
    y: f32,
    w: Option<f32>,
    h: f32,
    /// Expected computed values in `STYLE_NAMES` order. Every field is pinned.
    styles: [&'static str; 24],
}

fn assert_close(label: &str, got: f32, expected: f32) {
    assert!(
        (got - expected).abs() <= 1.0,
        "{label}: got {got:.2}, expected {expected:.2} (±1 px)"
    );
}

fn assert_element(
    fixture: &str,
    metrics: &std::collections::HashMap<String, ElementMetrics>,
    q: &ElementMetrics,
    expected: &ExpectedElement,
) {
    let got = metrics
        .get(expected.name)
        .unwrap_or_else(|| panic!("{fixture}: missing metrics for {}", expected.name));
    if let Some(rel_x) = expected.rel_x {
        assert_close(
            &format!("{fixture} {}.x (relative to input[name=q])", expected.name),
            got.x - q.x,
            rel_x,
        );
    }
    assert_close(
        &format!("{fixture} {}.y", expected.name),
        got.y,
        expected.y,
    );
    if let Some(w) = expected.w {
        assert_close(
            &format!("{fixture} {}.width", expected.name),
            got.w,
            w,
        );
    }
    assert_close(
        &format!("{fixture} {}.height", expected.name),
        got.h,
        expected.h,
    );
    for (index, expected_value) in expected.styles.iter().enumerate() {
        let field = STYLE_NAMES[index];
        let actual = style_field(got, index);
        assert_eq!(
            actual, *expected_value,
            "{fixture} {} computed {field}",
            expected.name
        );
    }
}

#[test]
fn google_legacy_fixtures_match_chrome_geometry_and_styles() {
    // Chrome 159.0.8154.113 reference, viewport 1308x748, DPR 1, local fixture
    // server (same HTML for Chrome and Ferrum). Relative x offsets and y/sizes
    // are viewport-width independent, so Ferrum's 1308x748 page area (window
    // 1320x860: 12 px scrollbar gutter and 112 px top chrome) is compared
    // directly. Absolute x differs by Chrome's 15 px scrollbar inside the
    // viewport, hence the relative-x assertion.
    let light = [
        ExpectedElement {
            name: "q",
            rel_x: Some(0.0),
            y: 238.0,
            w: Some(506.0),
            h: 34.0,
            styles: [
                "content-box", "5px", "38px", "0px", "6px", "2px", "2px", "2px", "2px",
                "inset", "0px", "18px", "normal", "start", "inline-block", "static",
                "rgb(255, 255, 255)", "rgb(31, 31, 31)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "tia",
            rel_x: Some(474.0),
            y: 242.0,
            w: Some(27.0),
            h: 23.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "block", "absolute",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "ds",
            rel_x: Some(0.0),
            y: 238.0,
            w: Some(506.0),
            h: 32.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "inline-block", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "baseline", "4px", "0px", "4px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "table",
            rel_x: Some(-253.0),
            y: 234.0,
            w: Some(1012.0),
            h: 79.0,
            styles: [
                "border-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "normal", "start", "table", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "baseline", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "tdcenter",
            rel_x: Some(0.0),
            y: 234.0,
            w: Some(506.0),
            h: 79.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "table-cell", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "tdright",
            rel_x: Some(506.0),
            y: 234.0,
            w: Some(253.0),
            h: 79.0,
            styles: [
                "content-box", "5px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-left", "table-cell", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "btnG",
            rel_x: Some(140.95),
            y: 278.0,
            w: Some(118.25),
            h: 30.0,
            styles: [
                "border-box", "1px", "6px", "1px", "6px", "0px", "0px", "0px", "0px",
                "none", "0px", "15px", "normal", "center", "inline-block", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "btnI",
            rel_x: Some(265.2),
            y: 278.0,
            w: Some(103.83),
            h: 30.0,
            styles: [
                "border-box", "1px", "6px", "1px", "6px", "0px", "0px", "0px", "0px",
                "none", "0px", "15px", "normal", "center", "inline-block", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "lsbb",
            rel_x: Some(139.95),
            y: 277.0,
            w: Some(120.25),
            h: 32.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "1px", "1px", "1px", "1px",
                "solid", "0px", "16px", "12.8px", "-webkit-center", "block", "static",
                "rgb(243, 245, 246)", "rgb(31, 31, 31)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "adv",
            rel_x: Some(519.0),
            y: 241.0,
            w: Some(240.0),
            h: 12.8,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "11px", "12.8px", "-webkit-left", "block", "static",
                "rgba(0, 0, 0, 0)", "rgb(21, 88, 214)", "baseline", "2px", "0px", "2px",
                "13px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "body",
            rel_x: None,
            y: 0.0,
            w: None,
            h: 444.47,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "normal", "start", "block", "static",
                "rgb(255, 255, 255)", "rgb(31, 31, 31)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "center",
            rel_x: None,
            y: 60.0,
            w: None,
            h: 384.47,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "normal", "-webkit-center", "block", "static",
                "rgba(0, 0, 0, 0)", "rgb(31, 31, 31)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
    ];
    let dark = [
        ExpectedElement {
            name: "q",
            rel_x: Some(0.0),
            y: 238.0,
            w: Some(502.0),
            h: 30.0,
            styles: [
                "content-box", "5px", "38px", "0px", "6px", "0px", "0px", "0px", "0px",
                "none", "8px", "18px", "normal", "start", "inline-block", "static",
                "rgb(54, 56, 64)", "rgb(232, 232, 232)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "tia",
            rel_x: Some(470.0),
            y: 242.0,
            w: Some(27.0),
            h: 23.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "block", "absolute",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "ds",
            rel_x: Some(0.0),
            y: 238.0,
            w: Some(502.0),
            h: 32.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "inline-block", "static",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "baseline", "4px", "0px", "4px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "table",
            rel_x: Some(-251.0),
            y: 234.0,
            w: Some(1004.0),
            h: 77.0,
            styles: [
                "border-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "normal", "start", "table", "static",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "baseline", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "tdcenter",
            rel_x: Some(0.0),
            y: 234.0,
            w: Some(502.0),
            h: 77.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "table-cell", "static",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "tdright",
            rel_x: Some(502.0),
            y: 234.0,
            w: Some(251.0),
            h: 77.0,
            styles: [
                "content-box", "5px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-left", "table-cell", "static",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "btnG",
            rel_x: Some(139.95),
            y: 277.0,
            w: Some(118.25),
            h: 30.0,
            styles: [
                "border-box", "1px", "6px", "1px", "6px", "0px", "0px", "0px", "0px",
                "none", "8px", "15px", "normal", "center", "inline-block", "static",
                "rgb(168, 199, 250)", "rgb(32, 33, 36)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "btnI",
            rel_x: Some(262.2),
            y: 277.0,
            w: Some(103.83),
            h: 30.0,
            styles: [
                "border-box", "1px", "6px", "1px", "6px", "0px", "0px", "0px", "0px",
                "none", "8px", "15px", "normal", "center", "inline-block", "static",
                "rgb(168, 199, 250)", "rgb(32, 33, 36)", "top", "0px", "0px", "0px", "0px",
                "sans-serif",
            ],
        },
        ExpectedElement {
            name: "lsbb",
            rel_x: Some(139.95),
            y: 277.0,
            w: Some(118.25),
            h: 30.0,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "12.8px", "-webkit-center", "block", "static",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "adv",
            rel_x: Some(515.0),
            y: 241.0,
            w: Some(238.0),
            h: 12.8,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "11px", "12.8px", "-webkit-left", "block", "static",
                "rgba(0, 0, 0, 0)", "rgb(153, 195, 255)", "baseline", "2px", "0px", "2px",
                "13px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "body",
            rel_x: None,
            y: 0.0,
            w: None,
            h: 442.47,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "normal", "start", "block", "static",
                "rgb(34, 36, 42)", "rgb(232, 232, 232)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
        ExpectedElement {
            name: "center",
            rel_x: None,
            y: 60.0,
            w: None,
            h: 382.47,
            styles: [
                "content-box", "0px", "0px", "0px", "0px", "0px", "0px", "0px", "0px",
                "none", "0px", "16px", "normal", "-webkit-center", "block", "static",
                "rgba(0, 0, 0, 0)", "rgb(232, 232, 232)", "baseline", "0px", "0px", "0px",
                "0px", "sans-serif",
            ],
        },
    ];

    for (file, dark_mode, expected) in [
        ("legacy_light.html", false, &light),
        ("legacy_dark.html", true, &dark),
    ] {
        let mut page = Page::open_google_fixture(file, dark_mode);
        let vp = page.app.chrome_layout.webpage_viewport;
        assert_eq!(
            (vp.width, vp.height),
            (1308.0, 748.0),
            "{file}: viewport must be 1308x748"
        );
        let raw = page.eval(GOOGLE_PROBE_JS);
        let metrics = parse_google_metrics(&raw);
        let q = metrics
            .get("q")
            .unwrap_or_else(|| panic!("{file}: missing q metrics\n{raw}"));
        for element in expected {
            assert_element(file, &metrics, q, element);
        }
        // The table centers in the page from the legacy `-webkit-center`
        // alignment (not from auto margins): computed margins stay 0px.
        let table = &metrics["table"];
        assert_close(
            &format!("{file} table horizontal center vs input[name=q]"),
            (table.x + table.w / 2.0) - (q.x + q.w / 2.0),
            0.0,
        );
    }
}

const SMART_CAPTCHA_HTML: &str =
    include_str!("../tools/visual_fixtures/smartcaptcha_task_image.html");

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

#[test]
fn smartcaptcha_task_image_paints_toned_icons_with_transparent_background() {
    let mut page = Page::open(&data_url(SMART_CAPTCHA_HTML), 800, 600);
    let start = Instant::now();
    let mut log = String::new();
    while start.elapsed() < Duration::from_secs(5) {
        log = page.eval("document.getElementById('log').textContent");
        if !log.is_empty() {
            break;
        }
        page.app.tick(&mut page.window);
        if page.app.needs_redraw {
            page.app.render_and_present(&mut page.window);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        log,
        "gco=source-in icon=223,223,224,255 empty=0,0,0,0 corner=0,0,0,0 rect=223,223,224,255 size=120x20"
    );

    let state = page.eval(
        r#"(function(){
            var cv=document.getElementById('tc'), img=document.getElementById('ti'), wrap=document.getElementById('wrap');
            var r=cv.getBoundingClientRect(), cs=getComputedStyle(cv), is=getComputedStyle(img);
            var ctx=cv.getContext('2d');
            var edge=ctx.getImageData(13,10,1,1).data;
            return [wrap.classList.contains('TaskImage_painted'), cv.width, cv.height,
                r.width.toFixed(2), r.height.toFixed(2), cs.color, cs.display, cs.visibility,
                is.visibility, edge.join(',')].join('|');
        })()"#,
    );
    assert_eq!(
        state,
        "true|120|20|120.00|20.00|rgb(223, 223, 224)|block|visible|hidden|223,223,224,250",
        "TaskImage painted state / computed color / alpha edge"
    );

    // The painted canvas is in the page frame: solid icon pixels are tinted
    // with --color-typo-primary, while transparent canvas areas reveal the
    // dark card background (#313036) instead of a filled white strip.
    page.app.tick(&mut page.window);
    page.app.render_and_present(&mut page.window);
    let rect: Vec<f32> = page
        .eval(
            "(function(){var r=document.getElementById('tc').getBoundingClientRect();return [r.x,r.y,r.width,r.height].join(',');})()",
        )
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert_eq!(&rect[2..], &[120.0, 20.0]);
    let at = |x: f32, y: f32| page.pixel(rect[0] + x, rect[1] + y);
    assert_eq!(at(20.0, 10.0), 0xdfdfe0, "circle icon pixel");
    assert_eq!(at(56.0, 10.0), 0xdfdfe0, "square icon pixel");
    assert_eq!(at(35.0, 10.0), 0x313036, "empty canvas pixel shows card background");
    assert_eq!(at(1.0, 1.0), 0x313036, "transparent canvas corner shows card background");
    assert_eq!(at(40.0, 10.0), 0x313036, "gap between icons is transparent");
}
