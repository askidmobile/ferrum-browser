use super::*;
use std::{fs, path::PathBuf};

struct Temp(PathBuf);
impl Temp {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ferrum-{}-{}-{}",
            label,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        for f in fs::read_dir(&self.0).unwrap().flatten() {
            fs::remove_file(f.path()).unwrap();
        }
        fs::remove_dir(&self.0).unwrap();
    }
}
fn response(key: &str, control: &str) -> HttpResponse {
    HttpResponse {
        final_url: Url::parse(key).unwrap(),
        status: 200,
        reason: "OK".into(),
        version: None,
        headers: vec![("Cache-Control".into(), control.into())],
        body: b"test".to_vec(),
        encoded_body_size: 4,
        duration_ms: 1,
        timing: Default::default(),
        from_cache: false,
        origin_tainted: false,
        tls_info: None,
        csp: None,
        nosniff: false,
    }
}

#[test]
fn persistent_cache_is_bounded_and_rejects_corruption() {
    let tmp = Temp::new("bounded");
    let budgets = CacheBudgets::for_test_bounds(1024 * 1024, 64, 1024, 2);
    let cache = HttpCache::with_budgets(tmp.0.clone(), budgets);
    let urls = [
        "https://example.test/a",
        "https://example.test/b",
        "https://example.test/c",
    ];
    for url in urls {
        cache.store(url, &response(url, "max-age=120"));
    }
    assert_eq!(cache.stats().disk_entries, 2);
    assert!(cache.stats().disk_bytes <= 1024);
    drop(cache);
    let cache = HttpCache::with_budgets(tmp.0.clone(), budgets);
    assert!(matches!(cache.lookup(urls[0]), CacheLookup::Miss));
    assert!(matches!(cache.lookup(urls[1]), CacheLookup::Fresh(_)));
    let name = Key::new(urls[2], "", &[]).name;
    let path = tmp.0.join(name);
    let mut bytes = fs::read(&path).unwrap();
    let n = bytes.len();
    bytes[n - 33] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(cache.lookup(urls[2]), CacheLookup::Miss));
    assert!(!path.exists());
    fs::write(tmp.0.join("user-file.txt"), b"leave untouched").unwrap();
    cache.clear();
    assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
}

#[test]
fn controls_private_age_and_vary() {
    let tmp = Temp::new("private");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let url = "https://example.test/personal?x=1";
    let mut resp = response(url, "private, max-age=999");
    cache.store(url, &resp);
    assert!(matches!(cache.lookup(url), CacheLookup::Fresh(_)));
    assert_eq!(cache.stats().disk_entries, 0);
    resp.headers
        .push(("Cache-Control".into(), "no-store".into()));
    cache.store(url, &resp);
    assert!(matches!(cache.lookup(url), CacheLookup::Miss));
    for (name, value) in [
        ("Vary", "*"),
        ("Age", "130"),
        ("Set-Cookie", "sid=1; Secure"),
        ("Cache-Control", "no-store"),
    ] {
        let mut resp = response(url, "max-age=120");
        resp.headers.push((name.into(), value.into()));
        cache.store(url, &resp);
        assert!(matches!(cache.lookup(url), CacheLookup::Miss));
        assert_eq!(cache.stats().disk_entries, 0);
    }
}
#[test]
fn repeated_security_policies_survive_304_and_disk() {
    let tmp = Temp::new("304");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let url = "https://example.test/page";
    let mut resp = response(url, "no-cache");
    resp.headers.push(("ETag".into(), "\"v1\"".into()));
    cache.store(url, &resp);
    let CacheLookup::Stale { entry, .. } = cache.lookup(url) else {
        panic!()
    };
    let mut refresh = response(url, "max-age=300");
    refresh.status = 304;
    refresh.headers.extend([
        ("Content-Security-Policy".into(), "script-src 'none'".into()),
        ("content-security-policy".into(), "img-src 'none'".into()),
        ("X-Content-Type-Options".into(), "nosniff".into()),
    ]);
    let updated = cache.revalidate_304(url, entry, &refresh);
    drop(cache);
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let CacheLookup::Fresh(copy) = cache.lookup(url) else {
        panic!()
    };
    for r in [updated, copy] {
        assert_eq!(r.body, b"test");
        assert!(r.nosniff);
        let p = r.csp.as_ref().unwrap();
        for k in ["script-src", "img-src"] {
            assert!(!p.allows_url(k, &r.final_url, &r.final_url));
        }
    }
}

#[test]
fn clear_one_partition_survives_restart_and_rejects_stale_writers() {
    let tmp = Temp::new("partition-clear");
    let url = "https://assets.example.org/widget";
    let resp = response(url, "max-age=120");
    let a = Key::new(url, "https://store.test", &[]);
    let b = Key::new(url, "https://other.test", &[]);
    let direct = "http://cdn.store.test:8080/video";
    let scope = SiteDataScope::site(&Url::parse("https://shop.store.test").unwrap()).unwrap();
    let cache = HttpCache::new_persistent(tmp.0.clone());
    for key in [&a, &b] {
        cache.save(key, &resp);
    }
    cache.store(direct, &response(direct, "max-age=120"));
    let (ram, disk) = cache.scope_bytes(&scope);
    assert!(ram > 0 && disk > 0);
    assert_eq!(cache.stats().disk_entries, 3);
    drop(cache);
    let cache = HttpCache::new_persistent(tmp.0.clone());
    assert_eq!(cache.scope_bytes(&scope), (0, disk));
    assert!(matches!(cache.find(&a, false), CacheLookup::Fresh(_)));
    assert!(cache.clear_scope(&scope));
    cache.save(&a, &resp);
    cache.save(&b, &resp);
    assert_eq!(cache.scope_bytes(&scope), (0, 0));
    assert!(matches!(cache.find(&a, false), CacheLookup::Miss));
    assert!(matches!(cache.lookup(direct), CacheLookup::Miss));
    assert!(matches!(cache.find(&b, false), CacheLookup::Fresh(_)));
    assert_eq!(cache.stats().disk_entries, 1);
    drop(cache);
    let cache = HttpCache::new_persistent(tmp.0.clone());
    assert!(matches!(cache.find(&a, false), CacheLookup::Miss));
    assert!(matches!(cache.find(&b, false), CacheLookup::Fresh(_)));
    assert_eq!(cache.stats().disk_entries, 1);
}

