//! Real HTTP and disk, with a loopback server. Requests are counted on
//! the server so a response falsely marked as a cache hit cannot pass.
use ferrum_net::{CacheMode, HttpCache, HttpClient, HttpRequest, Url, cache::ByteRange};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[test]
fn byte_range_vary_cookies_and_reload() {
    let path = std::env::temp_dir().join(format!(
        "ferrum-ranges-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let traffic = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = traffic.clone();
    let responder = thread::spawn(move || {
        for incoming in listener.incoming() {
            let mut conn = incoming.unwrap();
            let mut lines = BufReader::new(&conn).lines().map_while(Result::ok);
            let Some(line) = lines.next() else {
                break;
            };
            let path = line.split_ascii_whitespace().nth(1).unwrap();
            seen.lock().unwrap().push(path.to_string());
            let hdrs: Vec<_> = lines.take_while(|s| !s.is_empty()).collect();
            let get = |k: &str| {
                hdrs.iter()
                    .filter_map(|h| h.split_once(": "))
                    .find(|p| p.0.eq_ignore_ascii_case(k))
                    .map_or("", |p| p.1)
            };
            let mut status = "200 OK";
            let extra;
            let mut control = "max-age=600";
            let body = match path {
                "/vary" => {
                    extra = "Vary: X-Theme\r\n".into();
                    get("X-Theme")
                }
                "/auth" => {
                    extra = "Vary: Cookie\r\n".into();
                    get("Cookie")
                }
                "/stream" | "/bad" | "/live" | "/weak" => {
                    assert_eq!(get("Accept-Encoding"), "identity");
                    status = "206 Partial Content";
                    if path == "/live" {
                        control = "no-store";
                    }
                    let etag = if path == "/weak" { "W/\"p\"" } else { "\"p\"" };
                    let (span, data) = match get("Range") {
                        "bytes=0-3" => ("0-3", "abcd"),
                        "bytes=4-7" => ("4-7", "efgh"),
                        "bytes=8-99" | "bytes=-2" => ("8-9", "ij"),
                        _ => panic!("unexpected range"),
                    };
                    let span = if path == "/bad" { "1-5" } else { span };
                    extra = format!("Content-Range: bytes {span}/10\r\nETag: {etag}\r\n");
                    data
                }
                _ => panic!("unexpected request"),
            };
            write!(conn,"HTTP/1.1 {status}\r\n{extra}Cache-Control: {control}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let url = |route: &str| Url::parse(&format!("http://{addr}/{route}")).unwrap();
    let count = |route: &str| {
        traffic
            .lock()
            .unwrap()
            .iter()
            .filter(|r| *r == route)
            .count()
    };
    let send = |client: &HttpClient, route: &str, k: &str, v: &str| {
        let mut req = HttpRequest::get(url(route));
        if !k.is_empty() {
            req.headers.push((k.into(), v.into()));
        }
        client.send(req).unwrap()
    };
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(path.clone()),
        ..Default::default()
    };
    for (range, data) in [
        ("0-3", "abcd"),
        ("4-7", "efgh"),
        ("8-99", "ij"),
        ("-2", "ij"),
    ] {
        for hit in [false, true] {
            let r = send(&client, "stream", "Range", &format!("bytes={range}"));
            assert_eq!(r.text(), data);
            assert_eq!(r.from_cache, hit);
            assert_eq!(ByteRange::from_response(&r).unwrap().total, 10);
        }
    }
    assert_eq!(count("/stream"), 4);
    assert_eq!(client.cache.stats().range_hits, 4);
    assert_eq!(client.cache.stats().disk_entries, 4);
    client.cache = HttpCache::new_persistent(path.clone());
    let disk = send(&client, "stream#seek", "Range", "bytes=4-7");
    assert!(disk.from_cache);
    assert_eq!(disk.final_url.fragment.as_deref(), Some("seek"));
    assert_eq!(disk.text(), "efgh");
    assert_eq!(count("/stream"), 4);
    for route in ["bad", "live", "weak"] {
        for _ in 0..2 {
            let r = send(&client, route, "Range", "bytes=0-3");
            assert!(!r.from_cache);
            if route == "bad" {
                assert!(ByteRange::from_response(&r).is_none());
            }
        }
        assert_eq!(count(&format!("/{route}")), 2);
    }
    for theme in ["night", "day", "night"] {
        assert_eq!(send(&client, "vary", "X-Theme", theme).text(), theme);
    }
    assert_eq!(count("/vary"), 2);
    let records = client.cache.stats().disk_entries;
    for val in ["first", "second", "second"] {
        assert!(
            client
                .cookies
                .store_from_header(&url("auth"), &format!("user={val}; Path=/"))
        );
        assert_eq!(send(&client, "auth", "", "").text(), format!("user={val}"));
    }
    assert_eq!(count("/auth"), 2);
    assert_eq!(client.cache.stats().disk_entries, records);
    drop(TcpStream::connect(addr).unwrap());
    responder.join().unwrap();
    client.cache.clear();
    fs::remove_dir(path).unwrap();
}

#[test]
fn large_96mib_ranges_if_range_eviction_restart_and_416() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    const TOTAL_LEN: u64 = 96 * 1024 * 1024; // 96 MiB virtual media file
    const BLOCK: u64 = 256 * 1024; // 256 KiB blocks

    let path = std::env::temp_dir().join(format!(
        "ferrum-96mib-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let wire_bytes = Arc::new(AtomicU64::new(0));
    let wire_reqs = Arc::new(AtomicU64::new(0));
    let etag_ver = Arc::new(Mutex::new(String::from("\"v1\"")));
    let stop = Arc::new(AtomicBool::new(false));

    let wb = wire_bytes.clone();
    let wr = wire_reqs.clone();
    let ev = etag_ver.clone();
    let st = stop.clone();

    let synth = |offset: u64, len: usize, version_byte: u8| -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (i, b) in out.iter_mut().enumerate() {
            let pos = offset + i as u64;
            *b = ((pos.wrapping_mul(31) >> 8) as u8) ^ version_byte;
        }
        out
    };

    let server = thread::spawn(move || {
        for incoming in listener.incoming() {
            if st.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut conn) = incoming else { break };
            let mut lines = BufReader::new(&conn).lines().map_while(Result::ok);
            let Some(line) = lines.next() else { continue };
            if st.load(Ordering::Acquire) {
                break;
            }
            let req_path = line.split_ascii_whitespace().nth(1).unwrap_or("/");
            let hdrs: Vec<_> = lines.take_while(|s| !s.is_empty()).collect();
            let get = |k: &str| {
                hdrs.iter()
                    .filter_map(|h| h.split_once(": "))
                    .find(|p| p.0.eq_ignore_ascii_case(k))
                    .map(|p| p.1.trim())
            };
            wr.fetch_add(1, Ordering::Relaxed);
            let cur_etag = ev.lock().unwrap().clone();
            let vbyte = if cur_etag == "\"v1\"" { 0x11 } else { 0x22 };

            if req_path == "/meta" {
                if get("If-None-Match") == Some(cur_etag.as_str()) {
                    write!(
                        conn,
                        "HTTP/1.1 304 Not Modified\r\nETag: {cur_etag}\r\nCache-Control: max-age=600\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                } else {
                    let body = b"ok-meta";
                    wb.fetch_add(body.len() as u64, Ordering::Relaxed);
                    write!(
                        conn,
                        "HTTP/1.1 200 OK\r\nETag: {cur_etag}\r\nCache-Control: max-age=0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    conn.write_all(body).unwrap();
                }
                continue;
            }

            let Some(range) = get("Range") else {
                // Full response only used when If-Range mismatches in small-body test
                let body = synth(0, 1024, vbyte);
                wb.fetch_add(body.len() as u64, Ordering::Relaxed);
                write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nETag: {cur_etag}\r\nCache-Control: max-age=600\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                conn.write_all(&body).unwrap();
                continue;
            };

            if let Some(ir) = get("If-Range")
                && ir != cur_etag
            {
                // RFC 9110 §13.1.5: If-Range mismatch -> return 200 OK (simulated small body to keep test fast)
                let body = synth(0, 4096, vbyte);
                wb.fetch_add(body.len() as u64, Ordering::Relaxed);
                write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nETag: {cur_etag}\r\nCache-Control: max-age=600\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                conn.write_all(&body).unwrap();
                continue;
            }

            let span = range.strip_prefix("bytes=").unwrap();
            let (lo_s, hi_s) = span.split_once('-').unwrap();
            let lo: u64 = lo_s.parse().unwrap();
            let hi: u64 = hi_s.parse::<u64>().unwrap().min(TOTAL_LEN - 1);
            if lo >= TOTAL_LEN || lo > hi {
                write!(
                    conn,
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{TOTAL_LEN}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                continue;
            }
            let len = (hi - lo + 1) as usize;
            let body = synth(lo, len, vbyte);
            wb.fetch_add(body.len() as u64, Ordering::Relaxed);
            write!(
                conn,
                "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nETag: {cur_etag}\r\nContent-Range: bytes {lo}-{hi}/{TOTAL_LEN}\r\nCache-Control: max-age=600\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            conn.write_all(&body).unwrap();
        }
    });

    let movie_url = Url::parse(&format!("http://{addr}/movie96m.bin")).unwrap();
    let meta_url = Url::parse(&format!("http://{addr}/meta")).unwrap();
    let test_budgets = ferrum_net::CacheBudgets::default_ram_only();
    let mut client = HttpClient {
        cache: HttpCache::with_budgets(path.clone(), test_budgets),
        ..Default::default()
    };

    // 1. Read 72 distinct 256 KiB blocks (18 MiB > 16 MiB RAM range limit, << 96 MiB total!)
    //    spanning start (0 MiB), 32 MiB, 64 MiB, and tail (95.75 MiB).
    let mut offsets: Vec<u64> = (0..68).map(|i| i * BLOCK).collect();
    offsets.extend([32 * 1024 * 1024, 64 * 1024 * 1024, 80 * 1024 * 1024, TOTAL_LEN - BLOCK]);
    for &off in &offsets {
        let mut req = HttpRequest::get(movie_url.clone());
        req.headers
            .push(("Range".into(), format!("bytes={off}-{}", off + BLOCK - 1)));
        req.headers.push(("If-Range".into(), "\"v1\"".into()));
        let resp = client.send(req).unwrap();
        assert_eq!(resp.status, 206);
        assert!(!resp.from_cache);
        assert_eq!(resp.body.len(), BLOCK as usize);
        assert_eq!(resp.body[0], (((off.wrapping_mul(31)) >> 8) as u8) ^ 0x11);
    }

    let transferred_1 = wire_bytes.load(Ordering::Relaxed);
    assert_eq!(transferred_1, 72 * BLOCK);
    assert!(transferred_1 < TOTAL_LEN / 4, "must never download full 96 MiB file");

    let stats_1 = client.cache.stats();
    assert!(
        stats_1.range_bytes <= 16 * 1024 * 1024,
        "RAM range partition must stay <= 16 MiB after eviction (got {})",
        stats_1.range_bytes
    );
    assert!(
        stats_1.disk_range_bytes >= 72 * BLOCK as usize,
        "disk range partition must keep all 72 blocks (got {})",
        stats_1.disk_range_bytes
    );

    // 2. Simulate browser restart: reopen persistent HttpCache from disk and seek with If-Range: "v1"
    client.cache = HttpCache::with_budgets(path.clone(), test_budgets);
    let reqs_before_restart = wire_reqs.load(Ordering::Relaxed);
    for &off in &[0u64, 32 * 1024 * 1024, 64 * 1024 * 1024, TOTAL_LEN - BLOCK] {
        let mut req = HttpRequest::get(movie_url.clone());
        req.headers
            .push(("Range".into(), format!("bytes={off}-{}", off + BLOCK - 1)));
        req.headers.push(("If-Range".into(), "\"v1\"".into()));
        let resp = client.send(req).unwrap();
        assert_eq!(resp.status, 206);
        assert!(resp.from_cache, "offset {off} must hit persistent disk cache after restart");
        assert_eq!(resp.body[0], (((off.wrapping_mul(31)) >> 8) as u8) ^ 0x11);
    }
    assert_eq!(
        wire_reqs.load(Ordering::Relaxed),
        reqs_before_restart,
        "zero wire requests allowed on persistent If-Range hits"
    );

    // 3. ETag rotation + If-Range mismatch must NOT return stale "v1" cached range!
    *etag_ver.lock().unwrap() = String::from("\"v2\"");
    let mut mismatch_req = HttpRequest::get(movie_url.clone());
    mismatch_req
        .headers
        .push(("Range".into(), format!("bytes=0-{}", BLOCK - 1)));
    mismatch_req.headers.push(("If-Range".into(), "\"v2\"".into()));
    let r_v2 = client.send(mismatch_req).unwrap();
    assert_eq!(r_v2.status, 206);
    assert!(!r_v2.from_cache);
    assert_eq!(r_v2.header("etag"), Some("\"v2\""));
    assert_eq!(r_v2.body[0], 0x22);

    // Sending old If-Range: "v1" against cached "v2" must forward to server -> 200 OK & invalidate stale ranges
    let mut old_ir = HttpRequest::get(movie_url.clone());
    old_ir
        .headers
        .push(("Range".into(), format!("bytes=0-{}", BLOCK - 1)));
    old_ir.headers.push(("If-Range".into(), "\"v1\"".into()));
    let r_full = client.send(old_ir).unwrap();
    assert_eq!(r_full.status, 200);
    assert!(!r_full.from_cache);
    assert_eq!(r_full.body.len(), 4096);

    // 4. 416 Range Not Satisfiable must NOT be cached
    let mut oob = HttpRequest::get(movie_url.clone());
    oob.headers
        .push(("Range".into(), "bytes=150000000-150000999".into()));
    let r_416 = client.send(oob).unwrap();
    assert_eq!(r_416.status, 416);
    assert!(!r_416.from_cache);

    // 5. 304 Not Modified revalidation check
    let m1 = client.send(HttpRequest::get(meta_url.clone())).unwrap();
    assert_eq!(m1.status, 200);
    let m2 = client.send(HttpRequest::get(meta_url)).unwrap();
    assert_eq!(m2.status, 200);
    assert_eq!(m2.text(), "ok-meta");
    assert!(client.cache.stats().revalidations >= 1);

    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(addr);
    server.join().unwrap();
    client.cache.clear();
    let _ = fs::remove_dir_all(path);
}

fn raw_response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut gz = vec![0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0, 0xFF];
    gz.push(0x01);
    gz.extend_from_slice(&(data.len() as u16).to_le_bytes());
    gz.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
    gz.extend_from_slice(data);
    gz.extend_from_slice(&ferrum_net::deflate::crc32(0, data).to_le_bytes());
    gz.extend_from_slice(&(data.len() as u32).to_le_bytes());
    gz
}

struct Live {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}
impl Live {
    fn new(handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let seen_server = seen.clone();
        let stop_server = stop.clone();
        let handler = Arc::new(handler);
        let join = thread::spawn(move || {
            while !stop_server.load(Ordering::Acquire) {
                let (mut conn, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(_) => break,
                };
                conn.set_nonblocking(false).unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match conn.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 128 * 1024 {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                seen_server.lock().unwrap().push(head.clone());
                let response = handler(&head);
                let _ = conn.write_all(&response);
                let _ = conn.flush();
            }
        });
        Self {
            base: format!("http://{addr}"),
            seen,
            stop,
            join: Some(join),
        }
    }
    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    fn count_path(&self, path: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|req| {
                req.lines()
                    .next()
                    .and_then(|l| l.split_ascii_whitespace().nth(1))
                    == Some(path)
            })
            .count()
    }
    fn last(&self) -> String {
        self.seen.lock().unwrap().last().cloned().unwrap_or_default()
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[test]
fn subresources_reuse_fresh_content_across_pages_but_respect_vary_referer() {
    let live = Live::new(|head| {
        let referer = head
            .lines()
            .find_map(|line| line.strip_prefix("Referer: "))
            .unwrap_or("");
        if head.starts_with("GET /varies ") {
            raw_response(
                "200 OK",
                "Cache-Control: max-age=600\r\nVary: Accept-Encoding, ReFeReR\r\n",
                referer.as_bytes(),
            )
        } else {
            raw_response(
                "200 OK",
                "Cache-Control: max-age=600\r\nVary: Accept-Encoding\r\n",
                b"shared",
            )
        }
    });
    let dir = std::env::temp_dir().join(format!(
        "ferrum-page-assets-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    let url = |route: &str| Url::parse(&format!("{}/{}", live.base, route)).unwrap();
    for (index, page) in ["a", "b", "b", "a", "c"].iter().enumerate() {
        if index == 2 {
            client.cache = HttpCache::new_persistent(dir.clone());
        }
        let page = url(page);
        let shared = client
            .send(HttpRequest::subresource_get(url("shared"), &page))
            .unwrap();
        let varies = client
            .send(HttpRequest::subresource_get(url("varies"), &page))
            .unwrap();
        assert_eq!(shared.body, b"shared");
        assert_eq!(varies.text(), page.to_string());
    }
    assert_eq!(live.count_path("/varies"), 3);
    let transfers = live.count_path("/shared");
    client.cache.clear();
    fs::remove_dir(dir).unwrap();
    assert_eq!(transfers, 1, "each new page fetched the same fresh asset");
}

#[test]
fn concurrent_loads_of_a_cacheable_subresource_make_one_wire_request() {
    use std::sync::Barrier;
    let live = Live::new(|_| {
        thread::sleep(Duration::from_millis(25));
        raw_response("200 OK", "Cache-Control: max-age=600\r\n", b"same asset")
    });
    let client = HttpClient::new();
    let page = Url::parse(&live.base).unwrap();
    let url = page.join("/app.js").unwrap();
    let start = std::time::Instant::now();
    let barrier = Arc::new(Barrier::new(12));
    let jobs = (0..12)
        .map(|_| {
            let ready = barrier.clone();
            let req = HttpRequest::subresource_get(url.clone(), &page);
            let http = client.clone();
            thread::spawn(move || {
                ready.wait();
                http.send(req).unwrap()
            })
        })
        .collect::<Vec<_>>();
    for job in jobs {
        assert_eq!(job.join().unwrap().body, b"same asset");
    }
    eprintln!(
        "12 parallel asset loads in {:?}, {} network requests",
        start.elapsed(),
        live.count()
    );
    assert_eq!(live.count(), 1);
    assert_eq!(client.cache.stats().hits, 11);
}

#[test]
fn cookie_static_assets_use_only_their_exact_private_context_on_disk() {
    use ferrum_net::{ResourceKind, ResourcePolicy, SiteDataScope};
    const COOKIE: &str = "session=secret-cookie-ae928d";
    let live = Live::new(|head| {
        let path = head.split_ascii_whitespace().nth(1).unwrap();
        let mime = match path {
            "/style.css" => "text/css; charset=utf-8",
            "/image.png" => "image/png",
            "/mismatch.js" => "application/json",
            _ => "application/x-javascript",
        };
        let extra = match path {
            "/personal.js" => "Vary: Accept-Encoding, CoOkIe\r\n",
            "/private.js" => "Cache-Control: private\r\n",
            "/nocache.js" => "Cache-Control: no-cache\r\nETag: \"n\"\r\n",
            "/nostore.js" => "Cache-Control: no-store\r\n",
            "/download.js" => "Content-Disposition: attachment\r\n",
            "/sets.js" => "Set-Cookie: marker=1; Path=/only\r\n",
            _ => "Vary: Accept-Encoding\r\n",
        };
        raw_response(
            "200 OK",
            &format!("Cache-Control: max-age=600\r\nContent-Type: {mime}\r\n{extra}"),
            if head.contains(COOKIE) { b"v1" } else { b"v2" },
        )
    });
    let dir = std::env::temp_dir().join(format!(
        "ferrum-cookie-assets-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let page = Url::parse(&live.base).unwrap();
    let asset = |path: &str| {
        let mut req = HttpRequest::subresource_get(page.join(path).unwrap(), &page);
        let kind = match path {
            "/style.css" => ResourceKind::Style,
            "/image.png" => ResourceKind::Image,
            _ => ResourceKind::Script,
        };
        req.resource = Some(ResourcePolicy::new(kind, None));
        req
    };
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    assert!(
        client
            .cookies
            .store_from_header(&page, &format!("{COOKIE}; HttpOnly; Path=/"))
    );
    for from_disk in [false, true] {
        for path in ["/style.css", "/main.js", "/image.png"] {
            let r = client.send(asset(path)).unwrap();
            assert_eq!(r.body, b"v1");
            assert_eq!(r.from_cache, from_disk, "{path}");
        }
        assert_eq!(client.cache.stats().disk_entries, 3);
        client.cache = HttpCache::new_persistent(dir.clone());
    }
    assert_eq!(live.count(), 3);
    for file in fs::read_dir(&dir).unwrap().flatten() {
        let data = fs::read(file.path()).unwrap();
        assert!(!data.windows(COOKIE.len()).any(|s| s == COOKIE.as_bytes()));
        assert!(
            !data
                .windows(live.base.len())
                .any(|s| s == live.base.as_bytes())
        );
    }
    assert!(
        client
            .cookies
            .store_from_header(&page, "session=changed; HttpOnly; Path=/")
    );
    // Without `Vary: Cookie`, rotating cookies reuses the cached static asset (RFC 9111).
    let changed = client.send(asset("/main.js")).unwrap();
    assert_eq!(changed.body, b"v1");
    assert!(changed.from_cache);
    assert_eq!(live.count_path("/main.js"), 1);
    let disk_entries = client.cache.stats().disk_entries;
    for path in [
        "/private.js",
        "/personal.js",
        "/nocache.js",
        "/nostore.js",
        "/download.js",
        "/mismatch.js",
        "/sets.js",
        "/endpoint",
        "/data.js?token=secret",
        "/auth.js",
    ] {
        let mut req = asset(path);
        if path == "/auth.js" {
            req.headers
                .push(("aUtHoRiZaTiOn".into(), "Bearer test".into()));
        }
        for _ in 0..2 {
            assert!(!client.send(req.clone()).unwrap().from_cache, "{path}");
            assert_eq!(client.cache.stats().disk_entries, disk_entries, "{path}");
            client.cache = HttpCache::new_persistent(dir.clone());
        }
        assert_eq!(live.count_path(path), 2, "{path}");
    }
    assert!(
        client
            .cache
            .clear_scope(&SiteDataScope::site(&page).unwrap())
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    fs::remove_dir(dir).unwrap();
}

#[test]
fn concurrent_no_store_responses_are_never_shared() {
    use std::sync::{Barrier, atomic::AtomicUsize};
    let sequence = AtomicUsize::new(0);
    let live = Live::new(move |_| {
        let n = sequence.fetch_add(1, Ordering::Relaxed);
        raw_response("200 OK", "Cache-Control: no-store\r\n", &[n as u8])
    });
    let client = HttpClient::new();
    let page = Url::parse(&live.base).unwrap();
    let url = page.join("/fresh").unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let jobs = (0..4)
        .map(|_| {
            let ready = barrier.clone();
            let req = HttpRequest::subresource_get(url.clone(), &page);
            let http = client.clone();
            thread::spawn(move || {
                ready.wait();
                http.send(req).unwrap().body[0]
            })
        })
        .collect::<Vec<_>>();
    let mut bodies = jobs
        .into_iter()
        .map(|job| job.join().unwrap())
        .collect::<Vec<_>>();
    bodies.sort_unstable();
    assert_eq!(bodies, [0, 1, 2, 3]);
    assert_eq!(live.count(), 4);
    assert_eq!(client.cache.stats().entries, 0);
}

#[test]
fn vary_cookie_isolates_sessions_while_tracking_cookie_rotation_hits_cache() {
    use ferrum_net::{ResourceKind, ResourcePolicy};
    let live = Live::new(|head| {
        let path = head.split_ascii_whitespace().nth(1).unwrap();
        let lower = head.to_ascii_lowercase();
        let b = lower.contains("cookie: sid=b");
        let metadata = match path {
            "/date.js" => "Last-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n",
            "/personal.js" => "ETag: \"static\"\r\nVary: Cookie\r\n",
            "/private.js" => "Cache-Control: private, max-age=600\r\n",
            _ => "ETag: \"static\"\r\n",
        };
        let cc = if path == "/private.js" {
            ""
        } else {
            "Cache-Control: max-age=600\r\n"
        };
        raw_response(
            "200 OK",
            &format!("Content-Type: application/javascript\r\n{cc}{metadata}"),
            if b { b"new" } else { b"old" },
        )
    });
    let client = HttpClient::new();
    let page = Url::parse(&live.base).unwrap();
    for path in ["/app.js", "/date.js", "/personal.js", "/private.js"] {
        let mut req = HttpRequest::subresource_get(page.join(path).unwrap(), &page);
        req.resource = Some(ResourcePolicy::new(ResourceKind::Script, None));
        assert!(client.cookies.store_from_header(&page, "sid=a; Path=/"));
        assert_eq!(client.send(req.clone()).unwrap().body, b"old");
        assert!(client.cookies.store_from_header(&page, "sid=b; Path=/"));
        let mut offline = req.clone();
        offline.same_origin_only = true;
        offline.cache_mode = CacheMode::OnlyIfCached;
        if matches!(path, "/personal.js" | "/private.js") {
            assert!(
                client.send(offline).is_err(),
                "Vary: Cookie / private must not reuse across cookies: {path}"
            );
            let response = client.send(req.clone()).unwrap();
            assert_eq!(response.body, b"new");
            assert!(!response.from_cache);
            assert_eq!(client.send(req).unwrap().body, b"new");
            assert_eq!(live.count_path(path), 2);
        } else {
            // Tracking cookie rotation without Vary: Cookie hits local cache directly.
            let hit = client.send(offline).unwrap();
            assert_eq!(hit.body, b"old");
            assert!(hit.from_cache);
            let response = client.send(req).unwrap();
            assert_eq!(response.body, b"old");
            assert!(response.from_cache && response.version.is_none());
            assert_eq!(live.count_path(path), 1);
        }
    }
}

#[test]
fn restarted_asset_cache_reuses_across_cookie_rotation_and_honors_vary_header() {
    use ferrum_net::{ResourceKind, ResourcePolicy};
    let live = Live::new(|_| {
        raw_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: max-age=600\r\nETag: \"original\"\r\nVary: X-Mode\r\n",
            b"body{color:green}",
        )
    });
    let dir = std::env::temp_dir().join(format!(
        "ferrum-restart-variants-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let page = Url::parse(&live.base).unwrap();
    for (path, first) in [("/anonymous.css", None), ("/credentialed.css", Some("A"))] {
        let mut req = HttpRequest::subresource_get(page.join(path).unwrap(), &page);
        req.resource = Some(ResourcePolicy::new(ResourceKind::Style, None));
        req.headers = vec![
            ("X-Mode".into(), "one".into()),
            ("X-Version".into(), "1".into()),
        ];
        for (i, value) in [first, Some("B"), Some("C"), Some("C")]
            .into_iter()
            .enumerate()
        {
            let client = HttpClient {
                cache: HttpCache::new_persistent(dir.clone()),
                ..Default::default()
            };
            if let Some(cookie) = value {
                assert!(
                    client
                        .cookies
                        .store_from_header(&page, &format!("sid={cookie}; Path=/"))
                );
            }
            req.headers.reverse();
            let r = client.send(req.clone()).unwrap();
            assert_eq!(r.body, b"body{color:green}");
            assert_eq!(r.from_cache, i != 0, "{path}, phase {i}");
            assert_eq!(r.version.is_some(), i == 0, "{path}, phase {i}");
        }
        assert_eq!(live.count_path(path), 1);
        // Changing a Vary-selected header MUST miss disk cache.
        req.headers
            .iter_mut()
            .find(|(k, _)| k == "X-Mode")
            .unwrap()
            .1 = "two".into();
        let changed = HttpClient {
            cache: HttpCache::new_persistent(dir.clone()),
            ..Default::default()
        };
        assert!(changed.cookies.store_from_header(&page, "sid=D; Path=/"));
        assert!(!changed.send(req).unwrap().from_cache);
        assert_eq!(live.count_path(path), 2);
    }
    HttpCache::new_persistent(dir.clone()).clear();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn static_set_cookie_is_never_replayed_from_a_disk_candidate_or_304() {
    use ferrum_net::{ResourceKind, ResourcePolicy};
    const SECRET: &str = "never-persist-this-secret";
    let live = Live::new(|head| {
        if head.contains("If-None-Match: \"v1\"") {
            return raw_response(
                "304 Not Modified",
                "Cache-Control: max-age=600\r\nETag: \"v1\"\r\nSet-Cookie: id=fresh; HttpOnly; Path=/\r\n",
                b"",
            );
        }
        raw_response(
            "200 OK",
            &format!(
                "Content-Type: application/javascript\r\nCache-Control: public, max-age=600\r\nETag: \"v1\"\r\nSet-Cookie: id={SECRET}; Path=/; HttpOnly\r\n"
            ),
            b"window.loaded=true",
        )
    });
    let dir = std::env::temp_dir().join(format!(
        "ferrum-restart-set-cookie-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let page = Url::parse(&live.base).unwrap();
    let mut req = HttpRequest::subresource_get(page.join("/asset.js").unwrap(), &page);
    req.resource = Some(ResourcePolicy::new(ResourceKind::Script, None));
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    assert!(!client.send(req.clone()).unwrap().from_cache);
    assert_eq!(client.cache.stats().disk_entries, 1);
    assert_eq!(
        client.cookies.cookie_header_for(&page),
        Some(format!("id={SECRET}"))
    );
    for file in fs::read_dir(&dir).unwrap().flatten() {
        let bytes = fs::read(file.path()).unwrap();
        assert!(!bytes.windows(SECRET.len()).any(|s| s == SECRET.as_bytes()));
        assert!(
            !bytes
                .windows(10)
                .any(|s| s.eq_ignore_ascii_case(b"set-cookie"))
        );
    }
    client.cache = HttpCache::new_persistent(dir.clone());
    let r = client.send(req).unwrap();
    assert!(r.from_cache && r.version.is_some());
    assert_eq!(r.body, b"window.loaded=true");
    assert!(r.header("set-cookie").is_none());
    assert_eq!(
        client.cookies.cookie_header_for(&page).as_deref(),
        Some("id=fresh")
    );
    assert_eq!(live.count(), 2);
    assert_eq!(client.cache.stats().disk_entries, 0);
    client.cache.clear();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn mismatched_static_validator_after_restart_is_rejected_and_invalidated() {
    use ferrum_net::{ResourceKind, ResourcePolicy};
    let live = Live::new(|head| {
        if head.contains("If-None-Match: \"old\"") {
            return raw_response("304 Not Modified", "ETag: \"other\"\r\n", b"");
        }
        let second = head.contains("Cookie: sid=B");
        raw_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: max-age=600\r\nETag: \"old\"\r\n",
            if second { b"new" } else { b"old" },
        )
    });
    let dir = std::env::temp_dir().join(format!(
        "ferrum-wrong-validator-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let page = Url::parse(&live.base).unwrap();
    let mut req = HttpRequest::subresource_get(page.join("/asset.css").unwrap(), &page);
    req.resource = Some(ResourcePolicy::new(ResourceKind::Style, None));
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    assert!(client.cookies.store_from_header(&page, "sid=A; Path=/"));
    assert_eq!(client.send(req.clone()).unwrap().body, b"old");
    client.cache = HttpCache::new_persistent(dir.clone());
    assert!(client.cookies.store_from_header(&page, "sid=B; Path=/"));
    // Force revalidation: a 304 returning a conflicting ETag must be rejected and invalidate the entry.
    let mut reval = req.clone();
    reval.cache_mode = CacheMode::NoCache;
    assert!(client.send(reval).is_err());
    let r = client.send(req).unwrap();
    assert!(!r.from_cache);
    assert_eq!(r.body, b"new");
    assert_eq!(live.count(), 3);
    client.cache.clear();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn rotating_tracking_cookies_hit_cache_and_keep_the_disk_bound() {
    use ferrum_net::{ResourceKind, ResourcePolicy};
    let live = Live::new(|_| {
        raw_response(
            "200 OK",
            "Content-Type: text/css\r\nCache-Control: max-age=600\r\nETag: \"stable\"\r\n",
            b"body{color:navy}",
        )
    });
    let dir = std::env::temp_dir().join(format!(
        "ferrum-rotating-assets-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    let page = Url::parse(&live.base).unwrap();
    let mut req = HttpRequest::subresource_get(page.join("/style.css").unwrap(), &page);
    req.resource = Some(ResourcePolicy::new(ResourceKind::Style, None));
    for n in 0..16 {
        assert!(
            client
                .cookies
                .store_from_js(&page, &format!("preference={n}; Path=/"))
        );
        let r = client.send(req.clone()).unwrap();
        assert_eq!(r.body, b"body{color:navy}");
        assert_eq!(r.from_cache, n != 0);
        assert_eq!(r.version.is_some(), n == 0, "tracking cookie rotation must hit local cache");
        assert_eq!(client.cache.stats().entries, 1, "RAM grew at rotation {n}");
        assert_eq!(
            client.cache.stats().disk_entries,
            1,
            "disk grew at rotation {n}"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
    assert_eq!(live.count(), 1);
    client.cache = HttpCache::new_persistent(dir.clone());
    let mut offline = req.clone();
    offline.cache_mode = CacheMode::OnlyIfCached;
    offline.same_origin_only = true;
    assert!(
        client
            .cookies
            .store_from_js(&page, "preference=rotated; Path=/")
    );
    assert!(client.send(offline).unwrap().from_cache);
    assert_eq!(live.count(), 1);
    assert_eq!(client.cache.stats().entries, 1);
    assert_eq!(client.cache.stats().disk_entries, 1);
    client.cache.clear();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn validation_varying_on_synthetic_cache_control_is_not_shared() {
    let live = Live::new(|head| {
        if head.to_ascii_lowercase().contains("if-none-match:") {
            b"HTTP/1.1 304 Not Modified\r\nVary: Cache-Control\r\nCache-Control: max-age=600\r\nConnection: close\r\n\r\n".to_vec()
        } else {
            raw_response(
                "200 OK",
                "Cache-Control: max-age=600\r\nETag: \"v1\"\r\n",
                b"cached",
            )
        }
    });
    let client = HttpClient::new();
    let url = Url::parse(&live.base).unwrap();
    assert!(!client.fetch_url(&url).unwrap().from_cache);
    let mut request = HttpRequest::get(url.clone());
    request.cache_mode = CacheMode::NoCache;
    assert!(client.send(request).unwrap().from_cache);
    assert!(!client.fetch_url(&url).unwrap().from_cache);
    assert_eq!(live.count(), 3);
}

#[test]
fn fragmented_stream_preserves_wire_size_and_caches_only_the_decoded_body() {
    use ferrum_net::{Credentials, ResponsePart};
    let data: Vec<u8> = (0..8193).map(|n| (n % 227) as u8).collect();
    let gz = gzip_stored(&data);
    let encoded_size = gz.len();
    let live = Live::new(move |_| {
        let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Encoding: gzip\r\nCache-Control: max-age=600\r\nVary: Accept-Encoding\r\nConnection: close\r\n\r\n".to_vec();
        for fragment in gz.chunks(7) {
            write!(response, "{:x}\r\n", fragment.len()).unwrap();
            response.extend_from_slice(fragment);
            response.extend_from_slice(b"\r\n");
        }
        response.extend_from_slice(b"0\r\nX-Finished: yes\r\n\r\n");
        response
    });
    let client = HttpClient::new();
    let page = Url::parse(&live.base).unwrap();
    let req = HttpRequest::subresource_get(page.join("/data").unwrap(), &page);
    let received = Arc::new(Mutex::new((0, Vec::new())));
    let target = received.clone();
    let r = client
        .send_for_script_streaming(
            req.clone(),
            &page,
            None,
            Credentials::SameOrigin,
            Arc::new(move |part| {
                let mut target = target.lock().unwrap();
                match part {
                    ResponsePart::Headers(_) => target.0 += 1,
                    ResponsePart::Bytes(bytes) => {
                        assert_eq!(target.0, 1);
                        target.1.extend_from_slice(&bytes)
                    }
                    ResponsePart::Uploaded(_) => panic!("unexpected upload"),
                }
                true
            }),
        )
        .unwrap();
    assert!(!r.from_cache && r.body.is_empty());
    assert_eq!(r.encoded_body_size, encoded_size);
    assert_eq!(received.lock().unwrap().1, data);
    let cached = client
        .send_for_script_streaming(
            req,
            &page,
            None,
            Credentials::SameOrigin,
            Arc::new(|_| panic!("cache hit must not send duplicate stream events")),
        )
        .unwrap();
    assert!(cached.from_cache);
    assert_eq!(cached.body, data);
    assert_eq!(cached.encoded_body_size, encoded_size);
    assert_eq!(live.count(), 1);
}

#[test]
fn clear_while_streaming_and_cancellation_prevent_late_cache_writes() {
    use ferrum_net::{Credentials, ResponsePart, SiteDataScope};
    let live =
        Live::new(|_| raw_response("200 OK", "Cache-Control: max-age=600\r\n", &[21; 49152]));
    let dir = std::env::temp_dir().join(format!(
        "ferrum-stream-clear-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    let page = Url::parse(&live.base).unwrap();
    let req = HttpRequest::subresource_get(page.join("/data").unwrap(), &page);
    for cancel in [false, true] {
        let scope = SiteDataScope::site(&page).unwrap();
        let cache = client.cache.clone();
        let first = AtomicBool::new(true);
        let result = client.send_for_script_streaming(
            req.clone(),
            &page,
            None,
            Credentials::SameOrigin,
            Arc::new(move |part| {
                if matches!(part, ResponsePart::Bytes(_)) && first.swap(false, Ordering::Relaxed) {
                    if cancel {
                        return false;
                    }
                    assert!(cache.clear_scope(&scope));
                }
                true
            }),
        );
        assert_eq!(result.is_err(), cancel);
        assert_eq!(client.cache.stats().entries, 0);
        assert_eq!(client.cache.stats().disk_entries, 0);
    }
    assert!(!client.send(req.clone()).unwrap().from_cache);
    assert!(client.send(req).unwrap().from_cache);
    assert_eq!(live.count(), 3);
    client.cache.clear();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn request_cache_control_and_pragma_revalidate_shared_entry() {
    let live = Live::new(|head| {
        let lower = head.to_ascii_lowercase();
        if lower.contains("if-none-match: \"v1\"") {
            b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=600\r\nConnection: close\r\n\r\n".to_vec()
        } else {
            raw_response(
                "200 OK",
                "ETag: \"v1\"\r\nCache-Control: max-age=600\r\n",
                b"v1",
            )
        }
    });
    let client = HttpClient::new();
    let url = Url::parse(&format!("{}/r", live.base)).unwrap();
    let first = client.send(HttpRequest::get(url.clone())).unwrap();
    assert!(!first.from_cache);
    assert_eq!(first.text(), "v1");
    let second = client.send(HttpRequest::get(url.clone())).unwrap();
    assert!(second.from_cache);
    assert!(first.timing.connect_start.is_some());
    assert!(second.timing.connect_start.is_none());
    assert!(second.timing.request_start.unwrap() <= second.timing.response_start.unwrap());
    assert!(second.timing.response_start.unwrap() <= second.timing.response_end);
    assert_eq!(live.count(), 1);

    let mut req = HttpRequest::get(url.clone());
    req.headers
        .push(("Cache-Control".into(), "no-cache".into()));
    let revalidated = client.send(req).unwrap();
    assert!(revalidated.from_cache);
    assert!(revalidated.timing.connect_start.is_some());
    assert!(revalidated.timing.connect_end.unwrap() <= revalidated.timing.request_start.unwrap());
    assert!(revalidated.timing.request_start.unwrap() <= revalidated.timing.response_start.unwrap());
    assert_eq!(revalidated.text(), "v1");
    assert_eq!(live.count(), 2);
    assert!(
        live.last()
            .to_ascii_lowercase()
            .contains("if-none-match: \"v1\"")
    );

    let mut req = HttpRequest::get(url.clone());
    req.headers.push(("Pragma".into(), "no-cache".into()));
    let pragma = client.send(req).unwrap();
    assert!(pragma.from_cache);
    assert_eq!(pragma.text(), "v1");
    assert_eq!(live.count(), 3);
    assert!(
        live.last()
            .to_ascii_lowercase()
            .contains("if-none-match: \"v1\"")
    );

    let ordinary = client.send(HttpRequest::get(url)).unwrap();
    assert!(ordinary.from_cache);
    assert_eq!(live.count(), 3);
    assert_eq!(client.cache.stats().revalidations, 2);
}

#[test]
fn expired_entries_without_validator_honor_force_cache_and_only_if_cached() {
    let live = Live::new(|_| {
        raw_response("200 OK", "Cache-Control: max-age=1\r\n", b"stable")
    });
    let client = HttpClient::new();
    let url = Url::parse(&format!("{}/stale", live.base)).unwrap();
    let get = || HttpRequest::subresource_get(url.clone(), &url);
    let first = client.send(get()).unwrap();
    assert!(!first.from_cache);
    assert_eq!(first.text(), "stable");
    assert_eq!(live.count(), 1);
    thread::sleep(Duration::from_millis(1200));

    let mut force = get();
    force.cache_mode = CacheMode::ForceCache;
    let cached = client.send(force).unwrap();
    assert!(cached.from_cache);
    assert_eq!(cached.text(), "stable");
    assert_eq!(live.count(), 1);

    let mut only = get();
    only.cache_mode = CacheMode::OnlyIfCached;
    only.same_origin_only = true;
    let offline = client.send(only).unwrap();
    assert!(offline.from_cache);
    assert_eq!(offline.text(), "stable");
    assert_eq!(live.count(), 1);
}

#[test]
fn status_codes_with_explicit_freshness_redirects_and_head_use_cache() {
    let live = Live::new(|head| {
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_ascii_whitespace().nth(1))
            .unwrap_or("/");
        match path {
            "/203" => raw_response(
                "203 Non-Authoritative Information",
                "Cache-Control: max-age=600\r\n",
                b"b203",
            ),
            "/204" => raw_response("204 No Content", "Cache-Control: max-age=600\r\n", b""),
            "/300" => raw_response(
                "300 Multiple Choices",
                "Cache-Control: max-age=600\r\n",
                b"b300",
            ),
            "/404" => raw_response("404 Not Found", "Cache-Control: max-age=600\r\n", b"missing"),
            "/410" => raw_response("410 Gone", "Cache-Control: max-age=600\r\n", b"gone"),
            "/redir" => raw_response(
                "301 Moved Permanently",
                "Location: /target\r\nCache-Control: max-age=600\r\n",
                b"",
            ),
            "/target" => raw_response("200 OK", "Cache-Control: max-age=600\r\n", b"final"),
            "/head-get" => raw_response("200 OK", "Cache-Control: max-age=600\r\n", b"head-body"),
            "/head-only" => raw_response("200 OK", "Cache-Control: max-age=600\r\n", b"only"),
            _ => raw_response("404 Not Found", "", b"unknown"),
        }
    });
    let client = HttpClient::new();
    for (path, status, body) in [
        ("/203", 203u16, &b"b203"[..]),
        ("/204", 204, b""),
        ("/300", 300, b"b300"),
        ("/404", 404, b"missing"),
        ("/410", 410, b"gone"),
    ] {
        let url = Url::parse(&format!("{}{path}", live.base)).unwrap();
        let first = client.fetch_url(&url).unwrap();
        assert_eq!(first.status, status, "{path}");
        assert!(!first.from_cache, "{path}");
        assert_eq!(first.body, body, "{path}");
        let second = client.fetch_url(&url).unwrap();
        assert!(second.from_cache, "{path} must be reused from cache");
        assert_eq!(second.status, status, "{path}");
        assert_eq!(second.body, body, "{path}");
        assert_eq!(live.count_path(path), 1, "{path}");
    }

    let redir = Url::parse(&format!("{}/redir", live.base)).unwrap();
    let first = client.fetch_url(&redir).unwrap();
    assert!(!first.from_cache);
    assert_eq!(first.status, 200);
    assert_eq!(first.text(), "final");
    let second = client.fetch_url(&redir).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.text(), "final");
    assert_eq!(live.count_path("/redir"), 1);
    assert_eq!(live.count_path("/target"), 1);

    let head_get = Url::parse(&format!("{}/head-get", live.base)).unwrap();
    let get = client.fetch_url(&head_get).unwrap();
    assert_eq!(get.body, b"head-body");
    let mut head = HttpRequest::get(head_get);
    head.method = "HEAD".into();
    let from_cache = client.send(head).unwrap();
    assert!(from_cache.from_cache);
    assert_eq!(from_cache.status, 200);
    assert!(from_cache.body.is_empty());
    assert_eq!(from_cache.header("content-length"), Some("9"));
    assert_eq!(live.count_path("/head-get"), 1);

    let head_only = Url::parse(&format!("{}/head-only", live.base)).unwrap();
    let mut head = HttpRequest::get(head_only.clone());
    head.method = "HEAD".into();
    let head_response = client.send(head).unwrap();
    assert_eq!(head_response.status, 200);
    assert!(!head_response.from_cache);
    assert!(head_response.body.is_empty());
    let get_response = client.send(HttpRequest::get(head_only)).unwrap();
    assert_eq!(get_response.status, 200);
    assert!(!get_response.from_cache);
    assert_eq!(live.count_path("/head-only"), 2);
}

#[test]
fn compressed_vary_accept_encoding_cache_reuses_decoded_body() {
    let gz = gzip_stored(b"hello gzip");
    let br: &[u8] = &[
        13, 5, 128, 104, 101, 108, 108, 111, 32, 119, 111, 114, 108, 100, 3,
    ];
    let live = Live::new(move |head| {
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_ascii_whitespace().nth(1))
            .unwrap_or("/");
        match path {
            "/gz" if head.to_ascii_lowercase().contains("accept-encoding: identity") => {
                raw_response(
                    "200 OK",
                    "Vary: Accept-Encoding\r\nCache-Control: max-age=600\r\n",
                    b"plain",
                )
            }
            "/gz" => raw_response(
                "200 OK",
                "Content-Encoding: gzip\r\nVary: Accept-Encoding\r\nCache-Control: max-age=600\r\n",
                &gz,
            ),
            "/br" => raw_response(
                "200 OK",
                "Content-Encoding: br\r\nVary: Accept-Encoding\r\nCache-Control: max-age=600\r\n",
                br,
            ),
            _ => raw_response("404 Not Found", "", b"unknown"),
        }
    });
    let client = HttpClient::new();
    let gz_url = Url::parse(&format!("{}/gz", live.base)).unwrap();
    let first = client.fetch_url(&gz_url).unwrap();
    assert_eq!(first.text(), "hello gzip");
    assert!(!first.from_cache);
    let second = client.fetch_url(&gz_url).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.text(), "hello gzip");

    let identity = || {
        let mut req = HttpRequest::get(gz_url.clone());
        req.headers
            .push(("Accept-Encoding".into(), "identity".into()));
        req
    };
    let first = client.send(identity()).unwrap();
    assert_eq!(first.text(), "plain");
    assert!(!first.from_cache);
    let second = client.send(identity()).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.text(), "plain");
    assert_eq!(live.count_path("/gz"), 2);

    let br_url = Url::parse(&format!("{}/br", live.base)).unwrap();
    let first = client.fetch_url(&br_url).unwrap();
    assert_eq!(first.text(), "hello world");
    assert!(!first.from_cache);
    let second = client.fetch_url(&br_url).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.text(), "hello world");
    assert_eq!(live.count_path("/br"), 1);
}

#[test]
fn set_cookie_and_authorization_responses_are_not_reused() {
    let live = Live::new(|head| {
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_ascii_whitespace().nth(1))
            .unwrap_or("/");
        match path {
            "/cookie" => raw_response(
                "200 OK",
                "Cache-Control: max-age=600\r\nSet-Cookie: sid=1; Path=/\r\n",
                b"cookie",
            ),
            "/auth" => raw_response("200 OK", "Cache-Control: max-age=600\r\n", b"auth"),
            _ => raw_response("404 Not Found", "", b"unknown"),
        }
    });
    let client = HttpClient::new();
    let cookie_url = Url::parse(&format!("{}/cookie", live.base)).unwrap();
    for _ in 0..2 {
        let response = client.fetch_url(&cookie_url).unwrap();
        assert_eq!(response.text(), "cookie");
        assert!(!response.from_cache);
    }
    assert_eq!(live.count_path("/cookie"), 2);

    let auth_url = Url::parse(&format!("{}/auth", live.base)).unwrap();
    for _ in 0..2 {
        let mut req = HttpRequest::get(auth_url.clone());
        req.headers
            .push(("Authorization".into(), "Bearer token".into()));
        let response = client.send(req).unwrap();
        assert_eq!(response.text(), "auth");
        assert!(!response.from_cache);
    }
    assert_eq!(live.count_path("/auth"), 2);
    assert_eq!(client.cache.stats().entries, 0);
}

#[test]
fn last_modified_and_response_pragma_revalidate() {
    let live = Live::new(|head| {
        let lower = head.to_ascii_lowercase();
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_ascii_whitespace().nth(1))
            .unwrap_or("/");
        match path {
            "/lm" if lower.contains("if-modified-since: wed, 21 oct 2015 07:28:00 gmt") => {
                b"HTTP/1.1 304 Not Modified\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\nCache-Control: max-age=600\r\nConnection: close\r\n\r\n".to_vec()
            }
            "/lm" => raw_response(
                "200 OK",
                "Last-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\nCache-Control: max-age=0\r\n",
                b"lm",
            ),
            "/pragma" if lower.contains("if-none-match: \"p1\"") => {
                b"HTTP/1.1 304 Not Modified\r\nETag: \"p1\"\r\nCache-Control: max-age=600\r\nConnection: close\r\n\r\n".to_vec()
            }
            "/pragma" => raw_response(
                "200 OK",
                "Pragma: no-cache\r\nETag: \"p1\"\r\n",
                b"p",
            ),
            _ => raw_response("404 Not Found", "", b"unknown"),
        }
    });
    let client = HttpClient::new();
    let lm_url = Url::parse(&format!("{}/lm", live.base)).unwrap();
    let first = client.fetch_url(&lm_url).unwrap();
    assert_eq!(first.text(), "lm");
    assert!(!first.from_cache);
    let second = client.fetch_url(&lm_url).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.text(), "lm");
    assert_eq!(live.count_path("/lm"), 2);
    assert!(
        live.last()
            .to_ascii_lowercase()
            .contains("if-modified-since: wed, 21 oct 2015 07:28:00 gmt")
    );
    let third = client.fetch_url(&lm_url).unwrap();
    assert!(third.from_cache);
    assert_eq!(live.count_path("/lm"), 2);

    let pragma_url = Url::parse(&format!("{}/pragma", live.base)).unwrap();
    let first = client.fetch_url(&pragma_url).unwrap();
    assert_eq!(first.text(), "p");
    let second = client.fetch_url(&pragma_url).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.text(), "p");
    assert_eq!(live.count_path("/pragma"), 2);
    assert!(
        live.last()
            .to_ascii_lowercase()
            .contains("if-none-match: \"p1\"")
    );
    let third = client.fetch_url(&pragma_url).unwrap();
    assert!(third.from_cache);
    assert_eq!(live.count_path("/pragma"), 2);
}

#[test]
fn disk_cache_survives_a_fresh_process() {
    const DIR: &str = "FERRUM_CACHE_CHILD_DIR";
    const URL: &str = "FERRUM_CACHE_CHILD_URL";
    if let (Ok(dir), Ok(raw)) = (std::env::var(DIR), std::env::var(URL)) {
        let url = Url::parse(&raw).unwrap();
        let client = HttpClient {
            cache: HttpCache::new_persistent(PathBuf::from(dir)),
            ..Default::default()
        };
        let response = client.fetch_url(&url).unwrap();
        assert!(response.from_cache, "child process must read disk cache");
        assert_eq!(response.text(), "persisted");
        return;
    }
    let path = std::env::temp_dir().join(format!(
        "ferrum-process-cache-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let live = Live::new(|_| {
        raw_response(
            "200 OK",
            "Cache-Control: max-age=600\r\n",
            b"persisted",
        )
    });
    let url = Url::parse(&format!("{}/disk", live.base)).unwrap();
    let client = HttpClient {
        cache: HttpCache::new_persistent(path.clone()),
        ..Default::default()
    };
    let first = client.fetch_url(&url).unwrap();
    assert!(!first.from_cache);
    assert_eq!(first.text(), "persisted");
    assert_eq!(live.count(), 1);
    drop(client);
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "disk_cache_survives_a_fresh_process",
            "--nocapture",
        ])
        .env(DIR, &path)
        .env(URL, url.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    assert_eq!(live.count(), 1);
    drop(live);
    let _ = fs::remove_dir_all(path);
}

#[test]
fn unsafe_method_invalidates_target_and_same_origin_location() {
    let seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = seq.clone();
    let live = Live::new(move |head| {
        let first = head.lines().next().unwrap_or("");
        let path = first.split_ascii_whitespace().nth(1).unwrap_or("/");
        if path == "/item" && first.starts_with("POST ") {
            return raw_response(
                "303 See Other",
                "Location: /other\r\nCache-Control: max-age=600\r\n",
                b"",
            );
        }
        if path == "/item" || path == "/other" {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            let body = format!("resp-{n}");
            return raw_response("200 OK", "Cache-Control: max-age=600\r\n", body.as_bytes());
        }
        raw_response("404 Not Found", "", b"unknown")
    });
    let client = HttpClient::new();
    let item = Url::parse(&format!("{}/item", live.base)).unwrap();
    let other = Url::parse(&format!("{}/other", live.base)).unwrap();
    let other_first = client.fetch_url(&other).unwrap().text();
    assert_eq!(client.fetch_url(&other).unwrap().text(), other_first);
    assert_eq!(live.count_path("/other"), 1);
    let item_first = client.fetch_url(&item).unwrap().text();
    assert_eq!(client.fetch_url(&item).unwrap().text(), item_first);
    assert_eq!(live.count_path("/item"), 1);

    let posted = client
        .send(HttpRequest::post(
            item.clone(),
            "text/plain",
            b"x".to_vec(),
        ))
        .unwrap();
    assert_eq!(posted.status, 200);
    assert!(!posted.from_cache);
    let other_after = posted.text();
    assert_ne!(other_after, other_first);
    assert_eq!(live.count_path("/item"), 2);
    assert_eq!(live.count_path("/other"), 2);

    let item_second = client.fetch_url(&item).unwrap();
    assert!(!item_second.from_cache);
    assert_ne!(item_second.text(), item_first);
    assert_eq!(live.count_path("/item"), 3);

    let other_cached = client.fetch_url(&other).unwrap();
    assert!(other_cached.from_cache);
    assert_eq!(other_cached.text(), other_after);
    assert_eq!(live.count_path("/other"), 2);
}

#[test]
fn must_revalidate_blocks_stale_force_cache_and_only_if_cached() {
    let live = Live::new(|head| {
        let lower = head.to_ascii_lowercase();
        if lower.contains("if-none-match: \"m1\"") {
            b"HTTP/1.1 304 Not Modified\r\nETag: \"m1\"\r\nCache-Control: max-age=1, must-revalidate\r\nConnection: close\r\n\r\n".to_vec()
        } else {
            raw_response(
                "200 OK",
                "ETag: \"m1\"\r\nCache-Control: max-age=1, must-revalidate\r\n",
                b"mr",
            )
        }
    });
    let client = HttpClient::new();
    let url = Url::parse(&format!("{}/mr", live.base)).unwrap();
    let get = || HttpRequest::subresource_get(url.clone(), &url);
    let first = client.send(get()).unwrap();
    assert_eq!(first.text(), "mr");
    assert!(!first.from_cache);
    assert_eq!(live.count(), 1);
    thread::sleep(Duration::from_millis(1200));

    let mut force = get();
    force.cache_mode = CacheMode::ForceCache;
    let revalidated = client.send(force).unwrap();
    assert!(revalidated.from_cache);
    assert_eq!(revalidated.text(), "mr");
    assert_eq!(live.count(), 2);
    assert!(
        live.last()
            .to_ascii_lowercase()
            .contains("if-none-match: \"m1\"")
    );

    thread::sleep(Duration::from_millis(1200));
    let mut only = get();
    only.cache_mode = CacheMode::OnlyIfCached;
    only.same_origin_only = true;
    assert!(client.send(only).is_err());
    assert_eq!(live.count(), 2);
}

#[test]
fn reload_with_vary_star_discards_previous_cached_variant_in_ram_and_disk() {
    use std::sync::atomic::AtomicUsize;
    let dir = std::env::temp_dir().join(format!(
        "ferrum-vary-star-reload-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let step = Arc::new(AtomicUsize::new(0));
    let step_s = Arc::clone(&step);
    let live = Live::new(move |_| match step_s.fetch_add(1, Ordering::AcqRel) {
        0 => raw_response(
            "200 OK",
            "Cache-Control: public, max-age=300\r\nVary: Accept-Encoding\r\n",
            b"old-v1",
        ),
        1 => raw_response(
            "200 OK",
            "Cache-Control: public, max-age=300\r\nVary: *\r\n",
            b"uncacheable-v2",
        ),
        _ => raw_response(
            "200 OK",
            "Cache-Control: public, max-age=300\r\n",
            b"fresh-v3",
        ),
    });

    let url = Url::parse(&format!("{}/asset", live.base)).unwrap();
    let client = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };

    // 1. Store initial variant (`Vary: Accept-Encoding`) in RAM + disk.
    let first = client.fetch_url(&url).unwrap();
    assert_eq!(first.text(), "old-v1");
    assert!(!first.from_cache);
    assert_eq!(client.fetch_url(&url).unwrap().text(), "old-v1");
    assert_eq!(live.count(), 1);

    // 2. Reload gets `Vary: *` -> uncacheable; must discard previous variant in RAM & disk!
    let mut reload = HttpRequest::get(url.clone());
    reload.cache_mode = CacheMode::Reload;
    let second = client.send(reload).unwrap();
    assert_eq!(second.text(), "uncacheable-v2");
    assert!(!second.from_cache);
    assert_eq!(live.count(), 2);

    // 3. Verify disk copy is ALSO gone after reopening from disk (before populating v3).
    let reopened = HttpClient {
        cache: HttpCache::new_persistent(dir.clone()),
        ..Default::default()
    };
    let mut only_disk = HttpRequest::get(url.clone());
    only_disk.cache_mode = CacheMode::OnlyIfCached;
    only_disk.same_origin_only = true;
    assert!(
        reopened.send(only_disk).is_err(),
        "disk cache must not retain superseded variant after Vary: * reload"
    );

    // 4. Subsequent normal request on original client must NOT serve stale `old-v1`!
    let third = client.fetch_url(&url).unwrap();
    assert_eq!(third.text(), "fresh-v3");
    assert!(!third.from_cache);
    assert_eq!(live.count(), 3);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_invalidate_and_save_never_leaves_dangling_disk_index() {
    let dir = std::env::temp_dir().join(format!(
        "ferrum-concurrent-inv-save-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let live = Live::new(|_| {
        raw_response(
            "200 OK",
            "Cache-Control: public, max-age=300\r\nContent-Type: text/plain\r\n",
            b"payload-data-for-race-test",
        )
    });
    let cache = HttpCache::new_persistent(dir.clone());
    let client = HttpClient {
        cache: cache.clone(),
        ..Default::default()
    };
    let url_str = format!("{}/item", live.base);
    let url = Url::parse(&url_str).unwrap();
    let resp = client.fetch_url(&url).unwrap();

    let barrier = Arc::new(std::sync::Barrier::new(4));
    let mut threads = Vec::new();
    for tid in 0..4 {
        let c = cache.clone();
        let b = Arc::clone(&barrier);
        let r = resp.clone();
        let u = url_str.clone();
        threads.push(thread::spawn(move || {
            b.wait();
            for i in 0..60 {
                if (tid + i) % 2 == 0 {
                    c.store(&u, &r);
                } else {
                    c.invalidate(&u);
                }
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }

    // Finalize with a known live store and verify disk state matches index on reopen!
    cache.store(&url_str, &resp);
    let reopened = HttpCache::new_persistent(dir.clone());
    match reopened.lookup(&url_str) {
        ferrum_net::cache::CacheLookup::Fresh(r) => assert_eq!(r.body, resp.body),
        _ => panic!("expected Fresh disk hit after concurrent invalidate/save"),
    }
    let _ = fs::remove_dir_all(&dir);
}
