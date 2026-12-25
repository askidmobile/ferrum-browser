use super::*;
use ferrum_html::parse_html;
use std::rc::Rc;

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    )
}

fn evaluate(rt: &mut JsRuntime, script: &str) -> String {
    let result = rt.eval_script(script).unwrap();
    rt.val_to_string(&result)
}

fn discarded_graph(rt: &mut JsRuntime) {
    for i in 0..MIN_DEAD {
        let o = rt.alloc_plain_obj();
        let a = rt.alloc_array(vec![
            JsVal::Object(o),
            JsVal::str(format!("discarded payload {i}")),
        ]);
        rt.set_prop_raw(o, "back", JsVal::Object(a));
        rt.set_prop_raw(o, "n", JsVal::Number(i as f64));
    }
}

#[test]
fn automatic_collection_resolves_weak_edges_before_reusing_slots() {
    let mut rt = runtime();
    evaluate(
        &mut rt,
        r#"
        var cache = new WeakMap(), kept = {}, weak, held, seen = [], token = {};
        var registry = new FinalizationRegistry(v => seen.push(v.tag));
        (function () {
            var dead = {}, live = {};
            cache.set(dead, { back: dead });
            cache.set(kept, live);
            weak = new WeakRef(dead);
            held = new WeakRef(live);
            registry.register(dead, { tag: "dead" });
            registry.register(dead, { tag: "cancelled" }, token);
        })()
    "#,
    );
    let resource = Rc::new(crate::blob::Blob::new(vec![0; 4096], "text/plain"));
    let probe = Rc::downgrade(&resource);
    rt.alloc_obj(None, ObjectKind::Blob(resource));
    discarded_graph(&mut rt);
    let anchor = rt.alloc_plain_obj();
    rt.set_global("anchor", JsVal::Object(anchor));
    rt.maybe_collect_garbage();
    assert!(rt.gc_reclaim.busy());
    assert!(
        probe.upgrade().is_none(),
        "host data was retained by deferred release"
    );
    let before_len = rt.heap.len();
    let before_cap = rt.heap.capacity();
    let reused = rt.alloc_plain_obj();
    assert!(
        reused.0 < before_len && rt.heap.capacity() == before_cap,
        "dead slots must be reused before growing the arena: slot={} len={before_len} cap={before_cap} after_cap={}",
        reused.0,
        rt.heap.capacity()
    );
    rt.set_global("reused", JsVal::Object(reused));
    rt.set_prop_raw(reused, "value", JsVal::Number(77.));
    assert_eq!(
        evaluate(
            &mut rt,
            r#"
        [weak.deref() === undefined, held.deref() === cache.get(kept),
          registry.unregister(token), seen.length, reused.value].join()
    "#
        ),
        "true,true,true,0,77"
    );
    rt.tick_timers_and_raf();
    rt.collect_garbage();
    assert!(!rt.gc_reclaim.busy());
    rt.tick_timers_and_raf();
    assert_eq!(
        evaluate(
            &mut rt,
            "[seen.join(), reused.value, typeof weak.deref()].join()"
        ),
        "dead,77,undefined"
    );
}

#[test]
fn presentation_and_soft_yield_leave_retired_data_for_other_turns() {
    let mut rt = runtime();
    discarded_graph(&mut rt);
    rt.maybe_collect_garbage();
    let before = rt.gc_reclaim.bytes;
    assert!(before > 0 && rt.has_active_animations());
    rt.tick_scroll_presentation();
    assert_eq!(rt.gc_reclaim.bytes, before);
    let interrupt = crate::Interrupt::default();
    interrupt.request_yield();
    interrupt.run(interrupt.version(), || rt.tick_timers_and_raf());
    assert_eq!(rt.gc_reclaim.bytes, before);
    interrupt.clear_yield();
    let mut turns = 0;
    while rt.gc_reclaim.busy() {
        let n = rt.gc_reclaim.bytes;
        rt.tick_timers_and_raf();
        assert!(rt.gc_reclaim.bytes < n);
        turns += 1;
        assert!(turns <= MIN_DEAD * 2 / GROUP);
    }
    assert_eq!(rt.gc_reclaim.bytes, 0);
    assert!(!rt.has_active_animations());
}

#[test]
fn budget_overflow_and_non_inert_values_are_reclaimed_immediately() {
    let mut q = Queue::default();
    assert!(!q.prepare(MIN_DEAD - 1));
    assert!(q.prepare(MIN_DEAD * 2));
    let mut metadata = JsObject::new(None, ObjectKind::Ordinary);
    let mut slot = PropSlot::data(JsVal::Undefined);
    slot.accessor = true;
    metadata.put("access", slot);
    q.detach(&mut metadata, false);
    assert!(!metadata.props.is_empty() && !q.busy());

    for value in [
        JsVal::symbol("unique"),
        JsVal::str("z".repeat(MAX_BUFFER_BYTES)),
    ] {
        let mut item = JsObject::new(
            None,
            ObjectKind::Array(crate::value::ArrayPayload::from_values(vec![value])),
        );
        q.detach(&mut item, false);
        assert!(!q.busy());
    }
    let value = JsVal::str("x".repeat(8192));
    for _ in 0..MAX_BYTES / 8192 + 1 {
        let mut item = JsObject::new(
            None,
            ObjectKind::Array(crate::value::ArrayPayload::from_values(vec![value.clone()])),
        );
        q.detach(&mut item, false);
    }
    assert!(q.bytes <= MAX_BYTES && q.bytes > MAX_BYTES - MAX_BUFFER_BYTES);
    let mut excess = JsObject::new(
        None,
        ObjectKind::Array(crate::value::ArrayPayload::from_values(vec![value])),
    );
    q.detach(&mut excess, false);
    assert!(matches!(excess.kind, ObjectKind::Array(ref items) if items.len()==1));
    let count = q.work.len();
    q.drain(Instant::now());
    assert_eq!(q.work.len(), count - GROUP);
}
