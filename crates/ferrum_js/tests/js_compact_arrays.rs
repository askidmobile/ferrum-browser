//! Semantics of compact array payloads (inline numeric, heap `Vec<f64>`,
//! general `Vec<JsVal>`), prototype/shape compaction, and sparse transitions.
use ferrum_html::parse_html;
use ferrum_js::value::{ArrayPayload, ObjectKind};
use ferrum_js::{JsRuntime, JsVal, ObjId};
use ferrum_net::{HttpClient, Url};

/// True when the array still uses the compact numeric payload (inline f64 or
/// heap `Vec<f64>`), rather than the general `Vec<JsVal>`.
fn is_numeric_payload(rt: &JsRuntime, id: ObjId) -> bool {
    match payload(rt, id) {
        ArrayPayload::Inline0
        | ArrayPayload::Inline1(_)
        | ArrayPayload::Inline2(_)
        | ArrayPayload::Inline3(_)
        | ArrayPayload::Inline4(_)
        | ArrayPayload::Numbers(_) => true,
        ArrayPayload::Values(_) => false,
    }
}

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body></body>"),
        Url::parse("https://test.example/").unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, src: &str) -> String {
    let value = match rt.eval_script(src) {
        Ok(value) => value,
        Err(error) => panic!("script failed: {error:?}"),
    };
    rt.val_to_string(&value)
}

fn array_id(rt: &mut JsRuntime, expr: &str) -> ObjId {
    match rt.eval_script(expr) {
        Ok(JsVal::Object(id)) => id,
        other => panic!("expected array object from {expr}, got {other:?}"),
    }
}

fn payload(rt: &JsRuntime, id: ObjId) -> &ArrayPayload {
    match &rt.heap[id.0].kind {
        ObjectKind::Array(payload) => payload,
        _ => panic!("slot {} is not an array", id.0),
    }
}

#[test]
fn compact_array_representations_promote_without_changing_values() {
    let mut rt = runtime();
    rt.eval_script("globalThis.arr = [1, 2, 3, 4];").unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(matches!(
        payload(&rt, id),
        ArrayPayload::Inline4([1.0, 2.0, 3.0, 4.0])
    ));
    assert_eq!(eval(&mut rt, "arr.join('-')"), "1-2-3-4");

    // Appending a number keeps the compact numeric representation.
    rt.eval_script("arr.push(5);").unwrap();
    let id = array_id(&mut rt, "arr");
    match payload(&rt, id) {
        ArrayPayload::Numbers(values) => assert_eq!(values, &[1.0, 2.0, 3.0, 4.0, 5.0]),
        other => panic!("expected Numbers after push, got {other:?}"),
    }
    rt.eval_script("arr[2] = 30;").unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(
        matches!(payload(&rt, id), ArrayPayload::Numbers(values) if values[2] == 30.0),
        "numeric stores must stay compact"
    );

    // A non-number promotes to the general element vector.
    rt.eval_script("arr[1] = 'x';").unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(matches!(payload(&rt, id), ArrayPayload::Values(_)));
    assert_eq!(eval(&mut rt, "arr.join('-')"), "1-x-30-4-5");

    rt.eval_script("arr = [1, 2, 3, 4]; arr[0] = true;").unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(matches!(payload(&rt, id), ArrayPayload::Values(_)));
    assert_eq!(eval(&mut rt, "arr.join('-')"), "true-2-3-4");

    // Length truncation, fill and reverse keep inline numeric storage.
    rt.eval_script("arr = [1, 2, 3, 4]; arr.length = 2;").unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(matches!(
        payload(&rt, id),
        ArrayPayload::Inline2([1.0, 2.0])
    ));
    assert_eq!(eval(&mut rt, "arr.length + ':' + arr.join(',')"), "2:1,2");

    rt.eval_script("arr = [1, 2, 3, 4]; arr.fill(9, 1, 3);")
        .unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(matches!(
        payload(&rt, id),
        ArrayPayload::Inline4([1.0, 9.0, 9.0, 4.0])
    ));
    rt.eval_script("arr.reverse();").unwrap();
    let id = array_id(&mut rt, "arr");
    assert!(matches!(
        payload(&rt, id),
        ArrayPayload::Inline4([4.0, 9.0, 9.0, 1.0])
    ));

    rt.eval_script("globalThis.empty = []; globalThis.many = [10, 20, 30, 40, 50, 60];")
        .unwrap();
    let empty = array_id(&mut rt, "empty");
    assert!(matches!(payload(&rt, empty), ArrayPayload::Inline0));
    let many = array_id(&mut rt, "many");
    assert!(matches!(
        payload(&rt, many),
        ArrayPayload::Numbers(values) if values.len() == 6
    ));
}

#[test]
fn numeric_edge_values_preserve_bits_and_serialization() {
    let mut rt = runtime();
    rt.eval_script(
        "globalThis.edgeInline = [NaN, -0, Infinity, -Infinity];\
         globalThis.edgeHeap = [1, 2, 3, 4, 5, NaN, -0, Infinity, -Infinity];",
    )
    .unwrap();
    let edge_inline = array_id(&mut rt, "edgeInline");
    assert!(matches!(
        payload(&rt, edge_inline),
        ArrayPayload::Inline4(vals) if vals[0].is_nan() && vals[1] == 0.0 && vals[1].is_sign_negative()
    ));
    let edge_heap = array_id(&mut rt, "edgeHeap");
    assert!(matches!(
        payload(&rt, edge_heap),
        ArrayPayload::Numbers(values) if values.len() == 9 && values[0] == 1.0
    ));
    let out = eval(
        &mut rt,
        r#"
        let a = edgeInline, b = edgeHeap;
        [
          Object.is(a[0], NaN), Object.is(a[1], -0), 1 / a[1],
          String(a[2]), String(a[3]),
          Object.is(b[5], NaN), Object.is(b[6], -0), 1 / b[6],
          String(b[7]), String(b[8]),
          JSON.stringify(a), JSON.stringify(b)
        ].join('|')
        "#,
    );
    assert_eq!(
        out,
        "true|true|-Infinity|Infinity|-Infinity|true|true|-Infinity|Infinity|-Infinity|[null,0,null,null]|[1,2,3,4,5,null,0,null,null]"
    );
}

