//! Database operations are driven by the same native task queue as a page.
//! Poll the result through the public JS API, including across GC checkpoints.
#[path = "common/storage.rs"]
mod storage;
use ferrum_js::{JsRuntime, StorageNamespace};
use ferrum_net::Url;
use std::time::{Duration, Instant};
use storage::{A, B, js, realm, until};

#[test]
fn factory_upgrade_inline_keys_promises_and_request_identity() {
    let p = StorageNamespace::default();
    let mut rt = realm(&p, A, A);
    js(
        &mut rt,
        r#"
        var db,opening=indexedDB.open("shop",3);
        log.push(opening instanceof IDBOpenDBRequest, opening instanceof IDBRequest, opening.readyState);
        try {opening.result} catch(e){log.push(e.name)}
        opening.onupgradeneeded=e=>{
            db=e.target.result;
            log.push(e instanceof IDBVersionChangeEvent,e.oldVersion,e.newVersion,opening.transaction.mode);
            let products=db.createObjectStore("products",{keyPath:"info.id",autoIncrement:true});
            log.push(db.objectStoreNames.contains("products"),opening.transaction.objectStore("products")===products);
            products.createIndex("name","name",{unique:true});
            products.add({name:"tea"}).onsuccess=e=>log.push("added "+e.target.result);
            opening.transaction.oncomplete=()=>log.push("upgraded")
        };
        opening.onsuccess=e=>{
            log.push(e.target.result===db,opening.transaction===null,db.name,db.version);
            const tx=db.transaction(["products"],"readwrite"),s=tx.objectStore("products");
            const r=s.index("name").get("tea");
            r.onsuccess=e=>{
                log.push(e.target===r,r.transaction===tx,r.result.info.id);
                Promise.resolve().then(()=>s.add({name:"rice"}).onsuccess=e=>log.push(e.target.result));
                setTimeout(()=>{try{s.get(1)}catch(e){log.push(e.name)};done=true},15)
            };
            tx.oncomplete=()=>log.push("committed")
        };
    "#,
    );
    until(&mut rt, "done && log.includes('committed')");
    assert_eq!(
        js(&mut rt, "log.join('|')"),
        "true|true|pending|InvalidStateError|true|0|3|versionchange|true|true|added 1|upgraded|true|true|shop|3|true|true|1|2|committed|TransactionInactiveError"
    );
}
#[test]
fn canceled_constraint_error_is_atomic_and_abort_rolls_back_the_generator() {
    let p = StorageNamespace::default();
    let mut rt = realm(&p, A, A);
    js(
        &mut rt,
        r#"
        const req=indexedDB.open("people");
        req.onupgradeneeded=()=>{
            const s=req.result.createObjectStore("people",{autoIncrement:true});
            s.createIndex("email","email",{unique:true});
            s.add({email:"first"});
            s.add({email:"second"});
        };
        req.onsuccess=()=>{
            let db=req.result;
            db.onerror=e=>log.push("db:"+e.defaultPrevented);
            let tx=db.transaction("people","readwrite");
            tx.onerror=e=>{log.push("tx:"+e.target.error.name);e.preventDefault()};
            let s=tx.objectStore("people");
            s.put({email:"second"},1).onerror=e=>log.push("req:"+e.cancelable);
            s.get(1).onsuccess=e=>log.push(e.target.result.email);
            s.add({email:"third"}).onsuccess=e=>{log.push(e.target.result);tx.abort()};
            tx.onabort=()=>{
                log.push(tx.error===null);
                let r=db.transaction("people","readwrite").objectStore("people").add({email:"fourth"});
                r.onsuccess=e=>{log.push(e.target.result);done=true}
            };
        };
    "#,
    );
    until(&mut rt, "done");
    assert_eq!(
        js(&mut rt, "log.join('|')"),
        "req:true|tx:ConstraintError|db:true|first|3|true|3"
    );
}

