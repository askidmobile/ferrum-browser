//! End-to-end integration tests for `<link rel="preload">` resource preloading,
//! preload cache reuse, CSP/SRI/CORS/media handling, and `load`/`error` events.

use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn inline_imports_at_eof_start_while_an_earlier_stylesheet_is_pending() {
    let (started, pending) = std::sync::mpsc::channel();
    let pending = Mutex::new(pending);
    let server = TestServer::start(move |path, _| {
        match path {
            "/" => return http_response("200 OK", "Content-Type: text/html\r\n", r#"
                <!doctype html>
                <link rel="stylesheet" href="slow.css">
                <script>window.parserRan = true;</script>
                <style>
                    @import url("spaced.css")
                </style>
                <style>@import url("compact.css")</style>
                <script>
                    window.addEventListener("load", () => {
                        const entries = performance.getEntriesByType("resource");
                        const css = name => entries.find(e => e.name.endsWith("/" + name));
                        window.overlap = ["spaced.css", "compact.css"].every(name =>
                            css(name).startTime < css("slow.css").responseEnd);
                    });
                </script>
            "#),
            "/slow.css" => {
                let receiver = pending.lock().unwrap();
                for _ in 0..2 {
                    if receiver.recv_timeout(Duration::from_secs(2)).is_err() {
                        break;
                    }
                }
            }
            "/spaced.css" | "/compact.css" => started.send(()).unwrap(),
            _ => return http_response("404 Not Found", "", ""),
        }
        http_response("200 OK", "Content-Type: text/css\r\n", "body { color: green }")
    });
    let mut page = TestPage::open(&format!("{}/", server.base));
    page.wait_until("window.parserRan && window.overlap", "true", Duration::from_secs(6));
    for path in ["/slow.css", "/spaced.css", "/compact.css"] {
        assert_eq!(server.hits(path), 1, "{path}");
    }
}

struct TestServer {
    base: String,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(serve: impl Fn(&str, &str) -> String + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = stop.clone();
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let hits_srv = hits.clone();
        let serve = Arc::new(serve);

        let handle = thread::spawn(move || {
            let mut clients = Vec::new();
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        conn.set_nonblocking(false).unwrap();
                        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                        let serve = serve.clone();
                        let hits = hits_srv.clone();
                        clients.push(thread::spawn(move || {
                            let mut input = BufReader::new(&conn);
                            let mut req = String::new();
                            let mut length = 0usize;
                            loop {
                                let mut line = String::new();
                                if input.read_line(&mut line).unwrap_or(0) == 0 {
                                    return;
                                }
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    length = v.trim().parse::<usize>().unwrap_or(0);
                                }
                                req.push_str(&line);
                                if line == "\r\n" {
                                    break;
                                }
                            }
                            let mut body = vec![0; length];
                            let _ = input.read_exact(&mut body);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_owned();
                            *hits.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                            let resp = serve(&path, &req);
                            let _ = conn.write_all(resp.as_bytes());
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            for h in clients {
                let _ = h.join();
            }
        });

        Self {
            base,
            stop,
            hits,
            handle: Some(handle),
        }
    }

    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn http_response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

struct TestPage {
    app: BrowserApp,
    window: PlatformWindow,
}

impl TestPage {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 760,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(1000, 760, Some(url));
        Self { app, window }
    }

    fn tick_n(&mut self, n: usize) {
        for _ in 0..n {
            self.app.tick(&mut self.window);
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_until(&mut self, expr: &str, expected: &str, timeout: Duration) {
        let start = Instant::now();
        loop {
            self.app.tick(&mut self.window);
            if let Some(js) = self.app.cur_tab_mut().js.as_mut()
                && let Ok(v) = js.eval_script(expr)
                && js.val_to_string(&v) == expected
            {
                return;
            }
            assert!(
                start.elapsed() < timeout,
                "timed out waiting for `{expr}` == `{expected}`; current = {:?}",
                self.app
                    .cur_tab_mut()
                    .js
                    .as_mut()
                    .and_then(|js| js.eval_script(expr).ok().map(|v| js.val_to_string(&v)))
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, expr: &str) -> String {
        let js = self.app.cur_tab_mut().js.as_mut().unwrap();
        let val = js.eval_script(expr).unwrap();
        js.val_to_string(&val)
    }
}

#[test]
fn preload_style_vkvideo_pattern_applies_css_with_single_fetch() {
    let srv = TestServer::start(|path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><html><head>
            <script>window.__events = [];</script>
            <link id="pl" type="text/css" rel="Preload" as="STYLE"
                onload="window.__events.push('preload:' + event.type + ':' + event.bubbles + ':' + event.cancelable); const el = this.cloneNode(); el.id = 'ss'; el.rel = 'stylesheet'; el.removeAttribute('onload'); el.addEventListener('load', () => window.__events.push('sheet:load')); this.parentNode.insertBefore(el, this);"
                href="/core_spa.css">
            <script>window.__syncLen = window.__events.length;</script>
            </head><body><div id="box">vk</div></body></html>"#,
        ),
        "/core_spa.css" => http_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: no-store\r\n",
            "#box { color: rgb(12, 34, 56); width: 240px; }",
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "missing"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until(
        "window.__events.join(',')",
        "preload:load:false:false,sheet:load",
        Duration::from_secs(5),
    );
    // Preload event must fire asynchronously, not during HTML parsing.
    assert_eq!(page.eval("String(window.__syncLen)"), "0");
    // Styles from the cloned stylesheet must be applied.
    assert_eq!(
        page.eval("getComputedStyle(document.getElementById('box')).color"),
        "rgb(12, 34, 56)"
    );
    assert_eq!(
        page.eval("getComputedStyle(document.getElementById('box')).width"),
        "240px"
    );
    // Only ONE network request for /core_spa.css even with Cache-Control: no-store!
    assert_eq!(srv.hits("/core_spa.css"), 1);
}

#[test]
fn preload_404_and_csp_blocked_fire_error_events() {
    let srv = TestServer::start(|path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: style-src 'self' 'nonce-ok'; connect-src 'self'; script-src 'self' 'unsafe-inline'\r\n",
            r#"<!doctype html><html><head>
            <script>window.__log = [];</script>
            <link rel="preload" as="style" href="/missing.css"
                onload="window.__log.push('404:load')"
                onerror="window.__log.push('404:' + event.type + ':' + event.bubbles + ':' + event.cancelable)">
            <link rel="preload" as="style" href="http://blocked.invalid/evil.css"
                onload="window.__log.push('csp-style:load')"
                onerror="window.__log.push('csp-style:' + event.type)">
            <link rel="preload" as="fetch" href="http://blocked.invalid/api.json"
                onload="window.__log.push('csp-fetch:load')"
                onerror="window.__log.push('csp-fetch:' + event.type)">
            <link rel="preload" as="style" nonce="ok" href="/allowed.css"
                onload="window.__log.push('nonce:load')"
                onerror="window.__log.push('nonce:error')">
            <script>window.__syncCount = window.__log.length;</script>
            </head><body></body></html>"#,
        ),
        "/allowed.css" => http_response("200 OK", "Content-Type: text/css\r\n", "body{}"),
        "/missing.css" => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until("String(window.__log.length)", "4", Duration::from_secs(5));
    // All events (including CSP-blocked errors) must fire asynchronously.
    assert_eq!(page.eval("String(window.__syncCount)"), "0");
    let log = page.eval("window.__log.slice().sort().join('|')");
    assert_eq!(
        log,
        "404:error:false:false|csp-fetch:error|csp-style:error|nonce:load"
    );
    assert_eq!(srv.hits("/missing.css"), 1);
    assert_eq!(srv.hits("/allowed.css"), 1);
}

#[test]
fn preload_invalid_as_empty_href_and_nonmatching_media_skip_fetch_and_events() {
    let srv = TestServer::start(|path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><html><head>
            <script>window.__bad = []; window.__good = 0;</script>
            <link rel="preload" as="invalid-dest" href="/never1.css"
                onload="window.__bad.push('as:load')" onerror="window.__bad.push('as:err')">
            <link rel="preload" as="style" href=""
                onload="window.__bad.push('empty:load')" onerror="window.__bad.push('empty:err')">
            <link rel="preload" as="style"
                onload="window.__bad.push('missing:load')" onerror="window.__bad.push('missing:err')">
            <link rel="preload" as="style" media="(max-width: 100px)" href="/never2.css"
                onload="window.__bad.push('media:load')" onerror="window.__bad.push('media:err')">
            <link rel="preload" as="style" media="(min-width: 500px)" href="/match.css"
                onload="window.__good++">
            </head><body></body></html>"#,
        ),
        "/match.css" => http_response("200 OK", "Content-Type: text/css\r\n", "body{}"),
        _ => http_response("200 OK", "Content-Type: text/css\r\n", "body{}"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until("String(window.__good)", "1", Duration::from_secs(5));
    page.tick_n(10);
    assert_eq!(page.eval("window.__bad.join(',')"), "");
    assert_eq!(srv.hits("/never1.css"), 0);
    assert_eq!(srv.hits("/never2.css"), 0);
    assert_eq!(srv.hits("/match.css"), 1);
}

// WPT loading/preloader-link-media.html: a stylesheet whose media does not
// match is not preloaded while the parser is blocked by a script, so the
// matching sheet starts loading first and the print sheet loads later.
#[test]
fn non_matching_link_media_is_not_preloaded_before_matching_sheet() {
    let start = Instant::now();
    let log: Arc<Mutex<Vec<(String, u128)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_srv = log.clone();
    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html>
<script src="/slow.js"></script>
<link rel="stylesheet" media="print" href="/print.css">
<link rel="stylesheet" href="/non-print.css">
<script>
window.__order = '';
window.addEventListener('load', () => {
    const entries = performance.getEntriesByType('resource');
    const print = entries.find(e => e.name.endsWith('/print.css'));
    const non = entries.find(e => e.name.endsWith('/non-print.css'));
    window.__order = !print ? 'no-print' : !non ? 'no-non'
        : (print.startTime > non.startTime ? 'ok'
            : 'wrong:' + print.startTime + ':' + non.startTime);
});
</script>"#,
        ),
        "/slow.js" => {
            thread::sleep(Duration::from_millis(500));
            log_srv.lock().unwrap().push((path.to_owned(), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: application/javascript\r\n", "")
        }
        "/print.css" | "/non-print.css" => {
            log_srv.lock().unwrap().push((path.to_owned(), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: text/css\r\n", "body{}")
        }
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "missing"),
    });
    let mut page = TestPage::open(&format!("{}/", srv.base));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        page.tick_n(10);
        if page.eval("window.__order") == "ok" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "order={:?} log={:?}",
            page.eval("window.__order"),
            log.lock().unwrap()
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(srv.hits("/print.css"), 1);
    assert_eq!(srv.hits("/non-print.css"), 1);
}

// Non-matching media stylesheet before a blocking script starts loading when
// the parser reaches the link, concurrently with the script (Chrome 159).
#[test]
fn non_matching_link_media_before_blocking_script_loads_concurrently() {
    let start = Instant::now();
    let log: Arc<Mutex<Vec<(String, u128)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_srv = log.clone();
    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html>
<link rel="stylesheet" media="print" href="/print.css"
    onload="window.__printOnload = performance.now(); this.media = 'all'">
<script src="/slow.js"></script>
<script>window.__slowRan = performance.now();</script>
<script>
window.addEventListener('load', () => {
    window.__order = window.__printOnload && window.__slowRan
        ? (window.__printOnload < window.__slowRan ? 'ok'
            : 'late:' + window.__printOnload + ':' + window.__slowRan)
        : 'missing';
});
</script>"#,
        ),
        "/slow.js" => {
            thread::sleep(Duration::from_millis(500));
            log_srv.lock().unwrap().push((path.to_owned(), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: application/javascript\r\n", "")
        }
        "/print.css" => {
            log_srv.lock().unwrap().push((path.to_owned(), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: text/css\r\n", "body{}")
        }
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "missing"),
    });
    let mut page = TestPage::open(&format!("{}/", srv.base));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        page.tick_n(10);
        if page.eval("window.__order") == "ok" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "order={:?} log={:?}",
            page.eval("window.__order"),
            log.lock().unwrap()
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(srv.hits("/print.css"), 1);
    assert_eq!(srv.hits("/slow.js"), 1);
}

// A non-matching stylesheet between two blocking scripts starts once the
// preceding script ran, without waiting for the later script (Chrome 159).
#[test]
fn non_matching_link_media_between_blocking_scripts_waits_only_for_previous() {
    let start = Instant::now();
    let log: Arc<Mutex<Vec<(String, u128)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_srv = log.clone();
    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html>
<script src="/a.js"></script>
<link rel="stylesheet" media="print" href="/mid.css"
    onload="window.__midOnload = performance.now()">
<script src="/b.js"></script>
<script>
window.__afterB = performance.now();
window.addEventListener('load', () => {
    window.__order = window.__midOnload && window.__afterB
        ? (window.__midOnload < window.__afterB ? 'ok'
            : 'late:' + window.__midOnload + ':' + window.__afterB)
        : 'missing';
});
</script>"#,
        ),
        "/a.js" => {
            thread::sleep(Duration::from_millis(250));
            log_srv.lock().unwrap().push((String::from("a:done"), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: application/javascript\r\n", "")
        }
        "/b.js" => {
            thread::sleep(Duration::from_millis(800));
            log_srv.lock().unwrap().push((String::from("b:done"), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: application/javascript\r\n", "")
        }
        "/mid.css" => {
            log_srv.lock().unwrap().push((String::from("mid"), start.elapsed().as_millis()));
            http_response("200 OK", "Content-Type: text/css\r\n", "body{}")
        }
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "missing"),
    });
    let mut page = TestPage::open(&format!("{}/", srv.base));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        page.tick_n(10);
        if page.eval("window.__order") == "ok" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "order={:?} log={:?}",
            page.eval("window.__order"),
            log.lock().unwrap()
        );
        thread::sleep(Duration::from_millis(5));
    }
    let entries = log.lock().unwrap().clone();
    let at = |name: &str| {
        entries
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, ms)| *ms)
            .unwrap_or_else(|| panic!("missing {name} in {entries:?}"))
    };
    let a_done = at("a:done");
    let mid = at("mid");
    let b_done = at("b:done");
    assert!(mid >= a_done, "mid={mid} must start after a.js ({a_done}): {entries:?}");
    assert!(mid < b_done, "mid={mid} must start before b.js ends ({b_done}): {entries:?}");
    assert_eq!(srv.hits("/mid.css"), 1);
}

// Stopping a pending load must drop queued non-matching stylesheets so a
// later tick does not issue new requests or run their link handlers.
#[test]
fn stop_loading_clears_deferred_media_stylesheets() {
    let slow_sent = Arc::new(AtomicBool::new(false));
    let slow_sent_srv = slow_sent.clone();
    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html>
<script src="/slow.js"></script>
<link rel="stylesheet" media="print" href="/print.css" onload="window.__printLoaded = 1">
<script>window.__tailRan = 1</script>"#,
        ),
        "/slow.js" => {
            thread::sleep(Duration::from_millis(400));
            slow_sent_srv.store(true, Ordering::Release);
            http_response("200 OK", "Content-Type: application/javascript\r\n", "")
        }
        "/print.css" => http_response("200 OK", "Content-Type: text/css\r\n", "body{}"),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "missing"),
    });
    let mut page = TestPage::open(&format!("{}/", srv.base));
    let deadline = Instant::now() + Duration::from_secs(5);
    while srv.hits("/slow.js") == 0 {
        page.tick_n(5);
        assert!(Instant::now() < deadline, "slow.js was never requested");
        thread::sleep(Duration::from_millis(2));
    }
    page.app.cur_tab_mut().stop_loading();
    while !slow_sent.load(Ordering::Acquire) {
        page.tick_n(5);
        assert!(Instant::now() < deadline, "slow.js response never finished");
        thread::sleep(Duration::from_millis(2));
    }
    page.tick_n(30);
    assert_eq!(srv.hits("/print.css"), 0, "deferred stylesheet requested after Stop");
    assert_eq!(page.eval("String(window.__printLoaded)"), "undefined");
    assert_eq!(page.eval("String(window.__tailRan)"), "undefined");
}