#[test]
fn cookie_scope_includes_httponly_and_only_its_own_partition() {
    use crate::CookieJar;
    let tmp = Temp::new("cookie-clear");
    let path = tmp.0.join("cookies.tsv");
    let a = Url::parse("https://shop.store.test").unwrap();
    let b = Url::parse("https://other.test").unwrap();
    let cdn = Url::parse("https://service.example.org").unwrap();
    let jar = CookieJar::load_persistent(path.clone());
    let old = Instant::now();
    let first = "session=1; HttpOnly; Secure; Max-Age=600; Path=/hidden";
    let third = "preferences=on; Partitioned; Secure; Max-Age=600; SameSite=None";
    for site in [&a, &b] {
        assert!(jar.store_from_header(site, first));
        assert!(jar.for_top_level(site).store_from_header(&cdn, third));
    }
    let scope = SiteDataScope::site(&Url::parse("http://store.test").unwrap()).unwrap();
    assert_eq!(jar.count_scope(&scope), 2);
    assert!(jar.clear_scope(&scope));
    assert!(!jar.store_response(&a, first, old));
    assert!(jar.store_response(&b, first, old));
    assert!(!jar.for_top_level(&a).store_response(&cdn, third, old));
    let reloaded = CookieJar::load_persistent(path);
    assert_eq!(reloaded.count_scope(&scope), 0);
    assert_eq!(reloaded.total_count(), 2);
    assert!(reloaded.for_top_level(&b).cookie_header_for(&cdn).is_some());
    assert!(reloaded.for_top_level(&a).cookie_header_for(&cdn).is_none());
}

#[test]
fn no_store_invalidates_only_the_matching_partition() {
    let tmp = Temp::new("no-store-partition");
    let url = "https://cdn.example.test/a";
    let a = Key::new(url, "https://site-a.test", &[]);
    let b = Key::new(url, "https://site-b.test", &[]);
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let fresh = response(url, "max-age=120");
    assert!(cache.save(&a, &fresh));
    assert!(cache.save(&b, &fresh));
    assert_eq!(cache.stats().disk_entries, 2);

    let no_store = response(url, "no-store");
    assert!(!cache.save(&a, &no_store));
    assert!(matches!(cache.find(&a, false), CacheLookup::Miss));
    assert!(matches!(cache.find(&b, false), CacheLookup::Fresh(_)));
    assert_eq!(cache.stats().disk_entries, 1);

    drop(cache);
    let cache = HttpCache::new_persistent(tmp.0.clone());
    assert!(matches!(cache.find(&a, false), CacheLookup::Miss));
    assert!(matches!(cache.find(&b, false), CacheLookup::Fresh(_)));
}

#[test]
fn revalidation_without_date_refreshes_freshness() {
    let cache = HttpCache::new();
    let url = "https://example.test/page";
    let mut stale = response(url, "max-age=0");
    stale.headers.push(("ETag".into(), "\"v1\"".into()));
    stale
        .headers
        .push(("Date".into(), "Mon, 01 Jan 2000 00:00:00 GMT".into()));
    cache.store(url, &stale);
    let CacheLookup::Stale { entry, .. } = cache.lookup(url) else {
        panic!("expected stale entry");
    };
    let mut refresh = response(url, "max-age=60");
    refresh.status = 304;
    refresh.body.clear();
    refresh.headers.push(("ETag".into(), "\"v1\"".into()));
    let updated = cache.revalidate_304(url, entry, &refresh);
    assert_eq!(updated.body, b"test");
    let CacheLookup::Fresh(copy) = cache.lookup(url) else {
        panic!("revalidated entry must be fresh");
    };
    assert_eq!(copy.body, b"test");
}

#[test]
fn expires_age_s_maxage_and_public_control_storage() {
    let tmp = Temp::new("directives");
    let cache = HttpCache::new_persistent(tmp.0.clone());

    let expires = "https://example.test/expires";
    let mut resp = response(expires, "");
    resp.headers.extend([
        ("Date".into(), "Wed, 01 Jan 2031 00:00:00 GMT".into()),
        ("Expires".into(), "Thu, 02 Jan 2031 00:00:00 GMT".into()),
    ]);
    cache.store(expires, &resp);
    let CacheLookup::Fresh(_) = cache.lookup(expires) else {
        panic!("valid Expires must make a response fresh");
    };

    let age = "https://example.test/age";
    let mut resp = response(age, "max-age=600");
    resp.headers.push(("Age".into(), "300".into()));
    cache.store(age, &resp);
    let CacheLookup::Fresh(hit) = cache.lookup(age) else {
        panic!("remaining max-age after Age must be fresh");
    };
    let age_value: u64 = hit.header("Age").unwrap().parse().unwrap();
    assert!((300..=302).contains(&age_value));

    let stale_age = "https://example.test/stale-age";
    let mut resp = response(stale_age, "max-age=600");
    resp.headers.push(("Age".into(), "700".into()));
    cache.store(stale_age, &resp);
    assert!(matches!(cache.lookup(stale_age), CacheLookup::Miss));

    // A private cache must ignore s-maxage and not invent freshness from it.
    let smax = "https://example.test/s-maxage";
    cache.store(smax, &response(smax, "s-maxage=600"));
    assert!(matches!(cache.lookup(smax), CacheLookup::Miss));

    let public = "https://example.test/public";
    cache.store(public, &response(public, "public, max-age=120"));
    assert!(matches!(cache.lookup(public), CacheLookup::Fresh(_)));
    assert_eq!(cache.stats().disk_entries, 3);
}

