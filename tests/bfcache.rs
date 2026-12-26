//! Conservative back/forward page-cache (BFCache) tests.
//!
//! Covers in-process tabs (`BrowserApp::new_isolated`) and worker-thread
//! renderer tabs (`BrowserApp::new_isolated_desktop` with process sandbox
//! disabled in this test binary).

use ferrum_browser::app::BrowserApp;
use ferrum_net::Url;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PAGE_A: &str = r##"<!doctype html><html><head><title>page-a</title><style>
html,body{margin:0}body{min-height:2200px}#box{width:100px;height:100px;background:#123456}
</style></head><body><input id="field" value="initial"><div id="box"></div>
<script>
window.pageMarker = 'a';
window.showPersisted = undefined;
window.hidePersisted = undefined;
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
</script></body></html>"##;

const PAGE_ASHOW: &str = r##"<!doctype html><html><head><title>page-a</title></head><body>
<div id="a">a</div>
<script>
window.addEventListener('pageshow', e => {
  if (e.persisted) document.title = 'page-a-persisted';
});
</script></body></html>"##;

const PAGE_B: &str = r##"<!doctype html><html><head><title>page-b</title><style>
html,body{margin:0}body{min-height:1200px}
</style></head><body><div id="b">b</div>
<script>
window.pageMarker = 'b';
window.showPersisted = undefined;
window.hidePersisted = undefined;
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
</script></body></html>"##;

const PAGE_TIMER: &str = r##"<!doctype html><html><head><title>page-timer</title></head><body>
<div id="t">timer</div>
<script>
window.tickCount = 0;
window.leakFired = false;
window.hidePersisted = undefined;
window.showPersisted = undefined;
window.addEventListener('pagehide', e => {
  window.hidePersisted = e.persisted;
  setInterval(() => { window.tickCount++; }, 250);
  setTimeout(() => { window.leakFired = true; fetch('/leak'); }, 400);
});
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
</script></body></html>"##;

fn simple_page(title: &str, marker: &str) -> String {
    format!(
        "<!doctype html><html><head><title>{title}</title></head><body><div id=\"m\">{marker}</div></body></html>"
    )
}

