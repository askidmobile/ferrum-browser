//! Regression, conformance, and performance tests for PR #46
//! (`perf/scroll-60fps-heavy-pages`, P0-1 through P1-6):
//! - Passive `wheel` decoupling + frame-coalesced `scroll` events (P0-1)
//! - Soft wheel preemption (`Interrupt::request_yield`) & budgeted scroll ticks/observers (P0-2)
//! - Offscreen/hidden infinite CSS animation culling, `@container` animation fast path,
//!   and `currentColor`-keyed persistent `svg_cache` (P0-3)
//! - L-shaped app shell `scroll_blit` + localized paint-only animation damage (P0-4)
//! - OS-aware `WheelSpeedModel` (`SPI_GETWHEELSCROLLLINES` + velocity ramp),
//!   60 Hz integer-snapped `SmoothWheelAnimator`, and UI top-chrome skip on scroll (P1-5 + P1-6)
//! - Ignored live benchmark on `https://vkvideo.ru/` homepage & watch page.

use ferrum_browser::{
    app::{BrowserApp, WheelSpeedModel},
    storage::{BrowserStorage, ReducedMotionPreference},
    tab::SmoothWheelAnimator,
};
use ferrum_layout::Rect;
use ferrum_platform::{Modifiers, PlatformWindow, WheelScrollSetting, WindowConfig, WindowEvent};
use ferrum_render::{FontSystem, Painter};
use std::time::{Duration, Instant};

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

fn open_isolated(html: &str, w: u32, h: u32) -> (BrowserApp, PlatformWindow, Rect) {
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: w,
        height: h,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(w, h, Some(&data_url(html)));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        if !app.cur_tab().is_loading() && app.cur_tab().layout.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick(&mut win);
    app.render_and_present(&mut win);
    let vp = Rect {
        x: 0.0,
        y: 0.0,
        width: app.cur_tab().viewport_w,
        height: app.cur_tab().viewport_h,
    };
    (app, win, vp)
}

fn eval(app: &mut BrowserApp, script: &str) -> String {
    let js = app.cur_tab_mut().js.as_mut().expect("JS runtime");
    let v = js.eval_script(script).unwrap_or_else(|e| panic!("JS error: {e}"));
    js.val_to_string(&v)
}

