use ferrum_net::{HttpClient, HttpVersion, Url};

#[test]
#[ignore = "Requires public HTTPS endpoints"]
fn live_h2_https_pages() {
    let client = HttpClient {
        force_version: Some(HttpVersion::Http2),
        ..Default::default()
    };
    let mut successes = 0;
    for host in [
        "example.com",
        "www.google.com",
        "www.cloudflare.com",
        "www.youtube.com",
    ] {
        let url = Url::parse(&format!("https://{host}/")).unwrap();
        let result = client.fetch_url(&url);
        match result {
            Ok(resp) => {
                println!(
                    "{host} {:?} {:?} {} {}B in {} ms",
                    resp.version,
                    resp.tls_info,
                    resp.status,
                    resp.body.len(),
                    resp.duration_ms
                );
                assert_eq!(resp.version, Some(HttpVersion::Http2));
                assert!(resp.tls_info.is_some());
                if resp.status == 200 && resp.text().to_ascii_lowercase().contains("<html") {
                    successes += 1;
                }
            }
            Err(e) => println!("{host} error {e}"),
        }
    }
    assert!(successes >= 2, "too few verified HTTP/2 HTML responses");
}

use ferrum_net::HttpRequest;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

fn read_frame(c: &mut TcpStream) -> (u8, u8, u32, Vec<u8>) {
    let mut h = [0; 9];
    c.read_exact(&mut h).unwrap();
    let len = u32::from_be_bytes([0, h[0], h[1], h[2]]) as usize;
    assert!(len <= 16384);
    let mut bytes = vec![0; len];
    c.read_exact(&mut bytes).unwrap();
    (
        h[3],
        h[4],
        u32::from_be_bytes(h[5..9].try_into().unwrap()),
        bytes,
    )
}
fn write_frame(c: &mut TcpStream, kind: u8, flags: u8, id: u32, bytes: &[u8]) {
    let mut buf = Vec::new();
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes()[1..]);
    buf.extend_from_slice(&[kind, flags]);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(bytes);
    c.write_all(&buf).unwrap();
}
fn server(f: impl FnOnce(TcpStream) + Send + 'static) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let h = thread::spawn(move || {
        let (mut c, _) = listener.accept().unwrap();
        c.set_nodelay(true).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut p = [0; 24];
        c.read_exact(&mut p).unwrap();
        assert_eq!(&p, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        assert_eq!(read_frame(&mut c).0, 4);
        write_frame(&mut c, 4, 0, 0, &[]);
        f(c)
    });
    (base, h)
}
fn client() -> HttpClient {
    HttpClient {
        force_version: Some(HttpVersion::Http2),
        read_timeout: Duration::from_secs(4),
        ..Default::default()
    }
}
fn next_headers(c: &mut TcpStream) -> (u32, Vec<u8>) {
    loop {
        let (kind, flags, id, header) = read_frame(c);
        if kind == 1 {
            assert_ne!(flags & 4, 0);
            return (id, header);
        }
        assert!(matches!(kind, 4 | 6 | 8));
    }
}
#[test]
fn interleaved_streams_share_connection_but_not_bytes_or_resets() {
    let (tx, rx) = mpsc::channel();
    let (base, h) = server(move |mut c| {
        let (a, _) = next_headers(&mut c);
        assert_eq!(a, 1);
        tx.send(()).unwrap();
        let (b, second) = next_headers(&mut c);
        let (d, _) = next_headers(&mut c);
        let (b, d) = if second.windows(6).any(|v| v == b"/reset") {
            (d, b)
        } else {
            (b, d)
        };
        // Informational headers, fragmented final headers with one dynamic field.
        write_frame(&mut c, 1, 4, a, &[8, 3, b'1', b'0', b'3']);
        write_frame(&mut c, 1, 0, a, &[0x88, 0x40, 3, b'x']);
        write_frame(&mut c, 9, 4, a, &[b'-', b'a', 2, b'o', b'k']);
        write_frame(&mut c, 0, 0, a, b"A");
        write_frame(&mut c, 1, 4, b, &[0x88, 0xbe]);
        write_frame(&mut c, 3, 0, d, &8u32.to_be_bytes());
        write_frame(&mut c, 0, 9, b, &[2, b'C', 0, 0]);
        write_frame(&mut c, 6, 0, 0, b"12345678");
        loop {
            let (k, flags, _, bytes) = read_frame(&mut c);
            if k == 6 {
                assert_eq!(flags, 1);
                assert_eq!(bytes, b"12345678");
                break;
            }
        }
        write_frame(&mut c, 0, 0, a, b"B");
        write_frame(&mut c, 1, 5, a, &[0, 1, b't', 1, b'1']);
    });
    let client = client();
    let go = |name: &str| {
        let url = Url::parse(&format!("{base}/{name}")).unwrap();
        let http = client.clone();
        thread::spawn(move || http.fetch_url(&url))
    };
    let a = go("first");
    rx.recv_timeout(Duration::from_secs(4)).unwrap();
    let b = go("second");
    let d = go("reset");
    let a = a.join().unwrap().unwrap();
    let b = b.join().unwrap().unwrap();
    assert_eq!(a.text(), "AB");
    assert_eq!(b.text(), "C");
    assert_eq!(a.header("x-a"), Some("ok"));
    assert_eq!(b.header("x-a"), Some("ok"));
    assert!(a.header("t").is_none());
    assert!(d.join().unwrap().unwrap_err().contains("reset"));
    h.join().unwrap();
}

