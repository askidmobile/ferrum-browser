//! End-to-end integration tests for WHATWG dynamic `<script async=false>` insertion-ordered
//! execution and 5-argument `window.onerror` (`OnErrorEventHandler`).
mod common;

use ferrum_browser::app::BrowserApp;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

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
fn dynamic_ordered_scripts_execute_in_insertion_order_despite_out_of_order_network() {
    let later_served = Arc::new(AtomicUsize::new(0));
    let later_served_srv = later_served.clone();

    let html = r#"<!doctype html><html><head><script>
        window.__order = [];
        window.__deps = [];
        document.addEventListener('DOMContentLoaded', () => window.__order.push('DCL'));
        window.addEventListener('load', () => window.__order.push('winLoad'));
        const names = ['s1', 's2', 's3', 's4'];
        for (const name of names) {
            const s = document.createElement('script');
            s.async = false;
            s.defer = false;
            s.src = '/' + name + '.js';
            s.onload = () => window.__order.push('load:' + name);
            s.onerror = () => window.__order.push('error:' + name);
            document.head.appendChild(s);
        }
    </script></head><body></body></html>"#;

    // 1 HTML + 1 favicon + 4 scripts = 6 requests
    let (base, server) = common::server(6, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/s1.js" => {
                // Force s1 to finish LAST on the network (after s2, s3, s4 are already delivered).
                let start = Instant::now();
                while later_served_srv.load(Ordering::Acquire) < 3
                    && start.elapsed() < Duration::from_secs(3)
                {
                    thread::sleep(Duration::from_millis(2));
                }
                thread::sleep(Duration::from_millis(35));
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__base = 10; window.__order.push('s1');",
                )
            }
            "/s2.js" => {
                later_served_srv.fetch_add(1, Ordering::Release);
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__step2 = window.__base + 2; window.__order.push('s2');",
                )
            }
            "/s3.js" => {
                later_served_srv.fetch_add(1, Ordering::Release);
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__step3 = window.__step2 + 3; window.__order.push('s3');",
                )
            }
            "/s4.js" => {
                later_served_srv.fetch_add(1, Ordering::Release);
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__step4 = window.__step3 + 4; window.__order.push('s4');",
                )
            }
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until("window.__order.length", "10", Duration::from_secs(6));
    assert_eq!(
        page.eval("window.__order.join(',') + '|' + window.__step4"),
        "DCL,s1,load:s1,s2,load:s2,s3,load:s3,s4,load:s4,winLoad|19"
    );
    assert!(!page.app.cur_tab().is_loading());
    server.join().unwrap();
}

#[test]
fn dynamic_ordered_script_failure_fires_onerror_and_advances_queue() {
    let later_served = Arc::new(AtomicUsize::new(0));
    let later_served_srv = later_served.clone();

    let html = r#"<!doctype html><html><head><script>
        window.__order = [];
        window.__errArg = '';
        for (const name of ['s1', 's2', 's3', 's4']) {
            const s = document.createElement('script');
            s.async = false;
            s.src = '/' + name + '.js';
            s.onload = () => window.__order.push('load:' + name);
            s.onerror = function(e) {
                window.__errArg = arguments.length + ':' + (e instanceof Event) + ':' + !(e instanceof ErrorEvent);
                window.__order.push('error:' + name);
            };
            document.head.appendChild(s);
        }
    </script></head><body></body></html>"#;

    let (base, server) = common::server(6, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/s1.js" => {
                let start = Instant::now();
                while later_served_srv.load(Ordering::Acquire) < 3
                    && start.elapsed() < Duration::from_secs(3)
                {
                    thread::sleep(Duration::from_millis(2));
                }
                thread::sleep(Duration::from_millis(35));
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__order.push('s1');",
                )
            }
            "/s2.js" => {
                later_served_srv.fetch_add(1, Ordering::Release);
                common::response("404 Not Found", "Content-Type: text/plain\r\n", "missing")
            }
            "/s3.js" => {
                later_served_srv.fetch_add(1, Ordering::Release);
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__order.push('s3');",
                )
            }
            "/s4.js" => {
                later_served_srv.fetch_add(1, Ordering::Release);
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__order.push('s4');",
                )
            }
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until("window.__order.length", "7", Duration::from_secs(6));
    assert_eq!(
        page.eval("window.__order.join(',') + '|' + window.__errArg"),
        "s1,load:s1,error:s2,s3,load:s3,s4,load:s4|1:true:true"
    );
    server.join().unwrap();
}