#[test]
fn array_protocol_surface_handles_compact_payloads() {
    let mut rt = runtime();
    let out = eval(
        &mut rt,
        r#"
        function run(a) {
          const mapped = a.map(x => x * 2);
          const filtered = a.filter(x => x % 2 === 0);
          const reduced = a.reduce((s, x) => s + x, 0);
          const sliced = a.slice(1, 3);
          const copied = [...a];
          const forof = [];
          for (const x of a) forof.push(x);
          const entries = Object.entries(a).map(([k, v]) => k + ':' + v).join(',');
          const keys = Object.keys(a).join(',');
          const sorted = a.slice().sort((x, y) => y - x);
          const filled = a.slice(); filled.fill(9, 1, 3);
          const withRepl = a.with(1, 7);
          const toSorted = a.toSorted((x, y) => x - y);
          const toSpliced = a.toSpliced(1, 1, 8);
          const spliced = a.slice(); spliced.splice(1, 1, 8);
          return [
            a.join('-'), mapped.join(','), filtered.join(','), reduced,
            sliced.join(','), copied.join(','), forof.join(','),
            entries, keys, sorted.join(','), filled.join(','),
            withRepl.join(','), toSorted.join(','), toSpliced.join(','),
            spliced.join(','), a.indexOf(3), a.includes(4), a.length
          ].join('|');
        }
        const inline = [2, 3, 4, 5];
        const heap = [2, 3, 4, 5, 6];
        heap.length = 4;
        const r1 = run(inline);
        const r2 = run(heap);
        let m = [1, 2, 3, 4];
        m.push(5);
        m.unshift(0);
        m.splice(2, 1, 7);
        const src = [5, , 7, 8];
        const [first, ...rest] = src;
        const spread = [...src];
        [r1 === r2 ? r1 : ('MISMATCH ' + r1 + ' <> ' + r2),
         m.join(','), src.length, 1 in src, first,
         rest.length, rest[0] === undefined, spread.length, 1 in spread,
         spread.join(',')].join('##')
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "2-3-4-5|4,6,8,10|2,4|14|3,4|2,3,4,5|2,3,4,5|",
            "0:2,1:3,2:4,3:5|0,1,2,3|5,4,3,2|2,9,9,5|2,7,4,5|",
            "2,3,4,5|2,8,4,5|2,8,4,5|1|true|4",
            "##0,1,7,3,4,5##4##false##5##3##true##4##true##5,,7,8"
        )
    );
}

#[test]
fn descriptors_freeze_proxy_and_species_observe_compact_arrays() {
    let mut rt = runtime();
    let out = eval(
        &mut rt,
        r#"
        let a = [1, 2, 3, 4];
        Object.defineProperty(a, "2", { value: 9, writable: false, enumerable: true, configurable: false });
        let d = Object.getOwnPropertyDescriptor(a, "2");
        let frozen = Object.freeze([1, 2, 3, 4]);
        let sealed = Object.seal([1, 2, 3, 4]);
        let get = Object.defineProperty([1, 2, 3, 4], "0", { get() { return 42; }, enumerable: true, configurable: true });
        let proxy = new Proxy([1, 2, 3, 4], {
          get(t, k, r) { return k === "2" ? 77 : Reflect.get(t, k, r); }
        });
        let proxyDestr = [...proxy];
        class Sub extends Array { static get [Symbol.species]() { return Array; } }
        let sub = new Sub();
        sub.push(1, 2, 3, 4, 5);
        let speciesResult = sub.map(x => x * 2);
        let holes = [1, , 3, 4];
        let [h0, h1, h2, h3] = holes;
        [
          a.join(','), d.value, d.writable, d.configurable,
          Object.isFrozen(frozen), Object.isSealed(sealed),
          get[0], get.join(','), proxyDestr.join(','), speciesResult.join(','),
          holes.length, String(h0), String(h1), String(h2), String(h3),
          JSON.stringify(holes), Array.isArray(frozen), Array.isArray(proxy)
        ].join('|')
        "#,
    );
    assert_eq!(
        out,
        "1,2,9,4|9|false|false|true|true|42|42,2,3,4|1,2,77,4|2,4,6,8,10|4|1|undefined|3|4|[1,null,3,4]|true|true"
    );
}

#[test]
fn typed_arrays_shared_memory_and_structured_clone_remain_intact() {
    let mut http = HttpClient::new();
    http.embedder_policy = ferrum_net::EmbedderPolicy::RequireCorp;
    let mut rt = JsRuntime::new_document(
        parse_html("<body></body>"),
        Url::parse("https://test.example/").unwrap(),
        http,
        true,
    );
    let out = eval(
        &mut rt,
        r#"
        let t = new Uint8Array([1, 2, 3, 4]);
        t[1] = 9;
        let f = new Float64Array(2);
        f[0] = -0;
        f[1] = NaN;
        let sab = new SharedArrayBuffer(16);
        let s = new Int32Array(sab);
        s[0] = 7;
        s[1] = 8;
        let a = [1, 2, 3, 4, 5, 6];
        let d = [9, 8, 7, 6];
        let b = ["x", 2, 3, 4];
        let c = [1, , 3, 4];
        let ca = structuredClone(a);
        let cd = structuredClone(d);
        let cb = structuredClone(b);
        let cc = structuredClone(c);
        [
          t.join('-'), Array.from(t).join(','),
          Object.is(f[0], -0), Number.isNaN(f[1]),
          s[0], s[1], s.buffer === sab, ArrayBuffer.isView(t),
          ca.join(','), cb.join(','), cc.length, 1 in cc, JSON.stringify(cc),
          ca !== a, cd.join(',')
        ].join('|')
        "#,
    );
    assert_eq!(
        out,
        "1-9-3-4|1,9,3,4|true|true|7|8|true|true|1,2,3,4,5,6|x,2,3,4|4|false|[1,null,3,4]|true|9,8,7,6"
    );
}

