use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, wrap_dom_node, value::{ArrayPayload, CHUNK_SIZE, HeapArena, JsObject, JsString, ObjectKind, PropSlot, Slots}};
use ferrum_net::{HttpClient, Url};
use std::mem::size_of;

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body></body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

#[test]
fn microtask_chain_reclaims_short_lived_objects_mid_drain_and_preserves_live_state() {
    let mut rt = runtime();
    // Each of the 400 chained promise reactions allocates ~600 short-lived
    // objects (~240,000 total objects) while carrying a live closure-captured
    // accumulator and returning an unrooted object from eval_script itself.
    let result = rt
        .eval_script(
            r#"
            var total = 0;
            var kept = [];
            var p = Promise.resolve({ seed: 7 });
            for (let step = 0; step < 400; step++) {
                let tag = { step: step, label: "step-" + step };
                p = p.then((prev) => {
                    let sum = 0;
                    for (let i = 0; i < 600; i++) {
                        let tmp = { a: i, b: step };
                        sum += tmp.a;
                    }
                    total += sum + tag.step + (prev.seed || 0);
                    if (step % 100 === 0) kept.push(tag);
                    return { seed: (prev.seed || 0) + 1 };
                });
            }
            p.then((last) => { globalThis.finalSeed = last.seed; });
            // Unrooted return object must survive mid-drain GC via gc_temp_roots.
            ({ marker: "alive-return-value", count: 42 })
            "#,
        )
        .expect("script should succeed");

    // Verify the unrooted return value from eval_script was NOT collected!
    let marker = rt.get_prop(&result, "marker").unwrap();
    let count = rt.get_prop(&result, "count").unwrap();
    assert_eq!(rt.val_to_string(&marker), "alive-return-value");
    assert_eq!(rt.val_to_string(&count), "42");

    // Verify all 400 chained promise reactions ran with intact closures & args.
    let final_seed = rt.eval_script("finalSeed").unwrap();
    assert_eq!(rt.val_to_string(&final_seed), "407");
    let kept_steps = rt.eval_script("kept.map(x => x.step).join(',')").unwrap();
    assert_eq!(rt.val_to_string(&kept_steps), "0,100,200,300");
    let expected_total: i64 = (0..400i64).map(|s| 179_700 + s + (7 + s)).sum();
    let got_total = rt.eval_script("total").unwrap();
    assert_eq!(rt.val_to_string(&got_total), expected_total.to_string());

    // Without mid-drain GC, 240,000+ objects would grow heap.len() past 240k.
    // With mid-drain GC, heap.len() and capacity() stay tightly bounded!
    assert!(
        rt.heap.len() < 120_000,
        "expected mid-drain GC to bound heap.len(), got len={} cap={}",
        rt.heap.len(),
        rt.heap.capacity()
    );
    assert!(
        rt.heap.capacity() < 180_000,
        "expected mid-drain GC to bound heap.capacity(), got len={} cap={}",
        rt.heap.len(),
        rt.heap.capacity()
    );
}

#[test]
fn gc_truncates_and_shrinks_trailing_dead_heap_and_envs_consistently() {
    let mut rt = runtime();
    let base_heap_len = rt.heap.len();
    let base_envs_len = rt.envs.len();

    // Allocate a large temporary spike of objects AND closure environments,
    // plus a WeakMap and WeakRef referencing objects in the spike.
    rt.eval_script(
        r#"
        globalThis.survivor = { ok: true, items: [1, 2, 3] };
        globalThis.wm = new WeakMap();
        let target = { weakTarget: true };
        globalThis.wref = new WeakRef(target);
        target = null;
        globalThis.spike = [];
        globalThis.fns = [];
        for (let i = 0; i < 60000; i++) {
            let o = { id: i };
            spike.push(o);
            if (i < 100) wm.set(o, { payload: i });
        }
        for (let i = 0; i < 20000; i++) {
            let captured = i;
            fns.push(() => captured);
        }
        "#,
    )
    .unwrap();

    let peak_heap_len = rt.heap.len();
    let peak_heap_cap = rt.heap.capacity();
    let peak_envs_len = rt.envs.len();
    let peak_envs_cap = rt.envs.capacity();
    assert!(peak_heap_len > base_heap_len + 50_000);
    assert!(peak_envs_len > base_envs_len + 15_000);

    // Drop all references to the temporary spike and collect garbage.
    rt.eval_script("spike = null; fns = null;").unwrap();
    rt.collect_garbage();

    let after_heap_len = rt.heap.len();
    let after_heap_cap = rt.heap.capacity();
    let after_envs_len = rt.envs.len();
    let after_envs_cap = rt.envs.capacity();

    assert!(
        after_heap_len < peak_heap_len / 2,
        "expected trailing dead heap slots to truncate: peak={peak_heap_len} after={after_heap_len}"
    );
    assert!(
        after_heap_cap < peak_heap_cap,
        "expected heap capacity to shrink: peak={peak_heap_cap} after={after_heap_cap}"
    );
    assert!(
        after_envs_len < peak_envs_len / 2,
        "expected trailing dead env slots to truncate: peak={peak_envs_len} after={after_envs_len}"
    );
    assert!(
        after_envs_cap < peak_envs_cap,
        "expected envs capacity to shrink: peak={peak_envs_cap} after={after_envs_cap}"
    );

    // Verify freelist, retained_scopes, WeakRef, and subsequent allocations +
    // GC cycles remain 100% consistent with zero dangling ObjIds or EnvIds.
    let check = rt
        .eval_script(
            r#"
            let fresh = [];
            for (let i = 0; i < 5000; i++) {
                let v = i * 2;
                fresh.push(() => v + survivor.items[2]);
            }
            [
                survivor.ok,
                wref.deref() === undefined,
                fresh[0](),
                fresh[4999]()
            ].join(',')
            "#,
        )
        .unwrap();
    assert_eq!(rt.val_to_string(&check), "true,true,3,10001");

    rt.collect_garbage();
    let after_second_gc = rt.eval_script("survivor.items.join('-')").unwrap();
    assert_eq!(rt.val_to_string(&after_second_gc), "1-2-3");
}

