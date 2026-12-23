use super::*;
use ferrum_html::parse_html;
mod access;
mod loops;
mod osr;

// The tier mode and the coverage switches are process-wide, so every test
// that reads or writes them serializes on this lock.
pub(super) static MODE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
fn try_catch_finally_and_computed_callees_match_the_interpreter() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (definition, call, expected) in [
        // A catch with a binding; the throw skips the rest of the body.
        (
            "function subject(){try{throw 'boom';return 'no'}catch(e){return 'c'+e}}",
            "[subject(), subject()].join()",
            "cboom,cboom",
        ),
        // finally on the normal path and on the throw path (via rethrow).
        (
            "var log='';function subject(x){try{try{if(x)throw 'e';log+='t'}finally{log+='f'}}catch(e){return log+'c'+e}return log+'n'}",
            "[subject(0),subject(1),log].join()",
            "tfn,tffce,tff",
        ),
        // A throw from the catch body runs the enclosing finally first.
        (
            "var log='';function subject(){try{try{throw 1}catch(e){log+='c';throw 2}}finally{log+='f'}}",
            "var out='';try{subject()}catch(e){out='x'+e+log}out",
            "x2cf",
        ),
        // An error inside finally replaces the pending one, as in the AST.
        (
            "function subject(){try{throw 1}finally{throw 2}}",
            "var r='';try{subject()}catch(e){r=String(e)}r",
            "2",
        ),
        // for-of inside try with a break crossing the handler.
        (
            "function subject(a){let s='';try{for(const x of a){s+=x;if(x===2)break}}catch(e){s+='x'}return s}",
            "[subject([1,2,3]),subject([1])].join()",
            "12,1",
        ),
        // continue crossing the handler inside a loop.
        (
            "function subject(){let s=0;for(let i=0;i<5;i++){try{if(i%2)continue;s+=i}catch(e){s+=100}}return s}",
            "[subject()]",
            "6",
        ),
        // Computed callee: receiver, arguments and result order.
        (
            "var seen=[];function subject(work,at){return work[at](7)}",
            "var ops=[function(a){seen.push('a'+a);return this.length},function(a){seen.push('b');return a*2}];             [subject(ops,0),subject(ops,1),seen.join()].join()",
            "2,14,a7,b",
        ),
        // A non-callable through the computed path keeps the AST message.
        (
            "function subject(o){try{o[0]()}catch(e){return e.message}}",
            "[subject({0:1})]",
            "<expr> is not a function",
        ),
        // var declarations inside try bodies hoist to the function scope.
        (
            "function subject(){try{var v=5}catch(e){}return v}",
            "[subject()]",
            "5",
        ),
        // The catch binding must not shadow an outer name inside the try
        // body.
        (
            "function subject(e){try{return e}catch(e){return 'caught'}}",
            "[subject(42)]",
            "42",
        ),
        // A tail call inside a try body stays inside the handler.
        (
            "'use strict';function fail(){throw 'x'}             function subject(){try{return fail()}catch(e){return 'c'+e}}",
            "[subject()]",
            "cx",
        ),
        // IteratorClose errors from a return inside for-of reach the catch.
        (
            "function subject(it){try{for(const x of it)return x}catch(e){return 'c'+e}}",
            "var it={[Symbol.iterator](){let n=0;return {next(){n+=1;return {value:n,done:n>2}},return(){throw 'cleanup'}}}};             [subject(it)]",
            "ccleanup",
        ),
        // try/finally without catch inside a loop stays bounded and correct.
        (
            "function subject(n){let c=0;while(n-->0){try{c+=1}finally{c+=10}}return c}",
            "[subject(3)]",
            "33",
        ),
        // Alternative breaks from one position: every break emits its own
        // pops and iterator closes, so the outer loop completes both runs.
        (
            "function subject(){let n=0;for(const x of [7,8]){for(const y of [2]){if(y===1)break;break}n++}return n}",
            "[subject()]",
            "2",
        ),
        // A labeled break out of two loops and a catch: the inner iterator
        // closes inside the outer try, whose catch sees the cleanup error.
        (
            "function subject(it){outer:for(let i=0;i<1;i++){try{for(const x of it){break outer}}catch(e){return 'caught:'+e}}return 'ok'}",
            "var it={[Symbol.iterator](){let n=0;return {next(){n+=1;return {value:n,done:n>2}},return(){throw 'clean'}}}};             [subject(it)]",
            "caught:clean",
        ),
        // try/catch/finally: the catch binding slot and the handler depth
        // stay balanced on both completion paths.
        (
            "function subject(){try{throw 1}catch(e){}finally{}}",
            "[subject()]",
            "",
        ),
        // The same shape in a loop: tracked entries must not accumulate and
        // stale pops must not leak across iterations.
        (
            "function subject(n){let r='';let c=0;while(c<n){try{throw c}catch(e){r+=e}finally{c+=1}}return r+':'+c}",
            "[subject(3)]",
            "012:3",
        ),
        // A return inside a for-of nested between two catches: the inner
        // catch is out of scope when the iterator closes, so the outer one
        // sees the cleanup error.
        (
            "function subject(it){try{for(const x of it){try{return x}catch(e){return 'wrong'}}}catch(e){return 'outer'+e}}",
            "var it={[Symbol.iterator](){let n=0;return {next(){n+=1;return {value:n,done:n>2}},return(){throw 'clean'}}}};             [subject(it)]",
            "outerclean",
        ),
        // A break inside a for-of wrapped by a try: the close runs inside
        // that try, so the cleanup error reaches its catch.
        (
            "function subject(it){try{for(const x of it){break}}catch(e){return 'caught:'+e}}",
            "var it={[Symbol.iterator](){let n=0;return {next(){n+=1;return {value:n,done:n>2}},return(){throw 'clean'}}}};             [subject(it)]",
            "caught:clean",
        ),
        // A break crossing a try inside the loop: the iterator close runs
        // outside that catch, so the cleanup error escapes the function.
        (
            "function subject(it){for(const x of it){try{break}catch(e){return 'wrong'}}return 'ok'}",
            "var it={[Symbol.iterator](){let n=0;return {next(){n+=1;return {value:n,done:n>2}},return(){throw 'clean'}}}};             try{subject(it)}catch(e){'thrown:'+e}",
            "thrown:clean",
        ),
    ] {
        let reference = execute(definition, call, false);
        assert_eq!(reference.0, expected, "{definition}");
        assert_eq!(execute(definition, call, true), reference, "{definition}");
    }
}