#[test]
fn gc_preserves_mixed_compact_arrays_and_keeps_numeric_arrays_readable() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.keepMixed = [{ tag: "a" }, "str", 3];
        globalThis.keepNumbers = [10, 20, 30, 40, 50, 60];
        globalThis.keepInline = [1, 2, 3, 4];
        let scratch = [];
        for (let i = 0; i < 20000; i++) scratch.push([i, i + 1, i + 2, i + 3, i + 4]);
        scratch = null;
        "#,
    )
    .unwrap();
    let before = rt.heap_memory_stats();
    assert!(
        before.peak_live_objects >= 20_000,
        "expected burst high-water >=20k, got {before:?}"
    );
    rt.collect_garbage();
    let out = eval(
        &mut rt,
        "[keepMixed[0].tag, keepMixed[1], keepMixed[2], keepNumbers[5], keepInline[3]].join('|')",
    );
    assert_eq!(out, "a|str|3|60|4");
    let after = rt.heap_memory_stats();
    assert!(
        after.live_objects < 5_000 && after.live_objects < before.peak_live_objects,
        "temporary compact arrays must be collected: before_peak={} after_live={}",
        before.peak_live_objects,
        after.live_objects
    );
}

#[test]
fn prototype_and_shape_compaction_preserves_lookup_semantics() {
    let mut rt = runtime();
    let out = eval(
        &mut rt,
        r#"
        const proto = { inherited: 5 };
        const o = Object.create(proto, { own: { value: 7, enumerable: true } });
        let chain = [];
        let cur = o;
        while (cur !== null && chain.length < 6) {
          const parent = Object.getPrototypeOf(cur);
          chain.push(parent === proto ? 'custom' : parent === Object.prototype ? 'obj' : 'null');
          cur = parent;
        }
        let big = {};
        for (let i = 0; i < 100; i++) big['k' + i] = i;
        for (let i = 0; i < 100; i += 3) delete big['k' + i];
        let sum = 0;
        for (let k in big) sum += big[k];
        function point(x, y) { return { x, y }; }
        let pts = [point(1, 2), point(3, 4), point(5, 6)];
        let ptsSum = pts.reduce((s, p) => s + p.x + p.y, 0);
        let q = {};
        Object.setPrototypeOf(q, proto);
        q.__proto__ = null;
        [
          chain.join(','), big.k1, String(big.k0), sum, ptsSum,
          Object.getPrototypeOf(q) === null,
          Object.getPrototypeOf(point(1, 2)) === Object.prototype,
          o.own, o.inherited
        ].join('|')
        "#,
    );
    assert_eq!(out, "custom,obj,null|1|undefined|3267|21|true|true|7|5");
}

#[test]
fn array_length_and_sparse_transitions_handle_compact_payloads() {
    let mut rt = runtime();
    let out = eval(
        &mut rt,
        r#"
        let a = [1, 2, 3, 4];
        a[7] = 8;
        let gap = [a.length, 4 in a, 7 in a, String(a[5]), JSON.stringify(a)].join('|');
        a.length = 3;
        let truncated = [a.length, a.join(','), 7 in a].join('|');
        let b = [1, 2, 3, 4, 5, 6, 7, 8];
        b.length = 2;
        let numsTrunc = [b.length, b.join(','), 2 in b].join('|');
        let c = [1, 2, 3, 4];
        c[100] = 5;
        let far = [
          c.length, 4 in c, 99 in c, 100 in c, String(c[100]),
          JSON.stringify(c.slice(0, 5))
        ].join('|');
        let d = [1, 2, 3, 4];
        d.length = 10;
        let grow = [d.length, 5 in d, String(d[5])].join('|');
        [gap, truncated, numsTrunc, far, grow].join('##')
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "8|false|true|undefined|[1,2,3,4,null,null,null,8]",
            "##3|1,2,3|false",
            "##2|1,2|false",
            "##101|false|false|true|5|[1,2,3,4,null]",
            "##10|false|undefined"
        )
    );
}

#[test]
fn numeric_loops_operate_on_compact_array_payloads() {
    let mut rt = runtime();
    let out = eval(
        &mut rt,
        r#"
        function sum(a) {
          let s = 0;
          for (let i = 0; i < a.length; i++) s += a[i];
          return s;
        }
        function inc(a) {
          for (let i = 0; i < a.length; i++) a[i] = a[i] * 2 + 1;
          return a.join(',');
        }
        let a = [1, 2, 3, 4];
        let b = [1, 2, 3, 4, 5, 6, 7];
        [sum(a), sum(b), inc(a), inc(b)].join('|')
        "#,
    );
    assert_eq!(out, "10|28|3,5,7,9|3,5,7,9,11,13,15");
}

