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
fn resource_timing_distinguishes_fresh_hits_and_revalidation() {
    let (base, peer) = server(2, |req| {
        if req.to_ascii_lowercase().contains("if-none-match: \"one\"") {
            thread::sleep(Duration::from_millis(24));
            response("304 Not Modified", "ETag: \"one\"\r\nCache-Control: max-age=600\r\n", "")
        } else {
            response("200 OK", "ETag: \"one\"\r\nCache-Control: max-age=600\r\n", "abc")
        }
    });
    let mut rt = runtime(&base);
    eval(&mut rt, r#"
        function read(){let x=new XMLHttpRequest();x.open('GET','/a',false);x.send()}
        read();read();fetch('/a',{cache:'no-cache'}).then(r=>r.text());
    "#);
    wait(&mut rt);
    assert_eq!(eval(&mut rt, r#"
        var a=performance.getEntriesByType('resource');
        [a.length,a[0].transferSize,a[1].transferSize,a[2].transferSize,
         a[1].fetchStart===a[1].domainLookupStart,a[1].fetchStart===a[1].connectEnd,
         a[1].requestStart>=a[1].fetchStart,a[1].responseStart>=a[1].requestStart,
         a[2].responseStart-a[2].requestStart>=20,a[2].responseStatus,
         a[2].encodedBodySize,a[2].decodedBodySize,a[2].responseEnd>=a[2].responseStart].join('/')
    "#), "3/303/0/300/true/true/true/true/true/200/3/3/true");
    peer.join().unwrap();
}

#[test]
fn resource_timing_hides_other_origins_including_redirects_back_to_the_page() {
    use std::sync::{Arc, OnceLock};
    let destination = Arc::new(OnceLock::<String>::new());
    let other = destination.clone();
    let (base, origin) = server(2, move |req| {
        if req.starts_with("GET /out ") {
            response("302 Found", &format!("Location: {}/back\r\n", other.get().unwrap()), "")
        } else {
            response("200 OK", "Content-Type: text/plain\r\n", "ok")
        }
    });
    let home = base.clone();
    let (cross, remote) = server(3, move |req| {
        if req.starts_with("GET /back ") {
            response("302 Found", &format!("Location: {home}/final\r\nAccess-Control-Allow-Origin: *\r\n"), "")
        } else {
            response("200 OK", "Access-Control-Allow-Origin: *\r\n", "other")
        }
    });
    destination.set(cross.clone()).unwrap();
    let mut rt = runtime(&base);
    eval(&mut rt, &format!(r#"
        fetch('/out');fetch('{cross}/cors');fetch('{cross}/opaque',{{mode:'no-cors'}});
    "#));
    wait(&mut rt);
    assert_eq!(eval(&mut rt, r#"
        var a=performance.getEntriesByType('resource');
        [a.length,a.every(e=>e.responseEnd>=e.fetchStart && e.nextHopProtocol===''
          && ['redirectStart','redirectEnd','domainLookupStart','domainLookupEnd',
              'connectStart','secureConnectionStart','connectEnd','requestStart','responseStart',
              'transferSize','encodedBodySize','decodedBodySize','responseStatus'].every(k=>e[k]===0))].join('/')
    "#), "3/true");
    origin.join().unwrap();
    remote.join().unwrap();
}

#[test]
fn timing_allow_origin_does_not_expose_headers_or_override_cors_and_opaque_filters() {
    let (remote, peer) = server(6, |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap();
        let (status, fields) = match path {
            "/exact" => (
                "200 OK",
                "Timing-Allow-Origin: http://wrong.example\r\ntImInG-AlLoW-oRiGiN: http://elsewhere.example, http://page.example:8080\r\n",
            ),
            "/wildcard" | "/opaque" => ("200 OK", "Timing-Allow-Origin: *\r\n"),
            "/wrong" => ("200 OK", "Timing-Allow-Origin: http://page.example\r\n"),
            "/manual" => (
                "302 Found",
                "Timing-Allow-Origin: *\r\nLocation: /never\r\n",
            ),
            "/no-cors-permission" => {
                return response("200 OK", "Timing-Allow-Origin: *\r\n", "private");
            }
            _ => panic!("unexpected request {path}"),
        };
        response(
            status,
            &format!(
                "Access-Control-Allow-Origin: http://page.example:8080\r\nAccess-Control-Allow-Credentials: true\r\nX-Private: hidden\r\n{fields}"
            ),
            "abc",
        )
    });
    let mut rt = runtime("http://page.example:8080/path");
    eval(
        &mut rt,
        &format!(
            r#"
        var target='{remote}', hidden=true, rejected=false, opaque='', manual='';
        for(const path of ['/exact','/wildcard','/wrong']) {{
            fetch(target+path,{{credentials:'include'}}).then(r=>{{
                if (r.headers.has('timing-allow-origin') || r.headers.has('x-private')) hidden=false;
                return r.text()
            }})
        }}
        fetch(target+'/opaque',{{mode:'no-cors'}}).then(async r=>{{
            opaque=[r.type,r.status,r.url,r.body===null,await r.text()].join('|')
        }});
        fetch(target+'/manual',{{redirect:'manual'}}).then(r=>manual=[r.type,r.status,r.headers.has('location')].join('|'));
        fetch(target+'/no-cors-permission').catch(e=>rejected=e instanceof TypeError)
    "#
        ),
    );
    wait(&mut rt);
    peer.join().unwrap();
    assert_eq!(
        eval(&mut rt, "[hidden,rejected,opaque,manual].join('/')"),
        "true/true/opaque|0||true|/opaqueredirect|0|false"
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        function resource(path) {return performance.getEntriesByName(target+path)[0]}
        function exposed(e) {return e.nextHopProtocol==='http/1.1' && e.requestStart>0
           && e.responseStart>=e.requestStart && e.responseEnd>=e.responseStart}
        function hiddenBody(e) {return e.responseStatus===0 && e.transferSize===0 &&
            e.encodedBodySize===0 && e.decodedBodySize===0 && e.deliveryType===''}
        var o=resource('/opaque');
        [['/exact','/wildcard'].every(path=>{
            let e=resource(path);return exposed(e) && e.responseStatus===200 &&
              e.encodedBodySize===3 && e.decodedBodySize===3 && e.transferSize===303
        }),exposed(o),hiddenBody(o),['/manual','/wrong'].every(path=>{
            let e=resource(path);return hiddenBody(e) && e.nextHopProtocol==='' &&
              e.requestStart===0 && e.responseStart===0 && e.connectStart===0
        })].join('/')
    "#
        ),
        "true/true/true/true"
    );
}

#[test]
fn timing_allow_origin_checks_the_entire_redirect_chain_and_serialized_request_origin() {
    let (last, last_peer) = server(4, |req| {
        let permission = match req.split_ascii_whitespace().nth(1).unwrap() {
            "/ok" => "Timing-Allow-Origin: null\r\n",
            "/denied-first" => "Timing-Allow-Origin: *\r\n",
            "/wrong-final" => "Timing-Allow-Origin: http://page.example\r\n",
            "/denied-final" => "",
            other => panic!("unexpected destination {other}"),
        };
        response("200 OK", permission, "secret")
    });
    let (first, first_peer) = server(4, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap();
        let permission = if path == "/denied-first" {
            ""
        } else {
            "Timing-Allow-Origin: http://page.example\r\n"
        };
        response(
            "302 Found",
            &format!("Location: {last}{path}\r\n{permission}"),
            "",
        )
    });
    let mut rt = runtime("http://page.example/");
    eval(
        &mut rt,
        &format!(
            r#"
        var target='{first}', paths=['/ok','/denied-first','/wrong-final','/denied-final'];
        for (const path of paths) fetch(target+path,{{mode:'no-cors'}})
    "#
        ),
    );
    wait(&mut rt);
    first_peer.join().unwrap();
    last_peer.join().unwrap();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var entries=paths.map(path=>performance.getEntriesByName(target+path)[0]);
        var e=entries[0];
        [entries.length,e.redirectStart===e.startTime,e.redirectEnd>e.redirectStart,
          e.fetchStart===e.redirectEnd,e.requestStart>=e.fetchStart,e.responseStart>=e.requestStart,
          e.nextHopProtocol,e.responseStatus,e.decodedBodySize,
          entries.slice(1).every(r=>r.redirectStart===0 && r.redirectEnd===0
            && r.startTime===r.fetchStart && r.requestStart===0 && r.responseStart===0
            && r.nextHopProtocol==='' && r.transferSize===0)].join('/')
    "#
        ),
        "4/true/true/true/true/true/http/1.1/0/0/true"
    );
}

#[test]
fn timing_allow_origin_uses_document_origin_when_redirecting_out_but_requires_each_return_hop() {
    use std::sync::{Arc, OnceLock};
    let destination = Arc::new(OnceLock::<String>::new());
    let next = destination.clone();
    let (base, origin) = server(3, move |req| {
        let path = req.split_ascii_whitespace().nth(1).unwrap();
        if path == "/end" {
            return response("200 OK", "", "back");
        }
        response(
            "302 Found",
            &format!("Location: {}{path}\r\n", next.get().unwrap()),
            "",
        )
    });
    let home = base.clone();
    let (remote, peer) = server(2, move |req| {
        let fields = format!("Access-Control-Allow-Origin: *\r\nTiming-Allow-Origin: {home}\r\n");
        if req.starts_with("GET /away ") {
            response("200 OK", &fields, "away")
        } else {
            response(
                "302 Found",
                &format!("{fields}Location: {home}/end\r\n"),
                "",
            )
        }
    });
    destination.set(remote).unwrap();
    let mut rt = runtime(&base);
    eval(&mut rt, "fetch('/away'); fetch('/back')");
    wait(&mut rt);
    origin.join().unwrap();
    peer.join().unwrap();
    assert_eq!(
        eval(
            &mut rt,
            &format!(
                r#"
        var away=performance.getEntriesByName('{base}/away')[0],
            back=performance.getEntriesByName('{base}/back')[0];
        [away.redirectEnd>away.redirectStart,away.requestStart>=away.redirectEnd,
         away.responseStatus,away.decodedBodySize,back.redirectEnd,back.requestStart,
         back.responseStatus,back.nextHopProtocol].join(',')
    "#
            )
        ),
        "true,true,200,4,0,0,0,"
    );
}

#[test]
fn timing_allow_origin_survives_a_local_hit_and_304_unless_replaced() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = AtomicUsize::new(0);
    let (remote, peer) = server(3, move |req| {
        let phase = calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            req.to_ascii_lowercase().contains("if-none-match: \"v1\""),
            phase != 0
        );
        let permission = match phase {
            0 => "Timing-Allow-Origin: *\r\n",
            1 => "",
            _ => "Timing-Allow-Origin: http://another.example\r\n",
        };
        let fields = format!(
            "Access-Control-Allow-Origin: *\r\nCache-Control: max-age=600\r\nETag: \"v1\"\r\n{permission}"
        );
        if phase == 0 {
            response("200 OK", &fields, "abc")
        } else {
            response("304 Not Modified", &fields, "")
        }
    });
    let mut rt = runtime("http://page.example/");
    eval(&mut rt, &format!("var url='{remote}/static';"));
    for mode in ["default", "default", "no-cache", "no-cache", "default"] {
        eval(
            &mut rt,
            &format!("fetch(url,{{cache:'{mode}'}}).then(r=>r.text())"),
        );
        wait(&mut rt);
    }
    peer.join().unwrap();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        performance.getEntriesByName(url).map(r=>[r.transferSize,r.encodedBodySize,r.responseStatus,
          r.deliveryType,r.responseStart>0].join('/')).join(',')
    "#
        ),
        "303/3/200//true,0/3/200/cache/true,300/3/200/cache/true,0/0/0//false,0/0/0//false"
    );
}

