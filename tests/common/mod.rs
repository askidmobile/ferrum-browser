use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

pub fn server(
    count: usize,
    serve: impl Fn(&str) -> String + Send + Sync + 'static,
) -> (String, thread::JoinHandle<()>) {
    server_bytes(count, move |head, data| {
        let mut req = head.to_string();
        req.push_str(&String::from_utf8_lossy(data));
        serve(&req).into_bytes()
    })
}

pub fn server_bytes(
    count: usize,
    serve: impl Fn(&str, &[u8]) -> Vec<u8> + Send + Sync + 'static,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let serve = std::sync::Arc::new(serve);
        let mut clients = Vec::new();
        let start = Instant::now();
        while clients.len() < count {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "received {} of {count} requests",
                clients.len()
            );
            let (mut conn, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            conn.set_nonblocking(false).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let serve = serve.clone();
            clients.push(thread::spawn(move || {
                let mut input = BufReader::new(&conn);
                let mut req = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(input.read_line(&mut line).unwrap() > 0);
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        length = v.trim().parse::<usize>().unwrap();
                    }
                    req.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                input.read_exact(&mut body).unwrap();
                let _ = conn.write_all(&serve(&req, &body));
            }));
        }
        for h in clients {
            h.join().unwrap();
        }
    });
    (base, handle)
}
pub fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
