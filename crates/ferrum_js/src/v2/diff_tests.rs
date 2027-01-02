//! Differential tests for the v2 bytecode path: every case runs twice —
//! once on the default AST paths (`FERRUM_V2` off) and once with v2 enabled
//! — and the results, thrown values and side-effect journals must match
//! bit-for-bit (plan §4). A rejection is fine: the function then runs wholly
//! on the AST path and the comparison is trivially equal; the random
//! generator sticks to the compiled subset so v2 is genuinely exercised.

use crate::parser::parse_script;
use crate::value::{JsString, JsVal, ObjectKind, ObjId, JsFunction};
use crate::vm::JsRuntime;
use crate::v2::bytecode::Reject;
use crate::v2::exec::V2Frame;
use ferrum_html::parse_html;
use ferrum_net::{HttpClient, Url};
use std::sync::Arc;

fn runtime_with(v2: bool) -> JsRuntime {
    let mut rt = JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    rt.set_v2_mode(v2);
    rt
}

/// Run `source` on both paths and compare the outcome: the final value, the
/// thrown value, and (via the script's own journal) any side effects.
fn run_both(source: &str) {
    let stmts =
        parse_script(source).unwrap_or_else(|e| panic!("corpus must parse: {e}\n{source}"));
    let budget = crate::vm::TASK_STEP_BUDGET;
    let mut off = runtime_with(false);
    let off_out = off.eval_parsed(&stmts, budget);
    let mut on = runtime_with(true);
    let on_out = on.eval_parsed(&stmts, budget);
    let show = |rt: &mut JsRuntime, r: &Result<JsVal, JsVal>| match r {
        Ok(v) => format!("Ok({})", rt.val_to_string(v)),
        Err(v) => format!("Err({})", rt.val_to_string(v)),
    };
    match (&off_out, &on_out) {
        (Ok(a), Ok(b)) => {
            let (sa, sb) = (off.val_to_string(a), on.val_to_string(b));
            assert_eq!(sa, sb, "result mismatch for:\n{source}");
        }
        (Err(a), Err(b)) => {
            let (sa, sb) = (off.val_to_string(a), on.val_to_string(b));
            assert_eq!(sa, sb, "thrown value mismatch for:\n{source}");
        }
        (a, b) => panic!(
            "outcome mismatch for:\n{source}\n off: {}\n on:  {}",
            show(&mut off, a),
            show(&mut on, b)
        ),
    }
}

/// Same, but additionally requires that at least one function actually ran
/// on v2 (the generator produces only compiled-subset syntax).
fn run_both_on_v2(source: &str) {
    run_both(source);
    let stmts =
        parse_script(source).unwrap_or_else(|e| panic!("corpus must parse: {e}\n{source}"));
    let mut on = runtime_with(true);
    // The outcome equality is already checked by `run_both`; generated
    // programs may legitimately throw on both paths. Here we only require
    // that the v2 path actually executed something.
    let _ = on.eval_parsed(&stmts, crate::vm::TASK_STEP_BUDGET);
    assert!(
        on.v2.calls.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "generator program never reached v2:\n{source}"
    );
}

/// Disassembles one compiled function — run with `--nocapture` when
/// debugging differential mismatches.
#[test]
fn debug_disasm() {
    let stmts =
        parse_script("function poly(x){let s=0;for(let i=0;i<5;i++)s=s*x+i;return s}").unwrap();
    let Some(crate::ast::JsStmt::FuncDecl(ast)) = stmts.first() else {
        panic!("expected a function declaration");
    };
    let code = crate::v2::compiler::compile(ast).expect("compiles");
    for (pc, inst) in code.code.iter().enumerate() {
        println!("{pc:4}: {inst:?}");
    }
    println!("registers: {}", code.num_registers);
}

