use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::mpsc,
    thread,
    time::Duration,
};

pub const WAIT: Duration = Duration::from_secs(15);
pub struct Origin {
    pub base: String,
    pub permit: mpsc::Sender<()>,
    pub server: thread::JoinHandle<()>,
}

pub fn origin(fields: &str, blocks: &[&str]) -> Origin {
    origin_bytes(
        fields,
        &blocks.iter().map(|s| s.as_bytes()).collect::<Vec<_>>(),
    )
}
pub fn origin_bytes(fields: &str, blocks: &[&[u8]]) -> Origin {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (permit, gate) = mpsc::channel();
    let parts = blocks.iter().map(|s| s.to_vec()).collect::<Vec<_>>();
    let fields = fields.to_owned();
    let server = thread::spawn(move || {
        let (mut c, _) = listener.accept().unwrap();
        c.set_read_timeout(Some(WAIT)).unwrap();
        let mut r = BufReader::new(&c);
        loop {
            let mut line = String::new();
            assert_ne!(r.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        write!(c, "HTTP/1.1 200 OK\r\n{fields}Connection: close\r\n\r\n").unwrap();
        for part in parts {
            if gate.recv_timeout(WAIT).is_err() {
                return;
            }
            if c.write_all(&part).is_err() {
                return;
            }
        }
    });
    Origin {
        base,
        permit,
        server,
    }
}