#[test]
fn scroll_presentation_delivers_a_brief_intersection_before_the_next_timer() {
    let (mut app, _window, _) = open_isolated(
        r#"<!doctype html><body style="margin:0;height:3000px">
           <div id="target" style="position:absolute;top:800px;width:25px;height:40px"></div>"#,
        800, 600,
    );
    eval(&mut app, r#"
        const events = [];
        const observer = new IntersectionObserver(entries => {
            for (const entry of entries) events.push(entry.isIntersecting ? 'in' : 'out');
        });
        observer.observe(document.getElementById('target'));
        setTimeout(() => events.push('timer'), 0);
    "#);
    for dy in [0., 600., 600.] {
        let tab = app.cur_tab_mut();
        tab.scroll_by(0., dy);
        tab.js.as_mut().unwrap().tick_scroll_presentation();
    }
    assert_eq!(eval(&mut app, "events.join()"), "out,in,out");
    app.cur_tab_mut().js.as_mut().unwrap().tick_timers_and_raf();
    assert_eq!(eval(&mut app, "events.join()"), "out,in,out,timer");
}

#[test]
fn passive_wheel_decouples_native_scroll_and_coalesces_wheel_and_scroll_events() {
    let html = r#"<!doctype html><style>
        body { margin: 0; height: 3200px; position: relative; }
        #area { position: absolute; left: 0; top: 0; width: 400px; height: 1200px; background: #1e293b; }
        #blocker { position: absolute; left: 450px; top: 0; width: 300px; height: 400px; background: #7f1d1d; }
    </style>
    <div id="area"></div>
    <div id="blocker"></div>
    <script>
        window.__wheelDeltas = [];
        window.__scrolls = 0;
        // Default passive on window & document per DOM/Touch Events spec:
        window.addEventListener('wheel', e => {
            window.__wheelDeltas.push(Math.round(e.deltaY));
            e.preventDefault(); // Must be a no-op because passive!
        });
        document.addEventListener('wheel', () => {}, { passive: true });
        window.addEventListener('scroll', () => { window.__scrolls++; });
        document.getElementById('blocker').addEventListener('wheel', e => {
            window.__blocked = (window.__blocked || 0) + 1;
            e.preventDefault();
        });
    </script>"#;

    let (mut app, mut win, vp) = open_isolated(html, 900, 640);
    let area = app.cur_tab().doc().unwrap().get_element_by_id("area").unwrap();
    let blocker = app.cur_tab().doc().unwrap().get_element_by_id("blocker").unwrap();

    // 1. Passive listener detection along the hit path.
    assert!(
        !app.cur_tab_mut()
            .js
            .as_mut()
            .unwrap()
            .has_non_passive_wheel_listener(Some(area)),
        "default window/document wheel listeners must be detected as passive"
    );
    assert!(
        app.cur_tab_mut()
            .js
            .as_mut()
            .unwrap()
            .has_non_passive_wheel_listener(Some(blocker)),
        "element wheel listener without passive:true must be detected as non-passive"
    );

    // 2. Five rapid wheel notches over `#area` BEFORE any frame tick:
    //    - Native scroll applies immediately without waiting for JS.
    //    - Zero synchronous `wheel` or `scroll` JS handlers run inside `scroll_at`.
    for _ in 0..5 {
        app.cur_tab_mut().scroll_at(vp, 100.0, 100.0, 0.0, 80.0);
    }
    assert!(
        (app.cur_tab().scroll_y - 400.0).abs() < 1.0,
        "passive wheel must scroll immediately without blocking on JS, got {}",
        app.cur_tab().scroll_y
    );
    assert_eq!(
        eval(&mut app, "window.__wheelDeltas.length + ':' + window.__scrolls"),
        "0:0",
        "passive wheel and scroll events must defer to the frame tick"
    );

    // 3. Single frame tick delivers ONE coalesced passive `wheel` (sum = 400) and ONE coalesced `scroll`!
    app.tick(&mut win);
    assert_eq!(
        eval(&mut app, "window.__wheelDeltas.join(',') + '|' + window.__scrolls"),
        "400|1",
        "expected 1 coalesced passive wheel (400) and 1 coalesced scroll event per frame"
    );

    // 4. Non-passive `#blocker` still dispatches synchronously and cancels native scroll.
    app.cur_tab_mut().scroll_by(0.0, -400.0);
    app.tick(&mut win);
    let before = app.cur_tab().scroll_y;
    app.cur_tab_mut().scroll_at(vp, 500.0, 100.0, 0.0, 120.0);
    assert_eq!(app.cur_tab().scroll_y, before, "non-passive preventDefault must block scroll");
    assert_eq!(eval(&mut app, "String(window.__blocked)"), "1");
}

#[test]
fn soft_yield_preempts_timer_burst_and_observers_respect_scroll_budget() {
    let html = r#"<!doctype html><style>
        body { margin: 0; height: 4000px; }
        .item { position: absolute; left: 10px; width: 100px; height: 40px; background: #0ea5e9; }
    </style>
    <div id="host"></div>
    <script>
        window.__timers = 0;
        window.__obsRuns = 0;
        const host = document.getElementById('host');
        for (let i = 0; i < 8; i++) {
            const d = document.createElement('div');
            d.className = 'item';
            d.style.top = (900 + i * 50) + 'px';
            host.appendChild(d);
            new IntersectionObserver(entries => {
                // Simulate measurable callback work (~2ms per observer) so 4ms budget splits batch.
                const t0 = performance.now();
                while (performance.now() - t0 < 2.5) {}
                for (const e of entries) {
                    if (e.isIntersecting) window.__obsRuns++;
                }
            }).observe(d);
        }
        window.__scheduleTimers = () => {
            for (let i = 0; i < 40; i++) {
                setTimeout(() => { window.__timers++; }, 0);
            }
        };
    </script>"#;

    let (mut app, win, vp) = open_isolated(html, 800, 600);
    eval(&mut app, "window.__scheduleTimers()");

    // 1. Cooperative soft yield (`Interrupt::request_yield`) stops timer burst cleanly without throwing!
    let interrupt = ferrum_js::Interrupt::default();
    interrupt.request_yield();
    let v = interrupt.version();
    interrupt.run(v, || {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        let _ = js.tick_timers_and_raf();
    });
    let during_yield: usize = eval(&mut app, "String(window.__timers)").parse().unwrap();
    assert_eq!(
        during_yield, 0,
        "preempted turn must yield cleanly before running queued setTimeout burst"
    );
    // Clearing yield lets all 40 timers complete cleanly with zero console errors.
    interrupt.clear_yield();
    interrupt.run(v, || {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        let _ = js.tick_timers_and_raf();
    });
    assert_eq!(
        eval(&mut app, "String(window.__timers)"),
        "40",
        "timers deferred by soft yield must still execute once yield clears"
    );
    let errors: usize = app
        .cur_tab()
        .js
        .as_ref()
        .unwrap()
        .console
        .iter()
        .filter(|e| e.level == ferrum_js::LogLevel::Error)
        .count();
    assert_eq!(errors, 0, "soft yield must never throw JS errors");

    // 2. Scroll to reveal all 8 observer targets; budgeted `tick_input` splits work across frames
    //    and eventually delivers every single IntersectionObserver notification!
    app.cur_tab_mut().scroll_at(vp, 100.0, 100.0, 0.0, 850.0);
    let mut storage = BrowserStorage::in_memory();
    let t0 = Instant::now();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    let first_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let after_first: usize = eval(&mut app, "String(window.__obsRuns)").parse().unwrap();
    assert!(
        after_first >= 1 && after_first < 8,
        "4ms observer scroll budget should deliver partial batch first (got {after_first}/8 in {first_ms:.2}ms)"
    );
    for _ in 0..16 {
        let _ = app.cur_tab_mut().tick_input(&mut storage);
        if eval(&mut app, "String(window.__obsRuns)") == "8" {
            break;
        }
    }
    assert_eq!(
        eval(&mut app, "String(window.__obsRuns)"),
        "8",
        "all deferred IntersectionObserver callbacks must finish across subsequent frames"
    );
    let _ = win;
}

#[test]
fn offscreen_hidden_infinite_animations_culled_and_svg_cache_preserved() {
    let html = r#"<!doctype html><style>
        body { margin: 0; height: 3200px; background: #fff; }
        @keyframes shimmer { from { background-position: 0px 0px; } to { background-position: 200px 0px; } }
        @keyframes eq { from { transform: scaleY(0.2); } to { transform: scaleY(1); } }
        .off { position: absolute; top: 2200px; left: 20px; width: 120px; height: 40px;
               background: linear-gradient(90deg,#cbd5e1,#f1f5f9); animation: shimmer 1s linear infinite; }
        .hid { visibility: hidden; width: 40px; height: 40px; animation: shimmer 1s linear infinite; }
        .op0 { opacity: 0; }
        .op0 > div { width: 40px; height: 40px; animation: eq 0.8s linear infinite; }
        #icon { color: rgb(20, 40, 60); width: 24px; height: 24px; display: block; }
        #icon:hover { color: rgb(220, 40, 60); }
        #cwrap { container-type: inline-size; width: 300px; }
        @container (min-width: 200px) { .ctag { color: rgb(10, 120, 60); } }
    </style>
    <svg id="icon" viewBox="0 0 24 24"><path id="p" d="M2 2 L22 22" stroke="currentColor" stroke-width="2"/></svg>
    <div id="cwrap"><span class="ctag">ok</span></div>
    <div class="hid"></div>
    <div class="op0"><div id="hidden_eq"></div></div>
    <div id="off0" class="off"></div>
    <div id="mut_target">v0</div>"#;

    let (mut app, mut win, vp) = open_isolated(html, 800, 600);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    app.tick(&mut win);
    app.render_and_present(&mut win);

    // 1. After initial layout, all animations are offscreen or hidden -> ticking must cull them!
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(800, 600);
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);
    assert!(
        !app.cur_tab().svg_cache.is_empty(),
        "inline <svg> must populate svg_cache on paint"
    );
    let svg_cache_before = app.cur_tab().svg_cache.len();

    std::thread::sleep(Duration::from_millis(20));
    let mut storage = BrowserStorage::in_memory();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    assert!(
        !app.cur_tab().js.as_ref().unwrap().animation_changed(),
        "offscreen/hidden infinite animations must NOT mark animation_changed while out of view"
    );

    // 2. Unrelated DOM mutation triggering `ensure_layout` preserves warm `svg_cache`!
    eval(&mut app, "document.getElementById('mut_target').textContent = 'v1'");
    app.cur_tab_mut().needs_style_and_layout = true;
    app.cur_tab_mut().ensure_layout(&mut fonts);
    assert_eq!(
        app.cur_tab().svg_cache.len(),
        svg_cache_before,
        "unrelated ensure_layout must NOT wipe svg_cache"
    );

    // 3. Mutating the `<svg>` path itself DOES evict that `<svg>` cleanly!
    eval(&mut app, "document.getElementById('p').setAttribute('d', 'M2 22 L22 2')");
    app.cur_tab_mut().needs_style_and_layout = true;
    app.cur_tab_mut().ensure_layout(&mut fonts);
    assert_eq!(
        app.cur_tab().svg_cache.len(),
        0,
        "mutating an <svg> child path must selectively evict that <svg> from svg_cache"
    );

    // 4. Scrolling down so `#off0` enters viewport resumes it immediately with accurate elapsed phase!
    app.cur_tab_mut().scroll_by(0.0, 2000.0);
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    assert!(
        app.cur_tab().js.as_ref().unwrap().animation_changed(),
        "scrolling an offscreen infinite animation into viewport must immediately resume it"
    );
    let bg_pos = eval(&mut app, "getComputedStyle(document.getElementById('off0')).backgroundPositionX");
    assert!(
        !bg_pos.is_empty() && bg_pos != "0px",
        "re-entered animation must reflect accurate elapsed time, got backgroundPositionX={bg_pos}"
    );
}

#[test]
fn wheel_speed_model_and_smooth_wheel_animator_physics() {
    // 1. WheelSpeedModel: SPI_GETWHEELSCROLLLINES = 3 -> 100 px/notch, 6 -> 200 px, Page -> 85% vh,
    //    and rapid flicks (< 45ms) accelerate 1.0x..2.5x then reset on pause or reversal.
    let mut model = WheelSpeedModel::default();
    let t0 = Instant::now();
    model.set_override(Some(WheelScrollSetting::Lines(3)));
    assert_eq!(model.scale_vertical_delta(1.0, 748.0, t0), 100.0);
    // Rapid flick 20ms later -> 1.25x = 125 px, then 1.5x, ... up to 2.5x = 250 px!
    assert_eq!(
        model.scale_vertical_delta(1.0, 748.0, t0 + Duration::from_millis(20)),
        125.0
    );
    let mut last = 125.0f32;
    for i in 2..=8 {
        let v = model.scale_vertical_delta(1.0, 748.0, t0 + Duration::from_millis(20 * i));
        assert!(v >= last && v <= 250.0, "expected monotonic ramp <= 250, got {v}");
        last = v;
    }
    assert_eq!(last, 250.0, "fast-flick ramp must reach 2.5x cap (250 px/notch)");
    // Reversing direction immediately resets acceleration back to 1.0x!
    assert_eq!(
        model.scale_vertical_delta(-1.0, 748.0, t0 + Duration::from_millis(180)),
        -100.0
    );
    // Pause >= 45ms resets acceleration back to 1.0x!
    assert_eq!(
        model.scale_vertical_delta(-1.0, 748.0, t0 + Duration::from_millis(260)),
        -100.0
    );
    // Custom 6-line OS setting and WHEEL_PAGESCROLL:
    model.set_override(Some(WheelScrollSetting::Lines(6)));
    assert_eq!(
        model.scale_vertical_delta(1.0, 800.0, t0 + Duration::from_millis(400)),
        200.0
    );
    model.set_override(Some(WheelScrollSetting::Page));
    assert_eq!(
        model.scale_vertical_delta(1.0, 800.0, t0 + Duration::from_millis(500)),
        680.0
    );

    // 2. SmoothWheelAnimator: integer-pixel steps at 60 Hz conserving exact total travel (100 px).
    let mut anim = SmoothWheelAnimator::default();
    let vp = Rect { x: 0.0, y: 0.0, width: 1200.0, height: 748.0 };
    let start = Instant::now();
    let (sx0, sy0) = anim.add(vp, 400.0, 300.0, 0.0, 100.0, start);
    assert_eq!(sx0, 0.0);
    assert!(sy0 > 0.0 && sy0 < 100.0 && (sy0 - sy0.round()).abs() < 1e-6);
    let mut total = sy0;
    let mut steps = 1usize;
    for frame in 1..=30 {
        if let Some((_, _, _, sx, sy)) = anim.advance(start + Duration::from_micros(frame * 16_667)) {
            assert_eq!(sx, 0.0);
            assert!(
                (sy - sy.round()).abs() < 1e-6,
                "smooth step must be exact integer px for scroll_blit, got {sy}"
            );
            total += sy;
            steps += 1;
        }
    }
    assert!(!anim.is_active(), "animator must settle cleanly within 500ms");
    assert_eq!(total, 100.0, "total smooth travel must conserve exact 100 px without drift");
    assert!(steps >= 6, "smooth scroll must interpolate across multiple 60 Hz frames");
}

#[test]
fn desktop_scroll_reuses_top_chrome_even_with_constant_hovered_link() {
    let mut html = String::from(
        r#"<!doctype html><title>scroll-chrome</title><style>
        html,body{margin:0;padding:0;background:#0f172a;color:#fff;}
        a{display:block;height:80px;margin:8px;background:#1e293b;color:#38bdf8;}
        </style><body>"#,
    );
    for i in 0..30 {
        html.push_str(&format!("<a href='https://example.test/v/{i}'>Video {i}</a>"));
    }
    html.push_str("</body>");

    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 960,
        height: 640,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(960, 640, Some(&data_url(&html)));
    app.set_reduced_motion(ReducedMotionPreference::Reduce);
    app.set_wheel_scroll_setting_override(Some(WheelScrollSetting::Lines(3)));

    let wait = Instant::now();
    while wait.elapsed() < Duration::from_secs(5) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if app.cur_tab().title == "scroll-chrome" && !app.cur_tab().is_loading() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    app.render_and_present(&mut win);

    // Move cursor over a link so `hovered_link` becomes `Some(...)`, present once to stabilize.
    let vp = app.chrome_layout.webpage_viewport;
    app.handle_event(
        WindowEvent::MouseMove {
            x: vp.x + 120.0,
            y: vp.y + 40.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    for _ in 0..15 {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if app.cur_tab().hovered_link.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    app.render_and_present(&mut win);
    let top_h = vp.y.floor() as usize;
    let stride = app.painter.width as usize;
    let top_chrome_before = app.painter.pixels[..top_h * stride].to_vec();

    // Wheel scroll while hovered over links: scrollbar & viewport update cleanly,
    // top chrome stays bit-identical (skipped redundant chrome redraw)!
    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -1.0,
            x: vp.x + 120.0,
            y: vp.y + 40.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    let scroll_wait = Instant::now();
    while scroll_wait.elapsed() < Duration::from_secs(3) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if app.cur_tab().scroll_y >= 90.0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    app.render_and_present(&mut win);
    assert!(
        app.cur_tab().scroll_y >= 90.0,
        "desktop OS wheel scroll (3 lines = 100 px/notch) must scroll >= 90 px, got {}",
        app.cur_tab().scroll_y
    );
    assert_eq!(
        &app.painter.pixels[..top_h * stride],
        &top_chrome_before[..],
        "top chrome pixels must remain exact when reused during scroll"
    );
    app.shutdown();
}

/// Live end-to-end scroll benchmark on `https://vkvideo.ru/` (homepage & watch page).
/// Run manually in release mode with:
/// `$env:CARGO_INCREMENTAL="0"; cargo test --release --locked --target-dir X:\BrowserRust\target\swarm\fix-scroll-60fps --test scroll_60fps_perf live_vkvideo_scroll_60fps_benchmark -- --ignored --nocapture`
#[test]
#[ignore]
fn live_vkvideo_scroll_60fps_benchmark() {
    fn median(v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        if v.is_empty() { 0.0 } else { v[v.len() / 2] }
    }
    fn mean(v: &[f64]) -> f64 {
        if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
    }
    fn p95(v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        if v.is_empty() { 0.0 } else { v[((v.len() - 1) * 95) / 100] }
    }

    fn bench_page(label: &str, url: &str) -> (f64, f64, f64, Option<String>) {
        let mut win = PlatformWindow::new_headless(WindowConfig {
            width: 1320,
            height: 860,
            ..Default::default()
        });
        let mut app = BrowserApp::new_isolated(1320, 860, Some(url));
        app.set_reduced_motion(ReducedMotionPreference::Off);
        app.render_and_present(&mut win);

        let load_start = Instant::now();
        let mut hydrated_at: Option<Instant> = None;
        while load_start.elapsed() < Duration::from_secs(30) {
            app.tick(&mut win);
            if app.needs_redraw {
                app.render_and_present(&mut win);
            }
            let max_sy = app.cur_tab().max_scroll_y();
            let js_net_idle = app
                .cur_tab()
                .js
                .as_ref()
                .is_none_or(|js| !js.has_pending_requests());
            let feed_ready = label != "Homepage"
                || load_start.elapsed() >= Duration::from_secs(12)
                || app.cur_tab().doc().is_some_and(|d| d.nodes.len() > 2600);
            if max_sy > 600.0 && !app.cur_tab().is_loading() && js_net_idle && feed_ready {
                let first = *hydrated_at.get_or_insert_with(Instant::now);
                if first.elapsed() >= Duration::from_secs(2) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Settle initial paint into a clean retained framebuffer.
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: app.cur_tab().viewport_w,
            height: app.cur_tab().viewport_h,
        };
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(vp.width.round() as u32, vp.height.round() as u32);
        app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);

        // Extract a live watch URL from the homepage if present.
        let watch_url = app.cur_tab_mut().js.as_mut().and_then(|js| {
            let v = js.eval_script(
                "Array.from(document.querySelectorAll('a[href]')).map(a => a.href).find(h => /vkvideo\\.ru\\/video-?\\d+_\\d+/.test(h)) || ''"
            ).ok()?;
            let s = js.val_to_string(&v);
            (!s.is_empty()).then_some(s)
        });
        let page_diag = app.cur_tab_mut().js.as_mut().map(|js| {
            let v = js.eval_script(
                "JSON.stringify({url: location.href, title: document.title, bodyH: document.body ? document.body.scrollHeight : 0, innerH: window.innerHeight, anims: document.getAnimations ? document.getAnimations().length : -1, links: document.querySelectorAll('a[href*=video]').length})"
            ).unwrap_or(ferrum_js::JsVal::Null);
            let errs: Vec<String> = js.console.iter().filter(|c| c.level == ferrum_js::LogLevel::Error).take(5).map(|c| c.text.chars().take(120).collect()).collect();
            format!("{} | js_errs={errs:?}", js.val_to_string(&v))
        }).unwrap_or_default();
        let layout_ch = app.cur_tab().layout.as_ref().map(|l| l.content_height);
        let pending_req = app.cur_tab().pending_requests;
        let net_cnt = app.cur_tab().net_logs.len();
        println!("  [extra {label}] layout_ch={layout_ch:?} pending={pending_req} net={net_cnt} styles={}", app.cur_tab().styles.len());

        let dom_nodes = app.cur_tab().doc().map_or(0, |d| d.nodes.len());
        let max_sy = app.cur_tab().max_scroll_y();
        let mut storage = BrowserStorage::in_memory();

        let hits_before = app.cur_tab().scroll_blit_hits();
        let mut t_wheel = Vec::new();
        let mut t_tick = Vec::new();
        let mut t_layout = Vec::new();
        let mut t_paint = Vec::new();
        let mut t_total = Vec::new();
        let mut trace_lines = Vec::new();

        // Warm up 2 scroll frames so first-scroll lazy states settle, then measure 24 steady frames.
        for frame in 0..26 {
            let dy = if frame < 18 { 100.0 } else { -100.0 };
            let sy0 = app.cur_tab().scroll_y;
            let h0 = app.cur_tab().scroll_blit_hits();
            let ep0 = app.cur_tab().paint_epoch();
            let dg0 = app.cur_tab().doc().map_or(0, |d| d.dirty_generation);
            let f0 = Instant::now();
            app.cur_tab_mut().scroll_at(vp, 640.0, 360.0, 0.0, dy);
            let f1 = Instant::now();
            let _ = app.cur_tab_mut().tick_input(&mut storage);
            let f2 = Instant::now();
            let need_l = app.cur_tab().needs_style_and_layout;
            let anim_c = app.cur_tab().js.as_ref().is_some_and(|j| j.animation_changed());
            app.cur_tab_mut().ensure_layout(&mut fonts);
            let f3 = Instant::now();
            app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);
            let f4 = Instant::now();
            let sy1 = app.cur_tab().scroll_y;
            let h1 = app.cur_tab().scroll_blit_hits();
            let ep1 = app.cur_tab().paint_epoch();
            let dg1 = app.cur_tab().doc().map_or(0, |d| d.dirty_generation);
            let svgs = app.cur_tab().svg_cache.len();
            if frame < 8 || (f4 - f0).as_secs_f64() * 1000.0 > 5.0 || h1 == h0 {
                trace_lines.push(format!(
                    "  f{frame:02}: sy={sy0:.0}->{sy1:.0} blit={} ep={ep0}->{ep1} dg={dg0}->{dg1} needL={need_l} anim={anim_c} svg={svgs} | w={:.2} t={:.2} l={:.2} p={:.2} tot={:.2}ms",
                    h1 > h0,
                    (f1 - f0).as_secs_f64() * 1000.0,
                    (f2 - f1).as_secs_f64() * 1000.0,
                    (f3 - f2).as_secs_f64() * 1000.0,
                    (f4 - f3).as_secs_f64() * 1000.0,
                    (f4 - f0).as_secs_f64() * 1000.0,
                ));
            }

            if frame >= 2 {
                t_wheel.push((f1 - f0).as_secs_f64() * 1000.0);
                t_tick.push((f2 - f1).as_secs_f64() * 1000.0);
                t_layout.push((f3 - f2).as_secs_f64() * 1000.0);
                t_paint.push((f4 - f3).as_secs_f64() * 1000.0);
                t_total.push((f4 - f0).as_secs_f64() * 1000.0);
            }
        }
        let hits_after = app.cur_tab().scroll_blit_hits();
        let hit_rate = (hits_after - hits_before) as f64 / 26.0 * 100.0;
        let med_total = median(&mut t_total.clone());
        let p95_total = p95(&mut t_total.clone());

        println!(
            "\n=== LIVE VKVIDEO BENCH [{label}] ({url}) ===\n\
             diag={page_diag}\n\
             DOM nodes={dom_nodes}, max_scroll_y={max_sy:.0}px, scroll_blit={}/26 ({hit_rate:.1}%)\n\
             wheel_dispatch: med={:.2}ms mean={:.2}ms p95={:.2}ms\n\
             tick_input    : med={:.2}ms mean={:.2}ms p95={:.2}ms\n\
             ensure_layout : med={:.2}ms mean={:.2}ms p95={:.2}ms\n\
             tab.paint     : med={:.2}ms mean={:.2}ms p95={:.2}ms\n\
             TOTAL/FRAME   : med={:.2}ms mean={:.2}ms p95={:.2}ms (target < 5.00ms!)\n{}",
            hits_after - hits_before,
            median(&mut t_wheel.clone()), mean(&t_wheel), p95(&mut t_wheel.clone()),
            median(&mut t_tick.clone()), mean(&t_tick), p95(&mut t_tick.clone()),
            median(&mut t_layout.clone()), mean(&t_layout), p95(&mut t_layout.clone()),
            median(&mut t_paint.clone()), mean(&t_paint), p95(&mut t_paint.clone()),
            med_total, mean(&t_total), p95_total,
            trace_lines.join("\n"),
        );
        (med_total, p95_total, hit_rate, watch_url)
    }

    let bench_on_big_stack = |label: &'static str, url: String| -> (f64, f64, f64, Option<String>) {
        std::thread::Builder::new()
            .name(format!("vk-bench-{label}"))
            .stack_size(16 * 1024 * 1024)
            .spawn(move || bench_page(label, &url))
            .expect("spawn 16MiB bench thread")
            .join()
            .expect("bench thread panicked")
    };

    let (home_med, _home_p95, home_hit, watch_opt) =
        bench_on_big_stack("Homepage", String::from("https://vkvideo.ru/"));
    let watch_url = watch_opt
        .unwrap_or_else(|| String::from("https://vkvideo.ru/video-19232159_456250888"));
    let (watch_med, _watch_p95, watch_hit, _) = bench_on_big_stack("WatchPage", watch_url);

    // Also measure real multi-process desktop burst FPS (60 notches / 1s)!
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 1320,
        height: 860,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(1320, 860, Some("https://vkvideo.ru/"));
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let load_start = Instant::now();
    let mut desktop_hydrated: Option<Instant> = None;
    while load_start.elapsed() < Duration::from_secs(30) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if app.cur_tab().max_scroll_y() > 600.0 && !app.cur_tab().is_loading() {
            let first = *desktop_hydrated.get_or_insert_with(Instant::now);
            if first.elapsed() >= Duration::from_secs(4) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let vp = app.chrome_layout.webpage_viewport;
    let mut frames_presented = 0u32;
    let mut frame_ms_log = Vec::new();
    let burst_start = Instant::now();
    let mut notches_sent = 0u32;
    let pre_burst_max = app.cur_tab().max_scroll_y();
    while burst_start.elapsed() < Duration::from_secs(1) {
        let target_notches = (burst_start.elapsed().as_millis() / 16) as u32;
        while notches_sent < target_notches && notches_sent < 60 {
            // Alternate 12 notches down / 12 notches up so we never stall at scroll floor/ceiling.
            let dir = if (notches_sent / 12) % 2 == 0 { -1.0 } else { 1.0 };
            app.handle_event(
                WindowEvent::MouseWheel {
                    delta_x: 0.0,
                    delta_y: dir,
                    x: vp.x + 640.0,
                    y: vp.y + 360.0,
                    modifiers: Modifiers::default(),
                },
                &mut win,
            );
            notches_sent += 1;
        }
        let t0 = Instant::now();
        app.tick(&mut win);
        let t1 = Instant::now();
        if app.needs_redraw {
            app.render_and_present(&mut win);
            let t2 = Instant::now();
            frames_presented += 1;
            frame_ms_log.push(format!(
                "@{:.0}ms(sy={:.0},tk={:.1},pr={:.1})",
                burst_start.elapsed().as_secs_f64() * 1000.0,
                app.cur_tab().scroll_y,
                (t1 - t0).as_secs_f64() * 1000.0,
                (t2 - t1).as_secs_f64() * 1000.0,
            ));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let burst_sy = app.cur_tab().scroll_y;
    let burst_elapsed = burst_start.elapsed().as_secs_f64();
    let burst_fps = frames_presented as f64 / burst_elapsed;
    println!(
        "\n=== DESKTOP MULTI-PROCESS BURST (60 notches / 1s) ===\n\
         pre_max_sy={pre_burst_max:.0}px presented={frames_presented} frames in {burst_elapsed:.2}s => {burst_fps:.1} FPS, scroll_y={burst_sy:.0}px\n\
         frames={}\n",
        frame_ms_log.join(" "),
    );
    app.shutdown();

    assert!(home_med < 16.0, "Homepage median frame time too high: {home_med:.2}ms");
    assert!(watch_med < 25.0, "Watch page median frame time too high: {watch_med:.2}ms");
    assert!(
        home_hit >= 50.0 && watch_hit >= 70.0,
        "Expected high scroll_blit hit rates, got home={home_hit:.1}% watch={watch_hit:.1}%"
    );
}

#[test]
fn adopted_stylesheets_and_scroll_handler_canvas_mutations_invalidate_paint() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        #box{width:80px;height:80px;background:rgb(0,0,255);}
        #cv{display:block;width:60px;height:60px;}
        .spacer{height:2400px;}
    </style></head><body>
        <div id="box"></div>
        <canvas id="cv" width="60" height="60"></canvas>
        <div class="spacer"></div>
        <script>
            const sheet = new CSSStyleSheet();
            sheet.replaceSync('#box { background-color: rgb(0, 0, 255); }');
            document.adoptedStyleSheets = [sheet];
            window.__sheet = sheet;
            const ctx = document.getElementById('cv').getContext('2d');
            ctx.fillStyle = 'rgb(0, 180, 0)';
            ctx.fillRect(0, 0, 60, 60);
            window.addEventListener('scroll', () => {
                ctx.fillStyle = 'rgb(255, 0, 0)';
                ctx.fillRect(0, 0, 60, 60);
            }, { passive: true });
        </script>
    </body></html>"#;

    let (mut app, mut win, vp) = open_isolated(html, 400, 320);
    let mut fonts = FontSystem::new();
    let mut p = Painter::new(400, 320);
    let mut ref_p = Painter::new(400, 320);
    app.cur_tab_mut().paint(&mut p, &mut fonts, vp, false);

    // 1. Mutating an adopted CSSStyleSheet via `insertRule` must bump `visual_generation`
    //    and update BOTH `getComputedStyle` and rendered pixels!
    let bg_after = eval(
        &mut app,
        "window.__sheet.insertRule('#box { background-color: rgb(240, 20, 20); }', 1); \
         getComputedStyle(document.getElementById('box')).backgroundColor",
    );
    assert!(
        bg_after.contains("240") && bg_after.contains("20"),
        "expected adoptedStyleSheets insertRule to update computed style, got {bg_after}"
    );
    app.tick(&mut win);
    let mut p_after_sheet = Painter::new(400, 320);
    app.cur_tab_mut().paint(&mut p_after_sheet, &mut fonts, vp, false);
    assert_ne!(
        p.pixels, p_after_sheet.pixels,
        "adoptedStyleSheets mutation must visually repaint #box"
    );

    // 2. Scroll event listener mutating a 2D `<canvas>` inside trailing `flush_scroll_events()`
    //    must invalidate `RetainedScrollBuf` via `canvas_gen` + `bump_paint_epoch` so the red
    //    canvas pixels appear on the very next paint!
    app.cur_tab_mut().scroll_by(0.0, 20.0);
    let mut storage = BrowserStorage::in_memory();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    app.cur_tab_mut().paint(&mut p_after_sheet, &mut fonts, vp, false);

    // Compare against a fresh full repaint on a separate painter buffer.
    app.cur_tab_mut().paint(&mut ref_p, &mut fonts, vp, false);
    assert_eq!(
        p_after_sheet.pixels, ref_p.pixels,
        "scroll-listener canvas draw must not be skipped by RetainedScrollBuf"
    );
    // Pixel (10, 90) lies inside `<canvas id="cv">` (y=80..140 scrolled by 20px -> y=60..120).
    let px = p_after_sheet.pixels[90 * 400 + 10];
    assert_eq!(
        px, 0xFF_FF_00_00,
        "expected red canvas pixel (0xFFFF0000) drawn inside scroll listener, got {px:#010X}"
    );
    app.shutdown();
}

#[test]
fn yield_requested_does_not_split_promise_microtasks() {
    let html = r#"<!doctype html><html><body><script>
        window.__seq = [];
        window.__run = function() {
            Promise.resolve()
                .then(() => { window.__seq.push(1); })
                .then(() => { window.__seq.push(2); })
                .then(() => { window.__seq.push(3); });
            return window.__seq.length;
        };
    </script></body></html>"#;
    let (mut app, _win, _vp) = open_isolated(html, 320, 240);
    let intr = ferrum_js::Interrupt::default();
    intr.request_yield();
    let joined = intr.run(intr.version(), || {
        let _ = eval(&mut app, "window.__run()");
        eval(&mut app, "window.__seq.join(',')")
    });
    intr.clear_yield();
    assert_eq!(
        joined, "1,2,3",
        "soft yield request must NEVER split or drop Promise microtask checkpoint"
    );
    app.shutdown();
}

#[test]
fn smooth_scroll_cancels_on_resize_zoom_reduced_motion_hidden_and_js_scroll() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;}
        .spacer{height:5000px;}
    </style></head><body><div class="spacer"></div></body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 640, 480);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    app.cur_tab_mut().set_smooth_wheel_enabled(true);

    let trigger_smooth = |app: &mut BrowserApp, vp: Rect| {
        app.cur_tab_mut()
            .scroll_at(vp, vp.x + 120.0, vp.y + 120.0, 0.0, 200.0);
        assert!(
            app.cur_tab().has_active_smooth_scroll(),
            "expected smooth scroll animator to be active after wheel impulse"
        );
    };

    // 1. Viewport resize cancels smooth scroll.
    trigger_smooth(&mut app, vp);
    app.cur_tab_mut().set_viewport(720.0, 500.0, false);
    assert!(!app.cur_tab().has_active_smooth_scroll(), "resize must cancel smooth scroll");

    // 2. Zoom change cancels smooth scroll.
    trigger_smooth(&mut app, vp);
    app.cur_tab_mut().set_zoom(1.25);
    assert!(!app.cur_tab().has_active_smooth_scroll(), "zoom change must cancel smooth scroll");
    app.cur_tab_mut().set_zoom(1.0);

    // 3. Enabling reduced-motion cancels smooth scroll.
    trigger_smooth(&mut app, vp);
    app.cur_tab_mut().set_reduced_motion(true);
    assert!(!app.cur_tab().has_active_smooth_scroll(), "reduced motion must cancel smooth scroll");
    app.cur_tab_mut().set_reduced_motion(false);

    // 4. Hiding tab cancels smooth scroll so background tabs do not wake at 60 Hz.
    trigger_smooth(&mut app, vp);
    app.handle_event(WindowEvent::VisibilityChanged(false), &mut win);
    app.tick(&mut win);
    assert!(!app.cur_tab().has_active_smooth_scroll(), "hiding tab must cancel smooth scroll");
    app.handle_event(WindowEvent::VisibilityChanged(true), &mut win);
    app.tick(&mut win);

    // 5. Programmatic JS `window.scrollTo` cancels any residual smooth wheel delta.
    trigger_smooth(&mut app, vp);
    let _ = eval(&mut app, "window.scrollTo(0, 600)");
    app.tick(&mut win);
    assert!(
        !app.cur_tab().has_active_smooth_scroll(),
        "programmatic JS scrollTo must cancel smooth scroll"
    );
    assert!(
        (app.cur_tab().scroll_y - 600.0).abs() <= 1.0,
        "programmatic scrollTo target must not be overwritten, got {}",
        app.cur_tab().scroll_y
    );
    app.shutdown();
}

#[test]
fn offscreen_culled_animation_still_fires_lifecycle_events_and_advances_iteration() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;}
        @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }
        .spacer{height:5000px;}
        #off{width:40px;height:40px;background:#ef4444;}
        #off.go{animation:spin 45ms linear infinite;}
    </style></head><body>
        <div class="spacer"></div>
        <div id="off"></div>
        <script>
            window.__events = [];
            const el = document.getElementById('off');
            el.addEventListener('animationstart', () => window.__events.push('start'));
            el.addEventListener('animationiteration', () => window.__events.push('iter'));
        </script>
    </body></html>"#;
    let (mut app, mut win, _vp) = open_isolated(html, 480, 360);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    // Start the infinite animation AFTER initial load settles so it is culled offscreen
    // from tick 0 and we observe every iteration boundary cleanly!
    let _ = eval(&mut app, "document.getElementById('off').className = 'go'");
    app.tick(&mut win);
    app.render_and_present(&mut win);

    // Tick every ~12ms for ~220ms (> 4 iterations of 45ms) while `#off` stays offscreen at y=5000px!
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(220) {
        app.tick(&mut win);
        std::thread::sleep(Duration::from_millis(12));
    }
    let events = eval(&mut app, "window.__events.join(',')");
    let parts: Vec<&str> = events.split(',').filter(|s| !s.is_empty()).collect();
    assert_eq!(
        parts.first().copied(),
        Some("start"),
        "offscreen culled infinite animation must still fire animationstart, got {events:?}"
    );
    let iter_count = parts.iter().filter(|&&e| e == "iter").count();
    assert!(
        iter_count >= 2,
        "offscreen culled infinite animation must still fire animationiteration, got {events:?}"
    );
    app.shutdown();
}

#[test]
fn container_query_resize_updates_container_own_pseudo_elements() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;}
        #box{container-type:inline-size;width:120px;height:40px;color:rgb(10,10,10);}
        #child::before{content:"x";color:rgb(200,0,0);}
        @container (min-width: 200px) {
            #child::before{color:rgb(0,200,0);}
        }
    </style></head><body><div id="box"><span id="child"></span></div></body></html>"#;
    let (mut app, mut win, _vp) = open_isolated(html, 480, 240);
    let before_narrow = eval(
        &mut app,
        "getComputedStyle(document.getElementById('child'), '::before').color",
    );
    assert!(
        before_narrow.contains("200, 0, 0"),
        "expected narrow ::before color red, got {before_narrow}"
    );
    let _ = eval(
        &mut app,
        "document.getElementById('box').style.width = '260px'",
    );
    app.tick(&mut win);
    app.render_and_present(&mut win);
    let before_wide = eval(
        &mut app,
        "getComputedStyle(document.getElementById('child'), '::before').color",
    );
    assert!(
        before_wide.contains("0, 200, 0"),
        "expected resized container descendant ::before color green after StyleCache::update_sizes, got {before_wide}"
    );
    app.shutdown();
}

#[test]
fn repeating_marquee_transform_is_not_permanently_culled_after_offscreen_pass() {
    // An infinite marquee translating past `-256px` offscreen and back into view
    // must keep sampling across cycles instead of freezing permanently offscreen.
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes marquee {
            0% { transform: translateX(-900px); }
            50% { transform: translateX(40px); }
            100% { transform: translateX(-900px); }
        }
        #mq{width:80px;height:40px;background:rgb(220,38,38);
            animation:marquee 160ms linear infinite;}
    </style></head><body><div id="mq"></div></body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 400, 200);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut p = Painter::new(400, 200);
    let mut saw_red_onscreen = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(420) {
        app.tick(&mut win);
        app.cur_tab_mut().ensure_layout(&mut fonts);
        app.cur_tab_mut().paint(&mut p, &mut fonts, vp, false);
        if p.pixels.iter().any(|&px| px == 0xFF_DC_26_26) {
            saw_red_onscreen = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    assert!(
        saw_red_onscreen,
        "marquee starting at translateX(-900px) must not be permanently culled before entering viewport"
    );
    app.shutdown();
}

#[test]
fn passive_wheel_batches_stay_separate_across_distinct_targets() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;height:3000px;}
        #left{position:absolute;left:0;top:0;width:200px;height:300px;background:#e2e8f0;}
        #right{position:absolute;left:220px;top:0;width:200px;height:300px;background:#cbd5e1;}
    </style></head><body>
        <div id="left"></div>
        <div id="right"></div>
        <script>
            window.__log = [];
            document.getElementById('left').addEventListener('wheel', e => {
                window.__log.push('L:' + Math.round(e.deltaY));
            }, { passive: true });
            document.getElementById('right').addEventListener('wheel', e => {
                window.__log.push('R:' + Math.round(e.deltaY));
            }, { passive: true });
        </script>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 500, 320);
    app.cur_tab_mut().scroll_at(vp, 50.0, 50.0, 0.0, 60.0);
    app.cur_tab_mut().scroll_at(vp, 280.0, 50.0, 0.0, 80.0);
    app.tick(&mut win);
    let log = eval(&mut app, "window.__log.join(',')");
    assert_eq!(
        log, "L:60,R:80",
        "passive wheel events on distinct targets must NOT merge deltas into the second target"
    );
    app.shutdown();
}