#[test]
fn pop_shift_splice_and_fill_keep_compact_numeric_payloads() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.popInline = [1, 2, 3, 4];
        globalThis.popInlineValue = popInline.pop();
        globalThis.popHeap = [1, 2, 3, 4, 5, 6];
        globalThis.popHeapValue = popHeap.pop();
        globalThis.popToInline = [1, 2, 3, 4, 5];
        globalThis.popToInlineA = popToInline.pop();
        globalThis.popToInlineB = popToInline.pop();
        globalThis.shiftHeap = [1, 2, 3, 4, 5, 6];
        globalThis.shiftHeapValue = shiftHeap.shift();
        globalThis.shiftToInline = [1, 2, 3, 4, 5];
        globalThis.shiftToInlineValue = shiftToInline.shift();
        globalThis.shiftInline = [1, 2, 3, 4];
        globalThis.shiftInlineValue = shiftInline.shift();
        globalThis.spliceHeap = [1, 2, 3, 4, 5, 6];
        globalThis.spliceHeapRemoved = spliceHeap.splice(1, 2, 9);
        globalThis.spliceInline = [1, 2, 3, 4];
        globalThis.spliceInlineRemoved = spliceInline.splice(1, 1, 8);
        globalThis.unshiftHeap = [1, 2, 3, 4, 5, 6];
        globalThis.unshiftHeapLen = unshiftHeap.unshift(0);
        globalThis.filledZeros = new Array(6).fill(0);
        globalThis.filledSmall = new Array(3).fill(7);
        globalThis.filledExplicit = [1, 2, 3, 4, 5, 6];
        filledExplicit.fill(4);
        "#,
    )
    .unwrap();

    let pop_inline = array_id(&mut rt, "popInline");
    assert!(matches!(
        payload(&rt, pop_inline),
        ArrayPayload::Inline3([1.0, 2.0, 3.0])
    ));
    let pop_heap = array_id(&mut rt, "popHeap");
    assert!(matches!(
        payload(&rt, pop_heap),
        ArrayPayload::Numbers(values) if values == &[1.0, 2.0, 3.0, 4.0, 5.0]
    ));
    let pop_to_inline = array_id(&mut rt, "popToInline");
    assert!(matches!(
        payload(&rt, pop_to_inline),
        ArrayPayload::Inline3([1.0, 2.0, 3.0])
    ));
    let shift_heap = array_id(&mut rt, "shiftHeap");
    assert!(matches!(
        payload(&rt, shift_heap),
        ArrayPayload::Numbers(values) if values == &[2.0, 3.0, 4.0, 5.0, 6.0]
    ));
    let shift_to_inline = array_id(&mut rt, "shiftToInline");
    assert!(matches!(
        payload(&rt, shift_to_inline),
        ArrayPayload::Inline4([2.0, 3.0, 4.0, 5.0])
    ));
    let shift_inline = array_id(&mut rt, "shiftInline");
    assert!(matches!(
        payload(&rt, shift_inline),
        ArrayPayload::Inline3([2.0, 3.0, 4.0])
    ));
    let splice_heap = array_id(&mut rt, "spliceHeap");
    assert!(matches!(
        payload(&rt, splice_heap),
        ArrayPayload::Numbers(values) if values == &[1.0, 9.0, 4.0, 5.0, 6.0]
    ));
    let splice_inline = array_id(&mut rt, "spliceInline");
    assert!(matches!(
        payload(&rt, splice_inline),
        ArrayPayload::Inline4([1.0, 8.0, 3.0, 4.0])
    ));
    let unshift_heap = array_id(&mut rt, "unshiftHeap");
    assert!(matches!(
        payload(&rt, unshift_heap),
        ArrayPayload::Numbers(values) if values == &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    ));
    let filled_zeros = array_id(&mut rt, "filledZeros");
    assert!(matches!(
        payload(&rt, filled_zeros),
        ArrayPayload::Numbers(values) if values.len() == 6 && values.iter().all(|&n| n == 0.0)
    ));
    let filled_small = array_id(&mut rt, "filledSmall");
    assert!(matches!(
        payload(&rt, filled_small),
        ArrayPayload::Inline3([7.0, 7.0, 7.0])
    ));
    let filled_explicit = array_id(&mut rt, "filledExplicit");
    assert!(matches!(
        payload(&rt, filled_explicit),
        ArrayPayload::Numbers(values) if values.len() == 6 && values.iter().all(|&n| n == 4.0)
    ));

    let out = eval(
        &mut rt,
        r#"
        [
          popInlineValue, popHeapValue, popToInlineA, popToInlineB,
          shiftHeapValue, shiftToInlineValue, shiftInlineValue,
          popInline.length, popInline.join(','),
          popHeap.length, popHeap.join(','),
          popToInline.length, popToInline.join(','),
          shiftHeap.length, shiftHeap.join(','),
          shiftToInline.length, shiftToInline.join(','),
          shiftInline.length, shiftInline.join(','),
          spliceHeap.length, spliceHeap.join(','), spliceHeapRemoved.join(','),
          spliceInline.length, spliceInline.join(','), spliceInlineRemoved.join(','),
          unshiftHeapLen, unshiftHeap.join(','),
          filledZeros.length, filledZeros.join(','), 0 in filledZeros,
          filledSmall.join(','), filledExplicit.join(',')
        ].join('|')
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "4|6|5|4|1|1|1|",
            "3|1,2,3|5|1,2,3,4,5|3|1,2,3|",
            "5|2,3,4,5,6|4|2,3,4,5|3|2,3,4|",
            "5|1,9,4,5,6|2,3|4|1,8,3,4|2|",
            "7|0,1,2,3,4,5,6|",
            "6|0,0,0,0,0,0|true|7,7,7|4,4,4,4,4,4"
        )
    );
}

#[test]
fn numeric_mutations_keep_edge_bits_and_fall_back_for_holes_and_descriptors() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.edgePop = [NaN, -0, Infinity, -Infinity, 7];
        globalThis.edgePopValue = edgePop.pop();
        globalThis.edgeShift = [NaN, -0, Infinity, 5, 6];
        globalThis.edgeShiftValue = edgeShift.shift();
        globalThis.edgeSplice = [NaN, -0, 1, 2, 3, 4];
        globalThis.edgeSpliceRemoved = edgeSplice.splice(1, 2, -0, NaN);
        globalThis.edgeFill = [NaN, -0, 3, 4, 5, 6];
        edgeFill.fill(-0);

        globalThis.holeArray = [1, 2, 3, 4];
        delete holeArray[1];
        globalThis.holePop = holeArray.pop();
        globalThis.holeLength = holeArray.length;

        globalThis.named = [1, 2, 3, 4];
        named.extra = true;
        globalThis.namedPop = named.pop();
        globalThis.namedShift = named.shift();
        globalThis.namedSplice = named.splice(0, 1);

        globalThis.def = [1, 2, 3, 4];
        Object.defineProperty(def, "1", { get() { return 9; }, configurable: true });
        globalThis.defPop = def.pop();

        globalThis.mixed = [1, 2, 3, 4];
        mixed[1] = "x";
        globalThis.mixedPop = mixed.pop();
        globalThis.mixedSplice = mixed.splice(0, 1);

        globalThis.frozen = Object.freeze([1, 2, 3]);
        globalThis.frozenPop = (() => {
          try { frozen.pop(); return "no-throw"; }
          catch (e) { return e instanceof TypeError ? "TypeError" : e.name; }
        })();

        globalThis.sealed = Object.seal([1, 2, 3]);
        globalThis.sealedPop = (() => {
          try { sealed.pop(); return "no-throw"; }
          catch (e) { return e instanceof TypeError ? "TypeError" : e.name; }
        })();
        "#,
    )
    .unwrap();

    let edge_pop = array_id(&mut rt, "edgePop");
    assert!(matches!(
        payload(&rt, edge_pop),
        ArrayPayload::Inline4(values)
            if values[0].is_nan()
                && values[1] == 0.0
                && values[1].is_sign_negative()
                && values[2].is_infinite()
                && values[2].is_sign_positive()
                && values[3].is_infinite()
                && values[3].is_sign_negative()
    ));
    let edge_shift = array_id(&mut rt, "edgeShift");
    assert!(matches!(
        payload(&rt, edge_shift),
        ArrayPayload::Inline4(values)
            if values[0] == 0.0
                && values[0].is_sign_negative()
                && values[1].is_infinite()
                && values[1].is_sign_positive()
    ));
    let edge_splice = array_id(&mut rt, "edgeSplice");
    assert!(matches!(
        payload(&rt, edge_splice),
        ArrayPayload::Numbers(values)
            if values.len() == 6
                && values[0].is_nan()
                && values[1] == 0.0
                && values[1].is_sign_negative()
                && values[2].is_nan()
    ));
    let edge_fill = array_id(&mut rt, "edgeFill");
    assert!(matches!(
        payload(&rt, edge_fill),
        ArrayPayload::Numbers(values)
            if values.len() == 6
                && values.iter().all(|n| *n == 0.0 && n.is_sign_negative())
    ));
    let hole_array = array_id(&mut rt, "holeArray");
    assert!(matches!(payload(&rt, hole_array), ArrayPayload::Values(_)));
    let named = array_id(&mut rt, "named");
    assert!(matches!(payload(&rt, named), ArrayPayload::Values(_)));
    let mixed = array_id(&mut rt, "mixed");
    assert!(matches!(payload(&rt, mixed), ArrayPayload::Values(_)));

    let out = eval(
        &mut rt,
        r#"
        [
          Object.is(edgePop[0], NaN), Object.is(edgePop[1], -0), 1 / edgePop[1],
          String(edgePop[2]), String(edgePop[3]), edgePopValue,
          Object.is(edgeShift[0], -0), 1 / edgeShift[0],
          String(edgeShift[1]), edgeShift[2], edgeShift[3], String(edgeShiftValue),
          Object.is(edgeSplice[0], NaN), Object.is(edgeSplice[1], -0),
          Object.is(edgeSplice[2], NaN), edgeSplice[3], edgeSplice[4], edgeSplice[5],
          Object.is(edgeSpliceRemoved[0], -0), edgeSpliceRemoved[1],
          Object.is(edgeFill[0], -0), 1 / edgeFill[5],
          holePop, holeLength, 1 in holeArray, holeArray.join(','),
          namedPop, namedShift, namedSplice.join(','), named.join(','), named.extra,
          defPop, def.length, def[1], def.join(','),
          mixedPop, mixedSplice.join(','), mixed.join(','),
          frozenPop, sealedPop
        ].join('|')
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "true|true|-Infinity|Infinity|-Infinity|7|",
            "true|-Infinity|Infinity|5|6|NaN|",
            "true|true|true|2|3|4|true|1|",
            "true|-Infinity|",
            "4|3|false|1,,3|",
            "4|1|2|3|true|",
            "4|3|9|1,9,3|",
            "4|1|x,3|",
            "TypeError|TypeError"
        )
    );
}

