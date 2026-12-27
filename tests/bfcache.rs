//! Conservative back/forward page-cache (BFCache) tests.
//!
//! Covers in-process tabs (`BrowserApp::new_isolated`) and worker-thread
//! renderer tabs (`BrowserApp::new_isolated_desktop`, which uses the threaded
//! renderer because process sandbox startup is disabled in this test binary).
//! The Windows production process-per-document renderer does not use this
//! page cache: every document lives in a child process, the host `Tab`
//! rejects that path in eligibility, and cross-document history reloads
//! through the host broker. Address-bar navigation and reload there still
//! cannot dispatch `pagehide` (documented limitation in
//! `src/tab/bfcache.rs`).

use ferrum_browser::app::BrowserApp;
use ferrum_net::{HttpRequest, Url};
use ferrum_platform::{Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PAGE_A: &str = r##"<!doctype html><html><head><title>page-a</title><style>
html,body{margin:0}body{min-height:2200px}
#field{position:absolute;left:0;top:0;width:150px;height:24px}
#box{position:absolute;left:250px;top:0;width:100px;height:100px;background:#123456}
#edit{position:absolute;left:0;top:30px;width:200px;height:30px}
#next{position:absolute;left:400px;top:0}
</style></head><body><input id="field" value="initial"><div id="box"></div>
<a id="next" href="/b">B</a>
<div id="edit" contenteditable="true">abc</div>
<script>
window.pageMarker = 'a';
window.showPersisted = undefined;
window.hidePersisted = undefined;
window.lifeLog = [];
window.changes = [];
document.getElementById('field').addEventListener('change', () => window.changes.push('changed'));
document.getElementById('edit').addEventListener('change', () => window.changes.push('changed'));
function logLife(kind, e) {
  window.lifeLog.push(kind + ':' + e.persisted + ':' + (e instanceof PageTransitionEvent) + ':' + e.isTrusted + ':' + e.bubbles);
  localStorage.setItem('aLife', window.lifeLog.join('|'));
}
window.addEventListener('pageshow', e => {
  window.showPersisted = e.persisted;
  logLife('show', e);
});
window.addEventListener('pagehide', e => {
  window.hidePersisted = e.persisted;
  logLife('hide', e);
});
</script></body></html>"##;

const PAGE_ASHOW: &str = r##"<!doctype html><html><head><title>page-a</title></head><body>
<div id="a">a</div>
<script>
window.addEventListener('pageshow', e => {
  if (e.persisted) document.title = 'page-a-persisted';
  else document.title = 'page-a-ready';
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
  setInterval(() => { window.tickCount++; }, 400);
  setTimeout(() => { window.leakFired = true; fetch('/leak'); }, 600);
});
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
</script></body></html>"##;

const PAGE_POST: &str = r##"<!doctype html><html><head><title>page-post</title></head><body>
<div id="p">post</div>
<script>
window.sessionMark = 'post-fresh';
window.hidePersisted = undefined;
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
</script></body></html>"##;

const PAGE_FULLSCREEN: &str = r##"<!doctype html><html><head><title>page-full</title><style>
html,body{margin:0}#fs{position:absolute;left:0;top:0;width:200px;height:100px;background:#246}
</style></head><body><div id="fs"></div><script>
window.fsState = 'idle';
window.hidePersisted = undefined;
document.getElementById('fs').onclick = () => {
  document.getElementById('fs').requestFullscreen()
    .then(() => { window.fsState = 'full'; })
    .catch(e => { window.fsState = 'err:' + e.name; });
};
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
</script></body></html>"##;

const PAGE_IFRAME_LIFE: &str = r##"<!doctype html><html><head><title>page-iframe</title></head><body>
<iframe id="child" src="/b" style="width:200px;height:100px"></iframe>
<script>
window.lifeLog = [];
function logLife(s) {
  window.lifeLog.push(s);
  localStorage.setItem('lifeShared', (localStorage.getItem('lifeShared') || '') + s + ';');
}
window.addEventListener('pageshow', e => {
  logLife('show:' + e.persisted + ':' + (e instanceof PageTransitionEvent) + ':' + e.isTrusted);
});
window.addEventListener('pagehide', e => {
  logLife('hide:' + e.persisted + ':' + (e instanceof PageTransitionEvent) + ':' + e.isTrusted);
});
</script></body></html>"##;

const PAGE_REFUSE: &str = r##"<!doctype html><html><head><title>page-refuse</title></head><body>
<div id="r">refuse</div>
<script>
window.sessionMark = 'refuse-fresh';
window.hideEvents = [];
window.addEventListener('pagehide', e => {
  window.hideEvents.push(String(e.persisted) + ':' + (e instanceof PageTransitionEvent));
  localStorage.setItem('refuseLog', window.hideEvents.join(','));
  if (e.persisted) {
    localStorage.setItem('refuseFetches', String((Number(localStorage.getItem('refuseFetches')) || 0) + 1));
    fetch('/leak');
  }
});
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
</script></body></html>"##;

const PAGE_FETCH_BUSY: &str = r##"<!doctype html><html><head><title>page-fetchbusy</title></head><body>
<div id="f">fetch</div>
<script>
window.sessionMark = 'fetch-fresh';
window.fetchStarted = true;
fetch('/slow').then(() => { window.fetchDone = true; }).catch(() => {});
</script></body></html>"##;

const PAGE_NAME: &str = r##"<!doctype html><html><head><title>page-name</title></head><body>
<div id="n">name</div>
<script>
var k = location.pathname.indexOf('-b') >= 0 ? '-b' : '-a';
window.name = k === '-b' ? 'B' : 'A';
document.title = 'page-name' + k;
window.sessionMark = 'name' + k;
</script></body></html>"##;

const PAGE_RENAME: &str = r##"<!doctype html><html><head><title>page-rename</title></head><body>
<div id="r">rename</div>
<script>
window.name = 'A-before';
window.addEventListener('pagehide', e => {
  window.name = 'renamed-' + e.persisted;
  localStorage.setItem('renameHideName', window.name);
});
</script></body></html>"##;

const PAGE_RENAME_REFUSE: &str = r##"<!doctype html><html><head><title>page-rename-refuse</title></head><body>
<div id="rr">rename-refuse</div>
<script>
window.name = 'refuse-before';
window.addEventListener('pagehide', e => {
  window.name = 'refuse-' + e.persisted;
  if (e.persisted) fetch('/leak');
});
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
</script></body></html>"##;

const PAGE_IFRAME_COUNT: &str = r##"<!doctype html><html><head><title>page-iframe-count</title></head><body>
<iframe id="child" src="/child-count" style="width:200px;height:100px"></iframe>
<script>
window.addEventListener('pagehide', e => {
  localStorage.setItem('parentHideCount', String((Number(localStorage.getItem('parentHideCount')) || 0) + 1));
  localStorage.setItem('parentHidePersisted', String(e.persisted));
});
window.addEventListener('pageshow', e => {
  localStorage.setItem('parentShowCount', String((Number(localStorage.getItem('parentShowCount')) || 0) + 1));
});
</script></body></html>"##;

const PAGE_CHILD_COUNT: &str = r##"<!doctype html><html><head><title>page-child-count</title></head><body>
<div id="cc">child-count</div>
<script>
window.addEventListener('pagehide', e => {
  localStorage.setItem('childHideCount', String((Number(localStorage.getItem('childHideCount')) || 0) + 1));
  localStorage.setItem('childHidePersisted', String(e.persisted));
});
window.addEventListener('pageshow', e => {
  localStorage.setItem('childShowCount', String((Number(localStorage.getItem('childShowCount')) || 0) + 1));
});
</script></body></html>"##;

const PAGE_ALLOC_HIDE: &str = r##"<!doctype html><html><head><title>page-alloc-hide</title></head><body>
<div id="alloc">alloc</div>
<script>
window.allocHideLog = [];
window.addEventListener('pagehide', e => {
  window.allocHideLog.push(String(e.persisted));
  localStorage.setItem('allocHideLog', window.allocHideLog.join(','));
  if (e.persisted) {
    window.__retainedBuffers = [];
    for (let i = 0; i < 3; i++) {
      window.__retainedBuffers.push(new ArrayBuffer(64 * 1024 * 1024));
    }
  }
});
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
</script></body></html>"##;

const PAGE_IFRAME_INIT: &str = r##"<!doctype html><html><head><title>page-iframe-init</title></head><body>
<iframe id="child" src="/child-init" style="width:200px;height:100px"></iframe>
<script>
function recordInit(phase, persisted) {
  var child = document.getElementById('child');
  try {
    var result = child.contentWindow.init();
    var count = child.contentWindow.__inits;
    localStorage.setItem('iframeInit_' + phase, phase + ':' + persisted + ':' + result + ':' + count);
  } catch (err) {
    localStorage.setItem('iframeInit_' + phase, phase + ':err:' + err.name + ':' + err.message);
  }
}
window.addEventListener('pageshow', function (e) { recordInit('show', e.persisted); });
window.addEventListener('pagehide', function (e) { recordInit('hide', e.persisted); });
</script></body></html>"##;

const PAGE_CHILD_INIT: &str = r##"<!doctype html><html><head><title>child-init</title></head><body>
<div id="child">child</div>
<script>
window.__inits = 0;
window.init = function () {
  window.__inits++;
  return 'init-' + window.__inits;
};
</script></body></html>"##;

const PAGE_PUSH: &str = r##"<!doctype html><html><head><title>page-push</title><style>
html,body{margin:0}body{min-height:2200px}
</style></head><body><div id="p">push</div>
<script>
if (!location.hash) {
  history.replaceState({step:0}, '', '/push');
  history.pushState({step:1}, '', '/push#one');
  history.pushState({step:2}, '', '/push#two');
}
window.sessionMark = 'mark-' + (history.state ? history.state.step : 'none');
window.lifeEvents = [];
window.addEventListener('popstate', e => {
  window.lifeEvents.push('pop:' + (e.state ? e.state.step : 'none') + ':' + location.hash + ':' + history.length);
});
window.addEventListener('hashchange', e => {
  window.lifeEvents.push('hash:' + (e.oldURL.split('#')[1] || '') + '->' + (e.newURL.split('#')[1] || ''));
});
window.addEventListener('pageshow', e => { window.lifeEvents.push('show:' + e.persisted); });
window.addEventListener('pagehide', e => { window.lifeEvents.push('hide:' + e.persisted); });
</script></body></html>"##;

const PAGE_CLOCK: &str = r##"<!doctype html><html><head><title>page-clock</title></head><body>
<div id="c">clock</div>
<script>
window.__clock = () => [performance.timeOrigin + performance.now(), Date.now(), performance.now()];
</script></body></html>"##;

const PAGE_IDB_OPEN: &str = r##"<!doctype html><html><head><title>page-idb-open</title></head><body>
<div id="idb">idb</div>
<script>
window.sessionMark = 'idb-fresh';
window.idbState = 'opening';
window.idbHandle = null;
window.hidePersisted = undefined;
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
const req = indexedDB.open('bfcache_open_db', 1);
req.onupgradeneeded = () => { req.result.createObjectStore('items'); };
req.onsuccess = () => {
  window.idbHandle = req.result;
  window.idbState = 'open';
};
req.onerror = () => { window.idbState = 'error'; };
</script></body></html>"##;

const PAGE_IDB_CLOSED: &str = r##"<!doctype html><html><head><title>page-idb-closed</title></head><body>
<div id="idb">idb-closed</div>
<script>
window.sessionMark = 'idb-closed-fresh';
window.idbState = 'opening';
window.idbHandle = null;
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
const req = indexedDB.open('bfcache_closed_db', 1);
req.onupgradeneeded = () => { req.result.createObjectStore('items'); };
req.onsuccess = () => {
  window.idbHandle = req.result;
  window.idbState = 'open';
  // A closed connection must not block cache admission.
  window.idbHandle.close();
  window.idbState = 'closed';
};
req.onerror = () => { window.idbState = 'error'; };
</script></body></html>"##;

const PAGE_VIEWPORT_SCROLL: &str = r##"<!doctype html><html><head><title>page-viewport-scroll</title><style>
html,body{margin:0}body{min-height:200vh}
</style></head><body><div id="v">viewport-scroll</div>
<script>
window.sessionMark = 'viewport-scroll';
window.addEventListener('pageshow', e => { window.showPersisted = e.persisted; });
window.addEventListener('pagehide', e => { window.hidePersisted = e.persisted; });
</script></body></html>"##;

fn data_url(html: &str) -> String {
    let encoded = ferrum_net::url::percent_encode_query(html).replace('+', "%20");
    format!("data:text/html;charset=utf-8,{encoded}")
}

fn parse_clock(raw: &str) -> Vec<f64> {
    raw.split('|')
        .map(|part| part.parse::<f64>().expect("clock value"))
        .collect()
}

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
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                request.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&request[..pos]).to_ascii_lowercase();
                    for line in head.lines() {
                        if let Some(value) = line.strip_prefix("content-length:") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && request.len() >= end + content_length
                {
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
    let (status, content_type, body, cache_control): (&str, &str, String, &str) = match path.as_str() {
        "/favicon.ico" => ("204 No Content", "text/plain", String::new(), "no-cache"),
        "/a" => ("200 OK", "text/html; charset=utf-8", PAGE_A.to_owned(), "no-cache"),
        "/ashow" => ("200 OK", "text/html; charset=utf-8", PAGE_ASHOW.to_owned(), "no-cache"),
        "/b" => ("200 OK", "text/html; charset=utf-8", PAGE_B.to_owned(), "no-cache"),
        "/c" => (
            "200 OK",
            "text/html; charset=utf-8",
            simple_page("page-c", "c"),
            "no-cache",
        ),
        "/d" => (
            "200 OK",
            "text/html; charset=utf-8",
            simple_page("page-d", "d"),
            "no-cache",
        ),
        "/timer" => ("200 OK", "text/html; charset=utf-8", PAGE_TIMER.to_owned(), "no-cache"),
        "/leak" => ("200 OK", "text/plain; charset=utf-8", "leak".to_owned(), "no-cache"),
        "/slow" => {
            thread::sleep(Duration::from_millis(1200));
            ("200 OK", "text/plain; charset=utf-8", "slow".to_owned(), "no-cache")
        }
        "/post" => ("200 OK", "text/html; charset=utf-8", PAGE_POST.to_owned(), "no-cache"),
        "/nostore" => (
            "200 OK",
            "text/html; charset=utf-8",
            simple_page("page-nostore", "nostore"),
            "no-store",
        ),
        // Repeated `Cache-Control` fields: `header()` sees only the first one,
        // so `no-store` must be found by scanning every field.
        "/nostore-multi" => (
            "200 OK",
            "text/html; charset=utf-8",
            simple_page("page-nostore-multi", "nostore-multi"),
            "private\r\nCache-Control: no-store",
        ),
        "/alloc-hide" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_ALLOC_HIDE.to_owned(),
            "no-cache",
        ),
        "/iframe-init" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_IFRAME_INIT.to_owned(),
            "no-cache",
        ),
        "/child-init" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_CHILD_INIT.to_owned(),
            "no-cache",
        ),
        "/full" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_FULLSCREEN.to_owned(),
            "no-cache",
        ),
        "/iframe" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_IFRAME_LIFE.to_owned(),
            "no-cache",
        ),
        "/refuse" => ("200 OK", "text/html; charset=utf-8", PAGE_REFUSE.to_owned(), "no-cache"),
        "/fetchbusy" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_FETCH_BUSY.to_owned(),
            "no-cache",
        ),
        "/name-a" | "/name-b" => ("200 OK", "text/html; charset=utf-8", PAGE_NAME.to_owned(), "no-cache"),
        "/rename" => ("200 OK", "text/html; charset=utf-8", PAGE_RENAME.to_owned(), "no-cache"),
        "/rename-refuse" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_RENAME_REFUSE.to_owned(),
            "no-cache",
        ),
        "/iframe-count" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_IFRAME_COUNT.to_owned(),
            "no-cache",
        ),
        "/child-count" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_CHILD_COUNT.to_owned(),
            "no-cache",
        ),
        "/push" => ("200 OK", "text/html; charset=utf-8", PAGE_PUSH.to_owned(), "no-cache"),
        "/clock" => ("200 OK", "text/html; charset=utf-8", PAGE_CLOCK.to_owned(), "no-cache"),
        "/idb-open" => ("200 OK", "text/html; charset=utf-8", PAGE_IDB_OPEN.to_owned(), "no-cache"),
        "/idb-closed" => ("200 OK", "text/html; charset=utf-8", PAGE_IDB_CLOSED.to_owned(), "no-cache"),
        "/viewport-scroll" => (
            "200 OK",
            "text/html; charset=utf-8",
            PAGE_VIEWPORT_SCROLL.to_owned(),
            "no-cache",
        ),
        _ => (
            "404 Not Found",
            "text/plain; charset=utf-8",
            "not found".to_owned(),
            "no-store",
        ),
    };
    // Pages are intentionally cacheable: bfcache must not apply to
    // `Cache-Control: no-store` responses (covered by a dedicated test).
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nCache-Control: {cache_control}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

    fn wait_eval(&mut self, expression: &str, expected: &str) {
        let start = Instant::now();
        loop {
            self.tick();
            let has_js = self.app.cur_tab().js.is_some();
            if has_js && self.eval(expression) == expected {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timeout waiting for {expression} == {expected}"
            );
            thread::sleep(Duration::from_millis(2));
        }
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
        self.app.tabs[active].navigate(Url::parse(url).unwrap(), true, &mut self.app.storage);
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

    fn resize_window(&mut self, width: u32, height: u32) {
        self.window = PlatformWindow::new_headless(WindowConfig {
            width,
            height,
            ..Default::default()
        });
        self.app.handle_event(
            WindowEvent::Resized {
                width,
                height,
                dpi_scale: 1.0,
            },
            &mut self.window,
        );
        self.settle();
    }

    fn reload_bypass_cache(&mut self) {
        let active = self.app.active_tab;
        self.app.tabs[active].reload_bypass_cache(&mut self.app.storage);
    }

    fn click_page(&mut self, x: f32, y: f32) {
        let vp = self.app.chrome_layout.webpage_viewport;
        let (x, y) = (vp.x + x, vp.y + y);
        let modifiers = Modifiers::default();
        let button = MouseButton::Left;
        for event in [
            WindowEvent::MouseMove { x, y, modifiers },
            WindowEvent::MouseDown {
                button,
                x,
                y,
                modifiers,
            },
            WindowEvent::MouseUp {
                button,
                x,
                y,
                modifiers,
            },
        ] {
            self.app.handle_event(event, &mut self.window);
        }
        self.tick();
    }

    fn send_post(&mut self, url: &str, body: &str) {
        let mut req = HttpRequest::get(Url::parse(url).unwrap());
        req.method = String::from("POST");
        req.body = Some(body.as_bytes().to_vec());
        let active = self.app.active_tab;
        self.app.tabs[active].send_request(req, true, &mut self.app.storage);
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
    h.settle();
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
    assert_eq!(
        h.eval("window.lifeLog.join('|')"),
        "show:false:true:true:false|hide:true:true:true:false|show:true:true:true:false",
        "pagehide/pageshow must be trusted PageTransitionEvents in cached order"
    );
    assert_eq!(
        h.eval(
            "String(new PageTransitionEvent('pageshow',{persisted:true}).persisted) + '|' + \n             String(new PageTransitionEvent('pageshow',{persisted:true}) instanceof Event) + '|' + \n             String(new PageTransitionEvent('pageshow',{persisted:true}).bubbles)"
        ),
        "true|true|false"
    );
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

/// A trusted in-page link click navigates a cacheable document through the
/// normal path: the outgoing realm gets pagehide(persisted=true), the fresh
/// document gets pageshow(false), and Back restores the parked realm with
/// pageshow(persisted=true).
#[test]
fn trusted_link_click_parks_document_and_back_restores_it() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    // Click the trusted link using its laid-out box instead of a fixed point.
    let (x, y) = {
        let tab = h.app.cur_tab();
        let id = tab.doc().unwrap().get_element_by_id("next").unwrap();
        let r = tab.layout.as_ref().unwrap().node_bounds[&id];
        (r.x + r.width * 0.5, r.y + r.height * 0.5)
    };
    h.click_page(x, y);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(fixture.hits("/a"), 1);
    assert_eq!(fixture.hits("/b"), 1);
    assert_eq!(
        h.eval("String(localStorage.getItem('aLife'))"),
        "show:false:true:true:false|hide:true:true:true:false",
        "trusted link click must park the page with pagehide(persisted=true)"
    );

    h.back();
    h.wait_title("page-a");
    h.settle();
    assert_eq!(
        fixture.hits("/a"),
        1,
        "Back must restore from the page cache"
    );
    assert_eq!(
        h.eval("String(window.lifeLog.join('|'))"),
        "show:false:true:true:false|hide:true:true:true:false|show:true:true:true:false"
    );
    assert_eq!(
        h.eval("String(window.showPersisted) + '|' + String(window.hidePersisted)"),
        "true|true"
    );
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
    let until = Instant::now() + Duration::from_millis(950);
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
    assert_eq!(
        h.eval("window.lifeLog.join('|')"),
        "show:false:true:true:false",
        "a fresh non-cached document gets pageshow(persisted=false) and no pagehide until leaving"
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

/// Multi-level history restores several parked entries; beyond the two-page
/// limit the oldest parked (FIFO) snapshot is evicted and its history step
/// reloads over the network.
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

    for (url, title, mark) in [(&url_b, "page-b", "B"), (&url_c, "page-c", "C")] {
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
    // oldest parked entry and gets evicted before C is admitted.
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
    assert_eq!(
        fixture.hits("/a"),
        2,
        "second tab must load its own document"
    );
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
    // The initial pageshow(false) sets the title once the renderer finished
    // parsing and load events; this replaces fixed wall-clock sleeps.
    h.pump_until(|app| app.cur_tab().title == "page-a-ready" && !app.cur_tab().is_loading());
    h.settle();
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
    h.pump_until(|app| app.cur_tab().title == "page-a-persisted" && !app.cur_tab().is_loading());
    assert_eq!(
        fixture.hits("/ashow"),
        1,
        "threaded renderer must restore the cached page without a new request"
    );
    assert_eq!(fixture.hits("/b"), 1);
}

#[test]
fn fullscreen_document_is_not_cached_and_does_not_auto_enter_on_back() {
    let fixture = Fixture::start();
    let url_full = format!("{}/full", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_full);
    h.wait_title("page-full");
    h.settle();
    h.click_page(50., 50.);
    h.pump_until(|app| app.is_fullscreen());
    h.settle();
    assert_eq!(h.eval("String(window.fsState)"), "full");
    assert_eq!(
        h.eval("String(document.fullscreenElement && document.fullscreenElement.id)"),
        "fs"
    );
    assert_eq!(fixture.hits("/full"), 1);

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.pump_until(|app| !app.is_fullscreen());
    assert_eq!(fixture.hits("/full"), 1);

    h.back();
    h.wait_title("page-full");
    h.settle();
    assert!(
        !h.app.is_fullscreen(),
        "Back must not auto-enter fullscreen"
    );
    assert_eq!(h.eval("String(document.fullscreenElement)"), "null");
    assert_eq!(
        fixture.hits("/full"),
        2,
        "a document active in fullscreen must not be admitted to the page cache"
    );
}

#[test]
fn window_name_follows_browsing_context_after_restore() {
    let fixture = Fixture::start();
    let url_a = format!("{}/name-a", fixture.base);
    let url_b = format!("{}/name-b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-name-a");
    h.settle();
    assert_eq!(h.eval("window.name"), "A");
    h.navigate(&url_b);
    h.wait_title("page-name-b");
    h.settle();
    assert_eq!(h.eval("window.name"), "B");

    h.back();
    h.wait_title("page-name-a");
    h.settle();
    assert_eq!(
        h.eval("window.name"),
        "B",
        "window.name is browsing-context state: Back keeps the name written by page B"
    );
    assert_eq!(h.eval("String(window.sessionMark)"), "name-a");
}

#[test]
fn pagehide_renames_window_name_for_next_document_and_restore() {
    let fixture = Fixture::start();
    let url_rename = format!("{}/rename", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_rename);
    h.wait_title("page-rename");
    h.settle();
    assert_eq!(h.eval("window.name"), "A-before");
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('renameHideName'))"),
        "renamed-true",
        "pagehide listener must run before the snapshot is taken"
    );
    assert_eq!(
        h.eval("window.name"),
        "renamed-true",
        "the next document must initialize window.name from the name written in pagehide"
    );
    h.back();
    h.wait_title("page-rename");
    h.settle();
    assert_eq!(
        h.eval("window.name"),
        "renamed-true",
        "restoring the cached document must not overwrite window.name with the stale pre-pagehide value"
    );
    assert_eq!(fixture.hits("/rename"), 1, "restore must be local");
    assert_eq!(fixture.hits("/b"), 1);
}

#[test]
fn refused_park_captures_window_name_from_fallback_pagehide() {
    let fixture = Fixture::start();
    let url_refuse = format!("{}/rename-refuse", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_refuse);
    h.wait_title("page-rename-refuse");
    h.settle();
    assert_eq!(h.eval("window.name"), "refuse-before");
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.eval("window.name"),
        "refuse-false",
        "the fallback pagehide(false) after a refused admission must update the next document's window.name"
    );
    assert_eq!(fixture.hits("/rename-refuse"), 1);
}

