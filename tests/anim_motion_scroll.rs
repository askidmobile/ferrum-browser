//! Integration tests for `prefers-reduced-motion` settings/IPC, `IntersectionObserver`
//! scroll & scrollbar-drag delivery, DOM `WheelEvent("wheel")` dispatch & `preventDefault()`,
//! and continuous rAF / CSS animation execution during active wheel scroll gestures.

mod common;
use common::{response, server};
use ferrum_browser::{
    app::BrowserApp,
    storage::ReducedMotionPreference,
    ui::{BrowserCommand, ContextMenuAction, MenuPage},
};
use ferrum_layout::Rect;
use ferrum_platform::{
    Key, Modifiers, MouseButton, PlatformWindow, WheelScrollSetting, WindowConfig, WindowEvent,
};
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
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 960,
            height: 640,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(960, 640, Some(url));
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
        self.app.tick(&mut self.window);
        self.app.render_and_present(&mut self.window);
    }

    fn eval(&mut self, script: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().expect("tab JS runtime");
        let val = js.eval_script(script).unwrap_or_else(|e| panic!("JS error: {e}"));
        js.val_to_string(&val)
    }

    fn key(&mut self, key: Key, key_code: u32, modifiers: Modifiers) {
        self.app.handle_event(
            WindowEvent::KeyDown {
                key,
                code: format!("{key:?}"),
                key_code,
                modifiers,
                repeat: false,
            },
            &mut self.window,
        );
        self.app.handle_event(
            WindowEvent::KeyUp {
                key,
                code: format!("{key:?}"),
                key_code,
                modifiers,
            },
            &mut self.window,
        );
        self.app.tick(&mut self.window);
        self.app.render_and_present(&mut self.window);
    }
}