#[test]
fn fast_array_iteration_avoids_iterator_allocations_and_honors_protocol_overrides() {
    let mut rt = runtime();
    rt.eval_script("globalThis.arr = [10, 20, 30, 40];").unwrap();
    rt.collect_garbage();
    let (live_before, _) = rt.gc_live_counts();

    let sum = rt
        .eval_script(
            r#"
            let s = 0;
            for (let i = 0; i < 5000; i++) {
                for (const x of arr) s += x;
                const [a, b] = arr;
                s += a + b;
            }
            s
            "#,
        )
        .unwrap();
    assert_eq!(rt.val_to_string(&sum), (5000 * (100 + 30)).to_string());
    let (live_after, _) = rt.gc_live_counts();
    // 10,000 array iterations must NOT allocate 10,000 ArrayIterator heap objects.
    assert!(
        live_after.saturating_sub(live_before) < 200,
        "fast array iteration should not allocate heap iterators: before={live_before} after={live_after}"
    );

    // Installing Iterator.prototype.return mid-loop must still be invoked on break!
    let closed = rt
        .eval_script(
            r#"
            const iterProto = Object.getPrototypeOf([][Symbol.iterator]());
            let closedCount = 0;
            try {
                for (const x of [1, 2, 3]) {
                    if (x === 2) {
                        iterProto.return = function() {
                            closedCount++;
                            return { value: undefined, done: true };
                        };
                        break;
                    }
                }
            } finally {
                delete iterProto.return;
            }
            closedCount
            "#,
        )
        .unwrap();
    assert_eq!(rt.val_to_string(&closed), "1");
}

#[test]
fn weakref_targets_stay_alive_across_mid_drain_gc_until_checkpoint_completes() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.w = new WeakRef({ ok: 123 });
        globalThis.seen = [];
        Promise.resolve()
            .then(() => {
                // Allocate enough temporary objects to trigger mid-drain GC.
                for (let i = 0; i < 80000; i++) {
                    ({ tmp: i });
                }
            })
            .then(() => {
                const v = w.deref();
                seen.push(v ? v.ok : -1);
                for (let i = 0; i < 80000; i++) {
                    ({ tmp2: i });
                }
            })
            .then(() => {
                const v = w.deref();
                seen.push(v ? v.ok : -1);
            });
        "#,
    )
    .expect("weakref checkpoint script should succeed");

    // Both microtasks inside the same checkpoint must observe the kept target.
    let seen = rt.eval_script("seen.join(',')").unwrap();
    assert_eq!(rt.val_to_string(&seen), "123,123");

    // Once the checkpoint finishes, kept objects are cleared and the next GC
    // reclaims the unreferenced target.
    rt.collect_garbage();
    let after_gc = rt.eval_script("w.deref() === undefined").unwrap();
    assert_eq!(rt.val_to_string(&after_gc), "true");
}

#[test]
fn object_and_prop_slot_sizes_stay_compact() {
    assert!(size_of::<JsObject>() <= 88, "JsObject grew to {}B", size_of::<JsObject>());
    assert!(size_of::<PropSlot>() <= 40, "PropSlot grew to {}B", size_of::<PropSlot>());
    assert!(size_of::<ObjectKind>() <= 48, "ObjectKind grew to {}B", size_of::<ObjectKind>());
    assert!(
        size_of::<ArrayPayload>() <= 40,
        "ArrayPayload grew to {}B",
        size_of::<ArrayPayload>()
    );
    assert!(
        size_of::<Slots<PropSlot, JsString>>() <= 8,
        "Slots grew to {}B",
        size_of::<Slots<PropSlot, JsString>>()
    );
    let _ = JsVal::Undefined;
}

