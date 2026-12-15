//! No timing race: the peer cannot send another byte until script has
//! observed the previous phase. Tests use only the loopback interface.
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
#[path = "common/phased.rs"]
mod phased;
use phased::{WAIT, origin};
use std::{
    thread,
    time::{Duration, Instant},
};

fn page(base: &str) -> JsRuntime {
    JsRuntime::new(
        ferrum_html::parse_html("<!doctype html><body>"),
        Url::parse(base).unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, source: &str) -> String {
    let value = rt.eval_script(source).unwrap();
    rt.val_to_string(&value)
}
fn until(rt: &mut JsRuntime, want: &str) {
    let then = Instant::now();
    loop {
        rt.tick_timers_and_raf();
        let value = eval(rt, "log.join('|')");
        if value == want {
            return;
        }
        assert!(
            then.elapsed() < WAIT / 2,
            "got {value:?}, expected {want:?}, {:?}",
            rt.console
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn headers_then_chunk_then_end_with_clone_and_byob() {
    let site = origin(
        "Content-Type: text/plain\r\nTransfer-Encoding: chunked\r\nSet-Cookie: a=b; HttpOnly\r\n",
        &["6\r\nabc", "def\r\n0\r\n\r\n"],
    );
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[];
        fetch('/delayed').then(async r=>{
            log.push([r.status,r.bodyUsed,r.headers.has('set-cookie')].join());
            const other=r.clone().text();
            const reader=r.body.getReader({mode:'byob'});
            let a=await reader.read(new Uint8Array(3),{min:3});
            log.push(new TextDecoder().decode(a.value)+":"+r.bodyUsed);
            a=await reader.read(new Uint8Array(4),{min:3});
            log.push(new TextDecoder().decode(a.value));
            log.push((await reader.read(new Uint8Array(3))).done);
            log.push(await other);
        }).catch(e=>log.push(e.name))
    "#,
    );
    until(&mut rt, "200,false,false");
    rt.collect_garbage();
    site.permit.send(()).unwrap();
    until(&mut rt, "200,false,false|abc:true");
    rt.collect_garbage();
    site.permit.send(()).unwrap();
    until(&mut rt, "200,false,false|abc:true|def|true|abcdef");
    site.server.join().unwrap();
    assert_eq!(rt.transfers.last().unwrap().size_bytes, 6);
}

#[test]
fn truncated_messages_error_the_body_after_fetch_resolves() {
    let site = origin("Content-Length: 8\r\n", &["abc"]);
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[];
        fetch('/short').then(r=>{
            log.push(r.status);
            return r.arrayBuffer()
        }).then(()=>log.push('unexpected'),e=>log.push(e.name))
    "#,
    );
    until(&mut rt, "200");
    site.permit.send(()).unwrap();
    until(&mut rt, "200|TypeError");
    site.server.join().unwrap();
}

#[test]
fn abort_after_headers_rejects_an_outstanding_read_with_the_same_reason() {
    let site = origin("Content-Length: 4\r\n", &["abcd"]);
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[],control=new AbortController(), reason={};
        fetch('/slow',{signal:control.signal}).then(r=>{
            log.push('ready');
            return r.body.getReader().read()
        }).catch(e=>log.push(e===reason))
    "#,
    );
    until(&mut rt, "ready");
    eval(&mut rt, "control.abort(reason)");
    until(&mut rt, "ready|true");
    let _ = site.permit.send(());
    site.server.join().unwrap();
}

#[test]
fn streaming_wasm_uses_internal_bytes_and_keeps_imports_live() {
    let site = phased::origin_bytes(
        "Content-Type: application/wasm\r\nContent-Length: 8\r\n",
        &[b"\0asm", b"\x01\0\0\0"],
    );
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[];
        fetch('/module').then(async r=>{
            const second=r.clone();
            r.arrayBuffer=()=>{throw 'unexpected'};
            const a=WebAssembly.compileStreaming(r);
            const b=WebAssembly.instantiateStreaming(second,{});
            log.push('headers');
            log.push((await a) instanceof WebAssembly.Module);
            log.push((await b).instance instanceof WebAssembly.Instance);
        }).catch(e=>log.push(e.name))
    "#,
    );
    until(&mut rt, "headers");
    rt.collect_garbage();
    site.permit.send(()).unwrap();
    site.permit.send(()).unwrap();
    until(&mut rt, "headers|true|true");
    site.server.join().unwrap();
}

