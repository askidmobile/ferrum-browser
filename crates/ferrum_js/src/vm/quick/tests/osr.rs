//! Correctness tests for the hot-loop OSR tiering prototype (variant C).

use super::*;
use crate::vm::quick::QuickMode;

fn has_compiled(stmts: &[JsStmt]) -> bool {
    fn expr(e: &JsExpr) -> bool {
        match e {
            JsExpr::Function(ast) => has_compiled(&ast.body),
            JsExpr::Class(c) => c
                .constructor
                .as_ref()
                .is_some_and(|f| has_compiled(&f.body)),
            _ => false,
        }
    }
    fn stmt(s: &JsStmt) -> bool {
        match s {
            JsStmt::Block(list) => has_compiled(list),
            JsStmt::If(i) => stmt(&i.then_branch) || i.else_branch.as_ref().is_some_and(|e| stmt(e)),
            JsStmt::For(f) => {
                f.ic.hot.osr_code.get().is_some()
                    || f.init.as_ref().is_some_and(|i| stmt(i))
                    || stmt(&f.body)
            }
            JsStmt::While(w) => w.hot.osr_code.get().is_some() || stmt(&w.body),
            JsStmt::DoWhile(d) => stmt(&d.body),
            JsStmt::Try(t) => {
                has_compiled(&t.try_block)
                    || t.catch_block.as_ref().is_some_and(|b| has_compiled(b))
                    || t.finally_block.as_ref().is_some_and(|b| has_compiled(b))
            }
            JsStmt::FuncDecl(f) => has_compiled(&f.body),
            JsStmt::ClassDecl(c) => expr(&c.expr),
            JsStmt::Labeled(_, inner) => stmt(inner),
            JsStmt::Switch(sw) => sw.cases.iter().any(|(_, b)| has_compiled(b)),
            JsStmt::ForInOf(f) => stmt(&f.body),
            _ => false,
        }
    }
    stmts.iter().any(stmt)
}

/// Evaluates `source` `repeats` times on the same parsed AST under `mode`
/// and returns the last value/error string plus whether any loop site
/// published compiled OSR code.
fn run(source: &str, mode: QuickMode, repeats: usize) -> (String, bool) {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_mode_for_test(mode);
    let mut rt = runtime();
    let program = parse_script(source).unwrap();
    let mut value = String::new();
    for _ in 0..repeats {
        match rt.eval_parsed(&program, 30_000_000) {
            Ok(v) => value = rt.val_to_string(&v),
            Err(e) => value = format!("ERR:{}", rt.val_to_string(&e)),
        }
    }
    let compiled = has_compiled(&program);
    set_mode_for_test(QuickMode::Auto);
    (value, compiled)
}

fn check(source: &str, repeats: usize) -> (String, bool) {
    let (auto, compiled) = run(source, QuickMode::Auto, repeats);
    let (off, _) = run(source, QuickMode::Off, repeats);
    assert_eq!(auto, off, "auto vs off mismatch for {source}");
    (auto, compiled)
}

fn check_osr(source: &str, repeats: usize) -> String {
    let (value, compiled) = check(source, repeats);
    assert!(compiled, "OSR should have compiled: {source}");
    value
}

#[test]
fn mid_loop_entry_keeps_counter_and_completion() {
    // 199 iterations stay in AST; the 200th hook fires before the final
    // condition check, so the compiled continuation runs zero iterations
    // and must return the completion value carried from the AST.
    let value = check_osr(
        "function noop(){} var s=0;for(var i=0;i<199;i++){noop();s+=i;s}",
        1,
    );
    assert_eq!(value, "19701");

    let value = check_osr(
        "function noop(){} var s=0;for(var i=0;i<500;i++){noop();s+=i}",
        2,
    );
    assert_eq!(value, "124750");
}

