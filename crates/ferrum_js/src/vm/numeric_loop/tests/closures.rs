use super::*;

fn run(rt: &mut JsRuntime, src: &str) -> String {
    let value = rt.eval_script(src).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&value)
}

fn assert_mode_pair(name: &str, src: &str, expected: &str, numeric: bool) -> ((u64, u64, u64, u64), (u64, u64, u64, u64)) {
    let (native_res, native_stats) = eval_with_mode(src, false);
    let (portable_res, portable_stats) = eval_with_mode(src, true);
    assert_eq!(native_res, expected, "{name}: native result");
    assert_eq!(portable_res, expected, "{name}: portable result");
    assert_eq!(
        native_stats, portable_stats,
        "{name}: native/portable bytecode stats differ"
    );
    if numeric {
        assert!(
            native_stats.0 > 0 && native_stats.2 > 0,
            "{name}: expected numeric bytecode execution, got {native_stats:?}"
        );
    } else {
        assert_eq!(
            native_stats.0, 0,
            "{name}: plan must refuse numeric bytecode, got {native_stats:?}"
        );
    }
    (native_stats, portable_stats)
}

#[test]
fn closure_scalar_replacement_matches_portable_and_materializes() {
    let base = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0;for(var j=0;j<4096;j++){var c=counter(j);s+=c()+c()}
        s+":"+c()
    "#;
    let (stats, _) = assert_mode_pair("closures_base", base, "16785408:4098", true);
    assert!(stats.2 >= 4000, "expected plan iterations, got {stats:?}");

    // The benchmark shape with let loop bindings and a let-captured cell.
    let let_loop = r#"
        function counter(base){let n=base;return function(){n+=1;return n}}
        var s=0;for(let j=0;j<1024;j++){var c=counter(j);s+=c()+c()}
        s+":"+c()
    "#;
    assert_mode_pair("closures_let_loop", let_loop, "1050624:1026", true);

    // Body-local let/const closure bindings never escape; the plan still
    // replaces them and skips materialization.
    let let_c = r#"
        function counter(base){let n=base;return function(){n+=1;return n}}
        var s=0;for(let j=0;j<1024;j++){let c=counter(j);s+=c()+c()}
        s+":"+typeof c
    "#;
    assert_mode_pair("closures_let_binding", let_c, "1050624:undefined", true);
    let const_c = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0;for(let j=0;j<1024;j++){const c=counter(j);s+=c()+c()}
        s+":"+typeof c
    "#;
    assert_mode_pair("closures_const_binding", const_c, "1050624:undefined", true);

    // Inner forms: n += 2, ++n, and a `base` expression beyond a bare ident.
    let step2 = r#"
        function counter(base){var n=base;return function(){n+=2;return n}}
        var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
        s+":"+c()
    "#;
    assert_mode_pair("closures_step2", step2, "17024:133", true);
    let prefix = r#"
        function counter(base){var n=base;return function(){return ++n}}
        var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
        s+":"+c()
    "#;
    assert_mode_pair("closures_prefix", prefix, "16640:130", true);
    let expr_base = r#"
        function counter(base){var n=base*2+1;return function(){n+=1;return n}}
        var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
        s+":"+c()
    "#;
    // n starts at 2j+1; calls return 2j+2 and 2j+3; sum = 4j+5.
    assert_mode_pair("closures_expr_base", expr_base, "33152:258", true);
    let mixed = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()*2-c()}
        s+":"+c()
    "#;
    assert_mode_pair("closures_two_calls_expression", mixed, "8128:130", true);
}

