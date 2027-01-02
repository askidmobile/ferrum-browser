//! Same-document View Transitions: snapshots, cross-fade/transform painting,
//! pseudo-element cascade, promises, duplicates, callback errors, skip and
//! `prefers-reduced-motion`.
use ferrum_browser::app::BrowserApp;
use ferrum_browser::storage::ReducedMotionPreference;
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
        let mut app = BrowserApp::new_isolated(960, 640, Some(&data_url(html)));
        // Ignore the host OS reduced-motion setting unless a test enables it explicitly.
        app.set_reduced_motion(ReducedMotionPreference::Off);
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

#[test]
fn view_transition_captures_old_and_new_snapshots_and_crossfades() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; height: 100%; background: rgb(255, 255, 255); }
        #card {
            position: absolute; left: 40px; top: 40px; width: 80px; height: 80px;
            background: rgb(220, 30, 30);
            view-transition-name: card;
            view-transition-class: fade;
        }
        ::view-transition-group(card) {
            animation-duration: 3000ms;
            animation-timing-function: linear;
        }
        ::view-transition-old(card), ::view-transition-new(card) {
            animation-duration: 3000ms;
            animation-timing-function: linear;
        }
    </style><div id="card"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        r#"
        window.__log = [];
        window.__vt = document.startViewTransition(() => {
            window.__updatedBefore = window.__updated === true;
            window.__updated = true;
            document.getElementById('card').style.background = 'rgb(30, 60, 220)';
        });
        window.__vt.types.add('slide');
        window.__vt.types.add('slide');
        window.__typesSize = window.__vt.types.size;
        window.__typesHas = window.__vt.types.has('slide');
        window.__vt.updateCallbackDone.then(
            () => window.__log.push('updated:' + (window.__updated === true)),
            e => window.__log.push('updatedErr:' + e.name)
        );
        window.__vt.ready.then(
            () => window.__log.push('ready'),
            e => window.__log.push('readyErr:' + e.name)
        );
        window.__vt.finished.then(
            () => window.__log.push('finished'),
            e => window.__log.push('finishedErr:' + e.name)
        );
        window.__supports = [
            CSS.supports('view-transition-name', 'card'),
            CSS.supports('view-transition-class', 'fade slide'),
            CSS.supports('animation-timeline', 'scroll()'),
            CSS.supports('animation-range', 'entry 0% cover 50%'),
            CSS.supports('animation-timeline', 'not-a-timeline'),
        ].join(',');
        0"#,
    );
    assert_eq!(h.eval("window.__updatedBefore"), "false");
    assert_eq!(h.eval("window.__updated"), "true");
    assert_eq!(h.eval("window.__typesSize"), "1");
    assert_eq!(h.eval("window.__typesHas"), "true");
    assert_eq!(h.eval("window.__supports"), "true,true,true,true,false");
    let log = h.eval("window.__log.join('|')");
    assert!(
        log.contains("updated:true") && log.contains("ready") && !log.contains("finished"),
        "unexpected transition log: {log}"
    );
    assert_eq!(
        h.eval(
            "(() => { const cs = getComputedStyle(document.getElementById('card')); \
             return [cs.viewTransitionName, cs.viewTransitionClass].join('|'); })()"
        ),
        "card|fade"
    );

    // First painted frame: the old red snapshot covers the live blue card.
    h.render();
    let first = h.rgb_at(80.0, 80.0);
    let (r, g, b) = first;
    assert!(
        r > 140 && g < 110 && b < 120 && r > b + 25,
        "view transition must start from the red snapshot, got ({r}, {g}, {b})"
    );

    // Mid-transition: neither endpoint color, showing a real cross-fade.
    std::thread::sleep(Duration::from_millis(400));
    h.render();
    let (r, g, b) = h.rgb_at(80.0, 80.0);
    let shift = (first.0 - r).abs() + (first.2 - b).abs();
    assert!(
        r > 30 && r < 220 && b > 35 && b < 220 && g < 140 && shift > 25,
        "cross-fade midpoint should blend old red and new blue, got ({r}, {g}, {b}) from {first:?}"
    );

    // Skipping ends immediately and removes the overlay on the next full paint.
    h.eval("window.__vt.skipTransition(); 0");
    h.render();
    let log = h.eval("window.__log.join('|')");
    assert!(log.contains("finished"), "skipTransition must resolve finished: {log}");
    let (r, g, b) = h.rgb_at(80.0, 80.0);
    assert!(
        r < 70 && g > 20 && b > 170,
        "after skip the new blue page must be visible, got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_duplicate_names_errors_skip_and_transform() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #a, #b { position: absolute; top: 10px; width: 30px; height: 30px; background: rgb(200, 0, 0); }
        #a { left: 10px; view-transition-name: dup; }
        #b { left: 60px; view-transition-name: dup; }
        #hero { position: absolute; left: 40px; top: 100px; width: 80px; height: 80px;
                background: rgb(220, 30, 30); view-transition-name: auto; }
        #other { position: absolute; left: 10px; top: 200px; width: 20px; height: 20px;
                 background: rgb(10, 160, 10); view-transition-name: none; }
    </style><div id="a"></div><div id="b"></div><div id="hero"></div><div id="other"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        r#"
        window.__log = [];
        window.__vt = document.startViewTransition(() => {
            window.__ran = (window.__ran || 0) + 1;
        });
        window.__vt.types.add('t1');
        window.__vt.types.add('t2');
        window.__vt.types.delete('t1');
        window.__typesState = [window.__vt.types.size, window.__vt.types.has('t1'), window.__vt.types.has('t2')].join(',');
        window.__vt.updateCallbackDone.then(
            () => window.__log.push('done'),
            e => window.__log.push('doneErr:' + e.name)
        );
        window.__vt.ready.then(
            () => window.__log.push('ready'),
            e => window.__log.push('readyErr:' + e.name)
        );
        window.__vt.finished.then(
            () => window.__log.push('finished'),
            e => window.__log.push('finishedErr:' + e.name)
        );
        window.__names = [
            getComputedStyle(document.getElementById('a')).viewTransitionName,
            getComputedStyle(document.getElementById('hero')).viewTransitionName,
            getComputedStyle(document.getElementById('other')).viewTransitionName,
        ].join(',');
        0"#,
    );
    assert_eq!(h.eval("window.__ran"), "1");
    assert_eq!(h.eval("window.__typesState"), "1,false,true");
    assert_eq!(h.eval("window.__names"), "dup,auto,none");
    let log = h.eval("window.__log.join('|')");
    assert!(
        log.contains("done") && log.contains("readyErr:InvalidStateError") && log.contains("finished"),
        "duplicate view-transition-name must skip with InvalidStateError: {log}"
    );

    // Clear duplicate names and verify a throwing update callback rejects
    // updateCallbackDone/ready but still settles finished.
    h.eval(
        r#"
        document.getElementById('a').style.viewTransitionName = 'none';
        document.getElementById('b').style.viewTransitionName = 'none';
        window.__log = [];
        window.__vt2 = document.startViewTransition(() => { throw new Error('boom'); });
        window.__vt2.updateCallbackDone.then(
            () => window.__log.push('done'),
            e => window.__log.push('doneErr:' + e.message)
        );
        window.__vt2.ready.then(
            () => window.__log.push('ready'),
            e => window.__log.push('readyErr:' + e.name + ':' + e.message)
        );
        window.__vt2.finished.then(
            () => window.__log.push('finished'),
            e => window.__log.push('finishedErr:' + e.name + ':' + e.message)
        );
        0"#,
    );
    let log = h.eval("window.__log.join('|')");
    assert!(
        log.contains("doneErr:boom")
            && log.contains("readyErr:Error:boom")
            && log.contains("finishedErr:Error:boom"),
        "throwing update callback promises mismatch: {log}"
    );

    // skipTransition before the update callback microtask: callback still runs,
    // ready rejects with AbortError and finished resolves.
    h.eval(
        r#"
        window.__log = [];
        window.__ran3 = 0;
        window.__vt3 = document.startViewTransition(() => { window.__ran3++; });
        window.__vt3.skipTransition();
        window.__vt3.ready.then(
            () => window.__log.push('ready'),
            e => window.__log.push('readyErr:' + e.name)
        );
        window.__vt3.finished.then(
            () => window.__log.push('finished'),
            e => window.__log.push('finishedErr:' + e.name)
        );
        0"#,
    );
    h.render();
    assert_eq!(h.eval("window.__ran3"), "1");
    let log = h.eval("window.__log.join('|')");
    assert!(
        log.contains("readyErr:AbortError") && log.contains("finished"),
        "skipTransition promise ordering mismatch: {log}"
    );

    // Geometry/transform paint: translate the old hero snapshot 100px right
    // while the live page shows the new blue box at the original position.
    let html2 = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #hero { position: absolute; left: 40px; top: 40px; width: 80px; height: 80px;
                background: rgb(220, 30, 30); view-transition-name: auto; }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-group(hero) { transform: translateX(100px); }
        ::view-transition-old(root), ::view-transition-new(root),
        ::view-transition-old(hero), ::view-transition-new(hero) {
            animation-name: none;
        }
        ::view-transition-old(root), ::view-transition-new(root) { opacity: 0; }
        ::view-transition-old(hero) { opacity: 1; }
        ::view-transition-new(hero) { opacity: 0; }
    </style><div id="hero"></div>"#;
    let mut h2 = Harness::open(html2);
    h2.eval(
        r#"
        window.__vt = document.startViewTransition(() => {
            document.getElementById('hero').style.background = 'rgb(30, 60, 220)';
        });
        0"#,
    );
    h2.render();
    let (r, g, b) = h2.rgb_at(180.0, 80.0);
    assert!(
        r > 170 && g < 90 && b < 90,
        "translated old snapshot must appear at x=180, got ({r}, {g}, {b})"
    );
    let (r, g, b) = h2.rgb_at(80.0, 80.0);
    assert!(
        r > 200 && g > 200 && b > 200,
        "participating #hero must be suppressed at its live box while animating, got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_reduced_motion_skips_the_animation() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #card { position: absolute; left: 40px; top: 40px; width: 80px; height: 80px;
                background: rgb(220, 30, 30); view-transition-name: card; }
        ::view-transition-old(*), ::view-transition-new(*), ::view-transition-group(*) {
            animation-duration: 4000ms;
        }
    </style><div id="card"></div>"#;
    let mut h = Harness::open(html);
    h.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    h.settle();
    h.eval(
        r#"
        window.__log = [];
        window.__vt = document.startViewTransition(() => {
            document.getElementById('card').style.background = 'rgb(30, 60, 220)';
        });
        window.__vt.ready.then(
            () => window.__log.push('ready'),
            e => window.__log.push('readyErr:' + e.name)
        );
        window.__vt.finished.then(
            () => window.__log.push('finished'),
            e => window.__log.push('finishedErr:' + e.name)
        );
        0"#,
    );
    let log = h.eval("window.__log.join('|')");
    assert!(
        log.contains("ready") && log.contains("finished"),
        "reduced motion must resolve ready/finished immediately: {log}"
    );
    h.render();
    let (r, g, b) = h.rgb_at(80.0, 80.0);
    assert!(
        r < 70 && b > 170,
        "reduced motion must paint the new state without an overlay, got ({r}, {g}, {b})"
    );
}

