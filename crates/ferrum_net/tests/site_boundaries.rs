//! Offline origin, persistence, and cookie tests. No requests are sent.
use ferrum_net::{CookieJar, HttpClient, ReferrerPolicy, Url};
fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

#[test]
fn hosts_are_compared_after_normalization() {
    let canonical = url("https://xn--e1afmkfd.xn--p1ai/");
    for host in [
        "Пример.РФ",
        "пример。рф",
        "%D0%BF%D1%80%D0%B8%D0%BC%D0%B5%D1%80.рф",
    ] {
        assert!(canonical.same_origin(&url(&format!("https://{host}:443/"))));
    }
    for invalid in [
        "https://a／b.example/",
        "https://a%3ab/",
        "https://example.test:65536",
        "http://127.0.0.256",
        "http://\u{202e}example.com/",
    ] {
        assert!(Url::parse(invalid).is_err());
        assert_eq!(
            Url::from_user_input(invalid, "https://search.test/?q={query}").to_string(),
            "about:invalid-url"
        );
    }
    for local in ["http://0177.1/", "http://0x7f000001/", "http://2130706433/"] {
        assert_eq!(url(local).host, "127.0.0.1");
    }
    assert!(!url("http://a.example.org").is_same_site(&url("https://b.example.org")));
    assert!(url("https://a.example.org").is_same_site(&url("https://b.example.org")));
    assert!(!url("https://a.github.io").is_same_site(&url("https://b.github.io")));
}

#[test]
fn web_credentials_do_not_reach_navigation_transport_or_referrer() {
    let s = "https://u:p@example.test/hello?x#y";
    let object = Url::parse_web(s, None).unwrap();
    assert_eq!(object.password(), "p");
    assert_eq!(object.to_string(), s);
    assert!(
        HttpClient::new()
            .fetch_url(&object)
            .unwrap_err()
            .contains("credentials")
    );
    let referer = ReferrerPolicy::UnsafeUrl.apply(&object, &object).unwrap();
    assert_eq!(referer.to_string(), "https://example.test/hello?x");
    assert_eq!(url(s).to_string(), "https://example.test/hello?x#y");
    for raw in [s, "u:p@localhost", "u:p@host.example/file"] {
        assert_eq!(
            Url::from_user_input(raw, "https://search.test/?q={query}").to_string(),
            "about:invalid-url"
        );
    }
}

#[test]
fn cookie_rules_for_domains_prefixes_and_overlay() {
    let jar = CookieJar::new();
    let page = url("https://shop.consumer.github.io/account");
    assert!(!jar.store_from_header(&page, "sid=1; Domain=github.io"));
    assert!(jar.store_from_header(&page, "sid=2; Domain=consumer.github.io; Secure; Path=/"));
    assert!(!jar.store_from_header(
        &url("http://shop.consumer.github.io/"),
        "sid=3; Path=/account"
    ));
    assert!(!jar.store_from_js(&page, "__HTTP-secret=1; Secure"));
    assert!(!jar.store_from_header(
        &page,
        "__hOSt-app=1; Secure; Domain=shop.consumer.github.io; Path=/"
    ));
    assert!(jar.store_from_header(&page, "__Host-Http-id=4; Path=/; Secure; HttpOnly"));
    assert_eq!(jar.cookie_header_for_js(&page), "sid=2");
    let shared = url("https://github.io/");
    assert!(jar.store_from_header(&shared, "root=1; Domain=github.io"));
    assert_eq!(jar.cookie_header_for_js(&page), "sid=2");
}

#[test]
fn partitioned_cookies_and_deletion_survive_restart() {
    let path = std::env::temp_dir().join(format!(
        "ferrum-cookie-{}-{}.tsv",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let widget = url("https://widgets.example.test/frame");
    let shop = url("https://shop.seller.test/");
    let forum = url("https://forum.test/");
    {
        let jar = CookieJar::load_persistent(path.clone());
        let a = jar.for_top_level(&shop);
        let b = jar.for_top_level(&forum);
        assert!(!a.store_from_header(&widget, "id=bad; Partitioned; SameSite=None"));
        assert!(!a.store_from_header(&widget, "id=bad; SameSite=Strict; Secure"));
        for (j, v) in [(&a, "a"), (&b, "b")] {
            assert!(j.store_from_header(
                &widget,
                &format!("id={v}; Partitioned; Secure; SameSite=None; Max-Age=600")
            ));
        }
        assert_eq!(
            a.for_top_level(&forum).cookie_header_for_js(&widget),
            "id=a"
        );
        assert_eq!(b.cookie_header_for_js(&widget), "id=b");
        assert!(jar.cookie_header_for(&widget).is_none());
        for key in ["session", "gone"] {
            assert!(jar.store_from_header(&shop, &format!("{key}=1; Secure; Max-Age=600")));
        }
        assert!(jar.store_from_header(&shop, "session=2; Secure"));
        assert!(jar.store_from_header(&shop, "gone=0; Max-Age=0; Secure"));
        assert_eq!(jar.cookie_header_for_js(&shop), "session=2");
    }
    let jar = CookieJar::load_persistent(path.clone());
    assert_eq!(
        jar.for_top_level(&shop).cookie_header_for_js(&widget),
        "id=a"
    );
    assert_eq!(
        jar.for_top_level(&url("https://help.seller.test/"))
            .cookie_header_for_js(&widget),
        "id=a"
    );
    assert_eq!(
        jar.for_top_level(&forum).cookie_header_for_js(&widget),
        "id=b"
    );
    assert_eq!(
        jar.for_top_level(&url("http://shop.seller.test/"))
            .cookie_header_for_js(&widget),
        ""
    );
    assert!(jar.cookie_header_for(&shop).is_none());
    std::fs::remove_file(path).unwrap();
}