#[test]
fn descriptor_defined_ontransitionend_handler_receives_transition_events() {
    let html = r#"<!doctype html><html><head><style>
        #t{width:40px;height:40px;opacity:1;transition:opacity 40ms linear;}
    </style></head><body>
        <div id="t"></div>
        <script>
            window.__ended = 0;
            const el = document.getElementById('t');
            Object.defineProperty(el, 'ontransitionend', {
                value: () => { window.__ended++; },
                configurable: true,
                writable: true,
            });
        </script>
    </body></html>"#;
    let (mut app, mut win, _vp) = open_isolated(html, 320, 200);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let _ = eval(&mut app, "document.getElementById('t').style.opacity = '0.2'");
    app.tick(&mut win);
    app.render_and_present(&mut win);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(260) {
        app.tick(&mut win);
        if eval(&mut app, "String(window.__ended)") == "1" {
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    assert_eq!(
        eval(&mut app, "String(window.__ended)"),
        "1",
        "Object.defineProperty(el, 'ontransitionend', ...) must still receive transitionend"
    );
    app.shutdown();
}

#[test]
fn wheel_speed_model_preserves_fractional_high_resolution_travel() {
    let mut model = WheelSpeedModel::default();
    model.set_override(Some(WheelScrollSetting::Lines(1)));
    let mut t = Instant::now();
    let mut total_px = 0.0_f32;
    for _ in 0..120 {
        t += Duration::from_millis(60);
        total_px += model.scale_vertical_delta(1.0 / 120.0, 800.0, t);
    }
    assert!(
        (total_px - 33.0).abs() <= 1.0,
        "120 fractional 1/120-notch events at 1 line must accumulate ~33px, got {total_px}"
    );
}

#[test]
fn smooth_scroll_preserves_residual_travel_per_target_container() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;height:100%;overflow:hidden;}
        #row{display:flex;width:400px;height:200px;}
        .box{width:200px;height:200px;overflow-y:auto;}
        .tall{height:1200px;}
    </style></head><body>
        <div id="row">
            <div id="a" class="box"><div class="tall"></div></div>
            <div id="b" class="box"><div class="tall"></div></div>
        </div>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 400, 240);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    app.cur_tab_mut().set_smooth_wheel_enabled(true);
    app.render_and_present(&mut win);

    // Wheel container #a (left half), then immediately move pointer to #b (right half) and wheel #b.
    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 80.0, vp.y + 80.0, 0.0, 120.0);
    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 300.0, vp.y + 80.0, 0.0, 120.0);
    assert!(app.cur_tab().has_active_smooth_scroll());

    let mut now = Instant::now();
    for _ in 0..40 {
        now += Duration::from_millis(16);
        if !app.cur_tab_mut().advance_smooth_scroll(now) && !app.cur_tab().has_active_smooth_scroll() {
            break;
        }
    }
    assert!(
        !app.cur_tab().has_active_smooth_scroll(),
        "smooth scroll animator should settle within 40 frames"
    );
    let a_top: f64 = eval(&mut app, "String(document.getElementById('a').scrollTop)")
        .parse()
        .unwrap();
    let b_top: f64 = eval(&mut app, "String(document.getElementById('b').scrollTop)")
        .parse()
        .unwrap();
    assert!(
        (a_top - 120.0).abs() <= 1.0,
        "#a must keep its full 120px smooth travel even after wheeling #b, got {a_top}"
    );
    assert!(
        (b_top - 120.0).abs() <= 1.0,
        "#b must scroll only its own 120px travel without stealing #a's residual, got {b_top}"
    );
    app.shutdown();
}

