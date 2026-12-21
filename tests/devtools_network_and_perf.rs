//! Integration and UI tests for DevTools live Network (`Сеть`) `Pending` /
//! `Streaming` / `Canceled` lifecycle (main frame, child `<iframe>`, Dedicated
//! Web Worker, provisional navigation, `Preserve log`, 128-row eviction pinning)
//! and Processing / Rendering Load Telemetry (`Нагрузка` tab, 22 px Live
//! Telemetry Strip, 36-locale `i18n`, OS process memory, Long Tasks, and Live
//! Stall Watchdog).

use ferrum_browser::app::BrowserApp;
use ferrum_browser::i18n::{Language, format_stage_us};
use ferrum_browser::storage::BrowserStorage;
use ferrum_browser::tab::{NetInitiatorKind, NetLogEntry, NetReqState, Tab};
use ferrum_browser::ui::{
    DevToolsTab,
    network::NetFilter,
    perf::{PresentMode, stacked_segment_heights},
};
use ferrum_layout::Rect;
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use ferrum_render::{FontSystem, Painter};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Gate {
    entered: Mutex<usize>,
    released: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn arrive_and_wait(&self, timeout: Duration) {
        {
            let mut n = self.entered.lock().unwrap();
            *n += 1;
            self.cv.notify_all();
        }
        let guard = self.released.lock().unwrap();
        let _ = self.cv.wait_timeout_while(guard, timeout, |rel| !*rel);
    }

    fn wait_entered(&self, min_count: usize, timeout: Duration) -> bool {
        let guard = self.entered.lock().unwrap();
        let (guard, _) = self
            .cv
            .wait_timeout_while(guard, timeout, |n| *n < min_count)
            .unwrap();
        *guard >= min_count
    }

    fn release(&self) {
        let mut rel = self.released.lock().unwrap();
        *rel = true;
        self.cv.notify_all();
    }
}

