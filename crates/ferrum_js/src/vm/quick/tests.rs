use super::*;
use ferrum_html::parse_html;

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

fn definition(rt: &mut JsRuntime) -> Arc<FunctionAst> {
    let JsVal::Object(id) = rt.lookup_ident(rt.global_env, "subject").unwrap() else {
        panic!("expected a function")
    };
    let ObjectKind::Function(JsFunction::User { ast, .. }) = &rt.heap[id.0].kind else {
        panic!("expected a user function")
    };
    ast.clone()
}

fn execute(source: &str, script: &str, compiled: bool) -> (String, usize) {
    let mut rt = runtime();
    rt.eval_script(source).unwrap();
    let ast = definition(&mut rt);
    // Keep both sides deterministic, independently of compiler scheduling.
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    if compiled {
        ast.quick
            .code
            .set(Box::new(compile(&ast).expect(source)))
            .unwrap();
    }
    let value = rt.eval_script(script).unwrap();
    let left = rt.step_budget;
    (rt.val_to_string(&value), left)
}

#[test]
fn compiled_results_effects_and_step_counts_match() {
    for (definition, call, expected) in [
        (
            "function subject(a,b){var c=a+b,d=c>0?c:a;return c+d+b+a}",
            "[subject(2,3), subject(-5,1)].join()",
            "15,-13",
        ),
        (
            "function subject(a){var b;var a=a||1;return typeof b==='undefined'?a:0}",
            "[subject(2,4),subject()].join()",
            "2,1",
        ),
        (
            "var limit=1;function subject(o){return o.n > limit ? o.n : limit}",
            "var o={n:2},a=subject(o); limit=6; o.n=3; [a,subject(o)].join()",
            "2,6",
        ),
        (
            "function subject(){return {}}",
            "var a=subject();a.k=1;[a===subject(),typeof subject().k].join()",
            "false,undefined",
        ),
        (
            "var hits=0;function subject(o){return o && o.x}",
            "var o={get x(){hits++;return hits}}; [subject(null), subject(o),subject(o),hits].join()",
            ",1,2,2",
        ),
        (
            "function subject(a){return this.base+a}",
            "[subject.call({base:1}, 4), subject.call({base:8}, 4)].join()",
            "5,12",
        ),
        (
            "function subject(o,k,v){var old=o[k];o[k]=v;return old}",
            "var obj={a:3}; [subject(obj,'a',6),subject(obj,'a',9),obj.a].join()",
            "3,6,9",
        ),
        (
            "function subject(x){x=x+1;return x<2?x:subjectStep(x)} function subjectStep(x){return x*2}",
            "[subject(0),subject(1)].join()",
            "1,4",
        ),
        (
            "function subject(o,x){return o.read(x)}",
            "var a={get read(){return function(x){return this.base+x}},base:4};[subject(a,2),subject(a,3)].join()",
            "6,7",
        ),
        (
            "function subject(o,k,f){o[k]=f();return o.test}",
            r#"var trace=[], key={toString(){trace.push("key");return "test"}};
               [subject({},key,()=>{trace.push("rhs");return 4}),trace.join()].join()"#,
            "4,rhs,key",
        ),
        (
            "function subject(o){return o.missing(o.hit())}",
            "var hits=0, seen='';try{subject({hit(){hits++}})}catch(e){seen=e.name} [hits,seen].join()",
            "1,TypeError",
        ),
        (
            "function subject(o){return o.x+o.y}",
            r#"var n=0, o={get x(){n++;return subject({x:2,y:4})},y:5};
               var a=subject(o);[a,n].join()"#,
            "11,1",
        ),
    ] {
        let reference = execute(definition, call, false);
        assert_eq!(reference.0, expected, "{definition}");
        assert_eq!(execute(definition, call, true), reference, "{definition}");
    }
}