struct Fixture {
    base: String,
    hits: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits: Arc<Mutex<Vec<String>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_hits = Arc::clone(&hits);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let hits = Arc::clone(&thread_hits);
                        thread::spawn(move || serve_connection(stream, hits));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base,
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn hits(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|hit| hit.as_str() == path)
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_connection(mut stream: TcpStream, hits: Arc<Mutex<Vec<String>>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                request.extend_from_slice(&chunk[..n]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let text = String::from_utf8_lossy(&request);
    let raw_path = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/").to_string();
    hits.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(path.clone());
    let (status, content_type, body): (&str, &str, String) = match path.as_str() {
        "/favicon.ico" => ("204 No Content", "text/plain", String::new()),
        "/a" => ("200 OK", "text/html; charset=utf-8", PAGE_A.to_owned()),
        "/ashow" => ("200 OK", "text/html; charset=utf-8", PAGE_ASHOW.to_owned()),
        "/b" => ("200 OK", "text/html; charset=utf-8", PAGE_B.to_owned()),
        "/c" => (
            "200 OK",
            "text/html; charset=utf-8",
            simple_page("page-c", "c"),
        ),
        "/d" => (
            "200 OK",
            "text/html; charset=utf-8",
            simple_page("page-d", "d"),
        ),
        "/timer" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_TIMER.to_owned(),
        ),
        "/leak" => ("200 OK", "text/plain; charset=utf-8", "leak".to_owned()),
        _ => (
            "404 Not Found",
            "text/plain; charset=utf-8",
            "not found".to_owned(),
        ),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

struct Harness {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Harness {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        let mut harness = Self { app, window };
        harness.pump_until(|app| {
            !app.cur_tab().is_loading()
                && app.cur_tab().layout.is_some()
                && app.cur_tab().doc().is_some()
        });
        harness
    }

    fn open_desktop(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 900,
            height: 700,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated_desktop(900, 700, Some(url));
        Self { app, window }
    }

    fn tick(&mut self) {
        self.app.tick(&mut self.window);
        self.app.render_and_present(&mut self.window);
    }

    fn settle(&mut self) {
        for _ in 0..4 {
            self.tick();
        }
    }

    fn pump_until(&mut self, ready: impl Fn(&BrowserApp) -> bool) {
        let start = Instant::now();
        loop {
            self.tick();
            if ready(&self.app) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timeout waiting for page state: title={:?} url={} loading={}",
                self.app.cur_tab().title,
                self.app.cur_tab().url,
                self.app.cur_tab().is_loading()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_title(&mut self, title: &str) {
        self.pump_until(|app| app.cur_tab().title == title && !app.cur_tab().is_loading());
    }

    fn eval(&mut self, expression: &str) -> String {
        let js = self
            .app
            .cur_tab_mut()
            .js
            .as_mut()
            .expect("page JavaScript runtime");
        let value = js
            .eval_script(expression)
            .unwrap_or_else(|err| panic!("eval failed for {expression}: {err}"));
        js.val_to_string(&value)
    }

    fn navigate(&mut self, url: &str) {
        let active = self.app.active_tab;
        self.app.tabs[active].navigate(
            Url::parse(url).unwrap(),
            true,
            &mut self.app.storage,
        );
    }

    fn back(&mut self) {
        let active = self.app.active_tab;
        self.app.tabs[active].go_back(&mut self.app.storage);
    }

    fn forward(&mut self) {
        let active = self.app.active_tab;
        self.app.tabs[active].go_forward(&mut self.app.storage);
    }

    fn reload(&mut self) {
        let active = self.app.active_tab;
        self.app.tabs[active].reload(&mut self.app.storage);
    }

    fn scroll_by(&mut self, dy: f32) {
        let active = self.app.active_tab;
        self.app.tabs[active].scroll_by(0.0, dy);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.app.shutdown();
    }
}

/// `Navigating away` parks the document; Back/Forward restore the same JS
/// realm, DOM wrappers, form value, scroll and lifecycle events without a
/// single network request.
#[test]
fn back_and_forward_restore_document_state_without_network() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    let gen_a = h.app.cur_tab().nav_generation;
    h.eval(
        "window.sessionMark='alpha'; \
         document.getElementById('field').value='typed'; \
         window.__nodeRef=document.getElementById('field');",
    );
    h.settle();
    h.scroll_by(320.0);
    let scroll_a = h.app.cur_tab().scroll_y;
    assert!(scroll_a > 100.0, "fixture page did not scroll: {scroll_a}");
    assert_eq!(fixture.hits("/a"), 1);

    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(fixture.hits("/a"), 1);
    assert_eq!(fixture.hits("/b"), 1);

    h.back();
    h.wait_title("page-a");
    assert_eq!(
        fixture.hits("/a"),
        1,
        "Back to a bfcached document must not issue a new request"
    );
    assert_eq!(fixture.hits("/b"), 1);
    assert_eq!(h.app.cur_tab().nav_generation, gen_a);
    let state = h.eval(
        "window.sessionMark + '|' + \
         (window.__nodeRef === document.getElementById('field')) + '|' + \
         document.getElementById('field').value + '|' + \
         String(window.hidePersisted) + '|' + String(window.showPersisted)",
    );
    assert_eq!(state, "alpha|true|typed|true|true");
    let restored_scroll = h.app.cur_tab().scroll_y;
    assert!(
        (restored_scroll - scroll_a).abs() < 2.0,
        "restored scroll {restored_scroll} != {scroll_a}"
    );

    h.forward();
    h.wait_title("page-b");
    assert_eq!(
        fixture.hits("/b"),
        1,
        "Forward to a bfcached document must not issue a new request"
    );
    assert_eq!(fixture.hits("/a"), 1);
}

/// Timers and network scheduled while parked stay frozen until restore, then
/// resume with their remaining delay (the runtime clock is shifted).
#[test]
fn parked_document_timers_and_network_do_not_run_in_background() {
    let fixture = Fixture::start();
    let url_timer = format!("{}/timer", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_timer);
    h.wait_title("page-timer");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(fixture.hits("/timer"), 1);

    // Stay away well beyond both the interval and timeout delays.
    let until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < until {
        h.tick();
        thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(
        fixture.hits("/leak"),
        0,
        "a cached page must not issue network requests in the background"
    );

    h.back();
    h.wait_title("page-timer");
    assert_eq!(fixture.hits("/timer"), 1);
    let state = h.eval(
        "String(window.tickCount) + '|' + String(window.hidePersisted) + '|' + \
         String(window.showPersisted)",
    );
    assert_eq!(
        state, "0|true|true",
        "timers must be frozen while parked and pagehide/pageshow must carry persisted"
    );

    let start = Instant::now();
    while fixture.hits("/leak") == 0 {
        h.tick();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "resumed timeout/fetch did not run after restore"
        );
        thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(h.eval("String(window.leakFired)"), "true");
    assert!(h.eval("String(window.tickCount)") != "0");
}

/// Reload always rebuilds the document and new navigations never restore a
/// cached page by URL; both drop stale cache entries.
#[test]
fn reload_and_new_navigation_do_not_restore_from_cache() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.eval("window.sessionMark='kept';");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.back();
    h.wait_title("page-a");
    assert_eq!(h.eval("String(window.sessionMark)"), "kept");
    assert_eq!(fixture.hits("/a"), 1);

    let hits_before_reload = fixture.hits("/a");
    h.reload();
    h.pump_until(|app| {
        fixture.hits("/a") > hits_before_reload
            && app.cur_tab().title == "page-a"
            && !app.cur_tab().is_loading()
    });
    assert_eq!(
        fixture.hits("/a"),
        hits_before_reload + 1,
        "reload must always go through the network/document rebuild path"
    );
    assert_eq!(
        h.eval("String(window.sessionMark)"),
        "undefined",
        "reload must create a fresh document realm"
    );

    // A new navigation to a URL that has a cached snapshot must still load a
    // fresh document rather than restoring the cache entry.
    let hits_a = fixture.hits("/a");
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.navigate(&url_a);
    h.wait_title("page-a");
    assert_eq!(fixture.hits("/a"), hits_a + 1);
    assert_eq!(h.eval("String(window.sessionMark)"), "undefined");
}

/// Multi-level history restores several parked entries; beyond the LRU limit
/// the oldest snapshot is evicted and its history step reloads over the
/// network.
#[test]
fn cache_restores_multiple_entries_and_evicts_oldest() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let url_c = format!("{}/c", fixture.base);
    let url_d = format!("{}/d", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.eval("window.sessionMark='A';");
    h.settle();

    for (url, title, mark) in [
        (&url_b, "page-b", "B"),
        (&url_c, "page-c", "C"),
    ] {
        h.navigate(url);
        h.wait_title(title);
        h.eval(&format!("window.sessionMark='{mark}';"));
        h.settle();
    }
    assert_eq!(fixture.hits("/a"), 1);
    assert_eq!(fixture.hits("/b"), 1);
    assert_eq!(fixture.hits("/c"), 1);

    h.back();
    h.wait_title("page-b");
    assert_eq!(h.eval("String(window.sessionMark)"), "B");
    assert_eq!(fixture.hits("/b"), 1);

    h.back();
    h.wait_title("page-a");
    assert_eq!(h.eval("String(window.sessionMark)"), "A");
    assert_eq!(fixture.hits("/a"), 1);

    h.forward();
    h.wait_title("page-b");
    assert_eq!(h.eval("String(window.sessionMark)"), "B");
    assert_eq!(fixture.hits("/b"), 1);

    h.forward();
    h.wait_title("page-c");
    assert_eq!(h.eval("String(window.sessionMark)"), "C");
    assert_eq!(fixture.hits("/c"), 1);

    // Parking C while walking to D makes the store hold {B, C}: A is the
    // oldest entry and gets evicted before C is admitted.
    h.navigate(&url_d);
    h.wait_title("page-d");
    assert_eq!(fixture.hits("/d"), 1);

    let c_before = fixture.hits("/c");
    h.back();
    h.wait_title("page-c");
    // Live entry C was parked when leaving for D, so it may restore; either
    // way it must settle on the real C document.
    assert_eq!(fixture.hits("/c"), c_before);

    let b_before = fixture.hits("/b");
    h.back();
    h.wait_title("page-b");
    assert_eq!(fixture.hits("/b"), b_before, "B must still be cached");

    let c_before_return = fixture.hits("/c");
    h.forward();
    h.wait_title("page-c");
    let c_reloaded = fixture.hits("/c") > c_before_return;
    // The {B, C} store keeps both entries; C returns from cache.
    assert!(!c_reloaded, "C must return from cache");

    h.back();
    h.wait_title("page-b");

    let a_before = fixture.hits("/a");
    h.back();
    h.wait_title("page-a");
    assert_eq!(
        fixture.hits("/a"),
        a_before + 1,
        "evicted oldest entry must reload from the network"
    );
    assert_eq!(h.eval("String(window.sessionMark)"), "undefined");
}

/// Cache entries belong to one tab/browsing context and are never reused by
/// another tab.
#[test]
fn page_cache_is_isolated_per_tab() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.eval("window.sessionMark='tab0';");
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(h.app.cur_tab().bfcache_page_count(), 1);

    h.app.open_new_tab(Url::parse(&url_a).unwrap(), true);
    assert_eq!(h.app.active_tab, 1);
    h.wait_title("page-a");
    assert_eq!(fixture.hits("/a"), 2, "second tab must load its own document");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "new tab must not see another tab's page cache"
    );
    h.eval("window.sessionMark='tab1';");
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.back();
    h.wait_title("page-a");
    assert_eq!(h.eval("String(window.sessionMark)"), "tab1");
    assert_eq!(fixture.hits("/a"), 2);

    h.app.active_tab = 0;
    h.app.tabs[0].go_back(&mut h.app.storage);
    h.pump_until(|app| {
        app.tabs[0].title == "page-a" && !app.tabs[0].is_loading() && app.active_tab == 0
    });
    assert_eq!(h.eval("String(window.sessionMark)"), "tab0");
    assert_eq!(fixture.hits("/a"), 2);
}

/// Same worker-thread renderer bridge (`Tab::desktop`) must preserve and
/// restore the cached document across the UI/renderer boundary.
#[test]
fn thread_renderer_restores_cached_page_without_network() {
    let fixture = Fixture::start();
    let url_a = format!("{}/ashow", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open_desktop(&url_a);
    h.pump_until(|app| app.cur_tab().title == "page-a" && !app.cur_tab().is_loading());
    // Let the renderer finish its first paint and release the startup gate.
    let settle = Instant::now() + Duration::from_millis(350);
    while Instant::now() < settle {
        h.tick();
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fixture.hits("/ashow"), 1);

    h.navigate(&url_b);
    h.pump_until(|app| {
        app.cur_tab().title == "page-b"
            && !app.cur_tab().is_loading()
            && app.cur_tab().can_go_back()
    });
    assert_eq!(fixture.hits("/ashow"), 1);
    assert_eq!(fixture.hits("/b"), 1);

    h.back();
    h.pump_until(|app| {
        app.cur_tab().title == "page-a-persisted" && !app.cur_tab().is_loading()
    });
    assert_eq!(
        fixture.hits("/ashow"),
        1,
        "threaded renderer must restore the cached page without a new request"
    );
    assert_eq!(fixture.hits("/b"), 1);
}