#[test]
fn dynamic_default_async_scripts_execute_out_of_order_without_waiting() {
    let fast_ran = Arc::new(AtomicBool::new(false));
    let fast_ran_srv = fast_ran.clone();

    let html = r#"<!doctype html><html><head><script>
        window.__order = [];
        const slow = document.createElement('script');
        slow.src = '/slow.js';
        slow.onload = () => window.__order.push('load:slow');
        document.head.appendChild(slow);

        const fast = document.createElement('script');
        fast.src = '/fast.js';
        fast.onload = () => window.__order.push('load:fast');
        document.head.appendChild(fast);
        window.__defaultAsync = slow.async && fast.async;
    </script></head><body></body></html>"#;

    // 1 HTML + 1 favicon + slow.js + fast.js + /fast-ran beacon = 5 requests
    let (base, server) = common::server(5, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/slow.js" => {
                // Only release slow.js AFTER fast.js has ALREADY executed in JS!
                let start = Instant::now();
                while !fast_ran_srv.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(3)
                {
                    thread::sleep(Duration::from_millis(2));
                }
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__order.push('slow');",
                )
            }
            "/fast.js" => common::response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__order.push('fast'); fetch('/fast-ran');",
            ),
            "/fast-ran" => {
                fast_ran_srv.store(true, Ordering::Release);
                common::response("200 OK", "Content-Type: text/plain\r\n", "ok")
            }
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until("window.__order.length", "4", Duration::from_secs(6));
    assert_eq!(
        page.eval("window.__defaultAsync + '|' + window.__order.join(',')"),
        "true|fast,load:fast,slow,load:slow"
    );
    server.join().unwrap();
}

#[test]
fn external_script_uncaught_error_and_img_onerror_follow_whatwg_signatures() {
    let html = r#"<!doctype html><html><head><script>
        window.__winOnError = '';
        window.__winListener = '';
        window.__imgOnError = '';
        window.onerror = function(message, source, lineno, colno, error) {
            // Regression check for wpt.fyi: `message` MUST be a string so `.toLowerCase()` works.
            window.__winOnError = [
                arguments.length,
                typeof message,
                message.toLowerCase().includes('chart exploded'),
                typeof source,
                source.endsWith('/boom.js'),
                typeof lineno,
                typeof colno,
                error instanceof TypeError,
            ].join(',');
            return true;
        };
        window.addEventListener('error', function(e) {
            window.__winListener = [
                arguments.length,
                e instanceof ErrorEvent,
                e.filename.endsWith('/boom.js'),
                e.error instanceof TypeError,
                e.defaultPrevented,
            ].join(',');
        });
        function recordImg(ev) {
            window.__imgOnError = [
                arguments.length,
                ev instanceof Event,
                !(ev instanceof ErrorEvent),
                ev.type,
            ].join(',');
        }
    </script><script src="/boom.js"></script></head>
    <body><img src="/missing.png" onerror="recordImg(event)"></body></html>"#;

    // 1 HTML + 1 favicon + /boom.js + /missing.png = 4 requests
    let (base, server) = common::server(4, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/boom.js" => common::response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "throw new TypeError('chart exploded');",
            ),
            "/missing.png" => common::response("404 Not Found", "Content-Type: text/plain\r\n", ""),
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until(
        "Boolean(window.__winOnError && window.__winListener && window.__imgOnError)",
        "true",
        Duration::from_secs(6),
    );
    assert_eq!(
        page.eval("window.__winOnError"),
        "5,string,true,string,true,number,number,true"
    );
    assert_eq!(
        page.eval("window.__winListener"),
        "1,true,true,true,true"
    );
    assert_eq!(page.eval("window.__imgOnError"), "1,true,true,error");

    let js = page.app.cur_tab().js.as_ref().unwrap();
    assert!(
        !js.console.iter().any(|c| c.text.starts_with("Event Error:")),
        "window.onerror must not throw: {:?}",
        js.console
    );
    server.join().unwrap();
}