#[test]
fn compiled_results_effects_and_step_counts_match() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for source in [
        "function subject(a=2){return a}",
        "function subject(a){return eval('a')}",
        "function subject(a){return arguments[0]}",
        "function subject(a){let g=()=>a; return g}",
        "function subject(a){return typeof unknownName}",
        "function subject(a){return a?.name}",
        "async function subject(a){return a}",
        "function* subject(a){return a}",
        "function subject(a,b){return a(...b)}",
        "function subject(a,b){return a**b**a}",
    ] {
        let mut rt = runtime();
        rt.eval_script(source).unwrap();
        assert!(compile(&definition(&mut rt)).is_err(), "{source}");
    }
}

#[test]
fn compiler_publishes_code_only_for_hot_functions() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        // Parallel tests can temporarily fill the shared compilation queue.
        if matches!(ast.quick.reason(), Reject::QueueFull | Reject::Capacity) {
            for _ in 0..RETRY {
                rt.eval_script("subject({x:2})").unwrap();
            }
        }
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
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

#[test]
fn block_control_tdz_and_assignment_effects_match() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (decl, script, expected) in [
        (
            "function subject(a,b){ if(a){const b = 8; if(a===1)return b; else return a+b} return b }",
            "[subject(1,4),subject(0,7),subject(2,9)].join()",
            "8,7,10",
        ),
        (
            "function subject(flag){if(flag){var x=3;return x}return x}",
            "[subject(true),typeof subject(false)].join()",
            "3,undefined",
        ),
        (
            "function subject(a){if(a){let y; y ??= 9;return y} else if (a===0) return; }",
            "[subject(true),typeof subject(0),typeof subject(false)].join()",
            "9,undefined,undefined",
        ),
        (
            "function subject(x){if (x) {let x=x+1;return x}return x}",
            "try{subject(1)}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(x){if(x){return typeof x; const x=1;}}",
            "try{subject(1)}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(f){x=f(); let x;}",
            "let n=0; try{subject(()=>n++)}catch(e){e.name+':'+n}",
            "ReferenceError:1",
        ),
        (
            "function subject(f){const n=4;n+=f();return n}",
            "var hits=[];try{subject(()=>{hits.push(2);return 3})}catch(e){hits.push(e.name)}hits.join()",
            "2,TypeError",
        ),
        (
            "function subject(a,b){ let v=a; v+=b; v*=2; v%=9; return v++ + ++v; }",
            "subject(1,2)",
            "14",
        ),
        (
            "function subject(a,b){let n=(a&&b) || a || 9; return !!n ? (n+=1,n) : 8}",
            "[subject(3,0),subject(0,3),subject(2,7)].join()",
            "4,10,8",
        ),
        (
            "function subject(a,f){let x=a;x &&= f();x ||= 3; x ??= f();return x}",
            "let n=0; function hit(){n++;return 5} [subject(false,hit),subject(true,hit),n].join()",
            "3,5,1",
        ),
        (
            "function subject(a){let x=1; if(a===1){let x=2; x++;}else{let x=4;x+=2;} return x;}",
            "subject(1)+subject(0)",
            "2",
        ),
        (
            "function subject(f){if(f())throw 99;return 1}",
            "var n=0;try{subject(()=>++n)}catch(e){e+n}",
            "100",
        ),
        (
            "function subject(f){f();}",
            "let n=0;[typeof subject(()=>++n),n].join()",
            "undefined,1",
        ),
        (
            "function subject(a){return a.target === 'arguments' ? 'eval' : a.target}",
            "subject({target:'arguments'})",
            "eval",
        ),
        (
            "function subject(a){let x=a; {const y=4;x=y} return x + a}",
            "subject(2)",
            "6",
        ),
        (
            "function subject(a){return a>1 && a<4 && a!==3 ? 1 : 2}",
            "[subject(2),subject(3),subject(7)].join()",
            "1,2,2",
        ),
        (
            "function subject(a,b,c){return a || (b || c)}",
            "[subject(1,4,6),subject(0,0,5)].join()",
            "1,5",
        ),
        (
            "function subject(a){return !(!a) && !!(typeof a)}",
            "subject(3)",
            "true",
        ),
        (
            "function subject(a) {'use strict'; return a ? add(a,1) : (a||add(2,3))} function add(a,b){return a+b}",
            "[subject(2),subject(0)].join()",
            "3,5",
        ),
        (
            "function subject(x) {'use strict'; let t=x.t(5); return (t, x.t(t))}",
            "subject({base:1, t(x){return this.base+x}})",
            "7",
        ),
        (
            "const o={add(n){let base=this.base; return n+base}}; var subject=o.add",
            "subject.call({base:5},6)",
            "11",
        ),
        (
            "class A { calc(n){if(n) return n+this.n;return 0} } var subject=A.prototype.calc",
            "subject.call({n:5},8)",
            "13",
        ),
        (
            "function subject(x,k){return x[k]=5}",
            "var o={}; [subject(o,'v'),o.v].join()",
            "5,5",
        ),
    ] {
        let baseline = execute(decl, script, false);
        assert_eq!(baseline.0, expected, "{decl}");
        assert_eq!(execute(decl, script, true), baseline, "{decl}");
    }
}