#[test]
fn chunked_arena_releases_dead_pages_and_keeps_gc_work_proportional_to_live_chunks() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var scratch = [];
        for (let i = 0; i < 80000; i++) scratch.push({ i: i, pair: [i, i + 1] });
        scratch = null;
        globalThis.pinned = { marker: 42 };
        "#,
    )
    .expect("allocation burst should succeed");
    let peak_cap = rt.heap.capacity();
    assert!(
        peak_cap >= 80_000,
        "expected a large arena burst, got capacity={peak_cap}"
    );

    rt.maybe_collect_garbage();
    let stats = rt.gc_stats();
    assert!(stats.collections >= 1, "automatic GC should run after the burst");
    assert!(
        stats.last_deferred_chunks > 0,
        "large burst pages should be queued for incremental release: {stats:?}"
    );
    assert!(
        stats.last_swept_slots < 16_000,
        "sweep must visit only live pages, visited {} slots (arena span {})",
        stats.last_swept_slots,
        rt.heap.len()
    );
    assert!(
        stats.last_pause_us < 100_000,
        "GC pause too long: {} us",
        stats.last_pause_us
    );
    // Deferred page release drains across bounded ticks without long pauses.
    for _ in 0..2000 {
        if rt.heap.capacity() * 2 < peak_cap {
            break;
        }
        rt.tick_timers_and_raf();
    }
    let after_cap = rt.heap.capacity();
    assert!(
        after_cap < peak_cap / 4,
        "dead pages should be released: peak={peak_cap} after={after_cap}"
    );
    let marker = rt.eval_script("pinned.marker").unwrap();
    assert_eq!(rt.val_to_string(&marker), "42");

    // The sparse logical span must not make later collections scan holes.
    rt.eval_script("for (let i = 0; i < 4000; i++) { ({ i }); }")
        .unwrap();
    let before = rt.gc_stats().collections;
    rt.collect_garbage();
    let after = rt.gc_stats();
    assert_eq!(after.collections, before + 1);
    assert!(
        after.last_swept_slots < 16_000,
        "explicit GC over sparse arena visited {} slots",
        after.last_swept_slots
    );
}

#[test]
fn repeated_burst_cycles_do_not_grow_arena_or_sweep_cost() {
    let mut rt = runtime();
    rt.eval_script("globalThis.anchor = { keep: 1 };").unwrap();
    rt.collect_garbage();
    let base_cap = rt.heap.capacity();
    for round in 0..3 {
        rt.eval_script(
            r#"
            var junk = [];
            for (let i = 0; i < 10000; i++) junk.push([i, i + 1, { v: i }]);
            junk = null;
            "#,
        )
        .expect("burst should succeed");
        let peak = rt.heap.capacity();
        assert!(peak > base_cap, "round {round}: burst should allocate pages");
        rt.collect_garbage();
        let stats = rt.gc_stats();
        assert!(
            stats.last_swept_slots < 16_000,
            "round {round}: sweep visited {} slots",
            stats.last_swept_slots
        );
        assert!(
            rt.heap.capacity() <= base_cap + 4096,
            "round {round}: dead pages must be released, cap={} base={base_cap}",
            rt.heap.capacity()
        );
    }
    let check = rt.eval_script("anchor.keep").unwrap();
    assert_eq!(rt.val_to_string(&check), "1");
}

#[test]
fn dom_arena_reuses_slots_across_text_content_churn() {
    let mut rt = runtime();
    rt.eval_script("globalThis.host = document.body;").unwrap();
    // Let the transient old/new text pair and the high-water slot count settle.
    for _ in 0..10 {
        rt.eval_script("host.textContent = 'warm-' + (globalThis.n = (globalThis.n || 0) + 1)")
            .unwrap();
        rt.collect_garbage();
    }
    let live_before = rt.doc.nodes.len();
    let slots_before = rt.doc.nodes.slot_len();
    for i in 0..100 {
        rt.eval_script(&format!("host.textContent = 'cycle-{i}'"))
            .unwrap();
        rt.collect_garbage();
    }
    let live_after = rt.doc.nodes.len();
    let slots_after = rt.doc.nodes.slot_len();
    assert!(
        live_after <= live_before + (live_before / 100).max(1),
        "Document::nodes grew across 100 textContent cycles: {live_before} -> {live_after}"
    );
    assert!(
        slots_after <= slots_before + (slots_before / 100).max(1),
        "DOM arena slots grew after stabilization: {slots_before} -> {slots_after}"
    );
    let text = rt.eval_script("host.textContent").unwrap();
    assert_eq!(rt.val_to_string(&text), "cycle-99");
    let stats = rt.gc_stats();
    assert!(stats.last_pause_us < 100_000, "GC pause too long: {}", stats.last_pause_us);
}

