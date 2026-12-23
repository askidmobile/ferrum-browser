use super::*;

fn check(definition: &str, call: &str, expected: &str) {
    let base = execute(definition, call, false);
    assert_eq!(base.0, expected, "{definition}");
    assert_eq!(execute(definition, call, true), base, "{definition}");
}

#[test]
fn loop_heads_scope_and_branch_targets() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (definition, call, expected) in [
        (
            "function subject(n){let s=0;for(let i=0;i<n;i++){if(i===1)continue;if(i===5)break;s+=i}return s}",
            "[subject(0),subject(3),subject(7)].join()",
            "0,2,9",
        ),
        (
            "function subject(n){let i=0,s=0;while(i<n){i++;if(i===2)continue;if(i===5)break;s+=i}return s}",
            "[subject(0),subject(3),subject(7)].join()",
            "0,4,8",
        ),
        (
            "function subject(n){let i=0,s=0;do{i++;if(i===2)continue;if(i===5)break;s+=i}while(i<n);return s}",
            "[subject(0),subject(3),subject(7)].join()",
            "1,4,8",
        ),
        (
            "function subject(){let i=0;for(;;){if(i===4)break;i++}return i}",
            "subject()",
            "4",
        ),
        (
            "function subject(){let s=0;outer:for(let i=0;i<4;i++){for(let j=0;j<5;j++){if(j===2)continue outer;s+=j}}return s}",
            "subject()",
            "4",
        ),
        (
            "function subject(){let i=11,s=0;for(let i=0;i<3;i++){let j=i+1;while(j){if(--j===1)continue;s+=j}}return s+i}",
            "subject()",
            "13",
        ),
        (
            "function subject(n){let s=0;for(var i=0;i<n;i++){if(i)s+=i}return i+s}",
            "[subject(0),subject(4)].join()",
            "0,10",
        ),
        (
            "function subject(){for(let i=0;i<2;i++){if(i)return x;let x=9}return 0}",
            "try{subject()}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(){let i=1;for(let i=i;i<4;i++){if(i===3)break}return i}",
            "try{subject()}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(a){let s=0;for(const x of a){if(x===2)continue;if(x===5)break;s+=x}return s}",
            "[subject([]),subject([1,2,3,5]),subject(new Uint8Array([3,4]))].join()",
            "0,4,7",
        ),
        (
            "function subject(a){var x;for(x of a){if(x===3) break}return x}",
            "subject([1,2,3,4])",
            "3",
        ),
        (
            "function subject(a){for(var x of a){}return x}",
            "subject('abc')",
            "c",
        ),
        (
            "function subject(a){for(let a of a){}return 0}",
            "try{subject([1])}catch(e){e.name}",
            "ReferenceError",
        ),
        (
            "function subject(a){for(const x of a)x++;return 0}",
            "try{subject([1])}catch(e){e.name}",
            "TypeError",
        ),
        (
            "function subject(a){let s=0;for(let v of a){s+=v;if(a.length<3)a.push(3)}return s}",
            "subject([1,2])",
            "6",
        ),
    ] {
        check(definition, call, expected)
    }
}

const ITER: &str = r#"
    var trace=[];
    function iterable(id,mode) {
        return {
            [Symbol.iterator](){
                let i=0;
                return {
                    next(){
                        if(mode==='badnext')throw 'next';
                        return {value:++i,done:i>2};
                    },
                    return(){
                        trace.push('close'+id);
                        if(mode==='badclose')throw 'cleanup';
                        return {};
                    }
                }
            }
        }
    }
"#;