#[test]
fn strict_tail_calls_preserve_receiver_and_constant_native_depth() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script(
        r#"
        "use strict";
        const entry={count:20000, go(n){if(n===0) return this.count;return this.go(n-1)}};
        var subject=entry.go;
    "#,
    )
    .unwrap();
    let ast = definition(&mut rt);
    let program = compile(&ast).unwrap();
    assert!(
        program
            .ops
            .iter()
            .any(|op| matches!(op, Op::Call(_, _, _, true)))
    );
    ast.quick.code.set(Box::new(program)).unwrap();
    let result = rt.eval_script("entry.go(20000)").unwrap();
    assert_eq!(rt.val_to_string(&result), "20000");
    assert_eq!(rt.call_depth, 0);
    assert!(rt.active_calls.is_empty());
}

#[test]
fn syntax_rejections_are_distinct_from_temporary_failures() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script("function subject(n){while(n>1)n--;return n}")
        .unwrap();
    let ast = definition(&mut rt);
    assert_eq!(compile(&ast).unwrap_err(), Reject::Loop);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    ast.quick.declined(Reject::Loop);
    Site::request(&ast, &rt, &mut None);
    assert_eq!(ast.quick.calls.load(Ordering::Relaxed), u8::MAX);
    for reason in [Reject::QueueFull, Reject::Capacity, Reject::Unavailable] {
        ast.quick.declined(reason);
        for _ in 1..RETRY {
            Site::request(&ast, &rt, &mut None);
        }
        assert_eq!(ast.quick.calls.load(Ordering::Relaxed), RETRY - 1);
        assert_eq!(ast.quick.reason(), reason);
    }
}

