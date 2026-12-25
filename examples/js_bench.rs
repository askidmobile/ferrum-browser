//! Repeatable, allocation-sensitive JS workloads on an isolated document.
//! Run with cargo run --locked --release --example js_bench.
use ferrum_html::parse_html;
use ferrum_js::{
    JsRuntime, JsVal,
    parser::parse_script,
    value::{ObjectKind, PromiseState},
    vm::{FallbackReason, FunctionProfile},
};
use ferrum_net::{HttpClient, Url};
use std::{hint::black_box, time::Instant};

// Async workloads return a pending promise. Both runners must observe the
// completed result inside the timed window: this runner drains microtasks
// and reads the fulfilled value; js_compare awaits each eval.
fn settle(rt: &mut JsRuntime, label: &str, result: JsVal) -> JsVal {
    let JsVal::Object(pid) = result else {
        return result;
    };
    if !matches!(
        rt.heap.get(pid.0).map(|cell| &cell.kind),
        Some(ObjectKind::Promise(_))
    ) {
        return result;
    }
    rt.drain_microtasks();
    match &rt.heap[pid.0].kind {
        ObjectKind::Promise(data) => match &data.state {
            PromiseState::Fulfilled(v) => v.clone(),
            PromiseState::Rejected(v) => panic!("{label}: rejected with {v:?}"),
            PromiseState::Pending => panic!("{label}: promise did not settle"),
        },
        _ => unreachable!(),
    }
}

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
/// wall time went - interpreter tiers with fallback reasons, bytecode,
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
    // Coverage covers the measured passes only: warmup already published
    // whatever the tier was going to compile.
    let coverage_on = ferrum_js::vm::coverage_enabled();
    let _ = ferrum_js::vm::take_coverage();
    let start = Instant::now();
    for _ in 0..40 {
        let _ = rt.eval_parsed(&program, 30_000_000).unwrap();
    }
    let wall_ms = start.elapsed().as_millis();
    let p = rt.take_function_profile();
    rt.set_function_profiling(false);
    if coverage_on {
        let coverage = ferrum_js::vm::format_coverage(&ferrum_js::vm::take_coverage());
        println!("{label:26} {}", coverage.replace('\n', "\n  "));
    }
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
    let heap_mode = std::env::args().any(|a| a == "--heap-stats");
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
    if heap_mode {
        // Allocation profile without core hooks: arena growth across
        // back-to-back evals. This is a LOWER BOUND on allocations, not an
        // exact count: slots recycled via the freelist and implicit
        // collecting drains between jobs do not grow `heap.len()`. The
        // sweep afterwards truncates the arena to the last live slot,
        // which bounds the post-GC footprint from above. The exact
        // post-GC breakdown (properties, strings, arrays, envs, deferred
        // queue) comes from the runtime's heap accounting.
        rt.collect_garbage();
        let before = rt.heap.len();
        let evals = 4;
        for _ in 0..evals {
            let result = rt.eval_parsed(&program, 30_000_000).unwrap();
            let result = settle(&mut rt, label, result);
            assert!(
                matches!(result, JsVal::Number(n) if n == expected),
                "{label} {result:?}"
            );
        }
        let per_eval = (rt.heap.len() - before) / evals;
        rt.collect_garbage();
        let memory = rt.heap_memory_stats();
        println!(
            "{label:18} arena_growth/eval={per_eval:6} slots_after_gc={:6} arena_bytes_after_gc={} heap_pages={} live_objects={} heap_bytes={} object_bytes={} prop_bytes={} string_bytes={} array_bytes={} env_bytes={} other_bytes={} deferred_bytes={}",
            rt.heap.len(),
            rt.heap.len() * std::mem::size_of::<ferrum_js::value::JsObject>(),
            memory.heap_pages,
            memory.live_objects,
            memory.total_bytes,
            memory.object_bytes,
            memory.prop_bytes,
            memory.string_bytes,
            memory.array_bytes,
            memory.env_bytes,
            memory.other_bytes,
            memory.deferred_bytes,
        );
        return;
    }
    let mut ms = Vec::new();
    for run in 0..11 {
        rt.collect_garbage();
        let start = Instant::now();
        for _ in 0..batch {
            let result = rt.eval_parsed(black_box(&program), 30_000_000).unwrap();
            let result = settle(&mut rt, label, result);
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
    if let Ok(value) = std::env::var("FERRUM_QUICK_MODE")
        && ferrum_js::vm::QuickMode::parse(&value).is_none()
    {
        eprintln!("Unknown FERRUM_QUICK_MODE value '{value}' (expected auto, off or force)");
        std::process::exit(78);
    }
    if !std::env::args().any(|a| a == "--workloads") {
        println!("quick mode: {:?}", ferrum_js::vm::quick_mode());
    }
    if std::env::args().any(|a| a == "--heap-stats") {
        // Object counts and arena bytes per workload; the value/property
        // sizes below set the budgets for the v2 value and shapes work.
        use ferrum_js::value::{JsObject, JsString, PropSlot, Slots};
        println!(
            "sizes: JsVal={} JsString={} JsObject={} PropSlot={} prop_entry={} slots={}",
            std::mem::size_of::<JsVal>(),
            std::mem::size_of::<JsString>(),
            std::mem::size_of::<JsObject>(),
            std::mem::size_of::<PropSlot>(),
            std::mem::size_of::<(JsString, PropSlot)>(),
            std::mem::size_of::<Slots<PropSlot>>(),
        );
    }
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

    // --- objects: property access, shapes, methods, accessors, prototypes ---
    measure(
        "obj field mono",
        concat!(
            "function make(i){return {x:i,y:i+1,tag:'t'}};",
            "var objs=[];for(var i=0;i<256;i++)objs.push(make(i));"
        ),
        "var s=0;for(var j=0;j<32768;j++)s+=objs[j&255].x;s",
        4177920.,
    );
    measure(
        "obj field poly2",
        concat!(
            "function makeA(i){return {x:i,pad:i+1}};",
            "function makeB(i){return {p1:i+2,p2:i+3,x:i}};",
            "var items=[];for(var i=0;i<512;i++)items.push(i&1?makeB(i):makeA(i));"
        ),
        "var s=0;for(var j=0;j<32768;j++)s+=items[j&511].x;s",
        8372224.,
    );
    measure(
        "obj field poly5",
        concat!(
            "function k0(i){return {x:i}};",
            "function k1(i){return {a:i,x:i}};",
            "function k2(i){return {b:i,c:i,x:i}};",
            "function k3(i){return {x:i,d:i,e:i}};",
            "function k4(i){return {f:i,g:i,x:i,h:i}};",
            "var items=[];",
            "for(var i=0;i<512;i++){var m=i%5;",
            "items.push(m===0?k0(i):m===1?k1(i):m===2?k2(i):m===3?k3(i):k4(i))}"
        ),
        "var s=0;for(var j=0;j<32768;j++)s+=items[j&511].x;s",
        8372224.,
    );
    measure(
        "obj add fields",
        "",
        "var s=0;for(var j=0;j<16384;j++){var o={a:j,b:j+1};o.c=j+2;o.d=j+3;s+=o.d}s",
        134258688.,
    );
    measure(
        "method mono",
        concat!(
            "function P(v){this.v=v}",
            "P.prototype.step=function(d){return this.v+d};",
            "var objs=[];for(var i=0;i<256;i++)objs.push(new P(i));"
        ),
        "var s=0;for(var j=0;j<16384;j++)s+=objs[j&255].step(2);s",
        2121728.,
    );
    measure(
        "method mega",
        concat!(
            "function K0(v){this.v=v}K0.prototype.step=function(d){return this.v+d+0};",
            "function K1(v){this.v=v}K1.prototype.step=function(d){return this.v+d+1};",
            "function K2(v){this.v=v}K2.prototype.step=function(d){return this.v+d+2};",
            "function K3(v){this.v=v}K3.prototype.step=function(d){return this.v+d+3};",
            "function K4(v){this.v=v}K4.prototype.step=function(d){return this.v+d+4};",
            "function K5(v){this.v=v}K5.prototype.step=function(d){return this.v+d+5};",
            "function K6(v){this.v=v}K6.prototype.step=function(d){return this.v+d+6};",
            "function K7(v){this.v=v}K7.prototype.step=function(d){return this.v+d+7};",
            "var kinds=[K0,K1,K2,K3,K4,K5,K6,K7],items=[];",
            "for(var i=0;i<512;i++){var C=kinds[i&7];items.push(new C(i))}"
        ),
        "var s=0;for(var j=0;j<16384;j++)s+=items[j&511].step(2);s",
        4276224.,
    );
    measure(
        "obj getters",
        concat!(
            "function G(v){this._v=v}",
            "Object.defineProperty(G.prototype,'v',{get:function(){return this._v+1},",
            "set:function(x){this._v=x-1}});"
        ),
        concat!(
            "var s=0;for(var j=0;j<16384;j++){var o=new G(j);s+=o.v;",
            "o.v=j+1;s+=o.v}s"
        ),
        268451840.,
    );
    measure(
        "proto super",
        concat!(
            "class B{gain(){return 2}}",
            "class D extends B{constructor(v){super();this.v=v}",
            "gain(){return super.gain()+this.v}}",
            "var items=[];for(var i=0;i<256;i++)items.push(new D(i));"
        ),
        "var s=0;for(var j=0;j<16384;j++)s+=items[j&255].gain();s",
        2121728.,
    );

    // --- functions and calls ---
    measure(
        "call short fn",
        "function add1(x){return x+1}",
        "var s=0;for(var j=0;j<65536;j++)s+=add1(j&255);s",
        8421376.,
    );
    measure(
        "closures",
        "function counter(base){var n=base;return function(){n+=1;return n}}",
        "var s=0;for(var j=0;j<16384;j++){var c=counter(j);s+=c()+c()}s",
        268468224.,
    );
    measure(
        "recursion",
        "function fib(n){return n<2?n:fib(n-1)+fib(n-2)}",
        "fib(21)+fib(20)",
        17711.,
    );
    measure(
        "try catch hot",
        "",
        "var s=0;for(var j=0;j<65536;j++){try{s+=j&255}catch(e){s-=1}}s",
        8355840.,
    );
    measure(
        "throw catch",
        "",
        "var s=0;for(var j=0;j<8192;j++){try{if(j&1)throw j;s+=2}catch(e){s+=e}}s",
        16785408.,
    );

    // --- strings ---
    measure(
        "str concat",
        "",
        "var s=0;for(var j=0;j<16384;j++){var t='a'+(j&1023)+'b'+(j&7);s+=t.length}s",
        96928.,
    );
    measure(
        "str charcode wide",
        // Greek letters via escapes keep the emitted workload literal ASCII.
        "var w='\\u03b1\\u03b2\\u03b3\\u03b4\\u03b5\\u03b6\\u03b7\\u03b8\\u03b9\\u03ba\\u03bb\\u03bc\\u03bd\\u03be\\u03bf\\u03c0';",
        "var s=0;for(var j=0;j<524288;j++)s+=w.charCodeAt(j&15);s",
        499384320.,
    );
    measure(
        "str indexof",
        "var text='abracadabra-sim-salam-'.repeat(32);",
        concat!(
            "var s=0;for(var j=0;j<4096;j++){var f=(j&255)*2;",
            "s+=text.indexOf('salam',f)+text.indexOf('zork',f)}s"
        ),
        1081536.,
    );
    measure(
        "str split join",
        "var csv='id,kind,flags,meta,value';",
        "var s=0;for(var j=0;j<8192;j++){var p=csv.split(',');s+=p.length+p.join('|').length}s",
        237568.,
    );
    measure(
        "num to str",
        "",
        concat!(
            "var s=0;for(var j=0;j<16384;j++){var t=(j&4095).toString(16);",
            "var u=''+(j&1023);s+=t.length+u.length}s"
        ),
        95840.,
    );
    measure(
        "str to num",
        "var nums=[];for(var i=0;i<256;i++)nums.push(''+(i*37));",
        "var s=0;for(var j=0;j<16384;j++)s+=+nums[j&255];s",
        77291520.,
    );

    // --- built-ins ---
    measure(
        "regexp exec",
        concat!(
            "var rex=/([a-z]+)(\\d+)/;",
            "var inputs=[];for(var i=0;i<64;i++)inputs.push('item'+(i*13)+'tag');"
        ),
        concat!(
            "var s=0;for(var j=0;j<4096;j++){var m=rex.exec(inputs[j&63]);",
            "s+=m.index+m[1].length+m[2].length*3}s"
        ),
        51520.,
    );
    measure(
        "json small objs",
        r#"var ptpl='{"id":7,"name":"row","tags":["a","b"],"score":12}';"#,
        concat!(
            "var s=0;for(var j=0;j<2048;j++){var o=JSON.parse(ptpl);s+=o.id+o.tags.length;",
            "var t=JSON.stringify(o);s+=t.length}s"
        ),
        118784.,
    );
    measure(
        "map insert get",
        "",
        "var s=0;var m=new Map();for(var i=0;i<4096;i++)m.set(i,i*3);for(var i=0;i<4096;i++)s+=m.get(i);s",
        25159680.,
    );
    measure(
        "set add has",
        "",
        concat!(
            "var s=0;var st=new Set();for(var i=0;i<4096;i++)st.add(i);",
            "for(var i=0;i<4096;i++){if(st.has(i))s+=i}",
            "for(var i=4096;i<8192;i++){if(!st.has(i))s+=1}s"
        ),
        8390656.,
    );
    measure(
        "array filter",
        "var arr=[];for(var i=0;i<8192;i++)arr.push(i&1023);",
        concat!(
            "var s=0;for(var r=0;r<4;r++){var f=arr.filter(function(x){return (x&7)===3});",
            "for(var i=0;i<f.length;i++)s+=f[i]}s"
        ),
        2093056.,
    );
    measure(
        "obj array sumfield",
        "var rows=[];for(var i=0;i<2048;i++)rows.push({v:i&511,w:(i*3&7)+1});",
        "var s=0;for(var r=0;r<16;r++)s+=rows.reduce(function(a,o){return a+o.v*o.w},0);s",
        37748736.,
    );
    measure(
        "date utc",
        "",
        concat!(
            "var s=0;for(var j=0;j<4096;j++){",
            "var d=new Date(1704067200000+j*3600000);",
            "s+=d.getUTCDate()*100+d.getUTCHours()}s"
        ),
        6219040.,
    );

    // --- typed arrays ---
    measure(
        "i32 sum",
        "var i32=new Int32Array(1048576);for(var i=0;i<1048576;i++)i32[i]=i&65535;",
        "var s=0;for(var r=0;r<8;r++)for(var i=0;i<1048576;i++)s+=i32[i];s",
        274873712640.,
    );
    measure(
        "f64 sum",
        "var f64=new Float64Array(1048576);for(var i=0;i<1048576;i++)f64[i]=(i&1023)*0.5;",
        "var s=0;for(var r=0;r<8;r++)for(var i=0;i<1048576;i++)s+=f64[i];s",
        2145386496.,
    );
    measure(
        "ta mul",
        concat!(
            "var N=262144;var ta=new Int32Array(N),tb=new Int32Array(N),tout=new Int32Array(N);",
            "for(var i=0;i<N;i++){ta[i]=i&1023;tb[i]=1023-(i&1023)}"
        ),
        concat!(
            "var s=0;for(var r=0;r<4;r++)for(var i=0;i<N;i++)tout[i]=ta[i]*tb[i];",
            "for(var i=0;i<N;i++)s+=tout[i];s"
        ),
        45678854144.,
    );
    measure(
        "ta threshold",
        concat!(
            "var N=16384;var ta=new Float64Array(N),tout=new Float64Array(N);",
            "for(var i=0;i<N;i++)ta[i]=((i*13)&4095)/8;"
        ),
        concat!(
            "var s=0;for(var i=0;i<N;i++){",
            "if(ta[i]>256){tout[i]=ta[i];s+=1}else tout[i]=0}s"
        ),
        8188.,
    );

    // --- hot-loop syntax ---
    measure(
        "forof array",
        "var data=[];for(var i=0;i<4096;i++)data.push(i&1023);",
        "var s=0;for(var r=0;r<8;r++)for(const x of data)s+=x;s",
        16760832.,
    );
    measure(
        "forof map",
        "",
        concat!(
            "var s=0;var m=new Map();for(var i=0;i<2048;i++)m.set(i,i*2);",
            "for(var r=0;r<8;r++)for(const [k,v] of m)s+=v-k;s"
        ),
        16769024.,
    );
    measure(
        "destructure",
        concat!(
            "var pts=[],prs=[];",
            "for(var i=0;i<256;i++){pts.push({x:i,y:i+2});prs.push([i,i+1])}"
        ),
        concat!(
            "var s=0;for(var j=0;j<16384;j++){var {x,y}=pts[j&255];",
            "var [a,b]=prs[j&255];s+=x+y+a+b}s"
        ),
        8404992.,
    );
    measure(
        "spread",
        concat!(
            "function f3(a,b,c){return a+b*2+c*3}",
            "var triples=[];for(var i=0;i<256;i++)triples.push([i,i+1,i+2]);"
        ),
        "var s=0;for(var j=0;j<16384;j++)s+=f3(...triples[j&255]);s",
        12664832.,
    );

    // --- microtasks ---
    // The chain awaits every step and resolves to the completed checksum,
    // so both runners pay the continuations inside their timers.
    measure(
        "promise await",
        concat!(
            "async function step(i){await i;return i+1}",
            "async function chain(n){var s=0;for(var i=0;i<n;i++){s+=await step(i)}return s}"
        ),
        "chain(4096)",
        8390656.,
    );

    // --- mixed page-like workload ---
    measure(
        "page workload",
        concat!(
            "var cities=['paris','lima','oslo','kyiv','dubai','tokio','perth','cairo'];",
            "var users=[];for(var i=0;i<64;i++)users.push('u'+i);"
        ),
        concat!(
            "var records=[];",
            "for(var j=0;j<3000;j++){records.push({id:j,user:users[j&63],",
            "city:cities[j&7],score:(j*7)%100,active:j%3!==0})}",
            "var groups=new Map();",
            "for(var j=0;j<3000;j++){var rec=records[j];var g=groups.get(rec.city);",
            "if(g){g[0]+=1;g[1]+=rec.score}else groups.set(rec.city,[1,rec.score])}",
            "var s=records.length;",
            "groups.forEach(function(g,city){",
            "var line=city+':'+g[0]+'/'+g[1];s+=line.length});s"
        ),
        3117.,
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
        "function makeCounter(){let n=0;return function inc(step){n+=step;return n}}         var c1=makeCounter(),c2=makeCounter();",
        "var s=0;for(var i=0;i<20000;i++){s+=c1(1);s+=c2(2);}s",
    );
    profile_session(
        "micro branching loop",
        "function classify(n){let odd=0,even=0;         for(let i=0;i<n;i++){if(i%3===0)continue;else if(i%5===0){even+=i;if(even>4000)break}odd+=i&1}         return odd*2+even}",
        "var t=0;for(var j=0;j<2000;j++)t+=classify(128);t",
    );
    profile_session(
        "micro method calls",
        "function Pt(x,y){this.x=x;this.y=y}         Pt.prototype.add=function(o){return this.x+o.x+this.y+o.y};         Pt.prototype.scale=function(k){this.x*=k;this.y*=k};         var pts=[];for(let i=0;i<64;i++)pts.push(new Pt(i,i));",
        "var s=0;for(var j=0;j<3000;j++){for(var i=0;i<64;i++)s+=pts[i].add(pts[(i+1)&63]);for(var i=0;i<64;i++)pts[i].scale(0.5)}s",
    );
    profile_session(
        "micro try catch",
        "function mayThrow(i){if(i%97===0)throw new Error('probe');return i}         function guarded(i){try{return mayThrow(i)}catch(e){return 1}}",
        "var s=0;for(var i=0;i<20000;i++)s+=guarded(i);s",
    );
    profile_session(
        "micro nested arrows",
        "function outer(k){return (a)=>(b)=>a+b+k}         var f=[];for(let i=0;i<64;i++)f.push(outer(i)(10));",
        "var s=0;for(var i=0;i<20000;i++)s+=f[i&63](i);s",
    );
}
