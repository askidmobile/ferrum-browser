//! Scroll-driven animations: `animation-timeline: scroll()/view()`, named
//! `scroll-timeline-*`/`view-timeline-*`, `animation-range*`, computed values,
//! scroll-driven paint updates, lifecycle events and interaction with
//! time-based animations.
use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::time::{Duration, Instant};

struct Harness {
    app: BrowserApp,
    window: PlatformWindow,
}

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

impl Harness {
    fn open(html: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 960,
            height: 640,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(960, 640, Some(&data_url(html)));
        let mut h = Self { app, window };
        h.settle();
        h
    }

    fn settle(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            self.app.tick(&mut self.window);
            self.app.render_and_present(&mut self.window);
            if !self.app.cur_tab().is_loading() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..2 {
            self.app.tick(&mut self.window);
            self.app.render_and_present(&mut self.window);
        }
    }

    fn eval(&mut self, script: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().expect("tab JS runtime");
        let val = js
            .eval_script(script)
            .unwrap_or_else(|e| panic!("JS error: {e}"));
        js.val_to_string(&val)
    }

    fn render(&mut self) {
        self.app.tick(&mut self.window);
        self.app.render_and_present(&mut self.window);
    }

    fn render_twice(&mut self) {
        self.render();
        self.render();
    }

    fn rgb_at(&self, x_css: f32, y_css: f32) -> (i32, i32, i32) {
        let vp = self.app.chrome_layout.webpage_viewport;
        let x = (vp.x + x_css).round() as usize;
        let y = (vp.y + y_css).round() as usize;
        assert!(
            x < self.app.painter.width as usize && y < self.app.painter.height as usize,
            "pixel ({x}, {y}) outside painter"
        );
        let p = self.app.painter.pixels[y * self.app.painter.width as usize + x];
        (
            ((p >> 16) & 0xFF) as i32,
            ((p >> 8) & 0xFF) as i32,
            (p & 0xFF) as i32,
        )
    }
}

fn parse_matrix_translate_x(transform: &str) -> f32 {
    let t = transform.trim();
    if t == "none" || t.is_empty() {
        return 0.0;
    }
    let inner = t
        .strip_prefix("matrix(")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or_else(|| panic!("unexpected transform: {transform}"));
    let values: Vec<f32> = inner
        .split(',')
        .filter_map(|part| part.trim().parse::<f32>().ok())
        .collect();
    assert_eq!(values.len(), 6, "2D matrix expected: {transform}");
    values[4]
}

fn parse_f32(raw: &str) -> f32 {
    raw.trim().parse::<f32>().unwrap_or_else(|_| panic!("not a number: {raw}"))
}