#[test]
fn cursor_continuation_live_index_and_clone_aliases() {
    let p = StorageNamespace::default();
    let mut rt = realm(&p, A, A);
    js(
        &mut rt,
        r#"
        let req=indexedDB.open("cursor");
        req.onupgradeneeded=()=>{
            const s=req.result.createObjectStore("s",{keyPath:"id"});
            s.createIndex("tags","tags",{multiEntry:true});
            s.createIndex("pair",["k","id"]);
            let sideEffects=0;
            let node={get k(){sideEffects++;return "a"},id:1,tags:["x","x","y"],b:new Uint8Array([9,7])};
            node.self=node;node.alias=node.b;
            s.add(node);
            node.b[0]=0;
            log.push(sideEffects);
            s.add({id:2,k:"a",tags:["x"]});
            s.add({id:3,k:"b",tags:["z"]});
        };
        req.onsuccess=()=>{
            const tx=req.result.transaction("s","readwrite"),s=tx.objectStore("s");
            const range=IDBKeyRange.bound(["a",0],["a",9]);
            s.index("pair").getAllKeys(range).onsuccess=e=>log.push(e.target.result.join(":"));
            const q=s.index("tags").openCursor();
            let cur;
            q.onsuccess=()=>{
                const c=q.result;
                if(!c){s.getAllKeys().onsuccess=e=>log.push(e.target.result.join(":"));return}
                if(!cur){
                    cur=c;
                    const v=c.value;
                    log.push(v.self===v,v.b===v.alias,v.b[0],c.request===q);
                }
                log.push(c.key+c.primaryKey);
                if(c.primaryKey===1) c.delete();
                if(c.primaryKey===2){const v=c.value;v.extra="saved";c.update(v)}
                c.continue();
                if(c!==cur||q.readyState!=="pending")log.push("bad request")
            };
            tx.oncomplete=()=>{done=true};
        };
    "#,
    );
    rt.collect_garbage();
    until(&mut rt, "done");
    assert_eq!(
        js(&mut rt, "log.join('|')"),
        "1|1:2|true|true|9|true|x1|x2|z3|2:3"
    );
}
#[test]
fn indexed_key_order_and_unforgeable_ranges() {
    let mut rt = realm(&StorageNamespace::default(), A, A);
    js(
        &mut rt,
        r#"
        const keys=[-Infinity,0,Infinity,new Date(0),'','\ud800','\udfff','\ue000',new Uint8Array([1]),[],[0],[0,1],['s']];
        for(let i=1;i<keys.length;i++)if(indexedDB.cmp(keys[i-1],keys[i])!==-1)throw "order "+i;
        const a=[];a.push(a);
        for(const x of [a,[,],undefined,null,NaN,new Date(NaN),{},true,42n]){
            try{indexedDB.cmp(x,0);throw "accepted invalid"}catch(e){if(e.name!=="DataError")throw e}
        }
        let arr=new Uint8Array([9,2,3,4]);
        const r=IDBKeyRange.only(arr.subarray(1,3));
        arr[1]=1;
        log.push(r.includes(new Uint8Array([2,3])),r.includes(arr),indexedDB.cmp(-0,0));
        try{IDBKeyRange.bound(3,3,true)}catch(e){log.push(e.name)}
        try{IDBKeyRange.prototype.includes.call({lower:1},1)}catch(e){log.push(e.name)}
    "#,
    );
    assert_eq!(
        js(&mut rt, "log.join()"),
        "true,false,0,DataError,TypeError"
    );
}

