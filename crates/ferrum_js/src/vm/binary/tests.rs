//! Exhaustive differential tests, public JS-op tests, and §7.4 microbenchmarks
//! for TypedArray conversion (A4), search (A5), and reverse/toReversed (A6).

use super::operations::{
    search_number_slice, search_number_slice_reference, search_u64_slice,
    search_u64_slice_reference,
};
use super::{
    clamp_f32_to_u8, clamp_f64_to_u8, convert_number_elements, convert_number_elements_reference,
    f16_to_int_bits, reverse_elements, reverse_elements_reference,
};
use crate::JsRuntime;
use crate::value::{TypedKind, float16, integer_bits};
use ferrum_html::Document;
use ferrum_net::{HttpClient, Url};
use std::hint::black_box;
use std::time::{Duration, Instant};

const NUMBER_KINDS: [TypedKind; 10] = [
    TypedKind::Int8,
    TypedKind::Uint8,
    TypedKind::Uint8Clamped,
    TypedKind::Int16,
    TypedKind::Uint16,
    TypedKind::Int32,
    TypedKind::Uint32,
    TypedKind::Float16,
    TypedKind::Float32,
    TypedKind::Float64,
];

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }
}

fn new_runtime() -> JsRuntime {
    let mut http = HttpClient::new();
    http.embedder_policy = ferrum_net::EmbedderPolicy::RequireCorp;
    JsRuntime::new_document(
        Document::new(),
        Url::parse("https://test.example/").unwrap(),
        http,
        true,
    )
}

fn eval_str(source: &str) -> String {
    let mut rt = new_runtime();
    let val = rt.eval_script(source).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&val)
}

fn edge_f64_values() -> Vec<f64> {
    vec![
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        -0.5,
        1.5,
        -1.5,
        2.5,
        -2.5,
        254.5,
        255.5,
        0.49999999999999994,
        0.5000000000000001,
        254.49999999999997,
        254.50000000000003,
        -129.0,
        -128.0,
        -127.0,
        127.0,
        128.0,
        254.0,
        255.0,
        256.0,
        257.0,
        -32769.0,
        -32768.0,
        -32767.0,
        32767.0,
        32768.0,
        65504.0,
        -65504.0,
        65519.9,
        65520.0,
        65535.0,
        65536.0,
        65537.0,
        -2147483649.0,
        -2147483648.9,
        -2147483648.0,
        -2147483647.0,
        2147483647.0,
        2147483647.9,
        2147483648.0,
        4294967295.0,
        4294967296.0,
        4294967297.0,
        -4294967296.0,
        -4294967297.0,
        1e20,
        -1e20,
        1e300,
        -1e300,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        -f64::from_bits(1),
        f32::from_bits(1) as f64,
        1.0 / 16777216.0,
        1.0 / 33554432.0,
        1.0 + 1.0 / 2048.0,
        1.0004882812500002,
        0.1,
        0.1_f32 as f64,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::from_bits(0x7FF8_0000_0000_0001),
        f64::from_bits(0xFFF8_1234_5678_9ABC),
        f64::from_bits(0x7FF0_0000_0000_0001),
    ]
}

fn encode_values(kind: TypedKind, values: &[f64]) -> Vec<u8> {
    let bpe = kind.bytes_per_element();
    let mut bytes = vec![0u8; values.len() * bpe];
    for (i, &v) in values.iter().enumerate() {
        kind.write_elem(&mut bytes, 0, i, v);
    }
    bytes
}

// ---------------------------------------------------------------------------
// A4: TypedArray conversion differential & edge-case tests
// ---------------------------------------------------------------------------

#[test]
fn a4_clamp_and_f16_int_helpers_match_reference() {
    // Exhaustive check over all 65536 IEEE binary16 bit patterns.
    for raw in 0..=u16::MAX {
        let n = float16::number(raw);
        assert_eq!(
            f16_to_int_bits(raw),
            integer_bits(n),
            "f16_to_int_bits mismatch for raw={raw:#06x} n={n}"
        );
        let mut ref_byte = [0u8; 1];
        TypedKind::Uint8Clamped.write_elem(&mut ref_byte, 0, 0, n);
        assert_eq!(
            clamp_f64_to_u8(n),
            ref_byte[0],
            "clamp_f64_to_u8 mismatch for f16 raw={raw:#06x} n={n}"
        );
    }

    // Check clamp_f64_to_u8 and clamp_f32_to_u8 around every half-integer -2..=257.
    for k in -2..=257 {
        let half = k as f64 + 0.5;
        for v in [
            k as f64,
            f64::from_bits(half.to_bits().wrapping_sub(1)),
            half,
            f64::from_bits(half.to_bits().wrapping_add(1)),
        ] {
            let mut ref_byte = [0u8; 1];
            TypedKind::Uint8Clamped.write_elem(&mut ref_byte, 0, 0, v);
            assert_eq!(clamp_f64_to_u8(v), ref_byte[0], "clamp_f64_to_u8 v={v:?}");
        }
        let half32 = k as f32 + 0.5;
        for v32 in [
            k as f32,
            f32::from_bits(half32.to_bits().wrapping_sub(1)),
            half32,
            f32::from_bits(half32.to_bits().wrapping_add(1)),
        ] {
            let mut ref_byte = [0u8; 1];
            TypedKind::Uint8Clamped.write_elem(&mut ref_byte, 0, 0, v32 as f64);
            assert_eq!(
                clamp_f32_to_u8(v32),
                ref_byte[0],
                "clamp_f32_to_u8 v32={v32:?}"
            );
        }
    }
    for v in edge_f64_values() {
        let mut ref_byte = [0u8; 1];
        TypedKind::Uint8Clamped.write_elem(&mut ref_byte, 0, 0, v);
        assert_eq!(clamp_f64_to_u8(v), ref_byte[0], "edge clamp_f64 v={v:?}");
        let v32 = v as f32;
        TypedKind::Uint8Clamped.write_elem(&mut ref_byte, 0, 0, v32 as f64);
        assert_eq!(
            clamp_f32_to_u8(v32),
            ref_byte[0],
            "edge clamp_f32 v32={v32:?}"
        );
    }
}