#[test]
fn cached_timing_header_is_checked_again_for_each_initiator_in_a_shared_partition() {
    use ferrum_net::{HttpRequest, ReferrerPolicy, ResourceKind, ResourcePolicy};
    let (remote, server) = server(1, |_| {
        response(
            "200 OK",
            "Cache-Control: max-age=600\r\nTiming-Allow-Origin: http://allowed.example\r\nContent-Type: text/javascript\r\n",
            "void 0",
        )
    });
    let top = Url::parse("http://top.example/").unwrap();
    let allowed = Url::parse("http://allowed.example/").unwrap();
    let denied = Url::parse("http://unrelated.example/").unwrap();
    let asset = Url::parse(&format!("{remote}/shared.js")).unwrap();
    let mut client = HttpClient::new();
    client.cookies = client.cookies.for_top_level(&top);
    for (document, hit, visible) in [
        (&allowed, false, true),
        (&denied, true, false),
        (&allowed, true, true),
    ] {
        let mut request = HttpRequest::subresource_get(asset.clone(), document);
        request.referrer_policy = Some(ReferrerPolicy::NoReferrer);
        request.resource = Some(ResourcePolicy::new(ResourceKind::Script, None));
        let r = client.send(request).unwrap();
        assert!(r.origin_tainted);
        assert_eq!(r.from_cache, hit);
        assert_eq!(r.timing.masked, !visible);
        assert_eq!(r.timing.request_start.is_some(), visible);
        assert_eq!(r.resource_timing_access(document, &asset).is_some(), visible);
    }
    server.join().unwrap();
}