#[test]
fn skipped_async_transition_does_not_cross_complete_next_transition() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #box { width: 40px; height: 40px; background: red; }
    </style><div id="box"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        r#"
        window.__events = [];
        window.__resA = null;
        window.__resB = null;
        const vtA = document.startViewTransition(() => new Promise(r => { window.__resA = r; }));
        vtA.ready.then(() => __events.push('A:ready'), e => __events.push('A:readyErr:' + e.name));
        vtA.finished.then(() => __events.push('A:finished'));
        vtA.skipTransition();
        window.__vtB = null;
        0"#,
    );
    h.render();
    h.eval(
        r#"
        const vtB = document.startViewTransition(() => new Promise(r => { window.__resB = r; }));
        vtB.ready.then(() => __events.push('B:ready'), e => __events.push('B:readyErr:' + e.name));
        vtB.finished.then(() => __events.push('B:finished'));
        window.__vtB = vtB;
        0"#,
    );
    h.render();
    h.eval("window.__resA && window.__resA(); 0");
    h.render();
    let mid = h.eval("window.__events.join('|')");
    assert!(
        mid.contains("A:readyErr:AbortError") && mid.contains("A:finished") && !mid.contains("B:ready"),
        "settling skipped A must not settle B: {mid}"
    );
    h.eval("window.__resB && window.__resB(); 0");
    h.render();
    let after = h.eval("window.__events.join('|')");
    assert!(
        after.contains("B:ready"),
        "B must resolve independently once its own promise settles: {after}"
    );
}

