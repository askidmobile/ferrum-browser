use super::*;

#[test]
fn local_reads_follow_getters_and_keep_the_budget_and_receiver() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (source, body) in [
        (
            "function subject(x){return x.count+x.count}",
            "let x={get count(){Object.defineProperty(this,'count',{value:5});return 2}};subject(x)",
        ),
        (
            "function subject(x){return x.value}",
            "let o={value:2},p=new Proxy(o,{get(){return 4}});[subject(o),subject(p),subject(Object.create(o))].join()",
        ),
        (
            "function subject(x){tryOther();return x.a} function tryOther(){}",
            "let x={get a(){return subject({a:7})}};subject(x)",
        ),
        (
            "function subject(x){return this.value+x.value}",
            "subject.call({value:4},{value:3})",
        ),
    ] {
        assert_eq!(execute(source, body, false), execute(source, body, true));
    }
    let mut rt = runtime();
    rt.eval_script("function subject(o){return o.value} var item={value:4}")
        .unwrap();
    let ast = definition(&mut rt);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    let code = compile(&ast).unwrap();
    assert!(code.ops.iter().any(|op| matches!(op, Op::LocalMember(..))));
    let test = parse_script("subject(item)").unwrap();
    let budgets = |rt: &mut JsRuntime| {
        (1..15)
            .map(|budget| {
                let result = rt.eval_parsed(&test, budget);
                (result.is_err(), rt.step_budget)
            })
            .collect::<Vec<_>>()
    };
    let reference = budgets(&mut rt);
    ast.quick.code.set(Box::new(code)).unwrap();
    assert_eq!(budgets(&mut rt), reference);
}

#[test]
fn cache_accounts_for_boxed_fields_and_shared_cell_tables() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script("function subject(o){let x=o.x;return [()=>x,()=>++x]}")
        .unwrap();
    let ast = definition(&mut rt);
    let program = compiler::compile(&ast).unwrap();
    let bytes = program
        .ops
        .iter()
        .map(CacheCharge::payload_bytes)
        .sum::<usize>();
    assert_eq!(
        bytes,
        std::mem::size_of::<Field>()
            + std::mem::size_of::<Returned>()
            + 2 * std::mem::size_of::<Arc<FunctionAst>>()
            + std::mem::size_of::<(JsString, u8)>()
    );
}

#[test]
fn fields_and_captures_observe_current_values_and_descriptors() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (src, call, expected) in [
        (
            "function subject(o, v){o.x+=v;return o.x++;}",
            r#"let a={x:1},b={y:8,x:3},c={z:1,y:2,x:9};
               [subject(a,2),subject(b,3),subject(c,4),subject(a,5),a.x].join()"#,
            "3,6,13,9,10",
        ),
        (
            "function subject(o, read){return o.x+=read()}",
            r#"let seen=[],o={get x(){seen.push('get');return 2},set x(v){seen.push(v)}};
               subject(o,()=>{seen.push('rhs');return 5});seen.join()"#,
            "get,rhs,7",
        ),
        (
            "function subject(o){'use strict';o.a=4;return o.a}",
            r#"let a={a:2}, b={a:3};subject(a);Object.freeze(b);
               try{subject(b)}catch(e){e.name+':'+b.a}"#,
            "TypeError:3",
        ),
        (
            "function subject(o, v){o.name=v;return o.name}",
            r#"let seen=[];let o=new Proxy({}, {get(t,k){seen.push('get');return t[k]}, set(t,k,v){seen.push('set');t[k]=v;return true}});
               [subject(o,'A'),seen.join()].join()"#,
            "A,set,get",
        ),
        (
            "function subject(a){let n=a;return [()=>++n,()=>n,x=>n=x]}",
            "let a=subject(4),b=subject(0);[a[0](),b[1](),a[2](9),a[1](),b[0]()].join()",
            "5,0,9,9,1",
        ),
        (
            "function subject(a){const x=a;return ()=>{x++}}",
            "try{subject(1)()}catch(e){e.name}",
            "TypeError",
        ),
        (
            "function subject(a){{let a=8;return ()=>a}}",
            "subject(4)()",
            "8",
        ),
        (
            "function subject(){return ()=>late;let late=42}",
            "try{subject()()}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(x){return ()=>this.n+x}",
            "subject.call({n:40},2)()",
            "42",
        ),
        (
            "function subject(x){return {point:[x,2],name:'p'}}",
            "let a=subject(1),b=subject(3);[a.point[0],b.point[0],a===b,a.point===b.point].join()",
            "1,3,false,false",
        ),
        (
            "let outside=7; function subject(o){outside+=o;return outside++}",
            "[subject(3),subject(4),outside].join()",
            "10,15,16",
        ),
    ] {
        let ordinary = execute(src, call, false);
        assert_eq!(ordinary.0, expected, "{src}");
        assert_eq!(execute(src, call, true), ordinary, "{src}");
    }
}

#[test]
fn terminal_return_retains_only_selected_cells_after_gc() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script("function subject(n){let scratch=[1,2,3];let sum=n;return [x=>sum+=x,()=>sum]}")
        .unwrap();
    let ast = definition(&mut rt);
    ast.quick.calls.store(WARMUP, Ordering::Relaxed);
    ast.quick
        .code
        .set(Box::new(compile(&ast).unwrap()))
        .unwrap();
    rt.eval_script("let pair=subject(1);pair[0](4)").unwrap();
    rt.collect_garbage();
    let get = rt.eval_script("pair[1]").unwrap();
    let JsVal::Object(id) = get else { panic!() };
    let ObjectKind::Function(JsFunction::User { closure, .. }) = &rt.heap[id.0].kind else {
        panic!()
    };
    assert_eq!(rt.envs[closure.0].bindings.len(), 1);
    assert!(rt.envs[closure.0].bindings.contains_key("sum"));
    assert!(matches!(
        rt.eval_script("pair[1]()").unwrap(),
        JsVal::Number(5.)
    ));
}

#[test]
fn return_with_dynamic_capture_stays_interpreted() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for source in [
        r#"function subject(x){return ()=>eval("x")}"#,
        "function subject(x){return ()=>arguments[0]}",
        "function subject(x){return ()=>new.target}",
        "function subject(x){return function recur(){return recur()}}",
        r#"function subject(x){return ()=>\u0078}"#,
    ] {
        let mut rt = runtime();
        rt.eval_script(source).unwrap();
        assert!(compile(&definition(&mut rt)).is_err(), "{source}");
    }
}