#[test]
fn reduced_motion_setting_menu_about_settings_and_match_media_updates() {
    // 1. Verify Preferences menu -> ReducedMotion submenu -> about:settings reflection.
    let mut h = Harness::open("about:settings");
    assert_eq!(
        h.app.storage.settings.reduced_motion,
        ReducedMotionPreference::Auto
    );
    let doc = h.app.cur_tab().doc().expect("about:settings doc");
    let text = doc.text_content(doc.root());
    assert!(text.contains("Reduce motion"), "about:settings missing Reduce motion row: {text}");
    assert!(text.contains("Auto"), "about:settings missing Auto value: {text}");

    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let none = Modifiers::default();
    h.key(Key::Char(','), 188, ctrl);
    assert_eq!(
        h.app.context_menu.as_ref().and_then(|m| m.page),
        Some(MenuPage::Preferences)
    );
    // Row 6 in Preferences is Reduce motion (preserving rows 0..=5).
    for _ in 0..5 {
        h.key(Key::Down, 40, none);
    }
    assert_eq!(h.app.context_menu.as_ref().unwrap().selected, Some(6));
    h.key(Key::Right, 39, none);
    let menu = h.app.context_menu.as_ref().unwrap();
    assert_eq!(menu.page, Some(MenuPage::ReducedMotion));
    assert_eq!(
        menu.items[1].1,
        ContextMenuAction::Browser(BrowserCommand::ReducedMotion(ReducedMotionPreference::Auto))
    );
    assert_eq!(
        menu.items[2].1,
        ContextMenuAction::Browser(BrowserCommand::ReducedMotion(ReducedMotionPreference::Off))
    );
    assert_eq!(
        menu.items[3].1,
        ContextMenuAction::Browser(BrowserCommand::ReducedMotion(
            ReducedMotionPreference::Reduce
        ))
    );
    // Select Reduce (row 3: Down twice from row 1 -> Enter).
    h.key(Key::Down, 40, none);
    h.key(Key::Down, 40, none);
    h.key(Key::Enter, 13, none);
    h.settle();
    assert_eq!(
        h.app.storage.settings.reduced_motion,
        ReducedMotionPreference::Reduce
    );
    let doc = h.app.cur_tab().doc().expect("reloaded about:settings doc");
    assert!(doc.text_content(doc.root()).contains("Reduce"));

    // 2. Verify live matchMedia change events and CSS restyle on an active page.
    let html = r#"<!doctype html><style>
        #box { width: 48px; height: 20px; }
        @media (prefers-reduced-motion: reduce) { #box { width: 136px; } }
    </style><div id="box"></div><script>
        window.__events = [];
        window.__mq = matchMedia('(prefers-reduced-motion: reduce)');
        window.__mq.addEventListener('change', e => window.__events.push(e.matches));
    </script>"#;
    let mut page = Harness::open(&data_url(html));

    // Start in Reduce -> Off -> Reduce -> Auto and verify matchMedia & computed layout width.
    page.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    page.app.tick(&mut page.window);
    page.app.render_and_present(&mut page.window);
    assert_eq!(
        page.eval("window.__mq.matches + '|' + document.getElementById('box').offsetWidth"),
        "true|136"
    );

    page.app.set_reduced_motion(ReducedMotionPreference::Off);
    page.app.tick(&mut page.window);
    page.app.render_and_present(&mut page.window);
    assert_eq!(
        page.eval("window.__mq.matches + '|' + document.getElementById('box').offsetWidth"),
        "false|48"
    );

    page.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    page.app.tick(&mut page.window);
    page.app.render_and_present(&mut page.window);
    assert_eq!(
        page.eval("window.__mq.matches + '|' + document.getElementById('box').offsetWidth"),
        "true|136"
    );
    let evs = page.eval("window.__events.join(',')");
    assert!(
        evs.ends_with("false,true"),
        "expected change events ending with false,true, got: {evs}"
    );
}

#[test]
fn auto_reduced_motion_matches_os_spi_and_quenches_pulsating_dot() {
    let expected = ferrum_platform::reduced_motion().unwrap_or(false);
    let html = r#"<!doctype html><style>
        .mw-pulsating-dot { position: relative; width: 12px; height: 12px; }
        .mw-pulsating-dot::before {
            content: ''; display: block; width: 36px; height: 36px; border-radius: 50%;
            background: #36c; animation: mw-pulsating-dot-pulse 3s ease-out infinite;
        }
        @keyframes mw-pulsating-dot-pulse { from { opacity: 0.5; } to { opacity: 0; } }
        @media (prefers-reduced-motion: reduce) {
            *, ::before, ::after {
                animation-delay: -0.01ms !important;
                animation-duration: 0.01ms !important;
                animation-iteration-count: 1 !important;
                transition-duration: 0ms !important;
            }
        }
    </style><div class="mw-pulsating-dot"></div>"#;
    let mut h = Harness::open(&data_url(html));

    assert_eq!(
        h.eval("matchMedia('(prefers-reduced-motion: reduce)').matches"),
        expected.to_string()
    );
    assert_eq!(
        h.eval("matchMedia('(prefers-reduced-motion)').matches"),
        expected.to_string()
    );
    let probe = h.eval(
        "(() => { const cs = getComputedStyle(document.querySelector('.mw-pulsating-dot'), '::before'); \
         return cs.animationDuration + '|' + cs.animationIterationCount + '|' + \
                cs.animationDelay + '|' + cs.transitionDuration; })()",
    );
    if expected {
        assert_eq!(
            probe, "0.00001s|1|-0.00001s|0s",
            "prefers-reduced-motion must quench the MediaWiki pulsating dot"
        );
    } else {
        assert_eq!(
            probe, "3s|infinite|0s|0s",
            "without reduced motion the pulsating dot must keep animating"
        );
    }
}

#[test]
fn intersection_observer_fires_on_scroll_by_and_scrollbar_drag_without_animations() {
    let html = r#"<!doctype html><style>
        body { margin: 0; height: 3000px; }
        #target { position: absolute; top: 1400px; left: 20px; width: 120px; height: 120px; }
    </style><div id="target"></div><script>
        window.__io = [];
        window.__scrolls = 0;
        window.addEventListener('scroll', () => { window.__scrolls++; });
        const io = new IntersectionObserver(entries => {
            for (const e of entries) window.__io.push(e.isIntersecting);
        });
        io.observe(document.getElementById('target'));
    </script>"#;

    // Case A: Tab::scroll_by on a completely static page (no timers / rAF / CSS animations).
    let mut h = Harness::open(&data_url(html));
    assert_eq!(h.eval("window.__io.join(',')"), "false");

    h.app.cur_tab_mut().scroll_by(0.0, 1200.0);
    h.app.tick(&mut h.window);
    h.app.render_and_present(&mut h.window);
    assert_eq!(h.eval("window.__io.join(',')"), "false,true");
    assert!(
        h.eval("window.__scrolls").parse::<i32>().unwrap() >= 1,
        "scroll event must fire on scroll_by"
    );

    // Case B: Scrollbar thumb drag (`MouseDown` + `MouseMove` on scrollbar track -> `set_scroll_position`).
    let mut h2 = Harness::open(&data_url(html));
    assert_eq!(h2.eval("window.__io.join(',')"), "false");

    let track = h2.app.chrome_layout.scrollbar_track;
    let thumb = h2.app.chrome_layout.scrollbar_thumb;
    assert!(track.height > 50.0 && thumb.height > 0.0, "scrollbar must exist");
    let start_x = thumb.x + thumb.width * 0.5;
    let start_y = thumb.y + thumb.height * 0.5;
    let drag_y = track.y + track.height * 0.55;
    let none = Modifiers::default();

    h2.app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: start_x,
            y: start_y,
            modifiers: none,
        },
        &mut h2.window,
    );
    h2.app.handle_event(
        WindowEvent::MouseMove {
            x: start_x,
            y: drag_y,
            modifiers: none,
        },
        &mut h2.window,
    );
    h2.app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: start_x,
            y: drag_y,
            modifiers: none,
        },
        &mut h2.window,
    );
    h2.app.tick(&mut h2.window);
    h2.app.render_and_present(&mut h2.window);

    let sy: f32 = h2.eval("window.scrollY").parse().unwrap();
    assert!(sy > 1000.0, "scrollbar drag should update window.scrollY, got {sy}");
    assert_eq!(
        h2.eval("window.__io.join(',')"),
        "false,true",
        "IntersectionObserver must fire on scrollbar thumb drag"
    );
    assert!(
        h2.eval("window.__scrolls").parse::<i32>().unwrap() >= 1,
        "scroll event must fire on scrollbar thumb drag"
    );
}

