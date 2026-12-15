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
        duration_ms: 1,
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
    let limits = [Size {
        bytes: 1024,
        entries: 2,
    }; 2];
    let cache = HttpCache::with_limits(tmp.0.clone(), limits);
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
    let cache = HttpCache::with_limits(tmp.0.clone(), limits);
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