#[test]
fn arithmetic_and_calls_match() {    for src in [
        "function add1(x){return x+1} add1(41)",
        "function add(x,y){return x+y} add(2,40)+add(1.5,0.25)",
        "function poly(x){let s=0;for(let i=0;i<5;i++)s=s*x+i;return s} poly(2)",
        "function sub(x,y){return x-y} sub(3,10)",
        "function m(x){return x*2-1} [m(3),m(2.5),m(-4)].join()",
        "function d(x,y){return x/y} d(7,2)",
        "function r(x,y){return x%y} [r(7,3),r(-7,3),r(7,-3)].join()",
        // Overflow leaves the smi domain, sign of zero is preserved.
        "function big(){return 2147483647+1} big()",
        "function z(){return 0*-1} 1/z()",
        "function zerodiv(){return 1/0} zerodiv()",
        "function nan(){return 0/0} isNaN(nan())",
        // Strict equality and comparisons, including cross-kind.
        "[1===1, 1===1.0, 'a'==='a', 1==='1', null===undefined, NaN===NaN, 0===-0].join()",
        "[2<3, 3<=3, 4>5, 5>=5, 'b'<'a'].join()",
        "[1!==2, 'x'!=='y'].join()",
        // Signed-zero and i32::MIN edge pairs must match the f64 path.
        "[1/(0/-1), 1/(-4%2), (0/-1)===0, (-4%2)===-0].join()",
        "[(-2147483648/-1), (-2147483648%-1)].join()",
        "function f(x){if(x)return 1} [f(false),f(true)].join()",
        "function f(x){if(x){return 1}return 2} [f(0n),f(1n)].join()",
    ] {
        run_both(src);
    }
}

#[test]
fn control_flow_matches() {
    for src in [
        "function f(n){let s=0;for(let i=0;i<n;i++){if(i===3)continue;if(i===7)break;s+=i}return s} [f(0),f(5),f(100)].join()",
        "function f(n){let s=0;let i=0;while(i<n){s+=i;i++}return s} [f(0),f(4),f(9)].join()",
        "function f(n){let s=0;do{s+=n;n--}while(n>0);return s} [f(0),f(3)].join()",
        "outer: for(var i=0;i<5;i++){for(var j=0;j<5;j++){if(j===2)continue outer;if(i===3)break outer}} [i,j].join()",
        "var s='';lbl: for(var i=0;i<3;i++){if(i===1)continue lbl;s+=i} s",
        "function f(){if(true)return 'y';return 'n'} f()",
        "function f(x){if(x>0){if(x>10){return 'big'}return 'pos'}else{return 'neg'}} [f(1),f(11),f(-1),f(0)].join()",
        "var i=0;for(;;){i++;if(i===4)break} i",
        "var s=0;for(var i=0,j=5;i<j;i++,j--){s+=1} [s,i,j].join()",
    ] {
        run_both(src);
    }
}

