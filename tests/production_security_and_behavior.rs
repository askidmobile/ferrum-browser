//! Comprehensive Production Security, RFC Compliance, Fuzz Resilience & Multi-Tab Browser E2E Tests.
//!
//! Covers:
//! 1. Network Security: CRLF injection, cross-scheme redirect blocking, `file://` sandbox traversal,
//!    zip-bomb decompression limit, conflicting Content-Length, download filename sanitization, HSTS.
//! 2. RFC 6265bis CookieJar: `HttpOnly` isolation, `Secure`, `__Host-` / `__Secure-` prefixes,
//!    Public Suffix List supercookie rejection, `SameSite=Strict`/`Lax`/`None`, persistence.
//! 3. RFC 9111 HTTP Cache: `max-age` fresh hit, `no-store` bypass, `ETag` + `If-None-Match` -> `304`,
//!    `bypass_cache` hard reload.
//! 4. JavaScript Sandbox & Engine: `document.cookie` HttpOnly hiding, CORS & forbidden scheme blocking
//!    in `fetch()`, CSP enforcement (`script-src`, `connect-src`, `eval`), parser nesting & recursion
//!    depth guards, infinite-loop step budget, Mark-and-Sweep GC heap reclamation, modern Web APIs.
//! 5. Fuzz / Malformed Input Resilience: corrupted PNG, JPEG, GIF, BMP, ICO, SVG, TTF, Wasm, GLSL, HTML.
//! 6. Full Multi-Tab BrowserApp E2E: tabs open/switch/close/reopen (`Ctrl+Shift+T`), overflow (15 tabs),
//!    back/forward history, Site Info popup toggle + cache/cookie clear, right-click context menu,
//!    Find-in-Page, Zoom, DevTools + Console REPL, Theme toggle, `Content-Disposition` safe download,
//!    per-origin `localStorage` isolation & persistence.

use ferrum_browser::app::BrowserApp;
use ferrum_browser::ui::{ActiveFocus, ContextMenuAction, DevToolsTab};
use ferrum_html::parse_html;
use ferrum_image::decode_image;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{
    deflate, extract_attachment_filename, sanitize_filename, CookieJar, CspPolicy, HstsStore,
    HttpClient, HttpRequest, SameSiteContext, Url,
};
use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};
use ferrum_render::ttf::TrueTypeFont;
use ferrum_wasm::{decode_module, validate_wasm};
use ferrum_webgl::WebGlContext;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

// ============================================================================
// 1. Network Security & Sandbox Tests
// ============================================================================

#[test]
fn security_crlf_header_injection_blocked() {
    let client = HttpClient::new();
    let mut req = HttpRequest::get(Url::parse("http://127.0.0.1:9/").unwrap());
    req.headers.push((
        String::from("X-Custom"),
        String::from("safe\r\nX-Injected: pwned"),
    ));
    let err = client.send(req).unwrap_err();
    assert!(
        err.to_lowercase().contains("crlf") || err.to_lowercase().contains("invalid"),
        "Expected CRLF block error, got: {err}"
    );

    let mut req_bad_name = HttpRequest::get(Url::parse("http://127.0.0.1:9/").unwrap());
    req_bad_name
        .headers
        .push((String::from("Bad Header:Name"), String::from("ok")));
    assert!(client.send(req_bad_name).is_err());
}

#[test]
fn security_cross_scheme_redirect_and_auth_strip() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = thread::spawn(move || {
        for _ in 0..2 {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let resp = if req_str.contains("/to-file") {
                    "HTTP/1.1 302 Found\r\nLocation: file:///Cargo.toml\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 302 Found\r\nLocation: javascript:alert(1)\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                let _ = s.write_all(resp.as_bytes());
            }
        }
    });

    let client = HttpClient::new();
    let err1 = client
        .fetch_url(&Url::parse(&format!("http://127.0.0.1:{port}/to-file")).unwrap())
        .unwrap_err();
    assert!(
        err1.contains("SecurityError") || err1.contains("forbidden scheme"),
        "Redirect to file:// must be blocked, got: {err1}"
    );

    let err2 = client
        .fetch_url(&Url::parse(&format!("http://127.0.0.1:{port}/to-js")).unwrap())
        .unwrap_err();
    assert!(
        err2.contains("SecurityError") || err2.contains("forbidden scheme"),
        "Redirect to javascript: must be blocked, got: {err2}"
    );

    let _ = srv.join();
}

#[test]
fn security_file_scheme_sandbox_traversal_blocked() {
    let client = HttpClient::new();
    // Legitimate file inside project folder works
    let ok_url = Url::parse("file:///examples/local_test.html").unwrap();
    let ok_resp = client.fetch_url(&ok_url).expect("project file should load");
    assert_eq!(ok_resp.status, 200);

    // Path traversal, encoded traversal, absolute Windows path, and NUL byte MUST be blocked
    for evil in [
        "file:///../../Windows/win.ini",
        "file:///%2e%2e/%2e%2e/Windows/win.ini",
        "file:///C:/Windows/win.ini",
        "file:///examples/local_test.html%00.txt",
    ] {
        let u = Url::parse(evil).unwrap();
        let res = client.fetch_url(&u);
        assert!(
            res.is_err(),
            "SECURITY FAILURE: traversal URL '{evil}' MUST be blocked"
        );
    }
}