#[test]
fn profile_resets_and_separates_native_and_compiled_calls() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script("function subject(a){let b=Math.abs(a);return b>0?b:0}")
        .unwrap();
    let ast = definition(&mut rt);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    rt.eval_script("subject(1)").unwrap();
    assert_eq!(
        rt.take_function_profile(),
        profile::FunctionProfile::default()
    );
    rt.set_function_profiling(true);
    rt.eval_script("subject(-2)").unwrap();
    ast.quick
        .code
        .set(Box::new(compile(&ast).unwrap()))
        .unwrap();
    rt.eval_script("subject(-3)").unwrap();
    let p = rt.take_function_profile();
    assert_eq!(p.functions, 1);
    assert_eq!(p.interpreter.calls, 1);
    assert_eq!(p.bytecode.calls, 1);
    assert_eq!(p.builtin.calls, 2);
    assert_eq!(p.fallback[Reject::Cold as usize].calls, 1);
    assert_eq!(
        rt.take_function_profile(),
        profile::FunctionProfile::default()
    );
    rt.set_function_profiling(false);
    rt.eval_script("subject(-5)").unwrap();
    assert_eq!(
        rt.take_function_profile(),
        profile::FunctionProfile::default()
    );
}

#[test]
fn expensive_nontrivial_calls_move_the_next_attempt_forward() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script("function subject(a){let n=a;return n+1}")
        .unwrap();
    let ast = definition(&mut rt);
    let mut probe = None;
    Site::request(&ast, &rt, &mut probe);
    assert!(probe.is_none());
    Site::request(&ast, &rt, &mut probe);
    let mut probe = probe.unwrap();
    probe.start -= std::time::Duration::from_millis(1);
    drop(probe);
    assert_eq!(ast.quick.calls.load(Ordering::Relaxed), WARMUP - 1);
}

#[test]
fn compiled_branches_match_at_every_interruptible_step() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for body in [
        "let n=a; if(a>2 && (n+=2)) { const x=n; return x>4 ? -x : 0; }",
        "let v; { const a=2;v=a; } v ||= 1; v++; return v + (a && v);",
        "var x=3; return x>1 && a>2 && x!==a ? +x : !(!a)",
        "'use strict'; if (a) return (a, a && next(a)); return 0",
    ] {
        let mut rt = runtime();
        rt.eval_script(&format!(
            "function next(a){{return a+2}} function subject(a){{{body}}}"
        ))
        .unwrap();
        let ast = definition(&mut rt);
        ast.quick.calls.store(WARMUP, Ordering::Relaxed);
        let run = |rt: &mut JsRuntime| {
            let mut outcomes = Vec::new();
            for src in ["subject(0)", "subject(4)"] {
                let script = parse_script(src).unwrap();
                for budget in 1..64 {
                    let result = rt.eval_parsed(&script, budget);
                    outcomes.push((result.ok().map(|v| rt.val_to_string(&v)), rt.step_budget));
                }
            }
            outcomes
        };
        let expected = run(&mut rt);
        ast.quick
            .code
            .set(Box::new(compile(&ast).unwrap()))
            .unwrap();
        assert_eq!(run(&mut rt), expected, "{body}");
    }
}