#[test]
fn assignments_updates_and_properties_match() {
    for src in [
        "var g=1;function f(){g=2;return g} [f(),g].join()",
        "var g=1;function f(){g+=5;g*=2;g-=1;return g} [f(),g].join()",
        "function f(){var x=1;x++;let y=2;++y;return [x,y,x--,--x].join()} f()",
        "function f(){let x=5;return x++ + ++x} f()",
        "function f(){for(let i;;){return i}} f()",
        "function f(){for(let i=0;i<2;i++){let j;}return 'ok'} f()",
        "var o={a:1,b:'x'};function f(){o.a=o.a+1;o['b']=o.b+'!';return [o.a,o.b].join()} [f(),o.a,o.b].join()",
        "var o={n:0};function f(){o.n++;return o.n} [f(),f(),o.n].join()",
        "var a=[1,2,3];function f(){a[1]=a[1]*10;a[0]+=7;return a.join()} [f(),a.join()].join()",
        "function f(){let o={x:1,y:2};let k='y';return o[k]+o.x} f()",
        "var c=10;function f(){c--;return c} [f(),f(),c].join()",
        "var obj={v:1};var keys=['v'];obj[keys[0]]=9;obj.v",
        "function f(o){o.w=5;return o.w} [f({}),f({w:1})].join()",
        // const bindings reject updates at runtime.
        "function f(){const x=1;try{x++;return 'no'}catch(e){return 'const'}} f()",
        // Computed keys with observable conversion convert once for `o[k]++`.
        "var log='';var k={toString:function(){log+='k';return 'p'}};var o={p:5};o[k]++;[log,o.p].join()",
        // Method-call layout must not clobber the receiver register.
        "var r={m:function(){return this.x},x:7};function f(o){return [1,o.m()].join()} f(r)",
        // Nine-argument bridge call goes through the general dispatcher.
        "function s(a,b,c,d,e,f,g,h,i){return a+b+c+d+e+f+g+h+(i||0)} s(1,2,3,4,5,6,7,8,9)",
        // Const update: the numeric conversion (valueOf) runs before the
        // TypeError.
        "var n=0;var o={valueOf:function(){n++;return 1}};function g(ob){const x=ob;x++}try{g(o)}catch(e){}[n].join()",
        // TDZ wins over the const-write error.
        "function f(){x=2;const x=1} try{f()}catch(e){e instanceof ReferenceError}",
        // Strict tail calls stay on the AST trampoline (v2 declines).
        "function f(n){'use strict';if(n===0)return 0;return f(n-1)} f(10000)",
        // Loop-lexical registers never collide with re-evaluated condition
        // temporaries after `continue`.
        "function f(n){var limit=0;while(n>limit){n--;if(n===1)continue;let x=0;}return n} f(2)",
        // String-index reads survive the computed-update bridge.
        "function f(){var s='1';return s[0]++} f()",
        // Mid-execution descriptor sweeps keep long string building correct
        // (the sweep must not drop reachable intermediates).
        "var s='';for(var i=0;i<200;i++){s+='xy'} [s.length, s.charCodeAt(199)].join()",
        // Lone surrogates survive the string-literal pool unchanged.
        "function f(){var s=\"\\uD800\";return s.charCodeAt(0)} f()",
        "function f(){return \"\\uD800\" === \"\\uFFFD\"} f()",
        // Derived-constructor `this` resolves to the instance on each load.
        "class A{};class B extends A{constructor(){super();this.f=()=>this}} var b=new B(); b.f()===b",
    ] {
        run_both(src);
    }
}

#[test]
fn literals_names_and_this_match() {
    for src in [
        "function f(){return {a:1,b:'two',c:true}} var o=f(); [o.a,o.b,o.c].join()",
        "function f(){return [1,'x',[2,3]]} var a=f(); [a[0],a[1],a[2][1]].join()",
        "var g=7;function f(){return g+1} f()",
        "var g=7;function f(){let g=2;return g} [f(),g].join()",
        "function f(){return this} var x={m:f}; typeof x.m()",
        "'use strict';function f(){return this} f() === undefined",
        "function f(s){return 'v='+s} [f('a'),f(1),f(undefined)].join()",
        "function f(){return typeof 1+typeof 'a'+typeof undefined+typeof null} f()",
        "function f(){return -'5'+ +\"3\"} f()",
        "function f(){return !0+!''+!!'x'} f()",
        "function f(){return void 0===undefined} f()",
        "function f(){return ~5+(-(-3))} f()",
    ] {
        run_both(src);
    }
}

#[test]
fn lexical_declarations_match() {
    for src in [
        "function f(){let s='a';{let s='b';{s=s+'c'}}return s} f()",
        "function f(){let x=1;if(true){let x=2;x+=3}return x} f()",
        "function f(){const c=5;let s=0;for(let i=0;i<c;i++)s+=i;return s} f()",
        "function f(){let x;x=1;x=2;return x} f()",
        "var t=0;{var v=1;{v=2}t=v} [t,typeof v].join()",
        "function f(){let s=0;for(let i=0;i<3;i++){let j=i*2;s+=j}return s} f()",
        // TDZ: reading before the declaration throws.
        "function f(){try{return x}catch(e){return 'ref'}let x=1} f()",
        "function f(){x=1;try{return 'no'}catch(e){return 'ref'}let x} f()",
        // Const: re-assignment throws when executed.
        "function f(){const c=1;try{c=2}catch(e){return 'const'}return c} f()",
        "function f(){const c=1;if(false){c=2}return c} f()",
    ] {
        run_both(src);
    }
}