#[test]
fn unsupported_scopes_and_syntax_remain_interpreted() {
    for source in [
        "function subject(a=2){return a}",
        "function subject(a){return eval('a')}",
        "function subject(a){return arguments[0]}",
        "function subject(a){return ()=>a}",
        "function subject(a){return typeof unknownName}",
        "function subject(a){return a?.name}",
        "function subject(a){'use strict';return subject(a)}",
        "async function subject(a){return a}",
        "function* subject(a){return a}",
        "function subject(a){let b=0;return a+b}",
        "function subject(a,b){return a(...b)}",
        "function subject(a,b){return a**b}",
    ] {
        let mut rt = runtime();
        rt.eval_script(source).unwrap();
        assert!(compile(&definition(&mut rt)).is_none(), "{source}");
    }
}

#[test]
fn compiler_publishes_code_only_for_hot_functions() {
    let mut rt = runtime();
    rt.eval_script("function subject(o){return o.x}").unwrap();
    let ast = definition(&mut rt);
    for _ in 1..WARMUP {
        rt.eval_script("subject({x:1})").unwrap();
    }
    assert!(ast.quick.code.get().is_none());
    rt.eval_script("subject({x:2})").unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while ast.quick.code.get().is_none() && Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(ast.quick.code.get().is_some());
    rt.collect_garbage();
    let v = rt.eval_script("subject({x:33})").unwrap();
    assert!(matches!(v, JsVal::Number(33.)));
    assert!(ast.as_ref().clone().quick.code.get().is_none());
}

#[test]
fn per_call_temporaries_survive_reentry_but_not_gc() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        function factory(n) {
            return function (o) { var value = o.read(); return n + value };
        }
        var subject = factory(1), other = factory(100);
    "#,
    )
    .unwrap();
    let ast = definition(&mut rt);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    ast.quick
        .code
        .set(Box::new(compile(&ast).unwrap()))
        .unwrap();
    for _ in 0..3 {
        rt.collect_garbage();
        let v = rt
            .eval_script(
                r#"
            subject({ read() { return other({ read() { return 10 } }) } })
        "#,
            )
            .unwrap();
        assert!(matches!(v, JsVal::Number(111.)));
        assert!(rt.free_args.iter().all(Vec::is_empty));
    }
    let weak = Arc::downgrade(&ast);
    drop(ast);
    rt.eval_script("subject = other = factory = null").unwrap();
    rt.collect_garbage();
    assert!(weak.upgrade().is_none());
}

#[test]
fn compiled_function_stops_at_the_same_budget_as_the_interpreter() {
    let mut rt = runtime();
    rt.eval_script("function subject(a,b){var x=a+b;return x>1?x+b+a:0}")
        .unwrap();
    let ast = definition(&mut rt);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    let test = parse_script("subject(4,5)").unwrap();
    let run = |rt: &mut JsRuntime| {
        (1..28)
            .map(|limit| {
                let result = rt.eval_parsed(&test, limit);
                (result.is_err(), rt.step_budget)
            })
            .collect::<Vec<_>>()
    };
    let reference = run(&mut rt);
    assert!(reference.iter().any(|x| x.0));
    assert!(reference.iter().any(|x| !x.0));
    ast.quick
        .code
        .set(Box::new(compile(&ast).unwrap()))
        .unwrap();
    assert_eq!(reference, run(&mut rt));
}

#[test]
fn large_free_list_reuses_recent_bindings_with_a_bounded_capacity() {
    let mut rt = runtime();
    rt.call_depth = 1;
    let ids = (0..RETAINED_ENV_SLOTS + 20)
        .map(|_| {
            let id = rt.alloc_temp_env(Some(rt.global_env));
            rt.define_var(id, "name", JsVal::Number(1.), VarKind::Let);
            id
        })
        .collect::<Vec<_>>();
    for &id in &ids {
        rt.release_temp_env(id);
    }
    for (i, id) in ids.iter().enumerate() {
        let bindings = &rt.envs[id.0].bindings;
        assert!(bindings.is_empty());
        assert_eq!(bindings.capacity() > 0, i >= 20);
    }
    let next = rt.alloc_temp_env(Some(rt.global_env));
    assert_eq!(next, *ids.last().unwrap());
    assert!(rt.envs[next.0].bindings.capacity() > 0);
    rt.release_temp_env(next);
    rt.call_depth = 0;
}