#[test]
fn a4_convert_all_100_number_pairs_edges_lengths_and_unaligned_offsets() {
    const GUARD: u8 = 0xA5;
    let edges = edge_f64_values();
    let seed = 0xA4_51EED_0001u64;
    let mut rng = XorShift64::new(seed);

    for &src_kind in &NUMBER_KINDS {
        let sw = src_kind.bytes_per_element();
        let edge_src = encode_values(src_kind, &edges);

        // Build a rich source pattern combining edge values, special raw bit patterns,
        // and deterministic random data, enough for length 70 + arbitrary offsets.
        let mut rich_src = edge_src.clone();
        while rich_src.len() < 96 * sw {
            rich_src.push(rng.next_u8());
        }

        for &dst_kind in &NUMBER_KINDS {
            let dw = dst_kind.bytes_per_element();

            // 1. Lengths 0..=70 with arbitrary source & destination byte offsets and guard bytes.
            for len in 0..=70usize {
                let src_off = (len * 3 + sw) % 16;
                let dst_off = (len * 5 + dw) % 16;
                let mut src_buf = vec![0x5Au8; src_off + len * sw + 16];
                src_buf[src_off..src_off + len * sw].copy_from_slice(&rich_src[..len * sw]);

                let mut actual = vec![GUARD; dst_off + len * dw + 16];
                let mut expected = actual.clone();

                convert_number_elements(
                    src_kind,
                    &src_buf[src_off..src_off + len * sw],
                    dst_kind,
                    &mut actual[dst_off..dst_off + len * dw],
                );
                convert_number_elements_reference(
                    src_kind,
                    &src_buf[src_off..src_off + len * sw],
                    dst_kind,
                    &mut expected[dst_off..dst_off + len * dw],
                );

                assert_eq!(
                    actual, expected,
                    "A4 mismatch seed={seed:#x} src={src_kind:?} dst={dst_kind:?} len={len} src_off={src_off} dst_off={dst_off}"
                );
                assert!(actual[..dst_off].iter().all(|&b| b == GUARD));
                assert!(actual[dst_off + len * dw..].iter().all(|&b| b == GUARD));
            }

            // 2. Large array (4103 elements — crosses many 8-element and 32-byte blocks + odd tail).
            let large_len = 4103usize;
            let mut large_src = vec![0u8; large_len * sw];
            for (i, chunk) in large_src.chunks_exact_mut(sw).enumerate() {
                if i < edges.len() {
                    chunk.copy_from_slice(&edge_src[i * sw..(i + 1) * sw]);
                } else if i % 17 == 0 {
                    // Inject occasional out-of-i32-range / special values in different lanes 0..8.
                    let idx = (i / 17) % edges.len();
                    chunk.copy_from_slice(&edge_src[idx * sw..(idx + 1) * sw]);
                } else {
                    // Typical in-range values so fast-range blocks are exercised too.
                    let v = ((i % 251) as f64) - 100.0 + ((i % 4) as f64) * 0.25;
                    let mut tmp = [0u8; 8];
                    src_kind.write_elem(&mut tmp, 0, 0, v);
                    chunk.copy_from_slice(&tmp[..sw]);
                }
            }
            let mut actual = vec![GUARD; 7 + large_len * dw + 9];
            let mut expected = actual.clone();
            convert_number_elements(
                src_kind,
                &large_src,
                dst_kind,
                &mut actual[7..7 + large_len * dw],
            );
            convert_number_elements_reference(
                src_kind,
                &large_src,
                dst_kind,
                &mut expected[7..7 + large_len * dw],
            );
            assert_eq!(
                actual, expected,
                "A4 large mismatch src={src_kind:?} dst={dst_kind:?}"
            );
        }
    }
}

#[test]
fn a4_float_to_int_block_lane_fallback_all_8_lanes() {
    // Test placing a single out-of-i32-range value in each lane 0..8 of a 16-element float block.
    let bad_vals = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        2147483648.0,
        -2147483649.0,
        -2147483648.5,
        4294967295.0,
        4294967296.0,
        -4294967296.0,
        1e20,
    ];
    for &src_kind in &[TypedKind::Float32, TypedKind::Float64] {
        for &dst_kind in &[
            TypedKind::Int8,
            TypedKind::Uint8,
            TypedKind::Int16,
            TypedKind::Uint16,
            TypedKind::Int32,
            TypedKind::Uint32,
        ] {
            for &bad in &bad_vals {
                for lane in 0..8usize {
                    let mut vals = vec![42.75; 16];
                    vals[lane] = bad;
                    vals[8 + lane] = -123.5;
                    let src = encode_values(src_kind, &vals);
                    let dw = dst_kind.bytes_per_element();
                    let mut actual = vec![0u8; 16 * dw];
                    let mut expected = vec![0u8; 16 * dw];
                    convert_number_elements(src_kind, &src, dst_kind, &mut actual);
                    convert_number_elements_reference(src_kind, &src, dst_kind, &mut expected);
                    assert_eq!(
                        actual, expected,
                        "lane fallback mismatch src={src_kind:?} dst={dst_kind:?} bad={bad:?} lane={lane}"
                    );
                }
            }
        }
    }
}

