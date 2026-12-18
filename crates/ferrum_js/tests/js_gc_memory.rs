use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, value::{JsObject, PropSlot}};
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