#[test]
fn offscreen_parent_with_visible_overflowing_child_is_not_culled() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes fade { 0% { opacity: 1; } 50% { opacity: 0.1; } 100% { opacity: 1; } }
        #parent{position:relative;left:-1000px;top:0;width:100px;height:100px;
                animation:fade 160ms linear infinite;}
        #child{position:absolute;left:1000px;top:0;width:80px;height:80px;background:rgb(255,0,0);}
    </style></head><body>
        <div id="parent"><div id="child"></div></div>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 200, 140);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut p1 = Painter::new(200, 140);
    let mut p2 = Painter::new(200, 140);
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    app.cur_tab_mut().paint(&mut p1, &mut fonts, vp, false);

    std::thread::sleep(Duration::from_millis(65));
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    app.cur_tab_mut().paint(&mut p2, &mut fonts, vp, false);

    assert_ne!(
        p1.pixels[40 * 200 + 40],
        p2.pixels[40 * 200 + 40],
        "offscreen parent with visible overflowing child must NOT be culled"
    );
    app.shutdown();
}

#[test]
fn queued_scroll_targets_wait_for_first_listener_microtask_checkpoint() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;height:100%;overflow:hidden;}
        #row{display:flex;width:400px;height:200px;}
        .box{width:200px;height:200px;overflow-y:auto;}
        .tall{height:1200px;}
    </style></head><body>
        <div id="row">
            <div id="s1" class="box"><div class="tall"></div></div>
            <div id="s2" class="box"><div class="tall"></div></div>
        </div>
        <script>
            window.__log = [];
            document.getElementById('s1').addEventListener('scroll', () => {
                window.__log.push('s1-scroll');
                Promise.resolve().then(() => {
                    const t0 = performance.now();
                    while (performance.now() - t0 < 8) {}
                    window.__log.push('s1-micro-1');
                }).then(() => {
                    const t0 = performance.now();
                    while (performance.now() - t0 < 8) {}
                    window.__log.push('s1-micro-2');
                }).then(() => {
                    window.__log.push('s1-micro-end');
                });
            });
            document.getElementById('s2').addEventListener('scroll', () => {
                window.__log.push('s2-scroll');
            });
        </script>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 400, 240);
    app.render_and_present(&mut win);

    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 80.0, vp.y + 80.0, 0.0, 80.0);
    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 300.0, vp.y + 80.0, 0.0, 80.0);

    {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        assert!(js.has_pending_scroll_events());
        js.with_scroll_budget(4.0, ferrum_js::JsRuntime::flush_scroll_events);
        assert!(
            js.has_pending_microtask_checkpoint(),
            "8ms Promise chain inside 4ms scroll budget must leave checkpoint_pending set"
        );
        assert!(
            js.has_pending_scroll_events(),
            "second queued scroll target must be preserved when checkpoint_pending is set"
        );
        // Calling flush_scroll_events again while checkpoint_pending is true must NOT dispatch #s2!
        assert!(!js.flush_scroll_events());
    }
    let mid = eval(&mut app, "window.__log.join(',')");
    assert!(
        !mid.contains("s2-scroll"),
        "#s2 scroll listener must not fire before #s1 microtask checkpoint completes, got: {mid}"
    );

    // Finishing the microtask checkpoint on subsequent turns must drain s1-micro-end BEFORE s2-scroll.
    for _ in 0..8 {
        app.tick(&mut win);
        if eval(&mut app, "window.__log.join(',')").contains("s2-scroll") {
            break;
        }
    }
    let final_log = eval(&mut app, "window.__log.join(',')");
    assert_eq!(
        final_log, "s1-scroll,s1-micro-1,s1-micro-2,s1-micro-end,s2-scroll",
        "scroll target ordering must complete first listener's Promise chain before dispatching next scroll target"
    );
    app.shutdown();
}