#[test]
fn preload_dynamic_insertion_mutation_sri_and_dedup() {
    // SHA-256 of `body { margin: 7px; }` is checked dynamically via SRI.
    let sri_css = "#dyn { color: rgb(1, 2, 3); }";
    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><html><head>
            <script>
            window.__done = [];
            window.addEventListener('DOMContentLoaded', () => {
                // 1. Dynamic preload as=style, then mutate rel -> stylesheet on load
                const l = document.createElement('link');
                l.rel = 'preload';
                l.as = 'style';
                l.href = '/dyn.css';
                l.onload = function() {
                    if (this.rel === 'preload') {
                        window.__done.push('dyn-preload');
                        this.rel = 'stylesheet';
                    } else {
                        window.__done.push('dyn-sheet');
                    }
                };
                document.head.appendChild(l);

                // 2. Duplicate preloads for the same (url, as) -> single fetch, both fire load
                for (let i = 0; i < 2; i++) {
                    const d = document.createElement('link');
                    d.rel = 'preload';
                    d.as = 'fetch';
                    d.href = '/dup.json';
                    d.onload = () => window.__done.push('dup:' + i);
                    document.head.appendChild(d);
                }

                // 3. SRI mismatch -> error
                const bad = document.createElement('link');
                bad.rel = 'preload';
                bad.as = 'style';
                bad.integrity = 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=';
                bad.href = '/sri-bad.css';
                bad.onload = () => window.__done.push('sri:load');
                bad.onerror = () => window.__done.push('sri:error');
                document.head.appendChild(bad);

                // 4. Preload script reused by <script src>
                const ps = document.createElement('link');
                ps.rel = 'preload';
                ps.as = 'script';
                ps.href = '/app.js';
                ps.onload = () => {
                    window.__done.push('script-preload');
                    const s = document.createElement('script');
                    s.src = '/app.js';
                    document.head.appendChild(s);
                };
                document.head.appendChild(ps);
            });
            </script>
            </head><body><div id="dyn">hi</div></body></html>"#,
        ),
        "/dyn.css" => http_response("200 OK", "Content-Type: text/css\r\n", sri_css),
        "/dup.json" => http_response("200 OK", "Content-Type: application/json\r\n", "{\"ok\":true}"),
        "/sri-bad.css" => http_response("200 OK", "Content-Type: text/css\r\n", "body { color: red; }"),
        "/app.js" => http_response(
            "200 OK",
            "Content-Type: application/javascript\r\n",
            "window.__done.push('script-ran');",
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until("String(window.__done.length)", "7", Duration::from_secs(5));
    let done = page.eval("window.__done.slice().sort().join('|')");
    assert_eq!(
        done,
        "dup:0|dup:1|dyn-preload|dyn-sheet|script-preload|script-ran|sri:error"
    );
    assert_eq!(
        page.eval("getComputedStyle(document.getElementById('dyn')).color"),
        "rgb(1, 2, 3)"
    );
    assert_eq!(srv.hits("/dyn.css"), 1);
    assert_eq!(srv.hits("/dup.json"), 1);
    assert_eq!(srv.hits("/app.js"), 1);
}