struct FlexServer {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FlexServer {
    fn start(
        handler: impl Fn(&str, &mut std::net::TcpStream) + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
                        let handler = Arc::clone(&handler);
                        workers.push(thread::spawn(move || {
                            let mut reader = BufReader::new(match stream.try_clone() {
                                Ok(s) => s,
                                Err(_) => return,
                            });
                            let mut first_line = String::new();
                            if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
                                return;
                            }
                            let mut content_len = 0usize;
                            loop {
                                let mut line = String::new();
                                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                    break;
                                }
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                                if line == "\r\n" {
                                    break;
                                }
                            }
                            if content_len > 0 {
                                let mut body = vec![0u8; content_len];
                                let _ = reader.read_exact(&mut body);
                            }
                            let path = first_line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .to_owned();
                            handler(&path, &mut stream);
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        Self {
            base,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for FlexServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn write_http(stream: &mut std::net::TcpStream, status: &str, ct: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

#[test]
fn all_36_locales_define_devtools_perf_strings_and_paint_cleanly() {
    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 960,
        height: 560,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(960, 560, Some("about:blank"));
    app.show_devtools = true;

    for &lang in &Language::ALL {
        let s = lang.strings();
        assert!(!s.devtools_perf.trim().is_empty());
        assert!(!s.net_col_kind.trim().is_empty());
        assert!(!s.net_pending_badge.trim().is_empty());
        assert!(!s.net_canceled_badge.trim().is_empty());
        assert!(!s.net_preserve_log.trim().is_empty());

        let act = s.net_active_total_label(3, 19);
        assert!(act.contains('3') && act.contains("19"), "{lang:?}: {act}");
        let nw = s.perf_strip_net_wait_label(4);
        assert!(nw.contains('4'), "{lang:?}: {nw}");
        let dom = s.perf_dom_counts_label(120, 95, 88);
        assert!(
            dom.contains("120") && dom.contains("95") && dom.contains("88"),
            "{lang:?}: {dom}"
        );
        let fw = s.perf_frames_workers_label(2, 5);
        assert!(fw.contains('2') && fw.contains('5'), "{lang:?}: {fw}");
        let sb = s.perf_stalled_banner_label("340 ms");
        assert!(sb.contains("340 ms"), "{lang:?}: {sb}");
        assert!(!format_stage_us(lang, 16_700).is_empty());

        app.set_language(lang, &mut window);
        for dark in [true, false] {
            if app.storage.settings.dark_mode != dark {
                app.toggle_theme(&mut window);
            }
            for dt_tab in [DevToolsTab::Network, DevToolsTab::Performance] {
                app.devtools_tab = dt_tab;
                app.render_and_present(&mut window);
                assert_eq!(app.chrome_layout.devtools_tab_btns.len(), 4);
                assert!(app.chrome_layout.devtools_telemetry_strip.height >= 20.0);
            }
        }
    }
}

#[test]
fn network_lifecycle_pending_streaming_done_abort_and_stop() {
    let hang_gate = Arc::new(Gate::default());
    let stream_gate = Arc::new(Gate::default());
    let stop_gate = Arc::new(Gate::default());

    let hg = Arc::clone(&hang_gate);
    let sg = Arc::clone(&stream_gate);
    let stg = Arc::clone(&stop_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/" => {
            let html = br#"<!doctype html><html><body><div id="out">ok</div></body></html>"#;
            write_http(stream, "200 OK", "text/html; charset=utf-8", html);
        }
        "/hang-abort" => {
            hg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        "/stream" => {
            let total = 4096usize;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&vec![b'A'; 1536]);
            let _ = stream.flush();
            sg.arrive_and_wait(Duration::from_secs(15));
            let _ = stream.write_all(&vec![b'B'; total - 1536]);
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        "/hang-stop.js" => {
            stg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "application/javascript", b"window.__s = 1;");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"not found"),
    });

    let mut storage = BrowserStorage::in_memory();
    let mut tab = Tab::new(
        1,
        Url::parse(&format!("{}/", srv.base)).unwrap(),
        HttpClient::new(),
        &mut storage,
        900.0,
        640.0,
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while tab.is_loading() && Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        thread::sleep(Duration::from_millis(5));
    }

    // 1. Start an abortable hanging fetch AND a streaming fetch simultaneously.
    tab.eval_console_repl(
        r#"
        window.__ac = new AbortController();
        fetch('/hang-abort', { signal: window.__ac.signal }).catch(() => { window.__aborted = true; });
        fetch('/stream').then(r => r.text()).then(t => { window.__streamLen = t.length; });
        "#,
    );

    assert!(
        hang_gate.wait_entered(1, Duration::from_secs(12)),
        "server should receive /hang-abort"
    );
    assert!(
        stream_gate.wait_entered(1, Duration::from_secs(12)),
        "server should receive /stream and flush first chunk"
    );

    // Pump JS download progress until `/stream` reports `Streaming` with >= 1536 bytes.
    let mut saw_pending_abort = false;
    let mut saw_streaming = false;
    let wait_stream = Instant::now() + Duration::from_secs(10);
    while Instant::now() < wait_stream {
        let _ = tab.tick(&mut storage);
        let net = tab.inspector(DevToolsTab::Network).network.clone();
        if net
            .iter()
            .any(|e| e.url.ends_with("/hang-abort") && e.state == NetReqState::Pending)
        {
            saw_pending_abort = true;
        }
        if net.iter().any(|e| {
            e.url.ends_with("/stream")
                && e.state == NetReqState::Streaming
                && e.status == 200
                && e.encoded_body_size >= 1536
        }) {
            saw_streaming = true;
        }
        if saw_pending_abort && saw_streaming {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_pending_abort, "in-flight fetch must appear as Pending");
    assert!(
        saw_streaming,
        "chunked/partial HTTP body must appear as Streaming with live byte count"
    );
    assert!(tab.pending_total_net() >= 2);

    // Abort `/hang-abort` via AbortController and verify it transitions to `Canceled`.
    tab.eval_console_repl("window.__ac.abort();");
    let _ = tab.tick(&mut storage);
    hang_gate.release();

    let net_after_abort = tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        net_after_abort
            .iter()
            .any(|e| e.url.ends_with("/hang-abort") && e.state == NetReqState::Canceled),
        "AbortController.abort() must record NetReqState::Canceled: {net_after_abort:?}"
    );

    // Release `/stream` and verify it transitions to `Done` with full 4096 bytes.
    stream_gate.release();
    let wait_done = Instant::now() + Duration::from_secs(10);
    let mut stream_done = false;
    while Instant::now() < wait_done {
        let _ = tab.tick(&mut storage);
        let net = tab.inspector(DevToolsTab::Network).network.clone();
        if net.iter().any(|e| {
            e.url.ends_with("/stream")
                && e.state == NetReqState::Done
                && e.status == 200
                && e.size_bytes == 4096
        }) {
            stream_done = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(stream_done, "/stream must transition from Streaming to Done (4096 B)");

    // 2. Inject a hanging dynamic `<script src="/hang-stop.js">` and verify `stop_loading()` marks it `Canceled`.
    tab.eval_console_repl(
        r#"
        const s = document.createElement('script');
        s.src = '/hang-stop.js';
        document.body.appendChild(s);
        "#,
    );
    let wait_script_pending = Instant::now() + Duration::from_secs(10);
    let mut saw_script_active = false;
    while Instant::now() < wait_script_pending {
        let _ = tab.tick(&mut storage);
        if tab
            .inspector(DevToolsTab::Network)
            .network
            .iter()
            .any(|e| {
                e.url.ends_with("/hang-stop.js")
                    && e.state.is_active()
                    && e.kind == NetInitiatorKind::Script
            })
        {
            saw_script_active = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_script_active, "dynamic <script> must appear as active Script");

    tab.stop_loading();
    stop_gate.release();
    let net_after_stop = tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        net_after_stop
            .iter()
            .any(|e| e.url.ends_with("/hang-stop.js") && e.state == NetReqState::Canceled),
        "Tab::stop_loading must mark active subresources Canceled: {net_after_stop:?}"
    );
}

#[test]
fn network_merges_child_iframe_and_web_worker_and_never_evicts_pending_at_128_cap() {
    let worker_hang = Arc::new(Gate::default());
    let wh = Arc::clone(&worker_hang);

    let srv = FlexServer::start(move |path, stream| match path {
        "/" => {
            let html = br#"<!doctype html><html><body>
                <iframe src="/child.html"></iframe>
                <script>
                    window.__w = new Worker('/worker.js');
                </script>
            </body></html>"#;
            write_http(stream, "200 OK", "text/html; charset=utf-8", html);
        }
        "/child.html" => {
            let html = br#"<!doctype html><html><body>
                <script>fetch('/child-ping');</script>
            </body></html>"#;
            write_http(stream, "200 OK", "text/html; charset=utf-8", html);
        }
        "/child-ping" => {
            write_http(stream, "200 OK", "text/plain", b"pong");
        }
        "/worker.js" => {
            let js = br#"
                importScripts('/worker-helper.js');
                fetch('/worker-fast');
                fetch('/worker-hang');
            "#;
            write_http(stream, "200 OK", "application/javascript", js);
        }
        "/worker-helper.js" => {
            write_http(stream, "200 OK", "application/javascript", b"self.__helper = 1;");
        }
        "/worker-fast" => {
            write_http(stream, "200 OK", "text/plain", b"fast-ok");
        }
        "/worker-hang" => {
            wh.arrive_and_wait(Duration::from_secs(20));
            write_http(stream, "200 OK", "text/plain", b"unhung");
        }
        p if p.starts_with("/bulk-") => {
            write_http(stream, "200 OK", "text/plain", b"ok");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"missing"),
    });

    let mut storage = BrowserStorage::in_memory();
    let mut tab = Tab::new(
        1,
        Url::parse(&format!("{}/", srv.base)).unwrap(),
        HttpClient::new(),
        &mut storage,
        900.0,
        640.0,
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut all_seen = false;
    while Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        let net = tab.inspector(DevToolsTab::Network).network.clone();
        let has_iframe_doc = net
            .iter()
            .any(|e| e.url.ends_with("/child.html") && e.is_subframe);
        let has_iframe_fetch = net.iter().any(|e| {
            e.url.ends_with("/child-ping")
                && e.is_subframe
                && e.kind == NetInitiatorKind::Fetch
                && e.state == NetReqState::Done
        });
        let has_worker_script = net.iter().any(|e| {
            e.url.ends_with("/worker.js")
                && e.kind == NetInitiatorKind::Worker
                && e.state == NetReqState::Done
        });
        let has_import_scripts = net.iter().any(|e| {
            e.url.ends_with("/worker-helper.js")
                && matches!(e.kind, NetInitiatorKind::Script | NetInitiatorKind::Worker)
                && e.state == NetReqState::Done
        });
        let has_worker_fast = net
            .iter()
            .any(|e| e.url.ends_with("/worker-fast") && e.state == NetReqState::Done);
        let has_worker_hang = net
            .iter()
            .any(|e| e.url.ends_with("/worker-hang") && e.state.is_active());

        if has_iframe_doc
            && has_iframe_fetch
            && has_worker_script
            && has_import_scripts
            && has_worker_fast
            && has_worker_hang
        {
            all_seen = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let snapshot_before_flood = tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        all_seen,
        "expected child iframe + Web Worker script/importScripts/fetch/pending in Inspector: {snapshot_before_flood:?}"
    );

    // Flood > 140 completed requests to exceed MAX_INSPECTOR_NET_ROWS (128) and verify
    // the active `/worker-hang` Pending entry is NEVER evicted!
    for i in 0..140u64 {
        tab.net_logs.push(NetLogEntry {
            id: 500_000 + i,
            state: NetReqState::Done,
            kind: NetInitiatorKind::Fetch,
            method: String::from("GET"),
            url: format!("{}/bulk-{i}", srv.base),
            status: 200,
            from_cache: false,
            content_type: String::from("text/plain"),
            size_bytes: 2,
            encoded_body_size: 2,
            transfer_size: 64,
            started_ms: 900_000_000 + i,
            duration_ms: 1,
            is_subframe: false,
        });
    }

    let flooded = tab.inspector(DevToolsTab::Network).network.clone();
    assert_eq!(flooded.len(), 128);
    assert!(
        flooded
            .iter()
            .any(|e| e.url.ends_with("/worker-hang") && e.state.is_active()),
        "active Pending entry must never be evicted by 128-row Inspector cap!"
    );

    worker_hang.release();
}

#[test]
fn desktop_provisional_pending_navigation_preserve_log_and_live_stall_watchdog() {
    let nav_gate = Arc::new(Gate::default());
    let ng = Arc::clone(&nav_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/first" => {
            write_http(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                br#"<!doctype html><html><body><h1>First</h1></body></html>"#,
            );
        }
        "/slow-second" => {
            ng.arrive_and_wait(Duration::from_secs(15));
            write_http(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                br#"<!doctype html><html><body><h1>Second</h1></body></html>"#,
            );
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 800,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(
        1280,
        800,
        Some(&format!("{}/first", srv.base)),
    );
    app.show_devtools = true;
    app.devtools_tab = DevToolsTab::Network;

    let wait_first = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_first {
        app.tick(&mut window);
        if !app.cur_tab().is_loading()
            && app
                .cur_tab()
                .inspector(DevToolsTab::Network)
                .network
                .iter()
                .any(|e| e.url.ends_with("/first") && e.state == NetReqState::Done)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // 1. Default (`preserve_net_log == false`): navigating to `/slow-second` immediately
    // replaces old entries with a provisional `Pending` `Document` row before headers arrive!
    let slow_url = Url::parse(&format!("{}/slow-second", srv.base)).unwrap();
    let mut nav_storage = BrowserStorage::in_memory();
    app.cur_tab_mut().navigate(slow_url, true, &mut nav_storage);

    let immediate_net = app
        .cur_tab()
        .inspector(DevToolsTab::Network)
        .network
        .clone();
    assert!(
        immediate_net.iter().any(|e| {
            e.url.ends_with("/slow-second")
                && e.state == NetReqState::Pending
                && e.kind == NetInitiatorKind::Document
        }),
        "Client::navigate must immediately seed provisional Pending Document row: {immediate_net:?}"
    );
    assert!(
        !immediate_net.iter().any(|e| e.url.ends_with("/first")),
        "without preserve_net_log, prior page entries must be cleared on new navigation"
    );

    nav_gate.release();
    let wait_second = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_second {
        app.tick(&mut window);
        if !app.cur_tab().is_loading()
            && app
                .cur_tab()
                .inspector(DevToolsTab::Network)
                .network
                .iter()
                .any(|e| e.url.ends_with("/slow-second") && e.state == NetReqState::Done)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // 2. Enable `preserve_net_log`, navigate back to `/first`, and verify `/slow-second` is preserved!
    app.cur_tab_mut().set_preserve_net_log(true);
    assert!(app.cur_tab().preserve_net_log());
    app.cur_tab_mut().navigate(
        Url::parse(&format!("{}/first", srv.base)).unwrap(),
        true,
        &mut nav_storage,
    );
    let wait_preserved = Instant::now() + Duration::from_secs(12);
    let mut both_present = false;
    while Instant::now() < wait_preserved {
        app.tick(&mut window);
        let net = app
            .cur_tab()
            .inspector(DevToolsTab::Network)
            .network
            .clone();
        if net
            .iter()
            .any(|e| e.url.ends_with("/slow-second") && e.state == NetReqState::Done)
            && net
                .iter()
                .any(|e| e.url.ends_with("/first") && e.state == NetReqState::Done)
        {
            both_present = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        both_present,
        "preserve_net_log must retain prior completed requests across navigation"
    );

    // 3. Trigger a ~280 ms synchronous JS busy loop on the worker thread and verify
    // `tab.live_stall_ms` reports >= 120 ms WHILE the worker thread is blocked, then returns to 0!
    app.devtools_tab = DevToolsTab::Performance;
    app.tick(&mut window);
    app.cur_tab_mut().eval_console_repl(
        "const __t0 = performance.now(); while (performance.now() - __t0 < 360) {}",
    );
    let mut peak_stall_ms = 0u32;
    let watch_deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < watch_deadline {
        app.tick(&mut window);
        let s = app.cur_tab().live_stall_ms(Instant::now());
        peak_stall_ms = peak_stall_ms.max(s);
        if peak_stall_ms >= 120 && s == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        peak_stall_ms >= 120,
        "Live Stall Watchdog must report >= 120 ms during hung JS turn (got peak {peak_stall_ms} ms)"
    );

    let settle = Instant::now() + Duration::from_secs(2);
    while app.cur_tab().live_stall_ms(Instant::now()) != 0 && Instant::now() < settle {
        app.tick(&mut window);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        app.cur_tab().live_stall_ms(Instant::now()),
        0,
        "live_stall_ms must reset to 0 once the renderer turn completes"
    );

    app.shutdown();
}

#[test]
fn perf_telemetry_long_tasks_os_memory_and_devtools_ui_interactions() {
    // 1. OS memory FFI returns real non-zero process working set & private bytes.
    let (ws, priv_bytes) =
        ferrum_platform::current_process_memory_bytes().expect("OS process memory");
    assert!(
        ws > 1_024 * 1_024 && priv_bytes > 512 * 1_024,
        "unexpected OS process memory: ws={ws}, priv={priv_bytes}"
    );

    // 2. Stage timings, LongTaskRecord (>= 50 ms) + SlowFrame (>= 16.7 ms), and Complexity snapshot.
    let srv = FlexServer::start(|path, stream| match path {
        "/perf" => {
            let html = br#"<!doctype html><html><body>
                <div id="box" style="width:200px;height:120px;background:#de103e">Perf</div>
                <script>
                    const t0 = performance.now();
                    while (performance.now() - t0 < 56) {}
                    setTimeout(() => {
                        const t1 = performance.now();
                        while (performance.now() - t1 < 22) {}
                        document.title = 'timer-done';
                    }, 0);
                </script>
            </body></html>"#;
            write_http(stream, "200 OK", "text/html; charset=utf-8", html);
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 800,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(1280, 800, Some(&format!("{}/perf", srv.base)));
    let wait_perf = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_perf {
        app.tick(&mut window);
        if !app.tabs[0].is_loading() && app.tabs[0].title == "timer-done" {
            break;
        }
        thread::sleep(Duration::from_millis(8));
    }

    // Open `Нагрузка` (`DevToolsTab::Performance`) via `Ctrl+Shift+M` shortcut and render!
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Char('m'),
            code: String::from("KeyM"),
            key_code: 77,
            modifiers: Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            },
            repeat: false,
        },
        &mut window,
    );
    assert!(app.show_devtools);
    assert_eq!(app.devtools_tab, DevToolsTab::Performance);
    app.render_and_present(&mut window);

    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(900, 640);
    app.tabs[0].paint(
        &mut painter,
        &mut fonts,
        Rect {
            x: 0.0,
            y: 0.0,
            width: 900.0,
            height: 640.0,
        },
        false,
    );
    let (tab_ws, _) = app.tabs[0].process_memory_bytes();
    assert!(tab_ws > 1_024 * 1_024);

    let snap = app.tabs[0]
        .inspector(DevToolsTab::Performance)
        .perf
        .clone()
        .expect("PerfSnapshot");
    assert!(snap.js_eval_us >= 50_000 || snap.js_timers_us >= 16_000);
    assert!(snap.style_us > 0);
    assert!(snap.layout_us > 0);
    assert!(snap.paint_us > 0);
    assert!(snap.dom_nodes >= 4);
    assert!(snap.styled_nodes >= 3);
    assert!(snap.layout_boxes >= 2);
    assert!(snap.js_live_objects > 0 && snap.js_heap_bytes > 0);
    assert!(
        snap.long_tasks
            .iter()
            .any(|t| t.is_long_task && t.duration_us >= 50_000),
        "expected >= 50 ms LongTask in ring: {:?}",
        snap.long_tasks
    );
    assert!(
        snap.long_tasks
            .iter()
            .any(|t| !t.is_long_task && t.duration_us >= 16_667),
        "expected >= 16.7 ms SlowFrame in ring: {:?}",
        snap.long_tasks
    );
    assert!(!app.perf_state.history.is_empty());

    // 3. Click `Clear` button on the Performance panel and verify Long Tasks & frame history clear!
    let clear_perf_btn = app.chrome_layout.devtools_perf_hits.clear_btn;
    assert!(clear_perf_btn.width > 0.0);
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: clear_perf_btn.x + 4.0,
            y: clear_perf_btn.y + 4.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    let cleared = app.tabs[0]
        .inspector(DevToolsTab::Performance)
        .perf
        .clone()
        .unwrap();
    assert!(cleared.long_tasks.is_empty());
    assert!(app.perf_state.history.is_empty());

    // 4. Verify UI interactions on Network & Performance panels via ChromeLayout + paint_browser_chrome.
    for i in 0..30u64 {
        app.tabs[0].net_logs.push(NetLogEntry {
            id: 100 + i,
            state: if i == 29 {
                NetReqState::Pending
            } else {
                NetReqState::Done
            },
            kind: if i % 2 == 0 {
                NetInitiatorKind::Xhr
            } else {
                NetInitiatorKind::Script
            },
            method: String::from("GET"),
            url: format!("https://perf.example.test/item-{i}.js"),
            status: if i == 29 { 0 } else { 200 },
            from_cache: false,
            content_type: String::from("application/javascript"),
            size_bytes: 512,
            encoded_body_size: 512,
            transfer_size: 600,
            started_ms: 1_000 + i,
            duration_ms: 5,
            is_subframe: false,
        });
    }

    let net_tab_btn = app.chrome_layout.devtools_tab_btns[2];
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: net_tab_btn.x + 6.0,
            y: net_tab_btn.y + 6.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    assert_eq!(app.devtools_tab, DevToolsTab::Network);
    app.render_and_present(&mut window);

    assert!(app.chrome_layout.devtools_network_hits.max_scroll > 0);
    assert!(!app.chrome_layout.devtools_network_hits.row_hits.is_empty());
    let xhr_btn = app.chrome_layout.devtools_network_hits.filter_btns[2];
    assert_eq!(xhr_btn.1, NetFilter::FetchXhr);

    // Exercise mouse-wheel scrolling, row pinning, & preserve-log toggle via WindowEvent!
    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -1.0,
            x: app.chrome_layout.devtools_rect.x + 40.0,
            y: app.chrome_layout.devtools_rect.y + 200.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    let tab_id = app.tabs[0].id;
    assert_eq!(app.devtools_network.get(tab_id).unwrap().scroll, 3);

    let (first_row_rect, first_row_id) = app.chrome_layout.devtools_network_hits.row_hits[0];
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: first_row_rect.x + 12.0,
            y: first_row_rect.y + 6.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    assert_eq!(
        app.devtools_network.get(tab_id).unwrap().pinned_id,
        Some(first_row_id)
    );

    let preserve_btn = app.chrome_layout.devtools_network_hits.preserve_btn;
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: preserve_btn.x + 4.0,
            y: preserve_btn.y + 4.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    assert!(app.tabs[0].preserve_net_log());
}

#[test]
fn sparkline_stacked_segments_never_panic_under_dominant_or_extreme_headroom() {
    // P0-1 regression: dominant first segment (`33_000 / 33_334` of `38.0 px` = `37.62 px`)
    // leaves `< 0.4 px` headroom (`< 1.0 px`) for secondary non-zero segments.
    for &(segs, max_us, inner_h) in &[
        ([33_000u32, 0, 0, 300], 33_334u32, 38.0f32),
        ([33_000, 120, 95, 180], 33_395, 38.0),
        ([1, 1, 1, 1], 33_334, 2.0),
        ([1, 1, 1, 1], 33_334, 0.5),
        ([u32::MAX, u32::MAX, u32::MAX, u32::MAX], 1, 38.0),
        ([500, 500, 500, 500], 0, 0.0),
    ] {
        let hs = stacked_segment_heights(segs, max_us, inner_h);
        let sum: f32 = hs.iter().sum();
        assert!(
            sum <= inner_h.max(0.0) + 1e-4,
            "stacked sum {sum} exceeded inner_h {inner_h}: {hs:?}"
        );
        for h in hs {
            assert!(h.is_finite() && h >= 0.0);
        }
    }

    // End-to-end paint of `DevToolsTab::Performance` with 60 pathological stacked samples.
    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 760,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(1280, 760, Some("about:blank"));
    app.show_devtools = true;
    app.devtools_tab = DevToolsTab::Performance;
    let now = Instant::now();
    for i in 0..60u32 {
        let step = u64::from(i + 1);
        app.perf_state.record_frame(
            now,
            1,
            (step * 33_000, step * 80, step * 90, step * 70, i % 2 == 0, 15, i + 1, 0),
            110,
            95,
            PresentMode::Full,
        );
    }
    app.render_and_present(&mut window);
}

#[test]
fn cross_process_namespace_seeding_prevents_id_collisions_and_skewed_durations() {
    // P1-2 regression: seeding distinct child process epochs yields disjoint 64-bit IDs
    // without touching bit 63 (reserved for broker provisional navigation entries).
    const BROKER_BIT: u64 = 1u64 << 63;
    ferrum_js::seed_net_request_namespace(0x1000_0001);
    let p1_a = ferrum_js::next_net_request_id();
    let p1_b = ferrum_js::next_net_request_id();
    ferrum_js::seed_net_request_namespace(0x1000_0002);
    let p2_a = ferrum_js::next_net_request_id();
    let p2_b = ferrum_js::next_net_request_id();
    // Restore distinct namespace for subsequent tests in this binary.
    ferrum_js::seed_net_request_namespace(0x1000_0003);

    assert_ne!(p1_a >> 32, p2_a >> 32);
    assert_ne!(p1_a, p2_a);
    assert_ne!(p1_b, p2_b);
    assert_eq!(p1_a & BROKER_BIT, 0);
    assert_eq!(p2_a & BROKER_BIT, 0);
    assert!(p2_a > p1_b, "epoch 2 IDs must sort after epoch 1 IDs");
}

#[test]
fn closed_devtools_no_zombie_pending_panel_switch_preserves_network_and_stop_before_pop() {
    // P1-3(a)(b)(c)(d) regression suite.
    let slow_gate = Arc::new(Gate::default());
    let sg = Arc::clone(&slow_gate);

    let srv_b = FlexServer::start(|path, stream| match path {
        "/b-page" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body><h1>Origin B</h1></body></html>"#,
        ),
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });
    let origin_b_url = format!("{}/b-page", srv_b.base);
    let origin_b_for_a = origin_b_url.clone();

    let srv_a = FlexServer::start(move |path, stream| match path {
        "/a1" => {
            let body = format!(
                "<!doctype html><html><body><a id=\"go\" href=\"{origin_b_for_a}\">Go B</a></body></html>"
            );
            write_http(stream, "200 OK", "text/html; charset=utf-8", body.as_bytes());
        }
        "/a2" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body><h1>A2</h1></body></html>"#,
        ),
        "/slow-hang" => {
            sg.arrive_and_wait(Duration::from_secs(15));
            write_http(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                br#"<!doctype html><html><body>Slow</body></html>"#,
            );
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 800,
        ..Default::default()
    });
    // Start with DevTools CLOSED (`show_devtools == false`, `view.panel == None`)!
    let mut app = BrowserApp::new_isolated_desktop(
        1280,
        800,
        Some(&format!("{}/a1", srv_a.base)),
    );
    assert!(!app.show_devtools);

    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        app.tick(&mut window);
        if !app.cur_tab().is_loading() && app.cur_tab().url.to_string().ends_with("/a1") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // (a) With DevTools closed during the entire load, `provisional_nav_entry` MUST have been
    // purged on `!status.loading` — zero zombie `Pending` rows!
    assert!(
        !app.cur_tab()
            .inspector(DevToolsTab::Network)
            .network
            .iter()
            .any(|e| e.state.is_active()),
        "closed DevTools must never retain a zombie Pending provisional row: {:?}",
        app.cur_tab().inspector(DevToolsTab::Network).network
    );

    // (b) Open DevTools on `Сеть`, enable `preserve_net_log`, switch to `Консоль`, and navigate to `/a2`:
    // `/a1` MUST NOT be wiped by `Console` inspector collection!
    app.show_devtools = true;
    app.devtools_tab = DevToolsTab::Network;
    let wait_net = Instant::now() + Duration::from_secs(10);
    while Instant::now() < wait_net {
        app.tick(&mut window);
        if app
            .cur_tab()
            .inspector(DevToolsTab::Network)
            .network
            .iter()
            .any(|e| e.url.ends_with("/a1") && e.state == NetReqState::Done)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    app.cur_tab_mut().set_preserve_net_log(true);
    app.devtools_tab = DevToolsTab::Console;
    app.tick(&mut window);
    thread::sleep(Duration::from_millis(25));
    app.tick(&mut window);
    assert!(
        app.cur_tab()
            .inspector(DevToolsTab::Network)
            .network
            .iter()
            .any(|e| e.url.ends_with("/a1")),
        "switching DevTools to Console must not wipe cached Network entries"
    );

    let mut nav_store = BrowserStorage::in_memory();
    app.cur_tab_mut().navigate(
        Url::parse(&format!("{}/a2", srv_a.base)).unwrap(),
        true,
        &mut nav_store,
    );
    let wait_a2 = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_a2 {
        app.tick(&mut window);
        let net = app.cur_tab().inspector(DevToolsTab::Network).network.clone();
        if !app.cur_tab().is_loading()
            && net.iter().any(|e| e.url.ends_with("/a1"))
            && net
                .iter()
                .any(|e| e.url.ends_with("/a2") && e.state == NetReqState::Done)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let net_after_a2 = app.cur_tab().inspector(DevToolsTab::Network).network.clone();
    assert!(
        net_after_a2.iter().any(|e| e.url.ends_with("/a1"))
            && net_after_a2.iter().any(|e| e.url.ends_with("/a2")),
        "navigating while on Console tab with preserve_net_log must retain /a1: {net_after_a2:?}"
    );

    // (c) Page-initiated cross-origin navigation (`location.href = origin_b_url`) with `preserve_net_log`:
    app.devtools_tab = DevToolsTab::Network;
    app.cur_tab_mut()
        .eval_console_repl(&format!("location.href = '{origin_b_url}';"));
    let wait_b = Instant::now() + Duration::from_secs(12);
    let mut preserved_across_page_nav = false;
    while Instant::now() < wait_b {
        app.tick(&mut window);
        let net = app.cur_tab().inspector(DevToolsTab::Network).network.clone();
        if net.iter().any(|e| e.url.ends_with("/a2"))
            && net
                .iter()
                .any(|e| e.url.ends_with("/b-page") && e.state == NetReqState::Done)
        {
            preserved_across_page_nav = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        preserved_across_page_nav,
        "page-initiated cross-origin navigation must preserve prior entries"
    );

    // (d) Disable `preserve_net_log`, call `navigate(/slow-hang)` and IMMEDIATELY call `stop_loading()`
    // before the worker finishes: old `/b-page` entries must NOT resurrect over canceled `/slow-hang`!
    app.cur_tab_mut().set_preserve_net_log(false);
    app.tick(&mut window);
    app.cur_tab_mut().navigate(
        Url::parse(&format!("{}/slow-hang", srv_a.base)).unwrap(),
        true,
        &mut nav_store,
    );
    app.cur_tab_mut().stop_loading();
    slow_gate.release();
    for _ in 0..8 {
        app.tick(&mut window);
        thread::sleep(Duration::from_millis(15));
    }
    let net_stopped = app.cur_tab().inspector(DevToolsTab::Network).network.clone();
    assert!(
        !net_stopped.iter().any(|e| e.url.ends_with("/b-page")),
        "stop_loading right after navigate must not resurrect previous page's network log: {net_stopped:?}"
    );

    app.shutdown();
}

fn address_pixels(app: &BrowserApp) -> Vec<u32> {
    let rect = app.chrome_layout.omnibox_rect;
    let x = rect.x as usize;
    let right = (rect.x + rect.width) as usize;
    app.painter.pixels.chunks_exact(app.painter.width as usize)
        .skip(rect.y as usize)
        .take(rect.height as usize)
        .flat_map(|row| row[x..right].iter().copied())
        .collect()
}

#[test]
fn live_stall_watchdog_detects_hung_settimeout_after_completed_idle_ticks() {
    // P1-4 regression: after an idle tick completes (`state.output.ack == state.serial`),
    // a later scheduled tick firing a hung `setTimeout` MUST still advance `state.serial`
    // and trigger `live_stall_ms >= 120`.
    let srv = FlexServer::start(|path, stream| match path {
        "/idle-then-hang" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>Idle</body></html>"#,
        ),
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 800,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(
        1280,
        800,
        Some(&format!("{}/idle-then-hang", srv.base)),
    );
    let wait_load = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_load {
        app.tick(&mut window);
        if !app.cur_tab().is_loading() && app.cur_tab().url.to_string().ends_with("/idle-then-hang") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    app.render_and_present(&mut window);
    let idle_address = address_pixels(&app);
    // Schedule a timer 140 ms in the future that blocks for 360 ms, allowing an idle tick
    // to complete quietly in between before the timer fires on a subsequent scheduled tick.
    app.cur_tab_mut().eval_console_repl(
        "setTimeout(() => { const t = performance.now(); while (performance.now() - t < 360) {} }, 140);",
    );
    let mut peak_stall = 0u32;
    let watch = Instant::now() + Duration::from_secs(4);
    while Instant::now() < watch {
        app.tick(&mut window);
        let s = app.cur_tab().live_stall_ms(Instant::now());
        if s >= 120 && peak_stall < 120 {
            // Force a full toolbar repaint, even when there is no other damage.
            app.show_devtools = true;
            app.render_and_present(&mut window);
            assert!(idle_address == address_pixels(&app), "stall changed the address bar");
            app.show_devtools = false;
        }
        peak_stall = peak_stall.max(s);
        if peak_stall >= 120 && s == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        peak_stall >= 120,
        "Watchdog must detect >= 120 ms hung setTimeout after idle ticks (got peak {peak_stall} ms)"
    );

    app.shutdown();
}

#[test]
fn can_reuse_chrome_preserves_dirty_rows_scroll_with_active_background_fetch() {
    // Background transfers must not change the address or invalidate the toolbar.
    let bg_gate = Arc::new(Gate::default());
    let bg = Arc::clone(&bg_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/tall" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body style="margin:0">
                <div id="box" style="height:3000px;background:linear-gradient(#111,#911)">Tall</div>
            </body></html>"#,
        ),
        "/bg-hold" => {
            bg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"done");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 800,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(
        1280,
        800,
        Some(&format!("{}/tall", srv.base)),
    );
    let wait_load = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_load {
        app.tick(&mut window);
        if !app.cur_tab().is_loading() && app.cur_tab().url.to_string().ends_with("/tall") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    app.render_and_present(&mut window);

    let idle_address = address_pixels(&app);
    // Start a background fetch after initial load.
    app.cur_tab_mut().eval_console_repl("fetch('/bg-hold');");
    assert!(bg_gate.wait_entered(1, Duration::from_secs(10)));
    let wait_bg_status = Instant::now() + Duration::from_secs(8);
    while Instant::now() < wait_bg_status {
        app.tick(&mut window);
        if app.cur_tab().active_network_counts().1 > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!app.show_devtools);
    assert!(!app.cur_tab().is_loading());
    assert!(app.cur_tab().active_network_counts().1 >= 1);

    app.render_and_present(&mut window);
    assert!(idle_address == address_pixels(&app), "background fetch changed the address bar");

    // Now mutate an element inside the viewport while `bg_net == 1` stays unchanged:
    // the next present MUST reuse top chrome (`DirtyRows`), NOT fall back to `Full`!
    app.cur_tab_mut().eval_console_repl(
        "document.getElementById('box').style.color = 'rgb(250, 240, 230)';",
    );
    let mut saw_dirty_rows = false;
    let wait_dirty = Instant::now() + Duration::from_secs(8);
    while Instant::now() < wait_dirty {
        app.tick(&mut window);
        if app.needs_redraw {
            app.render_and_present(&mut window);
            if app.perf_state.present_mode == PresentMode::DirtyRows {
                saw_dirty_rows = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    bg_gate.release();
    assert!(
        saw_dirty_rows,
        "can_reuse_chrome must stay enabled (DirtyRows) during a background fetch"
    );

    app.shutdown();
}

#[test]
fn worker_terminate_dedups_ids_and_view_source_about_logs_internal_row() {
    // P2-6 & P2-7 regression:
    // 1. `view-source:about:blank` emits an `INTERNAL` `200` `Done` `Document` entry.
    let mut storage = BrowserStorage::in_memory();
    let mut vs_tab = Tab::new(
        1,
        Url::parse("view-source:about:blank").unwrap(),
        HttpClient::new(),
        &mut storage,
        900.0,
        640.0,
    );
    let vs_net = vs_tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        vs_net.iter().any(|e| {
            e.method == "INTERNAL"
                && e.status == 200
                && e.state == NetReqState::Done
                && e.kind == NetInitiatorKind::Document
        }),
        "view-source:about:blank must log INTERNAL 200 Done entry: {vs_net:?}"
    );

    // 2. Duplicate IDs in `tab.net_logs` resolve strictly to the latest entry in `Inspector`.
    vs_tab.net_logs.push(NetLogEntry {
        id: 777_777,
        state: NetReqState::Pending,
        kind: NetInitiatorKind::Fetch,
        method: String::from("GET"),
        url: String::from("https://dup.example.test/api"),
        status: 0,
        from_cache: false,
        content_type: String::new(),
        size_bytes: 0,
        encoded_body_size: 0,
        transfer_size: 0,
        started_ms: 100,
        duration_ms: 5,
        is_subframe: false,
    });
    vs_tab.net_logs.push(NetLogEntry {
        id: 777_777,
        state: NetReqState::Done,
        kind: NetInitiatorKind::Fetch,
        method: String::from("GET"),
        url: String::from("https://dup.example.test/api"),
        status: 200,
        from_cache: false,
        content_type: String::from("application/json"),
        size_bytes: 42,
        encoded_body_size: 42,
        transfer_size: 120,
        started_ms: 100,
        duration_ms: 18,
        is_subframe: false,
    });
    let deduped: Vec<_> = vs_tab
        .inspector(DevToolsTab::Network)
        .network
        .iter()
        .filter(|e| e.id == 777_777)
        .cloned()
        .collect();
    assert_eq!(deduped.len(), 1);
    assert_eq!(deduped[0].state, NetReqState::Done);
    assert_eq!(deduped[0].status, 200);

    // 3. `Worker.prototype.terminate()` during active + completed fetches emits unique IDs (no duplicate Done+Canceled).
    let whang = Arc::new(Gate::default());
    let wh = Arc::clone(&whang);
    let srv = FlexServer::start(move |path, stream| match path {
        "/" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body><script>window.__tw = new Worker('/tw.js');</script></body></html>"#,
        ),
        "/tw.js" => write_http(
            stream,
            "200 OK",
            "application/javascript",
            br#"fetch('/tw-done').then(() => { fetch('/tw-hang'); });"#,
        ),
        "/tw-done" => write_http(stream, "200 OK", "text/plain", b"ok"),
        "/tw-hang" => {
            wh.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });
    let mut wtab = Tab::new(
        2,
        Url::parse(&format!("{}/", srv.base)).unwrap(),
        HttpClient::new(),
        &mut storage,
        900.0,
        640.0,
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        let _ = wtab.tick(&mut storage);
        if whang.wait_entered(1, Duration::from_millis(10)) {
            break;
        }
    }
    wtab.eval_console_repl("window.__tw.terminate();");
    let _ = wtab.tick(&mut storage);
    whang.release();

    let wnet = wtab.inspector(DevToolsTab::Network).network.clone();
    let mut seen = std::collections::HashSet::new();
    for entry in &wnet {
        if entry.id != 0 {
            assert!(
                seen.insert(entry.id),
                "duplicate NetLogEntry.id {} after Worker.terminate(): {wnet:?}",
                entry.id
            );
        }
    }
}

#[test]
fn stop_loading_settles_pending_fetch_streaming_body_and_xhr_with_abort() {
    let fetch_gate = Arc::new(Gate::default());
    let stream_gate = Arc::new(Gate::default());
    let xhr_gate = Arc::new(Gate::default());
    let fg = Arc::clone(&fetch_gate);
    let sg = Arc::clone(&stream_gate);
    let xg = Arc::clone(&xhr_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>Stop settle</body></html>"#,
        ),
        "/stop-fetch" => {
            fg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        "/stop-stream" => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2048\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&vec![b'x'; 512]);
            let _ = stream.flush();
            sg.arrive_and_wait(Duration::from_secs(15));
            let _ = stream.write_all(&vec![b'y'; 2048 - 512]);
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        "/stop-xhr" => {
            xg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut storage = BrowserStorage::in_memory();
    let mut tab = Tab::new(
        1,
        Url::parse(&format!("{}/", srv.base)).unwrap(),
        HttpClient::new(),
        &mut storage,
        900.0,
        640.0,
    );
    let wait_init = Instant::now() + Duration::from_secs(10);
    while tab.is_loading() && Instant::now() < wait_init {
        let _ = tab.tick(&mut storage);
        thread::sleep(Duration::from_millis(5));
    }

    tab.eval_console_repl(
        r#"
        window.__fetchErr = '';
        window.__streamErr = '';
        window.__xhrAborted = false;
        window.__xhrLoadEnd = false;
        window.__xhrReady = -1;

        fetch('/stop-fetch').catch(e => { window.__fetchErr = e && e.name ? e.name : String(e); });
        fetch('/stop-stream')
            .then(r => r.text())
            .catch(e => { window.__streamErr = e && e.name ? e.name : String(e); });

        const x = new XMLHttpRequest();
        window.__xhr = x;
        x.onabort = () => { window.__xhrAborted = true; };
        x.onloadend = () => { window.__xhrLoadEnd = true; };
        x.open('GET', '/stop-xhr');
        x.send();
        "#,
    );

    assert!(fetch_gate.wait_entered(1, Duration::from_secs(10)));
    assert!(stream_gate.wait_entered(1, Duration::from_secs(10)));
    assert!(xhr_gate.wait_entered(1, Duration::from_secs(10)));

    // Wait until `/stop-stream` reaches `Streaming` so its `Response` promise has resolved
    // and `response.text()` is actively reading the incoming `ReadableStream`.
    let wait_streaming = Instant::now() + Duration::from_secs(10);
    while Instant::now() < wait_streaming {
        let _ = tab.tick(&mut storage);
        if tab
            .inspector(DevToolsTab::Network)
            .network
            .iter()
            .any(|e| e.url.ends_with("/stop-stream") && e.state == NetReqState::Streaming)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    tab.stop_loading();
    tab.eval_console_repl(
        "document.title = [window.__fetchErr, window.__streamErr, window.__xhrAborted, window.__xhrLoadEnd, window.__xhr.readyState].join('|');",
    );
    let _ = tab.tick(&mut storage);
    fetch_gate.release();
    stream_gate.release();
    xhr_gate.release();

    assert_eq!(
        tab.title,
        "AbortError|AbortError|true|true|0",
        "stop_loading must settle pending fetch, streaming body reader, and XHR abort state"
    );
    let net = tab.inspector(DevToolsTab::Network).network.clone();
    for suffix in ["/stop-fetch", "/stop-stream", "/stop-xhr"] {
        assert!(
            net.iter()
                .any(|e| e.url.ends_with(suffix) && e.state == NetReqState::Canceled),
            "expected {suffix} recorded as Canceled: {net:?}"
        );
    }
}

#[test]
fn preserve_log_cancels_outgoing_transfers_on_same_origin_document_replacement() {
    let hang_gate = Arc::new(Gate::default());
    let hg = Arc::clone(&hang_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/p1" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>Page 1</body></html>"#,
        ),
        "/p2" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>Page 2</body></html>"#,
        ),
        "/p1-inflight" => {
            hg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1280,
        height: 800,
        ..Default::default()
    });
    let mut app =
        BrowserApp::new_isolated_desktop(1280, 800, Some(&format!("{}/p1", srv.base)));
    app.show_devtools = true;
    app.devtools_tab = DevToolsTab::Network;

    let wait_p1 = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_p1 {
        app.tick(&mut window);
        if !app.cur_tab().is_loading() && app.cur_tab().url.to_string().ends_with("/p1") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    app.cur_tab_mut().set_preserve_net_log(true);
    app.cur_tab_mut().eval_console_repl("fetch('/p1-inflight');");
    assert!(hang_gate.wait_entered(1, Duration::from_secs(10)));

    let wait_pending = Instant::now() + Duration::from_secs(8);
    while Instant::now() < wait_pending {
        app.tick(&mut window);
        if app
            .cur_tab()
            .inspector(DevToolsTab::Network)
            .network
            .iter()
            .any(|e| e.url.ends_with("/p1-inflight") && e.state.is_active())
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Trigger a page-initiated SAME-ORIGIN navigation (`location.href = '/p2'`) while
    // `/p1-inflight` is still in flight: `/p1-inflight` MUST be preserved as `Canceled`,
    // never left stuck as `Pending`!
    app.cur_tab_mut()
        .eval_console_repl("location.href = '/p2';");
    let wait_p2 = Instant::now() + Duration::from_secs(12);
    while Instant::now() < wait_p2 {
        app.tick(&mut window);
        if !app.cur_tab().is_loading()
            && app
                .cur_tab()
                .inspector(DevToolsTab::Network)
                .network
                .iter()
                .any(|e| e.url.ends_with("/p2") && e.state == NetReqState::Done)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    hang_gate.release();

    let net = app.cur_tab().inspector(DevToolsTab::Network).network.clone();
    assert!(
        net.iter()
            .any(|e| e.url.ends_with("/p1-inflight") && e.state == NetReqState::Canceled),
        "outgoing same-origin in-flight fetch must be preserved as Canceled: {net:?}"
    );
    assert!(
        !net.iter()
            .any(|e| e.url.ends_with("/p1-inflight") && e.state.is_active()),
        "outgoing same-origin fetch must not stay active after document replacement: {net:?}"
    );
    app.shutdown();
}

#[test]
fn paint_only_scroll_frames_do_not_reuse_stale_js_or_layout_timings() {
    let srv = FlexServer::start(|path, stream| match path {
        "/heavy-once" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body style="margin:0">
                <div style="height:4000px;background:linear-gradient(#123,#456)">Scroll</div>
                <script>
                    const t0 = performance.now();
                    while (performance.now() - t0 < 55) {}
                </script>
            </body></html>"#,
        ),
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1024,
        height: 700,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(1024, 700, Some(&format!("{}/heavy-once", srv.base)));
    let wait_load = Instant::now() + Duration::from_secs(10);
    while Instant::now() < wait_load {
        app.tick(&mut window);
        if !app.tabs[0].is_loading() {
            break;
        }
        thread::sleep(Duration::from_millis(8));
    }

    // First presented frame consumes the initial >= 55 ms JS + layout cost.
    app.render_and_present(&mut window);
    let first = app.perf_state.last_sample();
    assert!(first.js_us >= 50_000, "initial frame should record >= 50 ms JS: {first:?}");
    assert!(first.layout_us > 0, "initial frame should record layout: {first:?}");

    // Subsequent paint-only scroll frames increment `telemetry_seq` via `paint_ex`
    // without running JS or layout — `js_us`, `style_us`, and `layout_us` MUST be 0!
    app.handle_event(
        WindowEvent::MouseWheel {
            delta_x: 0.0,
            delta_y: -3.0,
            x: 300.0,
            y: 300.0,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    assert!(app.tabs[0].scroll_y > 0.0);
    app.render_and_present(&mut window);
    let scroll_sample = app.perf_state.last_sample();
    assert_eq!(
        scroll_sample.js_us, 0,
        "paint-only scroll frame must not re-add stale JS cost: {scroll_sample:?}"
    );
    assert_eq!(
        scroll_sample.style_us, 0,
        "paint-only scroll frame must not re-add stale Style cost: {scroll_sample:?}"
    );
    assert_eq!(
        scroll_sample.layout_us, 0,
        "paint-only scroll frame must not re-add stale Layout cost: {scroll_sample:?}"
    );
    assert!(scroll_sample.paint_us > 0);
}

#[test]
fn worker_self_close_and_error_finalize_active_transfers_as_canceled() {
    let close_gate = Arc::new(Gate::default());
    let err_gate = Arc::new(Gate::default());
    let cg = Arc::clone(&close_gate);
    let eg = Arc::clone(&err_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <script>
                    window.__wc = new Worker('/w-close.js');
                    window.__we = new Worker('/w-error.js');
                </script>
            </body></html>"#,
        ),
        "/w-close.js" => write_http(
            stream,
            "200 OK",
            "application/javascript",
            br#"fetch('/self-close-hang'); self.close();"#,
        ),
        "/w-error.js" => write_http(
            stream,
            "200 OK",
            "application/javascript",
            br#"fetch('/err-hang'); throw new Error('worker-top-error');"#,
        ),
        "/self-close-hang" => {
            cg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        "/err-hang" => {
            eg.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "text/plain", b"late");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut storage = BrowserStorage::in_memory();
    let mut tab = Tab::new(
        1,
        Url::parse(&format!("{}/", srv.base)).unwrap(),
        HttpClient::new(),
        &mut storage,
        900.0,
        640.0,
    );

    let deadline = Instant::now() + Duration::from_secs(12);
    let mut both_canceled = false;
    while Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        let net = tab.inspector(DevToolsTab::Network).network.clone();
        let has_close_canceled = net
            .iter()
            .any(|e| e.url.ends_with("/self-close-hang") && e.state == NetReqState::Canceled);
        let has_err_canceled = net
            .iter()
            .any(|e| e.url.ends_with("/err-hang") && e.state == NetReqState::Canceled);
        if has_close_canceled && has_err_canceled {
            both_canceled = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // Tick several extra times after worker pipes finish to prove entries are persisted
    // in `tab.net_logs` and do not vanish when `tick_budgeted` prunes finished pipes!
    for _ in 0..8 {
        let _ = tab.tick(&mut storage);
    }
    close_gate.release();
    err_gate.release();

    let final_net = tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        both_canceled
            && final_net
                .iter()
                .any(|e| e.url.ends_with("/self-close-hang") && e.state == NetReqState::Canceled)
            && final_net
                .iter()
                .any(|e| e.url.ends_with("/err-hang") && e.state == NetReqState::Canceled),
        "worker self.close() and top-level error must persist active transfers as Canceled: {final_net:?}"
    );
}

#[test]
fn in_process_ui_chrome_us_excludes_synchronous_page_layout_and_paint() {
    let mut html = String::from("<!doctype html><html><body>");
    for i in 0..1200 {
        html.push_str(&format!(
            "<div style=\"padding:2px;border:1px solid #333\">Row {i}</div>"
        ));
    }
    html.push_str("</body></html>");
    let html_bytes = html.into_bytes();

    let srv = FlexServer::start(move |path, stream| match path {
        "/big" => write_http(stream, "200 OK", "text/html; charset=utf-8", &html_bytes),
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1200,
        height: 800,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated(1200, 800, Some(&format!("{}/big", srv.base)));
    let wait_load = Instant::now() + Duration::from_secs(10);
    while Instant::now() < wait_load {
        app.tick(&mut window);
        if !app.tabs[0].is_loading() {
            break;
        }
        thread::sleep(Duration::from_millis(8));
    }

    let t0 = Instant::now();
    app.render_and_present(&mut window);
    let wall_us = t0.elapsed().as_micros().min(u32::MAX as u128) as u32;

    let s = app.perf_state.last_sample();
    let page_render_us = s
        .style_us
        .saturating_add(s.layout_us)
        .saturating_add(s.paint_us);
    assert!(page_render_us > 0, "expected non-zero page render cost: {s:?}");
    // Because JS ran during `app.tick` prior to `render_and_present`, the synchronous
    // `render_and_present` wall time covers `(style + layout + paint) + ui_chrome + present`.
    // `style + layout + paint + ui_chrome + present` MUST NOT double-count `page_render_us`!
    let non_js_total_us = page_render_us
        .saturating_add(s.ui_chrome_us)
        .saturating_add(s.present_us);
    assert!(
        non_js_total_us <= wall_us.saturating_add(3_000),
        "ui_chrome_us double-counted synchronous page layout/paint: non_js_total_us={non_js_total_us}, wall_us={wall_us}, sample={s:?}"
    );
}

#[test]
fn aggregate_event_listeners_crossing_50ms_record_long_task() {
    let srv = FlexServer::start(|path, stream| match path {
        "/multi-listeners" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body style="margin:0">
                <button id="btn" style="width:240px;height:120px">Click</button>
                <script>
                    const btn = document.getElementById('btn');
                    window.__clicks = 0;
                    for (let i = 0; i < 6; i++) {
                        btn.addEventListener('click', () => {
                            const t = performance.now();
                            while (performance.now() - t < 10) {}
                            window.__clicks++;
                        });
                    }
                </script>
            </body></html>"#,
        ),
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1000,
        height: 700,
        ..Default::default()
    });
    let mut app =
        BrowserApp::new_isolated(1000, 700, Some(&format!("{}/multi-listeners", srv.base)));
    let wait_load = Instant::now() + Duration::from_secs(10);
    while Instant::now() < wait_load {
        app.tick(&mut window);
        if !app.tabs[0].is_loading() {
            break;
        }
        thread::sleep(Duration::from_millis(8));
    }
    app.render_and_present(&mut window);
    app.tabs[0].clear_perf_log();

    let vp = app.chrome_layout.webpage_viewport;
    let cx = vp.x + 60.0;
    let cy = vp.y + 40.0;
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: cx,
            y: cy,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );
    app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: cx,
            y: cy,
            modifiers: Modifiers::default(),
        },
        &mut window,
    );

    let snap = app.tabs[0]
        .inspector(DevToolsTab::Performance)
        .perf
        .clone()
        .expect("PerfSnapshot");
    assert!(
        snap.js_events_us >= 50_000,
        "expected aggregate js_events_us >= 50_000 us across 6x10ms listeners, got {}",
        snap.js_events_us
    );
    assert!(
        snap.long_tasks.iter().any(|t| {
            t.is_long_task && t.duration_us >= 50_000 && t.detail.contains("click")
        }),
        "expected aggregate >= 50 ms click LongTask in ring: {:?}",
        snap.long_tasks
    );
}

#[test]
fn object_load_canceled_by_stop_stays_canceled_after_late_http_completion() {
    let obj_gate = Arc::new(Gate::default());
    let og = Arc::clone(&obj_gate);
    let served_done = Arc::new(AtomicBool::new(false));
    let sd = Arc::clone(&served_done);

    let srv = FlexServer::start(move |path, stream| match path {
        "/page" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <object id="obj"></object>
                <script>
                    document.getElementById('obj').data = '/slow-obj.html';
                </script>
            </body></html>"#,
        ),
        "/slow-obj.html" => {
            og.arrive_and_wait(Duration::from_secs(15));
            write_http(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                b"<!doctype html><html><body><p id='inside'>late</p></body></html>",
            );
            sd.store(true, Ordering::SeqCst);
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut storage = BrowserStorage::in_memory();
    let url = Url::parse(&format!("{}/page", srv.base)).unwrap();
    let mut tab = Tab::new(1, url, HttpClient::new(), &mut storage, 800.0, 600.0);

    let wait_pending = Instant::now() + Duration::from_secs(10);
    let mut saw_pending = false;
    while Instant::now() < wait_pending {
        let _ = tab.tick(&mut storage);
        if obj_gate.wait_entered(1, Duration::from_millis(5)) {
            let net = tab.inspector(DevToolsTab::Network).network.clone();
            if net.iter().any(|e| {
                e.url.ends_with("/slow-obj.html")
                    && e.kind == NetInitiatorKind::Iframe
                    && e.state == NetReqState::Pending
            }) {
                saw_pending = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(8));
    }
    assert!(saw_pending, "expected /slow-obj.html Pending before Stop");

    tab.stop_loading();
    let after_stop = tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        after_stop
            .iter()
            .any(|e| e.url.ends_with("/slow-obj.html") && e.state == NetReqState::Canceled),
        "expected /slow-obj.html Canceled right after Stop: {after_stop:?}"
    );

    // Let the background HTTP thread finish delivering 200 OK after Stop, then tick
    // repeatedly to ensure the late completion cannot overwrite Canceled with Done.
    obj_gate.release();
    let wait_served = Instant::now() + Duration::from_secs(5);
    while Instant::now() < wait_served && !served_done.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..10 {
        let _ = tab.tick(&mut storage);
        thread::sleep(Duration::from_millis(10));
    }

    let final_net = tab.inspector(DevToolsTab::Network).network.clone();
    let obj_rows: Vec<_> = final_net
        .iter()
        .filter(|e| e.url.ends_with("/slow-obj.html"))
        .collect();
    assert_eq!(
        obj_rows.len(),
        1,
        "expected single deduplicated row for /slow-obj.html: {final_net:?}"
    );
    assert_eq!(
        obj_rows[0].state,
        NetReqState::Canceled,
        "late HTTP completion after Stop must not overwrite Canceled state: {obj_rows:?}"
    );
}

#[test]
fn preserve_log_enabled_before_iframe_creation_preserves_subsequent_child_navigations() {
    let stage3_done = Arc::new(AtomicBool::new(false));
    let s3 = Arc::clone(&stage3_done);

    let srv = FlexServer::start(move |path, stream| match path {
        "/parent" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <iframe id="f" src="/child-1"></iframe>
                <script>
                    window.addEventListener('message', function(ev) {
                        if (ev.data === 'child2-loaded') {
                            document.getElementById('f').src = '/child-3';
                        }
                    });
                </script>
            </body></html>"#,
        ),
        "/child-1" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <script src="/child-1.js"></script>
                <script>window.location.replace('/child-2');</script>
            </body></html>"#,
        ),
        "/child-1.js" => write_http(stream, "200 OK", "application/javascript", b"window.__c1 = 1;"),
        "/child-2" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <script src="/child-2.js"></script>
                <script>window.parent.postMessage('child2-loaded', '*');</script>
            </body></html>"#,
        ),
        "/child-2.js" => write_http(stream, "200 OK", "application/javascript", b"window.__c2 = 2;"),
        "/child-3" => {
            write_http(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                b"<!doctype html><html><body>child 3</body></html>",
            );
            s3.store(true, Ordering::SeqCst);
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut storage = BrowserStorage::in_memory();
    let blank = Url::parse("about:blank").unwrap();
    let mut tab = Tab::new(1, blank, HttpClient::new(), &mut storage, 800.0, 600.0);
    // Enable Preserve log BEFORE the top-level navigation and BEFORE any child iframe exists.
    tab.set_preserve_net_log(true);

    let parent_url = Url::parse(&format!("{}/parent", srv.base)).unwrap();
    tab.navigate(parent_url, true, &mut storage);

    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        if stage3_done.load(Ordering::SeqCst) && !tab.is_loading() {
            let net = tab.inspector(DevToolsTab::Network).network.clone();
            if net
                .iter()
                .any(|e| e.url.ends_with("/child-3") && e.state == NetReqState::Done)
            {
                break;
            }
        }
        thread::sleep(Duration::from_millis(8));
    }

    let net = tab.inspector(DevToolsTab::Network).network.clone();
    for expected in ["/child-1", "/child-1.js", "/child-2", "/child-2.js", "/child-3"] {
        assert!(
            net.iter()
                .any(|e| e.url.ends_with(expected) && e.is_subframe),
            "expected preserved subframe request {expected} in Network log: {net:?}"
        );
    }
}

#[test]
fn stop_loading_stops_range_backed_media_player_and_halts_subsequent_range_fetches() {
    use std::sync::atomic::AtomicUsize;

    // Build a valid 2 MiB 8 kHz 16-bit mono PCM WAV (> 256 KiB `BLOCK` size so
    // `Remote` uses 206 Range requests and remains partially downloaded / Streaming).
    let data_len: usize = 2 * 1024 * 1024;
    let mut wav = Vec::with_capacity(44 + data_len);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // 1 channel
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_len as u32).to_le_bytes());
    wav.resize(44 + data_len, 0u8);
    let wav = Arc::new(wav);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let range_hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&range_hits);
    let wav_srv = Arc::clone(&wav);

    thread::spawn(move || {
        for incoming in listener.incoming().flatten() {
            let hits = Arc::clone(&hits_srv);
            let wav_buf = Arc::clone(&wav_srv);
            thread::spawn(move || {
                let mut reader = BufReader::new(incoming);
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    return;
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let mut range_hdr: Option<(usize, usize)> = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("range: bytes=") {
                        let rest = rest.trim();
                        if let Some((a, b)) = rest.split_once('-') {
                            let lo = a.parse::<usize>().unwrap_or(0);
                            let hi = if b.is_empty() {
                                wav_buf.len() - 1
                            } else {
                                b.parse::<usize>().unwrap_or(wav_buf.len() - 1).min(wav_buf.len() - 1)
                            };
                            if lo <= hi && lo < wav_buf.len() {
                                range_hdr = Some((lo, hi));
                            }
                        }
                    }
                }
                let mut stream = reader.into_inner();
                match path {
                    "/media-page" => write_http(
                        &mut stream,
                        "200 OK",
                        "text/html; charset=utf-8",
                        br#"<!doctype html><html><body>
                            <audio id="a" src="/stream.wav" preload="auto" muted autoplay></audio>
                        </body></html>"#,
                    ),
                    "/stream.wav" => {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let total = wav_buf.len();
                        if let Some((lo, hi)) = range_hdr {
                            let slice = &wav_buf[lo..=hi];
                            let hdr = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {lo}-{hi}/{total}\r\nContent-Length: {}\r\nETag: \"w1\"\r\nConnection: close\r\n\r\n",
                                slice.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(slice);
                            let _ = stream.flush();
                            let _ = stream.shutdown(std::net::Shutdown::Write);
                        } else {
                            write_http(&mut stream, "200 OK", "audio/wav", &wav_buf);
                        }
                    }
                    _ => write_http(&mut stream, "404 Not Found", "text/plain", b"404"),
                }
            });
        }
    });

    let mut storage = BrowserStorage::in_memory();
    let url = Url::parse(&format!("http://{addr}/media-page")).unwrap();
    let mut tab = Tab::new(1, url, HttpClient::new(), &mut storage, 800.0, 600.0);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_active_media = false;
    while Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        let net = tab.inspector(DevToolsTab::Network).network.clone();
        if net.iter().any(|e| {
            e.url.ends_with("/stream.wav")
                && e.kind == NetInitiatorKind::Media
                && e.state.is_active()
        }) {
            saw_active_media = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_active_media, "expected /stream.wav active (Pending/Streaming) before Stop");

    tab.stop_loading();
    // Wait briefly for any already-dispatched initial open call to unwind on `Cancel::stop()`.
    thread::sleep(Duration::from_millis(40));
    let hits_after_stop = range_hits.load(Ordering::SeqCst);

    let net_after = tab.inspector(DevToolsTab::Network).network.clone();
    assert!(
        net_after
            .iter()
            .any(|e| e.url.ends_with("/stream.wav") && e.state == NetReqState::Canceled),
        "expected /stream.wav marked Canceled after Stop: {net_after:?}"
    );
    assert_eq!(
        tab.active_network_counts(),
        (0, 0),
        "expected zero active network transfers after Stop"
    );

    // Tick repeatedly for 160 ms: because `Player` was dropped (`Cancel::stop()`) and
    // `MEDIA_ERR_ABORTED` was set, no background range fetches or silent re-opens may occur.
    for _ in 0..16 {
        let _ = tab.tick(&mut storage);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        range_hits.load(Ordering::SeqCst),
        hits_after_stop,
        "stopped range-backed media player must not continue fetching ranges in the background"
    );
}

#[test]
fn child_iframe_long_task_and_js_timings_aggregate_into_parent_perf_snapshot_and_frame_deltas() {
    let child_timer_ran = Arc::new(AtomicBool::new(false));
    let ctr = Arc::clone(&child_timer_ran);

    // Cross-origin child server (distinct port -> distinct origin -> isolated child `Tab` runtime).
    let child_srv = FlexServer::start(move |path, stream| match path {
        "/x-child" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <p>cross-origin child</p>
                <script>
                    setTimeout(function xOriginHeavyTimer() {
                        const t0 = performance.now();
                        while (performance.now() - t0 < 58) {}
                        fetch('/x-done');
                    }, 60);
                </script>
            </body></html>"#,
        ),
        "/x-done" => {
            ctr.store(true, Ordering::SeqCst);
            write_http(stream, "200 OK", "text/plain", b"done");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let child_url = format!("{}/x-child", child_srv.base);
    let parent_srv = FlexServer::start(move |path, stream| match path {
        "/parent" => {
            let html = format!(
                r#"<!doctype html><html><body>
                    <iframe id="xo" src="{child_url}"></iframe>
                    <iframe id="so" srcdoc="<p>same-origin mirror</p>"></iframe>
                </body></html>"#
            );
            write_http(stream, "200 OK", "text/html; charset=utf-8", html.as_bytes());
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut window = PlatformWindow::new_headless(WindowConfig {
        width: 1024,
        height: 700,
        ..Default::default()
    });
    let mut app = BrowserApp::new_isolated_desktop(
        1024,
        700,
        Some(&format!("{}/parent", parent_srv.base)),
    );
    // Open DevTools on the `Нагрузка` (`Performance`) tab via Ctrl+Shift+M.
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Char('m'),
            code: String::from("KeyM"),
            key_code: 77,
            modifiers: Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            },
            repeat: false,
        },
        &mut window,
    );

    let deadline = Instant::now() + Duration::from_secs(12);
    let mut saw_child_long_task = false;
    let mut saw_child_frame_js_delta = false;
    while Instant::now() < deadline {
        app.tick(&mut window);
        app.render_and_present(&mut window);
        if app.perf_state.history.iter().any(|s| s.js_us >= 50_000) {
            saw_child_frame_js_delta = true;
        }
        if child_timer_ran.load(Ordering::SeqCst)
            && let Some(snap) = app.cur_tab().inspector(DevToolsTab::Performance).perf.clone()
            && snap.js_timers_us >= 50_000
            && snap
                .long_tasks
                .iter()
                .any(|t| t.is_long_task && t.duration_us >= 50_000)
        {
            // Verify 1 cross-origin child `Tab` + 1 same-origin `srcdoc` realm == 2 subframes
            // (not 3 — visual mirror must not double-count the same-origin realm).
            assert_eq!(
                snap.active_subframes, 2,
                "same-origin mirrored realm must not be double-counted in active_subframes: {snap:?}"
            );
            saw_child_long_task = true;
            if saw_child_frame_js_delta {
                break;
            }
        }
        thread::sleep(Duration::from_millis(12));
    }

    let final_snap = app
        .cur_tab()
        .inspector(DevToolsTab::Performance)
        .perf
        .clone();
    assert!(
        saw_child_long_task,
        "cross-origin child iframe >= 50 ms timer must appear in parent PerfSnapshot: {final_snap:?}"
    );
    assert!(
        saw_child_frame_js_delta,
        "cross-origin child iframe cum_js_us delta must propagate via Status to AppPerfState: {:?}",
        app.perf_state.history
    );
    app.shutdown();
}

#[test]
fn renderer_incarnation_epoch_prevents_underreporting_and_same_seq_suppression_across_process_swaps() {
    use ferrum_browser::ui::perf::AppPerfState;

    let mut perf = AppPerfState::default();
    let t0 = Instant::now();

    // Renderer incarnation #1 on tab 1 accumulates 40 ms of JS at seq = 5.
    perf.record_frame(t0, 1, (40_000, 3_000, 4_000, 2_000, false, 100, 5, 1), 100, 50, PresentMode::Full);
    assert_eq!(perf.last_sample().js_us, 40_000);

    // Full-document navigation replaces the renderer on the SAME tab 1 (`renderer_epoch = 2`).
    // Coalesced initial startup work reaches 60 ms (`> 40_000`) AND happens to hit `seq == 5`:
    // must record the full 60_000 us startup work instead of `60_000 - 40_000 = 20_000` or `0`!
    perf.record_frame(
        t0 + Duration::from_millis(16),
        1,
        (60_000, 5_000, 7_000, 3_000, false, 100, 5, 2),
        100,
        50,
        PresentMode::Full,
    );
    let swapped = perf.last_sample();
    assert_eq!(swapped.js_us, 60_000);
    assert_eq!(swapped.style_us, 5_000);
    assert_eq!(swapped.layout_us, 7_000);
    assert_eq!(swapped.paint_us, 3_000);
}

#[test]
fn late_created_iframe_long_task_is_not_discarded_behind_24_older_parent_records() {
    let child_done = Arc::new(AtomicBool::new(false));
    let cd = Arc::clone(&child_done);

    let child_srv = FlexServer::start(move |path, stream| match path {
        "/late-child" => {
            write_http(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                br#"<!doctype html><html><body>
                    <script>
                        const t0 = performance.now();
                        while (performance.now() - t0 < 54) {}
                    </script>
                </body></html>"#,
            );
            cd.store(true, Ordering::SeqCst);
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let child_url = format!("{}/late-child", child_srv.base);
    let parent_srv = FlexServer::start(move |path, stream| match path {
        "/parent" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body><div id="slot"></div></body></html>"#,
        ),
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut storage = BrowserStorage::in_memory();
    let url = Url::parse(&format!("{}/parent", parent_srv.base)).unwrap();
    let mut tab = Tab::new(1, url, HttpClient::new(), &mut storage, 800.0, 600.0);
    while tab.is_loading() {
        let _ = tab.tick(&mut storage);
        thread::sleep(Duration::from_millis(5));
    }

    // Fill all 24 parent Long Task slots with older ~19 ms slow tasks (`is_long_task == false`).
    for i in 0..24 {
        let js = tab.js.as_mut().unwrap();
        js.record_external_long_task(
            ferrum_js::PerfStage::JsEval,
            19_000,
            format!("parent-slow-{i}"),
        );
    }
    let before = tab.inspector(DevToolsTab::Performance).perf.clone().unwrap();
    assert_eq!(before.long_tasks.len(), 24);
    assert!(before.long_tasks.iter().all(|t| !t.is_long_task));

    // Wait 60 ms so the new child iframe's document clock starts later than the parent's,
    // then dynamically insert the cross-origin iframe that runs a >= 50 ms LongTask (`at_ms ~ 54`
    // in the child's own document clock, which is smaller than the parent's older `at_ms > 400`).
    thread::sleep(Duration::from_millis(60));
    {
        let js = tab.js.as_mut().unwrap();
        let code = format!(
            "const f = document.createElement('iframe'); f.src = '{child_url}'; document.getElementById('slot').appendChild(f);"
        );
        let _ = js.eval_script(&code);
    }

    let mut fonts = FontSystem::new();
    let mut painter = Painter::new(800, 600);
    let vp = Rect { x: 0.0, y: 0.0, width: 800.0, height: 600.0 };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_retained = false;
    while Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, vp, false);
        if child_done.load(Ordering::SeqCst) {
            let snap = tab.inspector(DevToolsTab::Performance).perf.clone().unwrap();
            if snap.long_tasks.last().is_some_and(|t| t.is_long_task && t.duration_us >= 50_000) {
                saw_retained = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let final_snap = tab.inspector(DevToolsTab::Performance).perf.clone().unwrap();
    assert!(
        saw_retained,
        "newly created iframe's >= 50 ms LongTask must sort after 24 older parent records and not be discarded: {:?}",
        final_snap.long_tasks
    );
}

#[test]
fn worker_import_scripts_publishes_pending_transfer_and_bg_count_while_blocking() {
    let imp_gate = Arc::new(Gate::default());
    let ig = Arc::clone(&imp_gate);

    let srv = FlexServer::start(move |path, stream| match path {
        "/page" => write_http(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            br#"<!doctype html><html><body>
                <script>window.__w = new Worker('/w.js');</script>
            </body></html>"#,
        ),
        "/w.js" => write_http(
            stream,
            "200 OK",
            "application/javascript",
            br#"importScripts('/blocking-lib.js'); postMessage('ok');"#,
        ),
        "/blocking-lib.js" => {
            ig.arrive_and_wait(Duration::from_secs(15));
            write_http(stream, "200 OK", "application/javascript", b"self.__lib = 1;");
        }
        _ => write_http(stream, "404 Not Found", "text/plain", b"404"),
    });

    let mut storage = BrowserStorage::in_memory();
    let url = Url::parse(&format!("{}/page", srv.base)).unwrap();
    let mut tab = Tab::new(1, url, HttpClient::new(), &mut storage, 800.0, 600.0);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_pending_import = false;
    while Instant::now() < deadline {
        let _ = tab.tick(&mut storage);
        if imp_gate.wait_entered(1, Duration::from_millis(5)) {
            let (_, bg_net) = tab.active_network_counts();
            let net = tab.inspector(DevToolsTab::Network).network.clone();
            if bg_net >= 1
                && net.iter().any(|e| {
                    e.url.ends_with("/blocking-lib.js")
                        && e.kind == NetInitiatorKind::Script
                        && e.state == NetReqState::Pending
                })
            {
                saw_pending_import = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(8));
    }
    assert!(
        saw_pending_import,
        "blocking importScripts() must publish Pending row and non-zero bg_net before completing"
    );

    imp_gate.release();
    let wait_done = Instant::now() + Duration::from_secs(10);
    let mut saw_done = false;
    while Instant::now() < wait_done {
        let _ = tab.tick(&mut storage);
        let net = tab.inspector(DevToolsTab::Network).network.clone();
        if tab.active_network_counts() == (0, 0)
            && net.iter().any(|e| {
                e.url.ends_with("/blocking-lib.js")
                    && e.state == NetReqState::Done
                    && e.status == 200
            })
        {
            saw_done = true;
            break;
        }
        thread::sleep(Duration::from_millis(8));
    }
    assert!(saw_done, "completed importScripts() must settle to Done 200 with zero active count");
}
