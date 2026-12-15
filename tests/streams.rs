//! Observable stream lifetimes across VM turns, transfers and request bodies.
//! No third-party server, profile or network access is needed.
mod common;
#[path = "common/storage.rs"]
mod storage;
use ferrum_js::StorageNamespace;
use storage::{A, B, js, realm, until};

fn check(origin: &str, body: &str, expected: &str) {
    let mut rt = realm(&StorageNamespace::default(), origin, origin);
    js(
        &mut rt,
        &format!(
            r#"
        (async()=>{{ {body} }})().catch(e=>log.push('ERROR',String(e))).finally(()=>done=true)
    "#
        ),
    );
    rt.collect_garbage();
    until(&mut rt, "done");
    rt.collect_garbage();
    assert_eq!(js(&mut rt, "log.join('|')"), expected);
}

#[test]
fn iterable_transform_and_parallel_reads() {
    check(
        A,
        r#"
        const input=ReadableStream.from([Promise.resolve(2),3,4]);
        const transform=new TransformStream({
            async transform(n,c){await 0;c.enqueue(n*n)},
            flush(c){c.enqueue("end")}
        });
        const stream=input.pipeThrough(transform);
        let [a,b]=stream.tee();
        let left=[], right=[];
        await Promise.all([
            a.pipeTo(new WritableStream({write(n){left.push(n)}})),
            (async()=>{for await(const n of b)right.push(n)})()
        ]);
        log.push(left.join(),right.join(),input.locked,transform.writable.locked,stream.locked)
    "#,
        "4,9,16,end|4,9,16,end|false|false|true",
    )
}

#[test]
fn transferring_into_offset_multibyte_view_and_preserving_remainder() {
    check(
        B,
        r#"
        let source;
        const s=new ReadableStream({type:"bytes",start(c){source=c}});
        const reader=s.getReader({mode:"byob"});
        let buf=new Uint8Array(12);buf.fill(77);
        let first=reader.read(new Uint16Array(buf.buffer,2,4),{min:2});
        log.push(buf.byteLength);
        let a=source.byobRequest;
        a.view.set([1,2,3]);
        a.respond(3);
        let b=source.byobRequest;
        log.push(a.view,b.view.byteOffset,b.view.byteLength);
        b.view.set([4,5]);
        b.respond(2);
        let v=(await first).value;
        log.push(v.constructor.name,v.byteOffset,v.length,new Uint8Array(v.buffer).join());
        const last=await reader.read(new DataView(new ArrayBuffer(4),1,3));
        source.close();
        log.push(last.value.getUint8(0),last.value.byteLength,(await reader.read(new Uint8Array(1))).done)
    "#,
        "0||5|5|Uint16Array|2|2|77,77,1,2,3,4,5,77,77,77,77,77|5|1|true",
    )
}

#[test]
fn pipes_observe_backpressure_and_drain_before_cancel() {
    check(
        A,
        r#"
        let abort=new AbortController(), resume;
        const gate=new Promise(resolve=>resume=resolve);
        let next=0;
        const src=new ReadableStream({
            pull(c){c.enqueue(++next)},
            cancel(why){log.push("cancel "+why)}
        },{highWaterMark:0});
        const dest=new WritableStream({
            write(v){log.push(v);return gate},
            abort(why){log.push("abort "+why)}
        },{highWaterMark:2});
        const piping=src.pipeTo(dest,{signal:abort.signal});
        await new Promise(r=>setTimeout(r,8));
        log.push(next,src.locked,dest.locked);
        abort.abort("stop");
        resume();
        try{await piping}catch(reason){log.push(reason)}
        log.push(src.locked,dest.locked,next)
    "#,
        "1|2|true|true|2|abort stop|cancel stop|stop|false|false|2",
    )
}

#[test]
fn fetch_blob_and_clone_use_the_same_reader_rules() {
    let (base, handle) = common::server(1, |_| {
        common::response("200 OK", "Content-Type: text/plain\r\n", "a€z")
    });
    check(
        &base,
        r#"
        const response=await fetch('/demo');
        const copy=response.clone();
        const r=response.body.getReader({mode:"byob"});
        log.push(response.bodyUsed,response.body.locked);
        const result=await r.read(new Uint8Array(7),{min:3});
        log.push(result.value.join(),response.bodyUsed);
        r.releaseLock();
        try{await response.text()}catch(e){log.push(e.name)}
        const b=await copy.blob();
        const stream=b.stream(), reader=stream.getReader({mode:'byob'});
        log.push((await reader.read(new Uint8Array(2))).value.join());
        reader.releaseLock();
        log.push((await stream.getReader().read()).value.join(),await b.text());
    "#,
        "false|true|97,226,130,172,122|true|TypeError|97,226|130,172,122|a€z",
    );
    handle.join().unwrap()
}