#[test]
fn visibility_hidden_parent_with_visible_child_is_not_culled() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes fade { 0% { opacity: 1; } 50% { opacity: 0.1; } 100% { opacity: 1; } }
        #parent{width:100px;height:100px;visibility:hidden;
                animation:fade 160ms linear infinite;}
        #child{width:80px;height:80px;visibility:visible;background:rgb(255,0,0);}
    </style></head><body>
        <div id="parent"><div id="child"></div></div>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 200, 140);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut p1 = Painter::new(200, 140);
    let mut p2 = Painter::new(200, 140);
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    app.cur_tab_mut().paint(&mut p1, &mut fonts, vp, false);

    std::thread::sleep(Duration::from_millis(65));
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    app.cur_tab_mut().paint(&mut p2, &mut fonts, vp, false);

    assert_ne!(
        p1.pixels[40 * 200 + 40],
        p2.pixels[40 * 200 + 40],
        "visibility:hidden parent with a visibility:visible descendant must NOT be culled"
    );
    app.shutdown();
}

#[test]
fn deferred_passive_wheel_batches_preserved_across_microtask_checkpoint() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;height:3000px;}
        #left{position:absolute;left:0;top:0;width:160px;height:180px;overflow-y:auto;background:#e2e8f0;}
        #right{position:absolute;left:180px;top:0;width:160px;height:180px;background:#cbd5e1;}
        .tall{height:900px;}
    </style></head><body>
        <div id="left"><div class="tall"></div></div>
        <div id="right"></div>
        <script>
            window.__wlog = [];
            document.getElementById('left').addEventListener('scroll', () => {
                Promise.resolve().then(() => {
                    const t0 = performance.now();
                    while (performance.now() - t0 < 8) {}
                }).then(() => {
                    const t0 = performance.now();
                    while (performance.now() - t0 < 8) {}
                }).then(() => {
                    window.__wlog.push('micro-end');
                });
            });
            document.getElementById('left').addEventListener('wheel', e => {
                window.__wlog.push('L:' + Math.round(e.deltaY));
            }, { passive: true });
            document.getElementById('right').addEventListener('wheel', e => {
                window.__wlog.push('R:' + Math.round(e.deltaY));
            }, { passive: true });
        </script>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 420, 260);
    app.render_and_present(&mut win);

    // First wheel over #left scrolls #left and queues its `scroll` event + passive `wheel` batch.
    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 60.0, vp.y + 60.0, 0.0, 60.0);
    // Run budgeted scroll flush so `has_pending_microtask_checkpoint()` becomes true while
    // #left's passive wheel batch is still pending.
    {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        js.with_scroll_budget(4.0, ferrum_js::JsRuntime::flush_scroll_events);
        assert!(js.has_pending_microtask_checkpoint());
    }
    // While the microtask checkpoint is pending, wheel over #right (distinct target!).
    // The earlier #left passive wheel batch MUST NOT be overwritten/dropped!
    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 240.0, vp.y + 60.0, 0.0, 80.0);

    for _ in 0..8 {
        app.tick(&mut win);
        if eval(&mut app, "window.__wlog.join(',')").contains("R:80") {
            break;
        }
    }
    let log = eval(&mut app, "window.__wlog.join(',')");
    assert_eq!(
        log, "micro-end,L:60,R:80",
        "both passive wheel batches must be preserved and delivered after checkpoint finishes, got: {log}"
    );
    app.shutdown();
}

