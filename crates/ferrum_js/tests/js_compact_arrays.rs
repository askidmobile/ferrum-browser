//! Semantics of compact array payloads (inline numeric, heap `Vec<f64>`,
//! general `Vec<JsVal>`), prototype/shape compaction, and sparse transitions.
use ferrum_html::parse_html;
use ferrum_js::value::{ArrayPayload, ObjectKind};
use ferrum_js::{JsRuntime, JsVal, ObjId};
use ferrum_net::{HttpClient, Url};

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