#[test]
fn named_participant_is_excluded_from_root_snapshot() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #hero { position: absolute; left: 40px; top: 40px; width: 80px; height: 80px;
                background: rgb(220, 30, 30); view-transition-name: hero; }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(root), ::view-transition-new(root),
        ::view-transition-old(hero), ::view-transition-new(hero) {
            animation-name: none;
        }
        ::view-transition-old(root) { opacity: 1; }
        ::view-transition-new(root), ::view-transition-old(hero), ::view-transition-new(hero) {
            opacity: 0;
        }
    </style><div id="hero"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        r#"
        window.__vt = document.startViewTransition(() => {
            document.getElementById('hero').style.left = '240px';
        });
        0"#,
    );
    h.render();
    let (r, g, b) = h.rgb_at(80.0, 80.0);
    assert!(
        r > 200 && g > 200 && b > 200,
        "old root snapshot must exclude named participant #hero, got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_preserves_participant_paint_order() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #a { position: absolute; left: 20px; top: 20px; width: 80px; height: 80px;
             background: rgb(220, 30, 30); z-index: 10; view-transition-name: a; }
        #z { position: absolute; left: 20px; top: 20px; width: 80px; height: 80px;
             background: rgb(30, 60, 220); z-index: 0; view-transition-name: z; }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(*), ::view-transition-new(*) { animation-name: none; }
        ::view-transition-old(root), ::view-transition-new(root) { opacity: 0; }
        ::view-transition-old(a), ::view-transition-old(z) { opacity: 1; }
        ::view-transition-new(a), ::view-transition-new(z) { opacity: 0; }
    </style><div id="a"></div><div id="z"></div>"#;
    let mut h = Harness::open(html);
    h.eval("window.__vt = document.startViewTransition(() => {}); 0");
    h.render();
    let (r, g, b) = h.rgb_at(60.0, 60.0);
    assert!(
        r > 170 && g < 90 && b < 90,
        "z-index:10 participant 'a' must paint above 'z' despite name order, got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_cross_fade_uses_isolated_plus_lighter() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 0, 0); }
        ::view-transition-group(root), ::view-transition-image-pair(root) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(root) { animation-name: none; opacity: 0.5; }
        ::view-transition-new(root) { animation-name: none; opacity: 0.5; }
    </style>"#;
    let mut h = Harness::open(html);
    h.eval(
        "window.__vt = document.startViewTransition(() => { \
            document.documentElement.style.background = 'rgb(0, 0, 255)'; \
            document.body.style.background = 'rgb(0, 0, 255)'; \
        }); 0",
    );
    h.render();
    let (r, g, b) = h.rgb_at(60.0, 60.0);
    assert!(
        (r - 128).abs() <= 4 && g <= 4 && (b - 128).abs() <= 4,
        "isolated plus-lighter cross-fade of red and blue at 0.5/0.5 must be ~(128, 0, 128), got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_skip_inside_update_callback_settles_properly() {
    let html = r#"<!doctype html><body><div id="x"></div></body>"#;
    let mut h = Harness::open(html);
    h.eval(
        r#"
        window.__log = [];
        window.__vt = document.startViewTransition(() => {
            window.__log.push('cb');
            window.__vt.skipTransition();
        });
        window.__vt.ready.catch(e => window.__log.push('ready:' + e.name));
        window.__vt.updateCallbackDone.then(() => window.__log.push('done'));
        window.__vt.finished.then(() => window.__log.push('fin'));
        0"#,
    );
    h.render();
    let log = h.eval("window.__log.join('|')");
    assert_eq!(log, "cb|ready:AbortError|done|fin");
}

#[test]
fn view_transition_captures_nested_named_participant() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #outer { position: absolute; left: 0; top: 0; width: 200px; height: 200px;
                 background: rgb(220, 30, 30); view-transition-name: outer; }
        #inner { position: absolute; left: 40px; top: 40px; width: 80px; height: 80px;
                 background: rgb(30, 60, 220); view-transition-name: inner; }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(*), ::view-transition-new(*) { animation-name: none; }
        ::view-transition-old(root), ::view-transition-new(root),
        ::view-transition-old(outer), ::view-transition-new(outer),
        ::view-transition-new(inner) { opacity: 0; }
        ::view-transition-old(inner) { opacity: 1; }
    </style><div id="outer"><div id="inner"></div></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        "window.__vt = document.startViewTransition(() => { \
            document.getElementById('inner').style.background = 'rgb(20, 180, 40)'; \
        }); 0",
    );
    h.render();
    let (r, g, b) = h.rgb_at(80.0, 80.0);
    assert!(
        b > 170 && r < 90 && g < 90,
        "nested named participant #inner must capture visibly inside named #outer, got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_snapshot_preserves_ink_overflow() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #hero {
            position: absolute; left: 20px; top: 20px; width: 60px; height: 60px;
            background: rgb(20, 20, 20);
            box-shadow: 40px 0 0 0 rgb(220, 30, 30);
            view-transition-name: hero;
        }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(*), ::view-transition-new(*) { animation-name: none; }
        ::view-transition-old(root), ::view-transition-new(root),
        ::view-transition-new(hero) { opacity: 0; }
        ::view-transition-old(hero) { opacity: 1; }
    </style><div id="hero"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        "window.__vt = document.startViewTransition(() => { \
            document.getElementById('hero').style.boxShadow = 'none'; \
        }); 0",
    );
    h.render();
    let (r, g, b) = h.rgb_at(100.0, 50.0);
    assert!(
        r > 170 && g < 90 && b < 90,
        "old participant snapshot must preserve outer box-shadow ink overflow at (100,50), got ({r}, {g}, {b})"
    );
}