#[test]
fn a4_public_js_all_144_typedkind_pairs_ctor_set_and_species_slice() {
    // Verifies ALL 12x12 = 144 TypedKind pairs at the public JS API level:
    // - 100 Number->Number pairs (ctor, set, slice via Symbol.species)
    // - 4 BigInt->BigInt pairs without f64 loss
    // - 40 mixed BigInt<->Number pairs throwing TypeError
    let result = eval_str(
        r#"
        const numCtors = [
            Int8Array, Uint8Array, Uint8ClampedArray,
            Int16Array, Uint16Array, Int32Array, Uint32Array,
            Float16Array, Float32Array, Float64Array,
        ];
        const bigCtors = [BigInt64Array, BigUint64Array];
        const allCtors = [...numCtors, ...bigCtors];

        const edgeNums = [
            NaN, 0, -0, Infinity, -Infinity,
            0.5, 1.5, 2.5, 254.5, 255.5, -0.5,
            -129, -128, -1, 127, 128, 255, 256, 257,
            -32768, 32767, 65535, 65536,
            -2147483648, 2147483647, 2147483648, 4294967295, 4294967296, -4294967296,
            1e-300, 1.0004882812500002, 65519.9, 65520,
        ];
        const edgeBigs = [
            -(1n << 63n), -(1n << 63n) + 1n, -1n, 0n, 1n,
            (1n << 53n) + 1n, (1n << 63n) - 1n, (1n << 63n), (1n << 64n) - 1n,
        ];

        function eqElem(a, b) {
            return Object.is(a, b) || (Number.isNaN(a) && Number.isNaN(b));
        }

        let numPairs = 0;
        for (const Src of numCtors) {
            const src = new Src(edgeNums);
            for (const Dst of numCtors) {
                // Element-by-element reference via JS indexing.
                const refArr = new Dst(src.length);
                for (let i = 0; i < src.length; i++) refArr[i] = src[i];

                // 1. Constructor: new Dst(src)
                const viaCtor = new Dst(src);
                // 2. set(src, offset)
                const viaSet = new Dst(src.length + 2);
                viaSet.fill(7);
                viaSet.set(src, 1);
                // 3. slice() with Symbol.species -> Dst
                const srcWithSpecies = new Src(src);
                srcWithSpecies.constructor = { [Symbol.species]: Dst };
                const viaSlice = srcWithSpecies.slice(1, src.length - 1);

                if (viaCtor.length !== refArr.length) throw new Error(`ctor len ${Src.name}->${Dst.name}`);
                for (let i = 0; i < refArr.length; i++) {
                    if (!eqElem(viaCtor[i], refArr[i])) {
                        throw new Error(`ctor ${Src.name}->${Dst.name} @${i}: ${viaCtor[i]} vs ${refArr[i]}`);
                    }
                    if (!eqElem(viaSet[i + 1], refArr[i])) {
                        throw new Error(`set ${Src.name}->${Dst.name} @${i}: ${viaSet[i + 1]} vs ${refArr[i]}`);
                    }
                }
                if (viaSet[0] !== refArr.constructor.of(7)[0] || viaSet[src.length + 1] !== refArr.constructor.of(7)[0]) {
                    throw new Error(`set guard ${Src.name}->${Dst.name}`);
                }
                if (!(viaSlice instanceof Dst) || viaSlice.length !== refArr.length - 2) {
                    throw new Error(`slice shape ${Src.name}->${Dst.name}`);
                }
                for (let i = 0; i < viaSlice.length; i++) {
                    if (!eqElem(viaSlice[i], refArr[i + 1])) {
                        throw new Error(`slice ${Src.name}->${Dst.name} @${i}: ${viaSlice[i]} vs ${refArr[i + 1]}`);
                    }
                }
                numPairs++;
            }
        }

        let bigPairs = 0;
        for (const Src of bigCtors) {
            const src = new Src(edgeBigs);
            for (const Dst of bigCtors) {
                const refArr = new Dst(src.length);
                for (let i = 0; i < src.length; i++) refArr[i] = src[i];
                const viaCtor = new Dst(src);
                const viaSet = new Dst(src.length);
                viaSet.set(src);
                const srcSp = new Src(src);
                srcSp.constructor = { [Symbol.species]: Dst };
                const viaSlice = srcSp.slice();
                for (let i = 0; i < refArr.length; i++) {
                    if (viaCtor[i] !== refArr[i] || viaSet[i] !== refArr[i] || viaSlice[i] !== refArr[i]) {
                        throw new Error(`big ${Src.name}->${Dst.name} @${i}`);
                    }
                }
                bigPairs++;
            }
        }

        let mixedPairs = 0;
        for (const Src of allCtors) {
            const srcBig = bigCtors.includes(Src);
            const src = srcBig ? new Src([1n, 2n, 3n]) : new Src([1, 2, 3]);
            for (const Dst of allCtors) {
                const dstBig = bigCtors.includes(Dst);
                if (srcBig === dstBig) continue;
                let ok = 0;
                try { new Dst(src); } catch (e) { if (e instanceof TypeError) ok++; }
                try { new Dst(3).set(src, 0); } catch (e) { if (e instanceof TypeError) ok++; }
                try {
                    const s = new Src(src);
                    s.constructor = { [Symbol.species]: Dst };
                    s.slice();
                } catch (e) { if (e instanceof TypeError) ok++; }
                if (ok !== 3) throw new Error(`mixed ${Src.name}->${Dst.name}: ok=${ok}`);
                mixedPairs++;
            }
        }

        [numPairs, bigPairs, mixedPairs].join('|')
        "#,
    );
    assert_eq!(result, "100|4|40");
}

#[test]
fn a4_overlap_set_snapshot_vs_slice_forward_and_alignment_and_shared() {
    let result = eval_str(
        r#"
        // 1. Same-type Uint8 overlap: set() snapshots -> [1,1,2,3], slice() copies forward -> [1,1,1,1]
        const a = new Uint8Array([1, 2, 3, 4]);
        a.set(a.subarray(0, 3), 1);
        const setSame = a.join(',');

        const b = new Uint8Array([1, 2, 3, 4]);
        b.constructor = { [Symbol.species]: function() { return new Uint8Array(b.buffer, 1, 3); } };
        const sliced = b.slice(0, 3);
        const sliceSame = b.join(',') + ':' + sliced.join(',');

        // 2. Cross-type same-layout Int8/Uint8 overlap: set() snapshots, slice() copies forward
        const raw1 = new ArrayBuffer(4);
        const u8a = new Uint8Array(raw1);
        u8a.set([1, 2, 3, 4]);
        const i8a = new Int8Array(raw1, 0, 3);
        u8a.set(i8a, 1);
        const setCrossSameLayout = u8a.join(',');

        const raw2 = new ArrayBuffer(4);
        const u8b = new Uint8Array(raw2);
        u8b.set([1, 2, 3, 4]);
        u8b.constructor = { [Symbol.species]: function() { return new Int8Array(raw2, 1, 3); } };
        u8b.slice(0, 3);
        const sliceCrossSameLayout = u8b.join(',');

        // 3. Cross-width Uint8 -> Uint16 overlap on same buffer
        const raw3 = new ArrayBuffer(8);
        const u8c = new Uint8Array(raw3);
        u8c.set([10, 20, 30, 40, 0, 0, 0, 0]);
        const u16c = new Uint16Array(raw3);
        u16c.set(u8c.subarray(0, 4), 0);
        const setCrossWidth = u16c.join(',');

        const raw4 = new ArrayBuffer(8);
        const u8d = new Uint8Array(raw4);
        u8d.set([10, 20, 30, 40, 0, 0, 0, 0]);
        u8d.constructor = { [Symbol.species]: function() { return new Uint16Array(raw4, 0, 4); } };
        const slCrossWidth = u8d.slice(0, 4);
        // Forward copy: i=0 reads u8[0]=10 -> writes u16[0]=10 (bytes 10,0), overwriting u8[1]=0!
        // i=1 reads u8[1]=0 -> writes u16[1]=0 (bytes 0,0), overwriting u8[2]=0, u8[3]=0!
        const sliceCrossWidth = slCrossWidth.join(',');

        // 4. Invalid byteOffset alignment errors in constructors
        const ab = new ArrayBuffer(16);
        let alignErrs = 0;
        for (const [Ctor, badOff] of [
            [Int16Array, 1], [Uint16Array, 3], [Float16Array, 1],
            [Int32Array, 2], [Uint32Array, 1], [Float32Array, 2],
            [Float64Array, 4], [BigInt64Array, 4], [BigUint64Array, 2],
        ]) {
            try { new Ctor(ab, badOff); } catch (e) { if (e instanceof RangeError) alignErrs++; }
        }

        // 5. SharedArrayBuffer conversions (ctor, set, species slice)
        const sab = new SharedArrayBuffer(16);
        const su8 = new Uint8Array(sab, 0, 4);
        su8.set([10, 20, 30, 40]);
        const f32FromSab = new Float32Array(su8);
        const sab2 = new SharedArrayBuffer(16);
        const sf32 = new Float32Array(sab2, 0, 4);
        sf32.set(su8);
        su8.constructor = { [Symbol.species]: function(n) { return new Float32Array(new SharedArrayBuffer(n * 4)); } };
        const sabSlice = su8.slice();
        const sabOk = f32FromSab.join(',') === '10,20,30,40'
            && sf32.join(',') === '10,20,30,40'
            && sabSlice.join(',') === '10,20,30,40';

        [setSame, sliceSame, setCrossSameLayout, sliceCrossSameLayout, setCrossWidth, sliceCrossWidth, alignErrs, sabOk].join('|')
        "#,
    );
    assert_eq!(
        result,
        "1,1,2,3|1,1,1,1:1,1,1|1,1,2,3|1,1,1,1|10,20,30,40|10,0,0,0|9|true"
    );
}