#[test]
fn stale_dom_wrapper_does_not_alias_a_reused_slot() {
    let mut rt = runtime();
    let body = rt.doc.body().unwrap();
    let old = rt.doc.create_text("old");
    let stale = wrap_dom_node(&mut rt, old);
    assert!(matches!(stale, JsVal::Object(_)));
    assert_eq!(rt.doc.free_subtree(old), vec![old]);
    let fresh = rt.doc.create_text("fresh");
    assert_eq!(fresh.slot(), old.slot());
    assert_ne!(fresh, old);
    assert!(rt.doc.contains(fresh));
    assert!(!rt.doc.contains(old));
    rt.doc.append_child(body, fresh);
    rt.set_global("staleNode", stale);
    let fresh_wrapper = wrap_dom_node(&mut rt, fresh);
    rt.set_global("freshNode", fresh_wrapper);
    let result = rt
        .eval_script(
            r#"
            let propertyThrew = false;
            try { staleNode.nodeValue; } catch (e) { propertyThrew = true; }
            let methodThrew = false;
            try { staleNode.getAttribute("data-x"); } catch (e) { methodThrew = true; }
            let removeThrew = false;
            try { staleNode.remove(); } catch (e) { removeThrew = true; }
            [
                staleNode === freshNode,
                propertyThrew,
                methodThrew,
                removeThrew,
                freshNode.nodeValue,
                freshNode.parentNode === document.body
            ].join('|')
            "#,
        )
        .expect("stale wrapper probe should run");
    assert_eq!(
        rt.val_to_string(&result),
        "false|true|true|true|fresh|true"
    );
}

#[test]
fn detached_dom_nodes_stay_alive_while_wrappers_or_observers_reference_them() {
    let mut rt = runtime();
    let detached = rt
        .doc
        .create_element("div", ferrum_html::Namespace::Html, vec![]);
    let text = rt.doc.create_text("alive");
    rt.doc.append_child(detached, text);
    let detached_wrapper = wrap_dom_node(&mut rt, detached);
    let text_wrapper = wrap_dom_node(&mut rt, text);
    rt.set_global("keptDetached", detached_wrapper);
    rt.set_global("keptText", text_wrapper);
    rt.collect_garbage();
    assert!(rt.doc.contains(detached));
    assert!(rt.doc.contains(text));
    let check = rt
        .eval_script("keptDetached.textContent + '|' + keptText.nodeValue + '|' + keptDetached.isConnected")
        .unwrap();
    assert_eq!(rt.val_to_string(&check), "alive|alive|false");
    rt.eval_script("keptDetached = null; keptText = null;")
        .unwrap();

    // A live MutationObserver subscription keeps its detached root alive too.
    let observed = rt
        .doc
        .create_element("span", ferrum_html::Namespace::Html, vec![]);
    let observed_wrapper = wrap_dom_node(&mut rt, observed);
    rt.set_global("observedTarget", observed_wrapper);
    rt.eval_script(
        "globalThis.observer = new MutationObserver(() => {}); observer.observe(observedTarget, { childList: true }); observedTarget = null;",
    )
    .unwrap();
    rt.collect_garbage();
    assert!(rt.doc.contains(observed), "active MutationObserver must keep its root");
    assert!(!rt.doc.contains(detached), "unreferenced detached subtree must be reclaimed");
    rt.eval_script("observer.disconnect(); observer = null;").unwrap();
    rt.collect_garbage();
    assert!(!rt.doc.contains(observed), "disconnected observer root must be reclaimable");
    assert!(!rt.doc.contains(text));
}

#[test]
fn dom_implementation_keeps_its_document_reachable_for_gc() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        let sub = document.implementation.createHTMLDocument('held');
        globalThis.__subDocRef = new WeakRef(sub);
        globalThis.__heldImpl = sub.implementation;
        sub = null;
        "#,
    )
    .unwrap();
    rt.collect_garbage();
    let result = rt
        .eval_script(
            r#"
            const alive = globalThis.__subDocRef.deref();
            if (!alive) {
                'freed';
            } else {
                const dt = globalThis.__heldImpl.createDocumentType('html', '', '');
                [alive.nodeType, dt.ownerDocument === alive, dt.ownerDocument === document].join('|');
            }
            "#,
        )
        .unwrap();
    assert_eq!(
        rt.val_to_string(&result),
        "9|true|false",
        "DOMImplementation must keep its associated document alive and create doctypes for it"
    );

    // Once the last implementation reference is dropped, the hidden
    // implementation -> @@doc -> document -> @@impl cycle is unreachable.
    rt.eval_script("globalThis.__heldImpl = null; globalThis.__subDocRef = null;")
        .unwrap();
    rt.collect_garbage();
}