#[test]
fn detached_buffer_bodies_use_empty_bytes_without_text_conversion() {
    let mut rt = runtime("http://sender.example/");
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var buffer=new ArrayBuffer(8), view=new Uint8Array(buffer,2,4), data=new DataView(buffer,3,2);
        buffer.transfer();
        var types=[];
        for (const b of [buffer,view,data]) {
            const req=new Request('/binary',{method:'POST',body:b});
            const res=new Response(b);
            types.push([req.headers.has('content-type'),res.headers.has('content-type')].join('/'));
        }
        types.join(',')
    "#
        ),
        "false/false,false/false,false/false"
    );
    eval(
        &mut rt,
        r#"
        var sizes=[];
        (async()=>{
            for(const b of [buffer,view,data]) {
                const req=new Request('/binary',{method:'POST',body:b});
                const res=new Response(b);
                sizes.push([(await req.bytes()).length,(await res.arrayBuffer()).byteLength].join('/'));
            }
        })()
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "sizes.join(',')"), "0/0,0/0,0/0");
}

#[test]
fn binary_body_conversion_rejects_resizable_buffers_and_views() {
    let mut rt = runtime("http://sender.example/");
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var ab=new ArrayBuffer(12,{maxByteLength:32}), results=[];
        for (const b of [ab,new Uint8Array(ab,1,4),new DataView(ab,3,2)]) {
            for (const construct of [()=>new Request('/binary',{method:'POST',body:b}),()=>new Response(b)]) {
                try { construct();results.push('accepted') } catch(e) { results.push(e.name) }
            }
        }
        results.join(',')
    "#
        ),
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn shared_views_are_not_valid_fetch_body_buffers() {
    let mut http = HttpClient::new();
    http.embedder_policy = ferrum_net::EmbedderPolicy::RequireCorp;
    let mut rt = JsRuntime::new_document(
        parse_html("<body>"),
        Url::parse("https://sender.example/").unwrap(),
        http,
        true,
    );
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var shared=new SharedArrayBuffer(8), result=[];
        for (const b of [new Uint8Array(shared), new DataView(shared)]) {
            for (const create of [()=>new Request('/binary',{method:'POST',body:b}),()=>new Response(b)]) {
                try { create();result.push('accepted') } catch(e) { result.push(e.name) }
            }
        }
        result.join(',')
    "#
        ),
        "TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn binary_post_reuses_cors_permission_without_reusing_the_previous_body() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = AtomicUsize::new(0);
    let (remote, peer) = common::server_bytes(4, move |head, bytes| {
        let h = head.to_ascii_lowercase();
        assert!(h.contains("origin: http://sender.example\r\n"));
        let cors = "Access-Control-Allow-Origin: http://sender.example\r\n";
        if h.starts_with("options ") {
            assert!(bytes.is_empty());
            assert!(h.contains("access-control-request-method: post\r\n"));
            if h.starts_with("options /denied ") {
                return response("204 No Content", cors, "").into_bytes();
            }
            assert_eq!(requests.fetch_add(1, Ordering::SeqCst), 0);
            assert!(h.contains("access-control-request-headers: content-type, x-sequence\r\n"));
            return response(
                "204 No Content",
                &format!("{cors}Access-Control-Allow-Headers: X-Sequence, Content-Type\r\nAccess-Control-Max-Age: 90\r\n"),
                "",
            ).into_bytes();
        }
        let i = requests.fetch_add(1, Ordering::SeqCst);
        assert!(h.starts_with("post /allowed "));
        assert!(h.contains(&format!("x-sequence: {i}\r\n")));
        assert!(h.contains("content-type: application/octet-stream\r\n"));
        assert_eq!(bytes, &[0, 255, i as u8, 128]);
        let mut result = format!(
            "HTTP/1.1 200 OK\r\n{cors}Access-Control-Expose-Headers: X-Result\r\nX-Result: {i}\r\nX-Secret: withheld\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\nConnection: close\r\n\r\n"
        ).into_bytes();
        result.extend_from_slice(bytes);
        result
    });
    let mut rt = runtime("http://sender.example/");
    eval(&mut rt, &format!("var target='{remote}', results=[];"));
    eval(
        &mut rt,
        r#"
        async function send() {
            for(let i=1;i<=3;i++) {
                try {
                    let r=await fetch(target+(i<3?'/allowed':'/denied'), {
                        method:'POST', body:new Uint8Array([0,255,i,128]),
                        headers:{'Content-Type':'application/octet-stream','X-Sequence':String(i)}
                    });
                    results.push([(await r.bytes()).join(','),r.headers.get('x-result'),
                      r.headers.has('x-secret')].join('/'))
                } catch(e) { results.push(e.name) }
            }
        }
        send()
    "#,
    );
    wait(&mut rt);
    peer.join().unwrap();
    assert_eq!(
        eval(&mut rt, "results.join('|')"),
        "0,255,1,128/1/false|0,255,2,128/2/false|TypeError"
    );
}