#[test]
fn super_and_special_bindings_fall_back_before_any_effect() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for source in [
        "const o={m(){return super.value}}; var subject=o.m",
        "function subject(){return arguments[0]}",
        r#"function subject(){return \u0065val("0")}"#,
        "function subject(a){if (a) return 1; return new.target}",
        "function subject(o) {with (o) {return value}}",
    ] {
        let mut rt = runtime();
        rt.eval_script(source).unwrap();
        assert!(compile(&definition(&mut rt)).is_err(), "{source}");
    }
}

#[test]
fn fused_binary_operands_preserve_order_tdz_and_budget() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (definition, script, result) in [
        (
            "function subject(x,y){return (x ? 4 : 3) + y + 1}",
            "[subject(false,3),subject(true,4)].join()",
            "7,9",
        ),
        (
            "function subject(x){if(x)return 1 + y; let y=1;return y+1}",
            "try{subject(1)}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(x,y){return x+y*2+y}",
            "let n=0; let y={valueOf(){return ++n}}; [subject(5,y),n].join()",
            "9,2",
        ),
        (
            "function subject(x,y){return x+y}",
            "subject('label',1)",
            "label1",
        ),
    ] {
        let expected = execute(definition, script, false);
        assert_eq!(expected.0, result);
        assert_eq!(execute(definition, script, true), expected);
    }
}

#[test]
fn force_mode_lifts_the_operation_budget_and_off_never_publishes() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_mode_for_test(QuickMode::Auto);
    let oversized = format!("function subject(){{let s=0;{}return s}}", "s+=1;".repeat(300));
    let mut rt = runtime();
    rt.eval_script(&oversized).unwrap();
    let ast = definition(&mut rt);
    assert_eq!(compile(&ast).unwrap_err(), Reject::Limit, "{oversized}");

    // Force compiles the same body and publishes on the first request.
    set_mode_for_test(QuickMode::Force);
    let program = compile(&ast).expect("force compiles beyond MAX_OPS");
    assert!(program.ops.len() > MAX_OPS);
    assert!(ast.quick.code.get().is_none());
    Site::request(&ast, &rt, &mut None);
    assert!(ast.quick.code.get().is_some());
    let value = rt.eval_script("subject()").unwrap();
    // The compiled result agrees with the interpreter run of the same body.
    let mut interpreted = runtime();
    interpreted.eval_script(&oversized).unwrap();
    let expected = interpreted.eval_script("subject()").unwrap();
    assert_eq!(interpreted.val_to_string(&expected), "300");
    assert_eq!(rt.val_to_string(&value), "300");

    // Semantic declines stay terminal in force mode.
    let mut scope = runtime();
    scope.eval_script("function subject(a){return arguments[0]}").unwrap();
    let subject = definition(&mut scope);
    Site::request(&subject, &scope, &mut None);
    assert!(subject.quick.code.get().is_none());
    assert_eq!(subject.quick.reason(), Reject::DynamicScope);

    // Off never schedules, never publishes and keeps the site cold.
    set_mode_for_test(QuickMode::Off);
    let mut off = runtime();
    off.eval_script("function subject(a){return a+1}").unwrap();
    let cold = definition(&mut off);
    for _ in 0..(RETRY * 2) {
        Site::request(&cold, &off, &mut None);
    }
    assert!(cold.quick.code.get().is_none());
    assert_eq!(cold.quick.reason(), Reject::Cold);
    set_mode_for_test(QuickMode::Auto);
}

#[test]
fn force_mode_retransient_pressure_publishes_after_the_cadence() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_mode_for_test(QuickMode::Force);
    let mut rt = runtime();
    rt.eval_script("function subject(a){return a+1}").unwrap();
    let ast = definition(&mut rt);
    // Simulated past pressure: the retry cadence holds back the next
    // attempt until the counter reaches RETRY, then one attempt publishes.
    ast.quick.declined(Reject::Capacity);
    for _ in 1..RETRY {
        Site::request(&ast, &rt, &mut None);
    }
    assert!(ast.quick.code.get().is_none());
    Site::request(&ast, &rt, &mut None);
    assert!(ast.quick.code.get().is_some());
    set_mode_for_test(QuickMode::Auto);
}