#[test]
fn preload_cors_for_font_and_fetch_and_concurrent_stylesheet_dedup() {
    let cross = TestServer::start(|path, _| match path {
        "/font-ok.woff2" => http_response(
            "200 OK",
            "Content-Type: font/woff2\r\nAccess-Control-Allow-Origin: *\r\n",
            "wOF2",
        ),
        "/font-blocked.woff2" => http_response("200 OK", "Content-Type: font/woff2\r\n", "wOF2"),
        "/fetch-blocked.json" => http_response("200 OK", "Content-Type: application/json\r\n", "{}"),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });
    let cross_base = cross.base.clone();

    let main_srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            &format!(
                r#"<!doctype html><html><head>
                <script>window.__res = [];</script>
                <link rel="preload" as="style" href="/shared.css" onload="window.__res.push('pre:load')">
                <link rel="stylesheet" href="/shared.css" onload="window.__res.push('css:load')">
                <link rel="preload" as="font" href="{cross_base}/font-ok.woff2"
                    onload="window.__res.push('font-ok:load')" onerror="window.__res.push('font-ok:error')">
                <link rel="preload" as="font" href="{cross_base}/font-blocked.woff2"
                    onload="window.__res.push('font-no:load')" onerror="window.__res.push('font-no:error')">
                <link rel="preload" as="fetch" href="{cross_base}/fetch-blocked.json"
                    onload="window.__res.push('fetch-no:load')" onerror="window.__res.push('fetch-no:error')">
                <link id="mut" rel="preload" as="fetch" href="/v1.json"
                    onload="if (this.getAttribute('href') === '/v1.json') {{ window.__res.push('v1:load'); this.setAttribute('href', '/v2.json'); }} else {{ window.__res.push('v2:load'); }}">
                </head><body><div id="t">ok</div></body></html>"#
            ),
        ),
        "/shared.css" => http_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: no-store\r\n",
            "#t { color: rgb(9, 8, 7); }",
        ),
        "/v1.json" => http_response("200 OK", "Content-Type: application/json\r\n", "1"),
        "/v2.json" => http_response("200 OK", "Content-Type: application/json\r\n", "2"),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", main_srv.base));
    page.wait_until("String(window.__res.length)", "7", Duration::from_secs(5));
    let res = page.eval("window.__res.slice().sort().join('|')");
    assert_eq!(
        res,
        "css:load|fetch-no:error|font-no:error|font-ok:load|pre:load|v1:load|v2:load"
    );
    assert_eq!(
        page.eval("getComputedStyle(document.getElementById('t')).color"),
        "rgb(9, 8, 7)"
    );
    // Parser-inserted preload + stylesheet for the same URL must only hit the server once!
    assert_eq!(main_srv.hits("/shared.css"), 1);
    assert_eq!(main_srv.hits("/v1.json"), 1);
    assert_eq!(main_srv.hits("/v2.json"), 1);
}