#[test]
fn dom_implementation_document_cycle_is_collected_after_release() {
    let mut rt = runtime();
    // Accessing `.implementation` caches the DOMImplementation on the document
    // wrapper (`@@impl`) while the implementation holds the document wrapper
    // (`@@doc`): after dropping the script handle the two only reference each
    // other and must be collected as a cycle.
    rt.eval_script(
        r#"
        var __cycleSub = document.implementation.createHTMLDocument('cycle');
        void __cycleSub.implementation;
        __cycleSub = null;
        void 0;
        "#,
    )
    .unwrap();
    let sub_doc = rt
        .doc
        .nodes
        .iter()
        .find(|n| n.id != rt.doc.root() && matches!(&n.kind, ferrum_html::NodeKind::Document))
        .map(|n| n.id)
        .expect("sub-document node allocated");
    rt.collect_garbage();
    assert!(
        !rt.doc.contains(sub_doc),
        "an unreachable implementation/document cycle must release its arena document"
    );
}

#[test]
fn layout_observers_pin_only_observed_targets_and_roots() {
    let mut rt = runtime();
    let observed = rt
        .doc
        .create_element("div", ferrum_html::Namespace::Html, vec![]);
    let unrelated = rt
        .doc
        .create_element("div", ferrum_html::Namespace::Html, vec![]);
    let io_root = rt
        .doc
        .create_element("section", ferrum_html::Namespace::Html, vec![]);
    let io_target = rt
        .doc
        .create_element("p", ferrum_html::Namespace::Html, vec![]);
    // The root is not an ancestor of the observed target: the observer must
    // pin each independently (root via intersection.root, target via targets).
    let observed_wrapper = wrap_dom_node(&mut rt, observed);
    let root_wrapper = wrap_dom_node(&mut rt, io_root);
    let target_wrapper = wrap_dom_node(&mut rt, io_target);
    rt.set_global("roTarget", observed_wrapper);
    rt.set_global("ioRoot", root_wrapper);
    rt.set_global("ioTarget", target_wrapper);
    rt.eval_script(
        r#"
        globalThis.ro = new ResizeObserver(() => {});
        ro.observe(roTarget);
        roTarget = null;
        globalThis.io = new IntersectionObserver(() => {}, { root: ioRoot });
        io.observe(ioTarget);
        ioRoot = null;
        ioTarget = null;
        "#,
    )
    .unwrap();
    rt.collect_garbage();
    assert!(
        rt.doc.contains(observed),
        "observed ResizeObserver target must stay alive"
    );
    assert!(
        rt.doc.contains(io_root),
        "IntersectionObserver root must stay alive even after script drops it"
    );
    assert!(
        rt.doc.contains(io_target),
        "observed IntersectionObserver target must stay alive"
    );
    assert!(
        !rt.doc.contains(unrelated),
        "unobserved detached element must be reclaimed while layout observers exist"
    );
    rt.eval_script("ro.disconnect(); io.disconnect(); ro = null; io = null;")
        .unwrap();
    rt.collect_garbage();
    assert!(!rt.doc.contains(observed));
    assert!(!rt.doc.contains(io_root));
    assert!(!rt.doc.contains(io_target));
}

#[test]
fn heap_accounting_tracks_props_strings_arrays_envs_and_total() {
    let mut rt = runtime();
    rt.eval_script("globalThis.anchor = 1;").unwrap();
    rt.collect_garbage();
    let base = rt.heap_memory_stats();
    assert_eq!(
        base.object_bytes,
        base.heap_pages as u64 * HeapArena::page_allocation_bytes() as u64
    );
    assert_eq!(base.heap_slots, base.heap_pages * CHUNK_SIZE);
    assert_eq!(
        base.total_bytes,
        base.object_bytes
            + base.prop_bytes
            + base.string_bytes
            + base.array_bytes
            + base.env_bytes
            + base.other_bytes
            + base.deferred_bytes
            + base.worker_bytes
    );
    assert_eq!(base.own_bytes(), base.total_bytes - base.worker_bytes);

    rt.eval_script("globalThis.inlineNumbers = [1, 2, 3, 4];")
        .unwrap();
    rt.collect_garbage();
    let inline = rt.heap_memory_stats();
    assert_eq!(
        inline.array_bytes, base.array_bytes,
        "inline numeric arrays must not allocate out-of-line element buffers"
    );
    rt.eval_script(
        r#"
        globalThis.accountingProbe = { alpha: 1, beta: "accounting string longer than fourteen bytes" };
        globalThis.accountingArray = [10, 20, 30, 40, 50, 60, 70, 80];
        globalThis.accountingValues = [10, "mixed array element", { marker: 1 }];
        (function () { let a = 1; let b = 2; return a + b; })();
        "#,
    )
    .unwrap();
    rt.collect_garbage();
    let after = rt.heap_memory_stats();
    assert!(
        after.live_objects >= base.live_objects + 2,
        "objects: {} -> {}",
        base.live_objects,
        after.live_objects
    );
    assert!(
        after.prop_bytes
            >= base.prop_bytes + 2 * size_of::<(ferrum_js::value::JsString, PropSlot)>() as u64,
        "prop bytes did not grow with the property table: {} -> {}",
        base.prop_bytes,
        after.prop_bytes
    );
    assert!(
        after.array_bytes
            >= inline.array_bytes
                + 8 * size_of::<f64>() as u64
                + 3 * size_of::<JsVal>() as u64,
        "array bytes must charge heap numeric (8B/element) and mixed buffers: {} -> {}",
        inline.array_bytes,
        after.array_bytes
    );
    assert!(
        after.string_bytes > base.string_bytes + 30,
        "string bytes did not grow with the long string: {} -> {}",
        base.string_bytes,
        after.string_bytes
    );
    assert!(
        after.env_bytes > 0 && after.other_bytes > 0,
        "env/other storage must be accounted: env={} other={}",
        after.env_bytes,
        after.other_bytes
    );

    // High-water marks capture the transient env/objects even after the
    // temporary IIFE scope was released at the following collection.
    assert!(after.peak_live_objects >= after.live_objects);
    assert!(after.peak_heap_pages >= after.heap_pages);
    let stats = rt.gc_stats();
    assert_eq!(stats.last_memory.live_objects, stats.last_live_objects);
    assert_eq!(stats.last_memory.live_envs, stats.last_live_envs);
    assert_eq!(
        stats.last_memory, after,
        "GC snapshot and on-demand accounting must agree after a quiet collection"
    );
}