#[test]
fn view_transition_respects_root_name_none_and_thenable_callback() {
    let html = r#"<!doctype html><style>
        :root { view-transition-name: none; background: rgb(255, 255, 255); }
        body { margin: 0; }
        #alias {
            position: absolute; left: 20px; top: 20px; width: 80px; height: 80px;
            background: rgb(220, 30, 30);
            view-transition-name: root;
        }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(*), ::view-transition-new(*) { animation-name: none; }
        ::view-transition-old(root) { opacity: 1; }
        ::view-transition-new(root) { opacity: 0; }
    </style><div id="alias"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        r#"
        window.__vtLog = [];
        window.__vt = document.startViewTransition(() => ({
            then(resolve) {
                window.__vtLog.push('then');
                window.__resolve = resolve;
            }
        }));
        window.__vt.updateCallbackDone.then(() => window.__vtLog.push('done'), e => window.__vtLog.push('doneErr:' + e.name));
        window.__vt.ready.then(() => window.__vtLog.push('ready'), e => window.__vtLog.push('readyErr:' + e.name));
        0"#,
    );
    assert_eq!(
        h.eval("window.__vtLog.join('|')"),
        "then",
        "thenable update callback must hold view transition before resolving"
    );
    h.eval(
        "document.documentElement.style.background = 'rgb(20, 180, 40)'; \
         document.getElementById('alias').style.background = 'rgb(30, 60, 220)'; \
         window.__resolve(); 0",
    );
    assert_eq!(
        h.eval("window.__vtLog.join('|')"),
        "then|done|ready",
        ":root {{ view-transition-name: none }} must allow #alias to take name 'root' without InvalidStateError"
    );
    h.render();
    let (ar, ag, ab) = h.rgb_at(60.0, 60.0);
    assert!(
        ar > 170 && ag < 90 && ab < 90,
        "#alias old 'root' snapshot must paint red at (60,60), got ({ar}, {ag}, {ab})"
    );
    let (br, bg, bb) = h.rgb_at(200.0, 200.0);
    assert!(
        bg > 140 && br < 90 && bb < 90,
        "with :root view-transition-name: none, live background outside #alias must show green, got ({br}, {bg}, {bb})"
    );

    let mut h2 = Harness::open("<!doctype html><body></body>");
    h2.eval(
        r#"
        window.__rej = [];
        const t = document.startViewTransition(() => ({
            then(_, reject) { reject(new Error('nope')); }
        }));
        t.updateCallbackDone.catch(e => window.__rej.push('done:' + e.name));
        t.ready.catch(e => window.__rej.push('ready:' + e.name));
        t.finished.catch(e => window.__rej.push('fin:' + e.name));
        0"#,
    );
    assert_eq!(h2.eval("window.__rej.join('|')"), "done:Error|ready:Error|fin:Error");
}