#[test]
fn preload_does_not_share_response_across_mismatched_cors_or_credentials() {
    // Cross-origin CSS without Access-Control-Allow-Origin:
    // - A no-cors preload succeeds and caches under NoCors.
    // - A stylesheet with crossorigin="anonymous" MUST NOT reuse the NoCors preload;
    //   it must perform its own CORS fetch and fail with `error` because ACAO is missing.
    let cross = TestServer::start(|path, _| match path {
        "/no-acao.css" => http_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: no-store\r\n",
            "#box { color: rgb(255, 0, 0); }",
        ),
        "/acao-star.css" => http_response(
            "200 OK",
            "Content-Type: text/css\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\n",
            "#box2 { color: rgb(0, 128, 0); }",
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });
    let cross_base = cross.base.clone();

    let main_srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            &format!(
                r#"<!doctype html><html><head>
                <script>
                window.__log = [];
                function attachCorsCss() {{
                    window.__log.push('pre1:load');
                    const l = document.createElement('link');
                    l.rel = 'stylesheet';
                    l.crossOrigin = 'anonymous';
                    l.href = '{cross_base}/no-acao.css';
                    l.onload = () => window.__log.push('css1:load');
                    l.onerror = () => window.__log.push('css1:error');
                    document.head.appendChild(l);
                }}
                function attachCredCss() {{
                    window.__log.push('pre2:load');
                    const l = document.createElement('link');
                    l.rel = 'stylesheet';
                    l.crossOrigin = 'use-credentials';
                    l.href = '{cross_base}/acao-star.css';
                    l.onload = () => window.__log.push('css2:load');
                    l.onerror = () => window.__log.push('css2:error');
                    document.head.appendChild(l);
                }}
                </script>
                <link rel="preload" as="style" href="{cross_base}/no-acao.css" onload="attachCorsCss()">
                <link rel="preload" as="style" crossorigin="anonymous" href="{cross_base}/acao-star.css" onload="attachCredCss()">
                </head><body><div id="box">a</div><div id="box2">b</div></body></html>"#
            ),
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", main_srv.base));
    page.wait_until("String(window.__log.length)", "4", Duration::from_secs(5));
    let log = page.eval("window.__log.slice().sort().join('|')");
    assert_eq!(log, "css1:error|css2:error|pre1:load|pre2:load");
    // Both mismatched consumers had to fetch independently instead of reusing the preload.
    assert_eq!(cross.hits("/no-acao.css"), 2);
    assert_eq!(cross.hits("/acao-star.css"), 2);
}