// ---------------------------------------------------------------------------
// A5: indexOf, includes, lastIndexOf differential & edge-case tests
// ---------------------------------------------------------------------------

#[test]
fn a5_search_differential_all_12_kinds_boundaries_and_unrepresentable() {
    let seed = 0xA5_5EA8_0001u64;
    let mut rng = XorShift64::new(seed);

    let search_nums = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        127.0,
        -128.0,
        128.0,
        -129.0,
        255.0,
        256.0,
        257.0,
        255.5,
        1.5,
        32767.0,
        -32768.0,
        65535.0,
        65536.0,
        2147483647.0,
        -2147483648.0,
        2147483648.0,
        4294967295.0,
        4294967296.0,
        0.1,
        0.1_f32 as f64,
        float16::number(float16::bits(0.1)),
        1.0004882812500002,
        float16::number(float16::bits(1.0004882812500002)),
        65520.0,
        1.0 / 16777216.0,
        1.0 / 33554432.0,
        1e100,
        1e-50,
        f32::from_bits(1) as f64,
        f64::from_bits(1),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];

    let lengths: Vec<usize> = (0..=70)
        .chain([127, 128, 129, 255, 256, 257])
        .collect();

    for &kind in &NUMBER_KINDS {
        let bpe = kind.bytes_per_element();
        for &len in &lengths {
            let off = (len * 3 + bpe) % 16;
            let mut raw = vec![0xCCu8; off + len * bpe + 16];
            let slice = &mut raw[off..off + len * bpe];
            for i in 0..len {
                let v = match i % 11 {
                    0 => 0.0,
                    1 => -0.0,
                    2 => 1.0,
                    3 => 0.1_f32 as f64,
                    4 => f64::NAN,
                    5 => f64::INFINITY,
                    6 => f64::NEG_INFINITY,
                    7 => 255.0,
                    8 => -128.0,
                    9 => float16::number(float16::bits(0.1)),
                    _ => (rng.next_u8() as f64) - 64.0,
                };
                kind.write_elem(slice, 0, i, v);
            }
            // Inject explicit non-canonical NaN bit patterns and negative zeros at boundaries.
            if len > 0 && matches!(kind, TypedKind::Float16 | TypedKind::Float32 | TypedKind::Float64) {
                for &pos in &[0usize, len / 2, len - 1] {
                    if pos % 2 == 0 {
                        let at = pos * bpe;
                        match kind {
                            TypedKind::Float16 => slice[at..at + 2].copy_from_slice(&0xFE01u16.to_le_bytes()),
                            TypedKind::Float32 => slice[at..at + 4].copy_from_slice(&0xFFC0_0042u32.to_le_bytes()),
                            TypedKind::Float64 => slice[at..at + 8].copy_from_slice(&0xFFF8_0000_0000_0042u64.to_le_bytes()),
                            _ => {}
                        }
                    }
                }
            }

            let view = &raw[off..off + len * bpe];
            for &needle in &search_nums {
                for (reverse, includes) in [(false, false), (false, true), (true, false)] {
                    let got = search_number_slice(kind, view, needle, reverse, includes);
                    let want = search_number_slice_reference(kind, view, needle, reverse, includes);
                    assert_eq!(
                        got, want,
                        "A5 mismatch seed={seed:#x} kind={kind:?} len={len} off={off} needle={needle:?} rev={reverse} inc={includes}"
                    );
                }
            }
        }
    }

    // Duplicates right on block boundaries (15/16, 31/32, 63/64) for all widths.
    for &kind in &NUMBER_KINDS {
        let bpe = kind.bytes_per_element();
        let len = 96;
        for &(p1, p2) in &[(0, 1), (15, 16), (31, 32), (32, 63), (63, 64), (64, 95)] {
            let mut buf = vec![0u8; len * bpe];
            for i in 0..len {
                kind.write_elem(&mut buf, 0, i, 7.0);
            }
            kind.write_elem(&mut buf, 0, p1, 42.0);
            kind.write_elem(&mut buf, 0, p2, 42.0);
            assert_eq!(search_number_slice(kind, &buf, 42.0, false, false), Some(p1));
            assert_eq!(search_number_slice(kind, &buf, 42.0, false, true), Some(p1));
            assert_eq!(search_number_slice(kind, &buf, 42.0, true, false), Some(p2));
            assert_eq!(search_number_slice(kind, &buf, 99.0, false, false), None);
            assert_eq!(search_number_slice(kind, &buf, 99.0, true, false), None);
        }
    }

    // Exhaustive SWAR borrow/carry trap test: lower lane matches while higher lane is +1/-1/0xFF.
    for needle in [0u8, 1, 0x7F, 0x80, 0xFE, 0xFF] {
        for match_pos in 0..8usize {
            for neighbor in [
                needle.wrapping_add(1),
                needle.wrapping_sub(1),
                needle ^ 0x80,
                0x00,
                0x01,
                0x7F,
                0x80,
                0xFF,
            ] {
                if neighbor == needle {
                    continue;
                }
                let mut buf = [neighbor; 16];
                buf[match_pos] = needle;
                for reverse in [false, true] {
                    assert_eq!(
                        search_number_slice(TypedKind::Uint8, &buf, needle as f64, reverse, false),
                        Some(match_pos),
                        "SWAR u8 trap needle={needle:#x} pos={match_pos} neighbor={neighbor:#x} rev={reverse}"
                    );
                }
            }
        }
    }
    for needle in [0u16, 1, 0x00FF, 0x0100, 0x7FFF, 0x8000, 0xFFFE, 0xFFFF] {
        for match_pos in 0..4usize {
            for neighbor in [
                needle.wrapping_add(1),
                needle.wrapping_sub(1),
                needle ^ 0x8000,
                0x0001,
                0x7FFF,
                0x8000,
                0xFFFF,
            ] {
                if neighbor == needle {
                    continue;
                }
                let mut buf = [0u8; 16];
                for i in 0..8 {
                    let v = if i == match_pos { needle } else { neighbor };
                    buf[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                }
                for reverse in [false, true] {
                    assert_eq!(
                        search_number_slice(TypedKind::Uint16, &buf, needle as f64, reverse, false),
                        Some(match_pos),
                        "SWAR u16 trap needle={needle:#x} pos={match_pos} neighbor={neighbor:#x} rev={reverse}"
                    );
                }
            }
        }
    }

    // 64-bit BigInt slice differential check across lengths & boundaries.
    for &len in &lengths {
        let off = len % 16;
        let mut raw = vec![0xEEu8; off + len * 8 + 8];
        let slice = &mut raw[off..off + len * 8];
        let mut needles = vec![0u64, 1, u64::MAX, 1u64 << 63, (1u64 << 63) - 1, 0xDEAD_BEEF_CAFE_BABE];
        for (i, chunk) in slice.chunks_exact_mut(8).enumerate() {
            let v = if i % 13 == 0 {
                needles[i % needles.len()]
            } else {
                rng.next_u64()
            };
            chunk.copy_from_slice(&v.to_le_bytes());
        }
        needles.push(0x1111_2222_3333_4444);
        let view = &raw[off..off + len * 8];
        for &needle in &needles {
            for reverse in [false, true] {
                assert_eq!(
                    search_u64_slice(view, needle, reverse),
                    search_u64_slice_reference(view, needle, reverse),
                    "A5 u64 mismatch len={len} off={off} needle={needle:#x} rev={reverse}"
                );
            }
        }
    }
}

