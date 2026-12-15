//! Shared areas, per-tab sessions and independent JavaScript heaps.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, StorageNamespace};
use ferrum_net::{HttpClient, Url};

fn page(
    address: &str,
    profile: &StorageNamespace,
    session: &StorageNamespace,
    top: &str,
) -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<body>"),
        Url::parse(address).unwrap(),
        HttpClient::new(),
    );
    rt.connect_storage(profile, session, &Url::parse(top).unwrap());
    rt
}
fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let v = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("script failed {e:?}: {code}"));
    rt.val_to_string(&v)
}
const URL: &str = "https://shop.example.test/item?x=1#h";
const LISTEN: &str = r#"
var log=[];
window.addEventListener('storage',e=>{
 log.push([e instanceof StorageEvent,e.isTrusted,e.target===window,e.storageArea===localStorage,e.key,e.oldValue,e.newValue,e.url].join('|'))
})"#;

#[test]
fn local_storage_is_live_and_only_other_windows_receive_events() {
    let profile = StorageNamespace::default();
    let tab = StorageNamespace::default();
    let mut a = page(URL, &profile, &tab, URL);
    let mut b = page(
        "https://shop.example.test:443/cart",
        &profile,
        &Default::default(),
        URL,
    );
    eval(&mut a, LISTEN);
    eval(&mut b, LISTEN);
    eval(
        &mut a,
        "localStorage.x='1'; localStorage.x=1; sessionStorage.x='secret'",
    );
    assert_eq!(
        eval(
            &mut b,
            "[log.length,localStorage.x,sessionStorage.x].join()"
        ),
        "0,1,"
    );
    eval(
        &mut a,
        "localStorage.setItem('x','2');delete localStorage.x;localStorage.removeItem('x');localStorage.y=3;localStorage.clear();localStorage.clear()",
    );
    a.collect_garbage();
    b.collect_garbage();
    a.tick_timers_and_raf();
    b.tick_timers_and_raf();
    assert_eq!(eval(&mut a, "log.length"), "0");
    assert_eq!(
        eval(&mut b, "log.join(';')"),
        ["x||1", "x|1|2", "x|2|", "y||3", "||"]
            .map(|row| format!("true|true|true|true|{row}|{URL}"))
            .join(";")
    );
    eval(&mut b, "localStorage.b=42");
    eval(&mut a, "localStorage.a=10");
    assert_eq!(eval(&mut b, "localStorage.a+localStorage.b"), "1042");
    assert_eq!(profile.snapshot("https://shop.example.test").len(), 2);
}

#[test]
fn session_shares_with_sibling_frames_and_survives_navigation() {
    let profile = StorageNamespace::default();
    let tab = StorageNamespace::default();
    let mut a = page(URL, &profile, &tab, URL);
    let mut b = page(URL, &profile, &tab, URL);
    eval(&mut b, LISTEN);
    eval(&mut a, "sessionStorage.setItem('p','1')");
    b.tick_timers_and_raf();
    assert_eq!(
        eval(&mut b, "log.join()"),
        format!("true|true|true|false|p||1|{URL}")
    );
    drop(a);
    drop(b);
    let mut back = page(URL, &profile, &tab, URL);
    assert_eq!(eval(&mut back, "sessionStorage.p"), "1");
    let mut fresh = page(URL, &profile, &Default::default(), URL);
    assert_eq!(eval(&mut fresh, "sessionStorage.getItem('p')"), "null");
}

#[test]
fn other_ports_schemes_and_unrelated_embedders_are_isolated() {
    let profile = StorageNamespace::default();
    let tab = StorageNamespace::default();
    let mut a = page(URL, &profile, &tab, URL);
    eval(&mut a, "localStorage.id='one';sessionStorage.id='two'");
    for (address, top) in [
        ("http://shop.example.test", URL),
        ("https://shop.example.test:444", URL),
        ("https://api.example.test", URL),
        (URL, "https://unrelated.test"),
    ] {
        let mut b = page(address, &profile, &tab, top);
        assert_eq!(
            eval(&mut b, "localStorage.length+sessionStorage.length"),
            "0"
        );
    }
    let mut opaque = page("data:text/html,hello", &profile, &tab, URL);
    assert_eq!(
        eval(
            &mut opaque,
            "var e1,e2;try{window.localStorage}catch(e){e1=e.name}try{sessionStorage}catch(e){e2=e.name}[e1,e2].join()"
        ),
        "SecurityError,SecurityError"
    );
}

