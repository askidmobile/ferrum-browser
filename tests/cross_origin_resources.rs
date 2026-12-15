//! Network, cache and redirect paths all apply the embedding page's policy.
mod common;
use common::{response, server};
use ferrum_net::{
    Credentials, EmbedPolicy, EmbedderPolicy, HttpClient, HttpRequest, ResourceKind,
    ResourcePolicy, Url,
};

fn request(base: &str, path: &str, origin: &Url) -> HttpRequest {
    let target = Url::parse(&format!("{base}/{path}")).unwrap();
    let mut request = HttpRequest::subresource_get(target, origin);
    request.resource = Some(ResourcePolicy::new(ResourceKind::Script, None));
    request
}

fn other() -> Url {
    Url::parse("http://127.0.0.1:1/page").unwrap()
}

#[test]
fn cached_response_policy_is_checked_for_each_distinct_request() {
    let (base, server) = server(1, |_| {
        response(
            "200 OK",
            "Content-Type: text/javascript\r\nCache-Control: max-age=600\r\n",
            "test()",
        )
    });
    // Keep Origin, Referer, Sec-Fetch-Site and the cache partition
    // unchanged. Only the embedding document's policy changes.
    let mut http = HttpClient::new();
    let first = http.send(request(&base, "cache", &other())).unwrap();
    assert!(!first.from_cache);
    assert!(
        http.send(request(&base, "cache", &other()))
            .unwrap()
            .from_cache
    );
    server.join().unwrap();
    http.embedder_policy = EmbedderPolicy::RequireCorp;
    let blocked = http.send(request(&base, "cache", &other())).unwrap_err();
    assert!(
        blocked.contains("Cross-Origin-Resource-Policy"),
        "{blocked}"
    );
}

#[test]
fn opaque_fetch_redirects_and_explicit_cors_have_distinct_permissions() {
    let (base, server) = server(5, |head| {
        if head.starts_with("GET /redirect ") {
            return response("302 Found", "Location: /restricted\r\n", "");
        }
        if head.starts_with("GET /json ") {
            return response("200 OK", "Content-Type: application/json\r\n", "{}");
        }
        response(
            "200 OK",
            "Content-Type: text/javascript\r\nAccess-Control-Allow-Origin: *\r\nCross-Origin-Resource-Policy: same-origin\r\n",
            "ok",
        )
    });
    let http = HttpClient::new();
    let origin = other();
    let e = http.send(request(&base, "redirect", &origin)).unwrap_err();
    assert!(e.contains("Cross-Origin-Resource-Policy"), "{e}");
    let mut r = request(&base, "restricted", &origin);
    r.resource = None;
    r.no_cors = true;
    let e = http
        .send_for_script(r, &origin, None, Credentials::Include)
        .unwrap_err();
    assert!(e.contains("Cross-Origin-Resource-Policy"), "{e}");
    let mut r = request(&base, "allowed", &origin);
    r.resource.as_mut().unwrap().cors = Some(Credentials::Omit);
    let result = http.send(r).unwrap();
    assert_eq!(result.text(), "ok");
    assert!(!result.origin_tainted);
    assert!(
        http.send(request(&base, "json", &origin))
            .unwrap_err()
            .contains("opaque document")
    );
    server.join().unwrap();
}

#[test]
fn credentialless_omits_outgoing_cookies_and_ignores_set_cookie() {
    let (base, server) = server(3, |head| {
        let has_cookie = head.to_ascii_lowercase().contains("cookie: marker=yes");
        if head.starts_with("GET /local ") {
            assert!(has_cookie, "{head}");
            return response("200 OK", "Content-Type: text/javascript\r\n", "ok");
        }
        assert!(!has_cookie, "{head}");
        response(
            "200 OK",
            "Content-Type: text/javascript\r\nSet-Cookie: marker=replaced; Path=/\r\n",
            "ok",
        )
    });
    let http = HttpClient {
        embedder_policy: EmbedderPolicy::Credentialless,
        ..HttpClient::default()
    };
    let same = Url::parse(&format!("{base}/page")).unwrap();
    assert!(http.cookies.store_from_js(&same, "marker=yes; Path=/"));
    assert!(
        http.send(request(&base, "remote", &other()))
            .unwrap()
            .origin_tainted
    );
    let mut r = request(&base, "fetch", &other());
    r.resource = None;
    r.no_cors = true;
    let filtered = http
        .send_for_script(r, &other(), None, Credentials::Include)
        .unwrap();
    assert_eq!(filtered.status, 0);
    assert!(filtered.body.is_empty());
    assert!(filtered.headers.is_empty());
    assert_eq!(http.cookies.cookie_header_for_js(&same), "marker=yes");
    http.send(request(&base, "local", &same)).unwrap();
    server.join().unwrap();
}

#[test]
fn require_corp_restricts_embedded_documents_and_scripts() {
    let (base, server) = server(5, |head| {
        let mut headers = "Content-Type: text/javascript\r\n".to_owned();
        if head.starts_with("GET /child ")
            || head.starts_with("GET /opted ")
            || head.starts_with("GET /script ")
        {
            headers.push_str("Cross-Origin-Resource-Policy: cross-origin\r\n");
        }
        if head.starts_with("GET /opted ") || head.starts_with("GET /inside ") {
            headers
                .push_str("Cross-Origin-Embedder-Policy: credentialless; report-to=\"mode\"\r\n");
        }
        response("200 OK", &headers, "ok")
    });
    let http = HttpClient {
        embedder_policy: EmbedderPolicy::RequireCorp,
        ..HttpClient::default()
    };
    assert!(http.send(request(&base, "no", &other())).is_err());
    assert!(http.send(request(&base, "script", &other())).is_ok());
    let child = |path| {
        let mut r = request(&base, path, &other());
        r.resource = None;
        r.embedding = Some(EmbedPolicy {
            ancestors: vec![other()],
            parent_policy: None,
            object: false,
        });
        http.send(r)
    };
    assert!(child("child").unwrap_err().contains("COEP"));
    assert!(
        child("inside")
            .unwrap_err()
            .contains("Cross-Origin-Resource-Policy")
    );
    assert!(child("opted").is_ok());
    server.join().unwrap();
}