#[test]
fn a5_public_js_search_edge_cases_fromindex_and_resize_detach() {
    let result = eval_str(
        r#"
        const out = [];

        // 1. Exact representability (no blind narrowing!)
        out.push(new Uint8Array([1]).indexOf(257));
        out.push(new Uint8Array([255]).includes(257));
        out.push(new Uint8Array([1]).lastIndexOf(1.5));
        out.push(new Float32Array([0.1]).indexOf(0.1));
        out.push(new Float32Array([0.1]).includes(0.1));
        out.push(new Float32Array([0.1]).indexOf(Math.fround(0.1)));
        out.push(new Float16Array([0.1]).indexOf(0.1));
        out.push(new Float16Array([0.1]).indexOf(Math.f16round(0.1)));

        // 2. +/-0 equality and NaN matching only in includes
        const f64 = new Float64Array([-0, 1, NaN, +0]);
        out.push(f64.indexOf(+0), f64.lastIndexOf(-0), f64.indexOf(NaN), f64.lastIndexOf(NaN), f64.includes(NaN));
        const f32 = new Float32Array([-0, NaN, +0]);
        out.push(f32.indexOf(+0), f32.lastIndexOf(-0), f32.indexOf(NaN), f32.includes(NaN));
        const f16 = new Float16Array([-0, NaN, +0]);
        out.push(f16.indexOf(+0), f16.lastIndexOf(-0), f16.indexOf(NaN), f16.includes(NaN));

        // 3. BigInt checks (type check before search, exact 64-bit bounds)
        const bi = new BigInt64Array([-(1n << 63n), 0n, 7n, (1n << 63n) - 1n]);
        const bu = new BigUint64Array([0n, 7n, (1n << 64n) - 1n]);
        out.push(
            bi.indexOf(7), bi.includes(7), bi.indexOf(7n), bi.indexOf(-(1n << 63n)),
            bi.indexOf(1n << 63n), bu.indexOf(-1n), bu.indexOf((1n << 64n) - 1n), bu.indexOf(1n << 64n),
        );

        // 4. Empty array, missing arg vs explicit undefined, negative/infinite fromIndex
        const empty = new Uint8Array(0);
        out.push(empty.indexOf(0), empty.lastIndexOf(0), empty.includes(0), empty.includes(undefined));
        const u8 = new Uint8Array([5, 6, 5, 7, 5]);
        out.push(
            u8.indexOf(), u8.includes(), u8.includes(undefined),
            u8.lastIndexOf(5), u8.lastIndexOf(5, undefined),
            u8.indexOf(5, -1), u8.indexOf(5, -100), u8.indexOf(5, Infinity), u8.indexOf(5, -Infinity),
            u8.lastIndexOf(5, -2), u8.lastIndexOf(5, -100), u8.lastIndexOf(5, Infinity), u8.lastIndexOf(5, -Infinity),
        );

        // 5. Shrinking buffer inside fromIndex.valueOf(): live < n
        const rab = new ArrayBuffer(10, { maxByteLength: 20 });
        const rv = new Uint8Array(rab);
        rv.set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        out.push(rv.includes(undefined, { valueOf() { rab.resize(4); return 0; } }));
        rab.resize(10);
        rv.set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        out.push(rv.indexOf(8, { valueOf() { rab.resize(4); return 0; } }));
        rab.resize(10);
        rv.set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        out.push(rv.indexOf(3, { valueOf() { rab.resize(4); return 0; } }));
        rab.resize(10);
        rv.set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        out.push(rv.lastIndexOf(4, { valueOf() { rab.resize(4); return 9; } }));
        rab.resize(10);
        rv.set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        out.push(rv.lastIndexOf(9, { valueOf() { rab.resize(4); return 9; } }));

        // 6. Detaching buffer inside fromIndex.valueOf()
        const dab = new ArrayBuffer(8);
        const dv = new Uint8Array(dab);
        dv.set([1, 2, 3, 4, 5, 6, 7, 8]);
        out.push(dv.includes(undefined, { valueOf() { dab.transfer(); return 0; } }));

        const dab2 = new ArrayBuffer(8);
        const dv2 = new Uint8Array(dab2);
        dv2.set([1, 2, 3, 4, 5, 6, 7, 8]);
        out.push(dv2.indexOf(1, { valueOf() { dab2.transfer(); return 0; } }));

        // 7. SharedArrayBuffer search
        const sab = new SharedArrayBuffer(128);
        const s32 = new Int32Array(sab);
        s32[0] = 11; s32[31] = 11;
        out.push(s32.indexOf(11), s32.lastIndexOf(11), s32.includes(11), s32.includes(99));

        out.join('|')
        "#,
    );
    assert_eq!(
        result,
        "-1|false|-1|-1|false|0|-1|0|0|3|-1|-1|true|0|2|-1|true|0|2|-1|true|-1|false|2|0|-1|-1|2|-1|-1|-1|false|false|-1|false|false|4|0|4|0|-1|0|2|-1|4|-1|true|-1|2|3|-1|true|-1|0|31|true|false"
    );
}

// ---------------------------------------------------------------------------
// A6: reverse and toReversed differential & bit-preservation tests
// ---------------------------------------------------------------------------

