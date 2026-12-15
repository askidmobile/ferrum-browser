//! Integration with the script engine, real TCP streams, and no external endpoints.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{CspPolicy, HttpClient, Url, realtime::websocket_accept};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};
mod common;
use common::{response, server};

fn runtime(base: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><body></body>"),
        Url::parse(base).unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, src: &str) -> String {
    let v = rt.eval_script(src).unwrap();
    rt.val_to_string(&v)
}
fn wait(rt: &mut JsRuntime) {
    let start = Instant::now();
    while rt.has_active_animations() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "events timed out: {:?}",
            rt.console.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        rt.console.is_empty(),
        "{:?}",
        rt.console.iter().map(|c| &c.text).collect::<Vec<_>>()
    );
}

fn peer(run: impl FnOnce(TcpStream, String) + Send + 'static) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let start = Instant::now();
        let conn = loop {
            if let Ok((c, _)) = listener.accept() {
                break c;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no connection");
            thread::sleep(Duration::from_millis(1));
        };
        conn.set_nonblocking(false).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut reader = BufReader::new(&conn);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).unwrap() > 0);
        }
        run(conn, headers);
    });
    (base, handle)
}

fn upgrade(conn: &mut TcpStream, headers: &str, extra: &str) {
    let key = headers
        .lines()
        .find_map(|s| s.strip_prefix("Sec-WebSocket-Key: "))
        .unwrap();
    assert_eq!(key.len(), 24);
    let accept = websocket_accept(key);
    write!(conn,"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{extra}\r\n").unwrap();
}
fn client_frame(conn: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut head = [0; 2];
    conn.read_exact(&mut head).unwrap();
    assert_eq!(head[0] & 0xf0, 0x80);
    assert_ne!(head[1] & 0x80, 0, "missing client mask");
    let n = match head[1] & 127 {
        126 => {
            let mut b = [0; 2];
            conn.read_exact(&mut b).unwrap();
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0; 8];
            conn.read_exact(&mut b).unwrap();
            u64::from_be_bytes(b) as usize
        }
        n => n as usize,
    };
    assert!(n < 100_000);
    let mut mask = [0; 4];
    conn.read_exact(&mut mask).unwrap();
    let mut data = vec![0u8; n];
    conn.read_exact(&mut data).unwrap();
    for (i, b) in data.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    (head[0] & 15, data)
}

#[test]
fn websocket_roundtrip_text_binary_subprotocols_ping_close_and_gc() {
    let (base, h) = peer(|mut c, req| {
        assert!(req.starts_with("GET /echo?q=1 HTTP/1.1\r\n"));
        assert!(req.contains("Origin: http://127.0.0.1:"));
        assert!(req.contains("Sec-WebSocket-Protocol: tests, backup\r\n"));
        assert!(req.contains("Cookie: server=ok"));
        upgrade(&mut c, &req, "Sec-WebSocket-Protocol: tests\r\n");
        assert_eq!(client_frame(&mut c), (1, "Привет".as_bytes().to_vec()));
        assert_eq!(client_frame(&mut c), (2, vec![0, 127, 255]));
        assert_eq!(client_frame(&mut c), (2, vec![98; 200]));
        // Split one Unicode scalar between continuation frames, with an intervening ping.
        c.write_all(&[0x01, 1, 0xd1, 0x89, 2, 7, 8, 0x80, 1, 0x8f, 0x82, 2, 5, 222])
            .unwrap();
        assert_eq!(client_frame(&mut c), (10, vec![7, 8]));
        assert_eq!(client_frame(&mut c), (8, vec![3, 232, b'o', b'k']));
        c.write_all(&[0x88, 4, 3, 232, b'o', b'k']).unwrap();
    });
    let mut rt = runtime(&base);
    assert!(
        rt.http_client
            .cookies
            .store_from_header(&rt.base_url, "server=ok; Path=/; HttpOnly")
    );
    let result = eval(
        &mut rt,
        r#"
        var events=[], first='', ready, correct;
        var s=new WebSocket('/echo?q=1',['tests','backup']);
        s.binaryType='arraybuffer'; s.binaryType='invalid';
        try{s.send('not open')}catch(e){first=e.name}
        s.onopen=function(e){
            events.push(this.readyState + this.protocol);
            s.send('Привет');s.send(new Uint8Array([0,127,255]));
            s.send(new Blob(['b'.repeat(200)]));
            ready=s.bufferedAmount>0;
        };
        s.addEventListener('message',e=>{
            if(typeof e.data==='string'){
                events.push(e.data);
                correct=e instanceof MessageEvent && e.origin===s.url.split('/echo')[0] && e.target===s;
            }else{
                events.push(new Uint8Array(e.data)[1]);s.close(1000,'ok');events.push(s.readyState);
            }
        });
        s.onerror=function(){events.push('error')};
        s.onclose=e=>events.push([s.readyState,e.code,e.reason,e.wasClean,e instanceof CloseEvent].join('/'));
        [s.readyState,s.binaryType,first,s instanceof EventTarget,WebSocket.CLOSED].join('|')"#,
    );
    assert_eq!(result, "0|arraybuffer|InvalidStateError|true|3");
    rt.collect_garbage();
    wait(&mut rt);
    h.join().unwrap();
    assert_eq!(
        eval(
            &mut rt,
            "[events.join(','),correct,ready,s.bufferedAmount].join('|')"
        ),
        "1tests,я,222,2,3/1000/ok/true/true|true|true|0"
    );
}