#[test]
fn page_cache_byte_estimate_includes_buffer_backing_stores() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    let before = h.app.cur_tab().bfcache_estimated_bytes();
    h.eval(
        "window.__buf = new ArrayBuffer(8 * 1024 * 1024); \
         window.__view = new Uint8Array(window.__buf); \
         window.__view[0] = 7;",
    );
    h.settle();
    let after = h.app.cur_tab().bfcache_estimated_bytes();
    assert!(
        after >= before.saturating_add(8 * 1024 * 1024),
        "ArrayBuffer/typed-array backing store must count toward the snapshot budget: before={before} after={after}"
    );
}

#[test]
fn reload_starts_new_document_group_with_pushstate_siblings() {
    let fixture = Fixture::start();
    let url_push = format!("{}/push", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_push);
    h.wait_title("page-push");
    h.settle();
    assert_eq!(h.eval("String(window.sessionMark)"), "mark-2");
    assert_eq!(h.eval("String(location.hash)"), "#two");
    assert_eq!(h.eval("String(history.length)"), "3");

    h.reload();
    h.pump_until(|app| {
        fixture.hits("/push") == 2
            && app.cur_tab().title == "page-push"
            && !app.cur_tab().is_loading()
    });
    h.settle();
    assert_eq!(h.eval("String(window.sessionMark)"), "mark-2");
    assert_eq!(h.eval("String(history.state.step)"), "2");
    assert_eq!(h.eval("String(history.length)"), "3");
    h.eval("window.sessionMark='mark-reloaded';");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(fixture.hits("/push"), 2);
    h.back();
    h.wait_title("page-push");
    h.settle();
    assert_eq!(
        fixture.hits("/push"),
        2,
        "the reloaded document is cached under its own new document group"
    );
    assert_eq!(h.eval("String(window.sessionMark)"), "mark-reloaded");
    assert_eq!(h.eval("String(history.state.step)"), "2");
    assert_eq!(h.eval("String(location.hash)"), "#two");

    h.back();
    h.wait_title("page-push");
    h.settle();
    assert_eq!(
        fixture.hits("/push"),
        3,
        "reload must move the entry to a new document group so sibling pushState entries are cross-document"
    );
    assert_eq!(h.eval("String(location.hash)"), "#one");
    assert_eq!(h.eval("String(history.state.step)"), "1");
    assert_eq!(h.eval("String(window.sessionMark)"), "mark-1");
}