#[test]
fn cross_origin_denial_and_integrity_failure_never_resolve_with_headers() {
    for denied in [true, false] {
        let site = origin("Content-Length: 3\r\nX-Private: secret\r\n", &["abc"]);
        let mut rt = page(if denied {
            "http://example.test/"
        } else {
            &site.base
        });
        let options = if denied {
            "{}"
        } else {
            "{integrity:'sha256-AAAA'}"
        };
        eval(
            &mut rt,
            &format!(
                "let log=[]; fetch('{}',{}).then(r=>log.push(r.status),e=>log.push(e.name))",
                site.base, options
            ),
        );
        if !denied {
            site.permit.send(()).unwrap()
        }
        until(&mut rt, "TypeError");
        if denied {
            let _ = site.permit.send(());
        }
        site.server.join().unwrap();
    }
}

#[test]
fn cancelling_the_reader_or_aborting_after_a_read_does_not_publish_the_next_chunk() {
    for cancel in [true, false] {
        let site = origin("Content-Length: 4\r\n", &["ab", "cd"]);
        let mut rt = page(&site.base);
        eval(
            &mut rt,
            &r#"
            let log=[], control=new AbortController();
            fetch('/',{signal:control.signal}).then(async r=>{
                const reader=r.body.getReader();
                log.push('headers');
                const a=await reader.read();
                log.push(a.value.length);
                if (CANCEL) await reader.cancel();
                else control.abort('stopped');
                log.push((await reader.read()).done);
            }).catch(e=>log.push(e));
        "#
            .replace("CANCEL", if cancel { "true" } else { "false" }),
        );
        until(&mut rt, "headers");
        site.permit.send(()).unwrap();
        until(
            &mut rt,
            if cancel {
                "headers|2|true"
            } else {
                "headers|2|stopped"
            },
        );
        let _ = site.permit.send(());
        site.server.join().unwrap();
    }
}

#[test]
fn xhr_receives_headers_progress_and_split_utf8_with_a_known_length() {
    let site = phased::origin_bytes(
        "Content-Length: 4\r\nContent-Type: text/plain;charset=UTF-8\r\nX-Public: ok\r\n",
        &[b"a\xd0", b"\xb1c"],
    );
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[],x=new XMLHttpRequest();
        x.open('GET','/partial');
        x.onreadystatechange=e=>{
            if(x.readyState===2) log.push([x.status,x.getResponseHeader('x-public'),e instanceof ProgressEvent].join());
        };
        x.onprogress=e=>{if(e.loaded===2) log.push([x.readyState,x.responseText,x.response,e.loaded,e.lengthComputable,e.total].join())};
        x.onload=e=>log.push([x.readyState,x.responseText,e.loaded,e.total].join());
        x.send();
    "#,
    );
    until(&mut rt, "200,ok,false");
    site.permit.send(()).unwrap();
    until(&mut rt, "200,ok,false|3,a,a,2,true,4");
    rt.collect_garbage();
    site.permit.send(()).unwrap();
    until(&mut rt, "200,ok,false|3,a,a,2,true,4|4,a\u{431}c,4,4");
    site.server.join().unwrap();
    assert_eq!(rt.transfers.last().unwrap().size_bytes, 4);
}