#[test]
fn break_and_continue_without_labels() {
    let value = check_osr(
        "function noop(){} var s=0;for(var i=0;i<500;i++){if(i&1)continue;if(i>300)break;noop();s+=i}s",
        1,
    );
    assert_eq!(value, "22650");

    // A break inside an `if` carries `undefined` from the branch boundary;
    // a direct break in the block carries the block's completion value.
    let (value, _) = check(
        "function noop(){} var s=0;for(var i=0;i<500;i++){noop();s+=i;if(i===300)break;s}",
        1,
    );
    assert_eq!(value, "undefined");
    let (value, _) = check(
        "function noop(){} var s=0;for(var i=0;i<500;i++){noop();s+=i;if(i===300)break;break}s",
        1,
    );
    assert_eq!(value, "0");
}

#[test]
fn labeled_transfer_to_own_loop() {
    let value = check_osr(
        "function noop(){} var s=0;outer:for(var i=0;i<500;i++){if(i>250)break outer;noop();s+=i}s",
        1,
    );
    assert_eq!(value, "31375");
    check(
        "function noop(){} var s=0;outer:for(var i=0;i<500;i++){if(i&1)continue outer;noop();s+=i}s",
        1,
    );
    check(
        "function noop(){} var s=0,i=0;outer:while(i<500){i++;if(i&1)continue outer;if(i>300)break outer;noop();s+=i}s",
        1,
    );
}

#[test]
fn throw_in_body_and_condition() {
    let value = check_osr(
        "function noop(){} var s=0;try{for(var i=0;i<500;i++){if(i===300)throw 'x';noop();s+=1}}catch(e){s=-2}s",
        1,
    );
    assert_eq!(value, "-2");

    let value = check_osr(
        "function noop(){} function chk(i){if(i===300)throw 'cond';return i<500}\
         var s=0;try{for(var i=0;chk(i);i++){noop();s+=1}}catch(e){s=-3}s",
        1,
    );
    assert_eq!(value, "-3");

    let (auto, compiled) = run(
        "function noop(){} for(var i=0;i<500;i++){if(i===300)throw 'boom';noop();}",
        QuickMode::Auto,
        1,
    );
    let (off, _) = run(
        "function noop(){} for(var i=0;i<500;i++){if(i===300)throw 'boom';noop();}",
        QuickMode::Off,
        1,
    );
    assert_eq!(auto, off);
    assert!(compiled);
    assert!(auto.starts_with("ERR:") && auto.contains("boom"), "{auto}");
}

#[test]
fn closures_over_var_counter_and_rejected_closure_syntax() {
    // The closure expression inside the region declines OSR; the loop stays
    // in AST and sees the shared `var` binding.
    let (value, compiled) = check(
        "var a=[];for(var i=0;i<500;i++){a.push(function(){return i})}a[0]()+','+a[499]()",
        1,
    );
    assert_eq!(value, "500,500");
    assert!(!compiled);

    // A call that creates the closure outside the region still updates the
    // same outer bindings when the loop runs compiled.
    let value = check_osr(
        "function make(i){return function(){return i}}\
         var a=[];for(var i=0;i<500;i++){a.push(make(i))}a[0]()+','+a[499]()",
        1,
    );
    assert_eq!(value, "0,499");
}

#[test]
fn loop_inside_function_with_return() {
    let value = check_osr(
        "function noop(){}function f(n){var s=0;for(var i=0;i<n;i++){noop();s+=i}return s}f(500)",
        1,
    );
    assert_eq!(value, "124750");

    // Repeated calls reuse the compiled loop from the first iteration.
    let value = check_osr(
        "function noop(){}function f(n){var s=0;for(var i=0;i<n;i++){noop();s+=i}return s}\
         [f(500),f(3),f(0)].join(',')",
        4,
    );
    assert_eq!(value, "124750,3,0");
}