#[test]
fn binary_post_redirects_keep_or_remove_the_entire_body_and_its_headers() {
    let (base, peer) = common::server_bytes(10, |head, body| {
        let path = head.split_ascii_whitespace().nth(1).unwrap();
        let code = path.rsplit('/').next().unwrap();
        let redirect = path.starts_with("/send/");
        let has_body = redirect || matches!(code, "307" | "308");
        assert_eq!(head.starts_with("POST "), has_body);
        assert_eq!(body, if has_body { &[0, 255, 128, 0][..] } else { &[] });
        let fields = head.to_ascii_lowercase();
        assert!(fields.contains("x-ordinary: retained\r\n"));
        let expected = [
            "content-length: 4",
            "content-type: application/octet-stream",
            "content-encoding: identity",
            "content-language: en",
            "content-location: /original",
        ];
        let wrong = expected
            .into_iter()
            .filter(|h| fields.contains(h) != has_body)
            .collect::<Vec<_>>()
            .join(",");
        if redirect {
            assert!(wrong.is_empty(), "{wrong}");
            response(
                &format!("{code} Redirect"),
                &format!("Location: /final/{code}\r\n"),
                "",
            )
            .into_bytes()
        } else {
            response("200 OK", "Content-Type: text/plain\r\n", &wrong).into_bytes()
        }
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        r#"
        var outcomes=[];
        for(const code of [301,302,303,307,308]) {
            fetch('/send/'+code,{method:'POST',body:new Uint8Array([0,255,128,0]),headers:{
                'cOnTeNt-TyPe':'application/octet-stream','Content-Encoding':'identity',
                'Content-Language':'en','Content-Location':'/original','X-Ordinary':'retained'
            }}).then(r=>r.text()).then(t=>outcomes.push(code+'='+t));
        }
    "#,
    );
    wait(&mut rt);
    peer.join().unwrap();
    assert_eq!(
        eval(&mut rt, "outcomes.sort().join('|')"),
        "301=|302=|303=|307=|308="
    );
}

#[test]
fn binary_post_snapshots_and_fragmented_replies_preserve_bytes_across_repeated_fetches() {
    const SIZES: [usize; 10] = [123, 0, 1, 123, 65535, 65536, 65537, 131071, 131073, 200003];
    let (base, peer) = common::server_bytes(SIZES.len(), |head, body| {
        let path = head.split_ascii_whitespace().nth(1).unwrap();
        let i = path.trim_start_matches('/').parse::<usize>().unwrap();
        let size = SIZES[i];
        let mut expected = vec![129; size];
        if size > 0 {
            expected[0] = i as u8;
            expected[size / 2] = 0;
            expected[size - 1] = 255;
        }
        assert_eq!(body.len(), size);
        assert!(body == expected, "incorrect POST bytes in cycle {i}");
        assert!(head.starts_with("POST "));
        let h = head.to_ascii_lowercase();
        assert_eq!(h.matches("content-length:").count(), 1);
        assert!(h.contains(&format!("content-length: {size}\r\n")));
        assert!(h.contains(&format!("x-sequence: {i}\r\n")));
        if matches!(i % 4, 1 | 2) {
            assert!(
                !h.contains("content-type:"),
                "binary buffers have no implicit MIME type"
            );
        } else {
            assert!(h.contains("content-type: application/octet-stream\r\n"));
        }
        let digest = ferrum_net::Sha2::Sha256
            .hash(body)
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nX-Digest: {digest}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        ).into_bytes();
        let mut offset = 0;
        for step in [1, 7, 513, 8191, 16381, 65533].into_iter().cycle() {
            if offset == body.len() {
                break;
            }
            let end = (offset + step).min(body.len());
            reply.extend_from_slice(format!("{:x};x=1\r\n", end - offset).as_bytes());
            reply.extend_from_slice(&body[offset..end]);
            reply.extend_from_slice(b"\r\n");
            offset = end;
        }
        reply.extend_from_slice(b"0\r\nX-Ignored: trailer\r\n\r\n");
        reply
    });
    let mut rt = runtime(&base);
    eval(
        &mut rt,
        &format!(
            r#"
        var sizes={SIZES:?}, completed=[], failure='';
        async function digest(b) {{
            return Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',b))).join(',')
        }}
        async function run() {{
            for(let i=0;i<sizes.length;i++) {{
                const size=sizes[i], storage=new Uint8Array(size+8).fill(129),
                    view=storage.subarray(3,size+3);
                if (size) {{ view[0]=i;view[Math.floor(size/2)]=0;view[size-1]=255 }}
                const headers={{'X-Sequence':String(i)}};
                let body=view;
                if(i%4===0) headers['Content-Type']='application/octet-stream';
                if(i%4===1) body=new DataView(storage.buffer,3,size);
                if(i%4===2) body=view.slice().buffer;
                if(i%4===3) body=new Blob([view],{{type:'application/octet-stream'}});
                const request=new Request('/'+i,{{method:'POST',headers,body}});
                storage.fill(99);
                const r=await fetch(request);
                const expected=r.headers.get('X-Digest');
                const duplicate=r.clone().arrayBuffer();
                const reader=r.body.getReader({{mode:'byob'}});
                const target=new Uint8Array(new ArrayBuffer(size+12),4,size+2);
                const first=await reader.read(target,{{min:Math.max(1,size)}});
                const second=await reader.read(new Uint8Array(2));
                if(!request.bodyUsed || !r.bodyUsed || target.buffer.byteLength!==0 ||
                   first.value.byteOffset!==4 || first.value.byteLength!==size ||
                   first.done!==(size===0) || !second.done || second.value.byteLength!==0 ||
                   (await digest(first.value))!==expected || (await digest(await duplicate))!==expected ||
                   r.headers.get('content-type')!=='application/octet-stream') throw 'mismatch '+i;
                completed.push(size)
            }}
        }}
        run().catch(e=>failure=String(e))
    "#
        ),
    );
    wait(&mut rt);
    assert_eq!(eval(&mut rt, "failure"), "");
    assert_eq!(eval(&mut rt, "completed.join()===sizes.join()"), "true");
    peer.join().unwrap();
    assert_eq!(rt.transfers.len(), SIZES.len());
    for (transfer, size) in rt.transfers.iter().zip(SIZES) {
        assert_eq!(transfer.method, "POST");
        assert_eq!(transfer.status, 200);
        assert_eq!(transfer.content_type, "application/octet-stream");
        assert_eq!(
            (transfer.size_bytes, transfer.encoded_body_size),
            (size, size)
        );
        assert_eq!(transfer.transfer_size, size + 300);
    }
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
    let transfer = rt.transfers.last().unwrap();
    assert_eq!(transfer.url, format!("{base}/cross"));
    assert_eq!((transfer.status, transfer.size_bytes), (0, 0));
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
            same.decodedBodySize,same.responseEnd>=same.startTime,cross.decodedBodySize,cross.responseStatus,
            same.encodedBodySize,same.transferSize,cross.encodedBodySize,cross.transferSize,cross.deliveryType].join()
    "#
        ),
        "2,true,fetch,4,true,0,0,4,304,0,0,"
    );
}