#[test]
fn closure_escape_and_unsupported_shapes_disable_the_plan() {
    let escapes: &[(&str, &str, &str)] = &[
        (
            "escapes_to_array",
            r#"
            function counter(base){var n=base;return function(){n+=1;return n}}
            var arr=[],s=0;for(var j=0;j<256;j++){var c=counter(j);arr.push(c);s+=c()+c()}
            s+":"+arr[255]()
            "#,
            "66048:258",
        ),
        (
            "escapes_to_object",
            r#"
            function counter(base){var n=base;return function(){n+=1;return n}}
            var o={},s=0;for(var j=0;j<256;j++){var c=counter(j);o.x=c;s+=c()+c()}
            s+":"+o.x()
            "#,
            "66048:258",
        ),
        (
            "escapes_as_argument",
            r#"
            function counter(base){var n=base;return function(){n+=1;return n}}
            function take(x){return typeof x}
            var s=0,t="";for(var j=0;j<256;j++){var c=counter(j);t=take(c);s+=c()+c()}
            s+":"+t
            "#,
            "66048:function",
        ),
        (
            "escapes_typeof",
            r#"
            function counter(base){var n=base;return function(){n+=1;return n}}
            var s=0,t="";for(var j=0;j<256;j++){var c=counter(j);t+=typeof c;s+=c()+c()}
            s+":"+t.length
            "#,
            "66048:2048",
        ),
        (
            "escapes_equality",
            r#"
            function counter(base){var n=base;return function(){n+=1;return n}}
            var s=0,prev=null,same=0;
            for(var j=0;j<256;j++){var c=counter(j);if(prev===c)same++;prev=c;s+=c()+c()}
            s+":"+same
            "#,
            "66048:0",
        ),
        (
            "escapes_global",
            r#"
            function counter(base){var n=base;return function(){n+=1;return n}}
            var s=0,last=null;for(var j=0;j<256;j++){var c=counter(j);last=c;s+=c()+c()}
            s+":"+last()
            "#,
            "66048:258",
        ),
    ];
    for &(name, src, expected) in escapes {
        assert_mode_pair(name, src, expected, false);
    }

    // Unsupported closures: multiple cells, external call, `this`, local var/string.
    let unsupported: &[(&str, &str, &str)] = &[
        (
            "two_cells",
            r#"
            function counter(base){var n=base,m=0;return function(){n+=1;m+=1;return n+m}}
            var s=0;for(var j=0;j<256;j++){var c=counter(j);s+=c()+c()}
            s+":"+c()
            "#,
            "66816:261",
        ),
        (
            "external_call",
            r#"
            function bump(x){return x+1}
            function counter(base){var n=base;return function(){n=bump(n);return n}}
            var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
            s+":"+c()
            "#,
            "16640:130",
        ),
        (
            "this_conditional",
            r#"
            function counter(base){var n=base;return function(){n+=1;return this===undefined?n:n}}
            var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
            s+":"+c()
            "#,
            "16640:130",
        ),
        (
            "inner_local_string",
            r#"
            function counter(base){var n=base;return function(){var t=""+n;n+=1;return n}}
            var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
            s+":"+c()
            "#,
            "16640:130",
        ),
    ];
    for &(name, src, expected) in unsupported {
        assert_mode_pair(name, src, expected, false);
    }
}