#[test]
fn short_loops_and_completion() {
    for (source, expected) in [
        ("for(var i=0;i<0;i++)i", "undefined"),
        ("for(var i=0;i<1;i++)i", "0"),
        ("for(var i=0;i<3;i++)i", "2"),
        ("var s=0;for(var i=0;i<3;i++){s+=i;var t=2;}", "3"),
        ("var s=0;while(s<3){s+=1}s", "3"),
        ("var s=0;while(s<3){s+=1;var t=1}", "3"),
        ("while(false){1}", "undefined"),
    ] {
        let (value, compiled) = check(source, 1);
        assert_eq!(value, expected, "{source}");
        assert!(!compiled, "short loop must not compile: {source}");
    }
}

#[test]
fn nested_loops() {
    let value = check_osr(
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();for(var j=0;j<3;j++){noop();s+=j}}s",
        1,
    );
    assert_eq!(value, "1500");

    // A nested arithmetic loop belongs to the numeric VM (priority); the
    // outer loop declines OSR instead of subsuming it.
    let (value, compiled) = check("var s=0;for(var r=0;r<500;r++)for(var i=0;i<3;i++)s+=i;s", 1);
    assert_eq!(value, "1500");
    assert!(!compiled);

    let value = check_osr(
        "function noop(){}var s=0;for(var i=0;i<600;i++){noop();for(var j=0;j<4;j++){if(j===2)break;s+=j}}s",
        1,
    );
    assert_eq!(value, "600");

    // Completion value of nested loops: the inner loop's last body value.
    check(
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();for(var j=0;j<3;j++){s+=j}}",
        1,
    );
}

#[test]
fn eval_and_repl_like_completion() {
    for source in [
        "eval('var s=0;for(var i=0;i<500;i++)s+=i;s')",
        "eval('for(var i=0;i<500;i++)i')",
        "eval('var s=0;for(var i=0;i<500;i++){s+=1;var t=2;}')",
        "eval('var s=0;for(var i=0;i<500;i++){s+=i;if(i===300)break;}')",
        "eval('for(var i=0;i<3;i++)i')",
        "eval('var s=0;i=0;while(i<500){i++;s+=i}')",
        "eval('function noop(){} var s=0;for(var i=0;i<500;i++){noop();s+=i;} s')",
        "eval('function noop(){} var s=0;for(var i=0;i<500;i++){noop();s+=i}')",
        "eval('function noop(){} for(var i=0;i<500;i++){noop();i}')",
        "eval('function noop(){} var s=0;for(var i=0;i<500;i++){noop();try{s+=1}finally{s+=2}}s')",
        "eval('function noop(){} var s=0;try{for(var i=0;i<500;i++){noop();s+=i}}catch(e){s=-1}')",
        "eval('function noop(){} var s=0;try{for(var i=0;i<500;i++){noop();if(i===300)throw \"x\";s+=1}}catch(e){s+=e}')",
        "eval('function noop(){}for(var i=0;i<500;i++){noop();for(var j=0;j<3;j++){j}}')",
        "eval('function noop(){}var s=0;outer:for(var i=0;i<500;i++){noop();if(i>300)break outer;s+=i}')",
        "eval('function noop(){}while(true){noop();break}')",
    ] {
        check(source, 1);
    }
}

#[test]
fn declined_regions_stay_in_ast() {
    for source in [
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();let x=i;s+=x}s",
        "var s=0;for(let i=0;i<500;i++)s+=i;s",
        "function f(){function noop(){}for(var i=0;i<500;i++){noop();if(i===300)return i}}f()",
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();switch(i&1){case 0:s+=1;break;default:s+=2}}s",
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();with({}){s+=1}}s",
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();s+=eval('1')}s",
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();s+=arguments.length}s",
        "function noop(){}var s=0;for(var i=0;i<500;i++){noop();for(var x of [1,2])s+=x}s",
    ] {
        let (value, compiled) = check(source, 1);
        assert!(!compiled, "expected AST fallback for {source}, got {value}");
    }
}

