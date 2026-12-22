//! Repeatable, allocation-sensitive JS workloads on an isolated document.
//! Run with cargo run --locked --release --example js_bench.
use ferrum_html::parse_html;
use ferrum_js::{
    JsRuntime, JsVal,
    parser::parse_script,
    vm::{FallbackReason, FunctionProfile},
};
use ferrum_net::{HttpClient, Url};
use std::{hint::black_box, time::Instant};

fn mode() -> &'static str {
    if std::env::args().any(|a| a == "--profile") {
        "--profile"
    } else if std::env::args().any(|a| a == "--workloads") {
        "--workloads"
    } else {
        ""
    }
}

fn isolated_rt() -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html>"),
        Url::parse("about:blank").unwrap(),
        HttpClient::new(),
    )
}

/// One profiling session over a fixed program: after a warmup pass (which
/// lets the background compiler publish bytecode) report where the remaining
/// wall time went — interpreter tiers with fallback reasons, bytecode,
/// builtins and the numeric VM.
fn profile_session(label: &str, setup: &str, source: &str) {
    let mut rt = isolated_rt();
    rt.eval_script(setup).unwrap();
    let program = parse_script(source).unwrap();
    for _ in 0..40 {
        let _ = rt.eval_parsed(&program, 30_000_000).unwrap();
    }
    rt.set_function_profiling(true);
    rt.collect_garbage();
    let start = Instant::now();
    for _ in 0..40 {
        let _ = rt.eval_parsed(&program, 30_000_000).unwrap();
    }
    let wall_ms = start.elapsed().as_millis();
    let p = rt.take_function_profile();
    rt.set_function_profiling(false);
    println!(
        "{label:26} wall={wall_ms:6}ms interp={:6}ms bytecode={:6}ms builtin={:6}ms numeric={:6}ms",
        p.interpreter.self_ns / 1_000_000,
        p.bytecode.self_ns / 1_000_000,
        p.builtin.self_ns / 1_000_000,
        p.numeric.self_ns / 1_000_000,
    );
    for (idx, cost) in p.fallback.iter().enumerate() {
        if cost.self_ns > 0 {
            println!(
                "    fallback {:?} calls={} self_ms={}",
                FallbackReason::ALL[idx],
                cost.calls,
                cost.self_ns / 1_000_000
            );
        }
    }
    let compiler = &p.compiler;
    if compiler.published > 0 || compiler.rejected.iter().any(|n| *n > 0) {
        println!(
            "    compiler published={} rejected=[{}]",
            compiler.published,
            FallbackReason::ALL
                .iter()
                .zip(compiler.rejected.iter())
                .filter(|(_, n)| **n > 0)
                .map(|(r, n)| format!("{r:?}={n}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    let _ = std::mem::size_of::<FunctionProfile>();
}

fn measure(label: &str, setup: &str, source: &str, expected: f64) {
    match mode() {
        "--workloads" => {
            // Only the fixed ASCII literals below are emitted (JSON Lines).
            println!("[{label:?},{setup:?},{source:?},{expected}]");
            return;
        }
        "--profile" => {
            profile_session(label, setup, source);
            return;
        }
        _ => {}
    }
    let batch = std::env::var("FERRUM_BENCH_BATCH")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| (1..=64).contains(n))
        .unwrap_or(1);
    let mut rt = JsRuntime::new(
        parse_html("<!doctype html>"),
        Url::parse("about:blank").unwrap(),
        HttpClient::new(),
    );
    rt.eval_script(setup).unwrap();
    let program = parse_script(source).unwrap();
    let mut ms = Vec::new();
    for run in 0..11 {
        rt.collect_garbage();
        let start = Instant::now();
        for _ in 0..batch {
            let result = rt.eval_parsed(black_box(&program), 30_000_000).unwrap();
            assert!(
                matches!(result,JsVal::Number(n) if n==expected),
                "{label} {result:?}"
            );
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000. / batch as f64;
        if run >= 2 {
            ms.push(elapsed);
        }
    }
    ms.sort_unstable_by(f64::total_cmp);
    println!(
        "{label:18} median={:9.3}ms min={:9.3}ms checksum={expected}",
        ms[ms.len() / 2],
        ms[0]
    );
}
fn main() {
    // Simulate a timer draining a batch of dependent reads and updates.
    // The consumer must observe each new version, even on the second pass.
    measure(
        "dependent reads",
        concat!(
            "function fresh(c){return c.live || c.next!==void 0}",
            "function touch(c,p){if(fresh(c)&&c.version!==p.version){c.value=p.value+1;c.version=p.version}return c.value}",
            "function link(c,p){return function(){return touch(c,p)}}",
            "var cells=[], work=[], source={value:0,version:0}, last=source;",
            "for(let i=0;i<128;i++){let c={live:true,version:-1,value:0};cells.push(c);work.push(link(c,last));last=c}",
            "function batch(){let s=0;for(let j=0;j<512;j++){source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}return s}"
        ),
        "batch()",
        20971520.,
    );
    measure(
        "branching loops",
        "function branch(n){let s=0;for(let i=0;i<n;i++){if(i&1)continue;s+=i;if(i===90)break}return s}",
        "var total=0;for(var j=0;j<256;j++)total+=branch(128);total",
        529920.,
    );
    measure(
        "nested for-of",
        "var rows=[[1,2,3],[4,5,6]];function scan(rows){let s=0;for(const row of rows){for(const x of row){if(x<2)continue;s+=x}}return s}",
        "var total=0;for(var j=0;j<1024;j++)total+=scan(rows);total",
        20480.,
    );
    measure(
        "repeated loops",
        "function recur(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}",
        "var total=0;for(var j=0;j<4096;j++)total+=recur(24);total",
        1130496.,
    );
    measure(
        "short typed loops",
        "var short=new Uint8Array(32).fill(7);function repeat(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s}",
        "var total=0;for(var j=0;j<4096;j++)total+=repeat(short);total",
        917504.,
    );
    measure(
        "byte reduction",
        "var data=new Uint8Array(131072).fill(3);",
        "var s=0;for(var i=0;i<data.length;i++)s+=data[i];s",
        393216.,
    );
    measure(
        "byte stream",
        r#"function fill(out, len, state){
            for(let i=0; i<len; ++i){
                state^=state<<13; state^=state>>17; state^=state<<5;
                out[i]=state&255;
            }
            let sum=0;
            for(let i=0; i<len; ++i) sum+=out[i];
            return sum;
        } var buffer=new Uint8Array(131072);"#,
        "fill(buffer,131072,372055)",
        16680310.,
    );
    measure(
        "integer sum",
        "function sum(n){let s=0;for(let i=1;i<=n;++i) s+=i;return s}",
        "sum(262144)",
        34359869440.,
    );
    measure(
        "indexed ASCII",
        "function read(s){let sum=0;for(let i=0;i<65536;i++)sum+=s.charCodeAt((i*9)&15);return sum}",
        "read('0123456789abcdef')",
        4595712.,
    );
    measure(
        "append characters",
        "var key='0123456789abcdef',assembled='';",
        "assembled='';for(var i=0;i<16384;i++)assembled+=key.charAt((i*9)&15);assembled.length+assembled.charCodeAt(16383)",
        16439.,
    );
    for (name, collection) in [
        ("dense array", "[]"),
        ("typed array", "new Uint32Array(1024)"),
        ("indexed object", "{}"),
    ] {
        measure(
            name,
            &format!("var a={collection}; for(var j=0;j<1024;j++)a[j]=j;"),
            "var sum=0; for(var i=0;i<131072;i++){sum+=a[i&1023];} sum",
            67043328.,
        );
    }
    measure(
        "object literals",
        "function build(i){return {name:'row',visible:true,x:i,y:i+1,width:i+2,height:22};}",
        "var total=0;for(var k=0;k<16384;k++){var row=build(k);total+=row.width-row.x;}total",
        32768.,
    );
    measure(
        "property writes",
        "var a=[];for(var i=0;i<128;i++)a.push(0);",
        "var n=0;for(var i=0;i<65536;i++){a[i&127]=i;n+=a[i&127];}n",
        2147450880.,
    );
    if mode() != "--profile" {
        return;
    }
    // Small realistic shapes, profiled only: closures over shared state,
    // branching loops, method calls on plain objects, and try/catch around
    // throwing callees. These expose the constructs that still fall back to
    // the AST interpreter after warmup.
    profile_session(
        "micro closure counters",
        "function makeCounter(){let n=0;return function inc(step){n+=step;return n}}\
         var c1=makeCounter(),c2=makeCounter();",
        "var s=0;for(var i=0;i<20000;i++){s+=c1(1);s+=c2(2);}s",
    );
    profile_session(
        "micro branching loop",
        "function classify(n){let odd=0,even=0;\
         for(let i=0;i<n;i++){if(i%3===0)continue;else if(i%5===0){even+=i;if(even>4000)break}odd+=i&1}\
         return odd*2+even}",
        "var t=0;for(var j=0;j<2000;j++)t+=classify(128);t",
    );
    profile_session(
        "micro method calls",
        "function Pt(x,y){this.x=x;this.y=y}\
         Pt.prototype.add=function(o){return this.x+o.x+this.y+o.y};\
         Pt.prototype.scale=function(k){this.x*=k;this.y*=k};\
         var pts=[];for(let i=0;i<64;i++)pts.push(new Pt(i,i));",
        "var s=0;for(var j=0;j<3000;j++){for(var i=0;i<64;i++)s+=pts[i].add(pts[(i+1)&63]);for(var i=0;i<64;i++)pts[i].scale(0.5)}s",
    );
    profile_session(
        "micro try catch",
        "function mayThrow(i){if(i%97===0)throw new Error('probe');return i}\
         function guarded(i){try{return mayThrow(i)}catch(e){return 1}}",
        "var s=0;for(var i=0;i<20000;i++)s+=guarded(i);s",
    );
    profile_session(
        "micro nested arrows",
        "function outer(k){return (a)=>(b)=>a+b+k}\
         var f=[];for(let i=0;i<64;i++)f.push(outer(i)(10));",
        "var s=0;for(var i=0;i<20000;i++)s+=f[i&63](i);s",
    );
}
