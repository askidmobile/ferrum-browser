//! Observable order and reachability across asynchronous iteration.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{CspPolicy, HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, script: &str) -> String {
    let result = rt.eval_script(script).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&result)
}
fn log(rt: &mut JsRuntime) -> String {
    eval(rt, "log.join('/')")
}

#[test]
fn for_await_closes_on_break_and_preserves_the_body_error() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
    let log=[], release=Promise.withResolvers();
    function run(fail){
        let source = {
            [Symbol.asyncIterator](){return this},
            get next(){log.push('get');return function(){
                log.push(this===source?'next':'bad');
                return Promise.resolve({value:3});
            }},
            async return(){log.push('close'+arguments.length);await release.promise;log.push('closed');if(fail)throw 22;return {}}
        };
        return (async function(){
            for await (const x of source){
                log.push(x);
                if (fail) throw 11;
                break;
            }
            log.push('after');
        })();
    }
    run(false).then(()=>run(true)).catch(e=>log.push(e));
    "#,
    );
    assert_eq!(log(&mut rt), "get/next/3/close0");
    rt.collect_garbage();
    eval(&mut rt, "release.resolve()");
    assert_eq!(
        log(&mut rt),
        "get/next/3/close0/closed/after/get/next/3/close0/closed/11"
    );
}

#[test]
fn for_await_unwraps_sync_values_without_eagerly_consuming_the_source() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
    let log=[], gate=Promise.withResolvers();
    const src={n:0,[Symbol.iterator](){return this},
        get next(){log.push("capture");return function(){
            const i=++this.n;log.push("read"+i);
            return {value:i===1?gate.promise:Promise.reject(42)};
        }},
        return(){log.push("close");return {}}
    };
    (async()=>{for await(const v of src)log.push("value"+v)})().catch(e=>log.push(e));
    "#,
    );
    assert_eq!(log(&mut rt), "capture/read1");
    rt.collect_garbage();
    eval(&mut rt, "gate.resolve(10)");
    assert_eq!(log(&mut rt), "capture/read1/value10/read2/close/42");
}

#[test]
fn async_generator_requests_are_fifo_even_when_queued_before_first_yield() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
    let log=[], gate=Promise.withResolvers();
    async function* source(){
        try {
            const x=yield gate.promise;
            yield x.n;
        } finally { log.push("finally"); }
    }
    let iter=source();
    let requests=[iter.next(),iter.next({n:2}),iter.return(Promise.resolve(3)),iter.next()];
    Promise.all(requests).then(rows=>rows.forEach(x=>log.push(x.value+':'+x.done)),e=>log.push(e));
    iter=null;
    "#,
    );
    assert_eq!(log(&mut rt), "");
    rt.collect_garbage();
    eval(&mut rt, "gate.resolve(1)");
    assert_eq!(
        log(&mut rt),
        "finally/1:false/2:false/3:true/undefined:true"
    );
}

#[test]
fn delegation_forwards_sync_records_and_closes_missing_async_throw() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        let log=[];
        const step={done:false,get value(){throw 0}};
        const src={[Symbol.iterator](){return this},next(){return step}};
        let sync=(function*(){yield* src})();
        log.push(sync.next()===step);
        let asyncSource={
            [Symbol.asyncIterator](){return this},
            async next(){return {value:7}},
            async return(){await 0;log.push('return:'+arguments.length);return {}}
        };
        let it=(async function*(){yield* asyncSource})();
        it.next().then(r=>log.push(r.value));
        it.throw(42).catch(e=>log.push(e.name));
    "#,
    );
    assert_eq!(log(&mut rt), "true/7/return:0/TypeError");
}

#[test]
fn suspending_assignment_target_is_evaluated_before_pulling_the_element() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const log=[], dest={};
        const inner={ [Symbol.iterator](){return this},
            next(){log.push('read');return {value:6}},
            return(){log.push('inner');return {}}
        };
        function* outer(){try{yield inner;}finally{log.push('outer')}}
        function* work(){for ([dest[yield 'name']] of outer())log.push(dest.x);}
        const a=work();
        log.push(a.next().value);
        a.return();
        const b=work();
        log.push(b.next().value);
        b.next('x');
    "#,
    );
    assert_eq!(log(&mut rt), "name/inner/outer/name/read/inner/6/outer");
}