#[test]
fn numeric_loop_append_and_structured_clone_keep_compact_payloads() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        function build(n) {
          let a = [];
          for (let i = 0; i < n; i++) a[i] = i * 2;
          return a;
        }
        globalThis.warmed = build(16);
        globalThis.warmedLen = warmed.length;
        globalThis.built = build(400);
        globalThis.zeros = new Array(6).fill(0);
        globalThis.cloneHeap = structuredClone([1, 2, 3, 4, 5, 6]);
        globalThis.cloneInline = structuredClone([1, 2, 3, 4]);
        globalThis.cloneMixed = structuredClone(["x", 2, 3, 4]);
        globalThis.cloneHoles = structuredClone([1, , 3, 4]);
        globalThis.cloneEdge = structuredClone([NaN, -0, Infinity, -Infinity, 9, 8]);
        "#,
    )
    .unwrap();

    let built = array_id(&mut rt, "built");
    match payload(&rt, built) {
        ArrayPayload::Numbers(values) => {
            assert_eq!(values.len(), 400);
            assert_eq!(values[0], 0.0);
            assert_eq!(values[200], 400.0);
            assert_eq!(values[399], 798.0);
        }
        other => panic!("numeric-loop append must keep compact Numbers, got {other:?}"),
    }
    assert_eq!(eval(&mut rt, "warmedLen"), "16");
    let warmed = array_id(&mut rt, "warmed");
    assert!(is_numeric_payload(&rt, warmed));

    let zeros = array_id(&mut rt, "zeros");
    assert!(matches!(
        payload(&rt, zeros),
        ArrayPayload::Numbers(values) if values.len() == 6 && values.iter().all(|&n| n == 0.0)
    ));
    let clone_heap = array_id(&mut rt, "cloneHeap");
    assert!(matches!(
        payload(&rt, clone_heap),
        ArrayPayload::Numbers(values) if values == &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    ));
    let clone_inline = array_id(&mut rt, "cloneInline");
    assert!(matches!(
        payload(&rt, clone_inline),
        ArrayPayload::Inline4([1.0, 2.0, 3.0, 4.0])
    ));
    let clone_mixed = array_id(&mut rt, "cloneMixed");
    assert!(matches!(payload(&rt, clone_mixed), ArrayPayload::Values(_)));
    let clone_holes = array_id(&mut rt, "cloneHoles");
    assert!(matches!(payload(&rt, clone_holes), ArrayPayload::Values(_)));
    let clone_edge = array_id(&mut rt, "cloneEdge");
    assert!(matches!(
        payload(&rt, clone_edge),
        ArrayPayload::Numbers(values)
            if values.len() == 6
                && values[0].is_nan()
                && values[1] == 0.0
                && values[1].is_sign_negative()
                && values[2].is_infinite()
                && values[2].is_sign_positive()
                && values[3].is_infinite()
                && values[3].is_sign_negative()
    ));

    let out = eval(
        &mut rt,
        r#"
        [
          built.length, built[0], built[200], built[399], warmed.length, warmed[15],
          zeros.length, zeros.join(','), 0 in zeros,
          cloneHeap.join(','), cloneInline.join(','), cloneMixed.join(','),
          cloneHoles.length, 1 in cloneHoles, JSON.stringify(cloneHoles),
          Object.is(cloneEdge[0], NaN), Object.is(cloneEdge[1], -0), 1 / cloneEdge[1],
          String(cloneEdge[2]), String(cloneEdge[3])
        ].join('|')
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "400|0|400|798|16|30|",
            "6|0,0,0,0,0,0|true|",
            "1,2,3,4,5,6|1,2,3,4|x,2,3,4|",
            "4|false|[1,null,3,4]|",
            "true|true|-Infinity|Infinity|-Infinity"
        )
    );
}