#[test]
fn body_clones_decode_split_utf8_and_preserve_the_original_error() {
    check(
        A,
        r#"
        let source;
        const stream=new ReadableStream({start(c){source=c}});
        const first=new Response(stream);
        const second=first.clone();
        log.push(stream.locked,first.bodyUsed,second.bodyUsed);
        const text=first.text(), blob=second.blob();
        await new Promise(r=>setTimeout(r,5));
        source.enqueue(new Uint8Array([0xe2]));
        source.enqueue(new Uint8Array([0x82,0xac]));
        source.close();
        log.push(await text,await (await blob).text(),first.bodyUsed,second.bodyUsed);
        const token={};
        try{await new Response(new ReadableStream({pull(c){c.error(token)}})).bytes()}
        catch(e){log.push(e===token)}
        try{await new Response(ReadableStream.from([new Uint16Array(1)])).text()}
        catch(e){log.push(e.name)}
        try{new Response(stream)}catch(e){log.push(e.name)}
    "#,
        "true|false|false|€|€|true|true|true|TypeError|TypeError",
    )
}

#[test]
fn streamed_cache_put_is_atomic_even_if_the_last_chunk_fails() {
    check(
        B,
        r#"
        const cache=await caches.open("streaming");
        const key="/example";
        await cache.put(key,new Response("previous"));
        const feed=async function*(){
            yield new Uint8Array([97]);
            await 0;
            throw new Error("late")
        };
        try{await cache.put(key,new Response(ReadableStream.from(feed())))}
        catch(e){log.push(e.message)}
        log.push(await (await cache.match(key)).text());
        const response=new Response(ReadableStream.from([new Uint8Array([98]),new Uint8Array([99])]));
        await cache.put(key,response);
        log.push(response.bodyUsed,response.body.locked,await (await cache.match(key)).text())
    "#,
        "late|previous|true|true|bc",
    )
}

#[test]
fn stream_requests_require_half_duplex_and_abort_before_submission() {
    check(
        A,
        r#"
        const bytes=ReadableStream.from([new Uint8Array([97])]);
        const init={method:"POST",duplex:"half",body:bytes};
        for(const option of [{duplex:undefined},{duplex:"full"},{method:"GET"},{keepalive:true},{mode:"no-cors"}]){
            try{new Request("/stream",{...init,...option})}catch(e){log.push(e.name)}
        }
        const request=new Request("/stream",init);
        log.push(request.duplex,request.headers.has("content-type"),request.body===bytes,request.bodyUsed);
        const copy=new Request(request);
        log.push(request.bodyUsed,await copy.text());
        const c=new AbortController(),token={};
        const source=new ReadableStream({cancel(reason){log.push(reason===token)}});
        const result=fetch("/never",{...init,body:source,signal:c.signal});
        c.abort(token);
        try{await result}catch(e){log.push(e===token)}
    "#,
        "TypeError|TypeError|TypeError|TypeError|TypeError|half|false|true|false|true|a|true|true",
    )
}

#[test]
fn cache_modes_control_real_validation_headers_and_storage() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = AtomicUsize::new(0);
    let (base, thread) = common::server(4, move |req| {
        let nth = requests.fetch_add(1, Ordering::SeqCst);
        assert!(req.starts_with("GET /r HTTP/1.1"));
        let headers = "Cache-Control: max-age=600\r\nETag: \"v1\"\r\n";
        let req = req.to_ascii_lowercase();
        match nth {
            0 => common::response("200 OK", headers, "original"),
            1 => {
                assert!(req.contains("cache-control: max-age=0\r\n"));
                assert!(req.contains("if-none-match: \"v1\"\r\n"));
                common::response("304 Not Modified", "ETag: \"v1\"\r\n", "")
            }
            n => {
                assert!(req.contains("pragma: no-cache\r\n"));
                assert!(req.contains("cache-control: no-cache\r\n"));
                assert!(!req.contains("if-none-match:"));
                common::response(
                    "200 OK",
                    headers,
                    if n == 2 { "temporary" } else { "latest" },
                )
            }
        }
    });
    check(
        &base,
        r#"
        const load=async cache=>(await fetch("/r",{mode:"same-origin",cache})).text();
        try{await load("only-if-cached")}catch(e){log.push(e.name)}
        for(let mode of ["default","no-cache","no-store","force-cache","reload","only-if-cached"]){
            log.push(await load(mode))
        }
    "#,
        "TypeError|original|original|temporary|original|latest|latest",
    );
    thread.join().unwrap()
}