#[test]
fn stop_loading_and_denied_iframe_navigation_clear_dynamic_ordered_scripts() {
    // 1. Unspawned `js.pending_scripts` must be cleared by `stop_loading()`.
    let mut page =
        TestPage::open("data:text/html;charset=utf-8,<!doctype html><head></head><body></body>");
    page.wait_until("document.readyState", "complete", Duration::from_secs(5));
    let js = page.app.cur_tab_mut().js.as_mut().unwrap();
    js.eval_script(
        r#"
        const s = document.createElement('script');
        s.async = false;
        s.src = 'http://127.0.0.1:1/never.js';
        document.head.appendChild(s);
        "#,
    )
    .unwrap();
    assert!(page.app.cur_tab().is_loading());
    page.app.cur_tab_mut().stop_loading();
    assert!(!page.app.cur_tab().is_loading());

    // 2. An iframe with an in-flight `<script async=false>` navigating to a denied URL
    //    (skipping `install_html_document`) must still clear `dynamic_ordered_scripts` in
    //    `send_request` so loading settles cleanly.
    let hang_started = Arc::new(AtomicBool::new(false));
    let hang_release = Arc::new(AtomicBool::new(false));
    let hang_started_srv = hang_started.clone();
    let hang_release_srv = hang_release.clone();

    let parent_html = r#"<!doctype html><html><body><iframe id="f" src="/frame"></iframe></body></html>"#;
    let frame_html = r#"<!doctype html><html><head><script>
        const s = document.createElement('script');
        s.async = false;
        s.src = '/hang.js';
        document.head.appendChild(s);
    </script></head><body></body></html>"#;

    // 1 parent HTML + 1 favicon + 1 /frame + 1 /hang.js + 1 /denied = 5 requests
    let (base, server) = common::server(5, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => {
                common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", parent_html)
            }
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/frame" => {
                common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", frame_html)
            }
            "/hang.js" => {
                hang_started_srv.store(true, Ordering::Release);
                let start = Instant::now();
                while !hang_release_srv.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(3)
                {
                    thread::sleep(Duration::from_millis(2));
                }
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__hung = true;",
                )
            }
            "/denied" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\nX-Frame-Options: DENY\r\n",
                "<!doctype html><body>denied</body>",
            ),
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    let start = Instant::now();
    while !hang_started.load(Ordering::Acquire) {
        assert!(start.elapsed() < Duration::from_secs(5), "iframe hang.js never started");
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(2));
    }
    // Navigate the iframe to a denied response while `/hang.js` is still in flight.
    page.eval("document.getElementById('f').src = '/denied';");
    let settle = Instant::now();
    loop {
        page.app.tick(&mut page.window);
        if !page.app.cur_tab().is_loading() {
            break;
        }
        assert!(
            settle.elapsed() < Duration::from_secs(5),
            "tab stayed loading after denied iframe navigation"
        );
        thread::sleep(Duration::from_millis(2));
    }
    hang_release.store(true, Ordering::Release);
    server.join().unwrap();
}