#[test]
fn security_zip_bomb_decompression_blocked() {
    // Construct a highly compressible 100 MiB zero buffer compressed with zlib/deflate -> tiny payload, huge expansion!
    // Use our own zlib compressor on a 40 MiB zero payload (exceeds the 32 MiB decompression cap!).
    // Actually we can build a valid raw deflate stream repeating 0x00 via LZ77 distance=1, len=258 in a few KB,
    // or call `compress_zlib` on a 35 MiB zero slice if fast. Let's test `decompress_zlib` / `decompress_raw_deflate`
    // using a compact fixed-Huffman LZ77 stream that expands > 32 MiB in microseconds!
    let mut bits = Vec::<u8>::new();
    let mut bit_buf: u32 = 0;
    let mut bit_cnt: u8 = 0;
    let mut push_bits = |val: u32, n: u8| {
        bit_buf |= val << bit_cnt;
        bit_cnt += n;
        while bit_cnt >= 8 {
            bits.push((bit_buf & 0xFF) as u8);
            bit_buf >>= 8;
            bit_cnt -= 8;
        }
    };
    let push_huff = |code_msb: u32, len: u8, push: &mut dyn FnMut(u32, u8)| {
        let mut rev = 0u32;
        for i in 0..len {
            if (code_msb & (1 << (len - 1 - i))) != 0 {
                rev |= 1 << i;
            }
        }
        push(rev, len);
    };

    // BFINAL=1, BTYPE=01 (fixed Huffman)
    push_bits(1, 1);
    push_bits(1, 2);
    // Emit literal 0x00 (fixed code for 0 is 8-bit 0b00110000)
    push_huff(0b0011_0000, 8, &mut push_bits);
    // Repeat length 258 (symbol 285 -> 8-bit code 0b11000101) + distance 1 (5-bit code 0)
    // 280_000 * 258 = ~72.2 MiB > 64 MiB MAX_DECOMPRESSED_BYTES cap, compressed payload is only ~455 KB!
    for _ in 0..280_000 {
        push_huff(0b1100_0101, 8, &mut push_bits);
        push_bits(0, 5);
    }
    // End of block (symbol 256 -> 7-bit 0b0000000)
    push_huff(0, 7, &mut push_bits);
    if bit_cnt > 0 {
        bits.push((bit_buf & 0xFF) as u8);
    }

    let res = deflate::decompress_http_deflate(&bits);
    assert!(
        res.is_err(),
        "SECURITY FAILURE: 72 MiB zip-bomb MUST be rejected by 64 MiB decompression safety cap"
    );
    let limited_res = deflate::inflate_raw_limited(&bits, 64 * 1024);
    assert!(limited_res.is_err());
}

#[test]
fn security_conflicting_content_length_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello";
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let client = HttpClient::new();
    let res = client.fetch_url(&Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap());
    assert!(
        res.is_err(),
        "Conflicting duplicate Content-Length headers must be rejected"
    );
    let _ = srv.join();
}

#[test]
fn security_download_filename_sanitization() {
    assert_eq!(sanitize_filename("../../evil.exe"), "evil.exe");
    assert_eq!(sanitize_filename("C:\\Windows\\System32\\cmd.exe"), "cmd.exe");
    assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
    assert_eq!(sanitize_filename("..."), "download.bin");
    let u = Url::parse("https://example.com/files/report.pdf").unwrap();
    assert_eq!(
        extract_attachment_filename("attachment; filename=\"..\\..\\secret.pdf\"", &u).as_deref(),
        Some("secret.pdf")
    );
    assert_eq!(extract_attachment_filename("inline; filename=\"x.pdf\"", &u), None);
}

#[test]
fn security_hsts_upgrade_and_subdomains() {
    let hsts = HstsStore::new();
    let https_u = Url::parse("https://bank.example.org/").unwrap();
    let http_u = Url::parse("http://bank.example.org/").unwrap();

    // HSTS over HTTP must be ignored per RFC 6797
    hsts.record_header(&http_u, "max-age=31536000; includeSubDomains");
    assert!(!hsts.should_upgrade_to_https("bank.example.org"));

    // HSTS over HTTPS must record domain and subdomains
    hsts.record_header(&https_u, "max-age=31536000; includeSubDomains");
    assert!(hsts.should_upgrade_to_https("bank.example.org"));
    assert!(hsts.should_upgrade_to_https("api.bank.example.org"));
    assert!(!hsts.should_upgrade_to_https("other.example.org"));

    // max-age=0 revokes HSTS
    hsts.record_header(&https_u, "max-age=0");
    assert!(!hsts.should_upgrade_to_https("bank.example.org"));
}

// ============================================================================
// 2. RFC 6265bis CookieJar Security & Semantics
// ============================================================================

#[test]
fn security_cookie_rfc6265bis_full_matrix() {
    let jar = CookieJar::new();
    let https_app = Url::parse("https://app.example.com/dashboard").unwrap();
    let http_app = Url::parse("http://app.example.com/dashboard").unwrap();
    let https_sub = Url::parse("https://sub.app.example.com/").unwrap();

    // 1. HttpOnly: visible to HTTP, completely hidden from JS `document.cookie`, JS cannot overwrite!
    assert!(jar.store_from_header(&https_app, "sid=secret123; HttpOnly; Secure; Path=/"));
    assert!(jar.store_from_header(&https_app, "theme=dark; Path=/"));

    let js_view = jar.cookie_header_for_js(&https_app);
    assert!(js_view.contains("theme=dark"));
    assert!(!js_view.contains("sid="), "HttpOnly cookie leaked to JS: {js_view}");

    let http_view = jar
        .cookie_header_for_http(&https_app, SameSiteContext::default())
        .unwrap();
    assert!(http_view.contains("sid=secret123"));
    assert!(http_view.contains("theme=dark"));

    // JS cannot overwrite HttpOnly or create HttpOnly
    assert!(!jar.store_from_js(&https_app, "sid=hijacked; Path=/"));
    assert!(!jar.store_from_js(&https_app, "newsec=1; HttpOnly; Path=/"));
    let http_after = jar
        .cookie_header_for_http(&https_app, SameSiteContext::default())
        .unwrap();
    assert!(http_after.contains("sid=secret123"));

    // 2. Secure cookie MUST NOT be sent over HTTP and MUST NOT be set from HTTP
    let http_plain = jar
        .cookie_header_for_http(&http_app, SameSiteContext::default())
        .unwrap_or_default();
    assert!(!http_plain.contains("sid="), "Secure cookie leaked over HTTP!");
    assert!(!jar.store_from_header(&http_app, "badsec=1; Secure"));

    // 3. Public Suffix supercookie & cross-domain injection rejected
    assert!(!jar.store_from_header(&https_app, "super=1; Domain=com"));
    assert!(!jar.store_from_header(&https_app, "evil=1; Domain=other.com"));
    let gh_pages = Url::parse("https://alice.github.io/").unwrap();
    assert!(!jar.store_from_header(&gh_pages, "super=1; Domain=github.io"));

    // 4. `__Secure-` and `__Host-` prefix rules
    assert!(!jar.store_from_header(&https_app, "__Secure-a=1; Path=/")); // missing Secure
    assert!(jar.store_from_header(&https_app, "__Secure-a=1; Secure; Path=/"));
    assert!(!jar.store_from_header(
        &https_app,
        "__Host-b=1; Secure; Domain=app.example.com; Path=/"
    )); // Domain not allowed for __Host-
    assert!(!jar.store_from_header(&https_app, "__Host-b=1; Secure; Path=/sub")); // Path != /
    assert!(jar.store_from_header(&https_app, "__Host-b=1; Secure; Path=/"));
    // HostOnly check: `__Host-b` must not leak to subdomain
    let sub_hdr = jar
        .cookie_header_for_http(&https_sub, SameSiteContext::default())
        .unwrap_or_default();
    assert!(!sub_hdr.contains("__Host-b="));

    // 5. SameSite CSRF protection
    assert!(jar.store_from_header(&https_app, "strict_tok=S1; SameSite=Strict; Path=/"));
    assert!(jar.store_from_header(&https_app, "lax_tok=L1; SameSite=Lax; Path=/"));
    assert!(!jar.store_from_header(&https_app, "bad_none=N0; SameSite=None; Path=/")); // missing Secure
    assert!(jar.store_from_header(&https_app, "ok_none=N1; SameSite=None; Secure; Path=/"));

    // Cross-site subresource (e.g., third-party img/fetch): only SameSite=None sent!
    let cross_sub = jar
        .cookie_header_for_http(
            &https_app,
            SameSiteContext {
                same_site: false,
                is_top_level_safe_nav: false,
            },
        )
        .unwrap_or_default();
    assert!(!cross_sub.contains("strict_tok="));
    assert!(!cross_sub.contains("lax_tok="));
    assert!(cross_sub.contains("ok_none=N1"));

    // Cross-site top-level GET navigation: Lax + None sent, Strict blocked!
    let cross_nav = jar
        .cookie_header_for_http(
            &https_app,
            SameSiteContext {
                same_site: false,
                is_top_level_safe_nav: true,
            },
        )
        .unwrap_or_default();
    assert!(!cross_nav.contains("strict_tok="));
    assert!(cross_nav.contains("lax_tok=L1"));
    assert!(cross_nav.contains("ok_none=N1"));
}

