//! Wire tests use real loopback sockets. No DNS, credentials or profile required.
mod common;
use common::{response, server};
use ferrum_net::{HttpClient, HttpRequest, HttpVersion, Url};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn http10_outbound_and_close_delimited_reply() {
    let (base, handle) = server(2, |req| {
        if req.starts_with("GET /old ") {
            assert!(req.starts_with("GET /old HTTP/1.0\r\n"));
        } else {
            assert!(req.starts_with("GET /new HTTP/1.1\r\n"));
        }
        assert!(req.contains("Host: 127.0.0.1:"));
        "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nold server".into()
    });
    for (path, version) in [("old", Some(HttpVersion::Http10)), ("new", None)] {
        let client = HttpClient {
            force_version: version,
            ..HttpClient::new()
        };
        let r = client
            .fetch_url(&Url::parse(&format!("{base}/{path}")).unwrap())
            .unwrap();
        assert_eq!(r.version, Some(HttpVersion::Http10));
        assert_eq!(r.text(), "old server");
    }
    handle.join().unwrap();
}

#[test]
fn http11_interim_responses_chunk_extensions_and_trailers() {
    let (base, handle) = server(2, |req| {
        if req.starts_with("HEAD ") {
            return response("200 OK", "Content-Type: text/plain\r\n", "ok");
        }
        assert!(req.starts_with("GET / HTTP/1.1\r\n"));
        concat!("HTTP/1.1 100 Continue\r\n\r\n",
                "HTTP/1.1 103 Early Hints\r\nLink: </style.css>; rel=preload\r\nSet-Cookie: early=1\r\n\r\n",
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n",
                "4;fst=true\r\nsome\r\n5\r\n text\r\n0\r\nSet-Cookie: trailer=1\r\n\r\n").into()
    });
    let url = Url::parse(&base).unwrap();
    let client = HttpClient::new();
    let r = client.fetch_url(&url).unwrap();
    assert_eq!(r.version, Some(HttpVersion::Http11));
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), "some text");
    assert!(r.header("link").is_none());
    assert!(client.cookies.cookie_header_for_js(&url).is_empty());
    let mut head = HttpRequest::get(url);
    head.method = "HEAD".into();
    let r = client.send(head).unwrap();
    assert!(r.body.is_empty());
    assert_eq!(r.header("Content-Length"), Some("2"));
    handle.join().unwrap();
}

#[test]
fn incomplete_invalid_or_ambiguous_replies_do_not_populate_cache() {
    let invalid = [
        "OTHER 200 OK\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n",
        "HTTP/1.1 101 Switching Protocols\r\n\r\n",
        "HTTP/1.1 200 OK\r\nBad field: a\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nxx",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: not-chunked\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nCache-Control: max-age=3600\r\n\r\n1\r\nF\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nFxx0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 42\r\nCache-Control: max-age=3600\r\n\r\nx",
    ];
    let (base, handle) = server(invalid.len(), move |req| {
        let n: usize = req.split_whitespace().nth(1).unwrap()[1..].parse().unwrap();
        invalid[n].into()
    });
    let client = HttpClient::new();
    for i in 0..invalid.len() {
        let url = Url::parse(&format!("{base}/{i}")).unwrap();
        let result = client.fetch_url(&url);
        assert!(result.is_err(), "accepted invalid message {i}: {result:?}");
    }
    assert_eq!(client.cache.stats().entries, 0);
    handle.join().unwrap();
}

const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

fn h2_frame(kind: u8, flags: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn h2_take_frames(buf: &mut Vec<u8>) -> Vec<(u8, u8, u32, Vec<u8>)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while buf.len().saturating_sub(off) >= 9 {
        let len = ((buf[off] as usize) << 16) | ((buf[off + 1] as usize) << 8) | buf[off + 2] as usize;
        if buf.len() - off < 9 + len {
            break;
        }
        let kind = buf[off + 3];
        let flags = buf[off + 4];
        let id = u32::from_be_bytes(buf[off + 5..off + 9].try_into().unwrap()) & 0x7fff_ffff;
        let payload = buf[off + 9..off + 9 + len].to_vec();
        out.push((kind, flags, id, payload));
        off += 9 + len;
    }
    buf.drain(..off);
    out
}

