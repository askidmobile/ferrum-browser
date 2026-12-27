//! T-017: processed-resource cache reuse across navigations/reloads.
//!
//! Uses a local HTTP fixture with no validators so the test exercises the
//! processed layer (image decode, CSS parse, font decode, classic script
//! PreParsedScript), not the HTTP byte cache.

use ferrum_browser::app::BrowserApp;
use ferrum_browser::resource_cache;
use ferrum_image::RgbaImage;
use ferrum_platform::{PlatformWindow, WindowConfig};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

fn words(values: &[u16]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_be_bytes()).collect()
}

/// Minimal valid WOFF2 (same fixture as tests/web_fonts.rs).
fn triangle_font() -> Vec<u8> {
    let mut head = vec![0; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[4..8].copy_from_slice(&words(&[800, (-200i16) as u16]));
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
    let maxp = words(&[1, 0, 2]);
    let cmap = words(&[
        0, 1, 3, 10, 0, 12, 12, 0, 0, 28, 0, 0, 0, 1, 0, 65, 0, 65, 0, 1,
    ]);
    let hmtx = vec![3, 1, 244, 1, 244];
    let mut glyf = words(&[0, 0, 2, 0]);
    for len in [4u32, 1, 3, 5, 0, 4, 0] {
        glyf.extend(len.to_be_bytes());
    }
    glyf.extend(words(&[0, 1]));
    glyf.extend([3, 0, 13, 94, 0, 144, 199, 187, 0, 0, 0, 0, 0]);
    let mut fvar = words(&[1, 0, 16, 2, 1, 20, 0, 8]);
    fvar.extend(b"wght");
    fvar.extend(words(&[400, 0, 400, 0, 800, 0, 0, 256]));
    let mut gvar = words(&[1, 0, 1, 0, 0, 26, 2, 0, 0, 26, 0, 0, 10]);
    gvar.extend(words(&[1, 10, 9, 0x8000, 0x4000]));
    gvar.extend([6, 0, 100, 50, 0, 100, 0, 0, 0x86, 0]);

    let mut bytes = vec![0; 48];
    bytes[..4].copy_from_slice(b"wOF2");
    bytes[4..8].copy_from_slice(&65536u32.to_be_bytes());
    bytes[12..14].copy_from_slice(&9u16.to_be_bytes());
    let mut raw = Vec::new();
    let mut total = 12 + 16 * 9;
    for (code, table, transformed) in [
        (0, cmap, None),
        (1, head, None),
        (2, hhea, None),
        (67, hmtx, Some(8)),
        (4, maxp, None),
        (10, glyf, Some(22)),
        (11, vec![], Some(6)),
        (47, fvar, None),
        (48, gvar, None),
    ] {
        let len = transformed.unwrap_or(table.len());
        total += len.next_multiple_of(4);
        bytes.extend([code, len as u8]);
        if transformed.is_some() {
            bytes.push(table.len() as u8);
        }
        raw.extend(table);
    }
    let block = (((raw.len() as u32 - 1) << 4) | (1 << 20)).to_le_bytes();
    bytes[16..20].copy_from_slice(&(total as u32).to_be_bytes());
    bytes[20..24].copy_from_slice(&(raw.len() as u32 + 4).to_be_bytes());
    bytes.extend_from_slice(&block[..3]);
    bytes.extend(raw);
    bytes.push(3);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let size = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&size.to_be_bytes());
    bytes
}

