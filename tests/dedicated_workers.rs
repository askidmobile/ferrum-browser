mod common;
use common::{response, server};
use ferrum_js::JsRuntime;
use ferrum_net::{CspPolicy, HttpClient, Url};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn runtime(base: &str) -> JsRuntime {
    JsRuntime::new(
        ferrum_html::parse_html("<body>"),
        Url::parse(&format!("{base}/page")).unwrap(),
        HttpClient::new(),
    )
}
fn run(rt: &mut JsRuntime, code: &str) -> String {
    let value = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("{e}: {:?}", rt.console));
    rt.val_to_string(&value)
}
fn wait(rt: &mut JsRuntime, expected: &str) {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        rt.tick_timers_and_raf();
        rt.collect_garbage();
        let result = run(rt, "result");
        if result == expected {
            break;
        }
        assert!(
            Instant::now() < until,
            "{result:?} != {expected:?}: {:?}",
            rt.console
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}
fn js(body: &str) -> String {
    response(
        "200 OK",
        "Content-Type: text/javascript; charset=utf-8\r\n",
        body,
    )
}
#[test]
fn blob_worker_has_its_own_global_and_clones_transfers_before_delivery() {
    let mut rt = runtime("https://workers.test");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var result="", marker=123;
        let url=URL.createObjectURL(new Blob([`
          self.onmessage = function(e) {
            let v=e.data;
            let a=[e instanceof MessageEvent, e.target===self, self===globalThis,
              self instanceof DedicatedWorkerGlobalScope, self instanceof WorkerGlobalScope,
              self.name, location.protocol, origin, typeof window, typeof document, typeof localStorage, typeof marker,
              typeof requestIdleCallback, typeof cancelIdleCallback, typeof IdleDeadline,
              v===v.loop, v.a.buffer===v.b, v.a[1]];
            v.a[1]=99;
            postMessage({a:a,b:v.b},{transfer:[v.b]});
            postMessage(v.b.byteLength);
            close();
          };
        `],{type:"application/javascript"}));
        let w=new Worker(url,{name:"compute"});
        URL.revokeObjectURL(url);
        w.onmessage=e=>{if(typeof e.data==="number")result+=","+e.data;
            else result=[e.target===w,e.data.a.join(","),new Uint8Array(e.data.b)[1]].join(",")};
        let a=Uint8Array.of(2,42,4), v={a:a,b:a.buffer};
        v.loop=v;
        w.postMessage(v,[a.buffer]);
        [a.byteLength,w instanceof Worker,w instanceof EventTarget,typeof Worker.prototype.terminate].join(",")
    "#
        ),
        "0,true,true,function"
    );
    wait(
        &mut rt,
        "true,true,true,true,true,true,compute,blob:,https://workers.test,undefined,undefined,undefined,undefined,undefined,undefined,undefined,true,true,42,99,0",
    );
}
#[test]
fn worker_loads_classic_imports_in_order_and_accepts_messages_during_startup() {
    let (base, srv) = server(3, |r| {
        if r.starts_with("GET /lib/entry.js ") {
            js(r#"
            importScripts("first.js","second.js");
            addEventListener('message',e=>setTimeout(()=>postMessage((e.data+base)*factor),1));
        "#)
        } else if r.starts_with("GET /lib/first.js ") {
            js("let base=4;")
        } else {
            assert!(r.starts_with("GET /lib/second.js "));
            js("const factor=base+1;")
        }
    });
    let mut rt = runtime(&base);
    run(
        &mut rt,
        r#"
        var result="";
        (function(){
            const w=new Worker("/lib/entry.js");
            w.addEventListener("message",e=>result=e.data);
            w.postMessage(5);
        })()
    "#,
    );
    wait(&mut rt, "45");
    srv.join().unwrap();
}
#[test]
fn module_graph_uses_worker_url_and_waits_for_top_level_await() {
    let (base, srv) = server(2, |r| {
        if r.starts_with("GET /work/entry.mjs ") {
            js(r#"
            import {answer} from "./value.mjs";
            await Promise.resolve();
            self.onmessage=e=> {
                try{importScripts()}catch(err){postMessage([answer+e.data,err.name,import.meta.url===location.href].join(':'))}
            }
        "#)
        } else {
            assert!(r.starts_with("GET /work/value.mjs "));
            js("export const answer=40;")
        }
    });
    let mut rt = runtime(&base);
    run(
        &mut rt,
        r#"
        var result="";
        let w=new Worker("/work/entry.mjs",{type:"module"});
        w.onmessage=e=>result=e.data;
        w.postMessage(2);
    "#,
    );
    wait(&mut rt, "42:TypeError:true");
    srv.join().unwrap();
}
#[test]
fn denies_foreign_origin_before_network_and_validates_redirects_and_mime() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let target = format!("http://{}/foreign.js", other.local_addr().unwrap());
    let location = target.clone();
    let (base, srv) = server(2, move |r| {
        if r.starts_with("GET /go ") {
            response("302 Found", &format!("Location: {location}\r\n"), "")
        } else {
            response(
                "200 OK",
                "Content-Type: text/plain\r\n",
                "postMessage('wrong')",
            )
        }
    });
    let mut rt = runtime(&base);
    assert_eq!(
        run(
            &mut rt,
            &format!(r#"try{{new Worker('{target}')}}catch(e){{e.name}}"#)
        ),
        "SecurityError"
    );
    run(
        &mut rt,
        r#"
        var result=0;
        for(let path of ["/go","/text"]) {
            let w=new Worker(path);
            w.onerror=e=>{result++;e.preventDefault()};
            w.onmessage=e=>result=-100;
        }
    "#,
    );
    wait(&mut rt, "2");
    srv.join().unwrap();
    assert!(matches!(other.accept(), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}
#[test]
fn worker_src_blocks_blob_and_uses_child_fallback_until_overridden() {
    let mut rt = runtime("https://workers.test");
    rt.csp = Some(CspPolicy::parse("child-src 'none'; script-src blob:"));
    run(
        &mut rt,
        r#"
        var result="";
        var url=URL.createObjectURL(new Blob(["postMessage('ok')"],{type:"text/javascript"}));
        function make(){let w=new Worker(url); w.onmessage=e=>result=e.data;
            w.onerror=e=>{e.preventDefault();result="blocked"};}
        make()
    "#,
    );
    wait(&mut rt, "blocked");
    rt.csp = Some(CspPolicy::parse(
        "worker-src blob:; child-src 'none'; script-src 'none'",
    ));
    run(&mut rt, "make()");
    wait(&mut rt, "ok");
}
#[test]
fn terminate_during_pending_fetch_discards_messages_without_blocking_owner() {
    let (entered, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let (base, srv) = server(1, move |_| {
        entered.send(()).unwrap();
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(4))
            .unwrap();
        js("postMessage('late')")
    });
    let mut rt = runtime(&base);
    run(
        &mut rt,
        "var result='',w=new Worker('/slow.js');w.onmessage=e=>result=e.data;",
    );
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(
        run(
            &mut rt,
            r#"
        let b=new ArrayBuffer(8), msg="";
        try{w.postMessage({b},[b,b])}catch(e){msg=e.name}
        w.terminate(); w.terminate();
        [msg,b.byteLength,2+2].join(':')
    "#
        ),
        "DataCloneError:8:4"
    );
    release.send(()).unwrap();
    srv.join().unwrap();
    for _ in 0..5 {
        rt.tick_timers_and_raf();
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(run(&mut rt, "result"), "");
}

fn isolated() -> JsRuntime {
    let mut http = HttpClient::new();
    http.embedder_policy = ferrum_net::EmbedderPolicy::RequireCorp;
    JsRuntime::new_document(
        ferrum_html::parse_html("<body>"),
        Url::parse("https://workers.test/app").unwrap(),
        http,
        true,
    )
}
#[test]
fn isolation_comes_from_the_embedder_and_shared_blocks_cannot_leave_the_cluster() {
    let mut page = runtime("https://workers.test");
    assert_eq!(
        run(
            &mut page,
            "[isSecureContext,crossOriginIsolated,typeof SharedArrayBuffer,typeof Atomics].join()"
        ),
        "true,false,undefined,object"
    );
    assert_eq!(
        run(
            &mut page,
            "crossOriginIsolated=true; typeof SharedArrayBuffer"
        ),
        "undefined"
    );
    let mut rt = isolated();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const b = new SharedArrayBuffer(8,{maxByteLength:32});
        const c=structuredClone(b),view=new Int32Array(c);
        new Uint8Array(b)[0]=42;
        b.grow(16);
        let statuses=[b!==c,c.byteLength,view.length,view[0]];
        for(const action of [()=>structuredClone(b,{transfer:[b]}),()=>new BroadcastChannel("channel").postMessage(b),
          ()=>history.pushState(b,""),()=>ArrayBuffer.prototype.slice.call(b,0),()=>b.grow(1)]){
          try{action();statuses.push("fail")}catch(e){statuses.push(e.name)}
        }
        statuses.join()
    "#
        ),
        "true,16,4,42,DataCloneError,DataCloneError,DataCloneError,TypeError,RangeError"
    );
}
#[test]
fn atomic_wait_async_wakes_in_fifo_order_and_timeouts_do_not_consume_notifications() {
    let mut rt = isolated();
    assert_eq!(
        run(
            &mut rt,
            r#"
        var result="", a=new Int32Array(new SharedArrayBuffer(16));
        let v=new Int32Array(a.buffer,4);
        let values=[];
        for(let i=0;i<3;i++){
            const item=Atomics.waitAsync(a,1,0);
            item.value.then(r=>result+=i+"-"+r+",");
        }
        const timer=Atomics.waitAsync(v,1,0,5);
        timer.value.then(r=>{result+=r;});
        let main;
        try{Atomics.wait(a,0,0)}catch(e){main=e.name}
        [Atomics.waitAsync(a,0,1).value,Atomics.waitAsync(a,1,0,0).value,
         Atomics.notify(v,0,1),Atomics.notify(a,1),main].join()
    "#
        ),
        "not-equal,timed-out,1,2,TypeError"
    );
    wait(&mut rt, "0-ok,1-ok,2-ok,timed-out");
    assert_eq!(run(&mut rt, "Atomics.notify(v,1)"), "0");
}
#[test]
fn dedicated_workers_increment_one_word_and_preserve_neighbouring_byte_updates() {
    let mut rt = isolated();
    run(
        &mut rt,
        r#"
        var result='',complete=0, a=new Int32Array(new SharedArrayBuffer(8));
        const url=URL.createObjectURL(new Blob([`
            onmessage=e=>{
                const b=e.data.buf,slot=e.data.slot;
                const counter=new Int32Array(b),bytes=new Uint8Array(b);
                for(let i=0;i<2500;i++){Atomics.add(counter,0,1);bytes[4+slot]=i;}
                postMessage(slot);close();
            }
        `],{type:'text/javascript'}));
        for(let i=0;i<4;i++) {
            let w=new Worker(url);
            w.onmessage=()=>{ if(++complete===4) result=[a[0],new Uint8Array(a.buffer,4).join()].join(':') };
            w.postMessage({slot:i,buf:a.buffer});
        }
    "#,
    );
    wait(&mut rt, "10000:195,195,195,195");
}
#[test]
fn blocking_worker_waits_while_owner_keeps_running() {
    let mut rt = isolated();
    run(
        &mut rt,
        r#"
        var result='', a=new Int32Array(new SharedArrayBuffer(8));
        let w=new Worker(URL.createObjectURL(new Blob([
            "self.onmessage=e=>{ postMessage('ready'); postMessage(Atomics.wait(e.data,1,0,4000));close() }"
        ],{type:"application/javascript"})));
        w.onmessage=e=>{
            if(e.data==='ready'){
                let id=setInterval(()=>{if(Atomics.notify(a,1,1)===1){clearInterval(id);result='awake:';}},2);
            }else{result+=e.data}
        };
        w.postMessage(a);
    "#,
    );
    wait(&mut rt, "awake:ok");
}

#[test]
fn shared_wasm_memory_and_module_synchronize_with_dedicated_worker() {
    let mut rt = isolated();
    // Module importing shared memory (flags=0x03, min=1, max=4) with:
    //   add(addr, val) -> old
    //   wait32(addr, expected, timeout_ns) -> status
    let wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x0E, 0x02,
        0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F,
        0x60, 0x03, 0x7F, 0x7F, 0x7E, 0x01, 0x7F,
        0x02, 0x0D, 0x01,
        0x03, b'e', b'n', b'v',
        0x03, b'm', b'e', b'm',
        0x02, 0x03, 0x01, 0x04,
        0x03, 0x03, 0x02, 0x00, 0x01,
        0x07, 0x10, 0x02,
        0x03, b'a', b'd', b'd', 0x00, 0x00,
        0x06, b'w', b'a', b'i', b't', b'3', b'2', 0x00, 0x01,
        0x0A, 0x19, 0x02,
        0x0A, 0x00, 0x20, 0x00, 0x20, 0x01, 0xFE, 0x1E, 0x02, 0x00, 0x0B,
        0x0C, 0x00, 0x20, 0x00, 0x20, 0x01, 0x20, 0x02, 0xFE, 0x01, 0x02, 0x00, 0x0B,
    ];
    let bytes_js = wasm
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join(",");
    run(
        &mut rt,
        &format!(
            r#"
        var result = '';
        var mem = new WebAssembly.Memory({{initial:1,maximum:4,shared:true}});
        var oldBuf = mem.buffer;
        var mod = new WebAssembly.Module(new Uint8Array([{bytes_js}]));
        var w = new Worker(URL.createObjectURL(new Blob([`
            self.onmessage = e => {{
                const {{ mem, mod }} = e.data;
                const inst = new WebAssembly.Instance(mod, {{ env: {{ mem }} }});
                for (let i = 0; i < 500; i++) inst.exports.add(0, 1);
                postMessage('waiting');
                const st = inst.exports.wait32(4, 0, 4000000000n);
                mem.grow(1);
                postMessage('done:' + st);
                close();
            }};
        `], {{ type: 'application/javascript' }})));
        w.onmessage = e => {{
            if (e.data === 'waiting') {{
                const view = new Int32Array(mem.buffer);
                const id = setInterval(() => {{
                    if (Atomics.notify(view, 1, 1) === 1) {{
                        clearInterval(id);
                    }}
                }}, 2);
            }} else {{
                const cur = new Int32Array(mem.buffer);
                result = [e.data, Atomics.load(cur, 0), oldBuf.byteLength, mem.buffer.byteLength].join('/');
            }}
        }};
        w.postMessage({{ mem, mod }});
    "#
        ),
    );
    wait(&mut rt, "done:0/500/65536/131072");
}

#[test]
fn shared_memory64_preserves_address_type_across_worker_postmessage() {
    let mut rt = isolated();
    let wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
        0x02, 0x09, 0x01, 0x01, b'e', 0x01, b'm', 0x02, 0x07, 0x01, 0x02,
    ];
    let bytes = wasm.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(",");
    run(
        &mut rt,
        &format!(
            r#"
        var result = "";
        const mem = new WebAssembly.Memory({{ address: 'i64', initial: 1n, maximum: 2n, shared: true }});
        const mod = new WebAssembly.Module(new Uint8Array([{bytes}]));
        const w = new Worker(URL.createObjectURL(new Blob([`
            onmessage = e => {{
                const {{ mem, mod }} = e.data;
                new WebAssembly.Instance(mod, {{ e: {{ m: mem }} }});
                const prev = mem.grow(1n);
                postMessage((typeof prev) + '/' + (prev === 1n) + '/' + mem.buffer.byteLength);
                close();
            }};
        `], {{ type: 'application/javascript' }})));
        w.onmessage = e => result = e.data;
        w.postMessage({{ mem, mod }});
    "#
        ),
    );
    wait(&mut rt, "bigint/true/131072");
}

#[test]
fn blob_worker_accepts_empty_mime_and_uses_worker_task_budget() {
    let mut rt = runtime("https://workers.test");
    run(
        &mut rt,
        r#"
        var result="";
        let url=URL.createObjectURL(new Blob([`
          onmessage=function(){
            Promise.resolve().then(function(){
              var x=0;
              for(var i=0;i<180000000;i++){x=(x+i*7)|0}
              return x;
            }).then(function(x){postMessage("done:"+(x!==0))});
          };
        `]));
        let w=new Worker(url);
        w.onmessage=e=>result=e.data;
        w.postMessage(1);
    "#,
    );
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        rt.tick_timers_and_raf();
        let value = run(&mut rt, "result");
        if value == "done:true" {
            break;
        }
        assert!(Instant::now() < until, "worker budget/MIME failure: {value:?} {:?}", rt.console);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn dedicated_worker_heap_is_included_in_owner_accounting() {
    let mut rt = runtime("https://workers.test");
    run(
        &mut rt,
        r#"
        var result="";
        let url=URL.createObjectURL(new Blob([`
          var keep=[];
          onmessage=function(){
            for(var i=0;i<4000;i++) keep.push({id:i, label:"item-"+i, pair:[i,i+1]});
            postMessage(keep.length);
          };
        `]));
        let w=new Worker(url);
        w.onmessage=e=>result=String(e.data);
        URL.revokeObjectURL(url);
        w.postMessage(1);
    "#,
    );
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        rt.tick_timers_and_raf();
        if run(&mut rt, "result") == "4000" {
            break;
        }
        assert!(
            Instant::now() < until,
            "worker did not finish its allocation script: {:?}",
            rt.console
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Workers publish heap totals on demand: each owner accounting read asks
    // for a refresh, and a worker scans at most once per 250 ms.
    let publish_until = Instant::now() + Duration::from_secs(3);
    let memory = loop {
        let memory = rt.heap_memory_stats();
        if memory.worker_objects >= 7000 {
            break memory;
        }
        assert!(
            Instant::now() < publish_until,
            "worker heap totals were not published: {memory:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
        rt.tick_timers_and_raf();
    };
    assert!(memory.worker_bytes >= 4000 * 112, "worker bytes: {}", memory.worker_bytes);
    assert!(memory.worker_bytes < 64 * 1024 * 1024, "worker bytes: {}", memory.worker_bytes);
    assert!(memory.total_bytes >= memory.worker_bytes);
    let (objects, bytes) = rt.approx_heap_stats();
    // Exact and panel reads are separate snapshots: the worker may publish a
    // fresh (possibly smaller after its own GC) snapshot between them and the
    // panel cache may still hold an older own-heap count. Compare only the
    // stable lower bound here instead of summing snapshots from two moments.
    assert!(
        objects as usize >= memory.live_objects,
        "panel objects must include the owner heap: {objects} < {}",
        memory.live_objects
    );
    // Exact and panel byte reads are separate snapshots too, so compare
    // components with >= rather than the combined totals for equality.
    assert!(
        bytes >= memory.own_bytes(),
        "panel bytes must include the owner heap: {bytes} < {}",
        memory.own_bytes()
    );
    assert!(
        bytes >= memory.worker_bytes,
        "panel bytes must include published worker heap: {bytes} < {}",
        memory.worker_bytes
    );
}
