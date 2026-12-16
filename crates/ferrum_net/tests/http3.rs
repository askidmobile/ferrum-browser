//! Public HTTPS checks, opt-in. No cookies or credentials loaded from disk.
use ferrum_net::{HttpClient, HttpRequest, HttpVersion, Url};

#[test]
#[ignore = "Requires Windows TLS 1.3 and outbound UDP 443"]
fn live_http3_pages() {
    let client = HttpClient {
        force_version: Some(HttpVersion::Http3),
        ..Default::default()
    };
    let mut failures = Vec::new();
    for address in [
        "https://www.google.com/",
        "https://www.youtube.com/",
        "https://www.cloudflare.com/",
    ] {
        let url = Url::parse(address).unwrap();
        match client.fetch_url(&url) {
            Ok(r) => {
                println!(
                    "{address} {:?} {} {} bytes {} ms {:?}",
                    r.version,
                    r.status,
                    r.body.len(),
                    r.duration_ms,
                    r.tls_info
                );
                assert_eq!(r.version, Some(HttpVersion::Http3));
                assert!(r.tls_info.is_some());
                let timing = r.timing;
                assert_eq!(timing.connect_start, timing.secure_start);
                assert!(timing.connect_end.unwrap_or(0.) <= timing.request_start.unwrap());
                assert!(timing.request_start.unwrap() <= timing.response_start.unwrap());
                assert!(timing.response_start.unwrap() <= timing.response_end);
                assert_eq!(r.status, 200);
                assert!(r.text().to_ascii_lowercase().contains("<html"));
            }
            Err(e) => {
                println!("{address} {e}");
                failures.push(address);
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
#[test]
#[ignore = "Requires Windows TLS 1.3 and outbound TCP+UDP 443"]
fn live_http3_upgrade_and_reuse() {
    let client = HttpClient::new();
    let url = Url::parse("https://www.google.com/").unwrap();
    let first = client.fetch_url(&url).unwrap();
    assert!(matches!(
        first.version,
        Some(HttpVersion::Http2 | HttpVersion::Http11)
    ));
    assert!(first.header("alt-svc").is_some());
    let mut jobs = Vec::new();
    for path in ["/", "/robots.txt", "/favicon.ico"] {
        let mut req = HttpRequest::get(url.join(path).unwrap());
        req.bypass_cache = true;
        let client = client.clone();
        jobs.push(std::thread::spawn(move || client.send(req)));
    }
    let mut handshakes = 0;
    for job in jobs {
        let r = job.join().unwrap().unwrap();
        handshakes += usize::from(r.timing.secure_start.is_some());
        println!(
            "{} {:?} {} {} bytes",
            r.final_url.path,
            r.version,
            r.status,
            r.body.len()
        );
        assert_eq!(r.version, Some(HttpVersion::Http3));
        assert_eq!(r.status, 200);
        assert!(!r.body.is_empty());
    }
    assert_eq!(client.http3.connections_opened(), 1);
    assert_eq!(handshakes, 1, "the two followers must not inherit the handshake");
}