#[test]
fn sibling_pushstate_restore_fires_pageshow_before_popstate_hashchange() {
    let fixture = Fixture::start();
    let url_push = format!("{}/push", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_push);
    h.wait_title("page-push");
    h.settle();
    h.eval("window.lifeEvents=[]; window.sessionMark='kept';");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.eval("history.go(-2);");
    h.wait_title("page-push");
    h.settle();
    assert_eq!(
        fixture.hits("/push"),
        1,
        "cached sibling pushState restore must be local"
    );
    assert_eq!(
        h.eval("window.lifeEvents.join('|')"),
        "hide:true|show:true|pop:1:#one:4|hash:two->one",
        "pageshow must precede sibling-history popstate/hashchange events"
    );
    assert_eq!(h.eval("String(location.hash)"), "#one");
    assert_eq!(h.eval("String(history.state.step)"), "1");
    assert_eq!(h.eval("String(history.length)"), "4");
    assert_eq!(h.eval("String(window.sessionMark)"), "kept");
}

#[test]
fn post_document_is_not_cached_on_back() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_post = format!("{}/post", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.send_post(&url_post, "x=1");
    h.wait_title("page-post");
    h.settle();
    assert_eq!(fixture.hits("/post"), 1);
    h.eval("window.sessionMark='post-changed';");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(fixture.hits("/post"), 1);
    h.back();
    h.wait_title("page-post");
    h.settle();
    assert_eq!(
        fixture.hits("/post"),
        2,
        "a POST document must not be page-cached; Back reloads it over GET"
    );
    assert_eq!(h.eval("String(window.sessionMark)"), "post-fresh");
    assert_eq!(fixture.hits("/post"), 2);
}

