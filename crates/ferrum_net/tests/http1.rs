//! HTTP/1.1 keep-alive tests use one real loopback server per test.
use ferrum_net::{HttpClient, HttpRequest, Url};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

fn accept(server: &TcpListener) -> BufReader<TcpStream> {
    let (socket, _) = server.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket.set_nodelay(true).unwrap();
    BufReader::new(socket)
}

fn request(socket: &mut BufReader<TcpStream>) -> Option<String> {
    let mut text = String::new();
    while !text.ends_with("\r\n\r\n") {
        if socket.read_line(&mut text).ok()? == 0 {
            return None;
        }
    }
    Some(text)
}

fn local() -> (TcpListener, Url, HttpClient) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let client = HttpClient {
        read_timeout: Duration::from_secs(3),
        ..Default::default()
    };
    (listener, base, client)
}

#[test]
fn cancelled_post_stops_waiting_at_a_partial_chunk_line_without_reusing_the_socket() {
    use ferrum_net::{Credentials, ResponsePart};
    use std::sync::{Arc, mpsc};
    let (server, page, client) = local();
    let peer = thread::spawn(move || {
        let mut reader = accept(&server);
        let head = request(&mut reader).unwrap();
        assert!(head.starts_with("POST /binary HTTP/1.1"));
        let mut payload = [0u8; 3];
        reader.read_exact(&mut payload).unwrap();
        assert_eq!(payload, [0, 255, 42]);
        let socket = reader.get_mut();
        socket
            .set_read_timeout(Some(Duration::from_millis(1200)))
            .unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n1")
            .unwrap();
        match socket.read(&mut [0]) {
            Ok(0) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) => {}
            result => panic!("cancelled fetch kept a response open: {result:?}"),
        }
    });
    let (ready, progress) = mpsc::channel();
    let alive = Arc::new(());
    let http = client.with_request_lifetime(Arc::downgrade(&alive));
    let worker = thread::spawn(move || {
        let mut req = HttpRequest::subresource_get(page.join("/binary").unwrap(), &page);
        req.method = "POST".into();
        req.body = Some(vec![0, 255, 42]);
        http.send_for_script_streaming(
            req,
            &page,
            None,
            Credentials::Omit,
            Arc::new(move |part| {
                if let ResponsePart::Bytes(bytes) = part {
                    ready.send(bytes).unwrap();
                }
                true
            }),
        )
    });
    assert_eq!(
        progress.recv_timeout(Duration::from_secs(3)).unwrap(),
        b"ab"
    );
    thread::sleep(Duration::from_millis(100));
    drop(alive);
    let result = worker.join().unwrap();
    peer.join().unwrap();
    assert!(result.unwrap_err().to_ascii_lowercase().contains("cancel"));
}

#[test]
fn cancellation_checks_preserve_partial_framing_deadlines_and_idle_reuse() {
    let (server, page, client) = local();
    let peer = thread::spawn(move || {
        let mut reader = accept(&server);
        assert!(request(&mut reader).unwrap().starts_with("GET /first "));
        let socket = reader.get_mut();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Enc")
            .unwrap();
        thread::sleep(Duration::from_millis(180));
        socket.write_all(b"oding: chunked\r\n\r\n1").unwrap();
        thread::sleep(Duration::from_millis(180));
        socket.write_all(b"0\r\n0123456789abcdef\r").unwrap();
        thread::sleep(Duration::from_millis(180));
        socket.write_all(b"\n0\r\n\r\n").unwrap();
        assert!(request(&mut reader).unwrap().starts_with("GET /second "));
        thread::sleep(Duration::from_millis(180));
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
    });
    let alive = std::sync::Arc::new(());
    let watched = client
        .clone()
        .with_request_lifetime(std::sync::Arc::downgrade(&alive));
    assert_eq!(
        watched
            .fetch_url(&page.join("/first").unwrap())
            .unwrap()
            .body,
        b"0123456789abcdef"
    );
    drop(alive);
    assert_eq!(
        client
            .fetch_url(&page.join("/second").unwrap())
            .unwrap()
            .body,
        b"ok"
    );
    peer.join().unwrap();
}

