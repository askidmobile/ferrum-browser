//! Optional real-origin smoke test. Uses an empty HTTP cache and an
//! in-memory cookie jar. No browser profile, logged-in session or renderer.
use ferrum_net::{HttpCache, HttpClient, HttpRequest, ResourceKind, ResourcePolicy, Url};
use std::{
    fs,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        HttpCache::new_persistent(self.0.clone()).clear();
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
#[ignore = "Requires public HTTPS access to www.apple.com"]
fn live_apple_assets_ram_and_disk() {
    live_assets_ram_and_disk("https://www.apple.com/");
}

#[test]
#[ignore = "Requires public HTTPS access to www.wikipedia.org"]
fn live_wikipedia_assets_ram_and_disk() {
    live_assets_ram_and_disk("https://www.wikipedia.org/");
}

fn live_assets_ram_and_disk(origin: &str) {
    let dir = Scratch(std::env::temp_dir().join(format!(
        "ferrum-assets-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    )));
    fs::create_dir(&dir.0).unwrap();
    let mut client = HttpClient {
        cache: HttpCache::new_persistent(dir.0.clone()),
        ..Default::default()
    };
    let home = Url::parse(origin).unwrap();
    let document = client.fetch_url(&home).unwrap();
    assert_eq!(document.status, 200);
    assert!(home.same_origin(&document.final_url));
    let t = document.timing;
    assert!(t.dns_start.unwrap() <= t.dns_end.unwrap());
    assert!(t.dns_end.unwrap() <= t.connect_start.unwrap());
    assert!(t.connect_start.unwrap() <= t.secure_start.unwrap());
    assert!(t.secure_start.unwrap() <= t.connect_end.unwrap());
    assert!(t.connect_end.unwrap() <= t.request_start.unwrap());
    assert!(t.request_start.unwrap() <= t.response_start.unwrap());
    assert!(t.response_start.unwrap() <= t.response_end);
    eprintln!("HTTPS network timing: {t:?}");
    eprintln!(
        "document {:?} in {} ms, {} cookies",
        document.version,
        document.duration_ms,
        client.cookies.count_for_url(&home)
    );
    let html = document.text();
    let mut assets = Vec::new();
    for (attr, ext, kind) in [
        ("href=\"", ".css", ResourceKind::Style),
        ("src=\"", ".js", ResourceKind::Script),
        ("src=\"", ".png", ResourceKind::Image),
        ("src=\"", ".svg", ResourceKind::Image),
    ] {
        let mut added = 0;
        for value in html.split(attr).skip(1) {
            let Some((path, _)) = value.split_once('"') else {
                continue;
            };
            if path.starts_with("data:") || !path.ends_with(ext) {
                continue;
            }
            let Ok(url) = home.join_subresource(path) else {
                continue;
            };
            if !home.same_origin(&url)
                || url.query.is_some()
                || assets.iter().any(|r: &HttpRequest| r.url == url)
            {
                continue;
            }
            let mut request = HttpRequest::subresource_get(url, &home);
            request.resource = Some(ResourcePolicy::new(kind, None));
            request.redirect = ferrum_net::RedirectMode::Error;
            assets.push(request);
            added += 1;
            if added == 5 {
                break;
            }
        }
    }
    assert!(!assets.is_empty(), "no same-origin assets found");
    for phase in [
        "cold",
        "memory",
        "disk",
        "new-session",
        "restarted-session",
        "without-cookies",
    ] {
        if phase == "new-session" {
            // A new anonymous visit can receive a different set of cookies.
            // Keep only the scratch cache on disk. Never log cookie values.
            let old = client.cookies.cookie_header_for(&home);
            client = HttpClient::new();
            let document = client.fetch_url(&home).unwrap();
            assert_eq!(document.status, 200);
            assert!(home.same_origin(&document.final_url));
            eprintln!(
                "top-level cookies changed on restart: {}",
                old != client.cookies.cookie_header_for(&home)
            );
        }
        if matches!(phase, "disk" | "new-session" | "restarted-session") {
            // Reopen only the cache. The cookie context must match exactly.
            client.cache = HttpCache::new_persistent(dir.0.clone());
        }
        if phase == "without-cookies" {
            client.cookies.clear();
        }
        let start = Instant::now();
        let mut hits = 0;
        let mut decoded = 0;
        let mut transferred = 0;
        let mut validated = 0;
        for req in &assets {
            let r = client.send(req.clone()).unwrap();
            assert_eq!(r.status, 200);
            assert!(!r.body.is_empty());
            decoded += r.body.len();
            if phase == "cold" {
                eprintln!(
                    "{:?} {} bytes, CC {:?}, ETag {}, Last-Modified {}, Vary {:?}, Set-Cookie {}",
                    req.resource.as_ref().unwrap().kind,
                    r.encoded_body_size,
                    r.header("cache-control"),
                    r.header("etag").is_some(),
                    r.header("last-modified").is_some(),
                    r.header("vary"),
                    r.header("set-cookie").is_some(),
                );
            }
            if r.from_cache {
                assert!(r.header("set-cookie").is_none());
            }
            if r.from_cache && r.version.is_none() {
                hits += 1;
            } else if r.from_cache {
                validated += 1;
            } else {
                transferred += r.encoded_body_size;
            }
        }
        eprintln!(
            "{phase}: {hits}/{} local hits, {validated} revalidations, {transferred} network body bytes, {decoded} decoded bytes, {} disk entries, {:?}",
            assets.len(),
            client.cache.stats().disk_entries,
            start.elapsed()
        );
    }
}