#[test]
fn no_store_document_is_not_cached_on_back() {
    let fixture = Fixture::start();
    let url_nostore = format!("{}/nostore", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_nostore);
    h.wait_title("page-nostore");
    h.settle();
    assert_eq!(fixture.hits("/nostore"), 1);
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(fixture.hits("/nostore"), 1);
    h.back();
    h.wait_title("page-nostore");
    h.settle();
    assert_eq!(
        fixture.hits("/nostore"),
        2,
        "a Cache-Control: no-store document must not be page-cached; Back reloads it"
    );
    assert_eq!(fixture.hits("/nostore"), 2);
}

#[test]
fn repeated_cache_control_no_store_field_blocks_page_cache() {
    let fixture = Fixture::start();
    let url_nostore = format!("{}/nostore-multi", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_nostore);
    h.wait_title("page-nostore-multi");
    h.settle();
    assert_eq!(fixture.hits("/nostore-multi"), 1);
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "only page-b may be parked; the repeated no-store field forbids caching page-nostore-multi"
    );
    h.back();
    h.wait_title("page-nostore-multi");
    h.settle();
    assert_eq!(
        fixture.hits("/nostore-multi"),
        2,
        "a repeated Cache-Control: no-store field must block page-cache admission; Back reloads the document"
    );
}