#[test]
fn fill_fast_paths_observe_prototypes_proxies_and_integrity() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        globalThis.fillProtoLog = [];
        globalThis.fillProto = Object.create(Array.prototype);
        Object.defineProperty(fillProto, "1", {
          configurable: true,
          get() { return "get"; },
          set(v) { fillProtoLog.push(v); }
        });

        // Sparse receiver with an inherited indexed accessor: the whole-array
        // replacement fast path must bail out and route writes through [[Set]].
        globalThis.fillProtoArray = new Array(5);
        Object.setPrototypeOf(fillProtoArray, fillProto);
        fillProtoArray.fill(9);

        // Existing own dense elements shadow the inherited accessor; filling
        // them in place must not call the prototype setter.
        globalThis.fillDenseProto = [1, 2, 3, 4, 5, 6];
        Object.setPrototypeOf(fillDenseProto, fillProto);
        fillDenseProto.fill(8);

        globalThis.fillProxyLog = [];
        globalThis.fillProxyTarget = [1, 2, 3, 4];
        globalThis.fillProxy = new Proxy(fillProxyTarget, {
          set(t, k, v) {
            fillProxyLog.push(String(k));
            return Reflect.set(t, k, v);
          }
        });
        globalThis.fillProxyResult = fillProxy.fill(7);

        globalThis.fillReadonly = [1, 2, 3, 4];
        Object.defineProperty(fillReadonly, "1", {
          value: 2,
          writable: false,
          configurable: false,
          enumerable: true
        });
        globalThis.fillReadonlyError = "";
        try { fillReadonly.fill(6); }
        catch (e) { fillReadonlyError = e instanceof TypeError ? "TypeError" : e.name; }

        globalThis.fillSealed = Object.seal([1, 2, 3, 4, 5, 6]);
        globalThis.fillSealedResult = fillSealed.fill(4);

        globalThis.fillFrozen = Object.freeze([1, 2, 3, 4]);
        globalThis.fillFrozenError = "";
        try { fillFrozen.fill(5); }
        catch (e) { fillFrozenError = e instanceof TypeError ? "TypeError" : e.name; }

        globalThis.fillRigid = [1, 2, 3, 4, 5, 6];
        Object.defineProperty(fillRigid, "length", { writable: false });
        globalThis.fillRigidResult = fillRigid.fill(2);

        globalThis.FillSub = class extends Array {};
        globalThis.fillSub = new FillSub();
        fillSub.push(1, 2, 3, 4, 5, 6);
        fillSub.fill(3);
        globalThis.fillSubHoles = new FillSub();
        fillSubHoles.length = 6;
        fillSubHoles.fill(5);
        "#,
    )
    .unwrap();

    let out = eval(
        &mut rt,
        r#"
        [
          fillProtoLog.join(","),
          fillProtoArray.length,
          Object.hasOwn(fillProtoArray, "1"),
          fillProtoArray[1],
          fillProtoArray.join(","),
          fillDenseProto.join(","),
          fillProxyResult === fillProxy,
          fillProxyLog.join(","),
          fillProxyTarget.join(","),
          fillProxy[2],
          fillReadonlyError,
          fillReadonly.join(","),
          fillSealedResult === fillSealed,
          Object.isSealed(fillSealed),
          fillSealed.join(","),
          fillFrozenError,
          fillFrozen.join(","),
          fillRigidResult === fillRigid,
          fillRigid.length,
          fillRigid.join(","),
          fillSub instanceof FillSub,
          Array.isArray(fillSub),
          fillSub.join(","),
          fillSubHoles instanceof FillSub,
          fillSubHoles.length,
          fillSubHoles.join(",")
        ].join("|")
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "9|5|false|get|9,get,9,9,9|",
            "8,8,8,8,8,8|true|0,1,2,3|7,7,7,7|7|",
            "TypeError|6,2,3,4|true|true|4,4,4,4,4,4|TypeError|1,2,3,4|true|6|",
            "2,2,2,2,2,2|true|true|3,3,3,3,3,3|true|6|5,5,5,5,5,5"
        )
    );

    let proto_array = array_id(&mut rt, "fillProtoArray");
    assert!(matches!(payload(&rt, proto_array), ArrayPayload::Values(_)));
    let dense_proto = array_id(&mut rt, "fillDenseProto");
    assert!(matches!(
        payload(&rt, dense_proto),
        ArrayPayload::Numbers(values) if values.iter().all(|&n| n == 8.0)
    ));
    let sealed = array_id(&mut rt, "fillSealed");
    assert!(matches!(
        payload(&rt, sealed),
        ArrayPayload::Numbers(values) if values.iter().all(|&n| n == 4.0)
    ));
    let sub = array_id(&mut rt, "fillSub");
    assert!(is_numeric_payload(&rt, sub));
    let sub_holes = array_id(&mut rt, "fillSubHoles");
    assert!(matches!(
        payload(&rt, sub_holes),
        ArrayPayload::Numbers(values) if values.len() == 6 && values.iter().all(|&n| n == 5.0)
    ));
}