#[test]
fn scroll_root_timeline_changes_opacity_transform_and_paints_on_scroll() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        body { height: 3000px; background: rgb(255, 255, 255); }
        #box {
            position: fixed; left: 50px; top: 50px; width: 80px; height: 80px;
            background: rgb(200, 0, 0);
            animation: fade linear both;
            animation-timeline: scroll(root);
        }
        @keyframes fade {
            from { opacity: 1; transform: translateX(0px); }
            to { opacity: 0.5; transform: translateX(200px); }
        }
        @supports (animation-timeline: scroll()) {
            #box { outline-color: rgb(1, 2, 3); }
        }
    </style><div id="box"></div>"#;
    let mut h = Harness::open(html);
    let probe0 = h.eval(
        r#"(() => {
            window.__max = document.documentElement.scrollHeight - document.documentElement.clientHeight;
            window.scrollTo(0, 0);
            const cs = getComputedStyle(document.getElementById('box'));
            return [
                cs.animationTimeline,
                cs.animationRangeStart,
                cs.animationRangeEnd,
                cs.outlineColor,
                cs.opacity,
                window.__max > 1000,
            ].join('|');
        })()"#,
    );
    assert_eq!(probe0, "scroll(root)|normal|normal|rgb(1, 2, 3)|1|true");

    let half = h.eval(
        r#"(() => {
            window.scrollTo(0, Math.round(window.__max * 0.5));
            return [window.scrollY, window.__max].join('|');
        })()"#,
    );
    let parts: Vec<&str> = half.split('|').collect();
    let scroll_y = parse_f32(parts[0]);
    let max_scroll = parse_f32(parts[1]);
    let q = (scroll_y / max_scroll).clamp(0.0, 1.0);
    h.render();
    let mid = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('box')); return [cs.opacity, cs.transform].join('|'); })()",
    );
    let parts: Vec<&str> = mid.split('|').collect();
    let opacity = parse_f32(parts[0]);
    let tx = parse_matrix_translate_x(parts[1]);
    assert!(
        (opacity - (1.0 - 0.5 * q)).abs() < 0.06,
        "mid opacity {opacity} should follow scroll progress {q}"
    );
    assert!(
        (tx - 200.0 * q).abs() < 10.0,
        "mid translateX {tx} should follow scroll progress {q}"
    );
    // The animated transform/opacity must also reach the actual paint path:
    // box spans x=150..230 at half progress and is drawn translucent.
    let (r, g, b) = h.rgb_at(190.0, 90.0);
    assert!(
        r > 170 && g < 140 && g > 20 && b < 140 && b > 20,
        "scroll-driven opacity/transform did not repaint, got ({r}, {g}, {b})"
    );

    h.eval("window.scrollTo(0, window.__max); 0");
    h.render();
    let end = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('box')); return [window.scrollY, cs.opacity, cs.transform].join('|'); })()",
    );
    let parts: Vec<&str> = end.split('|').collect();
    let scroll_end = parse_f32(parts[0]);
    let opacity_end = parse_f32(parts[1]);
    let tx_end = parse_matrix_translate_x(parts[2]);
    assert!((scroll_end - max_scroll).abs() < 2.0);
    assert!((opacity_end - 0.5).abs() < 0.05, "end opacity {opacity_end}");
    assert!((tx_end - 200.0).abs() < 10.0, "end translateX {tx_end}");
    let (r, g, b) = h.rgb_at(290.0, 90.0);
    assert!(
        r > 200 && g > 80 && g < 190 && b > 80 && b < 190,
        "final half-opacity red box should blend with white, got ({r}, {g}, {b})"
    );

    // Scrolling back restores the start of the range.
    h.eval("window.scrollTo(0, 0); 0");
    h.render();
    let back = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('box')); return [cs.opacity, cs.transform].join('|'); })()",
    );
    let parts: Vec<&str> = back.split('|').collect();
    assert!((parse_f32(parts[0]) - 1.0).abs() < 0.04);
    assert!(parse_matrix_translate_x(parts[1]).abs() < 2.0);
}

#[test]
fn element_scroll_timelines_named_nearest_self_and_animation_range() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #scroller {
            position: relative; width: 200px; height: 200px; overflow: auto;
            scroll-timeline-name: --sc;
            scroll-timeline-axis: block;
        }
        #spacer { height: 1000px; }
        #named, #nearest, #ranged {
            position: absolute; left: 0; top: 0; width: 40px; height: 40px;
            background: rgb(180, 20, 20);
            animation: fade linear both;
        }
        #named { animation-timeline: --sc; }
        #nearest { animation-timeline: scroll(nearest); }
        #ranged {
            animation-timeline: scroll(nearest);
            animation-range: 25% 75%;
        }
        #selfport {
            position: absolute; left: 260px; top: 0; width: 100px; height: 100px;
            overflow: auto; background: rgb(0, 120, 0);
            animation: fade linear both;
            animation-timeline: scroll(self);
        }
        #selfspacer { height: 500px; }
        @keyframes fade {
            from { opacity: 1; transform: translateX(0px); }
            to { opacity: 0.5; transform: translateX(200px); }
        }
    </style>
    <div id="scroller">
        <div id="spacer"></div>
        <div id="named"></div>
        <div id="nearest"></div>
        <div id="ranged"></div>
    </div>
    <div id="selfport"><div id="selfspacer"></div></div>"#;
    let mut h = Harness::open(html);
    let probe = h.eval(
        r#"(() => {
            const sc = document.getElementById('scroller');
            sc.scrollTop = 400;
            const scs = getComputedStyle(sc);
            const named = getComputedStyle(document.getElementById('named'));
            const nearest = getComputedStyle(document.getElementById('nearest'));
            const ranged = getComputedStyle(document.getElementById('ranged'));
            const selfport = document.getElementById('selfport');
            selfport.scrollTop = 200;
            const selfs = getComputedStyle(selfport);
            return [
                scs.scrollTimelineName,
                scs.scrollTimelineAxis,
                named.animationTimeline,
                named.opacity,
                nearest.opacity,
                ranged.animationRangeStart,
                ranged.animationRangeEnd,
                ranged.opacity,
                selfs.opacity,
            ].join('|');
        })()"#,
    );
    let p: Vec<&str> = probe.split('|').collect();
    assert_eq!(p[0], "--sc");
    assert_eq!(p[1], "block");
    assert_eq!(p[2], "--sc");
    assert!(
        (parse_f32(p[3]) - 0.75).abs() < 0.04,
        "named scroll timeline opacity {} at half scroll",
        p[3]
    );
    assert!(
        (parse_f32(p[4]) - 0.75).abs() < 0.04,
        "nearest scroll() opacity {} at half scroll",
        p[4]
    );
    assert_eq!(p[5], "25%");
    assert_eq!(p[6], "75%");
    assert!(
        (parse_f32(p[7]) - 0.75).abs() < 0.04,
        "animation-range 25%..75% opacity {} at timeline midpoint",
        p[7]
    );
    assert!(
        (parse_f32(p[8]) - 0.75).abs() < 0.04,
        "scroll(self) opacity {} at half scroll",
        p[8]
    );
}

