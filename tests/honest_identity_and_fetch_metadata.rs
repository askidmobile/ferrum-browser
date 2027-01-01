//! End-to-end verification of honest Ferrum browser identity, spec-compliant
//! Client Hints & Fetch Metadata, simple cross-origin fetch without bogus
//! preflights, and child-realm queued fetch origin/base_url handling.
use ferrum_browser::app::BrowserApp;
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn js_rt(url: &str, html: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse(url).unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, script: &str) -> String {
    let val = rt.eval_script(script).unwrap();
    rt.val_to_string(&val)
}

fn wait_requests(rt: &mut JsRuntime) {
    let start = Instant::now();
    while rt.has_pending_requests() {
        assert!(
            start.elapsed() < Duration::from_secs(7),
            "pending JS requests timed out"
        );
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

fn parse_request(raw: &str) -> CapturedRequest {
    let mut lines = raw.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    CapturedRequest {
        method,
        path,
        headers,
    }
}

fn spawn_capturing_server(
    handler: impl Fn(&CapturedRequest) -> String + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<CapturedRequest>>>, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let log = Arc::clone(&captured);
    let stop_flag = Arc::clone(&stop);
    let handler = Arc::new(handler);
    let join = thread::spawn(move || {
        let start = Instant::now();
        while !stop_flag.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(15) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let log = Arc::clone(&log);
                    let handler = Arc::clone(&handler);
                    thread::spawn(move || {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        while let Ok(n) = stream.read(&mut tmp) {
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        if buf.is_empty() {
                            return;
                        }
                        let raw = String::from_utf8_lossy(&buf);
                        let req = parse_request(&raw);
                        log.lock().unwrap().push(req.clone());
                        let reply = handler(&req);
                        let _ = stream.write_all(reply.as_bytes());
                        let _ = stream.flush();
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    (base, captured, stop, join)
}

#[test]
fn honest_ferrum_identity_and_no_chrome_or_google_leaks() {
    let pkg_version = env!("CARGO_PKG_VERSION");
    assert_eq!(ferrum_net::http::FERRUM_VERSION, pkg_version);
    assert_eq!(
        ferrum_net::http::FERRUM_MAJOR_VERSION,
        env!("CARGO_PKG_VERSION_MAJOR")
    );
    let expected_ua = format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Ferrum/{pkg_version}"
    );
    assert_eq!(HttpClient::new().user_agent, expected_ua);

    let mut rt = js_rt("https://identity.test/", "<!doctype html><body></body>");
    let res = eval(
        &mut rt,
        r#"
        [
            navigator.userAgent,
            navigator.appVersion,
            navigator.vendor,
            typeof window.chrome,
            'chrome' in window,
            navigator.pdfViewerEnabled,
            navigator.plugins.length,
            navigator.mimeTypes.length,
            navigator.plugins.item(0) === null,
            navigator.plugins.namedItem('Chrome PDF Viewer') === null,
            navigator.mimeTypes.item(0) === null,
            navigator.mimeTypes.namedItem('application/pdf') === null
        ].join('|')
        "#,
    );
    let expected_app_ver = expected_ua.strip_prefix("Mozilla/").unwrap();
    // `navigator.pdfViewerEnabled` is `true` because the built-in pure-Rust
    // PDF viewer (`src/pdf/`) renders `application/pdf` and `about:pdf`.
    // `navigator.plugins` and `navigator.mimeTypes` stay honestly empty.
    assert_eq!(
        res,
        format!("{expected_ua}|{expected_app_ver}||undefined|false|true|0|0|true|true|true|true")
    );
    for forbidden in ["Chrome/", "Safari/", "158", "Google Inc.", "Chrome PDF"] {
        assert!(
            !res.contains(forbidden),
            "identity surface leaked forbidden token '{forbidden}': {res}"
        );
    }
}

#[test]
fn navigator_user_agent_data_is_secure_context_only_with_honest_ferrum_brands() {
    let full_ver = ferrum_net::http::FERRUM_VERSION;
    let major_ver = ferrum_net::http::FERRUM_MAJOR_VERSION;

    // Secure contexts: https://, http://localhost, http://127.0.0.1
    for url in [
        "https://secure.test/",
        "http://localhost:8080/",
        "http://127.0.0.1:8080/",
    ] {
        let mut rt = js_rt(url, "<!doctype html><body></body>");
        eval(
            &mut rt,
            r#"
            window.__uad = {};
            navigator.userAgentData.getHighEntropyValues(['fullVersionList', 'uaFullVersion']).then(v => {
                window.__uad.fullList = v.fullVersionList.map(b => b.brand + ':' + b.version).join(',');
                window.__uad.uaFull = v.uaFullVersion;
            });
            "#,
        );
        rt.drain_microtasks();
        let summary = eval(
            &mut rt,
            r#"
            [
                typeof NavigatorUAData,
                'userAgentData' in navigator,
                navigator.userAgentData instanceof NavigatorUAData,
                navigator.userAgentData.brands.map(b => b.brand + ':' + b.version).join(','),
                navigator.userAgentData.mobile,
                navigator.userAgentData.platform,
                window.__uad.fullList,
                window.__uad.uaFull
            ].join('|')
            "#,
        );
        assert_eq!(
            summary,
            format!(
                "function|true|true|Not.A/Brand:99,Ferrum:{major_ver}|false|Windows|Not.A/Brand:99.0.0.0,Ferrum:{full_ver}|{full_ver}"
            ),
            "url={url}"
        );
    }

    // Non-secure contexts: plain http:// non-loopback and top-level about:blank
    for url in ["http://insecure.example/", "about:blank"] {
        let mut rt = js_rt(url, "<!doctype html><body></body>");
        let summary = eval(
            &mut rt,
            r#"
            [
                typeof NavigatorUAData,
                'NavigatorUAData' in window,
                typeof navigator.userAgentData,
                'userAgentData' in navigator,
                'userAgentData' in Navigator.prototype
            ].join('|')
            "#,
        );
        assert_eq!(
            summary, "undefined|false|undefined|false|false",
            "NavigatorUAData must not be exposed in non-secure context {url}"
        );
    }
}

#[test]
fn webgl1_and_webgl2_report_honest_ferrum_strings() {
    let mut rt = js_rt(
        "https://webgl.test/",
        "<!doctype html><canvas id='c1'></canvas><canvas id='c1e'></canvas><canvas id='c2'></canvas>",
    );
    let out = eval(
        &mut rt,
        r#"
        function inspect(id, kind) {
            const gl = document.getElementById(id).getContext(kind);
            const dbg = gl.getExtension('WEBGL_debug_renderer_info');
            return [
                gl.getParameter(gl.VENDOR),
                gl.getParameter(gl.RENDERER),
                gl.getParameter(gl.VERSION),
                gl.getParameter(gl.SHADING_LANGUAGE_VERSION),
                gl.getParameter(dbg.UNMASKED_VENDOR_WEBGL),
                gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL)
            ].join('|');
        }
        [
            inspect('c1', 'webgl'),
            inspect('c1e', 'experimental-webgl'),
            inspect('c2', 'webgl2')
        ].join('\n')
        "#,
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        "Ferrum|Ferrum WebGL|WebGL 1.0 (Ferrum)|WebGL GLSL ES 1.0 (Ferrum)|Ferrum|Ferrum Software Rasterizer"
    );
    assert_eq!(lines[1], lines[0]);
    assert_eq!(
        lines[2],
        "Ferrum|Ferrum WebGL|WebGL 2.0 (Ferrum)|WebGL GLSL ES 3.00 (Ferrum)|Ferrum|Ferrum Software Rasterizer"
    );
    for forbidden in ["Chromium", "WebKit", "Google", "ANGLE", "RTX 3060"] {
        assert!(
            !out.contains(forbidden),
            "WebGL strings leaked '{forbidden}': {out}"
        );
    }
}

#[test]
fn iframe_nav_and_subresources_send_spec_fetch_metadata_and_preserve_preload_reuse() {
    // 1x1 transparent PNG
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let png_bytes = ferrum_net::base64::decode(png_b64).unwrap();

    let (asset_base, asset_log, asset_stop, asset_srv) = {
        let png = png_bytes.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let log = Arc::clone(&captured);
        let stop_flag = Arc::clone(&stop);
        let join = thread::spawn(move || {
            let start = Instant::now();
            while !stop_flag.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(15) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let log = Arc::clone(&log);
                        let png = png.clone();
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = Vec::new();
                            let mut tmp = [0u8; 4096];
                            while let Ok(n) = stream.read(&mut tmp) {
                                if n == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&tmp[..n]);
                                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            if buf.is_empty() {
                                return;
                            }
                            let req = parse_request(&String::from_utf8_lossy(&buf));
                            log.lock().unwrap().push(req.clone());
                            let cors = "Access-Control-Allow-Origin: *\r\n";
                            match req.path.as_str() {
                                "/frame.html" => {
                                    let r = response(
                                        "200 OK",
                                        "Content-Type: text/html; charset=utf-8\r\n",
                                        "<!doctype html><body>iframe ok</body>",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                "/classic.js" | "/pre.js" => {
                                    let r = response(
                                        "200 OK",
                                        "Content-Type: application/javascript\r\n",
                                        "window.__classicRan = (window.__classicRan || 0) + 1;",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                "/cors.js" => {
                                    let r = response(
                                        "200 OK",
                                        &format!("Content-Type: application/javascript\r\n{cors}"),
                                        "window.__corsRan = true;",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                "/mod.mjs" => {
                                    let r = response(
                                        "200 OK",
                                        &format!("Content-Type: application/javascript\r\n{cors}"),
                                        "window.__modRan = true;",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                "/classic.css" => {
                                    let r = response(
                                        "200 OK",
                                        "Content-Type: text/css\r\n",
                                        "body { color: rgb(1, 2, 3); }",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                "/cors.css" => {
                                    let r = response(
                                        "200 OK",
                                        &format!("Content-Type: text/css\r\n{cors}"),
                                        ".cors { opacity: 1; }",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                "/classic.png" => {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        png.len()
                                    );
                                    let _ = stream.write_all(head.as_bytes());
                                    let _ = stream.write_all(&png);
                                }
                                "/cors.png" => {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n{cors}Content-Length: {}\r\nConnection: close\r\n\r\n",
                                        png.len()
                                    );
                                    let _ = stream.write_all(head.as_bytes());
                                    let _ = stream.write_all(&png);
                                }
                                "/font.ttf" => {
                                    let r = response(
                                        "200 OK",
                                        &format!("Content-Type: font/ttf\r\n{cors}"),
                                        "not-a-real-font",
                                    );
                                    let _ = stream.write_all(r.as_bytes());
                                }
                                _ => {
                                    let r = response("404 Not Found", "", "");
                                    let _ = stream.write_all(r.as_bytes());
                                }
                            }
                            let _ = stream.flush();
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        (base, captured, stop, join)
    };

    let page_html = format!(
        r#"<!doctype html>
        <html><head>
            <link rel="preload" as="script" href="{asset_base}/pre.js">
            <link rel="stylesheet" href="{asset_base}/classic.css">
            <link rel="stylesheet" href="{asset_base}/cors.css" crossorigin="anonymous">
            <style>@font-face {{ font-family: 'TestFace'; src: url('{asset_base}/font.ttf'); }} body {{ font-family: 'TestFace'; }}</style>
        </head><body>
            <p>hello</p>
            <img src="{asset_base}/classic.png" width="10" height="10">
            <img src="{asset_base}/cors.png" crossorigin="anonymous" width="10" height="10">
            <iframe src="{asset_base}/frame.html" width="100" height="60"></iframe>
            <script src="{asset_base}/classic.js"></script>
            <script src="{asset_base}/pre.js"></script>
            <script src="{asset_base}/cors.js" crossorigin="anonymous"></script>
            <script type="module" src="{asset_base}/mod.mjs"></script>
        </body></html>"#
    );
    let (page_base, page_log, page_stop, page_srv) = spawn_capturing_server(move |req| {
        if req.path == "/favicon.ico" {
            response("204 No Content", "", "")
        } else {
            response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                &page_html,
            )
        }
    });

    let mut app = BrowserApp::new_isolated(1000, 760, Some(&page_base));
    let mut win = PlatformWindow::new_headless(WindowConfig {
        width: 1000,
        height: 760,
        ..Default::default()
    });
    let start = Instant::now();
    let mut settled = 0;
    while settled < 10 {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        if app.cur_tab().is_loading() {
            settled = 0;
        } else {
            settled += 1;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "page load timed out");
        thread::sleep(Duration::from_millis(5));
    }

    // Verify scripts actually ran (classic, preload-reused, cors, module).
    let ran = {
        let rt = app.cur_tab_mut().js.as_mut().unwrap();
        eval(rt, "[window.__classicRan, window.__corsRan, window.__modRan].join('|')")
    };
    assert_eq!(ran, "2|true|true");

    page_stop.store(true, Ordering::Relaxed);
    asset_stop.store(true, Ordering::Relaxed);
    let _ = page_srv.join();
    let _ = asset_srv.join();

    let page_reqs = page_log.lock().unwrap().clone();
    let doc_req = page_reqs
        .iter()
        .find(|r| r.path == "/")
        .expect("top-level document request");
    assert_eq!(
        doc_req.headers.get("sec-fetch-mode").map(String::as_str),
        Some("navigate")
    );
    assert_eq!(
        doc_req.headers.get("sec-fetch-dest").map(String::as_str),
        Some("document")
    );
    assert_eq!(
        doc_req.headers.get("sec-fetch-user").map(String::as_str),
        Some("?1")
    );
    assert_eq!(
        doc_req.headers.get("accept").map(String::as_str),
        Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
    );
    let ua = doc_req.headers.get("user-agent").unwrap();
    assert!(ua.contains(&format!("Ferrum/{}", ferrum_net::http::FERRUM_VERSION)));
    assert!(!ua.contains("Chrome/") && !ua.contains("Safari/"));
    for k in doc_req.headers.keys() {
        assert!(
            !k.starts_with("sec-ch-") && k != "device-memory",
            "HTTP request leaked client hint {k}"
        );
    }

    let reqs = asset_log.lock().unwrap().clone();
    let find = |path: &str| -> &CapturedRequest {
        reqs.iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("missing captured request for {path}; got: {reqs:?}"))
    };

    // Iframe navigation: navigate + iframe + HTML Accept, no Sec-Fetch-User
    let frame = find("/frame.html");
    assert_eq!(
        frame.headers.get("sec-fetch-mode").map(String::as_str),
        Some("navigate")
    );
    assert_eq!(
        frame.headers.get("sec-fetch-dest").map(String::as_str),
        Some("iframe")
    );
    assert_eq!(
        frame.headers.get("accept").map(String::as_str),
        Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
    );
    assert_eq!(frame.headers.get("sec-fetch-user"), None);

    // Classic subresources without crossorigin -> no-cors
    for (path, dest) in [
        ("/classic.js", "script"),
        ("/pre.js", "script"),
        ("/classic.css", "style"),
        ("/classic.png", "image"),
    ] {
        let r = find(path);
        assert_eq!(
            r.headers.get("sec-fetch-mode").map(String::as_str),
            Some("no-cors"),
            "{path} must use no-cors"
        );
        assert_eq!(
            r.headers.get("sec-fetch-dest").map(String::as_str),
            Some(dest),
            "{path} dest mismatch"
        );
    }
    // Preloaded classic script must be fetched ONCE (reused despite req.no_cors = true!)
    let pre_count = reqs.iter().filter(|r| r.path == "/pre.js").count();
    assert_eq!(pre_count, 1, "classic <link rel=preload as=script> must be reused once");

    // CORS subresources (crossorigin attr, ES module, @font-face) -> cors
    for (path, dest) in [
        ("/cors.js", "script"),
        ("/mod.mjs", "script"),
        ("/cors.css", "style"),
        ("/cors.png", "image"),
        ("/font.ttf", "font"),
    ] {
        let r = find(path);
        assert_eq!(
            r.headers.get("sec-fetch-mode").map(String::as_str),
            Some("cors"),
            "{path} must use cors"
        );
        assert_eq!(
            r.headers.get("sec-fetch-dest").map(String::as_str),
            Some(dest),
            "{path} dest mismatch"
        );
    }
}

#[test]
fn simple_cross_origin_fetch_triggers_no_options_preflight_or_viewport_hint() {
    let (api_base, api_log, api_stop, api_srv) = spawn_capturing_server(|req| {
        if req.method == "OPTIONS" {
            response(
                "204 No Content",
                "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST\r\nAccess-Control-Allow-Headers: x-custom\r\n",
                "",
            )
        } else {
            response(
                "200 OK",
                "Access-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\n",
                &format!("{}:{}", req.method, req.path),
            )
        }
    });

    let mut rt = js_rt("http://127.0.0.1:41001/app", "<!doctype html><body></body>");
    rt.viewport_size = (1280.0, 800.0);
    eval(
        &mut rt,
        &format!(
            r#"
            window.__out = {{}};
            fetch('{api_base}/simple').then(r => r.text()).then(t => {{ window.__out.get = t; }});
            fetch('{api_base}/simple-post', {{ method: 'POST', body: 'ok' }}).then(r => r.text()).then(t => {{ window.__out.post = t; }});
            fetch('{api_base}/custom', {{ headers: {{ 'X-Custom': '1' }} }}).then(r => r.text()).then(t => {{ window.__out.custom = t; }});
            "#
        ),
    );
    wait_requests(&mut rt);

    api_stop.store(true, Ordering::Relaxed);
    let _ = api_srv.join();

    assert_eq!(
        eval(&mut rt, "[window.__out.get, window.__out.post, window.__out.custom].join('|')"),
        "GET:/simple|POST:/simple-post|GET:/custom"
    );

    let reqs = api_log.lock().unwrap().clone();
    // ZERO OPTIONS preflights for /simple and /simple-post!
    assert!(
        !reqs
            .iter()
            .any(|r| r.method == "OPTIONS" && (r.path == "/simple" || r.path == "/simple-post")),
        "simple cross-origin fetch must not trigger OPTIONS preflight; got: {reqs:?}"
    );
    // Custom header fetch MUST still preflight, and ONLY request x-custom (never sec-ch-viewport-width)
    let custom_opt = reqs
        .iter()
        .find(|r| r.method == "OPTIONS" && r.path == "/custom")
        .expect("non-simple fetch with X-Custom must still send OPTIONS preflight");
    assert_eq!(
        custom_opt
            .headers
            .get("access-control-request-headers")
            .map(String::as_str),
        Some("x-custom")
    );
    // No request may carry unsolicited Sec-CH-Viewport-Width
    for r in &reqs {
        assert_eq!(
            r.headers.get("sec-ch-viewport-width"),
            None,
            "fetch must never send unsolicited Sec-CH-Viewport-Width: {r:?}"
        );
    }
    let simple_get = reqs
        .iter()
        .find(|r| r.method == "GET" && r.path == "/simple")
        .unwrap();
    assert_eq!(
        simple_get.headers.get("origin").map(String::as_str),
        Some("http://127.0.0.1:41001")
    );
    assert_eq!(
        simple_get.headers.get("sec-fetch-mode").map(String::as_str),
        Some("cors")
    );
    assert_eq!(
        simple_get.headers.get("sec-fetch-dest").map(String::as_str),
        Some("empty")
    );
}

#[test]
fn queued_child_realm_fetch_uses_owning_realm_base_url_without_forging_cross_origin() {
    let (api_base, api_log, api_stop, api_srv) = spawn_capturing_server(|req| {
        if req.path.starts_with("/queued/") || req.path.starts_with("/main-queued/") {
            // Brief delay ensures requests 1..=6 occupy MAX_RUNNING_PER_ORIGIN so #7 and #8 wait in queue!
            thread::sleep(Duration::from_millis(40));
            return response(
                "200 OK",
                "Access-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\n",
                "ok",
            );
        }
        // /no-cors-secret intentionally omits Access-Control-Allow-Origin
        response("200 OK", "Content-Type: text/plain\r\n", "secret")
    });

    let parent_origin = "http://127.0.0.1:41002";
    let mut rt = js_rt(
        &format!("{parent_origin}/parent/start.html"),
        "<!doctype html><body><iframe id='child'></iframe><iframe id='evil'></iframe></body>",
    );

    eval(
        &mut rt,
        &format!(
            r#"
            window.__done = 0;
            window.__mainDone = 0;
            window.__evilBlocked = false;

            const child = document.getElementById('child');
            const cd = child.contentDocument;
            const baseEl = cd.createElement('base');
            baseEl.setAttribute('href', '{parent_origin}/child-dir/widget.html');
            cd.head.appendChild(baseEl);

            // Queue 8 concurrent cross-origin fetches from the child realm (> MAX_RUNNING_PER_ORIGIN = 6).
            // Requests 7 and 8 stay queued until earlier slots finish while realm 0 is active!
            for (let i = 1; i <= 8; i++) {{
                child.contentWindow.fetch('{api_base}/queued/' + i, {{ referrerPolicy: 'unsafe-url' }})
                    .then(r => r.text())
                    .then(() => {{ window.__done += 1; }});
            }}

            // Mutate BOTH child <base href> and parent history URL AFTER queuing.
            // Snapshotted enqueue-time origin must still be sent for queued #7/#8!
            baseEl.setAttribute('href', '{parent_origin}/child-dir/mutated-after-queue.html');
            history.pushState(null, '', '/parent/before-main-queue.html');

            // Also queue 8 fetches from realm 0, then mutate realm 0 URL before #7/#8 dispatch.
            for (let i = 1; i <= 8; i++) {{
                fetch('{api_base}/main-queued/' + i, {{ referrerPolicy: 'unsafe-url' }})
                    .then(r => r.text())
                    .then(() => {{ window.__mainDone += 1; }});
            }}
            history.pushState(null, '', '/parent/after-main-queue.html');

            // Security check: a cross-origin <base href> inside a child realm must NEVER forge Origin or bypass CORS.
            const evil = document.getElementById('evil');
            const ed = evil.contentDocument;
            const evilBase = ed.createElement('base');
            evilBase.setAttribute('href', '{api_base}/hijack/');
            ed.head.appendChild(evilBase);
            evil.contentWindow.fetch('{api_base}/no-cors-secret')
                .then(() => {{ window.__evilBlocked = false; }})
                .catch(() => {{ window.__evilBlocked = true; }});
            "#
        ),
    );
    wait_requests(&mut rt);

    api_stop.store(true, Ordering::Relaxed);
    let _ = api_srv.join();

    assert_eq!(eval(&mut rt, "window.__done"), "8");
    assert_eq!(eval(&mut rt, "window.__mainDone"), "8");
    assert_eq!(eval(&mut rt, "window.__evilBlocked"), "true");

    let reqs = api_log.lock().unwrap().clone();
    for i in 1..=8 {
        let path = format!("/queued/{i}");
        let req = reqs
            .iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("missing {path}"));
        assert_eq!(
            req.headers.get("origin").map(String::as_str),
            Some(parent_origin),
            "{path} must keep child realm origin"
        );
        assert_eq!(
            req.headers.get("referer").map(String::as_str),
            Some(format!("{parent_origin}/child-dir/widget.html").as_str()),
            "{path} (including queued #7/#8) must preserve enqueue-time child realm base_url"
        );

        let mpath = format!("/main-queued/{i}");
        let mreq = reqs
            .iter()
            .find(|r| r.path == mpath)
            .unwrap_or_else(|| panic!("missing {mpath}"));
        assert_eq!(
            mreq.headers.get("referer").map(String::as_str),
            Some(format!("{parent_origin}/parent/before-main-queue.html").as_str()),
            "{mpath} (including queued #7/#8) must preserve enqueue-time main realm URL"
        );
    }

    let secret_req = reqs
        .iter()
        .find(|r| r.path == "/no-cors-secret")
        .expect("cross-origin fetch with forged <base> still hits server with real Origin");
    assert_eq!(
        secret_req.headers.get("origin").map(String::as_str),
        Some(parent_origin),
        "cross-origin <base href> must never forge Origin header"
    );
}

#[test]
fn child_realm_streamed_fetch_upload_preserves_realm_response_and_origin_snapshot() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let expected_referer = format!("{origin}/child-stream/init.html");
    let expected_referer_srv = expected_referer.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

    let peer = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
        let mut preface = [0u8; 24];
        socket.read_exact(&mut preface).unwrap();
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        // Empty server SETTINGS frame.
        socket.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).unwrap();
        let mut header_block = Vec::new();
        let mut posted = Vec::new();
        loop {
            let mut frame = [0u8; 9];
            socket.read_exact(&mut frame).unwrap();
            let len = u32::from_be_bytes([0, frame[0], frame[1], frame[2]]) as usize;
            let mut data = vec![0u8; len];
            socket.read_exact(&mut data).unwrap();
            match frame[3] {
                1 => header_block.extend_from_slice(&data),
                0 => {
                    posted.extend_from_slice(&data);
                    if frame[4] & 1 != 0 {
                        break;
                    }
                }
                4 | 8 => {}
                other => panic!("unexpected HTTP/2 frame {other}"),
            }
        }
        assert_eq!(posted, b"stream-ok");
        // HPACK literal header values appear verbatim (non-Huffman) in Ferrum's H2 encoder.
        assert!(
            header_block
                .windows(expected_referer_srv.len())
                .any(|w| w == expected_referer_srv.as_bytes()),
            "streamed upload HEADERS must carry snapshotted child Referer '{expected_referer_srv}'"
        );
        assert!(
            !header_block
                .windows(b"after-start".len())
                .any(|w| w == b"after-start"),
            "streamed upload must not pick up post-fetch mutated child <base href>"
        );
        // Reply :status 200 (0x88) + DATA "done" with END_STREAM.
        socket
            .write_all(&[
                0, 0, 1, 1, 4, 0, 0, 0, 1, 0x88, // HEADERS (:status 200, END_HEADERS)
                0, 0, 4, 0, 1, 0, 0, 0, 1, b'd', b'o', b'n', b'e', // DATA (END_STREAM)
            ])
            .unwrap();
        let _ = socket.flush();
        // Keep socket alive until the client finishes reading to avoid a Windows TCP RST
        // when unread SETTINGS ACK frames remain in the server receive buffer.
        let _ = done_rx.recv_timeout(Duration::from_secs(5));
    });

    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><body><iframe id='child'></iframe></body>"),
        Url::parse(&format!("{origin}/parent.html")).unwrap(),
        HttpClient {
            force_version: Some(ferrum_net::HttpVersion::Http2),
            ..Default::default()
        },
    );
    eval(
        &mut rt,
        &format!(
            r#"
            window.__streamRes = 'pending';
            const child = document.getElementById('child');
            const cd = child.contentDocument;
            const cw = child.contentWindow;
            const baseEl = cd.createElement('base');
            baseEl.setAttribute('href', '{expected_referer}');
            cd.head.appendChild(baseEl);

            let ctrl;
            const body = new cw.ReadableStream({{
                start(c) {{ ctrl = c; }}
            }});
            cw.fetch('/upload', {{
                method: 'POST',
                body,
                duplex: 'half',
                referrerPolicy: 'unsafe-url'
            }}).then(async r => {{
                const text = await r.text();
                window.__streamRes = [
                    r instanceof cw.Response,
                    !(r instanceof window.Response),
                    r.status,
                    text
                ].join('|');
            }}, e => {{
                window.__streamRes = 'ERR:' + e;
            }});

            // Mutate child <base href> and parent URL BEFORE closing the stream from realm 0!
            baseEl.setAttribute('href', '{origin}/child-stream/after-start.html');
            history.pushState(null, '', '/parent-after-start.html');
            setTimeout(() => {{
                ctrl.enqueue(new Uint8Array([115,116,114,101,97,109,45,111,107])); // "stream-ok"
                ctrl.close();
            }}, 5);
            "#
        ),
    );

    let start = Instant::now();
    while eval(&mut rt, "window.__streamRes") == "pending" {
        assert!(
            start.elapsed() < Duration::from_secs(7),
            "child-realm streamed upload timed out"
        );
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(eval(&mut rt, "window.__streamRes"), "true|true|200|done");
    let _ = done_tx.send(());
    peer.join().unwrap();
}
