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

#[test]
fn generational_minor_gc_reclaims_dead_young_retains_remembered_and_promotes() {
    use super::generational::{GenerationalState, Generation, TENURE_THRESHOLD};
    use std::collections::HashMap;

    let mut gc = GenerationalState::new();
    gc.set_tenure_threshold(TENURE_THRESHOLD);

    // Allocate 4 objects: old (0), kept_by_old (1), dead_young (2), child_of_kept (3).
    let old = ObjId::new(0);
    let kept = ObjId::new(1);
    let dead = ObjId::new(2);
    let child = ObjId::new(3);
    for id in [old, kept, dead, child] {
        gc.record_alloc(id);
    }
    // Promote `old` into the old generation via two surviving major passes.
    gc.finish_major(&[true, false, false, false], 4);
    gc.finish_major(&[true], 4);
    assert_eq!(gc.generation_of(old), Generation::Old);

    // Re-allocate young objects 1..=3 with edge graph: old -> kept -> child; dead unreachable.
    for id in [kept, dead, child] {
        gc.record_alloc(id);
    }
    let mut edges: HashMap<usize, Vec<ObjId>> = HashMap::new();
    edges.insert(old.0, vec![kept]);
    edges.insert(kept.0, vec![child]);
    gc.record_obj_edge(old, kept);
    gc.record_obj_edge(kept, child);
    assert_eq!(gc.stats().remembered_objs, 1);

    let mut reclaimed = Vec::new();
    let stats1 = gc.collect_minor(
        4,
        &[old],
        |oid, push| {
            if let Some(list) = edges.get(&oid.0) {
                for &t in list {
                    push(t);
                }
            }
        },
        |_, _| {},
        |oid| reclaimed.push(oid),
    );
    assert_eq!(reclaimed, vec![dead]);
    assert_eq!(stats1.reclaimed_young, 1);
    assert_eq!(stats1.traced_young, 2);
    assert_eq!(gc.generation_of(kept), Generation::Young);
    assert_eq!(gc.age_of(kept), 1);

    // Second minor cycle promotes `kept` and `child` (age reaches TENURE_THRESHOLD).
    // Even if `child` were still young, newly promoted `kept` would stay remembered.
    let mut reclaimed2 = Vec::new();
    let stats2 = gc.collect_minor(
        4,
        &[old],
        |oid, push| {
            if let Some(list) = edges.get(&oid.0) {
                for &t in list {
                    push(t);
                }
            }
        },
        |_, _| {},
        |oid| reclaimed2.push(oid),
    );
    assert!(reclaimed2.is_empty());
    assert_eq!(stats2.promoted, 2);
    assert_eq!(gc.generation_of(kept), Generation::Old);
    assert_eq!(gc.generation_of(child), Generation::Old);
    assert_eq!(gc.stats().promotions, 3);
}

#[test]
fn incremental_tricolor_marker_preserves_dijkstra_and_satb_barriers() {
    use super::generational::{Color, GenerationalState};

    let mut gc = GenerationalState::new();
    let root = ObjId::new(0);
    let mid = ObjId::new(1);
    let late_child = ObjId::new(2);
    let overwritten = ObjId::new(3);
    let dead = ObjId::new(4);

    gc.marker.begin(5, 0);
    gc.marker.mark_obj_gray(root);
    // Step 1: pop `root` -> turns Black, queues `mid` as Gray.
    let done = gc.marker.step(
        1,
        |oid, mark_o, _| {
            if oid == root {
                mark_o(mid);
            }
        },
        |_, _, _| {},
    );
    assert!(!done);
    assert_eq!(gc.marker.obj_color(root), Color::Black);
    assert_eq!(gc.marker.obj_color(mid), Color::Gray);
    assert_eq!(gc.marker.obj_color(late_child), Color::White);

    // Mutator attaches `late_child` into already-Black `root` -> Dijkstra barrier grays it.
    gc.record_obj_edge(root, late_child);
    assert_eq!(gc.marker.obj_color(late_child), Color::Gray);

    // Mutator overwrites a White reference -> SATB barrier preserves it for this cycle.
    gc.record_overwrite(&JsVal::Object(overwritten));

    // Finish remaining slices.
    assert!(gc.marker.step(16, |_, _, _| {}, |_, _, _| {}));
    let (marked, _) = gc.marker.finish(5, 0);
    assert!(marked[root.0]);
    assert!(marked[mid.0]);
    assert!(marked[late_child.0]);
    assert!(marked[overwritten.0]);
    assert!(!marked[dead.0]);
}