#[test]
fn view_timeline_progress_lifecycle_events_and_cancel() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        body { height: 2500px; }
        #viewel {
            position: absolute; left: 0; top: 700px; width: 100px; height: 100px;
            background: rgb(20, 20, 20);
            animation: reveal linear both;
            animation-timeline: view(block);
            animation-iteration-count: 2;
        }
        @keyframes reveal {
            from { opacity: 1; }
            to { opacity: 0.5; }
        }
    </style><div id="viewel"></div><script>
        window.__events = [];
        const el = document.getElementById('viewel');
        for (const name of ['animationstart', 'animationiteration', 'animationend', 'animationcancel']) {
            el.addEventListener(name, () => window.__events.push(name));
        }
    </script>"#;
    let mut h = Harness::open(html);
    h.render();
    let initial = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('viewel')); \
         return [cs.animationTimeline.indexOf('view(') === 0, cs.animationIterationCount, window.__events.indexOf('animationstart') >= 0].join('|'); })()",
    );
    assert_eq!(
        initial, "true|2|false",
        "view timeline should be parsed and not fire animationstart before entering viewport"
    );

    // First enter the active range (progress 0.25) so Chrome/spec fire animationstart.
    h.eval(
        r#"(() => {
            const el = document.getElementById('viewel');
            const V = window.innerHeight;
            const H = 100;
            const topDoc = el.getBoundingClientRect().top + window.scrollY;
            const rel = V - 0.25 * (V + H);
            const max = document.documentElement.scrollHeight - document.documentElement.clientHeight;
            window.scrollTo(0, Math.max(0, Math.min(max, topDoc - rel)));
            return 0;
        })()"#,
    );
    h.render();
    let entered = h.eval("window.__events.join(',')");
    assert!(
        entered.contains("animationstart") && !entered.contains("animationiteration"),
        "entering at progress 0.25 should fire animationstart without animationiteration, got {entered}"
    );

    let moved = h.eval(
        r#"(() => {
            const el = document.getElementById('viewel');
            const V = window.innerHeight;
            const H = 100;
            const topDoc = el.getBoundingClientRect().top + window.scrollY;
            const rel = V - 0.75 * (V + H);
            const max = document.documentElement.scrollHeight - document.documentElement.clientHeight;
            const target = Math.max(0, Math.min(max, topDoc - rel));
            window.scrollTo(0, target);
            return [topDoc, V, target].join('|');
        })()"#,
    );
    let _ = moved;
    h.render();
    let mid = h.eval(
        r#"(() => {
            const el = document.getElementById('viewel');
            const V = window.innerHeight;
            const H = 100;
            const p = Math.max(0, Math.min(1, (V - el.getBoundingClientRect().top) / (V + H)));
            const cs = getComputedStyle(el);
            const two = p * 2;
            const frac = two - Math.floor(two);
            const expected = 1 - 0.5 * (p >= 1 ? 1 : frac);
            return [p, cs.opacity, expected, window.__events.join(',')].join('|');
        })()"#,
    );
    let p: Vec<&str> = mid.split('|').collect();
    let progress = parse_f32(p[0]);
    let opacity = parse_f32(p[1]);
    let expected = parse_f32(p[2]);
    assert!(
        (opacity - expected).abs() < 0.06,
        "view() timeline opacity {opacity} expected {expected} at progress {progress}"
    );
    let events = p[3];
    assert!(
        events.contains("animationstart") && events.contains("animationiteration"),
        "iteration event missing at progress {progress}: {events}"
    );

    h.eval(
        "window.scrollTo(0, document.documentElement.scrollHeight - document.documentElement.clientHeight); 0",
    );
    h.render();
    let end = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('viewel')); \
         return [cs.opacity, window.__events.join(',')].join('|'); })()",
    );
    let p: Vec<&str> = end.split('|').collect();
    assert!((parse_f32(p[0]) - 0.5).abs() < 0.06, "end opacity {}", p[0]);
    assert!(
        p[1].contains("animationend"),
        "animationend missing after scrolling through the view range: {}",
        p[1]
    );

    // Return to the active range and cancel the animation by removing its name.
    h.eval(
        r#"(() => {
            const el = document.getElementById('viewel');
            const V = window.innerHeight;
            const H = 100;
            const topDoc = 700;
            const rel = V - 0.5 * (V + H);
            const max = document.documentElement.scrollHeight - document.documentElement.clientHeight;
            window.scrollTo(0, Math.max(0, Math.min(max, topDoc - rel)));
        })()"#,
    );
    h.render();
    h.eval("document.getElementById('viewel').style.animationName = 'none'; 0");
    h.render_twice();
    let events = h.eval("window.__events.join(',')");
    assert!(
        events.contains("animationcancel"),
        "removing the animated property at an active scroll position must fire animationcancel: {events}"
    );
}