#[test]
fn cross_realm_versionchange_and_site_partition_are_preserved_after_restart() {
    let path = std::env::temp_dir().join(format!(
        "ferrum-idb-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let profile = StorageNamespace::default().with_indexed_db(path.clone());
    let mut a = realm(&profile, A, A);
    let mut b = realm(&profile, A, A);
    let mut embedded = realm(&profile, A, B);
    js(
        &mut a,
        r#"
        let db,r=indexedDB.open("stock");
        r.onupgradeneeded=()=>r.result.createObjectStore("items").put("first",1);
        r.onsuccess=()=>{
            db=r.result;
            db.onversionchange=ev=>log.push(ev.oldVersion+"->"+ev.newVersion);
            done=true;
        }
    "#,
    );
    until(&mut a, "done");
    js(
        &mut embedded,
        r#"indexedDB.databases().then(list=>{log.push(list.length);done=true})"#,
    );
    until(&mut embedded, "done");
    assert_eq!(js(&mut embedded, "log[0]"), "0");
    js(
        &mut b,
        r#"
        let db,r=indexedDB.open("stock",2);
        r.onblocked=()=>log.push("wait");
        r.onupgradeneeded=()=>r.transaction.objectStore("items").put("second",2);
        r.onsuccess=()=>{db=r.result;done=true}
    "#,
    );
    b.tick_timers_and_raf();
    until(&mut a, "log.length>0");
    until(&mut b, "log.length>0");
    assert_eq!(js(&mut a, "log.join()"), "1->2");
    assert_eq!(js(&mut b, "log.join()"), "wait");
    js(&mut a, "db.close()");
    until(&mut b, "done");
    drop((a, b, embedded, profile));
    let restored = StorageNamespace::default().with_indexed_db(path.clone());
    let mut r = realm(&restored, A, A);
    js(
        &mut r,
        r#"
        const op=indexedDB.open("stock");
        op.onsuccess=()=>{
            const d=op.result;
            log.push(d.version);
            d.onclose=()=>log.push("closed");
            d.transaction("items").objectStore("items").getAll().onsuccess=e=>{
                log.push(e.target.result.join("+"));done=true;
            };
        }
    "#,
    );
    until(&mut r, "done");
    let scope = ferrum_net::SiteDataScope::site(&Url::parse(A).unwrap()).unwrap();
    assert!(restored.indexed_bytes(&scope) > 0);
    assert!(restored.clear_persistent_scope(&scope));
    until(&mut r, "log.includes('closed')");
    assert_eq!(js(&mut r, "log.join('|')"), "2|first+second|closed");
    assert_eq!(restored.indexed_bytes(&scope), 0);
    drop((r, restored));
    std::fs::remove_file(path.join(".writer")).unwrap();
    std::fs::remove_dir(&path).unwrap();
}
#[test]
fn active_read_write_transactions_are_serialized_across_windows() {
    let p = StorageNamespace::default();
    let mut a = realm(&p, A, A);
    let mut b = realm(&p, A, A);
    let open = r#"
        let r=indexedDB.open('counter'),db;
        r.onupgradeneeded=()=>r.result.createObjectStore('s').put(0,1);
        r.onsuccess=()=>{db=r.result;done=true};
        function bump(){
            done=false;
            let t=db.transaction('s','readwrite');
            let s=t.objectStore('s');
            s.get(1).onsuccess=e=>{let n=e.target.result;log.push(n);s.put(n+1,1)};
            t.oncomplete=()=>done=true;
        }
    "#;
    for rt in [&mut a, &mut b] {
        js(rt, open);
        until(rt, "done");
    }
    js(&mut a, "bump()");
    js(&mut b, "bump()");
    until(&mut a, "done");
    until(&mut b, "done");
    js(&mut a, "bump()");
    until(&mut a, "done");
    assert_eq!(js(&mut a, "log.join()"), "0,2");
    assert_eq!(js(&mut b, "log.join()"), "1");
}

#[test]
fn unrelated_stores_can_finish_out_of_order_without_losing_writes() {
    let p = StorageNamespace::default();
    let mut rt = realm(&p, A, A);
    js(
        &mut rt,
        r#"
        const r=indexedDB.open("disjoint");
        r.onupgradeneeded=()=>{r.result.createObjectStore("a");r.result.createObjectStore("b")};
        r.onsuccess=()=>{
            const db=r.result;
            const one=db.transaction("a","readwrite");
            const two=db.transaction("b","readwrite");
            let second=false;
            const a=one.objectStore("a");
            a.put("first",1);
            function hold(){if(!second)a.get(1).onsuccess=hold}
            hold();
            two.objectStore("b").put("second",1);
            two.oncomplete=()=>{second=true;log.push("b")};
            one.oncomplete=()=>{
                log.push("a");
                const both=db.transaction(["a","b"]);
                for(const s of ["a","b"])both.objectStore(s).get(1).onsuccess=e=>log.push(e.target.result);
                both.oncomplete=()=>done=true;
            }
        }
    "#,
    );
    until(&mut rt, "done");
    assert_eq!(js(&mut rt, "log.join()"), "b,a,first,second");
}

#[test]
fn dedicated_worker_and_document_share_the_same_partition_only() {
    let p = StorageNamespace::default();
    let mut r = realm(&p, A, B);
    js(
        &mut r,
        r#"
    const src=new Blob([`const r=indexedDB.open("byWorker");
        r.onupgradeneeded=()=>r.result.createObjectStore("buffer").put([10,20,30],0);
        r.onsuccess=()=>{r.result.close();postMessage("saved");close()}`],{type:'text/javascript'});
    const worker=new Worker(URL.createObjectURL(src));
    worker.onerror=e=>log.push(e.message);
    worker.onmessage=e=>{
        log.push(e.data);
        const open=indexedDB.open("byWorker");
        open.onupgradeneeded=()=>log.push("missing");
        open.onsuccess=()=>{
            const req=open.result.transaction("buffer").objectStore("buffer").get(0);
            req.onsuccess=()=>{log.push(req.result.join(":"));open.result.close();done=true};
        }
    };
    "#,
    );
    until(&mut r, "done");
    assert_eq!(js(&mut r, "log.join('|')"), "saved|10:20:30");
    let mut top = realm(&p, A, A);
    js(
        &mut top,
        "indexedDB.databases().then(list=>{log.push(list.length);done=true})",
    );
    until(&mut top, "done");
    assert_eq!(js(&mut top, "log[0]"), "0");
}

#[test]
fn branded_interfaces_and_callbacks_survive_garbage_collection() {
    let p = StorageNamespace::default();
    let mut rt = realm(&p, A, A);
    js(
        &mut rt,
        r#"
    const desc=Object.getOwnPropertyDescriptor(IDBRequest.prototype,"onsuccess");
    const r=indexedDB.open("test");
    let ev=new IDBVersionChangeEvent("versionchange",{oldVersion:1,newVersion:2});
    log.push(Object.hasOwn(ev,"oldVersion"),ev.oldVersion,ev.newVersion,desc.enumerable);
    try{indexedDB.cmp.call(null,{},[])}catch(e){log.push(e.name)}
    try{desc.get.call({})}catch(e){log.push(e.name)}
    r.onsuccess=()=>{log.push("ok");r.result.close();done=true};
    log.push(Object.hasOwn(r,"onsuccess"),typeof r.onsuccess);
    "#,
    );
    rt.collect_garbage();
    until(&mut rt, "done");
    assert_eq!(
        js(&mut rt, "log.join('|')"),
        "false|1|2|true|TypeError|TypeError|false|function|ok"
    );
}

#[test]
fn serializable_dom_values_restore_prototypes_and_share_only_cloned_bytes() {
    let p = StorageNamespace::default();
    let mut rt = realm(&p, A, A);
    js(
        &mut rt,
        r#"
    const f=document.createElement("input");
    log.push(f.files===null);
    f.type="file";
    log.push(f.files===f.files,f.files instanceof FileList,f.files.item(0)===null);
    const img=new ImageData(3,2);img.data[5]=185;
    const o={image:img,view:img.data,files:f.files,rect:new DOMRect(4,5,6,7),
             pt:new DOMPointReadOnly(-10,8,3,1),m:new DOMMatrix([1,2,3,4,5,6])};
    const r=indexedDB.open("draw");
    r.onupgradeneeded=()=>{
        const s=r.result.createObjectStore("values");
        try{s.put(new Event("focus"),2)}catch(e){log.push(e.name)}
        s.put(o,1);img.data[5]=6;
    };
    r.onsuccess=()=>{
        const read=r.result.transaction("values").objectStore("values").get(1);
        read.onsuccess=()=>{
            const c=read.result;
            log.push(c.image instanceof ImageData,c.image.data===c.view,c.view[5],
                c.files instanceof FileList,c.files.length,c.pt.z,c.pt instanceof DOMPointReadOnly,
                c.rect.right,c.m instanceof DOMMatrix,c.m.m42);
            done=true;r.result.close()
        }
    };
    "#,
    );
    until(&mut rt, "done");
    assert_eq!(
        js(&mut rt, "log.join('|')"),
        "true|true|true|true|DataCloneError|true|true|185|true|0|3|true|10|true|6"
    );
}

#[test]
fn two_browser_processes_cannot_overwrite_a_new_revision() {
    use std::{fs, process::Command};
    const PEER: &str = "FERRUM_TEST_INDEXED_WRITER";
    fn wait_for(path: &std::path::Path) {
        let start = Instant::now();
        while !path.exists() {
            assert!(start.elapsed() < Duration::from_secs(12), "peer timeout");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn open(path: &std::path::Path) -> JsRuntime {
        let profile = StorageNamespace::default().with_indexed_db(path.to_owned());
        let mut r = realm(&profile, A, A);
        js(
            &mut r,
            r#"
            let db,op=indexedDB.open('orders');
            op.onupgradeneeded=()=>op.result.createObjectStore('items').add('old',1);
            op.onsuccess=()=>{db=op.result;done=true}
        "#,
        );
        until(&mut r, "done");
        r
    }
    fn record(rt: &mut JsRuntime, code: &str) -> String {
        js(
            rt,
            &format!(
                r#"done=false;let tx=db.transaction('items','readwrite');
            tx.oncomplete=()=>{{log.push('commit');done=true}};
            tx.onabort=()=>{{log.push('abort');done=true}};
            {code}"#
            ),
        );
        until(rt, "done");
        js(rt, "log[0]")
    }
    let temp = std::env::temp_dir();
    if let Ok(folder) = std::env::var(PEER) {
        assert!(
            folder.starts_with("ferrum-competition-")
                && folder
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        );
        let dir = temp.join(folder);
        let mut b = open(&dir);
        fs::write(dir.join("ready"), "").unwrap();
        wait_for(&dir.join("go"));
        let verdict = record(&mut b, "tx.objectStore('items').add('child',3)");
        fs::write(dir.join("verdict"), verdict).unwrap();
        return;
    }
    let folder = format!(
        "ferrum-competition-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = temp.join(&folder);
    let mut a = open(&dir);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "two_browser_processes_cannot_overwrite_a_new_revision",
        ])
        .env(PEER, folder)
        .spawn()
        .unwrap();
    wait_for(&dir.join("ready"));
    fs::write(dir.join("go"), "").unwrap();
    let parent = record(&mut a, "tx.objectStore('items').add('parent',2)");
    assert!(child.wait().unwrap().success());
    let peer = fs::read_to_string(dir.join("verdict")).unwrap();
    assert_eq!(
        [&parent, &peer]
            .iter()
            .filter(|v| v.as_str() == "commit")
            .count(),
        1
    );
    drop(a);
    let mut fresh = open(&dir);
    js(
        &mut fresh,
        "done=false;db.transaction('items').objectStore('items').getAll().onsuccess=e=>{log=e.target.result;done=true}",
    );
    until(&mut fresh, "done");
    let actual = js(&mut fresh, "log.join()");
    assert_eq!(
        actual,
        if parent == "commit" {
            "old,parent"
        } else {
            "old,child"
        }
    );
    drop(fresh);
    let profile = StorageNamespace::default().with_indexed_db(dir.clone());
    assert!(profile.clear_persistent_scope(&ferrum_net::SiteDataScope::all()));
    for f in ["ready", "go", "verdict", ".writer"] {
        fs::remove_file(dir.join(f)).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

#[test]
fn bucket_generations_partition_usage_persistence_and_expiry() {
    let dir = std::env::temp_dir().join(format!(
        "ferrum-bucket-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let profile = StorageNamespace::default().with_indexed_db(dir.clone());
    let mut r = realm(&profile, A, A);
    js(
        &mut r,
        r#"
        const m=navigator.storageBuckets;
        var bucket, db;
        (async()=>{
            bucket=await m.open("items",{quota:10240,durability:'strict'});
            let b=await m.open("items",{quota:30000});
            log.push(bucket.name,bucket.indexedDB===bucket.indexedDB,await b.durability(),
                (await b.estimate()).quota,await bucket.persisted());
            for(const name of ["", ".","-bad","UPPER","has/sep","a".repeat(65)])
                try{await m.open(name)}catch(e){log.push(e.name)}
            let create=b.indexedDB.open("db");
            create.onupgradeneeded=()=>create.result.createObjectStore('s').put("in bucket",0);
            create.onsuccess=async ()=>{
                db=create.result;
                log.push((await bucket.estimate()).usage>0, (await navigator.storage.estimate()).usage>0,
                    (await indexedDB.databases()).length,(await b.indexedDB.databases()).length);
                done=true;
            };
        })()
    "#,
    );
    until(&mut r, "done");
    assert_eq!(
        js(&mut r, "log.join()"),
        "items,true,strict,10240,false,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,true,true,0,1"
    );
    let mut embed = realm(&profile, A, B);
    js(
        &mut embed,
        "navigator.storageBuckets.keys().then(k=>{log=k;done=true})",
    );
    until(&mut embed, "done");
    assert_eq!(js(&mut embed, "log.length"), "0");
    drop((r, embed, profile));
    let profile = StorageNamespace::default().with_indexed_db(dir.clone());
    let mut r = realm(&profile, A, A);
    js(
        &mut r,
        r#"
        var m=navigator.storageBuckets;
        (async()=>{
            log.push((await m.keys()).join(","));
            const b=await m.open('items');
            log.push((await b.estimate()).quota, await b.durability());
            const open=b.indexedDB.open("db");
            open.onsuccess=()=>{
                let get=open.result.transaction("s").objectStore("s").get(0);
                get.onsuccess=async()=>{
                    log.push(get.result);
                    await m.delete("items");
                    const newer=await m.open("items");
                    log.push((await newer.indexedDB.databases()).length);
                    try{await b.estimate()}catch(e){log.push(e.name)}
                    const op=b.indexedDB.open('db');
                    op.onerror=async()=>{
                        log.push(op.error.name);
                        await newer.setExpires(Date.now()+80);
                        setTimeout(async()=>{log.push((await m.keys()).length);done=true},120);
                    };
                }
            };
        })();
    "#,
    );
    until(&mut r, "done");
    assert_eq!(
        js(&mut r, "log.join()"),
        "items,10240,strict,in bucket,0,UnknownError,UnknownError,0"
    );
    let scope = ferrum_net::SiteDataScope::site(&Url::parse(A).unwrap()).unwrap();
    assert_eq!(profile.indexed_bytes(&scope), 0);
    assert!(profile.clear_persistent_scope(&scope));
    drop((profile, r));
    std::fs::remove_file(dir.join(".writer")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn quota_failure_rolls_back_the_whole_database_transaction() {
    let p = StorageNamespace::default();
    let mut r = realm(&p, A, A);
    js(
        &mut r,
        r#"
        (async()=>{
            let opts={quota:2048};
            const b=await navigator.storageBuckets.open('quota',opts);
            const o=b.indexedDB.open('db');
            o.onupgradeneeded=()=>o.result.createObjectStore('s').put('keep',1);
            o.onsuccess=()=>{
                const tx=o.result.transaction('s','readwrite'),s=tx.objectStore('s');
                s.add(new Uint8Array(1300),2);
                s.add(new Uint8Array(1300),3);
                tx.onabort=()=>{
                    let e=tx.error;
                    log.push(e instanceof QuotaExceededError,e instanceof DOMException,
                        e instanceof Error,e.name,e.code,e.quota===null,e.requested===null);
                    o.result.transaction('s').objectStore('s').getAll().onsuccess=ev=>{
                        log.push(ev.target.result.join());done=true;
                    };
                };
            };
        })();
    "#,
    );
    until(&mut r, "done");
    assert_eq!(
        js(&mut r, "log.join()"),
        "true,true,true,QuotaExceededError,22,true,true,keep"
    );
    assert_eq!(
        js(
            &mut r,
            r#"
        let q=new QuotaExceededError("full",{quota:40,requested:60}),c=structuredClone(q);
        [c instanceof QuotaExceededError,c instanceof DOMException,c.name,c.code,c.message,c.quota,c.requested,
        new DOMException("","QuotaExceededError") instanceof QuotaExceededError].join()
    "#
        ),
        "true,true,QuotaExceededError,22,full,40,60,false"
    );
    assert_eq!(
        js(
            &mut r,
            r#"
       [NaN,Infinity,-1].map(quota=>{try{new QuotaExceededError("",{quota})}catch(e){return e.name}}).join()
    "#
        ),
        "TypeError,TypeError,RangeError"
    );
}