#[test]
fn coverage_counters_separate_calls_steps_and_reasons() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    coverage::set_enabled(true);
    let _ = coverage::take_coverage();

    // Pure AST: a top-level loop with a property read charges steps without
    // any user call (arithmetic loops would take the numeric VM instead).
    let mut ast_only = runtime();
    ast_only
        .eval_script("var o={a:1},t=0;for(let j=0;j<6000;j++)t+=o.a;t")
        .unwrap();
    let snapshot = coverage::take_coverage();
    assert!(
        snapshot.steps_ast > 0,
        "{}",
        format_coverage(&snapshot)
    );

    // Bytecode: a manually compiled subject accounts for every call. The
    // if/else in the body keeps the loop off the numeric register VM.
    // Parallel tests share the process-wide counters, so the assertions
    // below hold as lower bounds for our own contribution.
    let _ = coverage::take_coverage();
    let mut rt = runtime();
    rt.eval_script("function subject(a){let s=0;for(let i=0;i<64;i++){if(i>60)s+=2;else s+=a}return s}")
        .unwrap();
    let ast = definition(&mut rt);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    ast.quick
        .code
        .set(Box::new(compile(&ast).unwrap()))
        .unwrap();
    rt.eval_script("var t=0;for(let j=0;j<300;j++)t+=subject(2);t").unwrap();
    let snapshot = coverage::take_coverage();
    assert!(
        snapshot.calls_bytecode >= 300,
        "{}",
        format_coverage(&snapshot)
    );
    assert!(
        snapshot.steps_bytecode > 0,
        "{}",
        format_coverage(&snapshot)
    );

    // Interpreted dispatches carry their reason: constructors can never
    // enter the tier.
    let _ = coverage::take_coverage();
    let mut ctor = runtime();
    ctor.eval_script("function subject(v){this.v=v} new subject(1);new subject(2)").unwrap();
    let snapshot = coverage::take_coverage();
    assert!(
        snapshot.interpreted_by_reason[Reject::Constructor as usize] >= 2,
        "{}",
        format_coverage(&snapshot)
    );
    assert!(
        snapshot.calls_interpreted >= 2,
        "{}",
        format_coverage(&snapshot)
    );

    // Compilation declines are counted by reason.
    let _ = coverage::take_coverage();
    let mut looped = runtime();
    looped.eval_script("function subject(n){while(n>1)n--;return n}").unwrap();
    assert_eq!(compile(&definition(&mut looped)).unwrap_err(), Reject::Loop);
    definition(&mut looped).quick.declined(Reject::Loop);
    let snapshot = coverage::take_coverage();
    assert!(
        snapshot.rejected_by_reason[Reject::Loop as usize] >= 1,
        "{}",
        format_coverage(&snapshot)
    );

    let _ = coverage::take_coverage();
    coverage::set_enabled(false);
}

#[test]
fn compiled_global_callee_tracks_delete_define_and_accessor() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let source = concat!(
        "Object.defineProperty(globalThis,'helper',{",
        "value:function(){return 1},writable:true,configurable:true});",
        "function subject(){return helper()}"
    );
    let script = r#"
var log=[];
function run(){return subject()}
for(let i=0;i<100;i++)run();
log.push(run());
delete globalThis.helper;
log.push(typeof helper);
Object.defineProperty(globalThis,'helper',{value:function(){return 2},writable:true,configurable:true});
log.push(run());
Object.defineProperty(globalThis,'helper',{get:function(){return function(){return 3}},configurable:true});
log.push(run());
Object.defineProperty(globalThis,'helper',{value:function(){return 4},writable:false,configurable:true});
log.push(run());
globalThis.helper=function(){return 5};
log.push(run());
var scope={helper:function(){return 6}};
with(scope){log.push(helper());log.push(run())}
log.join(',')
"#;
    let expected = execute(source, script, false);
    assert_eq!(expected.0, "1,undefined,2,3,4,4,6,4");
    assert_eq!(execute(source, script, true), expected);
}