#[test]
fn time_based_and_scroll_driven_animations_coexist() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        body { height: 2000px; }
        #mix {
            position: fixed; left: 20px; top: 20px; width: 60px; height: 60px;
            background: rgb(0, 120, 200);
            animation-name: pulse, slide;
            animation-duration: 300ms;
            animation-timing-function: linear;
            animation-fill-mode: both;
            animation-timeline: auto, scroll(root);
        }
        @keyframes pulse { from { opacity: 0; } to { opacity: 1; } }
        @keyframes slide { from { transform: translateX(0px); } to { transform: translateX(160px); } }
    </style><div id="mix"></div>"#;
    let mut h = Harness::open(html);
    let timeline = h.eval("getComputedStyle(document.getElementById('mix')).animationTimeline");
    assert_eq!(timeline, "auto, scroll(root)");
    // Let the time-based track reach its end (fill: both).
    std::thread::sleep(Duration::from_millis(450));
    h.render();
    let probe = h.eval(
        r#"(() => {
            window.__max = document.documentElement.scrollHeight - document.documentElement.clientHeight;
            window.scrollTo(0, Math.round(window.__max * 0.5));
            return [window.scrollY, window.__max, getComputedStyle(document.getElementById('mix')).opacity].join('|');
        })()"#,
    );
    let p: Vec<&str> = probe.split('|').collect();
    let q = (parse_f32(p[0]) / parse_f32(p[1])).clamp(0.0, 1.0);
    h.render();
    let result = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('mix')); return [cs.opacity, cs.transform].join('|'); })()",
    );
    let r: Vec<&str> = result.split('|').collect();
    assert!(
        (parse_f32(r[0]) - 1.0).abs() < 0.04,
        "time-based opacity track must still finish: {}",
        r[0]
    );
    assert!(
        (parse_matrix_translate_x(r[1]) - 160.0 * q).abs() < 10.0,
        "scroll-driven transform {} should follow scroll progress {q}",
        r[1]
    );
}