#[test]
fn bridge_calls_and_errors_match() {
    for src in [
        "function f(){return Math.floor(2.7)+Math.max(1,5)} f()",
        "function f(){var a=[3,1,2];a.sort();return a.join()} f()",
        "function f(){return 'ab'.charAt(1)+'ab'.toUpperCase()} f()",
        "function f(){try{null.x}catch(e){return e instanceof TypeError} } f()",
        "function f(){return [1,2,3].map(function(x){return x*2}).join()} f()",
        "function f(){var s=0;[1,2,3].forEach(function(x){s+=x});return s} f()",
        // Not-a-function messages mirror the AST path exactly.
        "var x=5;x()",
        "var o={};o.m()",
        "(1)()",
        "var u=undefined;u.f()",
        // Errors propagate through nested v2 frames.
        "function inner(){return undefinedField} function outer(){return inner()} try{outer()}catch(e){e instanceof ReferenceError}",
        "function boom(){return null.p} function mid(){return boom()} function top(){return mid()} try{top()}catch(e){'caught'}",
    ] {
        run_both(src);
    }
}

#[test]
fn recursion_and_mutual_calls_match() {
    for src in [
        "function fib(n){if(n<2){return n}return fib(n-1)+fib(n-2)} fib(15)",
        "function even(n){if(n===0)return true;return odd(n-1)} function odd(n){if(n===0)return false;return even(n-1)} [even(10),odd(7)].join()",
        "function sum(n){if(n<=0)return 0;return n+sum(n-1)} sum(200)",
    ] {
        run_both(src);
    }
}

#[test]
fn stack_overflow_error_matches() {
    // Deep v2-only recursion must fail with the same RangeError as the AST
    // path (the flat frame stack enforces the same logical depth cap).
    run_both("function f(n){return f(n+1)} try{f(0)}catch(e){e instanceof RangeError}");
}

#[test]
fn stack_trace_includes_v2_frames() {
    // The trace snapshot is taken when the error object is created; both v2
    // frames mirror into `active_calls`, so the rendered `e.stack` must list
    // them with the function names from the source.
    let src = "function inner(){return null.x} function outer(){return inner()} try{outer()}catch(e){e.stack}";
    let stmts = parse_script(src).expect("parses");
    let mut on = runtime_with(true);
    let stack = on
        .eval_parsed(&stmts, crate::vm::TASK_STEP_BUDGET)
        .expect("catches the error");
    let text = on.val_to_string(&stack);
    assert!(text.contains("inner"), "stack missing inner: {text}");
    assert!(text.contains("outer"), "stack missing outer: {text}");
}

// ---------------------------------------------------------------------------
// GC roots: v2 frames must keep referenced objects and descriptors alive
// across a collection, and freed slots must not collide with them.
// ---------------------------------------------------------------------------

fn probe_frame(rt: &mut JsRuntime, obj: ObjId, desc: u32) -> V2Frame {
    let mut f = V2Frame::blank_for_test();
    f.fn_obj = ObjId::new(0);
    f.closure = rt.global_env;
    f.regs = vec![
        crate::v2::NanBox::object(obj.0, false),
        crate::v2::NanBox::heap_ref(desc),
    ];
    f
}