#[test]
fn closure_guards_reassigned_counter_with_eval_and_with() {
    let reassigned = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        function run(n){var s=0;for(var j=0;j<n;j++){var c=counter(j);s+=c()+c()}return s}
        var a=run(256);
        counter=function(base){var n=base+10;return function(){n+=2;return n}};
        var b=run(256);
        a+":"+b
    "#;
    assert_mode_pair("counter_reassigned_between_runs", reassigned, "66048:71936", true);

    let accessor_counter = r#"
        globalThis.counter=function(base){var n=base;return function(){n+=1;return n}};
        Object.defineProperty(globalThis,'counter',{get(){return function(base){var n=base;return function(){n+=1;return n}}}});
        var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}
        s
    "#;
    assert_mode_pair("counter_accessor", accessor_counter, "16640", false);

    let deleted_counter = r#"
        globalThis.counter=function(base){var n=base;return function(){n+=1;return n}};
        delete globalThis.counter;
        var s=0;for(var j=0;j<128;j++){try{var c=counter(j);s+=c()+c()}catch(e){s+=1}}
        s
    "#;
    assert_mode_pair("counter_deleted", deleted_counter, "128", false);

    let with_loop = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0;with({}){for(var j=0;j<256;j++){var c=counter(j);s+=c()+c()}}
        s
    "#;
    assert_mode_pair("closure_with_scope", with_loop, "66048", false);

    let eval_scope = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        function run(){eval("");var s=0;for(var j=0;j<128;j++){var c=counter(j);s+=c()+c()}return s}
        run()
    "#;
    assert_mode_pair("closure_eval_scope", eval_scope, "16640", false);

    // A function-local `var c` is materialized into the function environment
    // and remains callable after the loop returns it.
    let local_return = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        function run(){var s=0;for(var j=0;j<256;j++){var c=counter(j);s+=c()+c()}return c}
        var f=run();f()+":"+f()
    "#;
    assert_mode_pair("local_var_c_returned", local_return, "258:259", true);
    let local_sum = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        function run(){var s=0;for(var j=0;j<256;j++){var c=counter(j);s+=c()+c()}return s+":"+c()}
        run()
    "#;
    assert_mode_pair("local_var_c_read_after_loop", local_sum, "66048:258", true);
}

#[test]
fn closure_deopt_sibling_nested_and_zero_iterations() {
    // A side exit at j===250 deopts mid-loop after some completed iterations;
    // the interpreter finishes the remaining iterations.
    let deopt = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0,hit=0;
        for(var j=0;j<500;j++){var c=counter(j);s+=c()+c();if(j===250)hit=1}
        s+":"+c()+":"+hit
    "#;
    assert_mode_pair("closure_side_exit_deopt", deopt, "251000:502:1", true);

    let sibling = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0;
        for(var j=0;j<512;j++){var c=counter(j);s+=c()+c()}
        var t=0;
        for(var k=0;k<512;k++){var d=counter(k+100);t+=d()+d()}
        s+":"+t+":"+c()+":"+d()
    "#;
    let (stats, _) = assert_mode_pair("closure_sibling_loops", sibling, "263168:365568:514:614", true);
    assert!(stats.0 >= 2, "expected both sibling loops in bytecode: {stats:?}");

    let nested = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=0;
        for(var a=0;a<4;a++){
            for(var j=0;j<256;j++){var c=counter(j);s+=c()+c()}
        }
        s+":"+c()
    "#;
    assert_mode_pair("closure_nested_loops", nested, "264192:258", true);

    let zero = r#"
        function counter(base){var n=base;return function(){n+=1;return n}}
        var s=7,c=function(){return 9};
        for(var j=0;j<0;j++){var c=counter(j);s+=c()+c()}
        s+":"+c()
    "#;
    assert_mode_pair("closure_zero_iterations", zero, "7:9", false);

    // Manually drive a compiled zero-iteration plan: its test finishes
    // without completing an iteration, so nothing is flushed.
    let mut rt = test_runtime();
    rt.eval_script(
        "function counter(base){var n=base;return function(){n+=1;return n}} var s=7,c=function(){return 9},j=0;",
    )
    .unwrap();
    let parsed = crate::parser::parse_script(
        "for(;j<0;j++){var c=counter(j);s+=c()+c()}",
    )
    .unwrap();
    let JsStmt::For(for_stmt) = &parsed[0] else {
        panic!("expected for loop");
    };
    let this_val = JsVal::Object(rt.global_obj);
    let global_env = rt.global_env;
    let mut plan = Plan::compile(
        &mut rt,
        global_env,
        for_stmt.cond.as_ref().unwrap(),
        &for_stmt.body,
        for_stmt.step.as_ref(),
        &this_val,
    )
    .expect("zero-iteration closure loop must compile");
    let mut bufs = Vec::new();
    let mut last = JsVal::Undefined;
    rt.step_budget = 100_000;
    rt.reset_numeric_bytecode_stats();
    let res = plan.try_run_bytecode(&mut rt, &mut bufs, &mut last, 1);
    assert_eq!(res, Some((true, false, 0)));
    assert_eq!(run(&mut rt, "s+':'+c()"), "7:9");
    assert_eq!(rt.numeric_bytecode_stats().2, 0);
}

