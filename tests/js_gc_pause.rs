//! Portable GC benchmark. The same file can run against the preceding commit.
//! Build the graph outside the measured block, then include each cleanup turn.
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

fn cards(rt: &mut JsRuntime, count: usize, keep_tenths: usize) -> usize {
    let mut kept = Vec::new();
    for i in 0..count {
        let obj = rt.alloc_plain_obj();
        let fields = rt.alloc_array(vec![
            JsVal::Object(obj),
            JsVal::Number(i as f64),
            JsVal::str(format!("Subtitle of a recommendation {i}")),
        ]);
        rt.set_prop_raw(obj, "index", JsVal::Number(i as f64));
        rt.set_prop_raw(obj, "title", JsVal::str(format!("A different video {i}")));
        rt.set_prop_raw(obj, "fields", JsVal::Object(fields));
        rt.set_prop_raw(obj, "active", JsVal::Bool(true));
        if i % 10 < keep_tenths {
            kept.push(JsVal::Object(obj));
        }
    }
    if keep_tenths != 0 {
        // Keep the arena alive, forcing reuse of interior holes.
        let count = kept.len();
        let root = rt.alloc_array(kept);
        rt.set_global("cards", JsVal::Object(root));
        count * 2 + 1
    } else {
        0
    }
}

fn sample(keep_tenths: usize) -> (u128, u128, u128, usize) {
    let mut rt = page();
    rt.tick_timers_and_raf();
    let first = rt.gc_live_counts().0;
    let keep = cards(&mut rt, 32768, keep_tenths);
    let before = rt.gc_live_counts().0;
    let begin = Instant::now();
    rt.maybe_collect_garbage();
    let pause = begin.elapsed().as_micros();
    let after = rt.gc_live_counts().0;
    assert!(
        after < before && after <= first + keep,
        "uncollected graph {before} -> {after}"
    );
    let mut peak = pause;
    let mut followup = 0;
    let mut ticks = 0;
    while rt.has_active_animations() {
        let start = Instant::now();
        rt.tick_timers_and_raf();
        let elapsed = start.elapsed().as_micros();
        peak = peak.max(elapsed);
        followup += elapsed;
        ticks += 1;
        assert!(ticks < 4096, "the scheduler must go idle again");
    }
    if keep != 0 {
        let last = rt
            .eval_script("cards.at(-1).fields[0]===cards.at(-1)")
            .unwrap();
        assert!(matches!(last, JsVal::Bool(true)));
    }
    (pause, peak, pause + followup, ticks)
}

#[test]
#[ignore = "local GC benchmark, run with --ignored --nocapture"]
fn gc_graph_latency() {
    for (name, keep) in [("tail", 0), ("holes", 1), ("mostly_live", 9)] {
        let mut samples = vec![];
        for _ in 0..7 {
            samples.push(sample(keep));
        }
        samples.sort_by_key(|s| s.1);
        println!(
            "{name}: median peak {} us, samples (GC us, peak us, total us, follow-up turns) {samples:?}",
            samples[3].1
        );
    }
}