#[test]
fn preload_redirect_with_nonce_is_not_reused_by_nonceless_consumer() {
    // A nonce-authorized preload redirects to a cross-origin stylesheet disallowed
    // by `style-src 'self' 'nonce-allow1'`. A consumer <link rel="stylesheet">
    // without that nonce must NOT reuse the preloaded response and must fail CSP
    // at the redirect destination.
    let cross = TestServer::start(|path, _| match path {
        "/evil.css" => http_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: no-store\r\n",
            "#target { color: rgb(200, 10, 10); }",
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });
    let cross_base = cross.base.clone();

    let main_srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: style-src 'self' 'nonce-allow1'; script-src 'unsafe-inline'\r\n",
            r#"<!doctype html><html><head>
                <script>
                window.__events = [];
                function onPreloadLoad() {
                    window.__events.push('pre:load');
                    const l = document.createElement('link');
                    l.rel = 'stylesheet';
                    l.href = '/redir.css';
                    l.onload = () => window.__events.push('css:load');
                    l.onerror = () => window.__events.push('css:error');
                    document.head.appendChild(l);
                }
                </script>
                <link rel="preload" as="style" nonce="allow1" href="/redir.css" onload="onPreloadLoad()" onerror="window.__events.push('pre:error')">
                </head><body><div id="target">hello</div></body></html>"#,
        ),
        "/redir.css" => http_response(
            "302 Found",
            &format!("Location: {cross_base}/evil.css\r\nCache-Control: no-store\r\n"),
            "",
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", main_srv.base));
    page.wait_until("String(window.__events.length)", "2", Duration::from_secs(5));
    assert_eq!(page.eval("window.__events.join('|')"), "pre:load|css:error");
    assert_ne!(
        page.eval("getComputedStyle(document.getElementById('target')).color"),
        "rgb(200, 10, 10)"
    );
    // The nonceless consumer was blocked at the redirect target before fetching /evil.css a second time.
    assert_eq!(cross.hits("/evil.css"), 1);
}

