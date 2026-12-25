use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, wrap_dom_node, value::{JsObject, PropSlot}};
use ferrum_net::{HttpClient, Url};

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
    assert!(size_of::<JsObject>() <= 112, "JsObject grew to {}B", size_of::<JsObject>());
    assert!(size_of::<PropSlot>() <= 40, "PropSlot grew to {}B", size_of::<PropSlot>());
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