#[test]
fn offscreen_body_canvas_background_animation_is_not_culled() {
    let html = r#"<!doctype html><html><head><style>
        html{margin:0;padding:0;background:transparent;}
        @keyframes bg { 0% { background-color: rgb(0,0,255); } 50% { background-color: rgb(255,0,0); } 100% { background-color: rgb(0,0,255); } }
        body{margin:2000px 0 0 0;padding:0;height:50px;animation:bg 160ms linear infinite;}
    </style></head><body></body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 200, 140);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut p1 = Painter::new(200, 140);
    let mut p2 = Painter::new(200, 140);
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    app.cur_tab_mut().paint(&mut p1, &mut fonts, vp, false);

    std::thread::sleep(Duration::from_millis(65));
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    app.cur_tab_mut().paint(&mut p2, &mut fonts, vp, false);

    assert_ne!(
        p1.pixels[50 * 200 + 50],
        p2.pixels[50 * 200 + 50],
        "offscreen <body> propagating animated canvas background must NOT be culled"
    );
    app.shutdown();
}

#[test]
fn keyboard_home_cancels_pending_smooth_wheel_scroll() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;height:4000px;background:#ffffff;}
    </style></head><body></body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 400, 300);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    app.cur_tab_mut().set_smooth_wheel_enabled(true);
    app.render_and_present(&mut win);

    app.cur_tab_mut()
        .scroll_at(vp, vp.x + 100.0, vp.y + 100.0, 0.0, 400.0);
    assert!(app.cur_tab().scroll_y > 0.0);
    assert!(app.cur_tab().has_active_smooth_scroll());

    let mut storage = BrowserStorage::in_memory();
    let handled = app.cur_tab_mut().handle_key_down(
        ferrum_platform::Key::Home,
        "Home",
        0,
        ferrum_platform::Modifiers::default(),
        false,
        &mut storage,
    );
    assert!(handled);
    assert_eq!(app.cur_tab().scroll_y, 0.0, "Home must jump to top");
    assert!(
        !app.cur_tab().has_active_smooth_scroll(),
        "Home must cancel pending smooth wheel travel"
    );

    let mut now = Instant::now();
    for _ in 0..20 {
        now += Duration::from_millis(16);
        assert!(!app.cur_tab_mut().advance_smooth_scroll(now));
    }
    assert_eq!(
        app.cur_tab().scroll_y,
        0.0,
        "residual smooth wheel travel must not pull document away from top after Home"
    );
    app.shutdown();
}