#[test]
fn websocket_rejects_bad_handshake_and_validates_parameters_without_a_socket() {
    let (base, h) = server(1, |_| {
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: invalid\r\n\r\n".into()
    });
    let mut rt = runtime(&base);
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var report=[];
        try{new WebSocket('/#no')}catch(e){report.push(e.name)}
        try{new WebSocket('/',['x','x'])}catch(e){report.push(e.name)}
        try{new WebSocket('/','bad protocol')}catch(e){report.push(e.name)}
        var s=new WebSocket('/');
        try{s.close(1005)}catch(e){report.push(e.name)}
        try{s.close(1000,'з'.repeat(62))}catch(e){report.push(e.name)}
        s.onerror=()=>report.push('error');
        s.onclose=e=>report.push(e.code,e.wasClean,s.readyState);
        report.join(',')"#
        ),
        "SyntaxError,SyntaxError,SyntaxError,InvalidAccessError,SyntaxError"
    );
    wait(&mut rt);
    h.join().unwrap();
    assert_eq!(
        eval(&mut rt, "report.slice(5).join(',')"),
        "error,1006,false,3"
    );
}

#[test]
fn event_source_receives_before_eof_reconnects_and_stops_on_204() {
    let (base, h) = server(2, |req| {
        assert!(req.contains("Accept: text/event-stream\r\n"));
        if req.contains("Last-Event-ID: 73\r\n") {
            return response("204 No Content", "", "");
        }
        let mut data = String::from(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\n",
        );
        for part in [
            "\u{feff}: test\rid: 73\r",
            "\nretry: 100\nevent: item\ndata: первый\r",
            "\ndata: второй\n\ndata: ok\n\n",
        ] {
            data += &format!("{:x}\r\n{part}\r\n", part.len());
        }
        data + "0\r\n\r\n"
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        r#"
        var log=[], s=new EventSource('/events',{withCredentials:true});
        s.onopen=()=>log.push('open'+s.readyState);
        s.addEventListener('item',e=>log.push(e.data,e.lastEventId,e.origin===location.origin,e instanceof MessageEvent));
        s.onmessage=e=>log.push(e.data);
        s.onerror=()=>log.push(s.readyState);
    "#,
    );
    rt.collect_garbage();
    wait(&mut rt);
    h.join().unwrap();
    assert_eq!(
        eval(
            &mut rt,
            "[s.withCredentials,log.join('/'),s.readyState,s.CLOSED].join('|')"
        ),
        "true|open1/первый\nвторой/73/true/true/ok/0/2|2|2"
    );
}

#[test]
fn event_source_closes_during_unfinished_http_chunk_and_releases_connection() {
    let (base, h) = peer(|mut conn, _| {
        conn.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/event-stream\r\n\r\n1000\r\ndata: now\n\ndata: later\n\n").unwrap();
        let mut b = [0];
        assert!(matches!(conn.read(&mut b), Ok(0) | Err(_)));
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        "var s=new EventSource('/'),result='';s.onmessage=function(e){result+=e.data;s.close()};",
    );
    let start = Instant::now();
    wait(&mut rt);
    h.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(eval(&mut rt, "result+' '+s.readyState"), "now 2");
}

#[test]
fn event_source_cors_and_both_connect_src_policies() {
    let (base, h) = server(2, |req| {
        assert!(req.contains("Origin: http://source.test\r\n"));
        let allow = if req.starts_with("GET /allowed ") {
            "Access-Control-Allow-Origin: *\r\n"
        } else {
            ""
        };
        response(
            "200 OK",
            &format!("Content-Type: text/event-stream\r\n{allow}"),
            "data: verified\n\n",
        )
    });
    let mut rt = runtime("http://source.test/");
    eval(
        &mut rt,
        &format!(
            r#"
        var seen='',errors=0;
        for(let path of ['/allowed','/denied']){{
            let s=new EventSource('{base}'+path);
            s.onmessage=e=>{{seen+=e.data;s.close()}};
            s.onerror=()=>{{errors++;s.close()}};
        }}
    "#
        ),
    );
    wait(&mut rt);
    h.join().unwrap();
    assert_eq!(eval(&mut rt, "seen+errors"), "verified1");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    rt.csp = Some(CspPolicy::parse("connect-src 'none'"));
    let addr = listener.local_addr().unwrap();
    eval(
        &mut rt,
        &format!(
            "var a=new WebSocket('ws://{addr}/'),b=new EventSource('http://{addr}/');a.onerror=b.onerror=()=>errors++;"
        ),
    );
    wait(&mut rt);
    assert_eq!(
        eval(&mut rt, "[errors,a.readyState,b.readyState].join('/')"),
        "3/3/2"
    );
    assert!(listener.accept().is_err());
}

#[test]
fn event_source_waits_across_partial_chunk_header_and_payload() {
    let (base, server) = peer(|mut conn, _| {
        let bytes = "data: пример\n\n".as_bytes();
        write!(conn,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r",bytes.len()).unwrap();
        thread::sleep(Duration::from_millis(450));
        conn.write_all(b"\n").unwrap();
        conn.write_all(&bytes[..7]).unwrap();
        thread::sleep(Duration::from_millis(450));
        conn.write_all(&bytes[7..]).unwrap();
        let mut byte = [0];
        let start = Instant::now();
        assert!(matches!(conn.read(&mut byte), Ok(0) | Err(_)));
        assert!(start.elapsed() < Duration::from_secs(3));
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        "var stream=new EventSource('/'),record='';stream.onmessage=e=>{record=e.data;stream.close()};",
    );
    wait(&mut rt);
    server.join().unwrap();
    assert_eq!(eval(&mut rt, "record"), "пример");
}