#[test]
fn mutation_fallbacks_preserve_holes_props_accessors_and_prototypes() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        // pop when the last index is a hole (fast path must be skipped).
        globalThis.popHole = [1, 2, 3, 4];
        delete popHole[3];
        globalThis.popHoleValue = popHole.pop();

        // pop reading an accessor at the last index.
        globalThis.popAccessor = [1, 2, 3, 4];
        globalThis.popAccessorCalls = 0;
        Object.defineProperty(popAccessor, "3", {
          configurable: true,
          enumerable: true,
          get() { popAccessorCalls++; return 40; }
        });
        globalThis.popAccessorValue = popAccessor.pop();

        // shift across a hole, and with a named property.
        globalThis.shiftHole = [1, , 3, 4];
        globalThis.shiftHoleFirst = shiftHole.shift();
        globalThis.shiftProps = [1, 2, 3, 4];
        shiftProps.extra = "x";
        globalThis.shiftPropsFirst = shiftProps.shift();

        // splice replacing a hole with a number.
        globalThis.spliceHole = [1, , 3, 4];
        globalThis.spliceHoleRemoved = spliceHole.splice(1, 1, 9);

        // splice with a named property and with a getter in the removed range.
        globalThis.spliceProps = [1, 2, 3, 4];
        spliceProps.extra = "y";
        globalThis.splicePropsRemoved = spliceProps.splice(0, 1);
        globalThis.spliceGet = [1, 2, 3, 4];
        Object.defineProperty(spliceGet, "2", {
          configurable: true,
          enumerable: true,
          get() { return 9; }
        });
        globalThis.spliceGetRemoved = spliceGet.splice(1, 2);

        // Growing via unshift must consult prototype indexed properties.
        globalThis.unshiftProtoLog = [];
        globalThis.unshiftProto = Object.create(Array.prototype);
        Object.defineProperty(unshiftProto, "4", {
          configurable: true,
          set(v) { unshiftProtoLog.push(v); }
        });
        globalThis.unshiftTarget = [1, 2, 3, 4];
        Object.setPrototypeOf(unshiftTarget, unshiftProto);
        globalThis.unshiftResult = unshiftTarget.unshift(9);

        globalThis.unshiftRoProto = Object.create(Array.prototype);
        Object.defineProperty(unshiftRoProto, "4", {
          configurable: true,
          value: 0,
          writable: false
        });
        globalThis.unshiftRo = [1, 2, 3, 4];
        Object.setPrototypeOf(unshiftRo, unshiftRoProto);
        globalThis.unshiftRoError = "";
        try { unshiftRo.unshift(9); }
        catch (e) { unshiftRoError = e instanceof TypeError ? "TypeError" : e.name; }

        // Proxy receiver: unshift goes through proxy traps, not the fast path.
        globalThis.unshiftProxyLog = [];
        globalThis.unshiftProxyTarget = [1, 2, 3, 4];
        globalThis.unshiftProxy = new Proxy(unshiftProxyTarget, {
          set(t, k, v) {
            unshiftProxyLog.push(String(k));
            return Reflect.set(t, k, v);
          }
        });
        globalThis.unshiftProxyResult = unshiftProxy.unshift(0);
        "#,
    )
    .unwrap();

    let out = eval(
        &mut rt,
        r#"
        [
          String(popHoleValue), popHole.length, 3 in popHole, popHole.join(","),
          popAccessorValue, popAccessorCalls, popAccessor.length, popAccessor.join(","),
          shiftHoleFirst, shiftHole.length, shiftHole.join(","), 0 in shiftHole, 1 in shiftHole,
          shiftPropsFirst, shiftProps.length, shiftProps.join(","), shiftProps.extra,
          spliceHole.length, spliceHole.join(","), spliceHoleRemoved.length,
          0 in spliceHoleRemoved, JSON.stringify(spliceHoleRemoved),
          spliceProps.length, spliceProps.join(","), spliceProps.extra,
          splicePropsRemoved.join(","),
          spliceGet.length, spliceGet.join(","), spliceGetRemoved.join(","),
          JSON.stringify(spliceGetRemoved),
          unshiftResult, unshiftTarget.length, Object.hasOwn(unshiftTarget, "4"),
          unshiftTarget.join(","), unshiftProtoLog.join(","),
          unshiftRoError,
          unshiftProxyResult, unshiftProxyLog.join(","), unshiftProxy.length,
          unshiftProxy.join(","), Object.hasOwn(unshiftProxyTarget, "4"),
          unshiftProxyTarget.join(",")
        ].join("|")
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "undefined|3|false|1,2,3|",
            "40|1|3|1,2,3|",
            "1|3|,3,4|false|true|",
            "1|3|2,3,4|x|",
            "4|1,9,3,4|1|false|[null]|",
            "3|2,3,4|y|1|",
            "2|1,4|2,9|[2,9]|",
            "5|5|false|9,1,2,3,|4|",
            "TypeError|",
            "5|4,3,2,1,0,length|5|0,1,2,3,4|true|0,1,2,3,4"
        )
    );
    let pop_hole = array_id(&mut rt, "popHole");
    assert!(matches!(payload(&rt, pop_hole), ArrayPayload::Values(_)));
    let shift_hole = array_id(&mut rt, "shiftHole");
    assert_eq!(rt.heap[shift_hole.0].array_holes(), &[0]);
    let splice_hole = array_id(&mut rt, "spliceHole");
    assert!(matches!(
        payload(&rt, splice_hole),
        ArrayPayload::Values(values) if values.len() == 4
    ));
    let splice_props = array_id(&mut rt, "spliceProps");
    assert!(rt.heap[splice_props.0].props.get("extra").is_some());
}

#[test]
fn structured_clone_preserves_sparse_expando_and_undefined_arrays() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        let sparse = [1, 2, 3, 4];
        sparse[10] = 5;
        sparse.note = "sparse";
        globalThis.cloneSparse = structuredClone(sparse);

        let expando = [1, 2, 3, 4, 5, 6];
        expando.extra = "kept";
        globalThis.cloneExpando = structuredClone(expando);

        globalThis.cloneUndefined = structuredClone([1, undefined, 3, 4, 5, 6]);
        "#,
    )
    .unwrap();

    let out = eval(
        &mut rt,
        r#"
        [
          cloneSparse.length, cloneSparse[0], cloneSparse[3], cloneSparse[10],
          4 in cloneSparse, 5 in cloneSparse, 10 in cloneSparse, cloneSparse.note,
          cloneExpando.length, cloneExpando.join(","), cloneExpando.extra,
          Object.hasOwn(cloneExpando, "extra"),
          cloneUndefined.length, 1 in cloneUndefined, cloneUndefined[1] === undefined,
          cloneUndefined.join(","), JSON.stringify(cloneUndefined)
        ].join("|")
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "11|1|4|5|false|false|true|sparse|",
            "6|1,2,3,4,5,6|kept|true|",
            "6|true|true|1,,3,4,5,6|[1,null,3,4,5,6]"
        )
    );

    let sparse_clone = array_id(&mut rt, "cloneSparse");
    assert!(matches!(
        payload(&rt, sparse_clone),
        ArrayPayload::Values(values) if values.len() == 6
    ));
    assert_eq!(rt.heap[sparse_clone.0].array_holes(), &[4, 5]);
    let expando_clone = array_id(&mut rt, "cloneExpando");
    assert!(is_numeric_payload(&rt, expando_clone));
    let undefined_clone = array_id(&mut rt, "cloneUndefined");
    assert!(matches!(payload(&rt, undefined_clone), ArrayPayload::Values(_)));
}