#[test]
fn closure_materialization_on_budget_and_interrupt() {
    // Budget stops the plan after 100 iterations; flush materializes c from
    // the last completed iteration, and a later activation continues the loop.
    let mut rt = test_runtime();
    rt.eval_script(
        "function counter(base){var n=base;return function(){n+=1;return n}} var s=0,j=0,c=0;",
    )
    .unwrap();
    let parsed = crate::parser::parse_script(
        "for(;j<500;j++){var c=counter(j);s+=c()+c()}",
    )
    .unwrap();
    let JsStmt::For(for_stmt) = &parsed[0] else {
        panic!("expected for loop");
    };
    let this_val = JsVal::Object(rt.global_obj);
    let global_env = rt.global_env;
    let mut plan = Plan::compile(
        &mut rt,
        global_env,
        for_stmt.cond.as_ref().unwrap(),
        &for_stmt.body,
        for_stmt.step.as_ref(),
        &this_val,
    )
    .expect("closure loop must compile");
    let mut bufs = Vec::new();
    let mut last = JsVal::Undefined;
    rt.step_budget = 100;
    let res = plan.try_run_bytecode(&mut rt, &mut bufs, &mut last, 1);
    assert_eq!(res, Some((false, false, 100)));
    plan.flush(&mut rt, &mut last);
    assert_eq!(run(&mut rt, "[s,j,c()].join('|')"), "10200|100|102");

    rt.step_budget = 100_000;
    let res = plan.try_run_bytecode(&mut rt, &mut bufs, &mut last, 1);
    assert_eq!(res, Some((true, false, 400)));
    plan.flush(&mut rt, &mut last);
    assert_eq!(run(&mut rt, "[s,j,c()].join('|')"), "251000|500|502");

    // Interrupt after the first 4096-iteration chunk: c must hold the captured
    // cell of the last completed iteration (j=4106 -> n=4108).
    let mut states = Vec::new();
    for force_portable in [false, true] {
        let _guard = ForcePortableGuard::set(force_portable);
        let _cancel = CancelHookGuard;
        let mut rt = test_runtime();
        rt.eval_script(
            "function counter(base){var n=base;return function(){n+=1;return n}} var s=0,j=0;",
        )
        .unwrap();
        let prog = crate::parser::parse_script(
            "for(;j<6000;j++){var c=counter(j);s+=c()+c()}",
        )
        .unwrap();
        let interrupt = crate::Interrupt::default();
        let version = interrupt.version();
        CANCEL_AFTER_CHUNKS.with_borrow_mut(|h| *h = Some((interrupt.clone(), 1)));
        rt.reset_numeric_bytecode_stats();
        let err = interrupt
            .run(version, || rt.eval_parsed(&prog, 500_000))
            .expect_err("loop must abort on inter-chunk interrupt");
        let err_str = rt.val_to_string(&err);
        assert!(
            err_str.contains("AbortError: Script interrupted"),
            "unexpected error: {err_str}"
        );
        assert_eq!(rt.step_budget, 0);
        let stats = rt.numeric_bytecode_stats();
        assert_eq!(stats.0, 1, "expected 1 bytecode entry: {stats:?}");
        assert_eq!(stats.1, 1, "expected 1 chunk before interrupt: {stats:?}");
        assert_eq!(stats.2, 4096, "expected 4096 bytecode iters: {stats:?}");
        let state = run(&mut rt, "[typeof c,c(),s,j].join('|')");
        assert_eq!(state, "function|4109|16875663|4107");
        states.push((state, stats));
    }
    assert_eq!(states[0], states[1]);
}