#[test]
fn quota_replacement_is_atomic_and_many_small_values_work() {
    let mut a = page(URL, &Default::default(), &Default::default(), URL);
    assert_eq!(
        eval(
            &mut a,
            "for(let i=0;i<2048;i++)localStorage.setItem(i,'x');localStorage.length"
        ),
        "2048"
    );
    a.set_global("large", JsVal::str("x".repeat(5 * 1024 * 1024 - 1)));
    assert_eq!(
        eval(
            &mut a,
            r#"
        localStorage.clear();localStorage.k=large;
        var error='';try{localStorage.k=large+'y'}catch(e){error=e.name+':'+e.code}
        [error,localStorage.k.length,localStorage.length].join()
    "#
        ),
        "QuotaExceededError:22,5242879,1"
    );
    assert_eq!(
        eval(
            &mut a,
            "localStorage.k='small';localStorage.ok=1;localStorage.length"
        ),
        "2"
    );
}

#[test]
fn concurrent_flush_keeps_later_updates_and_retries_failed_saves() {
    let profile = StorageNamespace::default();
    let mut a = page(URL, &profile, &Default::default(), URL);
    eval(&mut a, "localStorage.state='v1'");
    let mut on_disk = String::new();
    profile.flush(|view| {
        view.for_each(|_, _, value| on_disk = value.to_string());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut b = page(URL, &profile, &Default::default(), URL);
                eval(&mut b, "localStorage.state='v2'");
            });
        });
        true
    });
    assert_eq!(on_disk, "v1");
    assert!(profile.is_dirty());
    profile.flush(|_| false);
    assert!(profile.is_dirty());
    profile.flush(|view| {
        view.for_each(|_, _, value| on_disk = value.to_string());
        true
    });
    assert!(!profile.is_dirty());
    assert_eq!(on_disk, "v2");
}

#[test]
fn tab_threads_share_only_structured_messages_and_same_origin_storage() {
    let profile = StorageNamespace::default();
    let bus = ferrum_js::channels::Bus::default();
    let mut observer = page(URL, &profile, &Default::default(), URL);
    observer.connect_channels(&bus, URL);
    eval(
        &mut observer,
        r#"
        var changes=[],messages=[],ch=new BroadcastChannel('thread');
        window.onstorage=e=>changes.push([e.oldValue,e.newValue]);
        ch.onmessage=e=>{
            const d=e.data;
            messages.push([d.x===d, d.a[0],d.blob.size,d.t.charCodeAt(0),d.index,d.values[1],d.values.buffer.maxByteLength,e.origin].join('/'))
        }
    "#,
    );
    std::thread::scope(|scope| {
        for n in 0..2 {
            let bus = &bus;
            let profile = &profile;
            scope.spawn(move || {
                let mut sender = page(URL, profile, &Default::default(), URL);
                sender.connect_channels(bus, URL);
                eval(
                    &mut sender,
                    &format!(
                        r#"
                    for(let i=0;i<20;i++) localStorage.k="t{n}:"+i;
                    sessionStorage.k="private";
                    var ch=new BroadcastChannel("thread");
                    var msg={{a:new Uint8Array([{n}]),t:"\ud800",blob:new Blob(["abc"])}};
                    msg.index=9007199254740993n;
                    msg.values=new BigInt64Array(new ArrayBuffer(16,{{maxByteLength:48}}));
                    msg.values[1]=-msg.index;
                    msg.x=msg; ch.postMessage(msg); msg.a[0]=99; msg.values.buffer.resize(0)
                "#
                    ),
                );
                let mut other = page("https://other.test", profile, &Default::default(), URL);
                other.connect_channels(bus, URL);
                eval(
                    &mut other,
                    "new BroadcastChannel('thread').postMessage('wrong');localStorage.k='no'",
                );
            });
        }
    });
    observer.collect_garbage();
    observer.tick_timers_and_raf();
    assert_eq!(eval(&mut observer, "changes.length"), "40");
    assert_eq!(
        eval(
            &mut observer,
            "changes.every((v,i)=>v[0]===(i?changes[i-1][1]:null)) && changes[39][1]===localStorage.k"
        ),
        "true"
    );
    assert_eq!(eval(&mut observer, "sessionStorage.length"), "0");
    assert_eq!(
        eval(&mut observer, "messages.sort().join(',')"),
        "true/0/3/55296/9007199254740993/-9007199254740993/48/https://shop.example.test,true/1/3/55296/9007199254740993/-9007199254740993/48/https://shop.example.test"
    );
}