#[test]
fn disk_reads_cannot_restore_an_entry_after_replacement_or_clear() {
    let tmp = Temp::new("disk-revision");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let url = "https://example.test/asset";
    let key = Key::new(url, "", &[]);
    let mut resp = response(url, "max-age=300");
    cache.save(&key, &resp);
    let start_read = || {
        cache
            .inner
            .lock()
            .unwrap()
            .disk
            .as_mut()
            .unwrap()
            .start_read_name(&key.name)
            .unwrap()
    };
    let current = |ticket: &disk::ReadTicket| {
        cache
            .inner
            .lock()
            .unwrap()
            .disk
            .as_ref()
            .unwrap()
            .current(ticket)
    };
    let first = start_read();
    assert_eq!(first.read(&key).unwrap().entry.decoded_body(), b"test");
    assert!(current(&first));
    resp.body = b"next".to_vec();
    cache.save(&key, &resp);
    assert!(!current(&first));
    let second = start_read();
    assert_eq!(second.read(&key).unwrap().entry.decoded_body(), b"next");
    assert!(current(&second));
    cache.clear();
    assert!(!current(&second));
    assert!(matches!(cache.lookup(url), CacheLookup::Miss));
}

#[test]
fn signed_urls_and_api_credentials_are_not_persisted() {
    let tmp = Temp::new("sensitive-query");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    for query in [
        "access_to%6ben=hidden",
        "v=123&X-Signature=hidden",
        "SESSIONID=hidden",
    ] {
        let url = format!("https://example.test/item.js?{query}");
        cache.store(&url, &response(&url, "max-age=300"));
        assert!(matches!(cache.lookup(&url), CacheLookup::Fresh(_)));
    }
    let url = "https://example.test/item.js";
    let key = Key::new(
        url,
        "https://example.test",
        &[("x-Api-KEY".into(), "hidden".into())],
    );
    assert!(cache.save(&key, &response(url, "max-age=300")));
    assert_eq!(cache.stats().disk_entries, 0);
    let versioned = "https://example.test/item.js?v=1";
    cache.store(versioned, &response(versioned, "max-age=300"));
    assert_eq!(cache.stats().disk_entries, 1);
}

#[test]
fn regular_status_codes_share_the_memory_lru_limit() {
    let cache = HttpCache::new();
    let cap = cache.budgets().memory_entries;
    let first = "https://example.test/item/0";
    for n in 0..=cap {
        let url = format!("https://example.test/item/{n}");
        let mut resp = response(&url, "max-age=300");
        resp.status = if n % 2 == 0 { 200 } else { 404 };
        cache.store(&url, &resp);
    }
    assert_eq!(cache.stats().entries, cap);
    assert!(matches!(cache.lookup(first), CacheLookup::Miss));
    cache.clear();
    assert_eq!(cache.stats().entries, 0);
}

#[test]
fn legacy_disk_response_recovers_encoded_size_before_overwriting_with_frc8() {
    let tmp = Temp::new("disk-legacy");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let url = "https://example.test/asset";
    let key = Key::new(url, "", &[]);
    let mut resp = response(url, "max-age=300");
    resp.encoded_body_size = 17;
    resp.headers
        .push(("Content-Encoding".into(), "gzip".into()));
    resp.headers.push(("Content-Length".into(), "17".into()));
    cache.save(&key, &resp);
    drop(cache);
    let path = tmp.0.join(&key.name);
    let record = fs::read(&path).unwrap();
    assert_eq!(&record[..4], b"FRC8");
    // Synthesize a legacy FRC4 record (no base_name, no vary_fields, no encoded_body_size).
    let mut frc4 = Vec::new();
    frc4.extend_from_slice(b"FRC4");
    frc4.extend_from_slice(&(key.name.len() as u32).to_be_bytes());
    frc4.extend_from_slice(key.name.as_bytes());
    frc4.extend_from_slice(&200u16.to_be_bytes());
    let now = now_epoch_secs();
    frc4.extend_from_slice(&now.to_be_bytes());
    frc4.extend_from_slice(&(now + 300).to_be_bytes());
    frc4.push(0); // must_revalidate
    frc4.extend_from_slice(&2u32.to_be_bytes());
    frc4.extend_from_slice(b"OK");
    frc4.extend_from_slice(&(resp.headers.len() as u32).to_be_bytes());
    for (k, v) in &resp.headers {
        frc4.extend_from_slice(&(k.len() as u32).to_be_bytes());
        frc4.extend_from_slice(k.as_bytes());
        frc4.extend_from_slice(&(v.len() as u32).to_be_bytes());
        frc4.extend_from_slice(v.as_bytes());
    }
    frc4.extend_from_slice(&resp.body);
    let checksum = Sha2::Sha256.hash(&frc4);
    frc4.extend_from_slice(&checksum);
    fs::write(&path, frc4).unwrap();
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let CacheLookup::Fresh(r) = cache.lookup(url) else {
        panic!("missing legacy record")
    };
    assert_eq!(r.body, resp.body);
    assert_eq!(r.encoded_body_size, 17);
    assert_eq!(r.transfer_size(), 0);
    cache.save(&key, &r);
    assert_eq!(&fs::read(&path).unwrap()[..4], b"FRC8");
}