#[test]
fn wheel_event_fires_on_scroll_at_and_prevent_default_cancels_native_scroll() {
    let html = r#"<!doctype html><style>
        body { margin: 0; height: 2400px; }
        #blocker { width: 300px; height: 200px; background: #1e293b; }
        #free { width: 300px; height: 200px; background: #0f766e; }
    </style>
    <div id="blocker"></div>
    <div id="free"></div>
    <script>
        window.__log = [];
        window.__blockWindow = false;
        document.getElementById('blocker').addEventListener('wheel', e => {
            window.__log.push([
                'blocker',
                e instanceof WheelEvent,
                e.deltaX,
                e.deltaY,
                e.deltaZ,
                e.deltaMode,
                Math.round(e.clientX),
                Math.round(e.clientY),
                e.bubbles,
                e.cancelable,
            ].join(':'));
            e.preventDefault();
        });
        window.addEventListener('wheel', e => {
            window.__log.push('win:' + e.target.id + ':' + e.deltaX + ':' + e.deltaY + ':' + e.shiftKey + ':' + e.altKey + ':' + e.ctrlKey + ':' + e.defaultPrevented);
            if (window.__blockWindow) e.preventDefault();
        }, { passive: false });
    </script>"#;

    let mut h = Harness::open(&data_url(html));
    let vp = Rect {
        x: 0.0,
        y: 0.0,
        width: h.app.cur_tab().viewport_w,
        height: h.app.cur_tab().viewport_h,
    };

    // 1. Wheel over #blocker -> fires WheelEvent with exact deltas/coords, preventDefault cancels scroll!
    h.app.cur_tab_mut().scroll_at(vp, 80.0, 60.0, 12.0, 64.0);
    assert_eq!(h.app.cur_tab().scroll_y, 0.0, "preventDefault on #blocker must cancel native scroll");
    assert_eq!(
        h.eval("window.__log.join('|')"),
        "blocker:true:12:64:0:0:80:60:true:true|win:blocker:12:64:false:false:false:true"
    );

    // 2. Wheel over #free -> bubbles to window without preventDefault -> native scroll occurs!
    h.eval("window.__log = []");
    h.app.cur_tab_mut().scroll_at(vp, 80.0, 260.0, 0.0, 96.0);
    assert!(
        (h.app.cur_tab().scroll_y - 96.0).abs() < 1.0,
        "non-canceled wheel must perform native scroll, got {}",
        h.app.cur_tab().scroll_y
    );
    assert_eq!(h.eval("window.__log.join('|')"), "win:free:0:96:false:false:false:false");

    // 2b. WindowEvent::MouseWheel with Shift+Alt preserves shiftKey/altKey on WheelEvent!
    h.eval("window.__log = []");
    let chrome_vp = h.app.chrome_layout.webpage_viewport;
    h.app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -1.0,
            x: chrome_vp.x + 80.0,
            y: chrome_vp.y + 260.0,
            modifiers: Modifiers {
                ctrl: false,
                shift: true,
                alt: true,
            },
        },
        &mut h.window,
    );
    assert_eq!(
        h.eval("window.__log.join('|')"),
        "win:free:48:0:true:true:false:false"
    );

    // 3. Window { passive: false } listener calling preventDefault cancels native scroll!
    h.eval("window.__log = []; window.__blockWindow = true;");
    let before_y = h.app.cur_tab().scroll_y;
    h.app.cur_tab_mut().scroll_at(vp, 80.0, 260.0, 0.0, 128.0);
    assert_eq!(
        h.app.cur_tab().scroll_y,
        before_y,
        "non-passive window preventDefault must cancel native scroll"
    );

    // 4. Keyboard PageDown scrolls natively WITHOUT dispatching a spurious WheelEvent!
    h.eval("window.__log = []; window.__blockWindow = false;");
    let before_kbd = h.app.cur_tab().scroll_y;
    h.key(Key::PageDown, 34, Modifiers::default());
    assert!(
        h.app.cur_tab().scroll_y > before_kbd,
        "PageDown must scroll page"
    );
    assert_eq!(
        h.eval("window.__log.length"),
        "0",
        "keyboard scrolling must not dispatch WheelEvent"
    );
}