#[test]
fn numeric_second_attempt_beats_osr_and_osr_takes_over_later() {
    // Phase 0: `helper` uses `arguments`, so the numeric VM declines the
    // loop and 150 AST iterations stay below the OSR warmup.
    // Phase 1: `helper` becomes inlinable; the numeric hook fires on the
    // 12th iteration and completes the loop before OSR reaches 200 hits.
    // Phase 2: `helper` becomes non-inlinable again; the remaining hits
    // cross 200 and the loop switches to the compiled OSR continuation.
    let source = r#"
        var phase = typeof phase === 'number' ? phase + 1 : 0;
        var trace = typeof trace === 'string' ? trace : '';
        function helper(x) { return arguments.length + x }
        function loop_run() {
            var s = 0;
            for (var i = 0; i < 150; i++) {
                s += helper(i);
            }
            return s;
        }
        if (phase === 1) helper = function(x) { return x + 1000 };
        var r = loop_run();
        trace += (trace ? ',' : '') + r;
    "#;
    let (off, _) = run(source, QuickMode::Off, 3);
    assert_eq!(off, "11325,161175,11325");

    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_mode_for_test(QuickMode::Auto);
    let mut rt = runtime();
    let program = parse_script(source).unwrap();
    let mut trace = Vec::new();
    for step in 0..3 {
        let value = rt.eval_parsed(&program, 30_000_000).unwrap();
        trace.push(rt.val_to_string(&value));
        if step == 2 {
            assert!(has_compiled(&program), "OSR should compile in phase 2");
        } else {
            assert!(
                !has_compiled(&program),
                "numeric VM must preempt OSR in phase {step}"
            );
        }
    }
    assert_eq!(trace, ["11325", "11325,161175", "11325,161175,11325"]);
    set_mode_for_test(QuickMode::Auto);
}

#[test]
fn numeric_inline_hot_loop_keeps_osr_unpublished() {
    let (value, compiled) = check(
        "function add2(x){return x+2}\
         var s=0;for(var j=0;j<300;j++)s+=add2(j&255);s",
        1,
    );
    assert_eq!(value, "34186");
    assert!(!compiled, "numeric VM should take the loop before OSR warmup");
}

#[test]
fn try_catch_inside_region_when_osr_runs() {
    // `noop` reads `arguments`, so the numeric VM declines the loop and the
    // merged try/catch runs inside the OSR region. The first 200 iterations
    // use the AST try-environment path, the rest the compiled continuation.
    let dead = "function noop(x){return arguments.length+x}\
        var s=0;for(var i=0;i<500;i++){\
        try{if(i%7===0)throw i;noop(0);s+=1}catch(e){s+=e}}s";
    let value = check_osr(dead, 1);
    assert_eq!(value, "18320");

    // Live completion: the completion-tracking Builder path also carries
    // try/catch and its catch binding across the tier switch.
    let live = "function noop(x){return arguments.length+x}\
        var s=0;for(var i=0;i<500;i++){\
        try{if(i%7===0)throw i;noop(0);s+=1}catch(e){s+=e}\
        }";
    let (value, compiled) = check(live, 1);
    assert!(compiled, "live try/catch loop should compile");
    assert_eq!(value, "18320");

    // Catch binding shadowing an outer variable must survive the switch.
    let shadow = "function noop(x){return arguments.length+x}\
        var e=7,s=0;for(var i=0;i<500;i++){\
        try{if(i%7===0)throw i;noop(0);s+=1}catch(e){s+=e}}s+':'+e";
    let value = check_osr(shadow, 1);
    assert_eq!(value, "18320:7");
}

#[test]
fn eval_budget_still_reports_errors() {
    let _lock = MODE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_mode_for_test(QuickMode::Auto);
    let mut rt = runtime();
    let program = parse_script(
        "function noop(){} var s=0;for(var i=0;i<500;i++){noop();s+=i}",
    )
    .unwrap();
    // First call compiles the loop; a later exhausted budget must still
    // surface the interpreter's budget error.
    let _ = rt.eval_parsed(&program, 30_000_000).unwrap();
    let err = rt
        .eval_parsed(&program, 50)
        .expect_err("exhausted budget must throw");
    let text = rt.val_to_string(&err);
    assert!(text.contains("budget"), "{text}");
    set_mode_for_test(QuickMode::Auto);
}