#[test]
fn shared_string_buffers_are_counted_once_in_heap_accounting() {
    let mut rt = runtime();
    rt.eval_script(
        "globalThis.sharedString = 'a shared long string payload for dedup accounting 1234567890';",
    )
    .unwrap();
    rt.collect_garbage();
    let one = rt.heap_memory_stats();
    rt.eval_script("globalThis.s2 = globalThis.sharedString;")
        .unwrap();
    rt.collect_garbage();
    let two = rt.heap_memory_stats();
    assert_eq!(
        two.string_bytes, one.string_bytes,
        "cloning a shared JsString must not double-charge its buffer"
    );
    assert!(
        two.string_bytes > 50,
        "the long string buffer should be visible in string_bytes: {}",
        two.string_bytes
    );
}

#[test]
fn heap_accounting_reports_deferred_pages_and_queue_bytes() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        var scratch = [];
        for (let i = 0; i < 40000; i++) scratch.push({ i: i, pair: [i, i + 1, i + 2, i + 3, i + 4] });
        scratch = null;
        globalThis.pinned = { marker: 42 };
        "#,
    )
    .unwrap();
    let peak = rt.heap_memory_stats();
    assert!(peak.live_objects >= 40_000);
    assert!(peak.array_bytes >= 40_000 * 5 * size_of::<f64>() as u64);
    assert!(
        peak.prop_bytes
            >= 40_000 * size_of::<(ferrum_js::value::JsString, PropSlot)>() as u64
    );

    rt.maybe_collect_garbage();
    let stats = rt.gc_stats();
    let mem = stats.last_memory;
    assert!(stats.last_deferred_chunks > 0, "large burst should defer dead pages");
    assert_eq!(mem.deferred_pages, stats.last_deferred_chunks);
    assert_eq!(mem.deferred_buffers, stats.last_deferred_buffers);
    assert!(
        mem.deferred_bytes >= mem.deferred_pages as u64 * HeapArena::page_allocation_bytes() as u64,
        "deferred pages must be charged in deferred_bytes: {mem:?}"
    );
    assert!(mem.heap_pages < peak.heap_pages);

    let mut drained = false;
    for _ in 0..4000 {
        rt.tick_timers_and_raf();
        let now = rt.heap_memory_stats();
        if now.deferred_pages == 0 && now.deferred_buffers == 0 {
            drained = true;
            assert_eq!(now.deferred_bytes, 0, "empty queue must report zero bytes");
            break;
        }
    }
    assert!(drained, "deferred pages were not drained by bounded ticks");
    let marker = rt.eval_script("pinned.marker").unwrap();
    assert_eq!(rt.val_to_string(&marker), "42");
}

#[test]
fn automatic_collection_waits_for_call_depth_zero_and_peak_high_water_remains_visible() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.keep = [];
        function burst(n) {
            for (let i = 0; i < n; i++) keep.push({ id: i, pair: [i, i + 1] });
        }
        burst(60000);
        "#,
    )
    .unwrap();
    assert_eq!(
        rt.gc_stats().collections,
        0,
        "no automatic collection may run under an active JS call"
    );
    let peak = rt.heap_memory_stats();
    assert!(peak.live_objects >= 120_000, "live={}", peak.live_objects);
    assert!(peak.peak_live_objects >= peak.live_objects);
    assert!(peak.peak_heap_pages >= peak.heap_pages);
    assert!(peak.heap_pages * CHUNK_SIZE >= peak.live_objects);

    rt.maybe_collect_garbage();
    assert!(rt.gc_stats().collections >= 1, "top-level GC must run after the call returns");
    assert!(
        rt.gc_stats().last_memory.peak_live_objects >= peak.live_objects,
        "peak high-water must survive collection"
    );
    let marker = rt.eval_script("keep.length").unwrap();
    assert_eq!(rt.val_to_string(&marker), "60000");
}