#[test]
fn logical_timeline_axes_follow_scroller_writing_mode() {
    use ferrum_css::timeline::TimelineAxis;
    use ferrum_css::WritingMode;
    assert!(!TimelineAxis::Block.horizontal(WritingMode::HorizontalTb));
    assert!(TimelineAxis::Inline.horizontal(WritingMode::HorizontalTb));
    assert!(TimelineAxis::Block.horizontal(WritingMode::VerticalRl));
    assert!(!TimelineAxis::Inline.horizontal(WritingMode::VerticalRl));
    assert!(TimelineAxis::Block.horizontal(WritingMode::VerticalLr));
    assert!(!TimelineAxis::Inline.horizontal(WritingMode::VerticalLr));
    assert!(TimelineAxis::X.horizontal(WritingMode::VerticalRl));
    assert!(!TimelineAxis::Y.horizontal(WritingMode::VerticalRl));
}

#[test]
fn paused_scroll_driven_animation_holds_progress_while_scrolling() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        body { height: 2000px; }
        #held, #api {
            position: fixed; left: 0; top: 0; width: 40px; height: 40px;
            animation: fade linear both;
            animation-timeline: scroll(root);
        }
        #held { animation-play-state: paused; }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style><div id="held"></div><div id="api"></div>"#;
    let mut h = Harness::open(html);
    h.render();
    h.eval("document.getElementById('api').getAnimations()[0].pause(); 0");
    h.eval(
        "window.scrollTo(0, (document.documentElement.scrollHeight - document.documentElement.clientHeight) * 0.5); 0",
    );
    h.render();
    let held = h.eval(
        "[getComputedStyle(document.getElementById('held')).opacity, \
          getComputedStyle(document.getElementById('api')).opacity].join('|')",
    );
    let p: Vec<&str> = held.split('|').collect();
    assert!(parse_f32(p[0]) < 0.05, "CSS paused scroll animation must hold 0: {held}");
    assert!(parse_f32(p[1]) < 0.05, "JS paused scroll animation must hold 0: {held}");

    h.eval("document.getElementById('api').getAnimations()[0].play(); 0");
    h.render();
    let resumed = parse_f32(&h.eval("getComputedStyle(document.getElementById('api')).opacity"));
    assert!(
        (resumed - 0.5).abs() < 0.08,
        "resumed scroll animation must jump to current scroll progress (~0.5), got {resumed}"
    );
}

#[test]
fn reversed_scroll_axis_progress_goes_from_zero_to_one() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 100px; overflow: auto;
            writing-mode: vertical-rl;
            animation: fade linear both;
            animation-timeline: scroll(self block);
        }
        #wide { width: 600px; height: 100px; }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style><div id="sc"><div id="wide"></div></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let start = parse_f32(&h.eval("getComputedStyle(document.getElementById('sc')).opacity"));
    assert!(
        start < 0.05,
        "vertical-rl scroll(self block) at origin 0 must start at progress 0, got {start}"
    );
    h.eval("document.getElementById('sc').scrollLeft = -400; 0");
    h.render();
    let end = parse_f32(&h.eval("getComputedStyle(document.getElementById('sc')).opacity"));
    assert!(
        end > 0.95,
        "vertical-rl scroll(self block) at negative end must reach progress 1, got {end}"
    );
}

#[test]
fn reversed_view_timeline_progress_goes_from_zero_to_one() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 100px; overflow: auto;
            writing-mode: vertical-rl;
        }
        #spacer { width: 200px; height: 100px; }
        #subj {
            width: 100px; height: 100px;
            background: rgb(20, 120, 220);
            animation: fade linear both;
            animation-timeline: view(block);
        }
        #tail { width: 200px; height: 100px; }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style><div id="sc"><div id="spacer"></div><div id="subj"></div><div id="tail"></div></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let start = parse_f32(&h.eval("getComputedStyle(document.getElementById('subj')).opacity"));
    assert!(
        start < 0.05,
        "vertical-rl view(block) subject offscreen left must start at progress 0, got {start}"
    );
    h.eval("document.getElementById('sc').scrollLeft = -150; 0");
    h.render();
    let mid = parse_f32(&h.eval("getComputedStyle(document.getElementById('subj')).opacity"));
    assert!(
        (mid - 0.5).abs() < 0.08,
        "scrolling left in vertical-rl view(block) must reach ~0.5 at -150, got {mid}"
    );
    h.eval("document.getElementById('sc').scrollLeft = -300; 0");
    h.render();
    let end = parse_f32(&h.eval("getComputedStyle(document.getElementById('subj')).opacity"));
    assert!(
        end > 0.95,
        "scrolling to negative end must reach progress 1, got {end}"
    );
}