#[test]
fn abrupt_completion_closes_only_exited_iterators_inside_out() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (body, call, expected) in [
        (
            "for(const x of a){break}",
            "subject(iterable('a'));trace.join()",
            "closea",
        ),
        (
            "for(const x of a){continue}",
            "subject(iterable('a'));trace.join()",
            "",
        ),
        (
            "outer:for(const x of a){for(let y of b){continue outer}}",
            "subject(iterable('a'),iterable('b'));trace.join()",
            "closeb,closeb",
        ),
        (
            "outer:for(const x of a){for(let y of b){break outer}}",
            "subject(iterable('a'),iterable('b'));trace.join()",
            "closeb,closea",
        ),
        (
            "for(const x of a){for(let y of b){return x+y}}",
            "trace.push(subject(iterable('a'),iterable('b')));trace.join()",
            "closeb,closea,2",
        ),
        (
            "for(const x of a){for(let y of b){throw 'body'}}",
            "try{subject(iterable('a'),iterable('b','badclose'))}catch(e){trace.push(e)}trace.join()",
            "closeb,closea,body",
        ),
        (
            "for(const x of a){for(let y of b){break}}",
            "try{subject(iterable('a'),iterable('b','badclose'))}catch(e){trace.push(e)}trace.join()",
            "closeb,closea,cleanup",
        ),
        (
            "for(const x of a){for(let y of b){break}}",
            "try{subject(iterable('a'),iterable('b','badnext'))}catch(e){trace.push(e)}trace.join()",
            "closea,next",
        ),
        (
            "'use strict';for(const x of a)return b(x)",
            "subject(iterable('a'),x=>trace.push(x));trace.join()",
            "1,closea",
        ),
        (
            "for(const x of a)return b.x",
            "try{subject(iterable('a'),{get x(){throw 'getter'}})}catch(e){trace.push(e)}trace.join()",
            "closea,getter",
        ),
    ] {
        let source = format!("{ITER}function subject(a,b){{{body}}}");
        check(&source, call, expected);
    }
}

#[test]
fn loop_back_edges_cannot_escape_fuel_limits() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for body in [
        "for(;;){}",
        "while(true){if(false)break}",
        "do{}while(true)",
    ] {
        let mut rt = runtime();
        rt.eval_script(&format!("function subject(){{{body}}}"))
            .unwrap();
        let ast = definition(&mut rt);
        ast.quick.calls.store(WARMUP, Ordering::Relaxed);
        ast.quick
            .code
            .set(Box::new(compile(&ast).unwrap()))
            .unwrap();
        let call = parse_script("subject()").unwrap();
        assert!(rt.eval_parsed(&call, 500).is_err(), "{body}");
        assert_eq!(rt.step_budget, 0);
    }
}

#[test]
fn straight_line_reductions_keep_the_numeric_tier() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    rt.eval_script("function subject(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s}")
        .unwrap();
    assert_eq!(compile(&definition(&mut rt)).unwrap_err(), Reject::Loop);
    rt.reset_numeric_bytecode_stats();
    rt.eval_script("subject(new Uint8Array(256).fill(2))")
        .unwrap();
    assert!(rt.numeric_bytecode_stats().2 > 200);
}

#[test]
fn inlined_numeric_helpers_keep_a_proven_register_loop() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut rt = runtime();
    // The numeric compiler resolves data bindings, not arbitrary global
    // object properties. Supply the call target through a formal parameter.
    rt.reset_numeric_bytecode_stats();
    rt.eval_script(
        r#"
        function twice(x){return x*2}
        function subject(n,scale){let s=0;for(let i=0;i<n;i++)s+=scale(i);return s}
        subject(128,twice);
    "#,
    )
    .unwrap();
    assert_eq!(rt.numeric_bytecode_stats().2, 117);
    let ast = definition(&mut rt);
    assert_eq!(compile(&ast).unwrap_err(), Reject::Loop);
    rt.reset_numeric_bytecode_stats();
    let value = rt.eval_script("subject(64,twice)").unwrap();
    assert_eq!(rt.val_to_string(&value), "4032");
    assert!(rt.numeric_bytecode_stats().2 >= 60);
    let changed = rt.eval_script("subject(64,x=>x*3)").unwrap();
    assert_eq!(rt.val_to_string(&changed), "6048");
}

#[test]
fn captured_bindings_keep_a_distinct_environment_for_each_iteration() {
    let _lock = super::MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (loop_, expected) in [
        ("for(let n=0;n<3;n++) f.push(()=>n)", "0,1,2"),
        ("for(let n of values) f.push(()=>n)", "3,5,7"),
        (
            "let i=0;while(i<3){let n=values[i++];f.push(()=>n)}",
            "3,5,7",
        ),
        (
            "let i=0;do{let n=values[i++];f.push(()=>n)}while(i<3)",
            "3,5,7",
        ),
    ] {
        let mut rt = runtime();
        rt.eval_script(&format!("function subject(f,values){{{loop_}}}"))
            .unwrap();
        assert_eq!(compile(&definition(&mut rt)).unwrap_err(), Reject::Closure);
        let result = rt
            .eval_script("const f=[];subject(f,[3,5,7]);f.map(fn=>fn()).join()")
            .unwrap();
        assert_eq!(rt.val_to_string(&result), expected);
    }
}