#[test]
fn renderer_changes_are_authoritative_ordered_and_partitioned() {
    use ferrum_js::StorageBroker;
    use ferrum_net::broker::Network;
    use ferrum_platform::ipc::{Peer, Service};
    use std::sync::{Arc, Mutex};
    let profile = StorageNamespace::default();
    let new_tab = || Arc::new(Mutex::new(StorageBroker::default()));
    let open = |tab: &Arc<Mutex<StorageBroker>>, page_url: &str, document: u64| {
        let area = tab.clone();
        let saved = profile.clone();
        let top = Url::parse(URL).unwrap();
        let net = Network::new(HttpClient::new(), 1, document, top.clone(), None);
        let peer = Peer::new(move |kind, msg| {
            assert_eq!(kind, Service::Storage);
            area.lock().unwrap().handle(&saved, &net, &msg)
        });
        let mut client = HttpClient::for_renderer(peer);
        client.set_document_id(document);
        let mut rt = JsRuntime::new(parse_html("<body>"), Url::parse(page_url).unwrap(), client);
        rt.connect_storage(&Default::default(), &Default::default(), &top);
        rt
    };
    let one = new_tab();
    let two = new_tab();
    let mut a = open(&one, URL, 1);
    let mut b = open(&two, URL, 1);
    let mut c = open(&one, URL, 1);
    eval(&mut b, LISTEN);
    eval(&mut c, LISTEN);
    eval(
        &mut a,
        "localStorage.value='первое';sessionStorage.value='личное';localStorage.value='второе'",
    );
    assert_eq!(
        profile
            .snapshot("https://shop.example.test")
            .get("value")
            .unwrap(),
        "второе"
    );
    b.tick_timers_and_raf();
    c.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut b,
            "[log.length,localStorage.value,sessionStorage.value].join()"
        ),
        "2,второе,"
    );
    assert_eq!(
        eval(
            &mut c,
            "[log.length,localStorage.value,sessionStorage.value].join()"
        ),
        "3,второе,личное"
    );
    eval(&mut b, "localStorage.flag=3");
    eval(&mut a, "localStorage.flag=4");
    assert_eq!(eval(&mut a, "localStorage.flag"), "4");
    b.tick_timers_and_raf();
    assert_eq!(
        eval(&mut b, "log[2]"),
        format!("true|true|true|true|flag|3|4|{URL}")
    );
    let mut other = open(&one, "https://unrelated.test/", 1);
    assert_eq!(eval(&mut other, "String(localStorage.length)"), "0");
    drop((a, c, other));
    one.lock().unwrap().navigate();
    let mut back = open(&one, URL, 2);
    assert_eq!(eval(&mut back, "sessionStorage.value"), "личное");
    assert_eq!(
        eval(
            &mut back,
            "var result='';try{localStorage.setItem('k','a'.repeat(5242880))}catch(e){result=e.name} result"
        ),
        "QuotaExceededError"
    );
    assert_eq!(eval(&mut back, "localStorage.length"), "2");
    eval(&mut b, "localStorage.clear()");
    back.tick_timers_and_raf();
    assert_eq!(eval(&mut back, "localStorage.length"), "0");
}