#[test]
fn request_and_response_cross_initial_flow_control_window() {
    let size = 300_000;
    let (base, h) = server(move |mut c| {
        let (id, _) = next_headers(&mut c);
        let mut n = 0;
        loop {
            let (kind, flags, stream, data) = read_frame(&mut c);
            if kind != 0 {
                continue;
            }
            assert_eq!(stream, id);
            assert!(data.iter().all(|b| *b == 14));
            n += data.len();
            if flags & 1 != 0 {
                break;
            }
            let add = (data.len() as u32).to_be_bytes();
            write_frame(&mut c, 8, 0, 0, &add);
            write_frame(&mut c, 8, 0, id, &add);
        }
        assert_eq!(n, size);
        write_frame(
            &mut c,
            1,
            4,
            id,
            &[0x88, 0x0f, 13, 6, b'3', b'0', b'0', b'0', b'0', b'0'],
        );
        let mut remaining = size;
        while remaining > 0 {
            let n = remaining.min(16000);
            remaining -= n;
            write_frame(
                &mut c,
                0,
                if remaining == 0 { 1 } else { 0 },
                id,
                &vec![42; n],
            );
        }
        // Receive window updates before closing the loopback peer.
        let mut window = false;
        let mut stream_window = false;
        while !window || !stream_window {
            let (kind, _, s, _) = read_frame(&mut c);
            if kind == 8 {
                window |= s == 0;
                stream_window |= s == id;
            }
        }
        thread::sleep(Duration::from_millis(30));
    });
    let response = client()
        .send(HttpRequest::post(
            Url::parse(&base).unwrap(),
            "application/octet-stream",
            vec![14; size],
        ))
        .unwrap();
    assert_eq!(response.version, Some(HttpVersion::Http2));
    assert_eq!(response.body, vec![42; size]);
    h.join().unwrap();
}

#[test]
fn response_rejects_invalid_fields_incomplete_body_and_interleaving() {
    for i in 0..4 {
        let (base, h) = server(move |mut c| {
            let (id, _) = next_headers(&mut c);
            match i {
                0 => write_frame(&mut c, 1, 5, id, &[0x88, 0, 1, b'X', 1, b'a']),
                1 => write_frame(&mut c, 1, 5, id, &[0x88, 15, 13, 1, b'4']),
                2 => {
                    write_frame(&mut c, 1, 0, id, &[0x88]);
                    write_frame(&mut c, 0, 1, id, b"bad");
                }
                _ => write_frame(&mut c, 1, 5, id, &[0x88, 0x88]),
            }
        });
        assert!(client().fetch_url(&Url::parse(&base).unwrap()).is_err());
        h.join().unwrap();
    }
}

#[test]
#[ignore = "Requires public BadSSL test endpoints"]
fn invalid_certificates_must_fail_during_tls_not_dns() {
    let c = HttpClient::new();
    for name in [
        "expired",
        "wrong.host",
        "self-signed",
        "untrusted-root",
        "revoked",
    ] {
        let u = Url::parse(&format!("https://{name}.badssl.com/")).unwrap();
        let result = c.fetch_url(&u);
        println!(
            "{name}: {:?}",
            result.as_ref().map(|r| (r.status, &r.tls_info))
        );
        assert!(
            result.is_err_and(|e| e.contains("TLS error")),
            "TLS rejection not confirmed for {name}"
        );
    }
    let r = c
        .fetch_url(&Url::parse("https://sha256.badssl.com/").unwrap())
        .unwrap();
    println!("good: {} {:?} {:?}", r.status, r.version, r.tls_info);
    assert!(r.tls_info.is_some() && r.status == 200);
}