#[test]
fn pagehide_allocations_above_budget_refuse_page_cache() {
    let fixture = Fixture::start();
    let url_alloc = format!("{}/alloc-hide", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_alloc);
    h.wait_title("page-alloc-hide");
    h.settle();
    assert_eq!(h.app.cur_tab().bfcache_page_count(), 0);
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('allocHideLog'))"),
        "true,false",
        "a page whose pagehide persisted allocation exceeds the budget must be refused with pagehide(false)"
    );
    assert_eq!(fixture.hits("/alloc-hide"), 1);
    h.back();
    h.wait_title("page-alloc-hide");
    h.settle();
    assert_eq!(
        fixture.hits("/alloc-hide"),
        2,
        "a pagehide handler that retains more than the 192 MiB cache budget must not be page-cached; Back reloads the page"
    );
}

#[test]
fn lifecycle_handlers_call_same_origin_iframe_functions() {
    let fixture = Fixture::start();
    let url_init = format!("{}/iframe-init", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_init);
    h.wait_title("page-iframe-init");
    h.pump_until(|app| {
        app.cur_tab()
            .embedded_tabs()
            .any(|tab| tab.title == "child-init" && !tab.is_loading())
    });
    h.settle();
    h.pump_until(|app| app.cur_tab().embedded_tabs().count() == 1);
    assert_eq!(
        h.eval("String(localStorage.getItem('iframeInit_show'))"),
        "show:false:init-1:1",
        "the initial pageshow handler must reach the live child runtime function"
    );
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('iframeInit_hide'))"),
        "hide:false:init-2:2",
        "the pagehide handler must reach the live child runtime function"
    );
    h.back();
    h.wait_title("page-iframe-init");
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('iframeInit_show'))"),
        "show:false:init-1:1",
        "the reloaded document's pageshow handler must reach the new live child runtime function"
    );
    assert_eq!(fixture.hits("/iframe-init"), 2);
}

