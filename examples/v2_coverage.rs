//! v2 coverage report for the workloads the bytecode core targets in stage 1
//! (PR "feat/js-v2-bytecode-core"). Runs each workload twice — once with the
//! default paths and once with `FERRUM_V2=on` — and prints per-workload v2
//! call counters and the main compile-rejection reasons. Run with
//! `cargo run --release --locked --example v2_coverage`.
//!
//! `examples/js_bench.rs` stays untouched (all agents compare against it);
//! this example duplicates only the workload sources for coverage reading.
use ferrum_html::parse_html;
use ferrum_js::v2::bytecode::REJECT_ALL;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

struct Workload {
    name: &'static str,
    source: &'static str,
    script: &'static str,
}

fn workloads() -> Vec<Workload> {
    vec![
        Workload {
            name: "call short fn",
            source: "function add1(x){return x+1}",
            script: "var s=0;for(var j=0;j<65536;j++)s+=add1(j&255);s",
        },
        Workload {
            name: "repeated loops",
            source: "function recur(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}",
            script: "var total=0;for(var j=0;j<4096;j++)total+=recur(24);total",
        },
        Workload {
            name: "branching loops",
            source:
                "function branch(n){let s=0;for(let i=0;i<n;i++){if(i&1)continue;s+=i;if(i===90)break}return s}",
            script: "var total=0;for(var j=0;j<256;j++)total+=branch(128);total",
        },
        Workload {
            name: "dependent reads",
            source: concat!(
                "function fresh(c){return c.live || c.next!==void 0}",
                "function touch(c,p){if(fresh(c)&&c.version!==p.version){c.value=p.value+1;c.version=p.version}return c.value}",
                "function link(c,p){return function(){return touch(c,p)}}",
                "var cells=[], work=[], source={value:0,version:0}, last=source;",
                "for(let i=0;i<128;i++){let c={live:true,version:-1,value:0};cells.push(c);work.push(link(c,last));last=c}",
                "function batch(){let s=0;for(let j=0;j<512;j++){source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}return s}"
            ),
            script: "batch()",
        },
        Workload {
            name: "recursion",
            source: "function fib(n){return n<2?n:fib(n-1)+fib(n-2)}",
            script: "fib(21)+fib(20)",
        },
    ]
}

fn runtime(v2: bool) -> JsRuntime {
    // The flag is captured at construction time, so flipping the process
    // environment between the two runtimes keeps them independent.
    // SAFETY: single-threaded example; no other threads read the variable.
    unsafe { std::env::set_var("FERRUM_V2", if v2 { "on" } else { "off" }) };
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

fn run(w: &Workload, v2: bool) -> (String, ferrum_js::v2::exec::V2Coverage) {
    let mut rt = runtime(v2);
    rt.eval_script(w.source).expect("workload source");
    let value = rt.eval_script(w.script).expect("workload script");
    (rt.val_to_string(&value), rt.v2_coverage())
}

fn main() {
    println!(
        "{:<18} {:>12} {:>12} {:>9} {:>8} {:>8}  {}",
        "workload", "result off", "result on", "v2 calls", "flat", "bridge", "main rejects"
    );
    for w in workloads() {
        let (res_off, _) = run(&w, false);
        let (res_on, cov) = run(&w, true);
        assert_eq!(res_off, res_on, "{}: v2 changed the result", w.name);
        let mut reasons: Vec<(String, u64)> = REJECT_ALL
            .iter()
            .map(|r| (r.name().to_string(), cov.rejects[*r as usize]))
            .filter(|(_, n)| *n > 0)
            .collect();
        reasons.sort_by(|a, b| b.1.cmp(&a.1));
        let text = reasons
            .iter()
            .take(3)
            .map(|(n, c)| format!("{n}={c}"))
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "{:<18} {:>12} {:>12} {:>9} {:>8} {:>8}  {}",
            w.name,
            short(&res_off),
            short(&res_on),
            cov.calls,
            cov.flat_calls,
            cov.bridge_calls,
            if text.is_empty() { "-" } else { &text }
        );
    }
    println!("\nvalues are per-run totals: v2 calls = entry activations on v2,");
    println!("flat = inner v2->v2 frame pushes, bridge = inner calls handed to invoke.");
}

fn short(s: &str) -> String {
    let t = s.replace('\n', " ");
    if t.chars().count() > 12 {
        format!("{}…", t.chars().take(11).collect::<String>())
    } else {
        t
    }
}
