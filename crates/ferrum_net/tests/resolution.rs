//! Opt-in resolver diagnostic. The first observation may already be warm.
//! Do not flush the system cache or report the user's resolved addresses.
use ferrum_net::{HttpClient, HttpRequest, RedirectMode, Url};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Barrier;
use std::time::{Duration, Instant};

fn lookup(host: &str) -> (f64, Vec<SocketAddr>) {
    let start = Instant::now();
    let addresses = (host, 443)
        .to_socket_addrs()
        .unwrap()
        .take(32)
        .collect::<Vec<_>>();
    assert!(!addresses.is_empty());
    (start.elapsed().as_secs_f64() * 1000., addresses)
}

#[test]
fn expired_page_cancels_an_ordinary_fetch_but_not_keepalive_preflight() {
    use ferrum_net::Credentials;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Weak;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let client = HttpClient::new().with_request_lifetime(Weak::new());
    let err = client.fetch_url(&url).unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    let peer = std::thread::spawn(move || {
        for method in ["OPTIONS", "POST"] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut input = BufReader::new(&socket);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(input.read_line(&mut request).unwrap() > 0);
            }
            assert!(request.starts_with(method));
            if method == "POST" {
                let mut payload = [0; 4];
                input.read_exact(&mut payload).unwrap();
                assert_eq!(&payload, b"done");
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: X-Test\r\nAccess-Control-Allow-Methods: POST\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        }
    });
    let mut request = HttpRequest::post(url, "text/plain", b"done".to_vec());
    request.headers.push(("X-Test".into(), "yes".into()));
    request.keepalive = true;
    let page = Url::parse("http://example.test/").unwrap();
    let r = client
        .send_for_script(request, &page, None, Credentials::Omit)
        .unwrap();
    assert_eq!(r.status, 200);
    peer.join().unwrap();
}

#[test]
#[ignore = "System DNS and HTTPS on public websites"]
fn live_system_resolution_and_address_selection() {
    for host in [
        "www.apple.com",
        "market.yandex.ru",
        "www.youtube.com",
        "developer.mozilla.org",
        "www.rust-lang.org",
    ] {
        let (first, addresses) = lookup(host);
        let families = addresses
            .iter()
            .map(|a| if a.is_ipv6() { '6' } else { '4' })
            .collect::<String>();
        let repeats = std::array::from_fn::<_, 3, _>(|_| lookup(host).0);
        let started = Instant::now();
        let mut selected = None;
        for (n, addr) in addresses.iter().enumerate() {
            if let Ok(socket) = TcpStream::connect_timeout(addr, Duration::from_secs(2)) {
                selected = Some(n + 1);
                drop(socket);
                break;
            }
        }
        let tcp = started.elapsed().as_secs_f64() * 1000.;
        eprintln!(
            "{host} lookup ms {first:.2} then {repeats:.2?}, families {families}, first usable #{selected:?} in {tcp:.2} ms"
        );
        let mut req = HttpRequest::get(Url::parse(&format!("https://{host}/")).unwrap());
        req.method = "HEAD".into();
        req.redirect = RedirectMode::Manual;
        match HttpClient::new().send(req) {
            Ok(resp) => {
                let t = resp.timing;
                let dns = t.dns_end.zip(t.dns_start).map(|(end, start)| end - start);
                let tcp = t
                    .secure_start
                    .zip(t.connect_start)
                    .map(|(end, start)| end - start);
                let tls = t
                    .connect_end
                    .zip(t.secure_start)
                    .map(|(end, start)| end - start);
                eprintln!(
                    "  HEAD {} {:?} DNS {dns:.2?} TCP {tcp:.2?} TLS {tls:.2?} total {} ms",
                    resp.status, resp.version, resp.duration_ms
                );
            }
            Err(e) => eprintln!("  HEAD error: {e}"),
        }
    }
}

#[test]
#[ignore = "Simultaneous system DNS lookups for a public site"]
fn live_simultaneous_system_resolution() {
    const HOST: &str = "www.w3.org";
    const READERS: usize = 8;
    let start = Barrier::new(READERS);
    let mut samples = std::thread::scope(|scope| {
        let readers = (0..READERS)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    lookup(HOST).0
                })
            })
            .collect::<Vec<_>>();
        readers
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    samples.sort_by(f64::total_cmp);
    let (warm, addresses) = lookup(HOST);
    eprintln!(
        "{HOST} {READERS} simultaneous system lookups ms {samples:.2?}, next {warm:.2} ms, {} addresses",
        addresses.len()
    );
}

#[test]
#[ignore = "Concurrent HTTP/2 HEAD requests on a public site"]
fn live_parallel_first_visit() {
    const READERS: usize = 6;
    let client = HttpClient {
        force_version: Some(ferrum_net::HttpVersion::Http2),
        ..Default::default()
    };
    let target = Url::parse("https://www.wikipedia.org/").unwrap();
    let start = Barrier::new(READERS);
    let timings = std::thread::scope(|scope| {
        let readers = (0..READERS)
            .map(|_| {
                scope.spawn(|| {
                    let mut req = HttpRequest::get(target.clone());
                    req.method = "HEAD".into();
                    req.redirect = RedirectMode::Manual;
                    start.wait();
                    let response = client.send(req).unwrap();
                    assert_eq!(response.status, 200);
                    assert_eq!(response.version, Some(ferrum_net::HttpVersion::Http2));
                    response.timing
                })
            })
            .collect::<Vec<_>>();
        readers.into_iter().map(|t| t.join().unwrap()).collect::<Vec<_>>()
    });
    let dns = timings.iter().filter(|t| t.dns_start.is_some()).count();
    let tls = timings.iter().filter(|t| t.secure_start.is_some()).count();
    let times = timings.iter().map(|t| t.response_end).collect::<Vec<_>>();
    eprintln!("{READERS} HTTP/2 HEADs, {dns} DNS phases, {tls} TLS handshakes, response times {times:.1?} ms");
    assert_eq!((dns, tls), (1, 1));
}

#[test]
#[ignore = "Public HTTPS with a 17s idle interval"]
fn live_idle_http2_resolution() {
    // HEAD avoids downloading the page. Force the version to isolate the
    // transport from both HTTP response caching and a switch to QUIC.
    std::thread::scope(|scope| {
        for host in ["www.apple.com", "market.yandex.ru", "www.youtube.com"] {
            scope.spawn(move || {
                let client = HttpClient {
                    force_version: Some(ferrum_net::HttpVersion::Http2),
                    ..Default::default()
                };
                let url = Url::parse(&format!("https://{host}/")).unwrap();
                for step in ["first", "immediate", "idle"] {
                    if step == "idle" {
                        std::thread::sleep(Duration::from_secs(17));
                    }
                    let mut req = HttpRequest::get(url.clone());
                    req.method = "HEAD".into();
                    req.redirect = RedirectMode::Manual;
                    let r = client.send(req).unwrap();
                    let t = r.timing;
                    let dns = t.dns_end.zip(t.dns_start).map(|(b, a)| b - a);
                    eprintln!(
                        "{host} {step}: HTTP {}, new connection {}, DNS {dns:.2?} ms, total {} ms",
                        r.status,
                        t.connect_start.is_some(),
                        r.duration_ms
                    );
                }
            });
        }
    });
}