#[test]
fn named_timeline_lists_and_view_range_edges_and_negative_inset() {
    use ferrum_css::timeline::{RangeName, ViewRangeGeometry};
    let approx = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4;
    let normal = ViewRangeGeometry { viewport: 200.0, subject: 100.0 };
    assert!(approx(normal.named_fraction(RangeName::Entry), (0.0, 1.0 / 3.0)));
    assert!(approx(normal.named_fraction(RangeName::Exit), (2.0 / 3.0, 1.0)));
    assert!(approx(normal.named_fraction(RangeName::EntryCrossing), (0.0, 1.0 / 3.0)));
    assert!(approx(normal.named_fraction(RangeName::ExitCrossing), (2.0 / 3.0, 1.0)));
    assert!(approx(normal.named_fraction(RangeName::Contain), (1.0 / 3.0, 2.0 / 3.0)));
    let oversized = ViewRangeGeometry { viewport: 100.0, subject: 200.0 };
    assert!(approx(oversized.named_fraction(RangeName::Entry), (0.0, 1.0 / 3.0)));
    assert!(approx(oversized.named_fraction(RangeName::Exit), (2.0 / 3.0, 1.0)));
    assert!(approx(oversized.named_fraction(RangeName::EntryCrossing), (0.0, 2.0 / 3.0)));
    assert!(approx(oversized.named_fraction(RangeName::ExitCrossing), (1.0 / 3.0, 1.0)));
    assert!(approx(oversized.named_fraction(RangeName::Contain), (1.0 / 3.0, 2.0 / 3.0)));

    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 200px; overflow: auto;
            scroll-timeline-name: --first, --second;
            scroll-timeline-axis: block, inline;
            view-timeline-name: --va, --vb;
            view-timeline-axis: block, inline;
            view-timeline-inset: 10px, -20px;
        }
        #wide { width: 600px; height: 200px; }
        #target {
            width: 40px; height: 40px;
            animation: fade linear both;
            animation-timeline: --second;
        }
        #vp {
            width: 200px; height: 200px; overflow: auto;
        }
        #spacer { width: 200px; height: 250px; }
        #neg {
            width: 200px; height: 100px;
            animation: fade linear both;
            animation-timeline: view(block -50px);
        }
        #tail { width: 200px; height: 400px; }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style>
    <div id="sc"><div id="wide"><div id="target"></div></div></div>
    <div id="vp"><div id="spacer"></div><div id="neg"></div><div id="tail"></div></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let meta = h.eval(
        "(() => { const cs = getComputedStyle(document.getElementById('sc')); \
         return [cs.scrollTimelineName, cs.scrollTimelineAxis, cs.viewTimelineName, cs.viewTimelineAxis, cs.viewTimelineInset].join('|'); })()",
    );
    assert_eq!(meta, "--first, --second|block, inline|--va, --vb|block, inline|10px, -20px");
    h.eval("document.getElementById('sc').scrollLeft = 200; 0");
    h.render();
    let second_mid = parse_f32(&h.eval("getComputedStyle(document.getElementById('target')).opacity"));
    assert!(
        (second_mid - 0.5).abs() < 0.08,
        "second declared scroll-timeline (--second inline) at scrollLeft=200 must reach ~0.5, got {second_mid}"
    );
    h.eval("document.getElementById('vp').scrollTop = 50; 0");
    h.render();
    let neg_early = parse_f32(&h.eval("getComputedStyle(document.getElementById('neg')).opacity"));
    assert!(
        (neg_early - 0.125).abs() < 0.05,
        "negative view-timeline-inset (-50px) must start advancing before port edge (~0.125), got {neg_early}"
    );
    h.eval("document.getElementById('vp').scrollTop = 200; 0");
    h.render();
    let neg_mid = parse_f32(&h.eval("getComputedStyle(document.getElementById('neg')).opacity"));
    assert!(
        (neg_mid - 0.5).abs() < 0.06,
        "negative view-timeline-inset (-50px) at scrollTop=200 must reach ~0.5, got {neg_mid}"
    );
}