fn h2_read_more(conn: &mut std::net::TcpStream, buf: &mut Vec<u8>, timeout: Duration) -> bool {
    let _ = conn.set_read_timeout(Some(timeout));
    let mut chunk = [0u8; 4096];
    match conn.read(&mut chunk) {
        Ok(0) => false,
        Ok(n) => {
            buf.extend_from_slice(&chunk[..n]);
            true
        }
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => false,
        Err(_) => false,
    }
}

fn h2_read_preface(conn: &mut std::net::TcpStream) {
    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut preface = [0u8; 24];
    conn.read_exact(&mut preface).unwrap();
    assert_eq!(&preface, H2_PREFACE);
}

fn h2_respond_ok(conn: &mut std::net::TcpStream, id: u32) {
    let mut out = h2_frame(1, 4, id, &[0x88]); // HEADERS END_HEADERS: :status 200
    out.extend(h2_frame(0, 1, id, b"ok"));
    conn.write_all(&out).unwrap();
    conn.flush().unwrap();
}

fn h2_settings(max_streams: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&3u16.to_be_bytes());
    payload.extend_from_slice(&max_streams.to_be_bytes());
    h2_frame(4, 0, 0, &payload)
}

#[test]
fn http2_waits_for_server_settings_before_opening_streams() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        h2_read_preface(&mut conn);
        let mut raw = Vec::new();
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline {
            if h2_read_more(&mut conn, &mut raw, Duration::from_millis(20)) {
                seen.extend(h2_take_frames(&mut raw));
            }
        }
        assert!(
            seen.iter().all(|(kind, _, _, _)| *kind != 1),
            "client opened a stream before receiving SETTINGS_MAX_CONCURRENT_STREAMS"
        );
        conn.write_all(&h2_settings(1)).unwrap();
        conn.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut answered = false;
        while !answered && Instant::now() < deadline {
            if h2_read_more(&mut conn, &mut raw, Duration::from_millis(50)) {
                for (kind, _, id, _) in h2_take_frames(&mut raw) {
                    if kind == 1 && id > 0 {
                        h2_respond_ok(&mut conn, id);
                        answered = true;
                        break;
                    }
                }
            }
        }
        assert!(answered, "client never sent request HEADERS after SETTINGS");
    });
    let client = HttpClient {
        force_version: Some(HttpVersion::Http2),
        ..HttpClient::new()
    };
    let response = client
        .send(HttpRequest::get(Url::parse(&format!("{base}/h2")).unwrap()))
        .unwrap();
    assert_eq!(response.version, Some(HttpVersion::Http2));
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ok");
    handle.join().unwrap();
}

#[test]
fn http2_retries_stream_refused_with_refused_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        h2_read_preface(&mut conn);
        conn.write_all(&h2_settings(1)).unwrap();
        conn.flush().unwrap();
        let mut raw = Vec::new();
        let mut reset = false;
        let mut answered = false;
        let deadline = Instant::now() + Duration::from_secs(4);
        while !answered && Instant::now() < deadline {
            if h2_read_more(&mut conn, &mut raw, Duration::from_millis(50)) {
                for (kind, _, id, _) in h2_take_frames(&mut raw) {
                    if kind != 1 || id == 0 {
                        continue;
                    }
                    if !reset {
                        reset = true;
                        conn.write_all(&h2_frame(3, 0, id, &7u32.to_be_bytes())).unwrap();
                        conn.flush().unwrap();
                    } else {
                        h2_respond_ok(&mut conn, id);
                        answered = true;
                        break;
                    }
                }
            }
        }
        assert!(reset, "client never sent initial request HEADERS");
        assert!(answered, "client did not retry the REFUSED_STREAM request");
    });
    let client = HttpClient {
        force_version: Some(HttpVersion::Http2),
        ..HttpClient::new()
    };
    let response = client
        .send(HttpRequest::get(Url::parse(&format!("{base}/retry")).unwrap()))
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ok");
    handle.join().unwrap();
}