#[test]
fn xhr_binary_body_stays_private_until_done_and_unknown_length_is_not_computable() {
    let site = origin(
        "Transfer-Encoding: chunked\r\n",
        &["4\r\nab", "cd\r\n0\r\n\r\n"],
    );
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[],x=new XMLHttpRequest();
        x.open('GET','/binary');
        x.responseType='arraybuffer';
        x.onreadystatechange=()=>{if(x.readyState===2) log.push(x.status)};
        x.onprogress=e=>{
            if(e.loaded===2) {
                log.push([x.response===null,e.lengthComputable,e.total].join());
                try{x.responseText}catch(e){log.push(e.name)}
                try{x.responseType='text'}catch(e){log.push(e.name)}
            }
        };
        x.onload=e=>log.push([new Uint8Array(x.response).join(''),e.loaded,e.lengthComputable,e.total].join());
        x.send();
    "#,
    );
    until(&mut rt, "200");
    site.permit.send(()).unwrap();
    let part = "200|true,false,0|InvalidStateError|InvalidStateError";
    until(&mut rt, part);
    site.permit.send(()).unwrap();
    until(&mut rt, &format!("{part}|979899100,4,false,0"));
    site.server.join().unwrap();
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "x.response.byteLength"), "4");
}

mod common;

#[test]
fn upload_reports_written_bytes_before_response_and_only_once_on_307() {
    let (permit, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let (base, server) = common::server(2, move |request| {
        assert!(request.ends_with("payload"));
        if request.starts_with("POST /first ") {
            gate.lock().unwrap().recv_timeout(WAIT).unwrap();
            common::response("307 Temporary Redirect", "Location: /next\r\n", "")
        } else {
            assert!(request.starts_with("POST /next "));
            common::response("200 OK", "", "done")
        }
    });
    let mut rt = page(&base);
    eval(
        &mut rt,
        r#"
        let log=[],x=new XMLHttpRequest();
        const target=x.upload;
        x.open('POST','/first');
        x.upload.onloadstart=e=>log.push([e.type,e.total,e.target===target,target instanceof XMLHttpRequestUpload].join());
        x.upload.onprogress=e=>log.push([e.type,e.loaded,e.total].join());
        x.upload.onloadend=e=>log.push(e.type);
        x.onload=e=>log.push(x.responseText);
        x.send('payload')
    "#,
    );
    let phase = "loadstart,7,true,true|progress,7,7|loadend";
    until(&mut rt, phase);
    rt.collect_garbage();
    permit.send(()).unwrap();
    until(&mut rt, &format!("{phase}|done"));
    server.join().unwrap();
}

#[test]
fn synchronous_state_restrictions_and_binary_result_identity() {
    let mut rt = page("http://example.test/");
    eval(
        &mut rt,
        r#"
        let log=[],x=new XMLHttpRequest();
        function check(cb){try{log.push(cb())}catch(e){log.push(e.name)}}
        check(()=>x.response === "" && x.responseText === "");
        check(()=>{x.responseType="arraybuffer";x.responseType="foo";return x.responseType});
        check(()=>x.responseText);
        check(()=>x.response===null);
        check(()=>x.open("get","data:,ok",false));
        x.responseType="";x.open("GET","data:,hi",false);
        check(()=>x.responseType="arraybuffer");
        check(()=>x.withCredentials=true);
        check(()=>x.timeout=20);
        x.open("GET","data:,test");x.responseType="arraybuffer";
        x.onload=()=>log.push(x.response===x.response,x.response.byteLength);
        x.send()
    "#,
    );
    until(
        &mut rt,
        "true|arraybuffer|InvalidStateError|true|InvalidAccessError|InvalidAccessError|true|InvalidAccessError|true|4",
    );
}

#[test]
fn upload_listeners_require_preflight_each_time_if_not_cacheable() {
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let (api, server) = common::server(5, move |request| {
        let method = request.split_whitespace().next().unwrap();
        log.lock().unwrap().push(method.to_owned());
        assert!(!request.to_ascii_lowercase().contains("cookie:"));
        let fields = "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: POST\r\nAccess-Control-Max-Age: 0\r\n";
        if method == "OPTIONS" {
            assert!(
                request
                    .to_lowercase()
                    .contains("access-control-request-method: post")
            );
            return common::response("204 No Content", fields, "");
        }
        assert_eq!(method, "POST");
        common::response("200 OK", fields, "received")
    });
    let mut rt = page("http://example.test/");
    eval(
        &mut rt,
        &r#"
        let log=[];
        async function send(early) {
            return new Promise(done=>{
                const xhr=new XMLHttpRequest();
                xhr.open("POST","BASE/feed");
                xhr.onload=()=>{log.push(xhr.responseText);done()};
                const cb=()=>log.push("sent");
                if(early)xhr.upload.onload=cb;
                xhr.send('hello');
                if(!early)xhr.upload.onload=cb;
            })
        }
        send(true).then(()=>send(true)).then(()=>send(false));
    "#
        .replace("BASE", &api),
    );
    until(&mut rt, "sent|received|sent|received|received");
    server.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        ["OPTIONS", "POST", "OPTIONS", "POST", "POST"]
    );
}

