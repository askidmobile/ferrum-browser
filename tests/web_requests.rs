//! A real loopback server keeps these tests independent of public sites and user data.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{CspPolicy, HttpClient, Url};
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
fn wait(rt: &mut JsRuntime) {
    let start = Instant::now();
    while rt.has_pending_requests() {
        assert!(
            start.elapsed() < Duration::from_secs(7),
            "request timed out"
        );
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        rt.console.is_empty(),
        "{:?}",
        rt.console.iter().map(|c| &c.text).collect::<Vec<_>>()
    );
}
fn eval(rt: &mut JsRuntime, expr: &str) -> String {
    let val = rt.eval_script(expr).unwrap();
    rt.val_to_string(&val)
}
#[test]
fn xhr_real_post_headers_events_and_gc() {
    let (base, handle) = server(1, |req| {
        assert!(req.starts_with("POST /suggest?q=abc HTTP/1.1"));
        assert!(req.contains("X-Filter: one, two\r\n"));
        assert!(!req.contains("forged"));
        assert!(req.ends_with("поиск"));
        response(
            "201 Created",
            "Content-Type: application/json; charset=utf-8\r\nX-Result: ok\r\nSet-Cookie: secret=private; HttpOnly\r\n",
            r#"{"items":["книга","код"]}"#,
        )
    });
    let mut rt = runtime(&base);
    rt.eval_script(r#"
        var events='', result='', header='', code=0;
        (function(){
            let x = new XMLHttpRequest();
            x.onreadystatechange = function(e) { events += this.readyState; };
            x.open('post','/suggest?q=abc#ignore');
            x.setRequestHeader('X-Filter','one');
            x.setRequestHeader('x-filter','two');
            x.setRequestHeader('Cookie','forged');
            x.responseType='json';
            function removed(){events+='X';}
            x.addEventListener('load',removed);
            x.removeEventListener('load',removed);
            x.onload=function(e){result=e.target.response.items[0];code=this.status;};
            x.addEventListener('load',function(e){
                events+='L';
                header=this.getResponseHeader('x-result')+'/' + this.getResponseHeader('Set-Cookie');
            });
            x.addEventListener('loadend',()=>{events+='E';});
            x.send('поиск');
        })();
    "#).unwrap();
    assert_eq!(eval(&mut rt, "events"), "1");
    rt.collect_garbage();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "events"), "1234LE");
    assert_eq!(eval(&mut rt, "result"), "книга");
    assert_eq!(eval(&mut rt, "code"), "201");
    assert_eq!(eval(&mut rt, "header"), "ok/null");
}
#[test]
fn xhr_abort_timeout_reopen_and_http_error() {
    let (started, seen) = std::sync::mpsc::channel();
    let (base, handle) = server(3, move |req| {
        if req.starts_with("GET /new ") {
            return response("404 Not Found", "", "new");
        }
        started
            .send(req.split_ascii_whitespace().nth(1).unwrap().to_string())
            .unwrap();
        thread::sleep(Duration::from_millis(120));
        response("200 OK", "", "stale")
    });
    let mut rt = runtime(&base);
    rt.eval_script(
        r#"
        var events='', timeouts=0;
        var x=new XMLHttpRequest();
        x.onabort=()=>{events+='abort/';};
        x.onload=()=>{events+=x.status+'/'+x.responseText;};
        x.open('GET','/old');x.send();
    "#,
    )
    .unwrap();
    // Only abort after the server has accepted the first request. Otherwise
    // cancellation in the queue is allowed to prevent the connection.
    assert_eq!(seen.recv_timeout(Duration::from_secs(4)).unwrap(), "/old");
    rt.eval_script(
        r#"
        x.abort();x.open('GET','/new');x.send();
        var t=new XMLHttpRequest();
        t.open('GET','/timeout');t.timeout=5;
        t.ontimeout=()=>{timeouts++;}; t.send();
    "#,
    )
    .unwrap();
    assert_eq!(
        seen.recv_timeout(Duration::from_secs(4)).unwrap(),
        "/timeout"
    );
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "events"), "abort/404/new");
    assert_eq!(eval(&mut rt, "timeouts"), "1");
    assert_eq!(eval(&mut rt, "t.status"), "0");
}
#[test]
fn both_request_apis_apply_origin_permissions_and_filter_response_headers() {
    let (base, handle) = server(3, |req| {
        assert!(req.contains("Origin: https://test.example\r\n"));
        assert!(!req.contains("Cookie:"));
        if req.starts_with("OPTIONS ") {
            assert!(req.contains("Access-Control-Request-Method: PUT\r\n"));
            assert!(
                req.to_ascii_lowercase()
                    .contains("access-control-request-headers: x-test")
            );
            return response(
                "204 No Content",
                "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: PUT\r\nAccess-Control-Allow-Headers: X-Test\r\n",
                "",
            );
        }
        if req.starts_with("PUT ") {
            assert!(req.ends_with("body"));
            return response(
                "200 OK",
                "Access-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: X-Allow\r\nX-Allow: visible\r\nX-Other: hidden\r\nSet-Cookie: id=secret\r\n",
                "done",
            );
        }
        response("200 OK", "", "secret")
    });
    let mut rt = runtime("https://test.example/");
    rt.http_client
        .cookies
        .store_from_header(&Url::parse(&base).unwrap(), "id=hidden; Path=/");
    rt.eval_script(&format!(r#"
        var result='', denied=false;
        fetch('{base}/put',{{method:'PUT',headers:{{'X-Test':'1'}},body:'body'}})
          .then(r=>{{result=r.headers.get('X-Allow')+'/'+r.headers.get('x-other')+'/'+r.headers.get('Set-Cookie');return r.text();}})
          .then(t=>{{result+='/'+t;}});
        let x=new XMLHttpRequest();
        x.open('GET','{base}/deny');
        x.onerror=()=>{{denied=(x.status===0 && !x.responseText);}};
        x.send();
    "#)).unwrap();
    rt.collect_garbage();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "result"), "visible/null/null/done");
    assert_eq!(eval(&mut rt, "denied"), "true");
}
#[test]
fn redirect_obeys_connect_src_and_does_not_expose_local_files() {
    let (base, handle) = server(2, |req| {
        let location = if req.contains("/local ") {
            "file:///Cargo.toml"
        } else {
            "https://other.example/private"
        };
        response("302 Found", &format!("Location: {location}\r\n"), "")
    });
    let mut rt = runtime(&base);
    rt.csp = Some(CspPolicy::parse("connect-src 'self'"));
    rt.eval_script(
        r#"
        var denied=0;
        fetch('/go').catch(()=>{denied++;});
        var x=new XMLHttpRequest();x.open('GET','/local');
        x.onerror=()=>{denied++;}; x.send();
        fetch('/get',{method:'GET', body:'bad'}).catch(()=>{denied++;});
        fetch('file:///Cargo.toml').catch(()=>{denied++;});
    "#,
    )
    .unwrap();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "denied"), "4");
    assert!(rt.transfers.iter().all(|r| r.status == 0));
}