#[test]
fn a6_reverse_differential_all_widths_lengths_offsets_and_guards() {
    const GUARD: u8 = 0xA5;
    let seed = 0xA6_2E4E_0001u64;
    let mut rng = XorShift64::new(seed);
    let lengths: Vec<usize> = (0..=70)
        .chain([255, 256, 257, 4095, 4096, 4097])
        .collect();

    for bpe in [1usize, 2, 4, 8] {
        for &len in &lengths {
            let lead = (len * 3 + bpe) % 16;
            let trail = 13;
            let mut actual = vec![GUARD; lead + len * bpe + trail];
            for byte in &mut actual[lead..lead + len * bpe] {
                *byte = rng.next_u8();
            }
            let mut expected = actual.clone();

            reverse_elements(&mut actual[lead..lead + len * bpe], bpe);
            reverse_elements_reference(&mut expected[lead..lead + len * bpe], bpe);

            assert_eq!(
                actual, expected,
                "A6 mismatch seed={seed:#x} bpe={bpe} len={len} lead={lead}"
            );
            assert!(actual[..lead].iter().all(|&b| b == GUARD));
            assert!(actual[lead + len * bpe..].iter().all(|&b| b == GUARD));
        }
    }
}

#[test]
fn a6_public_js_reverse_and_toreversed_bounds_zeros_and_nan_bits() {
    let result = eval_str(
        r#"
        const out = [];

        // 1. All 12 kinds: 0, 1, odd, even lengths, middle element, reverse vs toReversed
        const numCtors = [
            Int8Array, Uint8Array, Uint8ClampedArray,
            Int16Array, Uint16Array, Int32Array, Uint32Array,
            Float16Array, Float32Array, Float64Array,
        ];
        let allKindsOk = 0;
        for (const Ctor of numCtors) {
            for (const src of [[], [9], [1, 2, 3], [1, 2, 3, 4], [1, 2, 3, 4, 5]]) {
                const a = new Ctor(src);
                const revCopy = a.toReversed();
                const expected = [...src].reverse();
                if (revCopy.buffer === a.buffer) throw new Error(`${Ctor.name} toReversed aliased`);
                if (a.join(',') !== src.join(',')) throw new Error(`${Ctor.name} toReversed mutated`);
                if (revCopy.join(',') !== expected.join(',')) throw new Error(`${Ctor.name} toReversed val`);
                const ret = a.reverse();
                if (ret !== a || a.join(',') !== expected.join(',')) throw new Error(`${Ctor.name} reverse val`);
            }
            allKindsOk++;
        }
        for (const Ctor of [BigInt64Array, BigUint64Array]) {
            const a = new Ctor([1n, 2n, 3n, 4n, 5n]);
            const cp = a.toReversed();
            if (cp.join(',') !== '5,4,3,2,1' || a.join(',') !== '1,2,3,4,5') throw new Error(Ctor.name);
            if (a.reverse() !== a || a.join(',') !== '5,4,3,2,1') throw new Error(Ctor.name);
            allKindsOk++;
        }
        out.push(allKindsOk);

        // 2. Sub-view bounds: guard bytes in backing buffer stay untouched
        const buf = new ArrayBuffer(16);
        const full = new Uint32Array(buf);
        full.set([0x11111111, 0x22222222, 0x33333333, 0x44444444]);
        const sub = new Uint32Array(buf, 4, 2);
        const subCopy = sub.toReversed();
        out.push(subCopy[0] === 0x33333333 && subCopy[1] === 0x22222222 && full[0] === 0x11111111 && full[3] === 0x44444444);
        sub.reverse();
        out.push(full[0] === 0x11111111 && full[1] === 0x33333333 && full[2] === 0x22222222 && full[3] === 0x44444444);

        // 3. Preserve -0.0 vs +0.0 AND distinct NaN bit patterns bit-for-bit (f16, f32, f64)
        // Float64: [+0.0, qNaN_A, -0.0, qNaN_B, sNaN_C]
        const b64 = new ArrayBuffer(40);
        const u64 = new BigUint64Array(b64);
        const pats64 = [
            0x0000000000000000n,
            0x7ff8000000000001n,
            0x8000000000000000n,
            0xfff8deadbeefcafen,
            0x7ff0000000000007n,
        ];
        u64.set(pats64);
        const f64 = new Float64Array(b64);
        const f64CopyBits = new BigUint64Array(f64.toReversed().buffer);
        f64.reverse();
        const revPats64 = [...pats64].reverse();
        out.push(
            revPats64.every((p, i) => u64[i] === p && f64CopyBits[i] === p)
            && Object.is(f64[2], -0) && Object.is(f64[4], +0)
        );

        // Float32 distinct NaN + signed zero bits
        const b32 = new ArrayBuffer(16);
        const u32 = new Uint32Array(b32);
        const pats32 = [0x00000000, 0x7fc00001, 0x80000000, 0xffc01234];
        u32.set(pats32);
        const f32 = new Float32Array(b32);
        const f32CopyBits = new Uint32Array(f32.toReversed().buffer);
        f32.reverse();
        const revPats32 = [...pats32].reverse();
        out.push(revPats32.every((p, i) => u32[i] === p && f32CopyBits[i] === p));

        // Float16 distinct NaN + signed zero bits
        const b16 = new ArrayBuffer(8);
        const u16 = new Uint16Array(b16);
        const pats16 = [0x0000, 0x7e01, 0x8000, 0xfe42];
        u16.set(pats16);
        const f16 = new Float16Array(b16);
        const f16CopyBits = new Uint16Array(f16.toReversed().buffer);
        f16.reverse();
        const revPats16 = [...pats16].reverse();
        out.push(revPats16.every((p, i) => u16[i] === p && f16CopyBits[i] === p));

        // 4. Immutable buffer: reverse() throws TypeError, toReversed() succeeds
        const imm = Uint16Array.of(10, 20, 30).buffer.transferToImmutable();
        const immView = new Uint16Array(imm);
        let immErr = false;
        try { immView.reverse(); } catch (e) { immErr = e instanceof TypeError; }
        out.push(immErr, immView.toReversed().join(','));

        // 5. SharedArrayBuffer reverse & toReversed
        const sab = new SharedArrayBuffer(12);
        const s16 = new Uint16Array(sab, 2, 4);
        s16.set([1, 2, 3, 4]);
        const s16Copy = s16.toReversed();
        s16.reverse();
        out.push(s16.join(','), s16Copy.join(','));

        out.join('|')
        "#,
    );
    assert_eq!(result, "12|true|true|true|true|true|true|30,20,10|4,3,2,1|4,3,2,1");
}

// ---------------------------------------------------------------------------
// §7.4 Microbenchmarks (run on a quiet machine with --release -- --ignored --nocapture --test-threads=1)
// ---------------------------------------------------------------------------

struct BenchSummary {
    median_ns: f64,
    iqr_ns: f64,
    samples_ns: Vec<f64>,
}

fn summarize_ns(mut samples: Vec<f64>) -> BenchSummary {
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    let median_ns = if n % 2 == 1 {
        samples[n / 2]
    } else {
        (samples[n / 2 - 1] + samples[n / 2]) * 0.5
    };
    let q1 = samples[n / 4];
    let q3 = samples[(3 * n) / 4];
    BenchSummary {
        median_ns,
        iqr_ns: q3 - q1,
        samples_ns: samples,
    }
}

