//! End-to-end virtual file operations through the storage coordinator.
#[path = "common/storage.rs"]
mod storage;
use ferrum_js::{JsRuntime, StorageNamespace, frames};
use ferrum_net::{SiteDataScope, Url};
use storage::{A, B, js, realm, until};

fn run(rt: &mut JsRuntime, body: &str) -> String {
    js(
        rt,
        &format!(
            "done=false;log=[];(async()=>{{ {body} }})().catch(e=>log.push('ERROR',e.name,e.message)).finally(()=>done=true)"
        ),
    );
    until(rt, "done");
    js(rt, "log.join('|')")
}
#[test]
fn directory_boundaries_names_and_cross_partition_handles() {
    let p = StorageNamespace::default();
    let mut a = realm(&p, A, A);
    let mut b = realm(&p, A, B);
    let mut other = realm(&p, B, B);
    let mut same = realm(&p, A, A);
    assert_eq!(
        run(
            &mut a,
            r#"
        const d=await navigator.storage.getDirectory();
        for(let name of ["",".","..","dir/file","dir\\file","name\0end"]){
            try{await d.getFileHandle(name,{create:true})}catch(e){log.push(e.name)}
        }
        for(let name of ["NUL","aux","a:b","чай ☀️.txt"]){
            let h=await d.getFileHandle(name,{create:true});log.push(h.name)
        }
        globalThis.h=await d.getFileHandle("чай ☀️.txt");
        let s=await h.createWritable();await s.write("готово");await s.close();
        const copy=structuredClone({h});log.push(await copy.h.isSameEntry(h));
    "#
        ),
        "TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|NUL|aux|a:b|чай ☀️.txt|true"
    );
    for target in [&mut b, &mut other, &mut same] {
        js(
            target,
            r#"
            addEventListener('messageerror',e=>{log.push(e.type,e.data===null);done=true});
            addEventListener('message',async e=>{
                log.push(e.data.name,await (await e.data.getFile()).text());done=true
            });
        "#,
        );
        js(&mut a, "window.postMessage(h,'*')");
        let m = a.frames.outbox.pop_front().unwrap();
        frames::deliver(target, frames::Endpoint::Parent, m);
        until(target, "done");
    }
    assert_eq!(js(&mut b, "log.join()"), "messageerror,true");
    assert_eq!(js(&mut other, "log.join()"), "messageerror,true");
    assert_eq!(js(&mut same, "log.join()"), "чай ☀️.txt,готово");
    assert_eq!(
        run(
            &mut b,
            "log.push((await Array.fromAsync((await navigator.storage.getDirectory()).values())).length)"
        ),
        "0"
    );
}

#[test]
fn readers_see_only_closed_writes_and_locks_are_released_on_exit_or_gc() {
    let p = StorageNamespace::default();
    let mut a = realm(&p, A, A);
    let mut b = realm(&p, A, A);
    let start = r#"globalThis.d=await navigator.storage.getDirectory();
    globalThis.file=await d.getFileHandle("f",{create:true});"#;
    assert_eq!(run(&mut a, start), "");
    assert_eq!(run(&mut b, start), "");
    assert_eq!(
        run(
            &mut a,
            r#"
        const init=await file.createWritable();await init.write("012345678");await init.close();
        globalThis.s=await file.createWritable({keepExistingData:true,mode:"exclusive"});
        await s.seek(2); await s.write(new Uint8Array([65,66]));
        await s.truncate(5);
    "#
        ),
        ""
    );
    let locked = r#"
        for(const f of [()=>file.createWritable(),()=>file.move("tmp"),()=>d.removeEntry("f")]){
            try{await f()}catch(e){log.push(e.name)}
        }
        log.push(await (await file.getFile()).text())
    "#;
    assert_eq!(
        run(&mut b, locked),
        "NoModificationAllowedError|NoModificationAllowedError|NoModificationAllowedError|012345678"
    );
    assert_eq!(run(&mut a, "await s.close()"), "");
    assert_eq!(
        run(
            &mut b,
            r#"
        const w=await file.createWritable();await w.write("discard");await w.abort();
        log.push(await (await file.getFile()).text());
        globalThis.open=await file.createWritable({mode:"exclusive"});
    "#
        ),
        "01AB4"
    );
    drop(b);
    assert_eq!(
        run(
            &mut a,
            "globalThis.s=await file.createWritable({mode:'exclusive'});s=null;"
        ),
        ""
    );
    a.collect_garbage();
    assert_eq!(
        run(
            &mut a,
            "const w = await file.createWritable({mode:'exclusive'});await w.abort();log.push(await (await file.getFile()).text());"
        ),
        "01AB4"
    );
}