#[test]
fn stop_loading_clears_pending_es_modules_and_preserves_nav_generation() {
    let hang_started = Arc::new(AtomicBool::new(false));
    let hang_release = Arc::new(AtomicBool::new(false));
    let hang_started_srv = hang_started.clone();
    let hang_release_srv = hang_release.clone();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let done = Arc::new(AtomicBool::new(false));
    let done_srv = done.clone();
    let server = thread::spawn(move || {
        use std::io::{Read, Write};
        let mut workers = Vec::new();
        while !done_srv.load(Ordering::Acquire) {
            let Ok((mut conn, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(2));
                continue;
            };
            let hang_started = hang_started_srv.clone();
            let hang_release = hang_release_srv.clone();
            workers.push(thread::spawn(move || {
                conn.set_nonblocking(false).unwrap();
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 2048];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
                let resp = match path {
                    "/" => common::response(
                        "200 OK",
                        "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n",
                        r#"<!doctype html><head><title>mod-stop</title>
                        <script>window.__dcl = 0; window.__load = 0; window.__rs = [];
                        document.addEventListener('readystatechange', () => window.__rs.push(document.readyState));
                        document.addEventListener('DOMContentLoaded', () => window.__dcl++);
                        window.addEventListener('load', () => window.__load++);</script>
                        <script type="module" src="/slow-mod.js"></script>
                        </head><body>ok</body>"#,
                    ),
                    "/slow-mod.js" => {
                        hang_started.store(true, Ordering::Release);
                        let start = Instant::now();
                        while !hang_release.load(Ordering::Acquire)
                            && start.elapsed() < Duration::from_secs(4)
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        common::response(
                            "200 OK",
                            "Content-Type: text/javascript\r\n",
                            "window.__modRan = true;",
                        )
                    }
                    _ => common::response("204 No Content", "", ""),
                };
                let _ = conn.write_all(resp.as_bytes());
            }));
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    let start = Instant::now();
    while !hang_started.load(Ordering::Acquire) {
        assert!(start.elapsed() < Duration::from_secs(5), "slow-mod.js never requested");
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(page.app.cur_tab().is_loading());
    let gen_before_stop = page.app.cur_tab().nav_generation;

    page.app.cur_tab_mut().stop_loading();
    assert!(!page.app.cur_tab().is_loading(), "stop_loading must clear pending ES modules");
    assert_eq!(
        page.app.cur_tab().nav_generation,
        gen_before_stop,
        "stop_loading must not bump nav_generation or invalidate current document"
    );

    hang_release.store(true, Ordering::Release);
    for _ in 0..20 {
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!page.app.cur_tab().is_loading());
    assert_eq!(page.eval("typeof window.__modRan"), "undefined");
    assert_eq!(page.eval("window.__dcl + ':' + window.__load"), "0:0");
    assert_eq!(page.eval("document.readyState"), "complete");
    let rs_count_after_first_stop = page.eval("String(window.__rs.length)");
    assert_eq!(page.eval("window.__rs[window.__rs.length - 1]"), "complete");
    // A second Stop on an already-complete document must not re-fire readystatechange.
    page.app.cur_tab_mut().stop_loading();
    assert_eq!(page.eval("String(window.__rs.length)"), rs_count_after_first_stop);

    done.store(true, Ordering::Release);
    server.join().unwrap();
}

#[test]
fn stop_loading_clears_uncommitted_cross_origin_iframe_and_preserves_same_origin_sibling() {
    let cross_started = Arc::new(AtomicBool::new(false));
    let cross_release = Arc::new(AtomicBool::new(false));
    let cross_started_srv = Arc::clone(&cross_started);
    let cross_release_srv = Arc::clone(&cross_release);

    let (cross_base, cross_server) = common::server(1, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        assert_eq!(path, "/slow-xorigin");
        cross_started_srv.store(true, Ordering::Release);
        let start = Instant::now();
        while !cross_release_srv.load(Ordering::Acquire)
            && start.elapsed() < Duration::from_secs(4)
        {
            thread::sleep(Duration::from_millis(5));
        }
        common::response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!doctype html><body>cross-secret</body>",
        )
    });

    let parent_html = r#"<!doctype html><html><body>
        <iframe id="stay" src="/stay"></iframe>
        <iframe id="nav" src="/initial"></iframe>
    </body></html>"#;
    // 1 parent + 1 favicon + 1 /stay + 1 /initial = 4 requests
    let (base, server) = common::server(4, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                parent_html,
            ),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/stay" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body>stay-ok</body>",
            ),
            "/initial" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><body>initial-ok</body>",
            ),
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until("document.readyState", "complete", Duration::from_secs(5));
    assert_eq!(
        page.eval("document.getElementById('stay').contentDocument.body.textContent"),
        "stay-ok"
    );
    assert_eq!(
        page.eval("document.getElementById('nav').contentDocument.body.textContent"),
        "initial-ok"
    );
    assert_eq!(page.app.cur_tab().embedded_tabs().count(), 2);

    // Start navigating `#nav` to a slow cross-origin URL, then stop loading before commit.
    page.eval(&format!(
        "document.getElementById('nav').src = '{cross_base}/slow-xorigin';"
    ));
    let wait = Instant::now();
    while !cross_started.load(Ordering::Acquire) {
        assert!(
            wait.elapsed() < Duration::from_secs(5),
            "cross-origin iframe request never started"
        );
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(2));
    }

    page.app.cur_tab_mut().stop_loading();
    assert!(!page.app.cur_tab().is_loading());
    assert_eq!(page.eval("String(document.getElementById('nav').contentDocument)"), "null");
    assert_eq!(
        page.eval("document.getElementById('stay').contentDocument.body.textContent"),
        "stay-ok"
    );
    assert_eq!(page.app.cur_tab().embedded_tabs().count(), 1);

    cross_release.store(true, Ordering::Release);
    for _ in 0..15 {
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!page.app.cur_tab().is_loading());
    assert_eq!(page.eval("String(document.getElementById('nav').contentDocument)"), "null");
    assert_eq!(page.app.cur_tab().embedded_tabs().count(), 1);

    server.join().unwrap();
    cross_server.join().unwrap();
}