#[test]
fn gc_keeps_v2_frame_values_alive() {
    let mut rt = runtime_with(true);
    // One object referenced ONLY from a v2 register, and one string only
    // referenced through its v2 descriptor.
    rt.eval_script("var probe = {keep: 413};")
        .expect("setup runs");
    let probe = match rt.lookup_ident(rt.global_env, "probe").expect("global") {
        JsVal::Object(id) => id,
        other => panic!("expected object, got {other:?}"),
    };
    // Drop the global binding so the frame is the only root.
    rt.eval_script("var probe; probe = undefined;")
        .expect("unbind runs");
    let s = JsString::from("a descriptor kept alive by a v2 frame");
    let desc = rt.v2.heap.intern_str(&s);
    let frame = probe_frame(&mut rt, probe, desc);
    rt.v2.frames.push(frame);

    // Allocate plenty of garbage, then force a full collection at top level.
    rt.eval_script("var junk=[];for(var i=0;i<300;i++)junk.push({n:i,s:'x'+i});junk=null;")
        .expect("garbage runs");
    rt.collect_garbage();
    rt.eval_script("var junk=[];for(var i=0;i<300;i++)junk.push({n:i,s:'y'+i});junk=null;")
        .expect("more garbage runs");
    rt.collect_garbage();

    // The object survived with its property intact.
    match &rt.heap[probe.0].kind {
        ObjectKind::Ordinary => {}
        other => panic!("probe object kind changed: {other:?}"),
    }
    let kept = rt.get_member_ic(
        &JsVal::Object(probe),
        &JsString::from("keep"),
        &crate::ast::MemberIc::new(),
    ).expect("read keep");
    assert_eq!(off_num(&kept), 413.0, "probe property must survive");
    assert_ne!(
        rt.alloc_plain_obj(),
        probe,
        "a live object's arena slot must never be reused"
    );

    // The descriptor survived: same content, and the slot was not handed out
    // again for a fresh string.
    match rt.v2.heap.to_js(desc) {
        JsVal::Str(back) => assert_eq!(&*back, &*s),
        other => panic!("descriptor changed kind: {other:?}"),
    }
    let fresh = rt.v2.heap.intern_str(&JsString::from("a brand new string after gc"));
    assert_ne!(fresh, desc, "a live descriptor must never be reused");

    // After dropping the frame, the next collection reclaims both.
    rt.v2.frames.clear();
    rt.collect_garbage();
    rt.eval_script("var junk=[];for(var i=0;i<300;i++)junk.push({n:i});junk=null;")
        .expect("garbage runs");
    rt.collect_garbage();
    let fresh2 = rt.v2.heap.intern_str(&JsString::from("a brand new string after gc"));
    // The freed slot may be reused now — the old descriptor is gone either
    // way; interning the same content must not resurrect stale data.
    match rt.v2.heap.to_js(fresh2) {
        JsVal::Str(back) => assert_eq!(&*back, "a brand new string after gc"),
        other => panic!("descriptor changed kind: {other:?}"),
    }
}