#[test]
fn preload_bad_integrity_does_not_break_valid_consumer_and_superseded_href_suppresses_stale_event() {
    let script_body = "window.__script_ran = true;";
    let good_sri = "sha256-oh+uRtjnMrV6YGvDSeKLRk5qYnhDOCtwZztwFzuNbjs=";
    let bad_sri = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            &format!(
                r#"<!doctype html><html><head>
                <script>window.__script_ran = false; window.__events = [];</script>
                <link rel="preload" as="script" href="/app.js" integrity="{bad_sri}"
                    onload="window.__events.push('pre:load')" onerror="window.__events.push('pre:error')">
                <script src="/app.js" integrity="{good_sri}" defer></script>
                <link id="swap" rel="preload" as="style" href="/slow-a.css"
                    onload="window.__events.push('swap:' + this.getAttribute('href'))"
                    onerror="window.__events.push('swap-err:' + this.getAttribute('href'))">
                <script>
                // Mutate href while /slow-a.css is still in flight: /slow-a.css completion must NOT fire on #swap.
                document.getElementById('swap').setAttribute('href', '/fast-b.css');
                </script>
                </head><body>ok</body></html>"#
            ),
        ),
        "/app.js" => {
            std::thread::sleep(Duration::from_millis(60));
            http_response(
                "200 OK",
                "Content-Type: application/javascript\r\nCache-Control: no-store\r\n",
                script_body,
            )
        }
        "/slow-a.css" => {
            std::thread::sleep(Duration::from_millis(160));
            http_response(
                "200 OK",
                "Content-Type: text/css\r\nCache-Control: no-store\r\n",
                "body { color: red; }",
            )
        }
        "/fast-b.css" => http_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: no-store\r\n",
            "body { color: green; }",
        ),
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until("String(window.__script_ran)", "true", Duration::from_secs(5));
    // Give /slow-a.css plenty of time to finish and confirm it does NOT fire a duplicate event on #swap.
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        page.app.tick(&mut page.window);
        std::thread::sleep(Duration::from_millis(10));
    }
    let events = page.eval("window.__events.slice().sort().join('|')");
    assert_eq!(events, "pre:error|swap:/fast-b.css");
}

