//! Promise jobs, host callbacks, custom constructors and late completion.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let value = rt.eval_script(code).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&value)
}

#[test]
fn resolving_functions_share_a_latch_and_then_is_observed_as_a_job() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const log=[], pair=Promise.withResolvers();
        const thenable = {
            get then(){
                log.push("getter");
                pair.reject(0);
                return function(resolve,reject){log.push("job");resolve(42);reject(23);throw 99;};
            }
        };
        pair.promise.then(answer=>log.push(answer),e=>log.push("rejected"));
        pair.resolve(thenable);
        pair.resolve(7);
        queueMicrotask(function(){log.push("queue:"+arguments.length)});
        log.push("end");
    "#,
    );
    assert_eq!(eval(&mut rt, "log.join('/')"), "getter/end/job/queue:0/42");
    eval(
        &mut rt,
        r#"
        const cycle=Promise.withResolvers();
        cycle.promise.catch(e=>log.push(e.name));
        cycle.resolve(cycle.promise);
        Promise.try((n,m)=>{throw n*m},3,4).catch(e=>log.push(e));
    "#,
    );
    assert_eq!(eval(&mut rt, "log.slice(-2).join('/')"), "TypeError/12");
}

#[test]
fn then_uses_species_and_traces_external_resolvers() {
    let mut rt = runtime();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        let log=[];
        let gate=Promise.withResolvers();
        function Sink(executor){
            executor(value=>log.push(value),error=>log.push(error.message));
        }
        gate.promise.constructor={[Symbol.species]:Sink};
        let sink=gate.promise.then(value=>value+1);
        let bad=gate.promise.then(()=>{throw new Error('test')});
        sink instanceof Sink && bad instanceof Sink
    "#
        ),
        "true"
    );
    rt.collect_garbage();
    eval(&mut rt, "gate.resolve(41)");
    assert_eq!(eval(&mut rt, "log.join()"), "42,test");
    eval(
        &mut rt,
        r#"
        class P extends Promise {}
        const p=P.resolve(5), tail=p.finally(()=>log.push('finally'));
        log.push(p instanceof P,tail instanceof P,Promise.resolve(p)===p,P.resolve(p)===p);
        tail.then(x=>log.push(x));
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join()"),
        "42,test,true,true,false,true,finally,5"
    );
}

#[test]
fn aggregate_handles_reentrancy_iteration_order_and_abrupt_close() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        let log=[];
        class P extends Promise {
            static get resolve(){
                log.push('get');
                return function(v){
                    log.push(v);
                    if(v===3)throw 'stop';
                    return {then(ok,bad){ok(v);ok(0);bad(0)}};
                }
            }
        }
        function* items(){
            try{yield 1;yield 2;yield 3;yield 4}finally{log.push('closed')}
        }
        P.allSettled(items()).catch(reason=>log.push(reason));
        P.allSettled([10,20]).then(v=>log.push(v[0].value+v[1].value));
        Promise.any([Promise.reject("a"),Promise.reject("b")]).catch(e=>{
            log.push(e instanceof AggregateError,Object.keys(e).length,e.errors.join(''));
        });
    "#,
    );
    assert_eq!(
        eval(&mut rt, "log.join()"),
        "get,1,2,3,closed,get,10,20,stop,30,true,0,ab"
    );
}

#[test]
fn keyed_results_include_symbols_and_preserve_input_order() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        let log=[];
        const gate=Promise.withResolvers();
        let token=Symbol('status');
        const dict={a:gate.promise, b:Promise.resolve(2), ['__proto__']:3, [token]:4};
        Promise.allKeyed(dict).then(x=>{
            log.push(Object.getPrototypeOf(x)===null, Object.keys(x).join('-'), x.a+x.b+x.__proto__+x[token]);
        });
        gate.resolve(1);
    "#,
    );
    assert_eq!(eval(&mut rt, "log.join()"), "true,a-b-__proto__,10");
}

#[test]
fn try_preserves_promise_identity_and_calls_before_construction() {
    let mut rt = runtime();
    let actual = eval(
        &mut rt,
        r#"
        const log=[];
        class Child extends Promise {
            constructor(run) { log.push("new"); super(run) }
        }
        const existing=Child.resolve(7);
        const got=Child.try(()=>{log.push("run");return existing});
        log.push(got===existing);
        Child.try(()=>{log.push("throw");throw "oops"}).catch(e=>log.push(e));
        log.join();
    "#,
    );
    assert_eq!(actual, "new,run,true,throw,new,new");
    assert_eq!(eval(&mut rt, "log.pop()"), "oops");
}

#[test]
fn stack_retains_calls_but_no_values_and_can_be_overridden() {
    let mut rt = runtime();
    let results = eval(
        &mut rt,
        r#"
        function outer(){return inner('private argument')}
        function inner(arg){return new TypeError('bad value',{cause:undefined})}
        const e=outer(), trace=e.stack;
        let log=[
            Error.isError(e),Object.hasOwn(e,'cause'),trace.includes("TypeError: bad value"),
            trace.indexOf('at inner')>0,trace.indexOf('at outer')>trace.indexOf('at inner'),
            trace.includes('private argument'), Object.hasOwn(e,'stack')
        ];
        e.stack='edited'; log.push(e.stack); delete e.stack; log.push(e.stack===trace);
        Object.defineProperty(e,'message',{get(){throw 1}});
        log.push(e.stack.includes('at inner'));
        let set=Object.getOwnPropertyDescriptor(Error.prototype,'stack').set;
        set.call(new Proxy({},{
            getOwnPropertyDescriptor(){log.push('get')},
            defineProperty(t,k,d){log.push(d.value,d.enumerable);return true}
        }), 'test');
        log.join()
    "#,
    );
    assert_eq!(
        results,
        "true,true,true,true,true,false,false,edited,true,true,get,test,true"
    );
}
