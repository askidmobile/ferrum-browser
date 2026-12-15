//! Wire tests use real loopback sockets. No DNS, credentials or profile required.
mod common;
use common::{response, server};
use ferrum_net::{HttpClient, HttpRequest, HttpVersion, Url};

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