#[test]
fn brokered_broadcast_preserves_cycles_shared_views_and_origin_boundaries() {
    use ferrum_js::channels::{Bus, ChannelBroker};
    use ferrum_net::broker::Network;
    use ferrum_platform::ipc::{Peer, Service};
    use std::sync::Mutex;
    let bus = Bus::default();
    let page = |tab: u32, url: &str| {
        let top = Url::parse(url).unwrap();
        let network = Network::new(HttpClient::new(), tab, 1, top.clone(), None);
        let broker = Mutex::new(ChannelBroker::default());
        let registry = bus.clone();
        let mut client = HttpClient::for_renderer(Peer::new(move |kind, bytes| {
            assert_eq!(kind, Service::Channel);
            broker.lock().unwrap().handle(&registry, &network, &bytes)
        }));
        client.set_document_id(1);
        let mut rt = JsRuntime::new(parse_html("<body>"), top.clone(), client);
        rt.connect_channels(&Bus::default(), &top.origin());
        eval(
            &mut rt,
            r#"
            var events=[], ch=new BroadcastChannel("one");
            ch.onmessage=function(e){
                const a=e.data;
                events.push([e.origin,a===a.self,a.bytes.buffer===a.view.buffer,
                   a.view.getUint8(1),String(a.n),Object.is(a.z,-0),a.s.charCodeAt(0),a.m.get(a)].join('|'))
            }
        "#,
        );
        rt
    };
    let mut a = page(1, URL);
    let mut b = page(2, "https://shop.example.test/other");
    let mut c = page(3, "https://other.example.test/");
    eval(
        &mut a,
        r#"
        var bytes=new Uint8Array([1,2,3]);
        var v={bytes:bytes,view:new DataView(bytes.buffer),n:12345678901234567890n,z:-0,s:'\ud800',m:new Map()};
        v.self=v;v.m.set(v,'map');
        ch.postMessage(v);bytes[1]=9
    "#,
    );
    for host in [&mut a, &mut b, &mut c] {
        host.collect_garbage();
        host.tick_timers_and_raf();
    }
    assert_eq!(eval(&mut a, "events.length"), "0");
    assert_eq!(eval(&mut c, "events.length"), "0");
    assert_eq!(
        eval(&mut b, "events.join()"),
        "https://shop.example.test|true|true|2|12345678901234567890|true|55296|map"
    );
    eval(&mut a, "ch.postMessage(v)");
    eval(&mut b, "ch.close()");
    b.tick_timers_and_raf();
    assert_eq!(eval(&mut b, "events.length"), "1");
}

#[test]
fn clearing_a_top_level_site_refreshes_live_embeds_in_only_that_partition() {
    let profile = StorageNamespace::default();
    let session = StorageNamespace::default();
    let payment = "https://pay.example.net";
    let other = "https://other.test/";
    let mut a = page(payment, &profile, &session, URL);
    let mut b = page(payment, &profile, &session, other);
    let mut c = page(URL, &profile, &session, URL);
    for rt in [&mut a, &mut b, &mut c] {
        eval(rt, "localStorage.k='x';sessionStorage.keep='tab'");
    }
    let scope = ferrum_net::SiteDataScope::site(&Url::parse(URL).unwrap()).unwrap();
    assert_eq!(profile.scope_bytes(&scope), 4);
    profile.clear_persistent_scope(&scope);
    assert_eq!(profile.scope_bytes(&scope), 0);
    for rt in [&mut a, &mut c] {
        assert_eq!(
            eval(rt, "localStorage.length+' '+sessionStorage.keep"),
            "0 tab"
        );
    }
    assert_eq!(eval(&mut b, "localStorage.k"), "x");
    eval(&mut a, "localStorage.k='after'");
    assert_eq!(profile.scope_bytes(&scope), 6);
}