#[test]
fn view_transition_captures_iframe_surfaces_and_honors_display_visibility() {
    let html = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #box { position: absolute; left: 20px; top: 20px; width: 80px; height: 80px;
               background: rgb(220, 30, 30); view-transition-name: box; }
        #plain { position: absolute; left: 140px; top: 20px; width: 80px; height: 80px;
                 background: rgb(30, 60, 220); }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(*), ::view-transition-new(*) { animation-name: none; }
        ::view-transition-old(root), ::view-transition-new(root) { opacity: 0; }
        ::view-transition-old(box) { display: none; opacity: 1; }
        ::view-transition-new(box) { visibility: hidden; opacity: 1; }
    </style><div id="box"></div><div id="plain"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        "window.__vt = document.startViewTransition(() => { \
            document.getElementById('box').style.background = 'rgb(20, 180, 40)'; \
        }); 0",
    );
    h.render();
    let (r, g, b) = h.rgb_at(60.0, 60.0);
    assert!(
        r > 200 && g > 200 && b > 200,
        "display:none old and visibility:hidden new must still suppress live #box, got ({r}, {g}, {b})"
    );
    let (pr, pg, pb) = h.rgb_at(180.0, 60.0);
    assert!(
        pb > 160 && pr < 90 && pg < 90,
        "non-participating sibling #plain must stay visible live, got ({pr}, {pg}, {pb})"
    );

    let html2 = r#"<!doctype html><style>
        html, body { margin: 0; background: rgb(255, 255, 255); }
        #f { position: absolute; left: 20px; top: 20px; width: 80px; height: 80px; border: 0; }
        ::view-transition-group(root), ::view-transition-image-pair(root) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(root) { animation-name: none; opacity: 1; }
        ::view-transition-new(root) { animation-name: none; opacity: 0; }
    </style><iframe id="f"></iframe>"#;
    let mut h2 = Harness::open(html2);
    let fid = h2
        .app
        .cur_tab()
        .doc()
        .expect("document")
        .get_element_by_id("f")
        .expect("iframe");
    let mut surf = ferrum_image::RgbaImage::new(80, 80);
    for px in surf.data.chunks_exact_mut(4) {
        px.copy_from_slice(&[220, 30, 30, 255]);
    }
    if let Some(js) = h2.app.cur_tab_mut().js.as_mut() {
        js.frame_surfaces.insert(fid, surf);
    }
    h2.eval(
        "window.__vt = document.startViewTransition(() => { \
            document.getElementById('f').style.display = 'none'; \
        }); 0",
    );
    h2.render();
    let (fr, fg, fb) = h2.rgb_at(60.0, 60.0);
    assert!(
        fr > 170 && fg < 90 && fb < 90,
        "root view-transition snapshot must capture loaded iframe surface, got ({fr}, {fg}, {fb})"
    );
}