#[test]
fn numeric_loop_gap_writes_promote_to_values_with_holes() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        function buildGap(n) {
          let a = [];
          for (let i = 0; i < n; i++) a[i * 2] = i + 1;
          return a;
        }
        globalThis.gapWarm = buildGap(16);
        globalThis.gapBuilt = buildGap(40);
        "#,
    )
    .unwrap();

    let built = array_id(&mut rt, "gapBuilt");
    match payload(&rt, built) {
        ArrayPayload::Values(values) => {
            assert_eq!(values.len(), 79);
            assert!(matches!(&values[2], JsVal::Number(n) if *n == 2.0));
        }
        other => panic!("gapped numeric loop must promote to Values, got {other:?}"),
    }
    let holes = rt.heap[built.0].array_holes();
    assert_eq!(holes.len(), 39);
    assert_eq!(holes[0], 1);
    assert_eq!(holes[38], 77);
    let warmed = array_id(&mut rt, "gapWarm");
    match payload(&rt, warmed) {
        ArrayPayload::Values(values) => assert_eq!(values.len(), 31),
        other => panic!("warmed gapped loop must stay Values, got {other:?}"),
    }
    assert_eq!(eval(&mut rt, "gapBuilt.length"), "79");
    assert_eq!(eval(&mut rt, "gapBuilt[78]"), "40");
    assert_eq!(eval(&mut rt, "1 in gapBuilt"), "false");
    assert_eq!(eval(&mut rt, "2 in gapBuilt"), "true");
}

#[test]
fn move_items_sealed_and_frozen_skip_the_fast_path() {
    let mut rt = runtime();
    rt.eval_script(
        r#"
        function attempt(op) {
          try { op(); return "no-throw"; }
          catch (e) { return e instanceof TypeError ? "TypeError" : e.name; }
        }
        globalThis.sealedSplice = Object.seal([1, 2, 3]);
        globalThis.sealedSpliceError = attempt(() => { sealedSplice.splice(0, 1); });

        globalThis.sealedShift = Object.seal([1, 2, 3]);
        globalThis.sealedShiftError = attempt(() => { sealedShift.shift(); });

        globalThis.sealedUnshift = Object.seal([1, 2, 3]);
        globalThis.sealedUnshiftError = attempt(() => { sealedUnshift.unshift(9); });

        globalThis.frozenSplice = Object.freeze([1, 2, 3]);
        globalThis.frozenSpliceError = attempt(() => { frozenSplice.splice(0, 1); });

        globalThis.frozenShift = Object.freeze([1, 2, 3]);
        globalThis.frozenShiftError = attempt(() => { frozenShift.shift(); });

        globalThis.frozenUnshift = Object.freeze([1, 2, 3]);
        globalThis.frozenUnshiftError = attempt(() => { frozenUnshift.unshift(9); });
        "#,
    )
    .unwrap();

    // Sealed and frozen arrays reject moves through ordinary property
    // attributes; the fast path must not splice or shift their payload
    // directly. Sealed splice/shift mutate the prefix before the trailing
    // delete fails, matching ordinary [[Set]]/[[Delete]] behavior.
    let out = eval(
        &mut rt,
        r#"
        [
          Object.isSealed(sealedSplice), sealedSplice.length,
          sealedSplice.join(","), Object.keys(sealedSplice).join(""),
          sealedSpliceError,
          Object.isSealed(sealedShift), sealedShift.length,
          sealedShift.join(","), sealedShiftError,
          Object.isSealed(sealedUnshift), sealedUnshift.length,
          sealedUnshift.join(","), sealedUnshiftError,
          Object.isFrozen(frozenSplice), frozenSplice.length,
          frozenSplice.join(","), 0 in frozenSplice, frozenSpliceError,
          frozenShift.length, frozenShift.join(","), frozenShiftError,
          frozenUnshift.length, frozenUnshift.join(","), frozenUnshiftError
        ].join("|")
        "#,
    );
    assert_eq!(
        out,
        concat!(
            "true|3|2,3,3|012|TypeError|",
            "true|3|2,3,3|TypeError|",
            "true|3|1,2,3|TypeError|",
            "true|3|1,2,3|true|TypeError|",
            "3|1,2,3|TypeError|",
            "3|1,2,3|TypeError"
        )
    );
    for name in ["sealedSplice", "sealedShift", "sealedUnshift", "frozenSplice"] {
        let id = array_id(&mut rt, name);
        assert!(
            is_numeric_payload(&rt, id),
            "{name} must keep its compact numeric payload after a rejected move"
        );
    }
}

#[test]
fn fill_charges_step_budget_before_taking_fast_paths() {
    use ferrum_js::JsVal;
    let mut rt = runtime();
    rt.eval_script(
        "globalThis.budgetTarget = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];",
    )
    .unwrap();
    let expr = ferrum_js::parser::parse_single_expr("budgetTarget.fill(0)").unwrap();
    // `eval_expr` charges the call site (1), the `budgetTarget` lookup (1)
    // and the argument literal (1); `fill` must charge one step for each of
    // the 16 written elements on its fast path.
    rt.step_budget = 100;
    let value = rt
        .eval_expr(&expr, rt.global_env, &JsVal::Undefined)
        .unwrap();
    let JsVal::Object(id) = value else {
        panic!("expected an array");
    };
    assert_eq!(
        rt.step_budget, 81,
        "fill must charge one step per written element"
    );
    assert!(matches!(
        payload(&rt, id),
        ArrayPayload::Numbers(values) if values.len() == 16 && values.iter().all(|&n| n == 0.0)
    ));

    // A budget too small for the whole range makes the generic loop stop
    // partway with RangeError; the fast paths must not pre-fill silently.
    rt.eval_script(
        "globalThis.budgetTarget = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];",
    )
    .unwrap();
    rt.step_budget = 5;
    let outcome = rt.eval_expr(&expr, rt.global_env, &JsVal::Undefined);
    assert!(
        matches!(outcome, Err(ref e) if rt.format_console_val(e, 0).contains("RangeError")),
        "short budget must fail: {outcome:?}"
    );
    assert_eq!(rt.step_budget, 0, "budget is exhausted by the failed fill");
    let id = array_id(&mut rt, "budgetTarget");
    match payload(&rt, id) {
        ArrayPayload::Numbers(values) => {
            assert_eq!(values.len(), 16);
            assert_eq!(values[0], 0.0, "first element was written before exhaustion");
            assert_eq!(values[1], 0.0, "second element was written before exhaustion");
            assert_eq!(values[2], 3.0, "the loop must stop once the budget is spent");
        }
        other => panic!("budget fallback must keep compact numeric payload, got {other:?}"),
    }
}