fn style_key(cookie: &str, mode: &str) -> Key {
    let page = Url::parse("https://example.test").unwrap();
    let mut req = HttpRequest::subresource_get(page.join("/asset.css").unwrap(), &page);
    req.resource = Some(crate::ResourcePolicy::new(ResourceKind::Style, None));
    Key::request(
        &req,
        "https://example.test",
        &vec![
            ("Cookie".into(), format!("id={cookie}")),
            ("X-Mode".into(), mode.to_string()),
        ],
        Instant::now(),
        false,
    )
}

fn static_style(key: &Key) -> HttpResponse {
    let mut resp = response(&key.url, "max-age=600");
    resp.headers.extend([
        ("Content-Type".into(), "text/css".into()),
        ("ETag".into(), "\"version\"".into()),
        ("Vary".into(), "X-Mode".into()),
    ]);
    resp
}

#[test]
fn vary_keying_reuses_across_cookie_rotation_and_isolates_vary_headers_and_private() {
    let tmp = Temp::new("vary-keying");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let a = style_key("A", "1");
    let b = style_key("B", "1");
    let other_mode = style_key("B", "2");
    assert_eq!(a.name, b.name, "primary key must not hash Cookie");
    assert!(cache.save(&a, &static_style(&a)));
    assert_eq!(cache.stats().disk_entries, 1);
    drop(cache);

    // After restart: rotating Cookie hits disk cache (Vary: X-Mode only),
    // while changing X-Mode misses cleanly!
    let cache = HttpCache::new_persistent(tmp.0.clone());
    assert!(matches!(cache.find(&b, false), CacheLookup::Fresh(_)));
    assert!(matches!(cache.find(&other_mode, false), CacheLookup::Miss));
    assert!(matches!(cache.find(&a, false), CacheLookup::Fresh(_)));

    // Vary: Cookie MUST isolate different Cookie values and NEVER persist to disk.
    let mut vary_cookie = static_style(&a);
    vary_cookie.headers.push(("Vary".into(), "Cookie".into()));
    let vary_url = "https://example.test/personal.css";
    let mut k1 = style_key("user1", "1");
    k1.url = vary_url.into();
    let k1 = Key::new(vary_url, "https://example.test", &[("Cookie".into(), "sid=u1".into())]);
    let k2 = Key::new(vary_url, "https://example.test", &[("Cookie".into(), "sid=u2".into())]);
    let mut r1 = response(vary_url, "max-age=600");
    r1.headers.push(("Vary".into(), "Cookie".into()));
    r1.body = b"user-1-secret".to_vec();
    let disk_before = cache.stats().disk_entries;
    assert!(cache.save(&k1, &r1));
    assert_eq!(cache.stats().disk_entries, disk_before, "Vary: Cookie must not hit disk");
    assert!(matches!(cache.find(&k1, false), CacheLookup::Fresh(_)));
    assert!(matches!(cache.find(&k2, false), CacheLookup::Miss));

    // Cache-Control: private MUST also isolate across Cookie rotation even without Vary: Cookie.
    let priv_url = "https://example.test/account.json";
    let pk1 = Key::new(priv_url, "https://example.test", &[("Cookie".into(), "sid=u1".into())]);
    let pk2 = Key::new(priv_url, "https://example.test", &[("Cookie".into(), "sid=u2".into())]);
    let mut pr1 = response(priv_url, "private, max-age=600");
    pr1.body = b"private-u1".to_vec();
    assert!(cache.save(&pk1, &pr1));
    assert_eq!(cache.stats().disk_entries, disk_before);
    assert!(matches!(cache.find(&pk1, false), CacheLookup::Fresh(_)));
    assert!(matches!(cache.find(&pk2, false), CacheLookup::Miss));
}

#[test]
fn disk_cache_reads_are_read_only_and_never_touch_mtime() {
    let tmp = Temp::new("disk-readonly");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    let url = "https://example.test/img.png";
    let key = Key::new(url, "", &[]);
    cache.save(&key, &response(url, "max-age=300"));
    drop(cache);

    let path = tmp.0.join(&key.name);
    let mtime_before = fs::metadata(&path).unwrap().modified().unwrap();
    // Mark file read-only so any write-open or set_modified would fail.
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms).unwrap();
    std::thread::sleep(Duration::from_millis(25));

    let cache = HttpCache::new_persistent(tmp.0.clone());
    let CacheLookup::Fresh(hit) = cache.lookup(url) else {
        panic!("read-only disk cache file must still produce a hit");
    };
    assert_eq!(hit.body, b"test");
    let mtime_after = fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "disk cache read must not call set_modified or mutate NTFS metadata"
    );

    // Restore writable permission so Temp::drop can clean up on Windows.
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(false);
    fs::set_permissions(&path, perms).unwrap();
}