#[test]
fn data_and_about_schemes_are_never_parked() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);

    // data: navigation: data itself is not cached, the http page leaving it is.
    let data_page = data_url("<!doctype html><title>page-data</title>");
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.eval("window.sessionMark='kept-a';");
    h.settle();
    h.navigate(&data_page);
    h.wait_title("page-data");
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.back();
    h.wait_title("page-data");
    h.settle();
    h.back();
    h.wait_title("page-a");
    h.settle();
    assert_eq!(
        h.eval("String(window.sessionMark)"),
        "kept-a",
        "http pages around a data: document may still use the cache"
    );
    drop(h);

    // about:blank is opaque and never cached.
    let mut h = Harness::open("about:blank");
    h.settle();
    h.navigate(&url_a);
    h.wait_title("page-a");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "about:blank must not be parked"
    );
    drop(h);

    // about:* internal page is never cached; the http page before it is.
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.navigate("about:home");
    h.pump_until(|app| app.cur_tab().doc().is_some() && !app.cur_tab().is_loading());
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        1,
        "only page-a may be cached; about:* must not be parked"
    );
    drop(h);
}

#[test]
fn view_source_and_javascript_are_never_parked() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let url_c = format!("{}/c", fixture.base);

    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.navigate(&format!("view-source:{url_b}"));
    h.pump_until(|app| fixture.hits("/b") == 1 && !app.cur_tab().is_loading());
    h.navigate(&url_c);
    h.wait_title("page-c");
    h.back();
    h.pump_until(|app| fixture.hits("/b") == 2 && !app.cur_tab().is_loading());
    drop(h);

    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    let initial_gen = h.app.cur_tab().nav_generation;
    h.eval("window.sessionMark='js-base';");
    h.navigate("javascript:window.sessionMark=42");
    h.settle();
    assert_eq!(h.eval("String(window.sessionMark)"), "42");
    assert_eq!(h.app.cur_tab().nav_generation, initial_gen);
}

#[test]
fn in_flight_fetch_blocks_page_cache() {
    let fixture = Fixture::start();
    let url_busy = format!("{}/fetchbusy", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_busy);
    h.wait_title("page-fetchbusy");
    h.pump_until(|app| {
        fixture.hits("/slow") == 1
            && app
                .cur_tab()
                .js
                .as_ref()
                .is_some_and(|js| js.has_pending_requests())
    });
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "a document with in-flight fetch must not be parked"
    );
    h.back();
    h.wait_title("page-fetchbusy");
    h.settle();
    assert_eq!(fixture.hits("/fetchbusy"), 2);
    assert_eq!(h.eval("String(window.sessionMark)"), "fetch-fresh");
}

#[test]
fn iframe_document_is_not_cached_and_normal_lifecycle_is_not_persisted() {
    let fixture = Fixture::start();
    let url_iframe = format!("{}/iframe", fixture.base);
    let url_a = format!("{}/a", fixture.base);
    let mut h = Harness::open(&url_iframe);
    h.wait_title("page-iframe");
    h.settle();
    h.navigate(&url_a);
    h.wait_title("page-a");
    h.settle();
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "a document with child frames must not be parked"
    );
    assert_eq!(
        h.eval("String(localStorage.getItem('lifeShared'))"),
        "show:false:true:true;hide:false:true:true;",
        "a non-cached document gets trusted pageshow(false) and pagehide(false)"
    );
    h.back();
    h.wait_title("page-iframe");
    h.settle();
    assert_eq!(fixture.hits("/iframe"), 2);
}

#[test]
fn iframe_child_documents_receive_pagehide_once() {
    let fixture = Fixture::start();
    let url_count = format!("{}/iframe-count", fixture.base);
    let url_a = format!("{}/a", fixture.base);
    let mut h = Harness::open(&url_count);
    h.wait_title("page-iframe-count");
    h.pump_until(|app| {
        app.cur_tab()
            .embedded_tabs()
            .any(|tab| tab.title == "page-child-count" && !tab.is_loading())
    });
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('childHideCount'))"),
        "null",
        "child iframe must not receive pagehide before navigation"
    );
    h.navigate(&url_a);
    h.wait_title("page-a");
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('parentHideCount'))"),
        "1",
        "the parent document must receive pagehide exactly once"
    );
    assert_eq!(
        h.eval("String(localStorage.getItem('parentHidePersisted'))"),
        "false"
    );
    assert_eq!(
        h.eval("String(localStorage.getItem('childHideCount'))"),
        "1",
        "a same-origin iframe child document must receive pagehide exactly once"
    );
    assert_eq!(
        h.eval("String(localStorage.getItem('childHidePersisted'))"),
        "false",
        "a non-cached iframe child gets pagehide with persisted=false"
    );
    assert_eq!(fixture.hits("/iframe-count"), 1);
    assert_eq!(fixture.hits("/child-count"), 1);
}

#[test]
fn pagehide_handler_that_adds_fetch_prevents_cache_and_reports_false() {
    let fixture = Fixture::start();
    let url_refuse = format!("{}/refuse", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_refuse);
    h.wait_title("page-refuse");
    h.settle();
    h.eval("window.sessionMark='refuse-changed';");
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.eval("String(localStorage.getItem('refuseLog'))"),
        "true:true,false:true",
        "refused admission must explicitly notify the page with pagehide(false)"
    );
    h.back();
    h.wait_title("page-refuse");
    h.settle();
    assert_eq!(fixture.hits("/refuse"), 2);
    assert_eq!(h.eval("String(window.sessionMark)"), "refuse-fresh");
    assert_eq!(
        h.eval("String(localStorage.getItem('refuseFetches'))"),
        "1",
        "only the persisted=true pagehide may start the fetch; the refusal notification must not"
    );
}