#[test]
fn streamed_upload_uses_h2_bytes_and_cannot_be_replayed_on_307() {
    let (base, h) = server(|mut c| {
        let (id, headers) = next_headers(&mut c);
        assert!(headers.windows(5).any(|v| v == b"caf\xc3\xa9"));
        let mut body = Vec::new();
        loop {
            let (t, flags, stream, data) = read_frame(&mut c);
            if t != 0 {
                continue;
            }
            assert_eq!(stream, id);
            body.extend_from_slice(&data);
            if flags & 1 != 0 {
                break;
            }
        }
        assert_eq!(body, b"stream contents");
        // HPACK literal :status 307 + location /other, END_HEADERS|END_STREAM.
        write_frame(&mut c, 1, 5, id, b"\x08\x03307\x0f\x1f\x06/other");
        c.set_read_timeout(Some(Duration::from_millis(350)))
            .unwrap();
        let mut bytes = [0u8; 9];
        while c.read_exact(&mut bytes).is_ok() {
            assert_ne!(bytes[3], 1, "must not follow 307 with a consumed body");
            let len = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]) as usize;
            let mut data = vec![0; len];
            if c.read_exact(&mut data).is_err() {
                break;
            }
        }
    });
    let url = Url::parse(&base).unwrap();
    let mut request = HttpRequest::post(
        url.clone(),
        "application/octet-stream",
        b"stream contents".to_vec(),
    );
    request.stream_body = true;
    request
        .headers
        .push(("X-Test".into(), "caf\u{c3}\u{a9}".into()));
    let error = client()
        .send_for_script(request, &url, None, ferrum_net::Credentials::Omit)
        .unwrap_err();
    assert!(error.contains("replay"), "{error}");
    h.join().unwrap();
}

#[test]
fn streaming_headers_allow_another_request_on_the_same_connection_before_data() {
    use ferrum_net::{Credentials, ResponsePart};
    use std::sync::{Arc, Mutex};
    let (resume, gate) = mpsc::channel();
    let (base, server) = server(move |mut c| {
        let (first, _) = next_headers(&mut c);
        write_frame(&mut c, 1, 4, first, &[8, 3, b'1', b'0', b'3']);
        write_frame(&mut c, 1, 4, first, &[0x88]);
        // This request is made by the first response's header callback.
        // Blocking the HTTP/2 session on the callback would deadlock.
        let (other, _) = next_headers(&mut c);
        write_frame(&mut c, 1, 4, other, &[0x88]);
        write_frame(&mut c, 0, 1, other, b"other");
        write_frame(&mut c, 0, 0, first, b"abc");
        gate.recv_timeout(Duration::from_secs(3)).unwrap();
        write_frame(&mut c, 0, 1, first, b"def");
    });
    let c = client();
    let other = c.clone();
    let origin = Url::parse(&base).unwrap();
    let second = Url::parse(&format!("{base}/second")).unwrap();
    let data = Arc::new(Mutex::new((0, Vec::new())));
    let shared = data.clone();
    let result = c
        .send_for_script_streaming(
            HttpRequest::subresource_get(origin.clone(), &origin),
            &origin,
            None,
            Credentials::SameOrigin,
            Arc::new(move |part| {
                let mut out = shared.lock().unwrap();
                match part {
                    ResponsePart::Uploaded(_) => panic!("no upload"),
                    ResponsePart::Headers(r) => {
                        assert_eq!(r.status, 200);
                        assert_eq!(r.version, Some(HttpVersion::Http2));
                        assert_eq!(other.fetch_url(&second).unwrap().body, b"other");
                        out.0 += 1;
                    }
                    ResponsePart::Bytes(bytes) => {
                        out.1.extend_from_slice(&bytes);
                        if out.1.len() == 3 {
                            resume.send(()).unwrap()
                        }
                    }
                }
                true
            }),
        )
        .unwrap();
    assert!(result.body.is_empty());
    assert_eq!(*data.lock().unwrap(), (1, b"abcdef".to_vec()));
    server.join().unwrap();
}