fn http_response(content_type: &str, extra_headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

struct Server {
    base: String,
    stop: Arc<AtomicBool>,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    version: Arc<AtomicUsize>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let version = Arc::new(AtomicUsize::new(0));
        let stop_srv = Arc::clone(&stop);
        let hits_srv = Arc::clone(&hits);
        let version_srv = Arc::clone(&version);
        let handle = thread::spawn(move || {
            let mut clients = Vec::new();
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        conn.set_nonblocking(false).unwrap();
                        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                        let hits = Arc::clone(&hits_srv);
                        let version = Arc::clone(&version_srv);
                        clients.push(thread::spawn(move || {
                            let mut input = BufReader::new(&conn);
                            let mut request_line = String::new();
                            loop {
                                let mut line = String::new();
                                if input.read_line(&mut line).unwrap_or(0) == 0 {
                                    return;
                                }
                                if request_line.is_empty() {
                                    request_line = line.clone();
                                }
                                if line == "\r\n" {
                                    break;
                                }
                            }
                            let path = request_line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .to_owned();
                            *hits.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                            let v = version.load(Ordering::Relaxed);
                            let resp = match path.as_str() {
                                "/" => http_response(
                                    "text/html; charset=utf-8",
                                    "",
                                    br#"<!doctype html><html><head><link rel="stylesheet" href="/site.css"></head><body><div id="box">AAA</div><img id="pic" src="/img.png" width="8" height="8"><script src="/app.js"></script></body></html>"#,
                                ),
                                "/site.css" => {
                                    let color = if v == 0 { "rgb(1, 2, 3)" } else { "rgb(4, 5, 6)" };
                                    let body = format!(
                                        "@font-face {{ font-family: \"CacheTri\"; src: url(\"/font.woff2\"); }}\nbody {{ font-family: \"CacheTri\", sans-serif; color: {color}; }}\n"
                                    );
                                    http_response("text/css", "", body.as_bytes())
                                }
                                "/app.js" => {
                                    let code = if v == 0 {
                                        "globalThis.__runs = (globalThis.__runs || 0) + 1;\ndocument.documentElement.dataset.prior = String(typeof globalThis.__marker);\nglobalThis.__marker = 'set';\ndocument.documentElement.dataset.jsVersion = 'v1';\n"
                                    } else {
                                        "globalThis.__runs = (globalThis.__runs || 0) + 1;\ndocument.documentElement.dataset.prior = String(typeof globalThis.__marker);\nglobalThis.__marker = 'set';\ndocument.documentElement.dataset.jsVersion = 'v2';\n"
                                    };
                                    http_response("application/javascript", "", code.as_bytes())
                                }
                                "/img.png" => {
                                    let mut img = RgbaImage::new(4, 4);
                                    let px_color = if v == 0 {
                                        [255, 0, 0, 255]
                                    } else {
                                        [0, 0, 255, 255]
                                    };
                                    for px in img.data.chunks_exact_mut(4) {
                                        px.copy_from_slice(&px_color);
                                    }
                                    http_response("image/png", "", &img.encode_png())
                                }
                                "/font.woff2" => http_response(
                                    "font/woff2",
                                    "Access-Control-Allow-Origin: *\r\n",
                                    &triangle_font(),
                                ),
                                "/no-store-page.html" => {
                                    let mut body = String::from(
                                        "<!doctype html><html><body>\
                                         <script src=\"/no-store-block.js\"></script><script>",
                                    );
                                    for i in 0..400 {
                                        body.push_str(&format!(
                                            "globalThis.__noStoreInline = {i};\n"
                                        ));
                                    }
                                    body.push_str("</script></body></html>");
                                    http_response(
                                        "text/html; charset=utf-8",
                                        "Cache-Control: no-store\r\n",
                                        body.as_bytes(),
                                    )
                                }
                                "/no-store-block.js" => http_response(
                                    "application/javascript",
                                    "Cache-Control: no-store\r\n",
                                    b"globalThis.__noStoreBlock = 1;\n",
                                ),
                                _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                            };
                            let _ = conn.write_all(&resp);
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
            version,
            handle: Some(handle),
        }
    }

    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    fn set_version(&self, version: usize) {
        self.version.store(version, Ordering::Relaxed);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.base.trim_start_matches("http://"));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Page {
    app: BrowserApp,
    window: PlatformWindow,
}

impl Page {
    fn open(url: &str) -> Self {
        let window = PlatformWindow::new_headless(WindowConfig {
            width: 960,
            height: 680,
            ..Default::default()
        });
        let app = BrowserApp::new_isolated(960, 680, Some(url));
        let mut page = Self { app, window };
        page.wait_settled();
        page
    }

    fn tick(&mut self) {
        self.app.tick(&mut self.window);
        if self.app.needs_redraw {
            self.app.render_and_present(&mut self.window);
        }
    }

    fn wait_settled(&mut self) {
        let start = Instant::now();
        let mut quiet = 0;
        while quiet < 6 {
            self.tick();
            if self.app.cur_tab().is_loading() {
                quiet = 0;
            } else {
                quiet += 1;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "page load stalled: title={:?}",
                self.app.cur_tab().title
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, expression: &str) -> String {
        let out = {
            let js = self.app.cur_tab_mut().js.as_mut().expect("JS runtime");
            let value = js
                .eval_script(expression)
                .unwrap_or_else(|e| panic!("JS eval failed: {e}: {expression}"));
            js.val_to_string(&value)
        };
        self.tick();
        out
    }
}

/// Polls one scope until `ready` accepts its snapshot. Miss counters advance
/// at lookup time, before the worker stores the processed artifact, so a
/// predicate that later asserts on `entries` must wait for the entries
/// themselves rather than only for the miss counters.
fn wait_for_stats(
    page: &mut Page,
    scope: u64,
    what: &str,
    ready: impl Fn(&resource_cache::CacheStats) -> bool,
) -> resource_cache::CacheStats {
    let start = Instant::now();
    loop {
        page.tick();
        let stats = resource_cache::stats_for_scope(scope);
        if ready(&stats) {
            return stats;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}: {stats:?} loading={}",
            page.app.cur_tab().is_loading()
        );
        thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn reload_reuses_processed_resources_and_changed_content_invalidates() {
    let server = Server::start();
    let url = format!("{}/", server.base);
    let mut page = Page::open(&url);
    let scope = page.app.storage.resource_cache_scope();

    let first = wait_for_stats(&mut page, scope, "initial processed entries", |s| {
        s.image_misses >= 1
            && s.style_misses >= 1
            && s.script_misses >= 1
            && s.font_misses >= 1
            && s.entries >= 4
    });
    assert_eq!(page.eval("document.documentElement.dataset.jsVersion"), "v1");
    assert_eq!(
        page.eval("document.documentElement.dataset.prior"),
        "undefined"
    );
    assert_eq!(
        page.eval("getComputedStyle(document.body).color"),
        "rgb(1, 2, 3)"
    );
    let red = page
        .app
        .cur_tab()
        .images
        .get("/img.png")
        .expect("image decoded");
    assert_eq!(red.get_pixel(0, 0), [255, 0, 0, 255]);
    assert_eq!(
        first.entries, 4,
        "image+style+script+font cached, got {}",
        first.entries
    );

    // Soft reload with identical bytes: every processed resource is reused.
    page.wait_settled();
    page.app.tabs[0].reload(&mut page.app.storage);
    let second = wait_for_stats(&mut page, scope, "reload cache hits", |s| {
        s.image_hits > first.image_hits
            && s.style_hits > first.style_hits
            && s.script_hits > first.script_hits
            && s.font_hits > first.font_hits
    });
    assert_eq!(second.image_misses, first.image_misses);
    assert_eq!(second.style_misses, first.style_misses);
    assert_eq!(second.script_misses, first.script_misses);
    assert_eq!(second.font_misses, first.font_misses);
    assert_eq!(page.eval("document.documentElement.dataset.jsVersion"), "v1");
    assert_eq!(
        page.eval("document.documentElement.dataset.prior"),
        "undefined",
        "cached AST must execute in a fresh realm on reload"
    );
    assert_eq!(
        page.eval("globalThis.__runs"),
        "1",
        "cached script side effects must not carry over"
    );

    // Changed server representation: hard reload must not serve stale data.
    page.wait_settled();
    server.set_version(1);
    page.app.tabs[0].reload_bypass_cache(&mut page.app.storage);
    let third = wait_for_stats(&mut page, scope, "changed resource misses", |s| {
        s.image_misses > second.image_misses
            && s.style_misses > second.style_misses
            && s.script_misses > second.script_misses
            && s.entries >= second.entries + 3
    });
    assert_eq!(
        third.entries,
        second.entries + 3,
        "changed image/style/script add new representations (old variants stay bounded): {} -> {}",
        second.entries,
        third.entries
    );
    page.wait_settled();
    assert_eq!(page.eval("document.documentElement.dataset.jsVersion"), "v2");
    assert_eq!(
        page.eval("getComputedStyle(document.body).color"),
        "rgb(4, 5, 6)"
    );
    let blue = page
        .app
        .cur_tab()
        .images
        .get("/img.png")
        .expect("changed image decoded");
    assert_eq!(blue.get_pixel(0, 0), [0, 0, 255, 255]);

    // Hard reload with identical bytes still reuses processed output.
    page.wait_settled();
    page.app.tabs[0].reload_bypass_cache(&mut page.app.storage);
    let fourth = wait_for_stats(&mut page, scope, "bypass same-bytes hits", |s| {
        s.image_hits > third.image_hits
            && s.style_hits > third.style_hits
            && s.script_hits > third.script_hits
    });
    assert_eq!(fourth.image_misses, third.image_misses);
    assert_eq!(fourth.style_misses, third.style_misses);
    assert_eq!(fourth.script_misses, third.script_misses);
    page.wait_settled();
    assert_eq!(page.eval("document.documentElement.dataset.jsVersion"), "v2");
    assert!(server.hits("/site.css") >= 3);
    assert!(server.hits("/app.js") >= 3);
    assert!(server.hits("/img.png") >= 3);
    assert!(server.hits("/font.woff2") >= 2);
}

#[test]
fn inline_scripts_of_no_store_documents_are_not_cached() {
    let server = Server::start();
    let url = format!("{}/no-store-page.html", server.base);
    let mut page = Page::open(&url);
    let scope = page.app.storage.resource_cache_scope();
    page.wait_settled();
    assert_eq!(
        page.eval("String(globalThis.__noStoreInline)"),
        "399",
        "the document's inline script must still execute"
    );
    let stats = resource_cache::stats_for_scope(scope);
    assert_eq!(stats.entries, 0, "no-store document resources stay out of cache");
    assert_eq!(stats.script_hits, 0);
    assert_eq!(stats.script_misses, 0, "no-store skips the inline lookup too");

    page.app.tabs[0].reload(&mut page.app.storage);
    page.wait_settled();
    assert_eq!(page.eval("String(globalThis.__noStoreInline)"), "399");
    let again = resource_cache::stats_for_scope(scope);
    assert_eq!(again.entries, 0);
    assert_eq!(again.script_hits, 0);
    assert_eq!(again.script_misses, 0);
}

#[test]
fn tabs_in_one_session_share_processed_entries() {
    let server = Server::start();
    let url = format!("{}/", server.base);
    let mut page = Page::open(&url);
    let scope = page.app.storage.resource_cache_scope();
    let first = wait_for_stats(&mut page, scope, "first tab processed entries", |s| {
        s.image_misses >= 1
            && s.style_misses >= 1
            && s.script_misses >= 1
            && s.font_misses >= 1
            && s.entries >= 4
    });
    assert_eq!(page.app.tabs.len(), 1);

    page.app
        .open_new_tab(ferrum_net::Url::parse(&url).unwrap(), true);
    page.wait_settled();
    let second = wait_for_stats(&mut page, scope, "second tab processed hits", |s| {
        s.image_hits > first.image_hits
            && s.style_hits > first.style_hits
            && s.script_hits > first.script_hits
            && s.font_hits > first.font_hits
    });
    assert_eq!(second.image_misses, first.image_misses);
    assert_eq!(second.style_misses, first.style_misses);
    assert_eq!(second.script_misses, first.script_misses);
    assert_eq!(second.font_misses, first.font_misses);
    assert_eq!(
        page.eval("document.documentElement.dataset.prior"),
        "undefined",
        "the second tab evaluates the cached AST in its own fresh realm"
    );
    assert_eq!(page.eval("globalThis.__runs"), "1");
}

#[test]
fn isolated_sessions_do_not_share_processed_entries() {
    let server = Server::start();
    let url = format!("{}/", server.base);
    let mut first = Page::open(&url);
    let scope_a = first.app.storage.resource_cache_scope();
    wait_for_stats(&mut first, scope_a, "first session entries", |s| {
        s.image_misses >= 1
            && s.style_misses >= 1
            && s.script_misses >= 1
            && s.entries >= 3
    });

    let mut second = Page::open(&url);
    let scope_b = second.app.storage.resource_cache_scope();
    assert_ne!(scope_a, scope_b);
    let b = wait_for_stats(&mut second, scope_b, "second session entries", |s| {
        s.image_misses >= 1
            && s.style_misses >= 1
            && s.script_misses >= 1
            && s.entries >= 3
    });
    assert_eq!(b.image_hits, 0, "a separate isolated session must not reuse another session's cache");
    assert_eq!(b.style_hits, 0);
    assert_eq!(b.script_hits, 0);
    let a_after = resource_cache::stats_for_scope(scope_a);
    assert_eq!(a_after.image_hits, 0);
    assert_eq!(a_after.style_hits, 0);
    assert_eq!(a_after.script_hits, 0);

    // Reloading the first session still hits its own scope.
    first.app.tabs[0].reload(&mut first.app.storage);
    wait_for_stats(&mut first, scope_a, "first session own reload hits", |s| {
        s.image_hits >= 1 && s.style_hits >= 1 && s.script_hits >= 1
    });
}