#[test]
fn exact_root_stack_and_stack_map_preserve_live_slots() {
    use super::generational::ExactRootStack;
    use crate::v2::value::V2Value;
    use crate::v2::{HeapTable, V2Val};

    let mut roots = ExactRootStack::default();
    let mut v2_heap = HeapTable::new();
    let desc = v2_heap.intern_str(&JsString::from("rooted v2 string payload"));
    let map_id = roots.register_stack_map(12, vec![0, 2], true);
    let regs = [
        V2Val::object(17, false),
        V2Val::from_smi(99),
        V2Val::heap_ref(desc),
    ];
    let this_val = V2Val::object(23, false);

    let mut objs = Vec::new();
    let mut descs = Vec::new();
    assert!(roots.trace_v2_frame_with_map(
        map_id,
        &regs,
        this_val,
        |o| objs.push(o.0),
        |d| descs.push(d),
    ));
    assert_eq!(objs, vec![17, 23]);
    assert_eq!(descs, vec![desc]);

    let scope = roots.push_frame("test_call", Some(map_id));
    roots.push_obj(ObjId::new(42));
    roots.push_v2(V2Val::heap_ref(desc));
    let mut traced_objs = Vec::new();
    let mut traced_descs = Vec::new();
    roots.trace(
        |o| traced_objs.push(o.0),
        |_| {},
        |d| traced_descs.push(d),
    );
    assert_eq!(traced_objs, vec![42]);
    assert_eq!(traced_descs, vec![desc]);
    roots.pop_frame(scope);
    assert_eq!(roots.slots_len(), 0);
    assert_eq!(roots.frames_len(), 0);
}

#[test]
fn runtime_incremental_gc_and_exact_roots_keep_reachable_objects() {
    let mut rt = runtime();
    let pinned = rt.alloc_plain_obj();
    rt.set_prop_raw(pinned, "tag", JsVal::str("kept"));
    let scope = rt.push_root_scope("pinned_scope", None);
    rt.push_root_obj(pinned);

    assert!(rt.begin_incremental_gc());
    assert_eq!(
        rt.generational_gc_stats().phase,
        IncrementalPhaseSnapshot::Marking
    );
    let mut steps = 0;
    while !rt.step_incremental_gc(16) {
        steps += 1;
        assert!(steps < 10_000, "incremental marking must terminate");
    }
    let summary = rt.finish_incremental_gc().expect("finish summary");
    assert!(summary.0 > 0);
    assert_eq!(
        rt.generational_gc_stats().phase,
        IncrementalPhaseSnapshot::Idle
    );

    // Pinned object must survive collection through the exact root stack.
    let val = rt.get_prop(&JsVal::Object(pinned), "tag").unwrap();
    assert_eq!(rt.val_to_string(&val), "kept");

    // Survives a second collection and promotes to Old.
    rt.collect_garbage();
    assert!(rt.generational_gc_stats().promotions > 0);
    assert!(rt.generational_gc_stats().old_live > 0);

    // Closing the root scope lets subsequent GC reclaim the unreferenced object.
    let weak = rt.alloc_obj(
        Some(rt.dom_interfaces["WeakRef"]),
        ObjectKind::WeakRef(JsVal::Object(pinned)),
    );
    rt.set_global("probeWeak", JsVal::Object(weak));
    rt.pop_root_scope(scope);
    rt.collect_garbage();
    assert_eq!(evaluate(&mut rt, "typeof probeWeak.deref()"), "undefined");
}