#[test]
fn page_cache_freezes_performance_clock_and_keeps_wall_time_consistent() {
    let fixture = Fixture::start();
    let url_clock = format!("{}/clock", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_clock);
    h.wait_title("page-clock");
    h.settle();
    let before = parse_clock(&h.eval("window.__clock().join('|')"));
    h.navigate(&url_b);
    h.wait_title("page-b");
    let until = Instant::now() + Duration::from_millis(350);
    while Instant::now() < until {
        h.tick();
        thread::sleep(Duration::from_millis(3));
    }
    h.back();
    h.wait_title("page-clock");
    let after = parse_clock(&h.eval("window.__clock().join('|')"));
    assert!(
        after[1] - before[1] >= 250.0,
        "wall clock must advance while parked: {before:?} -> {after:?}"
    );
    assert!(
        (after[2] - before[2]).abs() < 250.0,
        "performance.now must stay frozen while parked: {} -> {}",
        before[2],
        after[2]
    );
    let before_skew = before[1] - before[0];
    let after_skew = after[1] - after[0];
    assert!(
        (after_skew - before_skew).abs() < 150.0,
        "timeOrigin + performance.now must keep tracking Date.now: {before_skew} -> {after_skew}"
    );
}

#[test]
fn edited_field_survives_restore_and_composition_blocks_cache() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    // Trusted click focuses the input; typing marks edited_field.
    h.click_page(30., 12.);
    h.settle();
    assert_eq!(
        h.eval("String(document.activeElement && document.activeElement.id)"),
        "field"
    );
    let active = h.app.active_tab;
    assert!(h.app.tabs[active].handle_char_input('X'));
    h.settle();
    assert!(
        h.eval("document.getElementById('field').value")
            .contains('X')
    );

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.back();
    h.wait_title("page-a");
    h.settle();
    assert_eq!(
        h.eval("String(document.activeElement && document.activeElement.id)"),
        "field"
    );
    let active = h.app.active_tab;
    assert!(h.app.tabs[active].handle_char_input('Y'));
    h.click_page(500., 500.);
    h.settle();
    assert!(
        h.eval("window.changes.join(',')").contains("changed"),
        "edited_field restore must keep blur change notification"
    );

    // Start an IME composition on the contenteditable and navigate away:
    // the page must not be parked.
    h.click_page(30., 32.);
    h.settle();
    assert_eq!(
        h.eval("String(document.activeElement && document.activeElement.id)"),
        "edit"
    );
    assert!(h.app.tabs[h.app.active_tab].composition_start("x"));
    h.settle();
    let hits = fixture.hits("/a");
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "active IME composition must block cache admission"
    );
    h.back();
    h.wait_title("page-a");
    h.settle();
    assert_eq!(fixture.hits("/a"), hits + 1);
    assert_eq!(h.eval("String(window.sessionMark)"), "undefined");
}

#[test]
fn cached_page_gets_resize_event_after_viewport_change() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.eval("window.resizeCount=0; window.addEventListener('resize', ()=>window.resizeCount++);");
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    h.window = PlatformWindow::new_headless(WindowConfig {
        width: 820,
        height: 640,
        ..Default::default()
    });
    h.app.handle_event(
        WindowEvent::Resized {
            width: 820,
            height: 640,
            dpi_scale: 1.0,
        },
        &mut h.window,
    );
    h.settle();
    let resized_width = h.app.cur_tab().viewport_w;
    assert!(
        resized_width < 900.0,
        "resize did not reach active tab: {resized_width}"
    );
    h.back();
    h.wait_title("page-a");
    h.settle();
    assert!(
        h.eval("String(window.resizeCount)") != "0",
        "restored page must get a DOM resize event matching normal setters"
    );
}

#[test]
fn thread_renderer_reload_and_bypass_clear_whole_cache() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let url_c = format!("{}/c", fixture.base);
    let mut h = Harness::open_desktop(&url_a);
    h.pump_until(|app| app.cur_tab().title == "page-a" && !app.cur_tab().is_loading());
    h.settle();
    h.navigate(&url_b);
    h.pump_until(|app| {
        app.cur_tab().title == "page-b"
            && !app.cur_tab().is_loading()
            && app.cur_tab().can_go_back()
    });
    h.settle();
    h.navigate(&url_c);
    h.pump_until(|app| app.cur_tab().title == "page-c" && !app.cur_tab().is_loading());
    h.settle();
    assert_eq!(fixture.hits("/a"), 1);
    assert_eq!(fixture.hits("/b"), 1);
    assert_eq!(fixture.hits("/c"), 1);

    // Back restores B from cache, then reload must clear both A and C snapshots.
    h.back();
    h.pump_until(|app| app.cur_tab().title == "page-b" && !app.cur_tab().is_loading());
    h.settle();
    assert_eq!(fixture.hits("/b"), 1);
    h.reload();
    h.pump_until(|app| {
        fixture.hits("/b") == 2
            && app.cur_tab().title == "page-b"
            && !app.cur_tab().is_loading()
            && app.cur_tab().can_go_back()
    });
    h.settle();
    h.back();
    h.pump_until(|app| {
        fixture.hits("/a") == 2 && app.cur_tab().title == "page-a" && !app.cur_tab().is_loading()
    });
    h.settle();
    assert_eq!(
        fixture.hits("/a"),
        2,
        "reload must clear sibling snapshots in renderer cache"
    );

    h.reload_bypass_cache();
    h.pump_until(|app| {
        fixture.hits("/a") == 3
            && app.cur_tab().title == "page-a"
            && !app.cur_tab().is_loading()
            && app.cur_tab().can_go_forward()
    });
    h.settle();
    h.settle();
    h.forward();
    h.pump_until(|app| {
        fixture.hits("/b") == 3 && app.cur_tab().title == "page-b" && !app.cur_tab().is_loading()
    });
    assert_eq!(
        fixture.hits("/b"),
        3,
        "bypass reload must also clear renderer cache"
    );
}