#[test]
fn preload_preserves_per_waiter_integrity_and_does_not_delay_window_load() {
    let payload = "window.__script_ran = true;";
    let exact_sri = "sha256-oh+uRtjnMrV6YGvDSeKLRk5qYnhDOCtwZztwFzuNbjs=";
    let bad_sri = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            &format!(
                r#"<!doctype html><html><head>
                <script>
                window.__log = [];
                window.addEventListener('load', () => window.__log.push('win:load:' + document.readyState));
                </script>
                <!-- Pair 1: good first, bad second -> good gets load, bad gets error -->
                <link rel="preload" as="style" href="/pair1.css" integrity="{exact_sri}"
                    onload="window.__log.push('p1-good:load')" onerror="window.__log.push('p1-good:error')">
                <link rel="preload" as="style" href="/pair1.css" integrity="{bad_sri}"
                    onload="window.__log.push('p1-bad:load')" onerror="window.__log.push('p1-bad:error')">
                <!-- Pair 2: bad first, good second -> bad gets error, good retries & gets load -->
                <link rel="preload" as="style" href="/pair2.css" integrity="{bad_sri}"
                    onload="window.__log.push('p2-bad:load')" onerror="window.__log.push('p2-bad:error')">
                <link rel="preload" as="style" href="/pair2.css" integrity="{exact_sri}"
                    onload="window.__log.push('p2-good:load')" onerror="window.__log.push('p2-good:error')">
                <!-- Slow standalone preload must NOT delay window.onload -->
                <link rel="preload" as="style" href="/very-slow.css"
                    onload="window.__log.push('slow:load')">
                </head><body>ok</body></html>"#
            ),
        ),
        "/pair1.css" | "/pair2.css" => {
            std::thread::sleep(Duration::from_millis(60));
            http_response(
                "200 OK",
                "Content-Type: text/css\r\nCache-Control: no-store\r\n",
                payload,
            )
        }
        "/very-slow.css" => {
            std::thread::sleep(Duration::from_millis(350));
            http_response(
                "200 OK",
                "Content-Type: text/css\r\nCache-Control: no-store\r\n",
                "body {}",
            )
        }
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until("String(window.__log.length)", "6", Duration::from_secs(5));
    let ordered = page.eval("window.__log.join('|')");
    let win_idx = ordered.find("win:load:complete").expect("window.onload must fire");
    let slow_idx = ordered.find("slow:load").expect("slow preload must fire load");
    assert!(
        win_idx < slow_idx,
        "standalone slow preload must not delay window.onload: {ordered}"
    );
    let sorted = page.eval("window.__log.slice().sort().join('|')");
    assert_eq!(
        sorted,
        "p1-bad:error|p1-good:load|p2-bad:error|p2-good:load|slow:load|win:load:complete"
    );
}

