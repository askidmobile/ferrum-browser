//! Cache API through the JS runtime, including persistent storage and
//! requests to an isolated loopback server.
#[path = "common/storage.rs"]
mod storage;
use ferrum_js::{JsRuntime, StorageNamespace};
use ferrum_net::{SiteDataScope, Url};
use storage::{A, B, js, realm, until};

fn run(rt: &mut JsRuntime, body: &str) -> String {
    js(
        rt,
        &format!(
            r#"done=false; log=[];
    (async()=>{{ {body} }})().catch(e=>log.push('ERROR',e.name,e.message)).finally(()=>done=true)"#
        ),
    );
    until(rt, "done");
    js(rt, "log.join('|')")
}
#[test]
fn caches_persist_across_restart_with_buckets_and_are_partitioned() {
    let path = std::env::temp_dir().join(format!(
        "ferrum-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&path).unwrap();
    let storage = StorageNamespace::default().with_indexed_db(path.clone());
    let scope = SiteDataScope::site(&Url::parse(A).unwrap()).unwrap();
    let mut page = realm(&storage, A, A);
    let result = run(
        &mut page,
        r#"
        const c=await caches.open("🔑");
        await c.put("/a", new Response("чай",{status:201,headers:{"X-Label":"42"}}));
        const group=await navigator.storageBuckets.open("drafts");
        const other=await group.caches.open("🔑");
        await other.put("/a", new Response(new Uint8Array([255,0,128])));
        log.push((await navigator.storage.estimate()).usage,(await indexedDB.databases()).length);
    "#,
    );
    let (db, api, files) = storage.storage_bytes(&scope);
    assert!(api > 0);
    assert_eq!(files, 0);
    assert_eq!(db, 0);
    assert_eq!(result, format!("{api}|0"));
    let mut frame = realm(&storage, A, B);
    assert_eq!(
        run(
            &mut frame,
            r#"
        log.push((await caches.keys()).length,(await navigator.storageBuckets.keys()).length);
    "#
        ),
        "0|0"
    );
    drop((page, frame, storage));
    let shared = StorageNamespace::default().with_indexed_db(path.clone());
    let mut page = realm(&shared, A, A);
    assert_eq!(shared.storage_bytes(&scope), (db, api, 0));
    assert_eq!(
        run(
            &mut page,
            r#"
        const names=await caches.keys(),r=await caches.match("/a");
        log.push(names.join(),r.status,r.headers.get("X-Label"),await r.text());
        const b=await navigator.storageBuckets.open("drafts");
        log.push(new Uint8Array(await (await b.caches.match("/a")).arrayBuffer()).join());
        await navigator.storageBuckets.delete("drafts");
        log.push(await (await caches.match("/a")).text());
    "#
        ),
        "🔑|201|42|чай|255,0,128|чай"
    );
    assert!(shared.storage_bytes(&scope).1 < api);
    assert!(shared.clear_persistent_scope(&scope));
    assert_eq!(
        run(&mut page, "log.push((await caches.keys()).length)"),
        "0"
    );
    drop((page, shared));
    let restored = StorageNamespace::default().with_indexed_db(path.clone());
    assert_eq!(restored.storage_bytes(&scope), (0, 0, 0));
    drop(restored);
    std::fs::remove_file(path.join(".writer")).unwrap();
    std::fs::remove_dir(path).unwrap();
}

#[test]
fn matching_uses_vary_and_copies_the_body_without_author_getters() {
    let mut page = realm(&StorageNamespace::default(), A, A);
    assert_eq!(
        run(
            &mut page,
            r#"
        const c=await caches.open("offline");
        for (let lang of ["ru","en"]){
            const r=new Response(lang,{headers:{"Vary":"X-Lang"}});
            Object.defineProperty(r,"status",{get(){throw Error("author getter")}});
            await c.put(new Request("/plate?q=1#"+lang,{headers:{"x-lang":lang}}),r);
            log.push(r.bodyUsed);
        }
        const q=new Request("/plate?q=2",{headers:{"X-Lang":"en"}});
        log.push(await c.match(q)===undefined);
        const r=await c.match(q,{ignoreSearch:true});
        try{r.headers.set("a","b")}catch(e){log.push(e.name)}
        log.push(await r.text(),await (await c.match(q,{ignoreSearch:true})).text());
        log.push((await c.matchAll("/plate?q=1",{ignoreVary:true})).length);
        const req=new Request("/plate?q=1",{method:"POST"});
        log.push(await c.delete(req),await c.delete(req,{ignoreMethod:true,ignoreVary:true}),(await c.keys()).length);
    "#
        ),
        "true|true|true|TypeError|en|en|2|false|true|0"
    )
}
#[test]
fn quota_failure_and_partial_or_used_responses_do_not_displace_valid_data() {
    let mut page = realm(&StorageNamespace::default(), A, A);
    assert_eq!(
        run(
            &mut page,
            r#"
        const b=await navigator.storageBuckets.open("test",{quota:4096});
        const c=await b.caches.open("named");
        await c.put("/text",new Response("old"));
        const r=new Response("value"); await r.text();
        const rs=[new Response("bad",{status:206}),new Response("bad",{headers:{Vary:"Accept, *"}}),r,new Response(new Uint8Array(5000))];
        for(let r of rs){
            try{await c.put("/text",r);log.push("bad")}catch(e){log.push(e.name)}
        }
        log.push(await (await c.match("/text")).text());
    "#
        ),
        "TypeError|TypeError|TypeError|QuotaExceededError|old"
    )
}

#[test]
fn detached_handles_span_realms_but_are_invalidated_by_profile_clear() {
    let profile = StorageNamespace::default();
    let mut a = realm(&profile, A, A);
    let mut b = realm(&profile, A, A);
    js(&mut a, "var first,second");
    js(&mut b, "var reader,next");
    assert_eq!(
        run(
            &mut a,
            r#"
        first=await caches.open("key"); second=await caches.open("key");
        await first.put("/foo",new Response("initial"));
    "#
        ),
        ""
    );
    assert_eq!(
        run(
            &mut b,
            r#"
        reader=await caches.open("key"); log.push(await caches.delete("key"));
        next=await caches.open("key"); await next.put("/foo",new Response("new"));
    "#
        ),
        "true"
    );
    js(&mut a, "first=null");
    a.collect_garbage();
    assert_eq!(
        run(
            &mut a,
            r#"
        log.push(await (await second.match("/foo")).text());
        await second.put("/foo",new Response("old"));
    "#
        ),
        "initial"
    );
    assert_eq!(
        run(
            &mut b,
            r#"
        log.push(await (await reader.match("/foo")).text(), await (await next.match("/foo")).text());
    "#
        ),
        "old|new"
    );
    let scope = SiteDataScope::site(&Url::parse(A).unwrap()).unwrap();
    assert!(profile.clear_persistent_scope(&scope));
    assert_eq!(
        run(
            &mut b,
            r#"
        for(let handle of [reader,next]){
            try{await handle.put("/foo",new Response("resurrected"))}catch(e){log.push(e.name)}
        }
        log.push(await caches.has("key"));
    "#
        ),
        "UnknownError|UnknownError|false"
    );
    assert_eq!(profile.storage_bytes(&scope), (0, 0, 0));
}
#[test]
fn dedicated_worker_caches_are_shared_with_creator_in_partition() {
    let p = StorageNamespace::default();
    let mut page = realm(&p, A, B);
    assert_eq!(
        run(
            &mut page,
            r#"
        // A blob: worker script URL cannot resolve a relative fetch URL.
        const body=new Blob(['(async()=>{let c=await caches.open("assets");await c.put(self.origin+"/post",new Response("hello"));postMessage("saved");close()})().catch(e=>postMessage(String(e)))'],{type:"text/javascript"});
        const worker=new Worker(URL.createObjectURL(body));
        log.push(await new Promise((res,rej)=>{worker.onmessage=e=>res(e.data);worker.onerror=e=>rej(e)}));
        log.push(await (await caches.match("/post")).text())
    "#
        ),
        "saved|hello"
    );
    let mut top = realm(&p, A, A);
    assert_eq!(run(&mut top, "log.push((await caches.keys()).length)"), "0");
}
#[test]
fn add_all_is_atomic_for_mixed_status_and_observes_reader_lock() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let mut received = 0;
        while received < 4 && start.elapsed() < std::time::Duration::from_secs(6) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                .unwrap();
            let mut line = Vec::new();
            for b in (&mut stream).bytes().take(8192) {
                line.push(b.unwrap());
                if line.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let status = if line.starts_with(b"GET /bad ") {
                "404 Not Found"
            } else {
                "200 OK"
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 2\r\nCache-Control: no-store\r\n\r\nOK"
            );
            received += 1;
        }
        received
    });
    let mut page = realm(&StorageNamespace::default(), &url, &url);
    assert_eq!(
        run(
            &mut page,
            r#"
        const c=await caches.open("docs");
        try{await c.addAll(["/first","/bad"])}catch(e){log.push(e.name)}
        log.push((await c.keys()).length);
        await c.addAll(["/hello","/world"]);
        log.push((await c.keys()).length,await (await c.match("/hello")).text());
        const r=new Response("x"); await c.put("/plain",r);log.push(r.bodyUsed,r.body.locked);
        try{r.body.getReader()}catch(e){log.push(e.name)}
    "#
        ),
        "TypeError|0|2|OK|true|true|TypeError"
    );
    assert_eq!(server.join().unwrap(), 4);
}
