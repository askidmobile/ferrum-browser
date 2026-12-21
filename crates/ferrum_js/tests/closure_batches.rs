//! End-to-end interpreter and bytecode measurements. Ignore wall time in CI.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{HttpClient, Url};
use std::time::Instant;

fn page() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

#[test]
#[ignore = "local performance comparison"]
fn property_and_closure_batches() {
    let mut rt = page();
    rt.eval_script(
        r#"
        function next(o, n) { o.count = o.count + n; return o.count }
        const a={count:0}, b={x:0,y:1,count:0}, c={y:4,count:0}, batch=[a,b,c];
        function fields() {
           a.count=b.count=c.count=0;
           for(var i=0;i<120000;i++)next(batch[i%3],1);
           return a.count+b.count+c.count;
        }
        function capture(x) {
            var unused = [1,2,3,4,5,6,7,8], more={tag:unused};
            var first=1, second=2, third=3, fourth=4, fifth=5, value=x;
            return function(n){value+=n;return value};
        }
        var current=capture(0);
        function changes() {
           current=capture(0);
           for(var i=0;i<120000;i++)current(1);
           return current(0);
        }
        var keep=[];
        function keepClosures() {
           for(var i=0;i<3000;i++)keep.push(capture(i));
           return keep[4](5);
        }
    "#,
    )
    .unwrap();
    for site in ["fields()", "changes()"] {
        let mut ms = Vec::new();
        for run in 0..11 {
            let start = Instant::now();
            let val = rt.eval_script(site).unwrap();
            let us = start.elapsed().as_micros();
            assert!(matches!(val, JsVal::Number(120000.)));
            if run >= 2 {
                ms.push(us);
            }
        }
        ms.sort_unstable();
        println!("{site} median_us={} samples={:?}", ms[4], ms);
    }
    for _ in 0..12 {
        rt.eval_script("capture(0)").unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(25));
    rt.collect_garbage();
    let (before_o, before_e) = rt.gc_live_counts();
    assert!(matches!(
        rt.eval_script("keepClosures()").unwrap(),
        JsVal::Number(9.)
    ));
    rt.collect_garbage();
    let (objs, envs) = rt.gc_live_counts();
    println!(
        "keepClosures() retained_objects={} retained_environments={}",
        objs - before_o,
        envs - before_e
    );
}