#[test]
fn scrollbar_thumb_refreshes_on_document_height_change_and_persists_across_chrome_reuse() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#fff;}
        #grow{display:block;width:120px;height:40px;background:#3b82f6;border:0;}
        #recolor{display:block;width:120px;height:40px;background:#10b981;border:0;}
        #spacer{height:1200px;}
    </style></head><body>
        <button id="grow" onclick="document.getElementById('spacer').style.height='6000px'"></button>
        <button id="recolor" onclick="this.style.backgroundColor='#ef4444'"></button>
        <div id="spacer"></div>
    </body></html>"#;
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 800,
        height: 600,
        ..Default::default()
    });
    let mut app = BrowserApp::new(800, 600, Some(&data_url(html)));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if !app.cur_tab().is_loading() && app.cur_tab().max_scroll_y() > 500.0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    app.render_and_present(&mut win);
    let thumb_before = app.chrome_layout.scrollbar_thumb;
    let max_before = app.cur_tab().max_scroll_y();
    assert!(
        thumb_before.height > 28.0,
        "initial scrollbar thumb must be populated, got {thumb_before:?}"
    );
    let vp = app.chrome_layout.webpage_viewport;
    let sb = app.chrome_layout.scrollbar_track;
    let stride = app.painter.width as usize;
    let sb_sample_x = (sb.x + sb.width * 0.5).floor() as usize;
    let sb_pixels_before: Vec<u32> = (sb.y.floor() as usize..(sb.bottom().ceil() as usize).min(app.painter.height as usize))
        .map(|y| app.painter.pixels[y * stride + sb_sample_x])
        .collect();

    // Click #grow to expand document height from 1200px to 6000px without scrolling.
    let click = |app: &mut BrowserApp, win: &mut PlatformWindow, x: f32, y: f32| {
        let modifiers = ferrum_platform::Modifiers::default();
        app.handle_event(WindowEvent::MouseMove { x, y, modifiers }, win);
        app.handle_event(
            WindowEvent::MouseDown {
                x,
                y,
                button: ferrum_platform::MouseButton::Left,
                modifiers,
            },
            win,
        );
        app.handle_event(
            WindowEvent::MouseUp {
                x,
                y,
                button: ferrum_platform::MouseButton::Left,
                modifiers,
            },
            win,
        );
    };
    click(&mut app, &mut win, vp.x + 50.0, vp.y + 20.0);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(4) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
        }
        if app.cur_tab().max_scroll_y() > max_before + 3000.0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    app.render_and_present(&mut win);
    let thumb_after = app.chrome_layout.scrollbar_thumb;
    assert!(
        thumb_after.height < thumb_before.height - 20.0,
        "expanding document height must shrink scrollbar_thumb ({} -> {})",
        thumb_before.height,
        thumb_after.height
    );
    let sb_pixels_after: Vec<u32> = (sb.y.floor() as usize..(sb.bottom().ceil() as usize).min(app.painter.height as usize))
        .map(|y| app.painter.pixels[y * stride + sb_sample_x])
        .collect();
    assert_ne!(
        sb_pixels_before, sb_pixels_after,
        "expanding document height must repaint scrollbar track pixels"
    );

    // Click #recolor for a localized paint update (no scroll or height change):
    // `chrome_layout.scrollbar_thumb` must stay preserved instead of zeroing out.
    click(&mut app, &mut win, vp.x + 50.0, vp.y + 60.0);
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_secs(2) {
        app.tick(&mut win);
        if app.needs_redraw {
            app.render_and_present(&mut win);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        (app.chrome_layout.scrollbar_thumb.height - thumb_after.height).abs() < 0.5,
        "localized viewport update with chrome reuse must preserve chrome_layout.scrollbar_thumb"
    );
    app.shutdown();
}

#[test]
fn invisible_layout_animation_still_moves_visible_sibling() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes grow { 0% { height: 20px; } 50% { height: 120px; } 100% { height: 20px; } }
        #spacer{width:100px;height:20px;opacity:0;visibility:hidden;
                animation:grow 160ms linear infinite;}
        #sib{width:100px;height:40px;background:#ef4444;}
    </style></head><body>
        <div id="spacer"></div>
        <div id="sib"></div>
    </body></html>"#;
    let (mut app, mut win, _vp) = open_isolated(html, 200, 220);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    let top0: f64 = eval(&mut app, "String(document.getElementById('sib').getBoundingClientRect().top)")
        .parse()
        .unwrap();

    std::thread::sleep(Duration::from_millis(65));
    app.tick(&mut win);
    app.cur_tab_mut().ensure_layout(&mut fonts);
    let top1: f64 = eval(&mut app, "String(document.getElementById('sib').getBoundingClientRect().top)")
        .parse()
        .unwrap();

    assert!(
        (top1 - top0).abs() > 10.0,
        "layout-affecting animation on opacity:0/visibility:hidden element must still move visible sibling ({top0} -> {top1})"
    );
    app.shutdown();
}

