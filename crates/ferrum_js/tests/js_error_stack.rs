//! `Error` stack capture semantics and the cost of creating (usually caught)
//! errors whose `.stack` is never read. The snapshot must freeze names,
//! origins and positions at throw time; only the text rendering is lazy.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
use std::{hint::black_box, time::Instant};

fn js_rt() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html>"),
        Url::parse("https://stack.example/").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let val = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("JS error: {e}\nin:\n{code}"));
    rt.val_to_string(&val)
}

#[test]
fn stack_snapshot_freezes_names_at_creation() {
    let mut rt = js_rt();
    // The own `name` property is assigned after the error exists but before
    // `.stack` is read. The rendered frame must keep the creation-time name.
    let out = eval(
        &mut rt,
        r#"
        function probe() {
            const e = new Error('snap');
            probe.name = 'renamed';
            return e.stack;
        }
        probe();
    "#,
    );
    assert!(out.contains("at probe ("), "expected creation-time name, got:\n{out}");
    assert!(!out.contains("renamed"), "stack observed a later rename:\n{out}");
}

#[test]
fn stack_is_stable_across_repeated_reads() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        const e = new Error('r');
        const first = e.stack;
        const second = e.stack;
        first === second && first.startsWith('Error: r\n    at ');
    "#,
    );
    assert_eq!(out, "true", "repeated .stack reads must be identical");
}

#[test]
fn caught_error_stack_renders_real_frames() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
        function thrower() { throw new Error('same'); }
        function catcher() { try { thrower(); } catch (e) { return e.stack; } }
        function maker() { return new Error('same').stack; }
        const caught = catcher();
        const direct = maker();
        caught.startsWith('Error: same\n    at thrower (https://stack.example/')
            && direct.startsWith('Error: same\n    at maker (https://stack.example/')
            && caught.includes('\n    at catcher (https://stack.example/')
            && direct.includes('\n    at maker (https://stack.example/');
    "#,
    );
    assert_eq!(out, "true", "caught and direct stacks must render real frames");
}

fn median_ms(rt: &mut JsRuntime, setup: &str, source: &str, batch: usize) -> f64 {
    rt.eval_script(setup).unwrap();
    let program = ferrum_js::parser::parse_script(source).unwrap();
    let mut ms = Vec::new();
    for run in 0..11 {
        rt.collect_garbage();
        let start = Instant::now();
        for _ in 0..batch {
            let result = rt.eval_parsed(black_box(&program), 30_000_000).unwrap();
            black_box(result);
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000. / batch as f64;
        if run >= 2 {
            ms.push(elapsed);
        }
    }
    ms.sort_unstable_by(f64::total_cmp);
    ms[ms.len() / 2]
}

#[test]
#[ignore = "benchmark: cargo test --release -p ferrum_js --test js_error_stack -- --ignored --nocapture"]
fn bench_error_creation_costs() {
    // The error is constructed inside lvl(0) so the snapshot is captured at
    // the advertised stack depth, not at the trial frame.
    let scenarios: [(&str, &str, &str, usize); 4] = [
        (
            "shallow new Error",
            "",
            r#"var sink;for(var i=0;i<200000;i++){sink=new Error('x');}"#,
            3,
        ),
        (
            "throw+catch depth 12",
            concat!(
                "function lvl(n){if(n===0)throw new Error('deep');lvl(n-1)}",
                "function trial(){try{lvl(12)}catch(e){return e}}"
            ),
            r#"var sink;for(var i=0;i<20000;i++){sink=trial();}"#,
            3,
        ),
        (
            "throw+catch depth 32",
            concat!(
                "function lvl(n){if(n===0)throw new Error('deep');lvl(n-1)}",
                "function trial(){try{lvl(32)}catch(e){return e}}"
            ),
            r#"var sink;for(var i=0;i<10000;i++){sink=trial();}"#,
            3,
        ),
        (
            "throw+catch with stack read",
            concat!(
                "function lvl(n){if(n===0)throw new Error('deep');lvl(n-1)}",
                "function trial(){try{lvl(12)}catch(e){return e.stack.length}}"
            ),
            r#"var sink;for(var i=0;i<20000;i++){sink=trial();}"#,
            3,
        ),
    ];
    for (label, setup, source, batch) in scenarios {
        let mut rt = js_rt();
        let ms = median_ms(&mut rt, setup, source, batch);
        println!("{label:28} median={ms:9.3}ms");
    }
}

#[test]
fn stack_positions_are_current_at_error_creation() {
    let mut rt = js_rt();
    let out = eval(
        &mut rt,
        r#"
function inner() {
    const e = new Error('pos');
    return e.stack;
}
function outer() {
    const pad = 1;
    return inner();
}
outer();
"#,
    );
    assert!(
        out.contains("at inner (https://stack.example/:3:"),
        "inner frame must point at the `new Error` line:\n{out}"
    );
    assert!(
        out.contains("at outer (https://stack.example/:8:"),
        "outer frame must point at its current call line:\n{out}"
    );
}