#[test]
fn preload_entry_is_consumed_once_and_subsequent_script_fetches_fresh_no_store_response() {
    use std::sync::atomic::AtomicUsize;
    let version = Arc::new(AtomicUsize::new(0));
    let ver_srv = version.clone();
    let srv = TestServer::start(move |path, _| match path {
        "/" => http_response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            r#"<!doctype html><html><head>
            <script>
            window.__versions = [];
            function loadScript(cb) {
                const s = document.createElement('script');
                s.src = '/ver.js';
                s.onload = cb;
                document.head.appendChild(s);
            }
            </script>
            <link rel="preload" as="script" href="/ver.js" onload="loadScript(() => loadScript(() => {}))">
            </head><body>ok</body></html>"#,
        ),
        "/ver.js" => {
            let n = ver_srv.fetch_add(1, Ordering::SeqCst) + 1;
            http_response(
                "200 OK",
                "Content-Type: application/javascript\r\nCache-Control: no-store\r\n",
                &format!("window.__versions.push({n});"),
            )
        }
        _ => http_response("404 Not Found", "Content-Type: text/plain\r\n", "nope"),
    });

    let mut page = TestPage::open(&format!("{}/", srv.base));
    page.wait_until("window.__versions.join(',')", "1,2", Duration::from_secs(5));
    // First script consumed the preload (hit 1); second script fetched fresh version 2 (hit 2).
    assert_eq!(srv.hits("/ver.js"), 2);
}