#[test]
fn opacity_zero_parent_transform_still_triggers_child_intersection_observer() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes slide { 0% { transform: translateX(-300px); } 50% { transform: translateX(40px); } 100% { transform: translateX(-300px); } }
        #parent{position:fixed;top:20px;left:0;width:80px;height:80px;opacity:0;
                animation:slide 200ms linear infinite;}
        #child{width:60px;height:60px;}
    </style></head><body>
        <div id="parent"><div id="child"></div></div>
        <script>
            window.__seenIn = false;
            new IntersectionObserver(entries => {
                for (const e of entries) {
                    if (e.isIntersecting) window.__seenIn = true;
                }
            }).observe(document.getElementById('child'));
        </script>
    </body></html>"#;
    let (mut app, mut win, _vp) = open_isolated(html, 260, 200);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(450) {
        app.tick(&mut win);
        app.cur_tab_mut().ensure_layout(&mut fonts);
        if eval(&mut app, "String(window.__seenIn)") == "true" {
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    assert_eq!(
        eval(&mut app, "String(window.__seenIn)"),
        "true",
        "IntersectionObserver on a child of an opacity:0 transform-animated parent must observe it crossing into the viewport"
    );
    app.shutdown();
}

#[test]
fn culled_animation_resamples_on_get_computed_style_and_bounding_rect() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes fade { 0% { opacity: 0.1; } 100% { opacity: 0.9; } }
        @keyframes slide { 0% { transform: translateX(0px); } 100% { transform: translateX(200px); } }
        #wrap{opacity:0;}
        #a{width:40px;height:40px;animation:fade 1200ms linear infinite;}
        #a::before{content:"";display:block;width:10px;height:10px;animation:fade 1200ms linear infinite;}
        #b{width:40px;height:40px;animation:slide 1200ms linear infinite;}
    </style></head><body>
        <div id="wrap"><div id="a"></div><div id="b"></div></div>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 260, 200);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(260, 200);
    app.tick(&mut win);
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);

    let op0: f64 = eval(&mut app, "getComputedStyle(document.getElementById('a')).opacity")
        .parse()
        .unwrap();
    let pop0: f64 = eval(
        &mut app,
        "getComputedStyle(document.getElementById('a'), '::before').opacity",
    )
    .parse()
    .unwrap();
    let x0: f64 = eval(&mut app, "String(document.getElementById('b').getBoundingClientRect().left)")
        .parse()
        .unwrap();

    std::thread::sleep(Duration::from_millis(160));
    let mut storage = BrowserStorage::in_memory();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    assert!(
        !app.cur_tab().js.as_ref().unwrap().animation_changed(),
        "animations under opacity:0 parent must stay culled for painting"
    );

    let op1: f64 = eval(&mut app, "getComputedStyle(document.getElementById('a')).opacity")
        .parse()
        .unwrap();
    let pop1: f64 = eval(
        &mut app,
        "getComputedStyle(document.getElementById('a'), '::before').opacity",
    )
    .parse()
    .unwrap();
    let x1: f64 = eval(&mut app, "String(document.getElementById('b').getBoundingClientRect().left)")
        .parse()
        .unwrap();
    assert!(
        op1 - op0 > 0.05,
        "getComputedStyle(el).opacity must resample culled animation synchronously ({op0} -> {op1})"
    );
    assert!(
        pop1 - pop0 > 0.05,
        "getComputedStyle(el, '::before').opacity must resample culled animation synchronously ({pop0} -> {pop1})"
    );
    assert!(
        x1 - x0 > 12.0,
        "getBoundingClientRect() must resample culled transform animation synchronously ({x0} -> {x1})"
    );
    app.shutdown();
}

#[test]
fn offscreen_brief_keyframe_transform_pass_is_not_culled() {
    // Leaf positioned at left: 2000px with translateX(0px) at 0%, 20%, 100%
    // and translateX(-2000px) at 10% enters the 400px viewport around 10%
    // even though [0, 0.25, 0.5, 0.75, 1.0] are all offscreen.
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes briefpass {
            0%   { transform: translateX(0px); }
            10%  { transform: translateX(-2000px); }
            20%  { transform: translateX(0px); }
            100% { transform: translateX(0px); }
        }
        @keyframes overshoot {
            0%   { transform: translateX(0px); }
            100% { transform: translateX(40px); }
        }
        @keyframes offspin {
            0%   { transform: rotate(0deg); }
            100% { transform: rotate(360deg); }
        }
        #brief{position:absolute;left:2000px;top:20px;width:40px;height:40px;background:#ef4444;
               animation:briefpass 2s linear infinite;}
        #over{position:absolute;left:800px;top:20px;width:40px;height:40px;background:#3b82f6;}
        #over.run{animation:overshoot 2s cubic-bezier(0.5, -25, 0.5, 1) infinite;}
        #spin{position:absolute;left:20px;top:2200px;width:40px;height:40px;background:#10b981;}
        #spin.run{animation:offspin 1s linear infinite;}
    </style></head><body>
        <div id="brief"></div>
        <div id="over"></div>
        <div id="spin"></div>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 400, 300);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(400, 300);
    app.tick(&mut win);
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);

    // 1. Brief 10% keyframe pass must NOT be culled even when phase starts at 0% (offscreen).
    let mut storage = BrowserStorage::in_memory();
    app.cur_tab_mut().js.as_mut().unwrap().acknowledge_animation();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    assert!(
        app.cur_tab().js.as_ref().unwrap().animation_changed(),
        "infinite transform animation entering viewport at 10% keyframe must NOT be culled"
    );

    // 2. Overshoot cubic-bezier offscreen transform must NOT be culled.
    let _ = eval(
        &mut app,
        "document.getElementById('brief').style.animation = 'none'; \
         document.getElementById('over').className = 'run';",
    );
    app.cur_tab_mut().needs_style_and_layout = true;
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);
    app.cur_tab_mut().js.as_mut().unwrap().acknowledge_animation();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    assert!(
        app.cur_tab().js.as_ref().unwrap().animation_changed(),
        "offscreen transform animation with overshoot cubic-bezier easing must NOT be culled"
    );

    // 3. Truly offscreen rotate(0..360deg) spinner far below viewport MUST still be culled.
    let _ = eval(
        &mut app,
        "document.getElementById('over').className = ''; \
         document.getElementById('spin').className = 'run';",
    );
    app.cur_tab_mut().needs_style_and_layout = true;
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);
    app.cur_tab_mut().js.as_mut().unwrap().acknowledge_animation();
    let _ = app.cur_tab_mut().tick_input(&mut storage);
    assert!(
        !app.cur_tab().js.as_ref().unwrap().animation_changed(),
        "offscreen 2D spinner at y=2200px must stay culled"
    );
    app.shutdown();
}

#[test]
fn infinite_waapi_display_animation_is_not_culled_during_display_none_phase() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        #blink{width:80px;height:80px;background:#ef4444;}
    </style></head><body>
        <div id="blink"></div>
        <script>
            document.getElementById('blink').animate(
                [
                    { display: 'none', offset: 0 },
                    { display: 'block', offset: 0.45 },
                    { display: 'block', offset: 1 }
                ],
                { duration: 240, iterations: Infinity }
            );
        </script>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 200, 160);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(200, 160);
    app.tick(&mut win);
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);

    // During the initial `display: none` phase, the infinite WAAPI display animation
    // must NOT be culled, so advancing frames transitions it back to visible `display: block`.
    let mut saw_red = false;
    let mut storage = BrowserStorage::in_memory();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(600) {
        app.cur_tab_mut().js.as_mut().unwrap().acknowledge_animation();
        let _ = app.cur_tab_mut().tick_input(&mut storage);
        assert!(
            app.cur_tab().js.as_ref().unwrap().animation_changed()
                || app.cur_tab().needs_style_and_layout,
            "infinite display animation must remain active and never be culled during display:none phase"
        );
        app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);
        if painter.pixels[40 * 200 + 40] == 0xFF_EF_44_44 {
            saw_red = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    assert!(
        saw_red,
        "infinite WAAPI animation alternating display:none -> display:block must repaint visible box when reaching visible phase"
    );
    app.shutdown();
}

#[test]
fn offscreen_animated_box_shadow_from_none_is_not_culled() {
    let html = r#"<!doctype html><html><head><style>
        html,body{margin:0;padding:0;background:#ffffff;}
        @keyframes castshadow {
            0%   { box-shadow: none; }
            40%  { box-shadow: none; }
            50%  { box-shadow: -2000px 0 0 0 rgb(239, 68, 68); }
            100% { box-shadow: -2000px 0 0 0 rgb(239, 68, 68); }
        }
        #caster{
            position:absolute;left:2000px;top:20px;width:40px;height:40px;
            background:#3b82f6;
            animation:castshadow 240ms linear infinite;
        }
    </style></head><body>
        <div id="caster"></div>
    </body></html>"#;
    let (mut app, mut win, vp) = open_isolated(html, 200, 120);
    app.set_reduced_motion(ReducedMotionPreference::Off);
    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(200, 120);
    app.tick(&mut win);
    app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);

    // During the initial `box-shadow: none` phase, the offscreen element must NOT
    // be culled so its later `-2000px` shadow visibly paints into the viewport.
    let mut saw_shadow = false;
    let mut storage = BrowserStorage::in_memory();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(600) {
        app.cur_tab_mut().js.as_mut().unwrap().acknowledge_animation();
        let _ = app.cur_tab_mut().tick_input(&mut storage);
        assert!(
            app.cur_tab().js.as_ref().unwrap().animation_changed(),
            "offscreen infinite box-shadow animation starting from none must NOT be culled"
        );
        app.cur_tab_mut().paint(&mut painter, &mut fonts, vp, false);
        if painter.pixels[40 * 200 + 20] == 0xFF_EF_44_44 {
            saw_shadow = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    assert!(
        saw_shadow,
        "offscreen element's animated box-shadow must visibly paint into the viewport"
    );
    app.shutdown();
}