#[test]
fn desktop_worker_keeps_raf_and_css_animations_running_during_active_wheel_scroll() {
    let html = r#"<!doctype html><title>start</title><style>
        body { margin: 0; height: 2800px; }
        #mover {
            width: 40px; height: 40px; background: #38bdf8;
            animation: drift 1s linear infinite;
        }
        @keyframes drift {
            from { transform: translateX(0px); }
            to { transform: translateX(300px); }
        }
        /* Spans to the page bottom: a fast/coalesced wheel burst cannot skip
           past the observer target between ticks, but it still starts below
           the initial viewport and only intersects after scrolling. */
        #reveal { position: absolute; top: 800px; left: 20px; width: 80px; height: 2000px; }
    </style><div id="mover"></div><div id="reveal"></div><script>
        var frames = 0;
        var transforms = new Set();
        var revealed = 0;
        new IntersectionObserver(function(entries) {
            for (var i = 0; i < entries.length; i++) {
                if (entries[i].isIntersecting) revealed++;
            }
        }).observe(document.getElementById('reveal'));
        function loop() {
            frames++;
            var tf = getComputedStyle(document.getElementById('mover')).transform;
            if (tf && tf !== 'none') transforms.add(tf);
            document.title = 'f=' + frames + '|t=' + transforms.size + '|r=' + revealed + '|y=' + Math.round(window.scrollY);
            requestAnimationFrame(loop);
        }
        requestAnimationFrame(loop);
    </script>"#;

    let window = PlatformWindow::new_headless(WindowConfig {
        width: 820,
        height: 620,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(820, 620, Some(&data_url(html)));
    let mut window = window;
    app.set_reduced_motion(ReducedMotionPreference::Off);
    app.set_wheel_scroll_setting_override(Some(WheelScrollSetting::Lines(3)));
    app.render_and_present(&mut window);

    let parse = |title: &str, key: &str| -> i64 {
        title
            .split('|')
            .find_map(|s| s.strip_prefix(key))
            .and_then(|v| v.parse().ok())
            .unwrap_or(-1)
    };

    // Wait for animation loop to begin.
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_secs(15) {
        app.tick(&mut window);
        if app.needs_redraw {
            app.render_and_present(&mut window);
        }
        if parse(&app.cur_tab().title, "f=") >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let f_before = parse(&app.cur_tab().title, "f=");
    let t_before = parse(&app.cur_tab().title, "t=");
    assert!(f_before >= 2, "rAF did not start: {}", app.cur_tab().title);

    // Drive a continuous wheel gesture at a fixed 20 ms impulse step. The
    // scroll gesture stays active for 120 ms after the last scroll input
    // (`last_scroll_input` in src/tab/worker.rs and
    // `Tab::note_active_scroll_gesture` in src/tab.rs), so 20 ms leaves a 6x
    // margin and cannot let the gesture expire between impulses. Impulses are
    // not gated on title updates: under load the loop keeps sending them (up
    // to the deadline) until rAF, CSS, scroll and IntersectionObserver all
    // progress while the gesture is active; a renderer that freezes rAF for
    // the gesture never reports progress and fails below. The 5 s `max_gap`
    // bound is hundreds of 16 ms frames, so slow scheduling cannot trip it,
    // while a frozen rAF spans the whole 10 s deadline.
    const IMPULSE_STEP: Duration = Duration::from_millis(20);
    const MAX_RAF_GAP: Duration = Duration::from_secs(5);
    let vp = app.chrome_layout.webpage_viewport;
    let cx = vp.x + 120.0;
    let cy = vp.y + 120.0;
    let gesture_start = Instant::now();
    let mut next_impulse = gesture_start;
    let mut final_title = app.cur_tab().title.clone();
    let mut last_f = f_before;
    let mut last_progress_at = gesture_start;
    let mut max_gap = Duration::ZERO;
    while gesture_start.elapsed() < Duration::from_secs(10) {
        let now = Instant::now();
        if now >= next_impulse {
            app.handle_event(
                WindowEvent::MouseWheel {
                    delta_x: 0.0,
                    delta_y: -1.5,
                    x: cx,
                    y: cy,
                    modifiers: Modifiers::default(),
                },
                &mut window,
            );
            next_impulse = now + IMPULSE_STEP;
        }
        app.tick(&mut window);
        if app.needs_redraw {
            app.render_and_present(&mut window);
        }
        let sampled_at = Instant::now();
        let title = app.cur_tab().title.clone();
        let f = parse(&title, "f=");
        if f > last_f {
            max_gap = max_gap.max(sampled_at.saturating_duration_since(last_progress_at));
            last_f = f;
            last_progress_at = sampled_at;
        }
        final_title = title;
        let t = parse(&final_title, "t=");
        let r = parse(&final_title, "r=");
        let y = parse(&final_title, "y=");
        if f >= f_before + 4 && t > t_before && y > 200 && r >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let max_gap = max_gap.max(Instant::now().saturating_duration_since(last_progress_at));
    let f_after = parse(&final_title, "f=");
    let t_after = parse(&final_title, "t=");
    let r_after = parse(&final_title, "r=");
    let y_after = parse(&final_title, "y=");
    app.shutdown();

    assert!(
        f_after >= f_before + 4,
        "rAF stalled during continuous wheel gesture: before={f_before} after={f_after} max_gap={max_gap:?} ({final_title})"
    );
    assert!(
        max_gap <= MAX_RAF_GAP,
        "rAF gap during continuous wheel gesture exceeded {MAX_RAF_GAP:?}: max_gap={max_gap:?} ({final_title})"
    );
    assert!(
        t_after > t_before,
        "CSS @keyframes animation stalled during wheel gesture: before={t_before} after={t_after} ({final_title})"
    );
    assert!(
        y_after > 200,
        "page did not scroll during wheel gesture: ({final_title})"
    );
    assert!(
        r_after >= 1,
        "IntersectionObserver stalled during wheel gesture: ({final_title})"
    );
}

#[test]
fn iframe_wheel_prevent_default_blocks_parent_scroll_and_reduced_motion_propagates() {
    let html = r#"<!doctype html><style>
        body { margin: 0; height: 2400px; }
        iframe { display: block; width: 400px; height: 240px; border: 0; }
    </style>
    <iframe id="f" srcdoc="<!doctype html><style>body{margin:0;height:200px}#c{width:30px}@media (prefers-reduced-motion:reduce){#c{width:99px}}</style><div id=c></div><script>
        var wheelHits = 0;
        var mq = matchMedia('(prefers-reduced-motion: reduce)');
        function report(tag) {
            parent.postMessage(tag + ':' + wheelHits + ':' + mq.matches + ':' + document.getElementById('c').offsetWidth, '*');
        }
        window.addEventListener('wheel', function(e) {
            wheelHits++;
            parent.__onIframeWheel(e.deltaY, e.shiftKey, e.altKey);
            e.preventDefault();
            report('wheel');
        }, { passive: false });
        mq.addEventListener('change', function() { report('rm'); });
        report('init');
    </script>"></iframe>
    <script>
        window.__msgs = [];
        window.__parentCalls = [];
        window.__onIframeWheel = function(dy, shift, alt) {
            window.__parentCalls.push(dy + ':' + shift + ':' + alt);
        };
        window.addEventListener('message', function(e) { window.__msgs.push(e.data); });
    </script>"#;
    let body = html.to_owned();
    let (base, srv) = server(2, move |req| {
        if req.starts_with("GET /favicon.ico ") {
            return response("204 No Content", "", "");
        }
        response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", &body)
    });

    let mut h = Harness::open(&format!("{base}/"));
    for _ in 0..8 {
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
    }
    // Normalize the setting so propagation events do not depend on the OS
    // reduced-motion preference (Auto is reduce over Remote Desktop).
    h.app.set_reduced_motion(ReducedMotionPreference::Off);
    for _ in 0..4 {
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
    }
    h.eval("window.__msgs = []");
    let vp = Rect {
        x: 0.0,
        y: 0.0,
        width: h.app.cur_tab().viewport_w,
        height: h.app.cur_tab().viewport_h,
    };

    // Wheel inside iframe with Alt modifier -> iframe listener calls parent.__onIframeWheel
    // directly (verifying live parent-runtime bridge via in_frame) and calls preventDefault(),
    // so parent must NOT scroll.
    h.app.cur_tab_mut().scroll_at_with_modifiers(
        vp,
        120.0,
        100.0,
        0.0,
        120.0,
        Modifiers {
            ctrl: false,
            shift: false,
            alt: true,
        },
    );
    for _ in 0..4 {
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
    }
    assert_eq!(
        h.app.cur_tab().scroll_y,
        0.0,
        "preventDefault inside iframe must prevent parent scroll chaining"
    );
    assert_eq!(
        h.eval("window.__parentCalls.join('|')"),
        "120:false:true",
        "same-origin iframe wheel listener must have live parent runtime bridge and preserve modifiers"
    );
    let msgs = h.eval("window.__msgs.join('|')");
    assert!(
        msgs.contains("wheel:1:"),
        "iframe did not receive wheel event: {msgs}"
    );

    // Changing reduced_motion on BrowserApp must propagate into the child iframe.
    h.app.set_reduced_motion(ReducedMotionPreference::Reduce);
    for _ in 0..4 {
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
    }
    let msgs_reduce = h.eval("window.__msgs.join('|')");
    assert!(
        msgs_reduce.contains("rm:1:true:99"),
        "reduced_motion=Reduce did not propagate into iframe: {msgs_reduce}"
    );

    h.app.set_reduced_motion(ReducedMotionPreference::Off);
    for _ in 0..4 {
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
    }
    let msgs_off = h.eval("window.__msgs.join('|')");
    assert!(
        msgs_off.contains("rm:1:false:30"),
        "reduced_motion=Off did not propagate into iframe: {msgs_off}"
    );
    drop(h);
    let _ = srv;
}

/// Live verification against `https://askid.tech/sites/gemini-4-carbon/`.
/// Run manually with:
/// `cargo test --test anim_motion_scroll live_gemini_4_carbon -- --ignored --nocapture`
#[test]
#[ignore]
fn live_gemini_4_carbon_animates_and_scrolls() {
    use std::collections::HashSet;

    let window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 820,
        ..Default::default()
    });
    let app = BrowserApp::new_isolated(1280, 820, Some("https://askid.tech/sites/gemini-4-carbon/"));
    let mut h = Harness { app, window };
    h.settle();

    // Default Auto follows the OS (reduce over Remote Desktop, matching
    // Chrome); explicitly disable it to exercise the live site's animations.
    assert_eq!(
        h.app.storage.settings.reduced_motion,
        ReducedMotionPreference::Auto
    );
    h.app.set_reduced_motion(ReducedMotionPreference::Off);
    h.app.tick(&mut h.window);
    h.app.render_and_present(&mut h.window);
    // Allow external scripts (GSAP, ScrollTrigger, crystal, app) to finish loading.
    let load_start = Instant::now();
    while load_start.elapsed() < Duration::from_secs(15) {
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
        if !h.app.cur_tab().is_loading()
            && h.eval("typeof gsap !== 'undefined' && typeof ScrollTrigger !== 'undefined'") == "true"
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let reduced = h.eval("matchMedia('(prefers-reduced-motion: reduce)').matches");
    let st_count: usize = h
        .eval("typeof ScrollTrigger !== 'undefined' ? ScrollTrigger.getAll().length : 0")
        .parse()
        .unwrap_or(0);
    let ticker_anims: usize = h
        .eval("(document.querySelector('.ticker-track')?.getAnimations?.() || []).length")
        .parse()
        .unwrap_or(0);

    // Sample 3D crystal canvas pixel hashes & ticker transform across 12 animation ticks.
    let mut canvas_hashes = HashSet::new();
    let mut ticker_transforms = HashSet::new();
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(25));
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
        if let Some(js) = h.app.cur_tab().js.as_ref() {
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for surf in js.doc.canvas_surfaces.values() {
                hash ^= ((surf.width as u64) << 32) | surf.height as u64;
                for &b in surf.rgba.iter().step_by(16) {
                    hash ^= u64::from(b);
                    hash = hash.wrapping_mul(0x100_0000_01b3);
                }
            }
            canvas_hashes.insert(hash);
        }
        let tf = h.eval("getComputedStyle(document.querySelector('.ticker-track')).transform");
        ticker_transforms.insert(tf);
    }

    // Attach wheel & IntersectionObserver probe on `#thinking` (below fold) and wheel-scroll to it.
    h.eval(
        r#"(() => {
            window.__probeWheel = 0;
            window.__probeIo = [];
            window.addEventListener('wheel', e => { if (e instanceof WheelEvent) window.__probeWheel++; }, { passive: true });
            const target = document.getElementById('thinking')
                || Array.from(document.querySelectorAll('section')).find(s => s.getBoundingClientRect().top > window.innerHeight + 50);
            window.__probeTargetTop = Math.round(target.getBoundingClientRect().top + window.scrollY);
            new IntersectionObserver(entries => {
                for (const e of entries) window.__probeIo.push(e.isIntersecting);
            }).observe(target);
        })()"#,
    );
    h.app.tick(&mut h.window);
    h.app.render_and_present(&mut h.window);

    let vp = Rect {
        x: 0.0,
        y: 0.0,
        width: h.app.cur_tab().viewport_w,
        height: h.app.cur_tab().viewport_h,
    };
    let target_top: f32 = h.eval("window.__probeTargetTop").parse().unwrap_or(1400.0);
    let steps = ((target_top / 160.0).ceil() as usize).clamp(4, 25);
    for _ in 0..steps {
        h.app.cur_tab_mut().scroll_at(vp, 400.0, 360.0, 0.0, 160.0);
        h.app.tick(&mut h.window);
        h.app.render_and_present(&mut h.window);
    }
    let wheel_hits: usize = h.eval("window.__probeWheel").parse().unwrap_or(0);
    let io_log = h.eval("window.__probeIo.join(',')");
    let scroll_y: f32 = h.eval("window.scrollY").parse().unwrap_or(0.0);

    println!(
        "gemini-4-carbon live probe: reduced_motion={reduced}, ScrollTriggers={st_count}, \
         ticker_anims={ticker_anims}, unique_canvas_hashes={}, unique_ticker_tf={}, \
         wheel_hits={wheel_hits}, scrollY={scroll_y}, target_top={target_top}, io=[{io_log}]",
        canvas_hashes.len(),
        ticker_transforms.len()
    );

    assert_eq!(reduced, "false", "prefers-reduced-motion must be false");
    assert!(
        canvas_hashes.len() >= 3,
        "3D crystal canvas frames must advance, got {} unique hashes",
        canvas_hashes.len()
    );
    assert!(ticker_anims >= 1, "ticker CSS animation must be active");
    assert!(
        ticker_transforms.len() >= 2,
        "ticker transform must advance, got {:?}",
        ticker_transforms
    );
    assert!(st_count >= 1, "GSAP ScrollTriggers must register");
    assert!(wheel_hits >= 1, "wheel event must fire on scroll_at");
    assert!(
        io_log.contains("true"),
        "IntersectionObserver must trigger on scroll, got [{io_log}]"
    );
}