#[test]
fn nested_default_and_computed_key_resume_once_and_exclude_rest_keys() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        let log=[];
        const k=Symbol('k');
        async function go(){
            for await (let {[await Promise.resolve(k)]:[v=await 4], ...rest} of
                [{[k]:[],x:1},{[k]:[0],x:2}]){
                log.push(v,rest.x,k in rest);
            }
        }
        go().catch(e=>log.push(e.name));
    "#,
    );
    assert_eq!(log(&mut rt), "4/1/false/0/2/false");
}

#[test]
fn from_async_waits_for_each_map_and_keeps_awaited_state_reachable() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const log=[], gate=Promise.withResolvers();
        function C(len){log.push('len'+len)}
        Array.fromAsync.call(C,{
            length:2,0:Promise.resolve(4),get 1(){log.push("read");return 7}
        },async function(value,index){
            log.push(this.id+index);await gate.promise;return value*2;
        },{id:'m'}).then(v=>log.push(v instanceof C,v[0],v[1],v.length));
    "#,
    );
    assert_eq!(log(&mut rt), "len2/m0");
    rt.collect_garbage();
    eval(&mut rt, "gate.resolve(0)");
    assert_eq!(log(&mut rt), "len2/m0/read/m1/true/8/14/2");
}

#[test]
fn from_async_preserves_async_values_and_waits_for_an_abrupt_close() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const log=[], gate=Promise.withResolvers(), value=Promise.resolve(12);
        const src={
            [Symbol.asyncIterator](){return this},
            [Symbol.iterator](){throw 0},
            next(){log.push('next');return {value}},
            async return(){log.push('close');await gate.promise;throw 0}
        };
        Array.fromAsync(src,v=>{
            log.push(v===value);
            return Promise.reject({reason:'original'});
        }).catch(e=>log.push(e.reason));
    "#,
    );
    assert_eq!(log(&mut rt), "next/true/close");
    rt.collect_garbage();
    eval(&mut rt, "gate.resolve(0)");
    assert_eq!(log(&mut rt), "next/true/close/original");
}

#[test]
fn parameter_errors_reject_async_calls_and_dynamic_constructors_respect_csp() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const log=[];
        async function f(v=v){}
        f().catch(e=>log.push(e.name));
        log.push((function*(){}).constructor("yield 9")().next().value);
        log.push(Object.getPrototypeOf(async function*(){}).constructor.name);
    "#,
    );
    assert_eq!(log(&mut rt), "9/AsyncGeneratorFunction/ReferenceError");
    rt.csp = Some(CspPolicy::parse("script-src 'self'"));
    eval(
        &mut rt,
        r#"
        for (let f of [function(){},async function(){},function*(){},async function*(){}]){
            try { f.constructor("return 1"); }
            catch(e){ log.push(e.name); }
        }
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.slice(3).join('/')"),
        "EvalError/EvalError/EvalError/EvalError"
    );
}

#[test]
fn absent_optional_base_skips_awaited_keys_and_call_arguments() {
    let mut rt=runtime();
    eval(&mut rt,r#"
      const log=[];
      const check=async()=>{log.push("called");return "f"};
      async function task(){
          const nil=null;
          const obj={n:12,f(){return this.n}};
          log.push(String(nil?.value[await check()]));
          log.push(delete nil?.value[await check()]);
          log.push(String(nil?.[await check()]?.(await check())));
          log.push(obj?.[await check()]());
          log.push((obj?.f)?.());
          const bad={toString(){throw "conversion"}};
          try {`${bad}${await check()}`;} catch(e){log.push(e)}
      }
      task();
    "#);
    assert_eq!(log(&mut rt),"undefined/true/undefined/called/12/12/conversion");
}