#[test]
fn hundred_temporary_allocation_cycles_keep_pause_and_arena_bounded() {
    let mut rt = runtime();
    rt.eval_script("globalThis.anchor = { keep: 1 };").unwrap();
    rt.collect_garbage();
    let base_cap = rt.heap.capacity();
    let mut max_pause = 0u64;
    for round in 0..100 {
        rt.eval_script(
            "var junk = []; for (let i = 0; i < 2000; i++) junk.push([i, i + 1]); junk = null;",
        )
        .unwrap_or_else(|e| panic!("round {round} failed: {e}"));
        rt.collect_garbage();
        let stats = rt.gc_stats();
        max_pause = max_pause.max(stats.last_pause_us);
        assert!(
            stats.last_swept_slots < 20_000,
            "round {round}: sweep visited {} slots",
            stats.last_swept_slots
        );
        assert_eq!(stats.last_memory.live_objects, stats.last_live_objects);
    }
    assert!(
        max_pause < 16_000,
        "typical live-set continuation pause exceeded 16 ms: {max_pause} us"
    );
    assert!(
        rt.heap.capacity() <= base_cap + 1024,
        "arena pages grew across 100 cycles: base={base_cap} after={}",
        rt.heap.capacity()
    );
    let check = rt.eval_script("anchor.keep").unwrap();
    assert_eq!(rt.val_to_string(&check), "1");
}

/// Reproducible SmartCaptcha-class synthetic: obfuscated-style hash helpers
/// (`o1`) create small numeric arrays inside one synchronous call chain
/// (depth 25). The loop lives one level above the helper; at ~520k iterations
/// it allocates ~3.12M arrays before any top-level GC can run.
/// Run with: cargo test -p ferrum_js --test js_gc_memory --locked -- --ignored --nocapture peak_rss
#[test]
#[ignore = "manual peak-RSS/GC benchmark, run with --ignored --nocapture"]
fn peak_rss_single_synchronous_call_benchmark() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };
    use std::time::Instant;

    const SCRIPT: &str = r#"
    function o1(t, e) {
      t = [t[0] >>> 16, 65535 & t[0], t[1] >>> 16, 65535 & t[1]];
      e = [e[0] >>> 16, 65535 & e[0], e[1] >>> 16, 65535 & e[1]];
      var r = [0, 0, 0, 0];
      r[3] += t[3] + e[3]; r[2] += r[3] >>> 16; r[3] &= 65535;
      r[2] += t[2] + e[2]; r[1] += r[2] >>> 16; r[2] &= 65535;
      r[1] += t[1] + e[1]; r[0] += r[1] >>> 16; r[1] &= 65535;
      r[0] += t[0] + e[0]; r[0] &= 65535;
      return [r[0] << 16 | r[1], r[2] << 16 | r[3]];
    }
    function work(n) {
      let acc = 0;
      for (let i = 0; i < n; i++) {
        let r = o1([acc & 65535, (acc >>> 16) & 65535], [i & 65535, (i * 31) & 65535]);
        acc = (r[0] ^ r[1]) | 0;
      }
      return acc;
    }
    function recurse(depth, n) {
      if (depth === 0) return work(n);
      return recurse(depth - 1, n) + 1;
    }
    recurse(24, 520000)
    "#;

    let mut rt = runtime();
    let baseline = ferrum_platform::current_process_memory_bytes().unwrap_or((0, 0));
    let stop = Arc::new(AtomicBool::new(false));
    let peak_ws = Arc::new(AtomicU64::new(0));
    let peak_priv = Arc::new(AtomicU64::new(0));
    let sampler = {
        let stop = Arc::clone(&stop);
        let peak_ws = Arc::clone(&peak_ws);
        let peak_priv = Arc::clone(&peak_priv);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some((ws, pr)) = ferrum_platform::current_process_memory_bytes() {
                    peak_ws.fetch_max(ws, Ordering::Relaxed);
                    peak_priv.fetch_max(pr, Ordering::Relaxed);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        })
    };
    let begin = Instant::now();
    let result = rt.eval_script(SCRIPT).expect("synthetic hash burst should succeed");
    let elapsed = begin.elapsed();
    stop.store(true, Ordering::Relaxed);
    sampler.join().unwrap();

    let peak_mem = rt.heap_memory_stats();
    let cap = rt.heap.capacity();
    let peak_ws_mib = peak_ws.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let peak_priv_mib = peak_priv.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let baseline_mib = baseline.0 as f64 / (1024.0 * 1024.0);
    println!(
        "synthetic burst: elapsed={elapsed:?} cap={cap} peak_live={} peak_pages={} object_bytes={} prop_bytes={} string_bytes={} array_bytes={} other={} total_bytes={} baseline_ws={baseline_mib:.1}MiB peak_ws={peak_ws_mib:.1}MiB peak_priv={peak_priv_mib:.1}MiB result={}",
        peak_mem.live_objects,
        peak_mem.heap_pages,
        peak_mem.object_bytes,
        peak_mem.prop_bytes,
        peak_mem.string_bytes,
        peak_mem.array_bytes,
        peak_mem.other_bytes,
        peak_mem.total_bytes,
        rt.val_to_string(&result)
    );
    assert_eq!(rt.val_to_string(&result), "78940");
    assert!(
        peak_mem.live_objects > 3_000_000,
        "expected >3M live arrays before GC, got {}",
        peak_mem.live_objects
    );
    assert!(
        peak_mem.array_bytes < 1024 * 1024,
        "synthetic numeric arrays must stay inline with no element buffers, got array_bytes={}",
        peak_mem.array_bytes
    );
    assert_eq!(peak_mem.heap_slots, peak_mem.heap_pages * CHUNK_SIZE);
    assert!(peak_mem.peak_live_objects >= peak_mem.live_objects);

    // Automatic collection (the same path as between JS turns): wholly dead
    // pages are queued for incremental release instead of being dropped in
    // the pause, matching the SmartCaptcha-class burst behaviour.
    let begin = Instant::now();
    rt.maybe_collect_garbage();
    let gc = begin.elapsed();
    let stats = rt.gc_stats();
    println!(
        "after auto GC: elapsed={gc:?} pause_us={} live_objects={} heap_pages={} swept_slots={} dropped_chunks={} deferred_chunks={} deferred_bytes={} total_bytes={} result={}",
        stats.last_pause_us,
        stats.last_live_objects,
        stats.last_memory.heap_pages,
        stats.last_swept_slots,
        stats.last_dropped_chunks,
        stats.last_deferred_chunks,
        stats.last_memory.deferred_bytes,
        stats.last_memory.total_bytes,
        rt.val_to_string(&result)
    );
    assert_eq!(stats.last_live_objects, stats.last_memory.live_objects);
    assert!(
        stats.last_deferred_chunks > 0,
        "a large burst should defer dead pages: {stats:?}"
    );
    assert_eq!(
        stats.last_memory.deferred_pages,
        stats.last_deferred_chunks
    );
    assert!(
        stats.last_memory.heap_pages < peak_mem.peak_heap_pages,
        "collection must release pages from the burst"
    );
}