/// Interleaved AB/BA benchmark protocol per §7.4 (minimum 9 pairs, calibrated iterations).
fn measure_ab_ba(
    label: &str,
    unit_count: usize,
    mut run_old: impl FnMut(),
    mut run_new: impl FnMut(),
) {
    // Warmup both implementations.
    for _ in 0..3 {
        run_old();
        run_new();
    }
    // Calibrate iterations per sample using BOTH old and new so huge O(N)->O(1)
    // speedups (e.g. unrepresentable search misses at n=1M) never pick an iteration
    // count that takes minutes on the old reference path.
    let mut iters = 1usize;
    loop {
        let t0 = Instant::now();
        for _ in 0..iters {
            run_old();
            run_new();
        }
        let dt = t0.elapsed();
        if dt >= Duration::from_millis(3) || iters >= 262_144 {
            break;
        }
        iters *= 2;
    }

    const PAIRS: usize = 11;
    let mut old_ns = Vec::with_capacity(PAIRS);
    let mut new_ns = Vec::with_capacity(PAIRS);
    let mut ratios = Vec::with_capacity(PAIRS);

    for pair in 0..PAIRS {
        let (a_dt, b_dt) = if pair % 2 == 0 {
            let t0 = Instant::now();
            for _ in 0..iters {
                run_old();
            }
            let dt_old = t0.elapsed();
            let t1 = Instant::now();
            for _ in 0..iters {
                run_new();
            }
            let dt_new = t1.elapsed();
            (dt_old, dt_new)
        } else {
            let t0 = Instant::now();
            for _ in 0..iters {
                run_new();
            }
            let dt_new = t0.elapsed();
            let t1 = Instant::now();
            for _ in 0..iters {
                run_old();
            }
            let dt_old = t1.elapsed();
            (dt_old, dt_new)
        };
        let o = a_dt.as_nanos() as f64 / iters as f64;
        let n = b_dt.as_nanos() as f64 / iters as f64;
        old_ns.push(o);
        new_ns.push(n);
        ratios.push(o / n.max(1e-9));
    }

    let old_s = summarize_ns(old_ns);
    let new_s = summarize_ns(new_ns);
    ratios.sort_by(|a, b| a.total_cmp(b));
    let med_speedup = ratios[PAIRS / 2];
    let elems_per_s = if unit_count > 0 && new_s.median_ns > 0.0 {
        (unit_count as f64) / (new_s.median_ns * 1e-3) // Melem/s
    } else {
        0.0
    };
    println!(
        "{label} (n={unit_count}, iters={iters}, pairs={PAIRS}): old med={:.1}ns (IQR={:.1}ns) | new med={:.1}ns (IQR={:.1}ns, {:.1} Melem/s) | speedup={:.2}x | raw_new_ns={:?}",
        old_s.median_ns,
        old_s.iqr_ns,
        new_s.median_ns,
        new_s.iqr_ns,
        elems_per_s,
        med_speedup,
        new_s.samples_ns.iter().map(|v| v.round() as u64).collect::<Vec<_>>(),
    );
}

#[test]
#[ignore = "CPU timing for release builds (§7.4)"]
fn benchmark_a4_typedarray_conversion() {
    let pairs = [
        (TypedKind::Uint8, TypedKind::Float32),
        (TypedKind::Uint8, TypedKind::Float64),
        (TypedKind::Float32, TypedKind::Uint8),
        (TypedKind::Float64, TypedKind::Uint8),
        (TypedKind::Float64, TypedKind::Uint8Clamped),
        (TypedKind::Float32, TypedKind::Uint8Clamped),
        (TypedKind::Float32, TypedKind::Float64),
        (TypedKind::Float64, TypedKind::Float32),
        (TypedKind::Int16, TypedKind::Int32),
        (TypedKind::Uint32, TypedKind::Float64),
        (TypedKind::Float64, TypedKind::Float16),
        (TypedKind::Float16, TypedKind::Float64),
        (TypedKind::Uint8, TypedKind::Int8),
    ];
    let sizes = [0usize, 7, 8, 9, 16, 256, 4096, 1_048_576];

    for &(sk, dk) in &pairs {
        let sw = sk.bytes_per_element();
        let dw = dk.bytes_per_element();
        for &n in &sizes {
            let mut src = vec![0u8; n * sw];
            for i in 0..n {
                let v = ((i % 256) as f64) + 0.25;
                sk.write_elem(&mut src, 0, i, v);
            }
            let mut dst_old = vec![0u8; n * dw];
            let mut dst_new = vec![0u8; n * dw];
            convert_number_elements_reference(sk, &src, dk, &mut dst_old);
            convert_number_elements(sk, &src, dk, &mut dst_new);
            assert_eq!(dst_old, dst_new, "bench validation failed {sk:?}->{dk:?} n={n}");

            let label = format!("A4 {sk:?}->{dk:?}");
            measure_ab_ba(
                &label,
                n,
                || {
                    convert_number_elements_reference(sk, black_box(&src), dk, black_box(&mut dst_old));
                },
                || {
                    convert_number_elements(sk, black_box(&src), dk, black_box(&mut dst_new));
                },
            );
        }
    }
}