fn gzip_two_blocks(a: &[u8], b: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut part1 = vec![0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0, 0xFF];
    part1.push(0x00); // non-final stored block
    let la = a.len() as u16;
    part1.extend_from_slice(&la.to_le_bytes());
    part1.extend_from_slice(&(!la).to_le_bytes());
    part1.extend_from_slice(a);

    let mut part2 = vec![0x01]; // final stored block
    let lb = b.len() as u16;
    part2.extend_from_slice(&lb.to_le_bytes());
    part2.extend_from_slice(&(!lb).to_le_bytes());
    part2.extend_from_slice(b);
    let mut crc = ferrum_net::deflate::crc32(0, a);
    crc = ferrum_net::deflate::crc32(crc, b);
    let total = (a.len() + b.len()) as u32;
    part2.extend_from_slice(&crc.to_le_bytes());
    part2.extend_from_slice(&total.to_le_bytes());
    (part1, part2)
}

fn zlib_two_blocks(a: &[u8], b: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut part1 = vec![0x78, 0x9C, 0x00];
    let la = a.len() as u16;
    part1.extend_from_slice(&la.to_le_bytes());
    part1.extend_from_slice(&(!la).to_le_bytes());
    part1.extend_from_slice(a);

    let mut part2 = vec![0x01];
    let lb = b.len() as u16;
    part2.extend_from_slice(&lb.to_le_bytes());
    part2.extend_from_slice(&(!lb).to_le_bytes());
    part2.extend_from_slice(b);
    let mut all = a.to_vec();
    all.extend_from_slice(b);
    part2.extend_from_slice(&ferrum_net::deflate::adler32(&all).to_be_bytes());
    (part1, part2)
}

fn brotli_two_blocks(a: &[u8; 6], b: &[u8; 6]) -> (Vec<u8>, Vec<u8>) {
    let mut part1 = vec![0x50, 0x00, 0x10];
    part1.extend_from_slice(a);
    let mut part2 = vec![0x28, 0x00, 0x08];
    part2.extend_from_slice(b);
    part2.push(0x03); // empty final meta-block
    (part1, part2)
}

#[test]
fn incremental_gzip_deflate_brotli_and_stacked_streaming() {
    let (gz1, gz2) = gzip_two_blocks(b"hello1", b"world2");
    let (df1, df2) = zlib_two_blocks(b"hello1", b"world2");
    let (br1, br2) = brotli_two_blocks(b"hello1", b"world2");
    let (st1, st2) = gzip_two_blocks(&br1, &br2);

    for (encoding, p1, p2) in [
        ("gzip", gz1, gz2),
        ("deflate", df1, df2),
        ("br", br1, br2),
        ("br, gzip", st1, st2),
    ] {
        let total = p1.len() + p2.len();
        let headers = format!(
            "Content-Type: text/plain\r\nContent-Encoding: {encoding}\r\nContent-Length: {total}\r\n"
        );
        let site = phased::origin_bytes(&headers, &[&p1, &p2]);
        let mut rt = page(&site.base);
        eval(
            &mut rt,
            r#"
            let log=[];
            fetch('/stream').then(async r=>{
                log.push('hdr:' + r.status);
                const reader = r.body.getReader();
                const dec = new TextDecoder();
                const a = await reader.read();
                log.push('c1:' + dec.decode(a.value));
                let rest = '';
                for (;;) {
                    const next = await reader.read();
                    if (next.done) break;
                    rest += dec.decode(next.value, {stream: true});
                }
                rest += dec.decode();
                log.push('c2:' + rest);
            }).catch(e=>log.push('err:' + e.name));
        "#,
        );
        until(&mut rt, "hdr:200");
        site.permit.send(()).unwrap();
        // Server is still blocked before p2: JS MUST see decoded p1 now!
        until(&mut rt, "hdr:200|c1:hello1");
        site.permit.send(()).unwrap();
        until(&mut rt, "hdr:200|c1:hello1|c2:world2");
        site.server.join().unwrap();
    }
}