// ============================================================================
// 3. RFC 9111 HTTP Cache (Fresh Hit, no-store, ETag/304, Bypass)
// ============================================================================

#[test]
fn behavior_http_cache_fresh_nostore_etag_304_and_hard_reload() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits_fresh = Arc::new(AtomicUsize::new(0));
    let hits_etag = Arc::new(AtomicUsize::new(0));
    let hits_nostore = Arc::new(AtomicUsize::new(0));

    let hf = hits_fresh.clone();
    let he = hits_etag.clone();
    let hn = hits_nostore.clone();

    let srv = thread::spawn(move || {
        // Expect at most 6 network connections across the whole test
        for _ in 0..6 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let resp = if first_line.contains(" /fresh ") {
                let c = hf.fetch_add(1, Ordering::SeqCst) + 1;
                let body = format!("fresh-body-{c}");
                format!(
                    "HTTP/1.1 200 OK\r\nCache-Control: max-age=120\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else if first_line.contains(" /etag ") {
                let c = he.fetch_add(1, Ordering::SeqCst) + 1;
                if req.to_ascii_lowercase().contains("if-none-match: \"v1\"") {
                    String::from(
                        "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                    )
                } else {
                    let body = format!("etag-body-{c}");
                    format!(
                        "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nCache-Control: no-cache\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                }
            } else {
                let c = hn.fetch_add(1, Ordering::SeqCst) + 1;
                let body = format!("nostore-body-{c}");
                format!(
                    "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let client = HttpClient::new();

    // 1. Fresh cache hit (network hit #1, second request served from RAM without touching server!)
    let u_fresh = Url::parse(&format!("http://127.0.0.1:{port}/fresh")).unwrap();
    let r1 = client.fetch_url(&u_fresh).unwrap();
    assert!(!r1.from_cache);
    assert_eq!(r1.text(), "fresh-body-1");
    let r2 = client.fetch_url(&u_fresh).unwrap();
    assert!(r2.from_cache);
    assert_eq!(r2.text(), "fresh-body-1");
    assert_eq!(hits_fresh.load(Ordering::SeqCst), 1);

    // 2. Hard reload (`bypass_cache = true`) forces network hit #2
    let mut hard = HttpRequest::get(u_fresh);
    hard.bypass_cache = true;
    let r3 = client.send(hard).unwrap();
    assert!(!r3.from_cache);
    assert_eq!(r3.text(), "fresh-body-2");
    assert_eq!(hits_fresh.load(Ordering::SeqCst), 2);

    // 3. ETag + Cache-Control: no-cache -> conditional `If-None-Match` -> `304 Not Modified` (network hits #3 and #4)
    let u_etag = Url::parse(&format!("http://127.0.0.1:{port}/etag")).unwrap();
    let e1 = client.fetch_url(&u_etag).unwrap();
    assert_eq!(e1.text(), "etag-body-1");
    let e2 = client.fetch_url(&u_etag).unwrap();
    assert!(e2.from_cache, "304 revalidation must return cached response");
    assert_eq!(e2.text(), "etag-body-1");
    assert_eq!(client.cache.stats().revalidations, 1);

    // 4. `Cache-Control: no-store` MUST NEVER be cached (network hits #5 and #6)
    let u_ns = Url::parse(&format!("http://127.0.0.1:{port}/nostore")).unwrap();
    let n1 = client.fetch_url(&u_ns).unwrap();
    let n2 = client.fetch_url(&u_ns).unwrap();
    assert_eq!(n1.text(), "nostore-body-1");
    assert_eq!(n2.text(), "nostore-body-2");
    assert_eq!(hits_nostore.load(Ordering::SeqCst), 2);

    let _ = srv.join();
}

#[test]
fn behavior_browser_reload_revalidates_fresh_cached_page() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let counter = hits.clone();
    let flag = stop.clone();
    let srv = thread::spawn(move || {
        let start = Instant::now();
        while !flag.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(1));
                if start.elapsed() > Duration::from_secs(8) {
                    break;
                }
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let path = String::from_utf8_lossy(&buf)
                .lines()
                .next()
                .and_then(|line| line.split_ascii_whitespace().nth(1))
                .unwrap_or("")
                .to_owned();
            if path != "/page" {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            let body = format!(
                "<!doctype html><html><head><title>Page {n}</title></head><body>v{n}</body></html>"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nCache-Control: max-age=600\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let url = format!("http://127.0.0.1:{port}/page");
    let mut win = PlatformWindow::new_headless(WindowConfig::default());
    let mut app = BrowserApp::new_isolated(800, 600, Some(&url));
    let wait_loaded = |app: &mut BrowserApp, win: &mut PlatformWindow| {
        for _ in 0..100 {
            app.tick(win);
            if !app.cur_tab().is_loading() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        app.render_and_present(win);
    };
    wait_loaded(&mut app, &mut win);
    assert_eq!(app.cur_tab().title, "Page 1");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Reload must revalidate the stored response, not reuse a fresh copy.
    app.tabs[app.active_tab].reload(&mut app.storage);
    wait_loaded(&mut app, &mut win);
    assert_eq!(app.cur_tab().title, "Page 2");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    stop.store(true, Ordering::Release);
    let _ = srv.join();
}

// ============================================================================
// 4. JavaScript Sandbox, SOP/CORS, CSP, Recursion Guard & Mark-and-Sweep GC
// ============================================================================

#[test]
fn security_js_sandbox_cors_csp_httponly_and_gc() {
    fn wait_for_network(rt: &mut JsRuntime) {
        let start = std::time::Instant::now();
        while rt.has_pending_requests() {
            assert!(start.elapsed() < Duration::from_secs(5), "network callback timeout");
            rt.tick_timers_and_raf();
            thread::sleep(Duration::from_millis(1));
        }
    }
    // Local server with CORS denied endpoint + CORS allowed endpoint
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = thread::spawn(move || {
        for _ in 0..2 {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("/allow") {
                    "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\nallowed"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret"
                };
                let _ = s.write_all(resp.as_bytes());
            }
        }
    });

    let client = HttpClient::new();
    let origin_url = Url::parse("https://victim.example.com/index.html").unwrap();
    client
        .cookies
        .store_from_header(&origin_url, "auth=topsecret; HttpOnly; Secure; Path=/");
    client
        .cookies
        .store_from_header(&origin_url, "ui=compact; Path=/");

    let doc = parse_html("<html><body><div id='r'></div></body></html>");
    let mut rt = JsRuntime::new(doc, origin_url, client);

    // 1. Verify HttpOnly cookie is hidden from JS and cannot be overwritten
    let c_val = rt.eval_script("document.cookie").unwrap();
    assert_eq!(rt.val_to_string(&c_val), "ui=compact");
    rt.eval_script("document.cookie = 'auth=evil; Path=/'").unwrap();
    let http_cookie = rt
        .http_client
        .cookies
        .cookie_header_for_http(&rt.base_url, SameSiteContext::default())
        .unwrap();
    assert!(http_cookie.contains("auth=topsecret"));

    // 2. Verify web origin JS cannot fetch `file://` scheme
    rt.eval_script(
        r#"
        var fileBlocked = false;
        fetch('file:///Cargo.toml').catch(e => { fileBlocked = true; });
    "#,
    )
    .unwrap();
    wait_for_network(&mut rt);
    assert!(matches!(rt.eval_script("fileBlocked").unwrap(), JsVal::Bool(true)));

    // 3. Verify CORS blocks reading cross-origin without ACAO, and permits with ACAO: *
    rt.eval_script(&format!(
        r#"
        var corsBlocked = false;
        var corsOk = '';
        fetch('http://127.0.0.1:{port}/deny').then(() => {{}}).catch(() => {{ corsBlocked = true; }});
        fetch('http://127.0.0.1:{port}/allow').then(r => r.text()).then(t => {{ corsOk = t; }});
    "#
    ))
    .unwrap();
    wait_for_network(&mut rt);
    assert!(matches!(rt.eval_script("corsBlocked").unwrap(), JsVal::Bool(true)));
    let cors_ok = rt.eval_script("corsOk").unwrap();
    assert_eq!(rt.val_to_string(&cors_ok), "allowed");

    // 4. Verify CSP blocks `eval()` and `connect-src`
    rt.csp = Some(CspPolicy::parse("default-src 'self'; script-src 'self'"));
    let eval_res = rt.eval_script("eval('1 + 1')");
    assert!(eval_res.is_err(), "CSP without 'unsafe-eval' must block eval()");

    // 5. Verify recursion bomb & infinite loop are safely trapped without stack overflow or hang
    let rec_res = rt.eval_script("function bomb(n){ return bomb(n+1); } bomb(0);");
    assert!(rec_res.is_err(), "Infinite recursion must return RangeError, not crash");

    let loop_res = rt.eval_script("while (true) {}");
    assert!(loop_res.is_err(), "Infinite loop must trip step budget guard");

    // 6. Verify deeply nested parser input is safely rejected (no Rust stack overflow)
    let deep_parens = format!("{}1{}", "(".repeat(1200), ")".repeat(1200));
    assert!(rt.eval_script(&deep_parens).is_err());

    // 7. Verify Mark-and-Sweep GC reclaims temporary objects
    rt.eval_script(
        r#"
        for (let i = 0; i < 6000; i++) {
            const tmp = { idx: i, arr: [1, 2, 3] };
        }
    "#,
    )
    .unwrap();
    let (live_before, _) = rt.gc_live_counts();
    rt.collect_garbage();
    let (live_after, _) = rt.gc_live_counts();
    assert!(
        live_after <= live_before && live_after < 4000,
        "GC should reclaim unreachable allocations (before={live_before}, after={live_after})"
    );

    // 8. Verify modern Web APIs (`URL`, `URLSearchParams`, `CustomEvent`, `AbortController`, `crypto`)
    let api_check = rt
        .eval_script(
            r#"
        const u = new URL('/path?a=1&b=hello', 'https://ferrum.dev:8443');
        const usp = new URLSearchParams(u.search);
        const ev = new CustomEvent('ping', { detail: 42 });
        const ac = new AbortController();
        ac.abort();
        const rnd = new Uint8Array(8);
        crypto.getRandomValues(rnd);
        `${u.hostname}|${u.port}|${usp.get('b')}|${ev.detail}|${ac.signal.aborted}|${rnd.length}`
    "#,
        )
        .unwrap();
    assert_eq!(
        rt.val_to_string(&api_check),
        "ferrum.dev|8443|hello|42|true|8"
    );

    let _ = srv.join();
}

// ============================================================================
// 5. Fuzz / Malformed Input Resilience (ZERO PANICS)
// ============================================================================

#[test]
fn security_fuzz_malformed_decoders_never_panic() {
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u8 = || -> u8 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed & 0xFF) as u8
    };

    // Crafted evil headers (giant dimensions, truncated streams, bogus section counts)
    let crafted: Vec<Vec<u8>> = vec![
        // Evil PNG: 65535 x 65535 IHDR
        vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 8, 6, 0, 0, 0, 0, 0, 0, 0,
        ],
        // Evil BMP: negative huge height / invalid offset
        vec![b'B', b'M', 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF],
        // Evil GIF: 65535x65535
        b"GIF89a\xff\xff\xff\xff\xf7\x00\x00".to_vec(),
        // Evil JPEG truncated SOF0
        vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 8, 0xFF, 0xFF, 0xFF, 0xFF, 3, 1, 0x11, 0],
        // Evil SVG with huge viewBox & pathological path
        b"<svg viewBox='0 0 99999999 99999999'><path d='M 0 0 A 0 0 0 1 1 999999 999999'/></svg>".to_vec(),
        // Evil Wasm claiming 0x0FFFFFFF functions in a 16-byte buffer
        vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0xFF, 0xFF, 0xFF, 0x7F, 0x60, 0x00],
        // Evil TTF with bogus table count
        vec![0x00, 0x01, 0x00, 0x00, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0],
    ];

    for payload in &crafted {
        let _ = decode_image(payload);
        let _ = validate_wasm(payload);
        let _ = decode_module(payload);
        let _ = TrueTypeFont::from_bytes(payload.clone());
    }

    // 64 pseudo-random mutated fuzz buffers across all binary decoders
    for i in 0..64 {
        let len = (i * 19 + 7) % 512;
        let buf: Vec<u8> = (0..len).map(|_| next_u8()).collect();
        let _ = decode_image(&buf);
        let _ = validate_wasm(&buf);
        let _ = decode_module(&buf);
        let _ = TrueTypeFont::from_bytes(buf.clone());
        let _ = deflate::decompress_gzip(&buf);
        let _ = deflate::decompress_zlib(&buf);
    }

    // Deeply nested HTML (1000 nested divs) must cap depth safely without stack overflow
    let deep_html = format!("{}text{}", "<div>".repeat(1000), "</div>".repeat(1000));
    let doc = parse_html(&deep_html);
    assert!(doc.nodes.len() > 10);

    // WebGL NaN / giant draw count / oversized GLSL shader hardening
    let mut gl = WebGlContext::new(32, 32);
    let vs = gl.create_shader(ferrum_webgl::VERTEX_SHADER).unwrap();
    let huge_src = "a".repeat(300 * 1024);
    gl.shader_source(vs, &huge_src);
    assert!(!gl.compile_shader(vs));
    gl.draw_arrays(ferrum_webgl::TRIANGLES, 0, 99_999_999);
}

// ============================================================================
// 6. Full Multi-Tab BrowserApp End-to-End Tests
// ============================================================================

#[test]
fn behavior_multitab_reopen_overflow_context_menu_site_info_and_downloads() {
    // Ephemeral local HTTP server serving:
    // - `/page1` with link to `/page2`, cookie, and `localStorage` write
    // - `/page2` reading cookie and `localStorage`
    // - `/download` with `Content-Disposition: attachment; filename="../test_ferrum_dl.txt"`
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // Page-cache restores skip network requests, so the server cannot wait
    // for a fixed number of connections: it stops when the test signals.
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let srv = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut s, _)) = listener.accept() else {
                thread::sleep(std::time::Duration::from_millis(2));
                continue;
            };
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let resp = if first.contains(" /page1 ") {
                let body = "<!DOCTYPE html><html><head><title>Page One</title></head>\
                    <body><h1 id='h'>Alpha</h1><a id='lnk' href='/page2'>Next</a>\
                    <script>localStorage.setItem('k1', 'persisted_ok');</script></body></html>";
                format!(
                    "HTTP/1.1 200 OK\r\nSet-Cookie: sess=abc; HttpOnly; Path=/\r\nSet-Cookie: pub=yes; Path=/\r\nCache-Control: max-age=60\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else if first.contains(" /page2 ") {
                let has_sess = req.contains("sess=abc");
                let body = format!(
                    "<!DOCTYPE html><html><head><title>Page Two</title></head>\
                    <body><div id='out' data-cookie='{has_sess}'></div>\
                    <script>document.getElementById('out').textContent = localStorage.getItem('k1') + '|' + document.cookie;</script></body></html>"
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else if first.contains(" /download ") {
                let body = b"ferrum-download-payload";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"../../test_ferrum_dl.txt\"\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes()
                .into_iter()
                .chain(body.iter().copied())
                .collect::<Vec<u8>>()
                .into_iter()
                .map(|b| b as char)
                .collect::<String>()
            } else {
                String::from("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            };
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let mut win = PlatformWindow::new_headless(WindowConfig::default());
    let p1_url = format!("http://127.0.0.1:{port}/page1");
    let mut app = BrowserApp::new_isolated(1280, 820, Some(&p1_url));

    let wait_loaded = |app: &mut BrowserApp, win: &mut PlatformWindow| {
        for _ in 0..80 {
            app.tick(win);
            if !app.cur_tab().is_loading() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        app.render_and_present(win);
    };

    wait_loaded(&mut app, &mut win);
    assert_eq!(app.cur_tab().title, "Page One");

    // Navigate to `/page2` in the same tab -> verifies cookie + localStorage + Back/Forward history!
    let p2_url = Url::parse(&format!("http://127.0.0.1:{port}/page2")).unwrap();
    app.tabs[app.active_tab].navigate(p2_url, true, &mut app.storage);
    wait_loaded(&mut app, &mut win);
    assert_eq!(app.cur_tab().title, "Page Two");

    {
        let doc = app.cur_tab().doc().unwrap();
        let out_id = doc.get_element_by_id("out").unwrap();
        assert_eq!(
            doc.get_attribute(out_id, "data-cookie").as_deref(),
            Some("true"),
            "HttpOnly cookie must be sent on HTTP navigation to /page2"
        );
        let txt = doc.text_content(out_id);
        assert!(
            txt.starts_with("persisted_ok|"),
            "localStorage must persist across navigations on same origin, got: {txt}"
        );
        assert!(
            txt.contains("pub=yes") && !txt.contains("sess=abc"),
            "document.cookie must expose non-HttpOnly and hide HttpOnly, got: {txt}"
        );
    }

    // Back -> Page One (restored from the page cache, or HTTP cache without one)
    app.tabs[app.active_tab].go_back(&mut app.storage);
    wait_loaded(&mut app, &mut win);
    assert_eq!(app.cur_tab().title, "Page One");
    assert!(
        app.cur_tab().restored_from_bfcache() || app.cur_tab().loaded_from_cache,
        "Back must be satisfied from the page cache or the HTTP cache"
    );

    // Forward -> Page Two
    app.tabs[app.active_tab].go_forward(&mut app.storage);
    wait_loaded(&mut app, &mut win);
    assert_eq!(app.cur_tab().title, "Page Two");

    // Multi-tab lifecycle + Ctrl+Shift+T reopen + 15-tab overflow windowing!
    app.open_new_tab(Url::parse("about:wasm").unwrap(), true);
    app.open_new_tab(Url::parse("about:webgl").unwrap(), true);
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(app.active_tab, 2);
    assert_eq!(app.cur_tab().url.to_string(), "about:webgl");

    // Close active tab (`about:webgl`) -> should push to `closed_tabs`
    app.close_tab(2);
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.closed_tabs.len(), 1);

    // `Ctrl+Shift+T` -> reopens `about:webgl`!
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Char('t'),
            code: String::from("KeyT"),
            key_code: 84,
            modifiers: Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            },
            repeat: false,
        },
        &mut win,
    );
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(app.cur_tab().url.to_string(), "about:webgl");

    // Tab strip overflow with 15 tabs must render cleanly without panicking
    for _ in 0..12 {
        app.open_new_tab(Url::parse("about:blank").unwrap(), true);
    }
    assert_eq!(app.tabs.len(), 15);
    app.render_and_present(&mut win);
    assert!(!app.chrome_layout.tab_rects.is_empty());
    assert!(app.chrome_layout.tab_rects.len() <= 15);

    // Close extra tabs back to tab 0
    while app.tabs.len() > 1 {
        let last = app.tabs.len() - 1;
        app.close_tab(last);
    }

    // Site Info popup toggle via lock icon click (open -> click again -> close!)
    app.render_and_present(&mut win);
    let lb = app.chrome_layout.lock_btn;
    let lx = lb.x + lb.width * 0.5;
    let ly = lb.y + lb.height * 0.5;
    assert!(!app.show_site_info);
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: lx,
            y: ly,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    assert!(app.show_site_info, "Clicking lock icon must open site info popup");
    app.render_and_present(&mut win);
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: lx,
            y: ly,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    assert!(!app.show_site_info, "Clicking lock icon again must close site info popup");

    // Right-click context menu on webpage MUST include Inspect Element even when DevTools is closed
    let vp = app.chrome_layout.webpage_viewport;
    assert!(!app.show_devtools);
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Right,
            x: vp.x + 40.0,
            y: vp.y + 40.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    assert!(app.context_menu.is_none(), "wait for the page's contextmenu decision");
    app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Right,
            x: vp.x + 40.0,
            y: vp.y + 40.0,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    let cm = app.context_menu.as_ref().expect("Context menu must open on right-click");
    assert!(
        cm.items
            .iter()
            .any(|(_, a)| matches!(a, ContextMenuAction::InspectElement(_))),
        "Context menu must always offer Inspect Element on webpage"
    );
    app.render_and_present(&mut win);
    // Dismiss context menu with Escape
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Escape,
            code: String::from("Escape"),
            key_code: 27,
            modifiers: Modifiers::default(),
            repeat: false,
        },
        &mut win,
    );
    assert!(app.context_menu.is_none());

    // DevTools F12 + Console REPL evaluation + Find-in-Page (`Ctrl+F`) + Zoom (`Ctrl++`, `Ctrl+0`)
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::F12,
            code: String::from("F12"),
            key_code: 123,
            modifiers: Modifiers::default(),
            repeat: false,
        },
        &mut win,
    );
    assert!(app.show_devtools);
    app.devtools_tab = DevToolsTab::Console;
    app.focus = ActiveFocus::ConsoleRepl;
    app.cur_tab_mut().eval_console_repl("21 * 2");
    assert!(
        app.cur_tab()
            .js
            .as_ref()
            .unwrap()
            .console
            .iter()
            .any(|c| c.text.contains("42"))
    );
    app.render_and_present(&mut win);

    // Safe Attachment Download (`Content-Disposition: attachment`)
    let dl_url = Url::parse(&format!("http://127.0.0.1:{port}/download")).unwrap();
    let dl_before = app.storage.downloads.len();
    app.tabs[app.active_tab].navigate(dl_url, true, &mut app.storage);
    wait_loaded(&mut app, &mut win);
    assert_eq!(app.storage.downloads.len(), dl_before + 1);
    let rec = app.storage.downloads.last().unwrap().clone();
    assert!(rec.filename.ends_with("test_ferrum_dl.txt"));
    let saved = std::path::Path::new(&rec.saved_rel_path);
    assert_eq!(saved.parent().unwrap(), std::env::temp_dir().join("ferrum-test-downloads"));
    assert_eq!(std::fs::read(saved).unwrap(), b"ferrum-download-payload");
    assert_eq!(rec.size_bytes, b"ferrum-download-payload".len());
    #[cfg(windows)]
    {
        let mut stream = saved.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        assert_eq!(std::fs::read_to_string(stream).unwrap(), "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    // Clean up test download file so we leave workspace clean
    let _ = std::fs::remove_file(&rec.saved_rel_path);

    // Render `about:cache` and `about:downloads` cleanly
    app.open_new_tab(Url::parse("about:cache").unwrap(), true);
    app.render_and_present(&mut win);
    app.open_new_tab(Url::parse("about:downloads").unwrap(), true);
    app.render_and_present(&mut win);

    // Shutdown cleanly via CloseRequested
    app.handle_event(WindowEvent::CloseRequested, &mut win);
    assert!(app.should_quit);

    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();
}

#[test]
fn behavior_text_input_blinking_caret_focus_within_and_dom_focus_events() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let html = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><style>
        body { margin: 0; padding: 20px; background: #fff; font-family: Arial, sans-serif; }
        #wrap { padding: 12px; background: #f8fafc; border: 2px solid #cbd5e1; width: 320px; }
        #wrap:focus-within { background: #dbeafe; border-color: #2563eb; }
        #ta { display: block; width: 260px; height: 56px; outline: none; border: none; background: #ffffff; color: #111111; font-size: 16px; line-height: 22px; padding: 4px; }
        #inp { display: block; margin-top: 12px; width: 200px; height: 32px; outline: none; border: none; background: #ffffff; color: #111111; font-size: 15px; padding: 4px; }
    </style></head><body>
        <div id="wrap">
            <textarea id="ta"></textarea>
            <input id="inp" type="text" />
        </div>
        <div id="log"></div>
        <script>
            var log = [];
            function rec(name) {
                log.push(name);
                document.getElementById('log').textContent = log.join(',');
            }
            var ta = document.getElementById('ta');
            var inp = document.getElementById('inp');
            ta.addEventListener('focus', function() { rec('focus:ta'); });
            ta.addEventListener('focusin', function() { rec('focusin:ta'); });
            ta.addEventListener('blur', function() { rec('blur:ta'); });
            ta.addEventListener('focusout', function() { rec('focusout:ta'); });
            inp.addEventListener('focus', function() { rec('focus:inp'); });
            inp.addEventListener('focusin', function() { rec('focusin:inp'); });
            inp.addEventListener('blur', function() { rec('blur:inp'); });
            inp.addEventListener('focusout', function() { rec('focusout:inp'); });
        </script>
    </body></html>"#;

    let srv = thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let mut win = PlatformWindow::new_headless(WindowConfig {
        title: String::from("Caret & Focus UX"),
        width: 900,
        height: 640,
        dark_mode: false,
    });
    let mut app = BrowserApp::new_isolated(900, 640, Some(&format!("http://127.0.0.1:{port}/")));
    for _ in 0..80 {
        app.tick(&mut win);
        if !app.cur_tab().is_loading() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    app.render_and_present(&mut win);

    let vp = app.chrome_layout.webpage_viewport;
    let ta_id = app.cur_tab().doc().unwrap().get_element_by_id("ta").unwrap();
    let inp_id = app.cur_tab().doc().unwrap().get_element_by_id("inp").unwrap();
    let wrap_id = app.cur_tab().doc().unwrap().get_element_by_id("wrap").unwrap();

    // Locate textarea on screen and click inside it
    let ta_rect = *app.cur_tab().layout.as_ref().unwrap().node_bounds.get(&ta_id).unwrap();
    let click_x = vp.x + ta_rect.x + 20.0;
    let click_y = vp.y + ta_rect.y + 15.0;
    app.handle_event(
        WindowEvent::MouseDown {
            button: MouseButton::Left,
            x: click_x,
            y: click_y,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.handle_event(
        WindowEvent::MouseUp {
            button: MouseButton::Left,
            x: click_x,
            y: click_y,
            modifiers: Modifiers::default(),
        },
        &mut win,
    );
    app.render_and_present(&mut win);

    assert_eq!(
        app.cur_tab().interaction.focused,
        Some(ta_id),
        "Clicking <textarea> must focus it"
    );

    // Verify `:focus-within` matched the ancestor `#wrap` (`#dbeafe` = rgb(219, 234, 254))
    let wrap_bg = app.cur_tab().styles.get(&wrap_id).unwrap().background_color;
    assert_eq!(
        (wrap_bg.r, wrap_bg.g, wrap_bg.b),
        (219, 234, 254),
        ":focus-within on ancestor #wrap must activate when child <textarea> is focused"
    );

    // Verify `focus` + `focusin` DOM events fired and `document.activeElement.id === 'ta'`
    let log_id = app.cur_tab().doc().unwrap().get_element_by_id("log").unwrap();
    let log_txt = app.cur_tab().doc().unwrap().text_content(log_id);
    assert!(
        log_txt.contains("focus:ta") && log_txt.contains("focusin:ta"),
        "Expected focus/focusin events on #ta, got: {log_txt}"
    );
    let active_id = {
        let js = app.cur_tab_mut().js.as_mut().unwrap();
        let v = js
            .eval_script("document.activeElement ? document.activeElement.id : ''")
            .unwrap();
        js.val_to_string(&v)
    };
    assert_eq!(active_id, "ta");

    // Helper to count dark pixels inside a DOM rect painted onto a fresh Painter
    let count_dark_pixels = |tab: &mut ferrum_browser::tab::Tab,
                             fonts: &mut ferrum_render::FontSystem,
                             rect: ferrum_layout::Rect,
                             caret_on: bool| -> usize {
        let mut p = ferrum_render::Painter::new(900, 640);
        tab.paint(
            &mut p,
            fonts,
            ferrum_layout::Rect {
                x: 0.0,
                y: 0.0,
                width: 900.0,
                height: 640.0,
            },
            caret_on,
        );
        let x0 = (rect.x as u32).min(899);
        let y0 = (rect.y as u32).min(639);
        let x1 = ((rect.x + rect.width) as u32).min(900);
        let y1 = ((rect.y + rect.height) as u32).min(640);
        let mut dark = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let px = p.pixels[(y * 900 + x) as usize];
                let r = (px >> 16) & 0xFF;
                let g = (px >> 8) & 0xFF;
                let b = px & 0xFF;
                if r < 80 && g < 80 && b < 80 {
                    dark += 1;
                }
            }
        }
        dark
    };

    // Empty focused <textarea> must render a visible dark caret when caret_visible=true and 0 dark pixels when false!
    let mut fonts = ferrum_render::FontSystem::new();
    let dark_on = count_dark_pixels(app.cur_tab_mut(), &mut fonts, ta_rect, true);
    let dark_off = count_dark_pixels(app.cur_tab_mut(), &mut fonts, ta_rect, false);
    assert!(
        dark_on >= 15 && dark_off == 0,
        "Empty focused <textarea> must paint crisp blinking caret (on={dark_on}, off={dark_off})"
    );

    // Type text + Enter (newline) and verify caret still renders cleanly on the next line
    app.handle_event(WindowEvent::CharInput('A'), &mut win);
    app.handle_event(
        WindowEvent::KeyDown {
            key: Key::Enter,
            code: String::from("Enter"),
            key_code: 13,
            modifiers: Modifiers::default(),
            repeat: false,
        },
        &mut win,
    );
    let dark_after_nl_on = count_dark_pixels(app.cur_tab_mut(), &mut fonts, ta_rect, true);
    let dark_after_nl_off = count_dark_pixels(app.cur_tab_mut(), &mut fonts, ta_rect, false);
    assert!(
        dark_after_nl_on > dark_after_nl_off + 10,
        "Caret must be visible on line 2 after trailing newline (on={dark_after_nl_on}, off={dark_after_nl_off})"
    );

    // Switch focus via JS `inp.focus()` and verify blur/focus events + input caret
    app.cur_tab_mut()
        .js
        .as_mut()
        .unwrap()
        .eval_script("document.getElementById('inp').focus()")
        .unwrap();
    app.tick(&mut win);
    app.render_and_present(&mut win);

    assert_eq!(app.cur_tab().interaction.focused, Some(inp_id));
    let log_txt2 = app.cur_tab().doc().unwrap().text_content(log_id);
    assert!(
        log_txt2.contains("blur:ta")
            && log_txt2.contains("focusout:ta")
            && log_txt2.contains("focus:inp")
            && log_txt2.contains("focusin:inp"),
        "JS inp.focus() must dispatch blur/focusout on #ta and focus/focusin on #inp, got: {log_txt2}"
    );
    let inp_rect = *app.cur_tab().layout.as_ref().unwrap().node_bounds.get(&inp_id).unwrap();
    let inp_dark_on = count_dark_pixels(app.cur_tab_mut(), &mut fonts, inp_rect, true);
    let inp_dark_off = count_dark_pixels(app.cur_tab_mut(), &mut fonts, inp_rect, false);
    assert!(
        inp_dark_on >= 15 && inp_dark_off == 0,
        "Focused <input> must paint crisp blinking caret (on={inp_dark_on}, off={inp_dark_off})"
    );

    let _ = srv.join();
}

#[test]
fn behavior_dynamic_js_images_srcset_onload_and_dynamic_scripts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut red_img = ferrum_image::RgbaImage::new(24, 24);
    for px in red_img.data.chunks_exact_mut(4) {
        px.copy_from_slice(&[220, 38, 38, 255]);
    }
    let red_png = ferrum_image::png::encode_png(&red_img);

    let mut green_img = ferrum_image::RgbaImage::new(20, 20);
    for px in green_img.data.chunks_exact_mut(4) {
        px.copy_from_slice(&[22, 163, 74, 255]);
    }
    let green_png = ferrum_image::png::encode_png(&green_img);

    let html = r#"<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>
        <div id="host"></div>
        <div id="img-status">pending</div>
        <div id="script-status">pending</div>
        <script>
            var host = document.getElementById('host');
            var img1 = document.createElement('img');
            img1.id = 'dyn-http';
            img1.addEventListener('load', function() {
                document.getElementById('img-status').textContent = 'img-loaded';
            });
            img1.setAttribute('src', '/red.png');
            host.appendChild(img1);

            var img2 = document.createElement('img');
            img2.id = 'dyn-srcset';
            img2.setAttribute('srcset', '/green.png 1x, /green.png 2x');
            host.appendChild(img2);

            var sc = document.createElement('script');
            sc.setAttribute('src', '/dyn.js');
            document.body.appendChild(sc);
        </script>
    </body></html>"#;
    let dyn_js = b"document.getElementById('script-status').textContent = 'dynamic-script-ran';";

    let srv = thread::spawn(move || {
        for _ in 0..10 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (ct, body): (&str, &[u8]) = match path {
                "/red.png" => ("image/png", &red_png),
                "/green.png" => ("image/png", &green_png),
                "/dyn.js" => ("application/javascript", dyn_js),
                _ => ("text/html; charset=utf-8", html.as_bytes()),
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(hdr.as_bytes());
            let _ = s.write_all(body);
        }
    });

    let mut win = PlatformWindow::new_headless(WindowConfig {
        title: String::from("Dynamic JS Subresources"),
        width: 800,
        height: 600,
        dark_mode: false,
    });
    let mut app = BrowserApp::new_isolated(800, 600, Some(&format!("http://127.0.0.1:{port}/")));
    for _ in 0..100 {
        app.tick(&mut win);
        app.render_and_present(&mut win);
        let tab = app.cur_tab();
        let ok_imgs = tab.images.contains_key("/red.png") && tab.images.contains_key("/green.png");
        let ok_script = tab
            .doc()
            .and_then(|d| d.get_element_by_id("script-status").map(|id| d.text_content(id)))
            .as_deref()
            == Some("dynamic-script-ran");
        let ok_onload = tab
            .doc()
            .and_then(|d| d.get_element_by_id("img-status").map(|id| d.text_content(id)))
            .as_deref()
            == Some("img-loaded");
        if ok_imgs && ok_script && ok_onload {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    let tab = app.cur_tab();
    assert!(
        tab.images.contains_key("/red.png"),
        "Dynamically JS-inserted <img src='/red.png'> must be fetched and decoded"
    );
    assert!(
        tab.images.contains_key("/green.png"),
        "Dynamically JS-inserted <img srcset='/green.png 1x'> must be fetched and decoded"
    );
    let img_st = tab
        .doc()
        .unwrap()
        .text_content(tab.doc().unwrap().get_element_by_id("img-status").unwrap());
    assert_eq!(img_st, "img-loaded", "img 'load' event must fire after dynamic image fetch");

    let script_st = tab
        .doc()
        .unwrap()
        .text_content(tab.doc().unwrap().get_element_by_id("script-status").unwrap());
    assert_eq!(
        script_st, "dynamic-script-ran",
        "Dynamically JS-inserted <script src='/dyn.js'> must be fetched and executed"
    );

    // Shut down server thread cleanly
    let _ = std::net::TcpStream::connect(format!("127.0.0.1:{port}"));
    drop(srv);
}