#[test]
fn queued_timeline_observer_work_blocks_cache() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.eval(
        "window.__po = new PerformanceObserver(() => {}); \
         window.__po.observe({entryTypes:['mark']}); \
         performance.mark('queued');",
    );
    h.navigate(&url_b);
    h.wait_title("page-b");
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "queued PerformanceObserver delivery must block cache admission"
    );
    h.back();
    h.wait_title("page-a");
    h.settle();
    assert_eq!(fixture.hits("/a"), 2);
}

#[test]
fn js_enabled_toggle_while_parked_refuses_restore() {
    let fixture = Fixture::start();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_a);
    h.wait_title("page-a");
    h.settle();
    h.eval("window.sessionMark='enabled';");
    h.settle();
    h.navigate(&url_b);
    h.wait_title("page-b");
    let active = h.app.active_tab;
    h.app.tabs[active].js_enabled = false;
    h.settle();
    h.back();
    h.wait_title("page-a");
    h.settle();
    assert_eq!(
        fixture.hits("/a"),
        2,
        "a snapshot created with scripting enabled must not be restored after js_enabled was toggled"
    );
}

#[test]
fn manual_scroll_restoration_is_respected_after_restore() {
    let fixture = Fixture::start();
    let url_push = format!("{}/push", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_push);
    h.wait_title("page-push");
    h.settle();
    h.scroll_by(300.0);
    assert!(
        h.app.cur_tab().scroll_y > 100.0,
        "fixture page did not scroll"
    );
    h.eval("history.scrollRestoration = 'manual'; window.manual = history.scrollRestoration;");
    h.settle();
    let snapshot_scroll = h.app.cur_tab().scroll_y;
    h.eval("window.sessionMark='manual-kept';");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.eval("history.go(-2);");
    h.wait_title("page-push");
    h.settle();
    assert_eq!(h.eval("String(window.manual)"), "manual");
    assert_eq!(h.eval("String(window.sessionMark)"), "manual-kept");
    assert_eq!(h.eval("String(location.hash)"), "#one");
    // The sibling history entry #one was saved at scroll 0; the snapshot was
    // parked at `snapshot_scroll`. With manual restoration the engine must
    // neither apply the entry's saved 0 nor override with the parked value.
    let restored = h.app.cur_tab().scroll_y;
    assert!(
        (restored - snapshot_scroll).abs() < 2.0,
        "manual scrollRestoration must keep the parked scroll {snapshot_scroll}, got {restored}"
    );
    h.settle();
    assert_eq!(h.eval("String(window.sessionMark)"), "manual-kept");
}

/// A live open `IDBDatabase` connection keeps the page out of the page cache:
/// parking it would freeze polling and stall a same-origin upgrade/delete in
/// the broker. Back must therefore reload the page over the network.
#[test]
fn open_indexeddb_connection_blocks_bfcache_admission() {
    let fixture = Fixture::start();
    let url_idb = format!("{}/idb-open", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_idb);
    h.wait_title("page-idb-open");
    h.wait_eval("window.idbState", "open");
    h.wait_eval("document.readyState", "complete");
    h.settle();
    h.eval("window.sessionMark='idb-mutated';");
    h.settle();
    assert_eq!(fixture.hits("/idb-open"), 1);

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        0,
        "an idle open IndexedDB connection must block cache admission"
    );
    assert_eq!(fixture.hits("/idb-open"), 1);

    h.back();
    h.wait_title("page-idb-open");
    h.settle();
    assert_eq!(
        fixture.hits("/idb-open"),
        2,
        "a page with an open IndexedDB connection must reload over the network on Back"
    );
    assert_eq!(h.eval("String(window.sessionMark)"), "idb-fresh");
}

#[test]
fn closed_indexeddb_connection_allows_bfcache_admission() {
    let fixture = Fixture::start();
    let url_idb = format!("{}/idb-closed", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_idb);
    h.wait_title("page-idb-closed");
    h.wait_eval("window.idbState", "closed");
    h.wait_eval("document.readyState", "complete");
    h.settle();
    h.eval("window.sessionMark='idb-closed-kept';");
    h.settle();

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(
        h.app.cur_tab().bfcache_page_count(),
        1,
        "a page whose IndexedDB connection was closed with db.close() must stay cacheable"
    );
    assert_eq!(fixture.hits("/idb-closed"), 1);

    h.back();
    h.wait_title("page-idb-closed");
    h.settle();
    assert_eq!(fixture.hits("/idb-closed"), 1);
    assert_eq!(h.eval("String(window.sessionMark)"), "idb-closed-kept");
}

/// With `min-height: 200vh`, doubling the viewport height while the page is
/// parked leaves the saved scroll offset valid after relayout. Back must
/// restore the original `scrollY`, not clamp it to zero against the stale
/// snapshot layout.
#[test]
fn restore_after_viewport_growth_keeps_saved_scroll() {
    let fixture = Fixture::start();
    let url_scroll = format!("{}/viewport-scroll", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let mut h = Harness::open(&url_scroll);
    h.wait_title("page-viewport-scroll");
    h.settle();
    let vp_h_before = h.app.cur_tab().viewport_h;
    h.scroll_by(90.0);
    let saved_scroll = h.app.cur_tab().scroll_y;
    assert!(
        saved_scroll > 30.0,
        "fixture page did not scroll: {saved_scroll}"
    );
    assert!(saved_scroll < vp_h_before * 0.8, "saved scroll should stay well inside the parked layout: saved={saved_scroll} vp_h={vp_h_before}");

    h.navigate(&url_b);
    h.wait_title("page-b");
    h.settle();
    assert_eq!(h.app.cur_tab().bfcache_page_count(), 1);

    let win_w = 1000;
    let win_h = h.window.size().1 + vp_h_before.round() as u32;
    h.resize_window(win_w, win_h);
    let vp_h_after = h.app.cur_tab().viewport_h;
    assert!(
        vp_h_after > vp_h_before * 1.5,
        "viewport must grow while the page is parked: before={vp_h_before} after={vp_h_after}"
    );

    h.back();
    h.wait_title("page-viewport-scroll");
    h.settle();
    assert_eq!(fixture.hits("/viewport-scroll"), 1);
    let restored = h.app.cur_tab().scroll_y;
    assert!(
        (restored - saved_scroll).abs() < 2.0,
        "restored scroll {restored} must keep the saved offset {saved_scroll} after viewport growth (vp_before={vp_h_before} vp_after={vp_h_after})"
    );
}