#[test]
fn named_storage_properties_preserve_prototypes_and_conversion_errors() {
    let mut rt = page(URL, &Default::default(), &Default::default(), URL);
    let result = eval(
        &mut rt,
        r#"
        const results=[];
        for(const area of [sessionStorage,localStorage]){
          const marker={}, bad={toString(){throw marker},valueOf(){throw marker}};
          area.setItem('value','saved');
          let caught=0;
          for(const fn of [
              ()=>area.setItem(bad,1),()=>area.setItem('value',bad),
              ()=>area.getItem(bad),()=>area.removeItem(bad),()=>area.key(bad),
              ()=>area.value=bad,()=>Object.defineProperty(area,'value',{value:bad})
          ])try{fn()}catch(e){if(e===marker)caught++}
          for(const fn of [()=>area.key(0n),()=>area.setItem('value',Symbol()),()=>area.getItem(Symbol())])
            try{fn()}catch(e){if(e instanceof TypeError)caught++}
          area.clear='stored';
          const hidden=delete area.clear;
          const getter=Object.getOwnPropertyDescriptor(Storage.prototype,'length').get;
          const n=getter.call(area);
          const reflected=Reflect.defineProperty(area,'next',{value:5});
          results.push([caught,n,area.value,hidden,typeof area.clear,area.getItem('clear'),
              Object.hasOwn(area,'clear'),reflected,typeof area.next,area.getItem('next'),
              Reflect.preventExtensions(area),Object.keys(area).sort().join('/')].join());
        }
        results.join('|')
    "#,
    );
    let expected = "10,2,saved,true,function,stored,false,true,string,5,false,next/value";
    assert_eq!(result, format!("{expected}|{expected}"));
}

#[test]
fn storage_events_preserve_utf16_and_reject_invalid_areas() {
    let profile = StorageNamespace::default();
    let mut sender = page(URL, &profile, &Default::default(), URL);
    let mut reader = page(URL, &profile, &Default::default(), URL);
    eval(
        &mut reader,
        r#"
        let events=[];
        addEventListener("storage",e=>{
            e.initStorageEvent("ignored");
            events.push(e);
        });
    "#,
    );
    eval(
        &mut sender,
        r#"
        localStorage["\ud800"]="\udfff";
        localStorage["\ufffd"]="plain";
        localStorage["\0u\0d800"]="literal";
        localStorage["@@iterator"]="normal";
        localStorage.setItem("\ud800","x\udc00");
    "#,
    );
    reader.tick_timers_and_raf();
    reader.collect_garbage();
    let result = eval(
        &mut reader,
        r#"
        const s=localStorage,e=events[4];
        const keys=Object.keys(s);
        let invalid=0;
        for(const fn of [
           ()=> StorageEvent.call({},'x'),
           ()=> new StorageEvent('x',{storageArea:{}}),
           ()=> new StorageEvent('x',{storageArea:new Proxy(s,{})}),
           ()=> new StorageEvent('x',{key:Symbol()}),
           ()=> StorageEvent.prototype.initStorageEvent.call(new Event("x"),'x'),
           ()=> Object.getOwnPropertyDescriptor(StorageEvent.prototype,"key").get.call({})
        ])try{fn()}catch(err){if(err instanceof TypeError)invalid++}
        let entries=[invalid,events.length,e.type,e.key==="\ud800",e.oldValue==="\udfff",e.newValue==="x\udc00",
              e.storageArea===s,e.isTrusted,Reflect.set(e,"key","changed"),s.length,
              s["\0u\0d800"],s["@@iterator"],s["\ufffd"],s.getItem("\ud800")==="x\udc00",
              keys.includes("\ud800"),keys.includes("\0u\0d800"),keys.includes("@@iterator")];
        e.initStorageEvent("updated",true,false,55,undefined,null,null,sessionStorage);
        entries.push(e.type,e.isTrusted,e.key==="55",e.oldValue===null,e.url==="null",e.storageArea===sessionStorage);
        entries.join()
    "#,
    );
    assert_eq!(
        result,
        concat!(
            "6,5,storage,true,true,true,true,true,false,4,literal,normal,plain,true,true,true,true,",
            "updated,false,true,true,true,true"
        )
    );
}