#[test]
fn concurrent_disk_writes_and_reads_do_not_deadlock_or_corrupt() {
    use std::sync::Barrier;
    let tmp = Temp::new("disk-concurrent");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    const THREADS: usize = 12;
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let c = cache.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            for i in 0..8 {
                let url = format!("https://cdn.example.test/asset-{t}-{i}.bin");
                let mut resp = response(&url, "max-age=600");
                resp.body = vec![(t * 17 + i) as u8; 4096];
                c.store(&url, &resp);
                let CacheLookup::Fresh(got) = c.lookup(&url) else {
                    panic!("expected fresh hit for {url}");
                };
                assert_eq!(got.body.len(), 4096);
                assert_eq!(got.body[0], (t * 17 + i) as u8);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(cache.stats().disk_entries, THREADS * 8);
}

#[test]
fn vary_index_is_bounded_and_newer_vary_shape_replaces_old_across_restart() {
    // 1. RAM-only cache must bound vary_map size when many distinct Vary URLs are evicted.
    let ram_cache = HttpCache::new();
    let cap = ram_cache.budgets().memory_entries;
    for i in 0..(cap + 64) {
        let url = format!("https://vary-bound.test/item/{i}");
        let mut resp = response(&url, "max-age=600");
        resp.headers.push(("Vary".into(), "X-Theme".into()));
        let key = Key::new(&url, "", &[("X-Theme".into(), "dark".into())]);
        assert!(ram_cache.save(&key, &resp));
    }
    assert!(
        ram_cache.inner.lock().unwrap().vary_map.len() <= cap,
        "vary_map exceeded RAM cache bound"
    );

    // 2. Replacing a non-varying disk entry with a newer Vary: X-Mode entry
    // must select the newer representation after a persistent cache restart.
    let tmp = Temp::new("vary-upgrade");
    let url = "https://vary-upgrade.test/config";
    let k_one = Key::new(url, "", &[("X-Mode".into(), "one".into())]);
    let k_two = Key::new(url, "", &[("X-Mode".into(), "two".into())]);
    {
        let cache = HttpCache::new_persistent(tmp.0.clone());
        let mut old = response(url, "max-age=600");
        old.body = b"old-no-vary".to_vec();
        assert!(cache.save(&k_one, &old));

        let mut newer = response(url, "max-age=600");
        newer.headers.push(("Vary".into(), "X-Mode".into()));
        newer.body = b"new-vary-one".to_vec();
        assert!(cache.save(&k_one, &newer));
    }
    let reopened = HttpCache::new_persistent(tmp.0.clone());
    let CacheLookup::Fresh(hit) = reopened.find(&k_one, false) else {
        panic!("expected fresh hit for newer Vary: X-Mode entry after restart");
    };
    assert_eq!(hit.body, b"new-vary-one");
    assert!(
        matches!(reopened.find(&k_two, false), CacheLookup::Miss),
        "different X-Mode must not hit old non-varying record after restart"
    );
}

#[test]
fn static_cookie_effect_requires_revalidation_and_is_removed_in_memory() {
    let cache = HttpCache::new();
    let key = style_key("A", "1");
    let mut resp = static_style(&key);
    resp.headers.extend([
        ("sEt-coOkie".into(), "sid=secret1".into()),
        ("Set-Cookie".into(), "alt=secret2".into()),
    ]);
    assert!(cache.save(&key, &resp));
    let CacheLookup::Stale { entry, .. } = cache.find(&key, false) else {
        panic!("a cookie effect must always contact the server")
    };
    assert!(entry.must_revalidate);
    assert!(values(&entry.headers, "set-cookie").next().is_none());
    let mut validation = response(&key.url, "max-age=600");
    validation.status = 304;
    validation
        .headers
        .push(("SET-COOKIE".into(), "id=new".into()));
    let fresh = cache.refresh(&key, entry, &validation, None);
    assert!(fresh.header("set-cookie").is_none());
    assert_eq!(cache.stats().entries, 0);

    for (name, value) in [
        ("Cache-Control", "private"),
        ("Cache-Control", "no-store"),
        ("Cache-Control", "no-cache"),
        ("Vary", "Cookie"),
        ("Vary", "Authorization"),
        ("Vary", "Cache-Control"),
        ("Vary", "Referer"),
        ("Vary", "*"),
        ("Content-Disposition", "attachment"),
        ("Content-Type", "text/html"),
        ("Set-Cookie2", "test"),
        ("ETag", "W/\"weak\""),
        ("ETag", "invalid"),
    ] {
        let mut r = resp.clone();
        if matches!(name, "Content-Type" | "ETag") {
            r.headers.retain(|(k, _)| k != name);
        }
        r.headers.push((name.to_string(), value.to_string()));
        assert!(!cache.save(&key, &r), "{name}: {value}");
        assert_eq!(cache.stats().entries, 0);
    }
}

#[test]
fn forget_slot_except_cancels_unpublished_pending_writes_of_older_vary_shape() {
    let dir = std::env::temp_dir().join(format!(
        "ferrum-pending-vary-prune-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let cache = HttpCache::new_persistent(dir.clone());
    let url = "https://cdn.example/widget";
    let key = Key::new(
        url,
        "https://app.example",
        &[
            ("X-Mode".into(), "compact".into()),
            ("X-Theme".into(), "dark".into()),
        ],
    );
    let old_vary = vec!["x-mode".to_owned()];
    let new_vary = vec!["x-theme".to_owned()];
    let old_variant = key.variant_name(&old_vary);
    let new_variant = key.variant_name(&new_vary);
    assert_ne!(old_variant, new_variant);

    // 1. Older writer begins a write for `Vary: X-Mode` (unpublished, not in `by_slot` yet).
    let old_ticket = {
        let mut g = cache.inner.lock().unwrap();
        let old_resp = response(url, "public, max-age=300");
        let old_entry = CacheEntry::from_response(&key, &old_resp, &directives(&old_resp.headers))
            .unwrap();
        let _ = g.remember(
            &key.name,
            &key.slot_prefix,
            &old_variant,
            &old_vary,
            old_entry,
            true,
        );
        g.disk.as_mut().unwrap().begin_write(&old_variant)
    };
    assert!(
        cache
            .inner
            .lock()
            .unwrap()
            .disk
            .as_ref()
            .unwrap()
            .is_write_current(&old_ticket)
    );

    // 2. Newer save publishes `Vary: X-Theme` for the same slot.
    let mut new_resp = response(url, "public, max-age=300");
    new_resp.headers.push(("Vary".into(), "X-Theme".into()));
    new_resp.body = b"theme-dark-body".to_vec();
    assert!(cache.save(&key, &new_resp));

    // 3. The older `Vary: X-Mode` write ticket MUST have been cancelled!
    assert!(
        !cache
            .inner
            .lock()
            .unwrap()
            .disk
            .as_ref()
            .unwrap()
            .is_write_current(&old_ticket),
        "pruning incompatible Vary shape must cancel unpublished pending_writes"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cold_restart_discovers_oldest_variant_beyond_eight_vary_entries() {
    let dir = std::env::temp_dir().join(format!(
        "ferrum-cold-vary-many-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let url = "https://cdn.example/localized";
    {
        let cache = HttpCache::new_persistent(dir.clone());
        for i in 0..12 {
            let lang = format!("lang-{i:02}");
            let key = Key::new(
                url,
                "https://app.example",
                &[("Accept-Language".into(), lang.clone())],
            );
            let mut resp = response(url, "public, max-age=600");
            resp.headers.push(("Vary".into(), "Accept-Language".into()));
            resp.body = format!("body-{lang}").into_bytes();
            assert!(cache.save(&key, &resp));
        }
        assert_eq!(cache.stats().disk_entries, 12);
    }

    // Reopen cold cache (`vary_map` empty) and immediately fetch the OLDEST
    // variant (`lang-00`, well beyond the first 8 entries).
    let reopened = HttpCache::new_persistent(dir.clone());
    assert_eq!(reopened.stats().disk_entries, 12);
    for idx in [0usize, 1, 11, 5] {
        let lang = format!("lang-{idx:02}");
        let key = Key::new(
            url,
            "https://app.example",
            &[("Accept-Language".into(), lang.clone())],
        );
        let CacheLookup::Fresh(hit) = reopened.find(&key, false) else {
            panic!("expected cold disk hit for {lang} among 12 Vary variants");
        };
        assert_eq!(hit.body, format!("body-{lang}").into_bytes());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lz4_compresses_text_assets_in_ram_and_frc8_disk_and_reads_legacy_frc7() {
    let tmp = Temp::new("lz4-frc8");
    let cache = HttpCache::new_persistent(tmp.0.clone());

    // 1. Compressible JS asset shrinks drastically in both RAM and disk.
    let js_url = "https://cdn.example.test/app.js";
    let js_body = b"export function renderWidget(node, state) { return node.innerHTML = state.title; }\n".repeat(400);
    let mut js_resp = response(js_url, "public, max-age=600");
    js_resp.headers.push(("Content-Type".into(), "application/javascript".into()));
    js_resp.body = js_body.clone();
    js_resp.encoded_body_size = js_body.len();
    cache.store(js_url, &js_resp);

    let stats = cache.stats();
    assert_eq!(stats.compressed_entries, 1);
    assert!(
        stats.total_bytes * 3 < stats.logical_bytes,
        "expected >=3x RAM savings: stored={} logical={}",
        stats.total_bytes,
        stats.logical_bytes
    );
    assert!(
        stats.disk_bytes * 3 < js_body.len(),
        "expected >=3x disk savings: disk={} raw={}",
        stats.disk_bytes,
        js_body.len()
    );

    // 2. Already-compressed PNG skips LZ4 and stores raw without loss.
    let png_url = "https://cdn.example.test/photo.png";
    let mut png_resp = response(png_url, "public, max-age=600");
    png_resp.headers.push(("Content-Type".into(), "image/png".into()));
    png_resp.body = vec![0xAB; 4096];
    cache.store(png_url, &png_resp);
    assert_eq!(cache.stats().compressed_entries, 1);

    // 3. Round-trip across cold restart verifies FRC8 compressed payload.
    drop(cache);
    let reopened = HttpCache::new_persistent(tmp.0.clone());
    let CacheLookup::Fresh(hit) = reopened.lookup(js_url) else {
        panic!("expected fresh FRC8 compressed hit after restart");
    };
    assert_eq!(hit.body, js_body);
    assert_eq!(reopened.stats().compressed_entries, 1);

    // 4. Legacy FRC7 record remains readable and compresses seamlessly in RAM.
    let legacy_url = "https://cdn.example.test/legacy.css";
    let legacy_key = Key::new(legacy_url, "", &[]);
    let legacy_body = b".card { display: flex; gap: 12px; padding: 16px; }\n".repeat(120);
    let now = now_epoch_secs();
    let mut frc7 = Vec::new();
    frc7.extend_from_slice(b"FRC7");
    let put = |buf: &mut Vec<u8>, s: &str| {
        buf.extend_from_slice(&(s.len() as u32).to_be_bytes());
        buf.extend_from_slice(s.as_bytes());
    };
    put(&mut frc7, &legacy_key.name);
    put(&mut frc7, &legacy_key.name);
    frc7.extend_from_slice(&0u32.to_be_bytes()); // vary_len
    frc7.extend_from_slice(&200u16.to_be_bytes());
    frc7.extend_from_slice(&now.to_be_bytes());
    frc7.extend_from_slice(&(now + 600).to_be_bytes());
    frc7.extend_from_slice(&(legacy_body.len() as u64).to_be_bytes());
    frc7.push(0); // must_revalidate
    put(&mut frc7, "OK");
    frc7.extend_from_slice(&2u32.to_be_bytes());
    put(&mut frc7, "Cache-Control");
    put(&mut frc7, "max-age=600");
    put(&mut frc7, "Content-Type");
    put(&mut frc7, "text/css");
    frc7.extend_from_slice(&legacy_body);
    let digest = Sha2::Sha256.hash(&frc7);
    frc7.extend_from_slice(&digest);
    fs::write(tmp.0.join(&legacy_key.name), &frc7).unwrap();

    let reopened2 = HttpCache::new_persistent(tmp.0.clone());
    let CacheLookup::Fresh(css_hit) = reopened2.lookup(legacy_url) else {
        panic!("legacy FRC7 record must remain readable");
    };
    assert_eq!(css_hit.body, legacy_body);
    assert_eq!(reopened2.stats().compressed_entries, 1);
}

#[test]
fn active_tab_priority_protects_15pct_ram_only_reserve_and_trims_idle_disk_entries() {
    let tmp = Temp::new("active-tab-trim");
    let budgets = CacheBudgets::for_test_bounds(100 * 1024, 64, 4 * 1024 * 1024, 256);
    let cache = HttpCache::with_budgets(tmp.0.clone(), budgets);
    cache.set_tab_policy_timings(
        Duration::from_millis(20),
        Duration::from_millis(60),
        Duration::from_millis(40),
    );

    let site_a = Url::parse("https://alpha.test/").unwrap();
    let site_b = Url::parse("https://beta.test/").unwrap();

    // Activate Tab 1 on alpha.test and populate durable + private (RAM-only) entries.
    cache.set_active_tab(1, Some(&site_a));
    let a_durable_url = "https://alpha.test/app.bin";
    let a_durable_key = Key::new(a_durable_url, "https://alpha.test", &[]);
    let mut a_durable_resp = response(a_durable_url, "public, max-age=600");
    a_durable_resp.headers.push(("Content-Type".into(), "image/png".into()));
    a_durable_resp.body = vec![0x11; 24 * 1024];
    assert!(cache.save_for_tab(&a_durable_key, &a_durable_resp, Some(1)));

    let a_private_url = "https://alpha.test/me.bin";
    let a_private_key = Key::new(a_private_url, "https://alpha.test", &[]);
    let mut a_private_resp = response(a_private_url, "private, max-age=600");
    a_private_resp.headers.push(("Content-Type".into(), "image/png".into()));
    // 8 KiB fits safely inside the 15% protected reserve (~15 KiB of 100 KiB).
    a_private_resp.body = vec![0x22; 8 * 1024];
    assert!(cache.save_for_tab(&a_private_key, &a_private_resp, Some(1)));
    assert_eq!(cache.stats().disk_entries, 1);

    // Switch to Tab 2 (beta.test) and wait past trim delay + idle grace.
    cache.set_active_tab(2, Some(&site_b));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let has_durable_in_ram = cache
            .inner
            .lock()
            .unwrap()
            .entries
            .contains_key(&a_durable_key.name);
        if !has_durable_in_ram {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // Alpha's disk-backed entry MUST be trimmed from RAM, while its RAM-only
    // private entry MUST remain protected in the 15% reserve!
    let a_private_variant = a_private_key.variant_name(&["cookie".to_owned()]);
    {
        let g = cache.inner.lock().unwrap();
        assert!(
            !g.entries.contains_key(&a_durable_key.name),
            "inactive disk-backed entry must be evicted after delay"
        );
        assert!(
            g.entries.contains_key(&a_private_variant),
            "inactive RAM-only private entry must be protected inside 15% reserve"
        );
    }
    assert!(matches!(cache.find(&a_private_key, false), CacheLookup::Fresh(_)));

    // Oversized inactive RAM-only entries above the 15% reserve must still be bounded.
    let mut big_private_resp = response("https://alpha.test/big.bin", "private, max-age=600");
    big_private_resp.headers.push(("Content-Type".into(), "image/png".into()));
    big_private_resp.body = vec![0x33; 20 * 1024];
    let big_private_key = Key::new("https://alpha.test/big.bin", "https://alpha.test", &[]);
    assert!(cache.save_for_tab(&big_private_key, &big_private_resp, Some(1)));
    // Trigger trim via inner helper and verify inactive RAM-only stays <= 15% reserve.
    {
        let mut g = cache.inner.lock().unwrap();
        g.trim_inactive_ram(Instant::now() + Duration::from_secs(60), Duration::from_millis(1));
        let inactive_ram_only: usize = g
            .entries
            .values()
            .filter(|e| !g.is_active_entry(e) && !e.durable_on_disk)
            .map(CacheEntry::size)
            .sum();
        assert!(
            inactive_ram_only <= g.budgets.memory_reserve_bytes,
            "inactive RAM-only bytes ({inactive_ram_only}) must not exceed 15% reserve ({})",
            g.budgets.memory_reserve_bytes
        );
    }

    // Switch back to Tab 1 (alpha.test): background prefetcher must warm
    // alpha's disk-backed entry back into RAM automatically!
    cache.set_active_tab(1, Some(&site_a));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let warmed = cache
            .inner
            .lock()
            .unwrap()
            .entries
            .contains_key(&a_durable_key.name);
        if warmed {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        cache
            .inner
            .lock()
            .unwrap()
            .entries
            .contains_key(&a_durable_key.name),
        "switching back to Tab 1 must prefetch its disk-backed entry in background"
    );
    assert!(cache.stats().prefetched_entries >= 1);
    let CacheLookup::Fresh(hit) = cache.find(&a_durable_key, false) else {
        panic!("prefetched entry must serve a fresh RAM hit");
    };
    assert_eq!(hit.body, a_durable_resp.body);
}

#[test]
fn cold_restart_prefetch_warms_active_site_partition_without_leaking_urls() {
    let tmp = Temp::new("cold-prefetch");
    let site = Url::parse("https://portal.test/news").unwrap();
    let asset_url = "https://cdn.example.org/bundle.js";
    let key = Key::new(
        asset_url,
        "https://portal.test",
        &[("Accept-Encoding".into(), "gzip".into())],
    );
    let body = b"function bootPortal(){ return 'ok'; }\n".repeat(250);
    {
        let cache = HttpCache::new_persistent(tmp.0.clone());
        let mut resp = response(asset_url, "public, max-age=600");
        resp.headers.push(("Content-Type".into(), "application/javascript".into()));
        resp.headers.push(("Vary".into(), "Accept-Encoding".into()));
        resp.body = body.clone();
        assert!(cache.save(&key, &resp));
        assert_eq!(cache.stats().disk_entries, 1);
    }

    // Reopen completely cold (empty RAM, empty tab_working_sets, empty vary_map).
    let reopened = HttpCache::new_persistent(tmp.0.clone());
    reopened.set_tab_policy_timings(
        Duration::from_millis(10),
        Duration::from_secs(30),
        Duration::from_secs(30),
    );
    assert_eq!(reopened.stats().entries, 0);

    reopened.set_active_tab(7, Some(&site));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && reopened.stats().entries == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }

    let stats = reopened.stats();
    assert_eq!(stats.entries, 1, "cold partition entry must warm into RAM");
    assert_eq!(stats.compressed_entries, 1, "LZ4 payload must stay compressed in RAM without recompression");
    assert!(stats.prefetched_entries >= 1);
    // Privacy: URL was never serialized to disk, so list_entries() stays empty until requested.
    assert!(reopened.list_entries().is_empty());

    // Subsequent lookup hits RAM directly (including Vary resolution) and populates URL.
    let bytes_before_url = reopened.stats().total_bytes;
    let logical_before_url = reopened.stats().logical_bytes;
    let CacheLookup::Fresh(hit) = reopened.find(&key, false) else {
        panic!("cold-prefetched Vary entry must hit RAM cleanly");
    };
    assert_eq!(hit.body, body);
    assert_eq!(reopened.list_entries().len(), 1);
    assert_eq!(
        reopened.stats().total_bytes,
        bytes_before_url + asset_url.len(),
        "attaching URL to cold-prefetched entry must update stored byte accounting"
    );
    assert_eq!(
        reopened.stats().logical_bytes,
        logical_before_url + asset_url.len(),
        "attaching URL to cold-prefetched entry must update logical byte accounting"
    );

    // Clearing the site scope afterwards must drain counters back to exact zero without underflow.
    let scope = SiteDataScope::site(&site).unwrap();
    assert!(reopened.clear_scope(&scope));
    let after_clear = reopened.stats();
    assert_eq!(after_clear.entries, 0);
    assert_eq!(after_clear.total_bytes, 0);
    assert_eq!(after_clear.logical_bytes, 0);
}

#[test]
fn about_page_focus_does_not_evict_previous_web_tab_cache() {
    let tmp = Temp::new("about-cache-focus");
    let cache = HttpCache::new_persistent(tmp.0.clone());
    cache.set_tab_policy_timings(
        Duration::from_millis(10),
        Duration::from_millis(40),
        Duration::from_millis(20),
    );

    let site = Url::parse("https://docs.test/").unwrap();
    let about_cache = Url::parse("about:cache").unwrap();
    cache.set_active_tab(1, Some(&site));
    let asset = "https://docs.test/style.css";
    let key = Key::new(asset, "https://docs.test", &[]);
    assert!(cache.save_for_tab(&key, &response(asset, "public, max-age=600"), Some(1)));

    // Opening `about:cache` must keep docs.test active and warm in RAM.
    cache.set_active_tab(2, Some(&about_cache));
    std::thread::sleep(Duration::from_millis(90));
    assert_eq!(cache.stats().entries, 1);
    assert_eq!(cache.stats().active_tab_entries, 1);
}

#[test]
fn rapid_tab_switching_cancels_intermediate_prefetch() {
    let tmp = Temp::new("rapid-switch");
    let site_b = Url::parse("https://middle.test/").unwrap();
    let site_c = Url::parse("https://final.test/").unwrap();
    let key_b = Key::new("https://middle.test/app.js", "https://middle.test", &[]);
    let key_c = Key::new("https://final.test/app.js", "https://final.test", &[]);
    {
        let cache = HttpCache::new_persistent(tmp.0.clone());
        assert!(cache.save(&key_b, &response(&key_b.url, "public, max-age=600")));
        assert!(cache.save(&key_c, &response(&key_c.url, "public, max-age=600")));
    }

    let reopened = HttpCache::new_persistent(tmp.0.clone());
    reopened.set_tab_policy_timings(
        Duration::from_millis(80),
        Duration::from_secs(30),
        Duration::from_secs(30),
    );
    // Rapidly flick through Tab B -> Tab C within the 80 ms debounce window.
    reopened.set_active_tab(2, Some(&site_b));
    std::thread::sleep(Duration::from_millis(10));
    reopened.set_active_tab(3, Some(&site_c));

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if reopened.inner.lock().unwrap().entries.contains_key(&key_c.name) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let g = reopened.inner.lock().unwrap();
    assert!(g.entries.contains_key(&key_c.name), "final active tab must be prefetched");
    assert!(
        !g.entries.contains_key(&key_b.name),
        "skipped intermediate tab must not have been loaded from disk"
    );
}