#[test]
fn truncated_compressed_stream_errors_body_and_never_caches() {
    let (gz1, _) = gzip_two_blocks(b"hello1", b"world2");
    let (br1, _) = brotli_two_blocks(b"hello1", b"world2");
    for (encoding, truncated) in [("gzip", gz1), ("br", br1)] {
        let headers = format!(
            "Content-Type: text/plain\r\nCache-Control: max-age=600\r\nContent-Encoding: {encoding}\r\nContent-Length: {}\r\n",
            truncated.len()
        );
        let site = phased::origin_bytes(&headers, &[&truncated]);
        let mut rt = page(&site.base);
        eval(
            &mut rt,
            r#"
            let log=[];
            fetch('/trunc').then(r=>{
                log.push('hdr:' + r.status);
                return r.text();
            }).then(t=>log.push('unexpected:' + t), e=>log.push(e.name));
        "#,
        );
        until(&mut rt, "hdr:200");
        site.permit.send(()).unwrap();
        until(&mut rt, "hdr:200|TypeError");
        site.server.join().unwrap();
        assert_eq!(
            rt.http_client.cache.stats().entries,
            0,
            "truncated {encoding} response must never enter HttpCache"
        );
    }
}

#[test]
fn compressed_bomb_and_sri_mismatch_are_rejected_safely() {
    // 1. Brotli bomb header declaring > 64 MiB uncompressed meta-block
    // WBITS=16 (0), ISLAST=0 (0), MNIBBLES=6 (10 -> 24-bit len), MLEN-1 = 0x4100000 (> 64 MiB) -> 24 bits max is 16 MiB,
    // so chain 5 uncompressed 16 MiB headers (80 MiB total) — rejected immediately on 5th or verify via BrotliStream cap!
    // For HTTP 64 MiB cap, test SRI mismatch on valid gzip stream first:
    let (mut gz, gz2) = gzip_two_blocks(b"secret", b"-payload");
    gz.extend_from_slice(&gz2);
    let headers = format!(
        "Content-Type: text/plain\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n",
        gz.len()
    );
    let site = phased::origin_bytes(&headers, &[&gz]);
    let mut rt = page(&site.base);
    eval(
        &mut rt,
        r#"
        let log=[];
        fetch('/sri', {integrity: 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='})
            .then(r=>log.push('leaked:' + r.status), e=>log.push(e.name));
    "#,
    );
    site.permit.send(()).unwrap();
    until(&mut rt, "TypeError");
    site.server.join().unwrap();

    // 2. Direct GZIP/Brotli output cap enforcement (> limit blocked on header alone without OOM)
    let mut br_stream = ferrum_net::brotli::BrotliStream::new(1024);
    let mut out = Vec::new();
    // Brotli header declaring 2048-byte uncompressed block (value = 2047 = 0x7FF -> exceeds 1024 limit immediately on 3 bytes!)
    let bomb_hdr: [u8; 3] = [0xF0, 0x7F, 0x10]; // (0<<0)|(0<<1)|(0<<2)|(0x07FF<<4)|(1<<20) = 0x107FF0
    assert!(br_stream.push(&bomb_hdr, &mut out).is_err());
    assert!(out.is_empty());

    // Stored DEFLATE block declaring 2048 bytes exceeds 1024 limit on header alone
    let mut df_stream = ferrum_net::deflate::DeflateStream::new(1024);
    let stored_bomb = [0x01u8, 0x00, 0x08, 0xFF, 0xF7]; // len=2048, nlen=!2048
    assert!(df_stream.push(&stored_bomb, &mut out).is_err());
    assert!(out.is_empty());
}