#[test]
fn named_timelines_match_case_sensitively() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 100px; overflow: auto;
            scroll-timeline-name: --Progress;
            scroll-timeline-axis: inline;
        }
        #wide { width: 600px; height: 100px; }
        #hit, #miss, #vhit, #vmiss {
            width: 40px; height: 20px; opacity: 1;
            animation: dim linear both;
        }
        #hit { animation-timeline: --Progress; }
        #miss { animation-timeline: --progress; }
        #vwrap {
            width: 200px; height: 200px; overflow: auto;
        }
        #vsubj {
            width: 100px; height: 100px;
            view-timeline-name: --Card;
            view-timeline-axis: block;
        }
        #vhit { animation-timeline: --Card; }
        #vmiss { animation-timeline: --card; }
        @keyframes dim { from { opacity: 0; } to { opacity: 0.5; } }
    </style>
    <div id="sc"><div id="wide"><div id="hit"></div><div id="miss"></div></div></div>
    <div id="vwrap"><div id="vsubj"><div id="vhit"></div><div id="vmiss"></div></div></div>"#;
    let mut h = Harness::open(html);
    h.eval("document.getElementById('sc').scrollLeft = 200; 0");
    h.render();
    let res = h.eval(
        "[getComputedStyle(document.getElementById('hit')).opacity, \
          getComputedStyle(document.getElementById('miss')).opacity, \
          getComputedStyle(document.getElementById('vhit')).opacity, \
          getComputedStyle(document.getElementById('vmiss')).opacity].join('|')",
    );
    let p: Vec<&str> = res.split('|').collect();
    let hit = parse_f32(p[0]);
    let miss = parse_f32(p[1]);
    let vhit = parse_f32(p[2]);
    let vmiss = parse_f32(p[3]);
    assert!((hit - 0.25).abs() < 0.05, "exact --Progress must animate (~0.25), got {hit}");
    assert!((miss - 1.0).abs() < 0.05, "mismatched --progress must stay inactive (1), got {miss}");
    assert!(vhit < 0.9, "exact --Card view-timeline must be active, got {vhit}");
    assert!((vmiss - 1.0).abs() < 0.05, "mismatched --card view-timeline must stay inactive (1), got {vmiss}");
}

#[test]
fn view_timeline_auto_inset_uses_scroll_padding() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc {
            width: 200px; height: 200px; overflow: auto;
            scroll-padding-top: 50px;
            scroll-padding-bottom: 50px;
        }
        #spacer { width: 200px; height: 150px; }
        #subj {
            width: 200px; height: 100px;
            animation: fade linear both;
            animation-timeline: view(block);
        }
        #tail { width: 200px; height: 400px; }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style><div id="sc"><div id="spacer"></div><div id="subj"></div><div id="tail"></div></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let start = parse_f32(&h.eval("getComputedStyle(document.getElementById('subj')).opacity"));
    assert!(
        start < 0.05,
        "view(block) with scroll-padding 50px must still be at 0 when subject is at y=150, got {start}"
    );
    h.eval("document.getElementById('sc').scrollTop = 100; 0");
    h.render();
    let mid = parse_f32(&h.eval("getComputedStyle(document.getElementById('subj')).opacity"));
    assert!(
        (mid - 0.5).abs() < 0.06,
        "view(block) with scroll-padding 50px at scrollTop=100 must be ~0.5, got {mid}"
    );
    h.eval("document.getElementById('sc').scrollTop = 200; 0");
    h.render();
    let end = parse_f32(&h.eval("getComputedStyle(document.getElementById('subj')).opacity"));
    assert!(
        end > 0.95,
        "view(block) with scroll-padding 50px at scrollTop=200 must reach 1, got {end}"
    );
}