/// The Performance panel must not turn its own metric read into a full heap
/// walk on every frame: repeated reads reuse a cached snapshot, a heap change
/// without a collection stays invisible until the cache expires, and a
/// collection refreshes both the exact GC accounting and the panel cache.
#[test]
fn performance_panel_heap_reads_are_cached_and_agree_with_exact_accounting() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.keep = [];
        for (let i = 0; i < 500; i++) keep.push({ i: i, label: "panel-" + i + "-payload" });
        "#,
    )
    .unwrap();
    rt.collect_garbage();
    let exact = rt.heap_memory_stats();
    let panel = rt.approx_heap_stats();
    assert_eq!(
        panel.0 as usize, exact.live_objects,
        "the panel must report the same object count as exact accounting"
    );
    assert_eq!(
        panel.1, exact.total_bytes,
        "the panel must report the same byte total as exact accounting"
    );

    // A heap mutation outside a collection changes exact accounting, while a
    // panel read inside the cache window still returns the cached snapshot.
    // This proves the panel really reused the previous scan (equal repeated
    // reads alone would also pass with a full scan every time).
    rt.eval_script(
        "for (let i = 0; i < 200; i++) keep.push({ added: i, label: 'panel-added-' + i });",
    )
    .unwrap();
    let panel_cached = rt.approx_heap_stats();
    assert_eq!(
        panel_cached, panel,
        "panel read inside the cache window must reuse the snapshot ({panel_cached:?} vs {panel:?})"
    );
    let exact_grown = rt.heap_memory_stats();
    assert!(
        exact_grown.live_objects >= exact.live_objects + 200,
        "heap mutation must be visible to exact accounting: {} -> {}",
        exact.live_objects,
        exact_grown.live_objects
    );

    // After a collection the panel reflects the swept heap again, and it
    // agrees with the post-GC snapshot.
    rt.eval_script("keep.length = 10;").unwrap();
    rt.collect_garbage();
    let after = rt.heap_memory_stats();
    let panel_after = rt.approx_heap_stats();
    assert_eq!(panel_after.0 as usize, after.live_objects);
    assert_eq!(panel_after.1, after.total_bytes);
    assert_eq!(
        panel_after.1, rt.gc_stats().last_memory.total_bytes,
        "the panel must stay consistent with the post-GC snapshot"
    );
    assert!(
        after.live_objects <= exact.live_objects,
        "dropping elements must not increase the live object count"
    );
    assert_ne!(
        panel_after, panel_cached,
        "the post-GC panel read must not be the pre-GC cached snapshot"
    );
}