#[test]
fn resource_timing_distinguishes_network_hit_and_validated_response() {
    let (base, handle) = server(2, |request| {
        if request.to_ascii_lowercase().contains("if-none-match: \"v1\"") {
            response("304 Not Modified", "ETag: \"v1\"\r\nCache-Control: max-age=600\r\n", "")
        } else {
            response("200 OK", "Content-Type: text/plain\r\nETag: \"v1\"\r\nCache-Control: max-age=600\r\n", "fresh")
        }
    });
    let mut rt = runtime(&base);
    eval(&mut rt, "var bodies=[];");
    for mode in ["default", "default", "no-cache"] {
        eval(&mut rt, &format!("fetch('/asset',{{cache:'{mode}'}}).then(r=>r.text()).then(t=>bodies.push(t));"));
        wait(&mut rt);
    }
    handle.join().unwrap();
    assert_eq!(eval(&mut rt, "bodies.join()"), "fresh,fresh,fresh");
    assert_eq!(
        rt.transfers.iter().map(|t| (t.from_cache, t.size_bytes, t.transfer_size)).collect::<Vec<_>>(),
        [(false, 5, 305), (true, 5, 0), (true, 5, 300)]
    );
    assert_eq!(eval(&mut rt, r#"
        performance.getEntriesByType('resource').map(r=>
            [r.encodedBodySize,r.decodedBodySize,r.transferSize,r.deliveryType].join('/')).join(',')
    "#), "5/5/305/,5/5/0/cache,5/5/300/cache");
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

#[test]
fn per_origin_request_concurrency_prevents_cross_origin_starvation() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    // Origin A: holds the first 6 concurrent requests open until `release` fires.
    let listener_a = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin_a = format!("http://{}", listener_a.local_addr().unwrap());
    let active_a = Arc::new(AtomicUsize::new(0));
    let max_active_a = Arc::new(AtomicUsize::new(0));
    let (six_in_flight_tx, six_in_flight_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let active_a_srv = Arc::clone(&active_a);
    let max_active_a_srv = Arc::clone(&max_active_a);
    let server_a = thread::spawn(move || {
        let mut workers = Vec::new();
        for idx in 0..7 {
            let (mut conn, _) = listener_a.accept().unwrap();
            let active = Arc::clone(&active_a_srv);
            let max_active = Arc::clone(&max_active_a_srv);
            let six_tx = six_in_flight_tx.clone();
            let release = Arc::clone(&release_rx);
            workers.push(thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let _ = conn.read(&mut buf);
                let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
                max_active.fetch_max(cur, Ordering::AcqRel);
                if cur == 6 {
                    let _ = six_tx.send(());
                }
                if idx < 6 {
                    // Hold until origin B has already completed.
                    let _ = release
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                }
                active.fetch_sub(1, Ordering::AcqRel);
                let body = format!("slow-{idx}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.write_all(resp.as_bytes());
                let _ = conn.flush();
            }));
        }
        for w in workers {
            w.join().unwrap();
        }
    });

    // Origin B: responds immediately.
    let (origin_b, server_b) = server(1, |_| {
        response(
            "200 OK",
            "Access-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\n",
            "fast-b",
        )
    });

    let mut rt = runtime(&origin_b);
    eval(
        &mut rt,
        &format!(
            r#"
        var aDone = 0, bResult = '';
        for (var i = 0; i < 7; i++) {{
            fetch('{origin_a}/slow/' + i).then(r => r.text()).then(() => {{ aDone++; }});
        }}
        fetch('{origin_b}/fast').then(r => r.text()).then(t => {{ bResult = t; }});
    "#
        ),
    );

    // Wait until all 6 slots on origin A are actively occupied on the server.
    six_in_flight_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("6 slow requests should be in flight on origin A");

    // Origin B MUST complete promptly while origin A's 6 slow requests are still blocked!
    let start = Instant::now();
    loop {
        rt.tick_timers_and_raf();
        if eval(&mut rt, "bResult") == "fast-b" {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "origin B was starved by 6 slow requests on origin A"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        eval(&mut rt, "aDone"),
        "0",
        "origin B finished while all slow origin A requests were still blocked"
    );
    // Per-origin limit of 6 must still cap origin A (7th request queued until a slot frees).
    assert!(
        max_active_a.load(Ordering::Acquire) <= 6,
        "origin A exceeded per-origin concurrency cap of 6 (saw {})",
        max_active_a.load(Ordering::Acquire)
    );

    // Release all 6 blocked requests on origin A.
    for _ in 0..6 {
        let _ = release_tx.send(());
    }
    wait(&mut rt);
    assert_eq!(eval(&mut rt, "aDone"), "7");
    server_a.join().unwrap();
    server_b.join().unwrap();
}