#[test]
fn profile_restart_keeps_bytes_and_idb_handle_and_clear_revokes_pending_commit() {
    let path = std::env::temp_dir().join(format!(
        "ferrum-files-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&path).unwrap();
    let p = StorageNamespace::default().with_indexed_db(path.clone());
    let mut a = realm(&p, A, A);
    let init = r#"
        globalThis.db=await new Promise((ok,no)=>{
            let req=indexedDB.open("files");
            req.onupgradeneeded=()=>req.result.createObjectStore("handles");
            req.onsuccess=()=>ok(req.result);req.onerror=()=>no(req.error)
        })
    "#;
    assert_eq!(run(&mut a, init), "");
    assert_eq!(
        run(
            &mut a,
            r#"
        let d=await navigator.storage.getDirectory();
        const f=await d.getFileHandle("photo.bin",{create:true});
        const s=await f.createWritable();
        await s.write({type:"write",position:2,data:new Uint8Array([253,254,255])}); await s.close();
        await new Promise((ok,no)=>{
            let t=db.transaction("handles","readwrite");t.objectStore("handles").put(f,"file");
            t.oncomplete=ok;t.onabort=()=>no(t.error)
        });db.close()
    "#
        ),
        ""
    );
    drop((a, p));
    let p = StorageNamespace::default().with_indexed_db(path.clone());
    let mut a = realm(&p, A, A);
    let scope = SiteDataScope::site(&Url::parse(A).unwrap()).unwrap();
    let (db, cache, files) = p.storage_bytes(&scope);
    assert!(files > 0 && db > 0 && cache == 0);
    assert_eq!(run(&mut a, init), "");
    assert_eq!(
        run(
            &mut a,
            r#"
        const handle=await new Promise((ok,no)=>{
            const r=db.transaction("handles").objectStore("handles").get("file");
            r.onsuccess=()=>ok(r.result);r.onerror=()=>no(r.error)
        });
        log.push(handle.name,new Uint8Array(await (await handle.getFile()).arrayBuffer()).join());
        globalThis.s=await handle.createWritable();await s.write("stale");db.close()
    "#
        ),
        "photo.bin|0,0,253,254,255"
    );
    assert!(p.clear_persistent_scope(&scope));
    assert_eq!(
        run(&mut a, r#"try{await s.close()}catch(e){log.push(e.name)}"#),
        "InvalidStateError"
    );
    assert_eq!(p.storage_bytes(&scope), (0, 0, 0));
    drop((a, p));
    std::fs::remove_file(path.join(".writer")).unwrap();
    std::fs::remove_dir(path).unwrap();
}

#[test]
fn worker_sync_bytes_use_view_boundaries_and_exclusive_writer() {
    let p = StorageNamespace::default();
    let mut page = realm(&p, A, A);
    assert_eq!(
        run(
            &mut page,
            r#"
        const d=await navigator.storage.getDirectory();
        const f=await d.getFileHandle("source",{create:true});
        log.push(typeof f.createSyncAccessHandle);
        const src=new Blob([`onmessage=async e=>{
            try{
              const s=await e.data.createSyncAccessHandle();
              const n=s.write(new Uint8Array([1,2,3,4]),{at:1});s.truncate(8);
              const bytes=new Uint8Array(7).fill(255);
              const read=s.read(bytes.subarray(2,6),{at:2});s.flush();
              const size=s.getSize();s.close();
              let status;try{s.getSize()}catch(e){status=e.name}
              postMessage([n,read,size,bytes.join(),status].join("|"))
            }catch(e){postMessage(e.name+":"+e.message)}close()
        }`],{type:"text/javascript"});
        const worker=new Worker(URL.createObjectURL(src));
        const reply=new Promise((ok,no)=>{worker.onmessage=e=>ok(e.data);worker.onerror=no});
        worker.postMessage(f);
        log.push(await reply, new Uint8Array(await (await f.getFile()).arrayBuffer()).join());
    "#
        ),
        "undefined|4|4|8|255,255,2,3,4,0,255|InvalidStateError|0,1,2,3,4,0,0,0"
    );
}
#[test]
fn changes_cross_windows_but_not_sites_and_aborted_writes_stay_private() {
    let profile = StorageNamespace::default();
    let mut observer = realm(&profile, A, A);
    let mut writer = realm(&profile, A, A);
    let mut third = realm(&profile, A, B);
    assert_eq!(
        run(
            &mut observer,
            r#"
        const root=await navigator.storage.getDirectory();
        globalThis.watch=new FileSystemObserver(records=>{for(let r of records)log.push(r.type+" "+r.relativePathComponents.join("/"))});
        await watch.observe(root,{recursive:true})
    "#
        ),
        ""
    );
    observer.collect_garbage();
    let change = r#"
        const d=await navigator.storage.getDirectory();
        const f=await d.getFileHandle("asset",{create:true});
        const a=await f.createWritable();await a.write("lost");await a.abort();
        const b=await f.createWritable();await b.write("first");await b.close();
        await f.move("archive");await f.remove();
    "#;
    assert_eq!(run(&mut third, change), "");
    assert_eq!(run(&mut writer, change), "");
    until(&mut observer, "log.length>=4");
    assert_eq!(
        js(&mut observer, "watch.disconnect();log.join('|')"),
        "appeared asset|modified asset|moved archive|disappeared archive"
    );
}