#[test]
fn await_fetch_resumes_with_json_and_catches_rejection_without_blocking() {
    let (base, handle) = server(1, |req| {
        assert!(req.starts_with("GET /suggest "));
        thread::sleep(Duration::from_millis(65));
        response(
            "200 OK",
            "Content-Type: application/json\r\nX-Sample: 123\r\n",
            r#"{"value":"Rust"}"#,
        )
    });
    let mut rt = runtime(&base);
    rt.eval_script(
        r#"
        var events='';
        async function run(prefix) {
            try {
                const reply=await fetch('/suggest');
                if(!reply.headers.has('X-SAMPLE')) throw 'no header';
                const result=await reply.json();
                events+=prefix+result.value;
                await fetch('file:///Cargo.toml');
            } catch(e) {
                events+=':caught';
            } finally {
                events+=':finally';
            }
            return 'ok';
        }
        run(':answer=').then(v=>{events+=':'+v;});
        events+='input';
    "#,
    )
    .unwrap();
    assert_eq!(eval(&mut rt, "events"), "input");
    rt.collect_garbage();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(
        eval(&mut rt, "events"),
        "input:answer=Rust:caught:finally:ok"
    );
}

#[test]
fn queued_xhr_can_be_cancelled_before_a_socket_is_opened() {
    let (base, handle) = server(6, |req| {
        assert!(req.starts_with("GET /busy"));
        response("200 OK", "", "ok")
    });
    let mut rt = runtime(&base);
    rt.eval_script(
        r#"
        let finished = 0, aborted = 0;
        for (let n=0;n<6;n++) fetch('/busy'+n).then(()=>finished++);
        let last=new XMLHttpRequest();
        last.onabort=()=>aborted++;
        last.open('GET','/cancel-in-queue');last.send();last.abort();
    "#,
    )
    .unwrap();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(
        eval(&mut rt, "finished+':'+aborted+':'+last.readyState"),
        "6:1:0"
    );
}