#[test]
fn view_timeline_out_of_range_respects_fill_mode() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; padding: 0; }
        #sc { width: 200px; height: 200px; overflow: auto; }
        #spacer { width: 200px; height: 300px; }
        #none, #both {
            width: 200px; height: 100px; opacity: 1;
            animation-name: fade;
            animation-timing-function: linear;
            animation-timeline: view(block);
        }
        #none { animation-fill-mode: none; }
        #both { animation-fill-mode: both; }
        #tail { width: 200px; height: 600px; }
        @keyframes fade { from { opacity: 0; } to { opacity: 0.2; } }
    </style><div id="sc"><div id="spacer"></div><div id="none"></div><div id="both"></div><div id="tail"></div></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let below = h.eval(
        "[getComputedStyle(document.getElementById('none')).opacity, \
          getComputedStyle(document.getElementById('both')).opacity].join('|')",
    );
    let bp: Vec<&str> = below.split('|').collect();
    assert!((parse_f32(bp[0]) - 1.0).abs() < 0.05, "fill:none below range must keep underlying 1, got {below}");
    assert!(parse_f32(bp[1]) < 0.05, "fill:both below range must hold 0, got {below}");

    h.eval("document.getElementById('sc').scrollTop = 700; 0");
    h.render();
    let above = h.eval(
        "[getComputedStyle(document.getElementById('none')).opacity, \
          getComputedStyle(document.getElementById('both')).opacity].join('|')",
    );
    let ap: Vec<&str> = above.split('|').collect();
    assert!((parse_f32(ap[0]) - 1.0).abs() < 0.05, "fill:none above range must keep underlying 1, got {above}");
    assert!((parse_f32(ap[1]) - 0.2).abs() < 0.05, "fill:both above range must hold 0.2, got {above}");
}

#[test]
fn document_element_overflow_drives_scroll_and_named_timelines() {
    let html = r#"<!doctype html><style>
        html {
            overflow-y: scroll;
            height: 2000px;
            scroll-timeline-name: --rootsc;
            scroll-timeline-axis: block;
            animation: fade linear both;
            animation-timeline: scroll(self);
        }
        body { margin: 0; }
        #anon, #named, #named_fn {
            position: fixed; left: 0; top: 0; width: 40px; height: 40px;
            animation: fade linear both;
        }
        #anon { animation-timeline: scroll(); }
        #named { animation-timeline: --rootsc; }
        #named_fn { animation-timeline: scroll(--rootsc); }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style><div id="anon"></div><div id="named"></div><div id="named_fn"></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let max = parse_f32(&h.eval(
        "document.documentElement.scrollHeight - document.documentElement.clientHeight",
    ));
    assert!(max > 100.0, "expected scrollable root document, max={max}");
    h.eval(&format!("window.scrollTo(0, {}); 0", max * 0.5));
    h.render();
    let res = h.eval(
        "[getComputedStyle(document.getElementById('anon')).opacity, \
          getComputedStyle(document.getElementById('named')).opacity, \
          getComputedStyle(document.getElementById('named_fn')).opacity, \
          getComputedStyle(document.documentElement).opacity].join('|')",
    );
    let p: Vec<&str> = res.split('|').collect();
    for (label, raw) in [
        ("scroll()", p[0]),
        ("--rootsc", p[1]),
        ("scroll(--rootsc)", p[2]),
        ("scroll(self) on html", p[3]),
    ] {
        let v = parse_f32(raw);
        assert!(
            (v - 0.5).abs() < 0.06,
            "{label} opacity at root midpoint expected ~0.5, got {v} (all={res})"
        );
    }
}

#[test]
fn animation_range_shorthand_omitted_end_defaults_to_same_named_range() {
    let html = r#"<!doctype html><style>
        #a { animation-name: fade; animation-timeline: view(); animation-range: entry; }
        #b { animation-name: fade; animation-timeline: view(); animation-range: entry 20%; }
        #c { animation-name: fade; animation-timeline: view(); animation-range: 50%; }
        #d { animation-name: fade; animation-timeline: view(); animation-range: contain 10%; }
        @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
    </style><div id="a"></div><div id="b"></div><div id="c"></div><div id="d"></div>"#;
    let mut h = Harness::open(html);
    h.render();
    let res = h.eval(
        "['a','b','c','d'].map(id => { const cs = getComputedStyle(document.getElementById(id)); \
          return cs.animationRangeStart + ',' + cs.animationRangeEnd; }).join('|')",
    );
    assert_eq!(res, "entry,entry|entry 20%,entry|50%,normal|contain 10%,contain");
}