fn off_num(v: &JsVal) -> f64 {
    match v {
        JsVal::Number(n) => *n,
        other => panic!("expected number, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Random differential corpus
// ---------------------------------------------------------------------------

/// Tiny deterministic LCG (splitmix64 finalizer) — no external crates.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn small(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as u64) as i32
    }
}

/// Generates a whole program in the compiled subset: two helper functions
/// over numeric expressions, bounded loops, calls and a string journal that
/// the two paths must produce identically.
fn generate_program(rng: &mut Rng) -> String {
    let mut fns = Vec::new();
    for f in 0..2 {
        let mut body = String::new();
        body.push_str(&format!("var s = {};\n", rng.small(-5, 5)));
        let stmts = 2 + rng.below(4);
        for _ in 0..stmts {
            body.push_str(&gen_stmt(rng, f, 0));
        }
        body.push_str("return s;\n");
        fns.push(format!(
            "function f{f}(p0, p1) {{\n{body}}}\n"
        ));
    }
    let mut calls = String::new();
    let n = 2 + rng.below(3);
    for _ in 0..n {
        let f = rng.below(2) as usize;
        let (a, b) = (rng.small(-6, 9), rng.small(-6, 9));
        calls.push_str(&format!("log = log + f{f}({a},{b}) + ',';\n"));
    }
    format!(
        "var log = '';\n{}\n{}\nlog",
        fns.join("\n"),
        calls
    )
}

fn gen_expr(rng: &mut Rng, f: usize, depth: u32) -> String {
    if depth >= 3 {
        // Leaves: parameters and small literals.
        return match rng.below(3) {
            0 => "p0".to_string(),
            1 => "p1".to_string(),
            _ => rng.small(-9, 9).to_string(),
        };
    }
    match rng.below(7) {
        0 => {
            let (l, r) = (gen_expr(rng, f, depth + 1), gen_expr(rng, f, depth + 1));
            format!("({l} + {r})")
        }
        1 => {
            let (l, r) = (gen_expr(rng, f, depth + 1), gen_expr(rng, f, depth + 1));
            format!("({l} - {r})")
        }
        2 => {
            let (l, r) = (gen_expr(rng, f, depth + 1), gen_expr(rng, f, depth + 1));
            format!("({l} * {r})")
        }
        3 => {
            // Division with an always-positive divisor keeps both paths
            // on identical IEEE semantics without zero-div branches.
            let l = gen_expr(rng, f, depth + 1);
            format!("({l} / (p1*p1 + 1))")
        }
        4 => {
            let l = gen_expr(rng, f, depth + 1);
            format!("({l} % (p0*p0 + 2))")
        }
        5 => {
            let (l, r) = (gen_expr(rng, f, depth + 1), gen_expr(rng, f, depth + 1));
            let op = ["<", "<=", ">", ">="][rng.below(4) as usize];
            // Number(...) instead of a ternary: the compiled subset has no
            // ternary yet, and the generator must stay inside it.
            format!("Number({l} {op} {r}).toString()")
        }
        _ => {
            // Nested call of the other function.
            let other = 1 - f;
            let a = gen_expr(rng, f, depth + 1);
            let b = gen_expr(rng, f, depth + 1);
            format!("f{other}(({a})|0, ({b})|0)")
        }
    }
}

fn gen_stmt(rng: &mut Rng, f: usize, depth: u32) -> String {
    let pad = "  ".repeat(depth as usize + 2);
    // Loop counters carry the nesting depth in their names: a nested
    // `var w = 0` for a different depth must never reset an outer loop's
    // counter, which would make the generated program loop forever.
    let w = format!("w{depth}");
    let br = format!("br{depth}");
    let k = format!("k{depth}");
    let i = format!("i{depth}");
    if depth >= 2 {
        return format!("{pad}s = s + ({}) * 1;\n", gen_expr(rng, f, depth + 1));
    }
    match rng.below(5) {
        0 => format!("{pad}s = s + ({});\n", gen_expr(rng, f, depth + 1)),
        1 => {
            let inner = gen_stmt(rng, f, depth + 1);
            let n = 1 + rng.below(4);
            format!("{pad}for (let {i} = 0; {i} < {n}; {i}++) {{\n{inner}{pad}}}\n")
        }
        2 => {
            let inner = gen_stmt(rng, f, depth + 1);
            format!("{pad}var {w} = 0;\n{pad}while ({w} < 3) {{\n{inner}{pad}  {w} = {w} + 1;\n{pad}}}\n")
        }
        3 => {
            let cond = gen_cond(rng, f);
            let then = gen_stmt(rng, f, depth + 1);
            let els = gen_stmt(rng, f, depth + 1);
            format!("{pad}if ({cond}) {{\n{then}{pad}}} else {{\n{els}{pad}}}\n")
        }
        _ => {
            let inner = gen_stmt(rng, f, depth + 1);
            let n = 1 + rng.below(3);
            format!(
                "{pad}var {br} = 0;\n{pad}for (var {k} = 0; {k} < {n}; {k}++) {{\n{inner}{pad}  {br} = {br} + 1;\n{pad}  if ({br} === 2) break;\n{pad}}}\n{pad}s = s + {br};\n"
            )
        }
    }
}

fn gen_cond(rng: &mut Rng, f: usize) -> String {
    let l = gen_expr(rng, f, 2);
    let r = rng.small(-9, 9);
    let op = ["<", "<=", ">", ">="][rng.below(4) as usize];
    format!("Number({l}) {op} {r}")
}

#[test]
fn random_programs_match_across_paths() {
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    for _case in 0..120 {
        let src = generate_program(&mut rng);
        run_both_on_v2(&src);
    }
}

#[test]
fn compile_rejections_fall_back_cleanly() {
    // Everything here is outside the compiled subset; with v2 enabled the
    // functions must run wholly on the AST path with identical results.
    for src in [
        "function f(a,b){return a&&b} [f(1,2),f(0,2),f(1,0)].join()",
        "function f(a){return a?'y':'n'} [f(1),f(0)].join()",
        "var s=0;try{s+=1}catch(e){s+=2}finally{s+=3} s",
        "function g(){throw 'x'} var out='';try{g()}catch(e){out=e} out",
        "function f(){switch(2){case 2:return 'two'} } f()",
        "var s='';for(var v of [1,2]){s+=v} s",
        "function mk(){var n=0;return function(){n+=1;return n}} var c=mk(); [c(),c()].join()",
        "function f(){return [1,2,...[3]]} f().join()",
        "function f(a,b){b=b||1;return a+b} [f(1,0),f(2)].join()",
        "function f(){return new Date(0).getTime()} f() === 0 || typeof f()",
        "function f(){return arguments.length} f(1,2,3)",
        "var o={get g(){return 5}}; o.g",
        "function f(){return `t${1+1}pl`} f()",
        "function f(){return 2**10} f()",
        "function f(){return {k:1,__proto__:null}} Object.getPrototypeOf(f())",
    ] {
        run_both(src);
    }
}

#[test]
fn compiled_flag_survives_repeat_calls() {
    // The cache lives on the FunctionAst: a second call must reuse the
    // compiled code and produce the same answer. The body avoids the
    // `fast_num` numeric shortcut on purpose — that micro-path returns
    // before the v2 hook and would leave the cache untouched.
    let mut rt = runtime_with(true);
    rt.eval_script("function add(x){let t=x+1;return t}").expect("def");
    for _ in 0..3 {
        let v = rt.eval_script("add(41)").expect("call");
        assert_eq!(rt.val_to_string(&v), "42");
    }
    let add = match rt.lookup_ident(rt.global_env, "add").expect("global") {
        JsVal::Object(id) => id,
        other => panic!("expected function, got {other:?}"),
    };
    let ObjectKind::Function(JsFunction::User { ast, .. }) = &rt.heap[add.0].kind else {
        panic!("expected user function");
    };
    let ast: Arc<_> = std::sync::Arc::clone(ast);
    let state = match ast.v2.get() {
        None => "not compiled".to_string(),
        Some(Ok(_)) => "compiled".to_string(),
        Some(Err(reason)) => {
            let name = Reject::from_u8(*reason).map_or("unknown", Reject::name);
            format!("rejected: {name}")
        }
    };
    let cov = rt.v2_coverage();
    assert!(
        matches!(ast.v2.get(), Some(Ok(_))),
        "cache must be set (state: {state}, v2 calls: {}, bridge: {})",
        cov.calls,
        cov.bridge_calls
    );
}

#[test]
fn name_hints_match_the_ast_errors() {
    // Ident callee, member callee and expression callee produce the same
    // "not a function" wording on both paths (covered by run_both, pinned
    // here explicitly because quick uses a different `.m` form).
    for (src, needle) in [
        ("var nm=5;nm()", "nm is not a function"),
        ("var o={};o.prop()", "prop is not a function"),
        ("(0, 1)()", "<expr> is not a function"),
    ] {
        let stmts = parse_script(src).expect("parses");
        let mut off = runtime_with(false);
        let err_off = off
            .eval_parsed(&stmts, crate::vm::TASK_STEP_BUDGET)
            .expect_err("throws");
        let text = off.val_to_string(&err_off);
        assert!(text.contains(needle), "{src}: {text}");
        run_both(src);
    }
}

#[test]
fn expanded_syntax_runs_on_v2_and_matches_ast() {
    let cases = [
        // Ternary conditional
        "function pick(a,b,c){return a?b:c} [pick(1,'y','n'),pick(0,'y','n'),pick('',1,2)].join()",
        // Short-circuit logical operators (value preservation + laziness)
        "var hits=0;function step(b){hits+=1;return b} function lg(a,b){hits=0;return [a&&step(b),a||step(b),a??step(b),hits].join()} [lg(0,5),lg(1,5),lg(null,5),lg(undefined,5)].join('|')",
        // Compound logical assignment (const short-circuit must NOT throw)
        "function la(a){let x=a;let y=a;let z=a;x&&=9;y||=7;z??=3;return [x,y,z].join()} function constsc(){const c=0;c&&=1;const d=5;d||=2;const e=7;e??=3;return [c,d,e].join()} [la(0),la(2),la(null),la(''),constsc()].join('|')",
        // Throw + try/catch (with and without binding, nested handlers)
        "function tc(x){try{try{if(x>0)throw 'boom:'+x;return 'ok'}catch(e){if(x===2)throw e+'!';return 'in:'+e}}catch(outer){return 'out:'+outer}} [tc(0),tc(1),tc(2)].join('|')",
        "function opt(x){try{if(x)throw 1;return 2}catch{return 3}} [opt(0),opt(1)].join()",
        // Cross-frame v2 -> v2 exception unwinding
        "function leaf(x){if(x)throw 'deep';return 42} function mid(x){return leaf(x)} function top(x){try{return mid(x)}catch(e){return 'caught:'+e}} [top(false),top(true)].join()",
        // Switch: strict equality, fallthrough, default in the middle, shared let, break/continue
        "function sw(v){let out='';switch(v){case 1:out+='a';case '1':out+='b';break;default:out+='d';break;case 2:out+='c';}return out} [sw(1),sw('1'),sw(2),sw(9)].join('|')",
        "function swloop(n){let s=0;for(let i=0;i<n;i++){switch(i){case 1:continue;case 3:break;default:s+=i;}s+=10}return s} swloop(5)",
        "function swlabel(){let s=0;outer:switch(2){case 2:s=1;break outer;s=9}return s} swlabel()",
        // Codex r4-5: rejected const writes (incl. ||=) leave original binding intact; TDZ ReferenceError beats TypeError
        "function ckeep(){const x=0;try{x||=2}catch{} return x} function cassign(){const x=0;try{x=5}catch{} return x} function ctdz(){let k='';try{x=1}catch(e){k=e.name} const x=2; return k+':'+x} [ckeep(),cassign(),ctdz()].join('|')",
    ];
    for src in cases {
        run_both_on_v2(src);
    }
}

#[test]
fn member_ic_slots_populate_on_v2_property_access() {
    let mut rt = runtime_with(true);
    rt.eval_script(
        "function step(o){o.x = o.x + 1; o.x++; return o.x} var box = { x: 10 };",
    )
    .expect("setup");
    for _ in 0..3 {
        let _ = rt.eval_script("step(box)").expect("call");
    }
    let val = rt.eval_script("box.x").expect("read");
    assert_eq!(rt.val_to_string(&val), "16");

    let step_fn = match rt.lookup_ident(rt.global_env, "step").expect("step") {
        JsVal::Object(id) => id,
        other => panic!("expected function, got {other:?}"),
    };
    let ObjectKind::Function(JsFunction::User { ast, .. }) = &rt.heap[step_fn.0].kind else {
        panic!("expected user function");
    };
    let code = match ast.v2.get() {
        Some(Ok(code)) => Arc::clone(code),
        other => panic!("expected compiled v2 function, got {other:?}"),
    };
    assert!(
        !code.member_ics.is_empty(),
        "property access sites must allocate persistent MemberIc slots"
    );
    assert!(
        code.member_ics.iter().any(|ic| ic.load() != 0),
        "at least one MemberIc slot must populate after repeated shaped accesses"
    );
}

#[test]
fn strict_tail_calls_in_conditional_and_logical_positions_decline_v2() {
    for src in [
        "function f(n){'use strict';return n===0?0:f(n-1)} f(10000)",
        "function f(n){'use strict';return n>0&&f(n-1)} f(10000)",
        "function f(n){'use strict';return n===0||f(n-1)} f(10000)",
        "function f(n){'use strict';return (n===0?0:null)??f(n-1)} f(10000)",
    ] {
        let mut rt = runtime_with(true);
        let val = rt.eval_script(src).expect("strict tail call must not overflow");
        assert!(
            matches!(val, JsVal::Number(0.0) | JsVal::Bool(false) | JsVal::Bool(true)),
            "unexpected result for {src}: {val:?}"
        );
    }
}

#[test]
fn v2_catch_receives_recovery_budget_after_exhaustion() {
    let stmts = parse_script("function f(){try{for(;;){}}catch(e){return 'caught'}} f()")
        .expect("parses");
    let mut rt = runtime_with(true);
    let val = rt
        .eval_parsed(&stmts, 4096)
        .expect("catch grace must let recovery body execute");
    assert_eq!(rt.val_to_string(&val), "caught");
}