#[test]
fn view_transition_root_none_suppresses_only_named_participants() {
    let html = r#"<!doctype html><style>
        :root { view-transition-name: none; background: rgb(255, 255, 255); }
        body { margin: 0; }
        #vtbox { position: absolute; left: 20px; top: 20px; width: 80px; height: 80px;
                 background: rgb(220, 30, 30); view-transition-name: vtbox; }
        #sibling { position: absolute; left: 140px; top: 20px; width: 80px; height: 80px;
                   background: rgb(30, 60, 220); }
        ::view-transition-group(*), ::view-transition-image-pair(*) {
            animation-duration: 4000ms; animation-timing-function: linear;
        }
        ::view-transition-old(*), ::view-transition-new(*) { animation-name: none; }
        ::view-transition-old(vtbox) { display: none; opacity: 1; }
        ::view-transition-new(vtbox) { visibility: hidden; opacity: 1; }
    </style><div id="vtbox"></div><div id="sibling"></div>"#;
    let mut h = Harness::open(html);
    h.eval(
        "window.__vt = document.startViewTransition(() => { \
            document.getElementById('vtbox').style.background = 'rgb(20, 180, 40)'; \
        }); 0",
    );
    h.render();
    let (r, g, b) = h.rgb_at(60.0, 60.0);
    assert!(
        r > 200 && g > 200 && b > 200,
        "with :root none, participating #vtbox must stay suppressed (white), got ({r}, {g}, {b})"
    );
    let (sr, sg, sb) = h.rgb_at(180.0, 60.0);
    assert!(
        sb > 160 && sr < 90 && sg < 90,
        "with :root none, non-participating #sibling must remain visible blue, got ({sr}, {sg}, {sb})"
    );
}
