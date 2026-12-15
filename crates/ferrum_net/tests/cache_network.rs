//! Real HTTP and disk, with a loopback server. Requests are counted on
//! the server so a response falsely marked as a cache hit cannot pass.
use ferrum_net::{HttpCache, HttpClient, HttpRequest, Url, cache::ByteRange};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::{SystemTime, UNIX_EPOCH},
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
            let mut extra = String::new();
            let mut control = "max-age=600";
            let body = match path {
                "/vary" => {
                    extra = "Vary: X-Theme\r\n".into();
                    get("X-Theme")
                }
                "/auth" => get("Cookie"),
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
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(path.clone()),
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
    client.cache = HttpCache::new_persistent(path.clone());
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