#[test]
fn framed_and_chunked_gets_reuse_the_socket_until_connection_close() {
    let (listener, base, client) = local();
    let peer = thread::spawn(move || {
        let mut accepted = 0;
        let mut served = 0;
        while served < 12 {
            let mut socket = accept(&listener);
            accepted += 1;
            while let Some(head) = request(&mut socket) {
                assert!(head.starts_with(&format!("GET /asset{served} ")));
                let close = served % 6 == 5;
                let framing = if served % 2 == 0 {
                    "Transfer-Encoding: chunked\r\n\r\n1\r\nA\r\n1\r\nB\r\n0\r\nX-Trailer: value\r\n\r\n"
                } else {
                    "Content-Length: 2\r\n\r\nAB"
                };
                let connection = if close {
                    "Connection: keep-alive, Close\r\n"
                } else {
                    ""
                };
                write!(socket.get_mut(), "HTTP/1.1 200 OK\r\n{connection}{framing}").unwrap();
                served += 1;
                if close || head.to_lowercase().contains("connection: close") {
                    break;
                }
            }
        }
        accepted
    });
    let start = Instant::now();
    for i in 0..12 {
        let url = base.join(&format!("asset{i}")).unwrap();
        let response = client.fetch_url(&url).unwrap();
        assert_eq!(response.body, b"AB");
        assert_eq!(response.encoded_body_size, 2);
        let t = response.timing;
        assert_eq!(t.dns_start, None, "literal address does not need DNS");
        assert_eq!(t.secure_start, None, "plain HTTP has no TLS handshake");
        assert_eq!(t.connect_start.is_some(), i % 6 == 0);
        assert_eq!(t.connect_end.is_some(), i % 6 == 0);
        assert!(t.connect_end.unwrap_or(0.) <= t.request_start.unwrap());
        assert!(t.request_start.unwrap() <= t.response_start.unwrap());
        assert!(t.response_start.unwrap() <= t.response_end);
    }
    let accepted = peer.join().unwrap();
    eprintln!(
        "12 HTTP/1.1 requests in {:?}, {accepted} TCP connections",
        start.elapsed()
    );
    assert_eq!(accepted, 2);
}

#[test]
fn closed_idle_socket_and_surplus_input_are_discarded() {
    let (listener, base, client) = local();
    let peer = thread::spawn(move || {
        for i in 0..3 {
            let mut socket = accept(&listener);
            let head = request(&mut socket).unwrap();
            assert!(head.starts_with(&format!("GET /item{i} ")));
            let extra = if i == 1 {
                "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nX"
            } else {
                ""
            };
            let response = format!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{i}{extra}");
            socket.get_mut().write_all(response.as_bytes()).unwrap();
            // Simulate an HTTP/1.1 server closing an idle keep-alive socket.
        }
    });
    for i in 0..3 {
        let response = client
            .fetch_url(&base.join(&format!("item{i}")).unwrap())
            .unwrap();
        assert_eq!(response.text(), i.to_string());
    }
    peer.join().unwrap();
}

#[test]
fn unsafe_method_does_not_use_a_stale_get_socket_or_replay() {
    let (listener, base, client) = local();
    let peer = thread::spawn(move || {
        let mut existing = accept(&listener);
        assert!(request(&mut existing).unwrap().starts_with("GET / "));
        existing
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let mut post = accept(&listener);
        assert!(request(&mut post).unwrap().starts_with("POST /action "));
        let mut body = [0; 4];
        post.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"once");
        drop(post);
        listener.set_nonblocking(true).unwrap();
        thread::sleep(Duration::from_millis(80));
        assert!(
            listener.accept().is_err(),
            "unexpected retry of a submitted POST"
        );
    });
    assert_eq!(client.fetch_url(&base).unwrap().status, 200);
    let req = HttpRequest::post(
        base.join("/action").unwrap(),
        "text/plain",
        b"once".to_vec(),
    );
    assert!(client.send(req).is_err());
    peer.join().unwrap();
}