#[test]
#[ignore = "CPU timing for release builds (§7.4)"]
fn benchmark_a5_typedarray_search() {
    let cases: &[(TypedKind, &str, f64, bool, bool)] = &[
        (TypedKind::Uint8, "u8-indexOf", 200.0, false, false),
        (TypedKind::Uint8, "u8-lastIndexOf", 200.0, true, false),
        (TypedKind::Uint8, "u8-unrep-257", 257.0, false, false),
        (TypedKind::Int32, "i32-indexOf", 200.0, false, false),
        (TypedKind::Float16, "f16-indexOf", 200.0, false, false),
        (TypedKind::Float32, "f32-indexOf", 200.0, false, false),
        (TypedKind::Float32, "f32-unrep-0.1", 0.1, false, false),
        (TypedKind::Float64, "f64-indexOf", 200.0, false, false),
        (TypedKind::Float64, "f64-includes-NaN", f64::NAN, false, true),
    ];
    let sizes = [16usize, 31, 32, 33, 256, 4096, 1_048_576];

    for &(kind, name, needle, reverse, includes) in cases {
        let bpe = kind.bytes_per_element();
        for &n in &sizes {
            for pos_kind in ["early", "late", "miss"] {
                if name.contains("unrep") && pos_kind != "miss" {
                    continue;
                }
                let mut buf = vec![0u8; n * bpe];
                for i in 0..n {
                    kind.write_elem(&mut buf, 0, i, (i % 100) as f64);
                }
                match pos_kind {
                    "early" => {
                        let idx = if reverse { n - 2 } else { 1 };
                        kind.write_elem(&mut buf, 0, idx, needle);
                    }
                    "late" => {
                        let idx = if reverse { 1 } else { n - 2 };
                        kind.write_elem(&mut buf, 0, idx, needle);
                    }
                    _ => {}
                }
                let expected = search_number_slice_reference(kind, &buf, needle, reverse, includes);
                let actual = search_number_slice(kind, &buf, needle, reverse, includes);
                assert_eq!(actual, expected, "bench validation failed {name} {pos_kind} n={n}");

                let label = format!("A5 {name} {pos_kind}");
                measure_ab_ba(
                    &label,
                    n,
                    || {
                        black_box(search_number_slice_reference(
                            kind,
                            black_box(&buf),
                            black_box(needle),
                            reverse,
                            includes,
                        ));
                    },
                    || {
                        black_box(search_number_slice(
                            kind,
                            black_box(&buf),
                            black_box(needle),
                            reverse,
                            includes,
                        ));
                    },
                );
            }
        }
    }

    // BigInt64 / BigUint64 search benchmark
    let big_needle = 0x1234_5678_9ABC_DEF0u64;
    for &n in &[16usize, 256, 4096, 1_048_576] {
        for (reverse, pos_kind) in [(false, "late"), (false, "miss"), (true, "late")] {
            let mut buf = vec![0u8; n * 8];
            for (i, chunk) in buf.chunks_exact_mut(8).enumerate() {
                chunk.copy_from_slice(&(i as u64).to_le_bytes());
            }
            if pos_kind == "late" {
                let idx = if reverse { 1 } else { n - 2 };
                buf[idx * 8..idx * 8 + 8].copy_from_slice(&big_needle.to_le_bytes());
            }
            assert_eq!(
                search_u64_slice(&buf, big_needle, reverse),
                search_u64_slice_reference(&buf, big_needle, reverse)
            );
            let label = format!(
                "A5 u64-{} {pos_kind}",
                if reverse { "lastIndexOf" } else { "indexOf" }
            );
            measure_ab_ba(
                &label,
                n,
                || {
                    black_box(search_u64_slice_reference(
                        black_box(&buf),
                        black_box(big_needle),
                        reverse,
                    ));
                },
                || {
                    black_box(search_u64_slice(
                        black_box(&buf),
                        black_box(big_needle),
                        reverse,
                    ));
                },
            );
        }
    }
}

#[test]
#[ignore = "CPU timing for release builds (§7.4)"]
fn benchmark_a6_typedarray_reverse_and_copy() {
    let sizes = [0usize, 1, 15, 16, 17, 256, 4096, 1_048_576];
    for bpe in [1usize, 2, 4, 8] {
        for &n in &sizes {
            let initial: Vec<u8> = (0..n * bpe).map(|i| (i.wrapping_mul(37) & 0xFF) as u8).collect();
            let mut ref_buf = initial.clone();
            let mut new_buf = initial.clone();
            reverse_elements_reference(&mut ref_buf, bpe);
            reverse_elements(&mut new_buf, bpe);
            assert_eq!(ref_buf, new_buf, "bench validation failed bpe={bpe} n={n}");

            // Measure reversal only (two reversals restore original input cleanly).
            let mut a = initial.clone();
            let mut b = initial.clone();
            let label = format!("A6 reverse bpe={bpe}");
            measure_ab_ba(
                &label,
                n,
                || {
                    reverse_elements_reference(black_box(&mut a), bpe);
                },
                || {
                    reverse_elements(black_box(&mut b), bpe);
                },
            );

            // Measure copy cost separately from reversal (for toReversed analysis, §5 A6).
            if n >= 256 {
                let copy_label = format!("A6 copy-only vs copy+new-rev bpe={bpe}");
                measure_ab_ba(
                    &copy_label,
                    n,
                    || {
                        let v = black_box(&initial).clone();
                        black_box(v);
                    },
                    || {
                        let mut v = black_box(&initial).clone();
                        reverse_elements(&mut v, bpe);
                        black_box(v);
                    },
                );
                let to_rev_label = format!("A6 copy+old-rev vs copy+new-rev bpe={bpe}");
                measure_ab_ba(
                    &to_rev_label,
                    n,
                    || {
                        let mut v = black_box(&initial).clone();
                        reverse_elements_reference(&mut v, bpe);
                        black_box(v);
                    },
                    || {
                        let mut v = black_box(&initial).clone();
                        reverse_elements(&mut v, bpe);
                        black_box(v);
                    },
                );
            }
        }
    }
}

#[test]
#[ignore = "CPU timing for release builds (§7.4)"]
fn benchmark_js_visible_typedarray_ops() {
    let mut rt = new_runtime();
    rt.eval_script(
        r#"
        const N = 65536;
        globalThis.u8 = new Uint8Array(N);
        globalThis.f64 = new Float64Array(N);
        globalThis.f32 = new Float32Array(N);
        globalThis.i32 = new Int32Array(N);
        for (let i = 0; i < N; i++) {
            u8[i] = i & 255;
            f64[i] = (i & 255) + 0.25;
            f32[i] = (i & 255) + 0.25;
            i32[i] = i;
        }
        globalThis.u8_hit = new Uint8Array(N);
        u8_hit[N - 2] = 250;
        globalThis.f32_dst = new Float32Array(N);
        globalThis.u8c_dst = new Uint8ClampedArray(N);
        "#,
    )
    .unwrap();

    let workloads = [
        ("JS A4 f32_dst.set(u8)", "f32_dst.set(u8); f32_dst[65535]"),
        ("JS A4 u8c_dst.set(f64)", "u8c_dst.set(f64); u8c_dst[65535]"),
        ("JS A4 new Float32Array(u8)", "new Float32Array(u8)[65535]"),
        ("JS A5 u8_hit.indexOf(250)", "u8_hit.indexOf(250)"),
        ("JS A5 u8_hit.lastIndexOf(250)", "u8_hit.lastIndexOf(250)"),
        ("JS A5 f32.indexOf(0.1)", "f32.indexOf(0.1)"),
        ("JS A6 i32.reverse()", "i32.reverse()[0]"),
        ("JS A6 i32.toReversed()", "i32.toReversed()[0]"),
    ];

    for (name, src) in workloads {
        let parsed = crate::parser::parse_script(src).unwrap();
        // Warmup + validate execution succeeds.
        for _ in 0..3 {
            let v = rt.eval_parsed(&parsed, 1_000_000).unwrap();
            black_box(v);
        }
        let mut samples = Vec::with_capacity(11);
        for _ in 0..11 {
            let t0 = Instant::now();
            for _ in 0..8 {
                let v = rt.eval_parsed(&parsed, 1_000_000).unwrap();
                black_box(v);
            }
            samples.push(t0.elapsed().as_nanos() as f64 / 8.0);
        }
        let s = summarize_ns(samples);
        println!(
            "{name} (N=65536): median={:.1}us (IQR={:.1}us)",
            s.median_ns / 1000.0,
            s.iqr_ns / 1000.0
        );
    }
}
