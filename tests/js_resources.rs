//! Resource acquisition, cleanup and exception ordering through the page VM.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}
fn run(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt
        .eval_script(script)
        .unwrap_or_else(|e| panic!("{e}\n{script}"));
    rt.val_to_string(&value)
}

#[test]
fn abrupt_exit_preserves_errors_and_disposes_each_acquired_method_once() {
    let mut rt = runtime();
    assert_eq!(
        run(
            &mut rt,
            r#"
        const log=[];
        const get=x=>({x,[Symbol.dispose](){log.push(this.x);throw x}});
        function f(){
           using outer=get(1), inner=get(2);
           outer[Symbol.dispose]=()=>{log.push(0)};
           throw 'original';
        }
        try {f()} catch(e){
            log.push(e instanceof SuppressedError,e.error,e.suppressed.error,
                e.suppressed.suppressed,Object.keys(e).length);
        }
        log.join(',')
    "#
        ),
        "2,1,true,1,2,original,0"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
       try {using x=get('first'),bad=42;}
       catch(e){log.push(e.error,e.suppressed instanceof TypeError)}
       log.slice(-3).join(',')
    "#
        ),
        "first,first,true"
    );
}

#[test]
fn async_fallback_ignores_thenables_and_delays_return_until_cleanup() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        var log=[],go;
        async function work() {
            using outer={[Symbol.dispose](){ log.push("outer"); }};
            await using inner={value:71,async [Symbol.asyncDispose](){
                log.push("start");
                await new Promise(r=>go=r);
                log.push(this.value);
            }};
            await using sync={[Symbol.dispose](){log.push("sync"); return {then(){log.push("wrong")}}}};
            return "value";
        }
        const task=work().then(v=>log.push(v));
    "#,
    );
    rt.collect_garbage();
    assert_eq!(run(&mut rt, "log.join('.')"), "sync.start");
    run(&mut rt, "go()");
    assert_eq!(run(&mut rt, "log.join('.')"), "sync.start.71.outer.value");
}

#[test]
fn lexical_disposal_precedes_iterator_close_and_survives_async_break() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        const log=[];
        function* values(){
            try { for(let id=0;id<3;id++) yield {id,async [Symbol.asyncDispose](){await 0;log.push("d"+id)}}; }
            finally {log.push("closed")}
        }
        (async()=>{
            loop: for(await using item of values()){
                log.push("b"+item.id);
                if(!item.id)continue loop;
                break;
            }
            log.push("done")
        })()
    "#,
    );
    assert_eq!(run(&mut rt, "log.join('.')"), "b0.d0.b1.d1.closed.done");
}

#[test]
fn generator_return_releases_a_suspended_scope_before_finally() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
        const log=[];
        function *gen(){
            try {
                using v={x:8,[Symbol.dispose](){log.push(this.x)}};
                yield 1;
            } finally {log.push("finally")}
        }
        const it=gen();
        it.next();
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        run(&mut rt, "log.push(it.return(4).value);log.join('.')"),
        "8.finally.4"
    );
}

#[test]
fn stack_move_and_disposal_keep_values_alive_without_public_slots() {
    let mut rt = runtime();
    run(
        &mut rt,
        r#"
      const log=[],stack=new AsyncDisposableStack();
      stack.use({code:31,[Symbol.asyncDispose](){log.push(this.code);throw 'last'}});
      stack.adopt({payload:17},v=>{log.push(v.payload);throw 'first'});
      const moved=stack.move();
      moved.defer(async()=>{await Promise.resolve();log.push('wait')});
    "#,
    );
    rt.collect_garbage();
    run(
        &mut rt,
        r#"
        moved.disposeAsync().catch(e=>log.push(e.error,e.suppressed));
        log.push(stack.disposed,moved.disposed,Object.keys(moved).length);
    "#,
    );
    assert_eq!(
        run(&mut rt, "log.join('.')"),
        "true.true.0.wait.17.31.last.first"
    );
}
