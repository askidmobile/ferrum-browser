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
        @keyframes eq { from { height: 4px; } to { height: 24px; } }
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
            if max_sy > 600.0 && !app.cur_tab().is_loading() && js_net_idle {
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
        if app.cur_tab().max_scroll_y() > 600.0 {
            let first = *desktop_hydrated.get_or_insert_with(Instant::now);
            if first.elapsed() >= Duration::from_secs(3) && !app.cur_tab().is_loading() {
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