#[test]
fn interrupted_external_script_does_not_fire_onload() {
    thread_local! {
        static ACTIVE_INT: std::cell::RefCell<Option<ferrum_js::Interrupt>> =
            const { std::cell::RefCell::new(None) };
    }
    fn trigger_cancel(
        _: &mut ferrum_js::JsRuntime,
        _: ferrum_js::JsVal,
        _: &[ferrum_js::JsVal],
    ) -> Result<ferrum_js::JsVal, ferrum_js::JsVal> {
        ACTIVE_INT.with(|slot| {
            if let Some(int) = slot.borrow().as_ref() {
                int.cancel();
            }
        });
        Ok(ferrum_js::JsVal::Undefined)
    }

    let script_release = Arc::new(AtomicBool::new(false));
    let script_release_srv = Arc::clone(&script_release);
    // 1 html + 1 favicon + 1 /slow.js = 3 requests
    let (base, server) = common::server(3, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                r#"<!doctype html><head>
                <script>window.__started = false; window.__onload = 0; window.__afterLoop = false;</script>
                <script src="/slow.js" onload="window.__onload++"></script>
                </head><body>ok</body>"#,
            ),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/slow.js" => {
                let start = Instant::now();
                while !script_release_srv.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(4)
                {
                    thread::sleep(Duration::from_millis(2));
                }
                common::response(
                    "200 OK",
                    "Content-Type: application/javascript\r\n",
                    "window.__started = true; __triggerCancel(); let x = 0; for (let i = 0; i < 50000; i++) x += i; window.__afterLoop = true;",
                )
            }
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    let wait_html = Instant::now();
    while page.app.cur_tab().js.is_none() {
        assert!(wait_html.elapsed() < Duration::from_secs(5), "HTML never installed");
        page.app.tick(&mut page.window);
        thread::sleep(Duration::from_millis(2));
    }

    let interrupt = ferrum_js::Interrupt::default();
    ACTIVE_INT.with(|slot| *slot.borrow_mut() = Some(interrupt.clone()));
    page.app
        .cur_tab_mut()
        .js
        .as_mut()
        .unwrap()
        .set_global_fn("__triggerCancel", trigger_cancel);
    script_release.store(true, Ordering::Release);

    let ver = interrupt.version();
    let wait_abort = Instant::now();
    while interrupt.version() == ver {
        assert!(
            wait_abort.elapsed() < Duration::from_secs(5),
            "/slow.js never ran and triggered interrupt"
        );
        interrupt.run(ver, || {
            page.app.tick(&mut page.window);
        });
        thread::sleep(Duration::from_millis(2));
    }
    ACTIVE_INT.with(|slot| *slot.borrow_mut() = None);

    assert_eq!(page.eval("String(window.__started)"), "true");
    assert_eq!(page.eval("String(window.__afterLoop)"), "false");
    assert_eq!(page.eval("String(window.__onload)"), "0");
    let js = page.app.cur_tab().js.as_ref().unwrap();
    assert!(
        js.console.is_empty(),
        "interrupted external script must not log console errors: {:?}",
        js.console
    );

    server.join().unwrap();
}

