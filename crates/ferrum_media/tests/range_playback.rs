//! Sparse, in-memory loopback origin. No Internet or profile required.
use ferrum_media::{
    Bytes,
    remote::{BLOCK, Cancel, Remote},
};
use ferrum_net::{
    Credentials, CspPolicy, HttpClient, HttpRequest, ResourceKind, ResourcePolicy, Url,
};
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

#[test]
fn large_movie_seek_cache_change_and_cancellation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let history = requests.clone();
    let bytes = 96 * 1024 * 1024 + 27u64;
    let worker = thread::spawn(move || {
        for incoming in listener.incoming() {
            let mut socket = incoming.unwrap();
            let mut lines = BufReader::new(&socket).lines().map_while(Result::ok);
            let Some(line) = lines.next() else {
                break;
            };
            let mut lo = 0;
            let mut hi = 0;
            assert!(line.starts_with("GET "));
            for h in lines.take_while(|l| !l.is_empty()) {
                if let Some(raw) = h.strip_prefix("Range: bytes=") {
                    let (start, end) = raw.split_once('-').unwrap();
                    lo = start.parse::<u64>().unwrap();
                    hi = end.parse::<u64>().unwrap().min(bytes - 1);
                }
            }
            assert_eq!(lo % BLOCK, 0);
            assert!(hi >= lo && hi - lo < BLOCK);
            history.lock().unwrap().push(lo);
            let tag = if line.contains("/change ") && lo != 0 {
                "new"
            } else {
                "old"
            };
            let n = hi - lo + 1;
            write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: {n}\r\nContent-Range: bytes {lo}-{hi}/{bytes}\r\nAccess-Control-Allow-Origin: *\r\nETag: \"{tag}\"\r\nCache-Control: max-age=3600\r\nConnection: close\r\n\r\n").unwrap();
            socket
                .write_all(&vec![(lo / BLOCK) as u8; n as usize])
                .unwrap();
        }
    });
    let client = HttpClient::new();
    let request = |name: &str| {
        let target = Url::parse(&format!("http://{address}/{name}")).unwrap();
        let mut req =
            HttpRequest::subresource_get(target, &Url::parse("http://localhost/").unwrap());
        let mut policy = ResourcePolicy::new(ResourceKind::Media, None);
        policy.cors = Some(Credentials::SameOrigin);
        req.resource = Some(policy);
        req
    };
    let mut denied = request("denied");
    denied.resource.as_mut().unwrap().csp =
        CspPolicy::from_headers(&[("Content-Security-Policy".into(), "media-src 'none'".into())]);
    assert!(Remote::open(client.clone(), denied, Cancel::default()).is_err());
    assert!(requests.lock().unwrap().is_empty());
    for attempt in 0..2 {
        let cancel = Cancel::default();
        let mut reader = Remote::open(client.clone(), request("clip"), cancel.clone()).unwrap();
        assert!(!reader.origin_tainted);
        assert_eq!(reader.size(), bytes);
        assert!(!reader.buffered(0, bytes));
        assert_eq!(reader.read(bytes - 27, 27).unwrap(), vec![128; 27]);
        assert_eq!(reader.read(BLOCK - 2, 4).unwrap(), [0, 0, 1, 1]);
        assert!(reader.buffered(0, 2 * BLOCK));
        assert_eq!(reader.read(17, 1).unwrap(), [0]);
        println!(
            "pass {attempt} fetched {} cached {}",
            reader.fetched, reader.cached
        );
        assert_eq!(reader.fetched + reader.cached, 2 * BLOCK + 27);
        if attempt == 1 {
            assert_eq!(reader.fetched, 0);
        }
        cancel.stop();
        assert!(reader.read(0, 1).is_err());
    }
    assert_eq!(*requests.lock().unwrap(), [0, bytes - 27, BLOCK]);
    let mut changed = Remote::open(client, request("change"), Cancel::default()).unwrap();
    assert!(changed.read(BLOCK, 1).unwrap_err().contains("changed"));
    drop(TcpStream::connect(address).unwrap());
    worker.join().unwrap();
}