#[test]
fn header_values_block_nul_crlf_and_roundtrip_all_fetch_bytes_over_http1() {
    // 1. Request-side security: NUL/CR/LF in values, invalid names, and control bytes in host/target are blocked.
    let client = HttpClient::new();
    for (name, value) in [
        ("X-Null", "a\0b"),
        ("X-CR", "a\rb"),
        ("X-LF", "a\nb"),
        ("X-CRLF", "ok\r\nX-Injected: pwned"),
        ("Bad\0Name", "ok"),
        ("Bad\rName", "ok"),
        ("Bad\nName", "ok"),
        ("Bad\x01Name", "ok"),
        ("Bad Name", "ok"),
    ] {
        let mut req = HttpRequest::get(Url::parse("http://127.0.0.1:9/").unwrap());
        req.headers.push((name.into(), value.into()));
        assert!(
            client.send(req).is_err(),
            "request must reject ({name:?}, {value:?})"
        );
    }
    for bad_host in ["127.0.0.1\x01", "127.0.0.1\x7f", "127.0.0.1\r\nX: 1", "127.0.0.1 "] {
        let mut url = Url::parse("http://127.0.0.1:9/").unwrap();
        url.host = bad_host.into();
        assert!(
            client.send(HttpRequest::get(url)).is_err(),
            "request must reject host {bad_host:?}"
        );
    }
    for bad_path in ["/\x01", "/\x0b", "/\x7f", "/a b", "/a\r\nb"] {
        let mut url = Url::parse("http://127.0.0.1:9/").unwrap();
        url.path = bad_path.into();
        assert!(
            client.send(HttpRequest::get(url)).is_err(),
            "request must reject target {bad_path:?}"
        );
    }

    // 2. Response-side security: embedded NUL, bare CR, double CR, invalid field names, and CTL/DEL in status reason-phrase are blocked.
    let bad_responses: &[&[u8]] = &[
        b"HTTP/1.1 200 OK\r\nX-Test: a\x00b\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Test: a\rb\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Test: ok\r\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Bad\x01: ok\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Bad Name: ok\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 O\x01K\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 O\x0bK\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 O\x7fK\r\nContent-Length: 0\r\n\r\n",
    ];
    for raw_resp in bad_responses {
        let (listener, base, client) = local();
        let bytes = raw_resp.to_vec();
        let peer = thread::spawn(move || {
            let mut socket = accept(&listener);
            let _ = request(&mut socket);
            let _ = socket.get_mut().write_all(&bytes);
        });
        assert!(
            client.fetch_url(&base).is_err(),
            "HTTP/1 response must reject {:?}",
            String::from_utf8_lossy(raw_resp)
        );
        peer.join().unwrap();
    }

    // 3. WHATWG Fetch §2.2.2: all 253 valid byte values (0x01..=0xFF excluding 0x0A, 0x0D)
    //    round-trip losslessly over HTTP/1.1 in both request and response headers (>256 fields total),
    //    and response OWS trimming strips only 0x09/0x20, preserving 0x0B/0x0C.
    let valid_bytes: Vec<u8> = (1u8..=0xff).filter(|&b| b != b'\n' && b != b'\r').collect();
    assert_eq!(valid_bytes.len(), 253);

    let (listener, base, client) = local();
    let expected_bytes = valid_bytes.clone();
    let peer = thread::spawn(move || {
        // Request 1: echo all 253 val<i> request headers back as x-echo-val<i>.
        let mut reader = accept(&listener);
        let mut raw_head = Vec::new();
        loop {
            let mut line = Vec::new();
            let n = reader.read_until(b'\n', &mut line).unwrap();
            assert!(n > 0);
            raw_head.extend_from_slice(&line);
            if line == b"\r\n" {
                break;
            }
        }
        let mut echoed = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n".to_vec();
        for (i, &b) in expected_bytes.iter().enumerate() {
            let needle = [format!("val{i}: x").as_bytes(), &[b], b"x\r\n"].concat();
            assert!(
                raw_head.windows(needle.len()).any(|w| w == needle),
                "server missing exact wire bytes for val{i} (0x{b:02x})"
            );
            echoed.extend_from_slice(format!("x-echo-val{i}: x").as_bytes());
            echoed.push(b);
            echoed.extend_from_slice(b"x\r\n");
        }
        echoed.extend_from_slice(b"\r\n");
        reader.get_mut().write_all(&echoed).unwrap();

        // Request 2: WPT headers-some-are-empty.asis style OWS vs 0x0B/0x0C preservation.
        let mut reader2 = accept(&listener);
        let _ = request(&mut reader2);
        reader2
            .get_mut()
            .write_all(
                b"HTTP/1.0 200 MEH\r\nHEYA:\t \r\nHEYA: \x0b\x0c\r\nHEYA: 1\t\r\nHEYA:\r\nHEYA:\t\r\nHEYA: \t2\r\n\r\n",
            )
            .unwrap();
    });

    let mut req = HttpRequest::get(base.join("/all-valid").unwrap());
    for (i, &b) in valid_bytes.iter().enumerate() {
        req.headers
            .push((format!("val{i}"), format!("x{}x", char::from(b))));
    }
    let resp = client.send(req).unwrap();
    assert_eq!(resp.status, 200);
    for (i, &b) in valid_bytes.iter().enumerate() {
        let name = format!("x-echo-val{i}");
        let expected = format!("x{}x", char::from(b));
        assert_eq!(
            resp.header(&name),
            Some(expected.as_str()),
            "mismatch on response header {name} (byte 0x{b:02x})"
        );
    }

    let resp2 = client.fetch_url(&base.join("/heya").unwrap()).unwrap();
    let heya: Vec<&str> = resp2
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("heya"))
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(heya, vec!["", "\x0b\x0c", "1", "", "", "2"]);
    peer.join().unwrap();
}