/// WHATWG HTML "prepare the script element" blocks the parser on
/// parser-inserted inline scripts while the document has style sheets that
/// are blocking scripts, so a compliant parser creates later async elements
/// only after those inline scripts executed. The tokenizer runs ahead of
/// execution here, so a ready async script's delivery - including the
/// `load`/`error` events fired for it - must wait until the queued
/// parser-inserted scripts ran and the blocking style sheets settled.
#[test]
fn async_script_handlers_wait_for_inline_scripts_queued_on_stylesheets() {
    let html = r#"<!doctype html><html><head>
        <link rel="stylesheet" href="/slow.css">
        <script>window.__log = [];</script>
        <script>window.bus = { emit(e) { window.__log.push('emit:' + e); } };</script>
        <script async src="/fast.js" onload="window.bus.emit('load')"></script>
        <script async src="/broken.js" onerror="window.bus.emit('error')"></script>
        </head><body></body></html>"#;

    // 1 HTML + 1 stylesheet + 2 async scripts + 1 favicon = 5 requests
    let (base, server) = common::server(5, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/slow.css" => {
                // Keep "style sheets that are blocking scripts" set long
                // enough for the async scripts to be fetched and delivered
                // first, as on a real page with slow styles.
                thread::sleep(Duration::from_millis(400));
                common::response("200 OK", "Content-Type: text/css\r\n", "body{color:#111}")
            }
            "/fast.js" => common::response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__fastRan = true;",
            ),
            "/broken.js" => {
                common::response("404 Not Found", "Content-Type: text/plain\r\n", "missing")
            }
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    // The polled expression must tolerate the document still being blocked
    // on the style sheet (`__log` does not exist yet), without logging
    // uncaught errors that would pollute the console assertion below. The
    // two requests complete on separate connections and worker threads, so
    // their handler order is not deterministic: compare sorted entries.
    page.wait_until(
        "String(window.__log) === 'undefined' ? '' : window.__log.slice().sort().join(',')",
        "emit:error,emit:load",
        Duration::from_secs(6),
    );
    // The handlers must have observed the inline-created `window.bus`,
    // and the failures must not have surfaced uncaught TypeErrors.
    assert_eq!(page.eval("String(window.__fastRan)"), "true");
    let js = page.app.cur_tab().js.as_ref().unwrap();
    let errors: Vec<&str> = js
        .console
        .iter()
        .filter(|entry| entry.level == ferrum_js::LogLevel::Error)
        .map(|entry| entry.text.as_str())
        .collect();
    assert!(
        errors.is_empty(),
        "async handlers must not run before inline scripts defined `bus`: {errors:?}"
    );
    server.join().unwrap();
}

/// Dynamically inserted unordered async scripts are not subject to the
/// parser's script queue: their handlers run as soon as the script is
/// ready, even while parser-inserted inline scripts (and a deferred
/// parser-inserted async script) are still waiting on blocking style
/// sheets. See the delivery gate in the async delivery path.
#[test]
fn dynamic_async_scripts_do_not_wait_for_style_gated_parser_scripts() {
    let html = r#"<!doctype html><html><head>
        <script>
          window.__log = [];
          const dynamic = document.createElement('script');
          dynamic.src = '/dyn.js';
          dynamic.onload = () => window.__log.push('dyn:' + (window.__stylesDone === undefined ? 'early' : 'late'));
          document.head.appendChild(dynamic);
        </script>
        <link rel="stylesheet" href="/slow.css">
        <script>window.__stylesDone = true;</script>
        <script async src="/parser.js" onload="window.__log.push('parser')"></script>
        </head><body></body></html>"#;

    // 1 HTML + 1 dynamic script + 1 stylesheet + 1 async script + 1 favicon
    let (base, server) = common::server(5, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
        match path {
            "/" => common::response("200 OK", "Content-Type: text/html; charset=utf-8\r\n", html),
            "/favicon.ico" => common::response("404 Not Found", "", ""),
            "/dyn.js" => common::response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__dynRan = true;",
            ),
            "/slow.css" => {
                thread::sleep(Duration::from_millis(400));
                common::response("200 OK", "Content-Type: text/css\r\n", "body{color:#111}")
            }
            "/parser.js" => common::response(
                "200 OK",
                "Content-Type: application/javascript\r\n",
                "window.__parserRan = true;",
            ),
            other => panic!("unexpected request: {other}"),
        }
    });

    let mut page = TestPage::open(&format!("{base}/"));
    page.wait_until("window.__log.join(',')", "dyn:early,parser", Duration::from_secs(6));
    let js = page.app.cur_tab().js.as_ref().unwrap();
    let errors: Vec<&str> = js
        .console
        .iter()
        .filter(|entry| entry.level == ferrum_js::LogLevel::Error)
        .map(|entry| entry.text.as_str())
        .collect();
    assert!(errors.is_empty(), "unexpected console errors: {errors:?}");
    server.join().unwrap();
}