#[test]
fn requests_respect_referrer_policy_and_same_origin_on_redirect() {
    let (base, handle) = server(4, |request| {
        if request.starts_with("GET /private ") {
            assert!(!request.contains("Referer:"));
        } else {
            assert!(request.contains("/search?q=one\r\n"));
            assert!(!request.contains("hidden-fragment"));
        }
        if request.starts_with("GET /move ") {
            return response("302 Found", "Location: http://127.0.0.1:1/never\r\n", "");
        }
        if request.starts_with("POST /form ") {
            assert!(request.contains("Origin: http://127.0.0.1:"));
            assert_eq!(request.matches("Origin: ").count(), 1);
        }
        response("200 OK", "", "ok")
    });
    let mut rt = runtime(&(base.clone() + "/search?q=one#hidden-fragment"));
    rt.eval_script(
        r#"
        var passed=0;
        fetch('/private',{referrerPolicy:'no-referrer'}).then(()=>passed++);
        fetch('/form',{method:'POST',body:'hello'}).then(()=>passed++);
        fetch('/ordinary').then(()=>passed++);
        fetch('/move',{mode:'same-origin'}).catch(()=>passed++);
    "#,
    )
    .unwrap();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "passed"), "4");
}

#[test]
fn request_and_formdata_bytes_reach_http_and_xhr_reads_binary_blob() {
    let (base, handle) = common::server_bytes(3, |head, bytes| {
        let lower = head.to_ascii_lowercase();
        if head.starts_with("POST /params ") {
            assert!(
                lower.contains("content-type: application/x-www-form-urlencoded;charset=utf-8\r\n")
            );
            assert!(lower.contains("x-test: ok\r\n"));
            assert!(!lower.contains("forged"));
            assert_eq!(bytes, b"q=%D1%8F+%2B&x=1&x=2");
        } else if head.starts_with("POST /file ") {
            let boundary = head
                .lines()
                .find_map(|l| l.split_once("boundary=").map(|(_, v)| v))
                .unwrap();
            let mut expected=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a%22b.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
            expected.extend_from_slice(&[0, 255, 1, 128]);
            expected.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            assert_eq!(bytes, expected);
        } else {
            assert!(head.starts_with("GET /bytes "));
            let mut resp=b"HTTP/1.1 200 OK\r\nContent-Type: application/test\r\nContent-Length: 4\r\nConnection: close\r\n\r\n".to_vec();
            resp.extend_from_slice(&[0, 255, 1, 128]);
            return resp;
        }
        response("200 OK", "X-Answer: yes\r\n", "accepted").into_bytes()
    });
    let mut rt = runtime(&base);
    rt.eval_script(r#"
        var done='',file='',binary='',failure='';
        let req=new Request('/params',{
          method:'post',body:new URLSearchParams('q=%D1%8F+%2B&x=1&x=2'),headers:{Cookie:'forged'}
        });
        req.headers.set('X-Test','ok');
        fetch(req).then(async r=>{
            let guard=false;
            try{r.headers.set('x-test','no')}catch(e){guard=e instanceof TypeError}
            let c=r.clone();
            done=[r instanceof Response,r.headers instanceof Headers,req.bodyUsed,guard,r.headers.get('X-Answer'),await r.text(),await c.text()].join('|')
        }).catch(e=>{failure=String(e)});
        let data=new FormData();
        data.append('file',new Blob([new Uint8Array([0,255,1,128])]),'a"b.bin');
        fetch('/file',{method:'POST',body:data}).then(r=>r.text()).then(t=>{file=t});
        let x=new XMLHttpRequest();
        x.open('GET','/bytes');
        x.responseType='blob';
        x.onload=async function(){let b=this.response; binary=[b.type,...await b.bytes()].join(':')};
        x.send();
    "#).unwrap();
    rt.collect_garbage();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "failure"), "");
    assert_eq!(
        eval(&mut rt, "done"),
        "true|true|true|true|yes|accepted|accepted"
    );
    assert_eq!(eval(&mut rt, "file"), "accepted");
    assert_eq!(eval(&mut rt, "binary"), "application/test:0:255:1:128");
}
#[test]
fn no_cors_is_opaque_and_manual_redirect_does_not_leak_the_target() {
    let (base, handle) = server(3, |req| {
        assert!(!req.contains("forged"));
        if req.starts_with("GET /cross ") {
            response("200 OK", "X-Secret: hidden\r\n", "secret")
        } else {
            assert!(req.starts_with("GET /redirect "));
            response("302 Found", "Location: /must-not-follow\r\n", "hidden")
        }
    });
    let mut rt = runtime("https://example.org/");
    rt.eval_script(&format!(r#"
        var result='';
        fetch('{base}/cross',{{mode:'no-cors',headers:{{'X-Test':'forged'}}}}).then(async r=>{{
            result=[r.type,r.status,r.url,r.headers.has('X-Secret'),r.body===null,await r.text()].join('|')
        }});
    "#)).unwrap();
    wait(&mut rt);
    assert_eq!(eval(&mut rt, "result"), "opaque|0||false|true|");
    let mut rt = runtime(&base);
    rt.eval_script(r#"
        var manual='',blocked=false;
        fetch('/redirect',{redirect:'manual'}).then(r=>{manual=[r.type,r.status,r.headers.has('location'),r.body===null].join('|')});
        fetch('/redirect',{redirect:'error'}).catch(e=>{blocked=e instanceof TypeError});
    "#).unwrap();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "manual"), "opaqueredirect|0|false|true");
    assert_eq!(eval(&mut rt, "blocked"), "true");
}

#[test]
fn beacon_shares_post_and_csp_policy_and_observes_keepalive_limit() {
    let (base, handle) = server(1, |req| {
        assert!(req.starts_with("POST /beacon "));
        assert!(req.ends_with("q=%D1%8F+abc"));
        response("204 No Content", "", "")
    });
    let mut rt = runtime(&base);
    assert_eq!(
        eval(
            &mut rt,
            "navigator.sendBeacon('/too-large',new Uint8Array(65537))"
        ),
        "false"
    );
    assert_eq!(
        eval(
            &mut rt,
            "navigator.sendBeacon('/beacon',new URLSearchParams({q:'я abc'}))"
        ),
        "true"
    );
    drop(rt);
    handle.join().unwrap();
    let mut rt = runtime(&base);
    rt.csp = Some(CspPolicy::parse("connect-src 'none'"));
    assert_eq!(
        eval(&mut rt, "navigator.sendBeacon('/blocked','x')"),
        "true"
    );
    wait(&mut rt);
    assert_eq!(rt.transfers.last().unwrap().status, 0);
}

#[test]
fn keepalive_requests_queue_when_all_concurrency_slots_are_busy() {
    let (base, handle) = server(8, |req| {
        assert!(req.starts_with("POST /ka?"));
        thread::sleep(Duration::from_millis(120));
        response("200 OK", "Content-Type: text/plain\r\n", "ok")
    });
    let mut rt = runtime(&base);
    rt.eval_script(r#"
        var ok = 0, errors = [];
        for (let i = 0; i < 8; i++) {
            fetch('/ka?i=' + i, {method: 'POST', keepalive: true, body: 'x'})
                .then(r => { if (r.status === 200) ok++; }, e => errors.push(String(e)));
        }
    "#).unwrap();
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "ok"), "8");
    assert_eq!(eval(&mut rt, "errors.join('|')"), "");
}

#[test]
fn empty_post_and_put_send_a_single_zero_length_and_get_omits_it() {
    let (base, task) = server(4, |req| {
        let headers = req
            .lines()
            .map(str::to_ascii_lowercase)
            .filter(|h| h.starts_with("content-length:"))
            .collect::<Vec<_>>();
        if req.starts_with("GET ") {
            assert!(headers.is_empty());
        } else {
            assert!(req.starts_with("POST ") || req.starts_with("PUT "));
            assert_eq!(headers, ["content-length: 0"]);
        }
        response("200 OK", "Content-Type: text/plain\r\n", "ok")
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        r#"
      fetch('/simple');
      fetch('/empty',{method:'POST'});
      var x=new XMLHttpRequest();x.open('PUT','/zero');x.send();
      navigator.sendBeacon('/ping');
    "#,
    );
    wait(&mut rt);
    task.join().unwrap();
}

#[test]
fn resource_timing_uses_real_requests_and_masks_cross_origin_body_size() {
    let (base, same) = server(1, |_| {
        response("200 OK", "Content-Type: text/plain\r\n", "same")
    });
    let (other, cross) = server(1, |_| {
        response(
            "200 OK",
            "Access-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\n",
            "other",
        )
    });
    let mut rt = runtime(&base);
    eval(&mut rt, &format!("fetch('/local');fetch('{other}/cross');"));
    wait(&mut rt);
    same.join().unwrap();
    cross.join().unwrap();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var entries=performance.getEntriesByType('resource');
        var same=entries.find(r=>r.name.endsWith('/local')), cross=entries.find(r=>r.name.endsWith('/cross'));
        [entries.length,same instanceof PerformanceResourceTiming,same.initiatorType,
            same.decodedBodySize,same.responseEnd>=same.startTime,cross.decodedBodySize,cross.responseStatus].join()
    "#
        ),
        "2,true,fetch,4,true,0,0"
    );
}

#[test]
fn request_integrity_and_subtle_digest_use_original_body_bytes() {
    let (base, h) = server(2, |_| {
        response("200 OK", "Content-Type: text/plain\r\n", "abc")
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        r#"
        var pin='sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=';
        var req = new Request('/payload',{integrity:pin});
        var good='',bad='',hash='';
        fetch(req.clone()).then(r=>r.text()).then(s=>good=s);
        fetch('/payload',{integrity:'sha256-AAAA'}).then(()=>bad='executed',()=>bad='blocked');
        crypto.subtle.digest({name:'SHA-256'},new TextEncoder().encode('abc')).then(result=>{
            var bytes=new Uint8Array(result);
            hash=[bytes.length,bytes[0],bytes[31]].join('/');
        });
    "#,
    );
    wait(&mut rt);
    assert_eq!(
        eval(&mut rt, "[req.integrity===pin,good,bad,hash].join('|')"),
        "true|abc|blocked|32/186/173"
    );
    h.join().unwrap();
}

#[test]
fn object_urls_preserve_byte_ranges_and_respect_revocation_and_policy() {
    let mut rt = runtime("https://storage.example/");
    rt.csp = Some(CspPolicy::parse("connect-src blob:"));
    eval(
        &mut rt,
        r##"
        let out=[],blob=new Blob(["abcdefgh"],{type:"text/plain"}),url=URL.createObjectURL(blob);
        const x=new XMLHttpRequest();
        x.open("GET",url+"#part",false);x.setRequestHeader("Range","bytes=-3");x.send();
        out.push(x.status,x.response,x.getResponseHeader("content-type"),x.getResponseHeader("Content-Range"));
        let later=[];
        fetch(url,{mode:"same-origin",headers:{Range:"bytes=1-3"}})
          .then(async r=>later.push(r.status,r.type,await r.text()));
        fetch(url,{headers:{Range:"bytes=99-"}}).catch(e=>out.push(e.name));
        URL.revokeObjectURL(url);
        fetch(url).catch(e=>out.push(e.name));
    "##,
    );
    wait(&mut rt);
    assert_eq!(
        eval(&mut rt, "out.join('|')"),
        "206|fgh|text/plain|bytes 5-7/8|TypeError|TypeError"
    );
    assert_eq!(eval(&mut rt, "later.join()"), "206,basic,bcd");
    rt.csp = Some(CspPolicy::parse("connect-src 'none'"));
    eval(
        &mut rt,
        "var blocked;fetch(URL.createObjectURL(blob)).catch(e=>blocked=e.name)",
    );
    wait(&mut rt);
    assert_eq!(eval(&mut rt, "blocked"), "TypeError");
}

#[test]
fn xhr_response_xml_and_document_parsing() {
    let (base, handle) = server(4, |req| {
        if req.starts_with("GET /xml ") {
            response(
                "200 OK",
                "Content-Type: application/xml\r\n",
                "<?xml version=\"1.0\"?><root><item id=\"a\">ok</item></root>",
            )
        } else if req.starts_with("GET /bad-xml ") {
            response("200 OK", "Content-Type: text/xml\r\n", "<root><unclosed></root>")
        } else if req.starts_with("GET /html ") {
            response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<!doctype html><html><body><p id='msg'>Привет</p></body></html>",
            )
        } else {
            response("200 OK", "Content-Type: text/html\r\n", "<p>no-xml</p>")
        }
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        r#"
        var out = [];
        var x1 = new XMLHttpRequest();
        x1.open('GET', '/xml', false);
        x1.send();
        out.push(x1.responseText.includes('<item'), x1.responseXML !== null, x1.responseXML === x1.responseXML, x1.responseXML.getElementById('a').textContent);

        var x2 = new XMLHttpRequest();
        x2.open('GET', '/bad-xml', false);
        x2.send();
        out.push(x2.responseXML === null);

        var x3 = new XMLHttpRequest();
        x3.open('GET', '/html', true);
        x3.responseType = 'document';
        x3.onload = () => {
            out.push(x3.response === x3.responseXML, x3.response.getElementById('msg').textContent);
        };
        x3.send();

        var x4 = new XMLHttpRequest();
        x4.open('GET', '/html-default', false);
        x4.send();
        out.push(x4.responseXML === null);
    "#,
    );
    wait(&mut rt);
    handle.join().unwrap();
    assert_eq!(
        eval(&mut rt, "out.join('|')"),
        "true|true|true|ok|true|true|true|Привет"
    );
}
