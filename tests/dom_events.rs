//! Behavioral tests for events used by delegated UI handlers.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn page() -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html><div id='outer'><button type='button'>send</button></div>"),
        Url::parse("https://event.test/").unwrap(),
        HttpClient::new(),
    );
    rt.eval_script("var box=document.getElementById('outer'),b=box.firstChild,log='';")
        .unwrap();
    rt
}
fn eval(rt: &mut JsRuntime, s: &str) -> String {
    let v = rt.eval_script(s).unwrap();
    rt.val_to_string(&v)
}

#[test]
fn dispatch_path_phases_and_cleanup() {
    let mut rt = page();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let evt=new CustomEvent('change',{detail:7,bubbles:true,cancelable:true});
        addEventListener('change',e=>log+='W'+e.eventPhase,true);
        document.addEventListener('change',e=>log+='D'+e.eventPhase,true);
        box.addEventListener('change',e=>log+='P'+e.eventPhase,true);
        b.addEventListener('change',e=>{ log+='B'+e.eventPhase; e.preventDefault(); b.remove(); });
        b.addEventListener('change',function(e){
            if(this===e.currentTarget && e.target===b && e.composedPath()[1]===box)
                log+='C'+e.eventPhase+e.detail;
        },{capture:true});
        box.addEventListener('change',e=>log+='p'+e.eventPhase);
        document.addEventListener('change',e=>log+='d'+e.eventPhase);
        window.addEventListener('change',e=>log+='w'+e.eventPhase);
        let ok=b.dispatchEvent(evt);
        log+':'+ok+':'+evt.defaultPrevented+':'+evt.eventPhase+':'+evt.currentTarget+':'+evt.composedPath().length
    "#
        ),
        "W1D1P1C27B2p3d3w3:false:true:0:null:0"
    );
    assert_eq!(eval(&mut rt, "log='';b.dispatchEvent(evt);log"), "B2");
}

#[test]
fn once_removal_and_signal_survive_collection() {
    let mut rt = page();
    rt.eval_script(r#"
        var ctrl=new AbortController();
        b.addEventListener('go',function(){log+='A';b.dispatchEvent(new Event('go'))},{once:true});
        function finish(){log+='X'}
        b.addEventListener('go',function(){log+='B';b.removeEventListener('go',finish);ctrl.abort('done')});
        b.addEventListener('go',finish);
        b.addEventListener('go',()=>log+='!',{signal:ctrl.signal});
        ctrl.signal.addEventListener('abort',e=>log+='C');
    "#).unwrap();
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        b.dispatchEvent(new Event('go'));
        ctrl.abort('ignored');
        b.addEventListener('go',finish,{signal:ctrl.signal});
        b.dispatchEvent(new Event('go'));
        log+':'+ctrl.signal.reason
    "#
        ),
        "ABCBB:done"
    );
}

#[test]
fn passive_handlers_cancellation_and_nested_dispatch() {
    let mut rt = page();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let target=new EventTarget();
        let listener={handleEvent(e){log+='p'; e.preventDefault(); e.returnValue=false; }};
        target.addEventListener('test',listener,{passive:true});
        target.addEventListener('test',listener);
        target.addEventListener('test',e=>{
            try{target.dispatchEvent(e);}catch(err){log+=err.name;}
            e.stopImmediatePropagation();
        });
        target.addEventListener('test',()=>log+='bad');
        let evt=new Event('test',{cancelable:true});
        let ok=target.dispatchEvent(evt);
        log+':'+ok+':'+evt.returnValue
    "#
        ),
        "pInvalidStateError:true:true"
    );
}

#[test]
fn native_and_scripted_clicks_use_separate_trust_and_preserve_handler_order() {
    let mut rt = page();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        b.addEventListener('click',e=>log+='A');
        b.onclick=function(e){log+=String(e instanceof MouseEvent)+String(e.isTrusted);};
        b.addEventListener('click',e=>log+='B');
        b.click();
        log
    "#
        ),
        "AtruefalseB"
    );
    let node = rt.doc.get_elements_by_tag_name(rt.doc.root(), "button")[0];
    ferrum_js::dispatch_dom_event(
        &mut rt,
        Some(node),
        ferrum_js::DomEventInit {
            event_type: "click".into(),
            bubbles: true,
            cancelable: true,
            ..Default::default()
        },
    );
    assert_eq!(eval(&mut rt, "log"), "AtruefalseBAtruetrueB");
}

#[test]
fn abort_signal_combination_timeout_and_reason() {
    let mut rt = page();
    rt.eval_script(
        r#"
        var ctrl=new AbortController(), timeout=AbortSignal.timeout(0);
        var both=AbortSignal.any([ctrl.signal,timeout]);
        both.onabort=function(e){log+=e.target.reason.name;};
        ctrl.signal.onabort=function(){log+='!';};
    "#,
    )
    .unwrap();
    rt.collect_garbage();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        try { both.throwIfAborted(); } catch(err){log+=':'+err.name;}
        log+':'+ctrl.signal.aborted+':'+(both instanceof EventTarget)+':'+AbortSignal.abort().reason.name
    "#
        ),
        "TimeoutError:TimeoutError:false:true:AbortError"
    );
}

#[test]
fn legacy_event_initialization_and_prevent_default_handling() {
    let mut rt = page();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var evt=document.createEvent('CustomEvent');
        try{b.dispatchEvent(evt);}catch(e){log=e.name;}
        evt.initCustomEvent('go',true,false,'a');
        box.addEventListener('go',e=>{e.preventDefault();log+=e.detail;});
        b.dispatchEvent(evt);log+':'+evt.defaultPrevented
    "#
        ),
        "InvalidStateErrora:false"
    );
}

#[test]
fn inline_attribute_handler_cache_survives_gc_and_attribute_changes() {
    let mut rt = page();
    // The compiled handler is cached per node/attribute generation; repeated
    // dispatches reuse it, an attribute rewrite recompiles, and removal
    // stops the handler. Garbage collection in between must keep the cached
    // function and its scope chain alive.
    eval(
        &mut rt,
        "b.setAttribute('onclick', \"log+='a'+(this===b)+typeof document;\")",
    );
    assert_eq!(
        eval(&mut rt, "b.dispatchEvent(new Event('click')),log"),
        "atrueobject"
    );
    rt.collect_garbage();
    assert_eq!(
        eval(&mut rt, "b.dispatchEvent(new Event('click')),log"),
        "atrueobjectatrueobject"
    );
    eval(&mut rt, "b.setAttribute('onclick', \"log+='b';\")");
    assert_eq!(eval(&mut rt, "b.dispatchEvent(new Event('click')),log"), "atrueobjectatrueobjectb");
    eval(&mut rt, "b.removeAttribute('onclick');b.dispatchEvent(new Event('click'))");
    assert_eq!(eval(&mut rt, "log"), "atrueobjectatrueobjectb");
}
