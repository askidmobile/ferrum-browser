//! In-process diagnostic for reproducible, isolated page loads. No user profile,
//! desktop input or DevTools injection. Use the desktop app for presentation FPS.
//! cargo run --release --example page_probe -- URL seconds runs width height [selector ...]
//! Set FERRUM_PROBE_PNG to a filename prefix for viewport snapshots.
//! FERRUM_PROBE_THEME=light or dark selects the isolated profile's theme.
//! FERRUM_PROBE_BOXES prints the physical box hierarchy near matching nodes.
//! To exercise HTTP persistence use a dedicated FERRUM_PROBE_PROFILE name
//! under target/probe-profiles/. The default session stays in memory.
//! FERRUM_PROBE_CLICK=seconds,x,y dispatches one left click in viewport coordinates.
//! FERRUM_PROBE_FRAMES enables bounded, same-origin frame diagnostics.
//! With that flag, FERRUM_PROBE_FRAME_SELECTORS accepts up to eight CSS
//! queries separated by |. Only changes to the aggregate counts are printed.

use ferrum_browser::app::BrowserApp;
use ferrum_image::RgbaImage;
use ferrum_net::Url;
use ferrum_platform::{Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::time::{Duration, Instant};

#[derive(Default)]
struct FrameReport {
    errors: std::collections::HashSet<String>,
    peak_frames: usize,
    peak_nodes: usize,
    peak_pending: usize,
    selectors: Vec<ferrum_css::selector::DomQuery>,
    counts: Vec<usize>,
    last_counts: Vec<usize>,
    samples: u8,
}

fn frame_error_text(text: &str) -> String {
    // Error messages may contain URLs, cookies or echoed request headers.
    // Stop at the first potentially sensitive token and omit the entire tail.
    let prefix: String = text.chars().take(512).collect();
    let mut result = String::new();
    for word in prefix.split_whitespace().take(24) {
        let lower = word.to_ascii_lowercase();
        if !result.is_empty() {
            result.push(' ');
        }
        if word.contains(['?', '#', '=']) || word.contains("://")
            || ["cookie", "authorization", "bearer", "token", "password"]
                .iter().any(|key| lower.contains(key))
        {
            result.push_str("[redacted]");
            break;
        }
        result.push_str(word);
    }
    result.chars().take(160).collect()
}

impl FrameReport {
    fn new(enabled: bool) -> Self {
        let mut result = Self::default();
        if enabled && let Ok(text) = std::env::var("FERRUM_PROBE_FRAME_SELECTORS") {
            for query in text.split('|').map(str::trim).filter(|q| !q.is_empty()).take(8) {
                assert!(query.len() <= 256, "frame query too long");
                result.selectors.push(
                    ferrum_css::selector::DomQuery::parse(query)
                        .unwrap_or_else(|_| panic!("invalid frame selector")),
                );
            }
            result.counts.resize(result.selectors.len(), 0);
        }
        result
    }

    fn sample(&mut self, tab: &ferrum_browser::tab::Tab, elapsed: Duration) {
        self.counts.fill(0);
        let frames = self.observe(tab, 1);
        self.peak_frames = self.peak_frames.max(frames);
        if frames > 0 && self.samples < 40 && self.last_counts != self.counts {
            println!("frame_counts ms={} values={:?}", elapsed.as_millis(), self.counts);
            self.last_counts.clone_from(&self.counts);
            self.samples += 1;
        }
    }

    fn observe(&mut self, tab: &ferrum_browser::tab::Tab, depth: usize) -> usize {
        let mut count = 0;
        for child in tab.embedded_tabs() {
            count += 1;
            self.peak_pending = self.peak_pending.max(child.pending_requests);
            if let Some(js) = &child.js {
                self.peak_nodes = self.peak_nodes.max(js.doc.nodes.len());
                if self.samples < 40 && !self.selectors.is_empty() {
                    let state = ferrum_css::InteractionState::default();
                    for (query, total) in self.selectors.iter().zip(&mut self.counts) {
                        *total += query.all(&js.doc, js.doc.root(), &state).len();
                    }
                }
                for entry in js.console.iter().rev().take(64) {
                    if self.errors.len() >= 8 {
                        break;
                    }
                    if entry.level == ferrum_js::LogLevel::Error {
                        let message = frame_error_text(&entry.text);
                        if self.errors.insert(message.clone()) {
                            println!("frame_error depth={depth} text={message:?}");
                        }
                    }
                }
            }
            count += self.observe(child, depth + 1);
        }
        count
    }
}

fn snapshot(app: &BrowserApp, prefix: &str, pass: usize) {
    let view = app.chrome_layout.webpage_viewport;
    let painter = &app.painter;
    let mut image = RgbaImage::new(view.width as u32, view.height as u32);
    for (out, row) in image.data.chunks_exact_mut(image.width as usize * 4).zip(
        painter
            .pixels
            .chunks_exact(painter.width as usize)
            .skip(view.y as usize),
    ) {
        for (dst, p) in out
            .chunks_exact_mut(4)
            .zip(row.iter().skip(view.x as usize))
        {
            dst.copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
        }
    }
    std::fs::write(format!("{prefix}-{pass}.png"), image.encode_png()).unwrap();
}

fn report_boxes(tab: &ferrum_browser::tab::Tab, selectors: &[String]) {
    let (Some(doc), Some(layout)) = (tab.doc(),tab.layout.as_ref()) else { return };
    let mut requested = std::collections::HashSet::new();
    for selector in selectors {
        let ids = ferrum_css::query_selector_all(doc, doc.root(), selector).expect("invalid CSS selector");
        requested.extend(ids.into_iter().take(16));
    }
    let mut todo = vec![(layout.root(), None, 0usize, 0usize)];
    let mut printed = 0;
    while let Some((node, owner, depth, remaining)) = todo.pop() {
        let matched = node.dom_node.is_some_and(|id| requested.contains(&id));
        if matched || remaining > 0 {
            let d = &node.dims;
            let s = &node.style;
            let id = node.dom_node.map(|n| n.0);
            let element = node.dom_node.and_then(|n| doc.as_element(n));
            let tag = element.map_or("-", |el| el.tag_name.as_str());
            let element_id = element.and_then(|el| el.get_attr("id")).unwrap_or("");
            let outer = d.border_box();
            println!("geometry {depth} {id:?} {owner:?} {tag}#{} x={:.1} y={:.1} w={:.1} h={:.1} pad={:.1},{:.1},{:.1},{:.1} margin={:.1},{:.1},{:.1},{:.1} {:?} {:?} {:?} align={:?}/{:?}/{:?} {:?} size={:?}/{:?} font={:.1}/{:.1} hidden={} text={}",
                element_id.chars().take(46).collect::<String>(),
                outer.x,outer.y,outer.width,outer.height,
                d.padding.top,d.padding.right,d.padding.bottom,d.padding.left,
                d.margin.top,d.margin.right,d.margin.bottom,d.margin.left,
                s.display,s.position,s.flex_direction,s.justify_content,s.align_items,s.text_align,
                s.box_sizing,s.width,s.height,s.font_size,s.line_height,s.visibility_hidden,node.text_runs.len());
            if let Some(dom) = node.dom_node {
                let children = doc.flat_children(dom).into_iter().take(10)
                    .map(|n| if let Some(el) = doc.as_element(n) {
                        let display = tab.styles.get(&n).map(|st| st.display);
                        format!("{}:{display:?}",el.tag_name)
                    } else {
                        let text = doc.text_content(n);
                        format!("t({},{})",text.len(),text.trim().len())
                    }).collect::<Vec<_>>().join(" ");
                println!("details {} flex={:?}/{:?}/{:?} w={:?}..{:?} pos={:?}/{:?}/{:?}/{:?} ws={:?} clip={:?}/{:?} clamp={:?} children={children}",
                    dom.0,s.flex_grow,s.flex_shrink,s.flex_basis,s.min_width,s.max_width,
                    s.top,s.right,s.bottom,s.left,s.white_space,s.overflow_x,s.overflow_y,s.line_clamp);
            }
            if let Some(first) = node.text_runs.first() && let Some(last) = node.text_runs.last() {
                println!("runs {id:?} first={:.1},{:.1} last={:.1},{:.1} baseline={:.1}",
                         first.rect.x,first.rect.y,last.rect.right(),last.rect.bottom(),last.baseline_y);
            }
            printed+=1;
            if printed>=384 {break;}
        }
        let next_depth = if matched { 4 } else { remaining.saturating_sub(1) };
        for child in node.children().iter().rev() {
            todo.push((child,node.dom_node.map(|n| n.0),depth+1,next_depth));
        }
    }
}

fn report(app: &BrowserApp, selectors: &[String]) {
    let t = app.cur_tab();
    if std::env::var_os("FERRUM_PROBE_BOXES").is_some() {
        report_boxes(t,selectors);
    }
    let Some(doc) = t.doc() else { return };
    let Some(layout) = t.layout.as_ref() else {
        return;
    };
    let errors =
        t.js.as_ref()
            .into_iter()
            .flat_map(|js| &js.console)
            .filter(|c| c.level == ferrum_js::LogLevel::Error)
            .collect::<Vec<_>>();
    println!(
        "document viewport={}x{} elements={} images={} pending={} errors={} title={:?}",
        t.viewport_w,
        t.viewport_h,
        layout.node_bounds.len(),
        t.images.len(),
        t.pending_requests,
        errors.len(),
        t.title.chars().take(96).collect::<String>()
    );
    for error in errors.iter().take(5) {
        println!(
            "error {:?}",
            error.text.chars().take(160).collect::<String>()
        );
    }
    let count = t.net_logs.len();
    if let Some(js) = &t.js {
        print!("navigation_ms");
        for (name, value) in js.document_milestones() {
            if let Some(ms) = value {
                print!(" {name}={ms:.3}");
            }
        }
        println!();
    }
    let failure = t
        .net_logs
        .iter()
        .filter(|r| r.status == 0 || r.status >= 400)
        .count();
    let hits = t
        .net_logs
        .iter()
        .filter(|r| r.from_cache && r.transfer_size == 0)
        .count();
    let validated = t
        .net_logs
        .iter()
        .filter(|r| r.from_cache && r.transfer_size != 0)
        .count();
    let transferred: usize = t.net_logs.iter().map(|r| r.transfer_size).sum();
    let decoded: usize = t.net_logs.iter().map(|r| r.size_bytes).sum();
    println!(
        "network entries={count} failed={failure} local={hits} validated={validated} transfer_size={transferred} decoded={decoded}"
    );
    let stats = t.http.cache.stats();
    println!(
        "profile ram_entries={} disk_entries={} hits={} misses={} revalidations={} cookies={}",
        stats.entries,
        stats.disk_entries,
        stats.hits,
        stats.misses,
        stats.revalidations,
        t.http.cookies.count_for_url(&t.url)
    );
    for selector in selectors {
        let ids = ferrum_css::query_selector_all(doc, doc.root(), selector)
            .expect("invalid CSS selector");
        println!("selector {selector} count={}", ids.len());
        for &id in ids.iter().take(12) {
            let Some(el) = doc.as_element(id) else {
                continue;
            };
            let Some(s) = t.styles.get(&id) else { continue };
            let cls = el
                .get_attr("class")
                .unwrap_or_default()
                .chars()
                .take(72)
                .collect::<String>();
            let rect = layout.node_bounds.get(&id);
            println!(
                "box {} {:?} {}.{} {:?} {:?} {:?} {:?}x{:?} offset=({:?},{:?})",
                id.0,
                doc.nodes[id.0].parent,
                el.tag_name,
                cls,
                rect,
                s.display,
                s.position,
                s.width,
                s.height,
                s.left,
                s.top
            );
        }
    }
}

fn print_long_tasks(js: &ferrum_js::JsRuntime, last: &mut Option<Instant>, elapsed: f64) {
    for r in js.long_tasks() {
        if last.is_none_or(|t| r.recorded_at > t) {
            let stage = ferrum_js::PerfStage::from_u8(r.stage as u8).short_tag();
            println!(
                "longtask wall={:.3} at_ms={} dur_us={} stage={} long={} detail={:?}",
                elapsed, r.at_ms, r.duration_us, stage, r.is_long_task, r.detail
            );
        }
        if last.is_none_or(|t| r.recorded_at > t) {
            *last = Some(r.recorded_at);
        }
    }
}

fn print_timer_records(recs: Vec<ferrum_js::TimerTraceRecord>, elapsed: f64) {
    for r in recs {
        println!(
            "timer wall={:.3} kind={} wall_us={} cb_us={} settle_us={} mt_us={} gc_us={} style_us={} layout_us={} events_us={} eval_us={} due_lat_ms={:.1} due_ms={:.1} start_ms={:.1} pending={} due_count={} idle_to={} idle_rem_ms={:.1} label={:?}",
            elapsed,
            r.kind,
            r.wall_us,
            r.callback_us,
            r.settle_us,
            r.microtasks_us,
            r.gc_us,
            r.style_us,
            r.layout_us,
            r.events_us,
            r.eval_us,
            r.due_latency_ms,
            r.due_ms,
            r.start_ms,
            r.pending,
            r.due_count,
            r.idle_timeout,
            r.idle_remaining_ms,
            r.label
        );
    }
}

fn print_function_profile(js: &mut ferrum_js::JsRuntime) {
    js.set_function_profiling(true);
    let p = js.take_function_profile();
    if p.interpreter.calls == 0
        && p.bytecode.calls == 0
        && p.builtin.calls == 0
        && p.numeric.calls == 0
        && p.other.calls == 0
    {
        return;
    }
    println!(
        "fnprof functions={} interp={}/{} bytecode={}/{} builtin={}/{} numeric={}/{} other={}/{}",
        p.functions,
        p.interpreter.calls,
        p.interpreter.self_ns,
        p.bytecode.calls,
        p.bytecode.self_ns,
        p.builtin.calls,
        p.builtin.self_ns,
        p.numeric.calls,
        p.numeric.self_ns,
        p.other.calls,
        p.other.self_ns
    );
    for (i, reason) in ferrum_js::FallbackReason::ALL.iter().enumerate() {
        let c = p.fallback[i];
        if c.calls > 0 {
            println!(
                "fnprof_fallback reason={:?} calls={} ns={}",
                reason, c.calls, c.self_ns
            );
        }
    }
}

fn main() {
    let media_trace = ferrum_media::trace_start().is_some();
    if media_trace {
        let unix_us = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_micros();
        ferrum_media::trace(format_args!("event=probe_start unix_us={unix_us}"));
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    let Some(address) = args.first() else {
        eprintln!(
            "page_probe URL [seconds [runs [viewport_width viewport_height [selectors ...]]]]"
        );
        std::process::exit(2);
    };
    let url = Url::parse(address).expect("absolute URL required");
    let number = |i: usize, default: u32| {
        args.get(i)
            .map_or(default, |s| s.parse().expect("expected integer"))
    };
    let period = Duration::from_secs(number(1, 10).clamp(1, 3600) as u64);
    let runs = number(2, 1).clamp(1, 20);
    let w = number(3, 1308).clamp(320, 4096) + 12;
    let h = number(4, 748).clamp(200, 4096) + ferrum_browser::ui::top_height(true) as u32;
    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: w,
        height: h,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(w, h, Some("about:blank"));
    if let Ok(theme) = std::env::var("FERRUM_PROBE_THEME") {
        assert!(matches!(theme.as_str(), "light" | "dark"), "expected light or dark");
        if app.storage.settings.dark_mode != (theme == "dark") {
            app.toggle_theme(&mut window);
        }
    }
    if let Ok(name) = std::env::var("FERRUM_PROBE_PROFILE") {
        assert!(!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')));
        let path = std::path::Path::new("target/probe-profiles").join(name);
        std::fs::create_dir_all(&path).unwrap();
        app.http = ferrum_net::HttpClient::with_persistent_profile(&path);
        app.tabs[0].http = app.http.clone();
    }
    let verbose = std::env::var_os("FERRUM_PROBE_NETWORK").is_some();
    let frames = std::env::var_os("FERRUM_PROBE_FRAMES").is_some();
    let prefix = std::env::var("FERRUM_PROBE_PNG").ok();
    for pass in 1..=runs {
        let start = Instant::now();
        app.tabs[app.active_tab].navigate(url.clone(), true, &mut app.storage);
        let mut first_layout = None;
        let mut first_idle = None;
        let mut last_tick = Duration::ZERO;
        let mut last_paint = Duration::ZERO;
        let mut tick_total = Duration::ZERO;
        let mut paint_total = Duration::ZERO;
        let mut paints = 0;
        let mut ticks = 0;
        let mut changes = 0;
        let mut last_time = None;
        let mut max_gap = Duration::ZERO;
        let mut last_frame = None;
        let mut next_sample = Duration::from_secs(1);
        let mut next_vm_sample = Duration::ZERO;
        let mut logged = 0;
        let mut generation = 0;
        let mut frame_report = FrameReport::new(frames);
        let timer_trace_on = std::env::var_os("FERRUM_TIMER_TRACE").is_some();
        let long_tasks_on = std::env::var_os("FERRUM_PROBE_LONG_TASKS").is_some();
        let fn_profile_on =
            std::env::var_os("FERRUM_PROBE_FUNCTION_PROFILE").is_some();
        let mut last_long_task: Option<Instant> = None;
        let mut next_trace_sample = Duration::ZERO;
        let mut click = std::env::var("FERRUM_PROBE_CLICK").ok().map(|args| {
            let [when, x, y]: [u32; 3] = args.split(',').map(|v| v.parse().expect("seconds,x,y"))
                .collect::<Vec<_>>().try_into().expect("seconds,x,y");
            (Duration::from_secs(when.into()), x as f32, y as f32)
        });
        while start.elapsed() < period {
            if let Some((when, x, y)) = click && start.elapsed() >= when {
                let viewport = app.chrome_layout.webpage_viewport;
                assert!(x < viewport.width && y < viewport.height);
                let (x, y) = (viewport.x + x, viewport.y + y);
                let button = MouseButton::Left;
                let modifiers = Modifiers::default();
                for event in [
                    WindowEvent::MouseDown {button, x, y, modifiers},
                    WindowEvent::MouseUp {button, x, y, modifiers},
                ] {
                    app.handle_event(event, &mut window);
                }
                click = None;
                println!("click wall={:.3}", start.elapsed().as_secs_f64());
            }
            let before = Instant::now();
            app.tick(&mut window);
            let tick = before.elapsed();
            last_tick = last_tick.max(tick);
            tick_total += tick;
            ticks += 1;
            if app.needs_redraw {
                let before = Instant::now();
                app.render_and_present(&mut window);
                let paint = before.elapsed();
                paint_total += paint;
                last_paint = last_paint.max(paint);
                paints += 1;
            }
            let elapsed = start.elapsed();
            if elapsed >= next_trace_sample
                && (timer_trace_on || long_tasks_on || fn_profile_on)
            {
                next_trace_sample = elapsed + Duration::from_millis(200);
                if let Some(js) = app.tabs[app.active_tab].js.as_mut() {
                    if timer_trace_on {
                        let recs = js.take_timer_trace();
                        print_timer_records(recs, elapsed.as_secs_f64());
                    }
                    if long_tasks_on {
                        print_long_tasks(js, &mut last_long_task, elapsed.as_secs_f64());
                    }
                    if fn_profile_on {
                        print_function_profile(js);
                    }
                }
            }
            let t = app.cur_tab();
            if frames {
                frame_report.sample(t, elapsed);
            }
            if media_trace {
                if elapsed >= next_vm_sample {
                    next_vm_sample = elapsed + Duration::from_millis(250);
                    if let Some(js) = t.js.as_ref() {
                        let (live, scopes) = js.gc_live_counts();
                        let errors = js.console.iter().filter(|c| c.level == ferrum_js::LogLevel::Error).count();
                        ferrum_media::trace(format_args!(
                            "event=js_sample wall_us={} js_ms={:.3} objects={live} scopes={scopes} heap_slots={} scope_slots={} dom={} timers={} errors={errors} pending={}",
                            elapsed.as_micros(), js.now_ms(), js.heap.len(), js.envs.len(),
                            js.doc.nodes.len(), js.timers.len(), t.pending_requests
                        ));
                    }
                }
                if tick >= Duration::from_millis(50) {
                    ferrum_media::trace(format_args!(
                        "event=long_tick duration_us={} wall_us={}", tick.as_micros(), elapsed.as_micros()
                    ));
                }
            }
            if verbose || media_trace {
                if generation != t.nav_generation {
                    generation = t.nav_generation;
                    logged = 0;
                }
                for r in t.net_logs.iter().skip(logged) {
                    if media_trace {
                        ferrum_media::trace(format_args!(
                            "event=request_done post={} status={} cached={} duration_ms={} transfer={} bytes={}",
                            r.method == "POST", r.status, r.from_cache, r.duration_ms, r.transfer_size, r.size_bytes
                        ));
                    }
                    if !verbose { continue; }
                    if let Ok(u) = Url::parse(&r.url)
                        && matches!(u.scheme.as_str(), "http" | "https")
                    {
                        let detail = r.content_type.split(['?', ';']).next().unwrap_or_default();
                        println!(
                            "request {:.3} {} {} {} {}ms {}/{} {}{} {:?}",
                            elapsed.as_secs_f64(),
                            r.method,
                            r.status,
                            r.from_cache,
                            r.duration_ms,
                            r.transfer_size,
                            r.size_bytes,
                            u.host,
                            u.path,
                            detail.chars().take(96).collect::<String>()
                        );
                    }
                }
                logged = t.net_logs.len();
                if tick >= Duration::from_millis(50) {
                    println!(
                        "long_tick end={:.3} cost_ms={} pending={}",
                        elapsed.as_secs_f64(),
                        tick.as_millis(),
                        t.pending_requests
                    );
                }
            }
            if t.layout.is_some() && t.doc().is_some() {
                first_layout.get_or_insert(elapsed.as_millis());
                if !t.is_loading() {
                    first_idle.get_or_insert(elapsed.as_millis());
                }
            }
            if let Some(media) = t
                .doc()
                .and_then(|d| d.media_surfaces.values().find(|m| m.width > 0))
            {
                // Track clock updates only inside uninterrupted playback.
                // The initial poster frame can precede play() by minutes.
                if !media.playing {
                    last_frame = None;
                    last_time = None;
                } else if Some(media.time) != last_time {
                    if let Some(prev) = last_frame {
                        max_gap = max_gap.max(elapsed - prev);
                    }
                    changes += 1;
                    last_time = Some(media.time);
                    last_frame = Some(elapsed);
                }
                if elapsed >= next_sample {
                    println!(
                        "media wall={:.3} t={:.3} buffered={:.3} playing={} size={}x{} failed={} clock_updates={} max_clock_gap_ms={}",
                        elapsed.as_secs_f64(),
                        media.time,
                        media.buffered,
                        media.playing,
                        media.width,
                        media.height,
                        media.failed,
                        changes,
                        max_gap.as_millis()
                    );
                    next_sample = elapsed + Duration::from_secs(1);
                }
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        println!(
            "pass={pass} first_layout_ms={first_layout:?} first_idle_ms={first_idle:?} ticks={ticks} paints={paints} tick_ms={} paint_ms={} longest_tick_ms={} longest_paint_ms={}",
            tick_total.as_millis(),
            paint_total.as_millis(),
            last_tick.as_millis(),
            last_paint.as_millis()
        );
        report(&app, args.get(5..).unwrap_or_default());
        if frames {
            println!(
                "same_origin_frames peak={} peak_arena_nodes={} peak_pending={} reported_errors={}",
                frame_report.peak_frames, frame_report.peak_nodes, frame_report.peak_pending,
                frame_report.errors.len()
            );
        }
        app.http.cookies.save();
        if let Some(p) = prefix.as_ref() {
            snapshot(&app, p, pass as usize);
        }
    }
}
