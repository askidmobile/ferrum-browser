//! Measurement harness for the v2 value representation (stage 1 item 1 of
//! docs/JS_ENGINE_V2_PLAN.md §2.1). Identical register-bytecode workloads
//! run over three value representations:
//!   JsVal       24 B enum (baseline)
//!   NanBox       8 B NaN-boxing
//!   TagPayload   8 B tag + 48-bit payload (boxed doubles)
//! plus the JsVal <-> V2Val boundary conversions.
//!
//! Protocol: 3 rounds on an idle machine under the build lock; per workload
//! and representation 1 warmup + 2 timed execs per round; the table reports
//! the median of the 3 per-round medians in ns/op. Implementation order
//! rotates between rounds. Every workload must produce bit-identical f64
//! results across all three representations — the harness aborts otherwise.
//!
//! Long-lived values (array elements, object slots, index tables) are smis
//! in every workload; every double is consumed within a couple of
//! allocations, which keeps the TagPayload double-box nursery stand-in
//! correct through its buffer swaps.
//!
//! Run: cargo run --locked --release --example v2val_bench

use ferrum_js::value::{JsString, ObjId};
use ferrum_js::v2::bench_interp::Inst;
use ferrum_js::v2::{js_to_v2, run, HeapTable, InterpState, NanBox, Program, TagPayload, V2Value};
use ferrum_js::JsVal;
use std::hint::black_box;
use std::rc::Rc;
use std::time::{Duration, Instant};

const ROUNDS: usize = 3;
const WARMUP: usize = 1;
const REPS: usize = 2;
const CONV_REPS: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Impl {
    JsVal = 0,
    NanBox = 1,
    TagPayload = 2,
}

const IMPL_NAMES: [&str; 3] = ["JsVal", "NanBox", "TagPayload"];

// Round orders rotate the implementation sequence like js_compare does.
const ROUND_ORDERS: [[Impl; 3]; 3] = [
    [Impl::JsVal, Impl::NanBox, Impl::TagPayload],
    [Impl::TagPayload, Impl::JsVal, Impl::NanBox],
    [Impl::NanBox, Impl::TagPayload, Impl::JsVal],
];

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    xs[xs.len() / 2]
}

// ---------------------------------------------------------------------------
// Workload programs and states.
// ---------------------------------------------------------------------------

fn smi_loop_program() -> Program {
    // regs: 0=acc, 1=i, 2=1, 3=cond, 4=n. Counts 1..=N with pure smi adds.
    Program {
        code: vec![
            Inst::LoadSmi { dst: 0, imm: 0 },      // 0
            Inst::LoadSmi { dst: 1, imm: 0 },      // 1
            Inst::Add { dst: 0, a: 0, b: 2 },      // 2 loop head
            Inst::Add { dst: 1, a: 1, b: 2 },      // 3
            Inst::Lt { dst: 3, a: 1, b: 4 },       // 4
            Inst::JmpIfFalse { cond: 3, target: 7 }, // 5
            Inst::Jmp { target: 2 },               // 6
            Inst::Ret { src: 0 },                  // 7
        ],
        consts: vec![],
    }
}

fn smi_loop_state<V: V2Value>() -> InterpState<V> {
    const N: i32 = 1 << 23;
    let mut st = InterpState::<V>::new(8);
    st.regs[2] = V::from_smi(1);
    st.regs[4] = V::from_smi(N);
    st
}

fn double_chain_program() -> Program {
    // x = x * 1.0000001 + i over 2^21 iterations; the multiplier is loaded
    // per iteration so no double value outlives one loop pass. regs:
    // 0=x, 1=i, 2=c, 3=cond, 4=n, 5=1.
    Program {
        code: vec![
            Inst::LoadConst { dst: 0, imm: 0 },      // 0 x = 1.0
            Inst::LoadSmi { dst: 1, imm: 0 },        // 1
            Inst::LoadConst { dst: 2, imm: 1 },      // 2 loop head: c
            Inst::Mul { dst: 0, a: 0, b: 2 },        // 3
            Inst::Add { dst: 0, a: 0, b: 1 },        // 4
            Inst::Add { dst: 1, a: 1, b: 5 },        // 5
            Inst::Lt { dst: 3, a: 1, b: 4 },         // 6
            Inst::JmpIfFalse { cond: 3, target: 9 }, // 7
            Inst::Jmp { target: 2 },                 // 8
            Inst::Ret { src: 0 },                    // 9
        ],
        consts: vec![1.0, 1.000_000_1],
    }
}

fn double_chain_state<V: V2Value>() -> InterpState<V> {
    const N: i32 = 1 << 21;
    let mut st = InterpState::<V>::new(8);
    st.regs[4] = V::from_smi(N);
    st.regs[5] = V::from_smi(1);
    st
}

fn array_sum_program() -> Program {
    // Dense smi array of 32768 elements, 128 passes. regs: 0=acc, 1=i,
    // 2=1, 3=cond, 4=len, 5=elem, 11=pass, 12=passes.
    Program {
        code: vec![
            Inst::LoadSmi { dst: 0, imm: 0 },          // 0 acc = 0
            Inst::LoadSmi { dst: 11, imm: 0 },         // 1
            Inst::LoadSmi { dst: 1, imm: 0 },          // 2 outer head
            Inst::LoadElem { dst: 5, arr: 0, idx: 1 }, // 3 inner head
            Inst::Add { dst: 0, a: 0, b: 5 },          // 4
            Inst::Add { dst: 1, a: 1, b: 2 },          // 5
            Inst::Lt { dst: 3, a: 1, b: 4 },           // 6
            Inst::JmpIfFalse { cond: 3, target: 9 },   // 7
            Inst::Jmp { target: 3 },                   // 8
            Inst::Add { dst: 11, a: 11, b: 2 },        // 9 outer tail
            Inst::Lt { dst: 3, a: 11, b: 12 },         // 10
            Inst::JmpIfFalse { cond: 3, target: 13 },  // 11
            Inst::Jmp { target: 2 },                   // 12
            Inst::Ret { src: 0 },                      // 13
        ],
        consts: vec![],
    }
}

fn array_sum_state<V: V2Value>() -> InterpState<V> {
    const LEN: usize = 1 << 15;
    const PASSES: i32 = 128;
    let mut st = InterpState::<V>::new(16);
    let arr: Vec<V> = (0..LEN)
        .map(|i| V::from_smi(((i * 7) % 1_000_000) as i32))
        .collect();
    st.arrays.push(arr);
    st.regs[2] = V::from_smi(1);
    st.regs[4] = V::from_smi(LEN as i32);
    st.regs[12] = V::from_smi(PASSES);
    st
}

fn field_chain_program() -> Program {
    // 2048 objects with 8 inline smi slots; 1024 passes summing slots 0..4
    // per object. Object references live in array 0. regs: 0=acc, 1=i,
    // 2=1, 3=cond, 4=nobj, 5=objref, 6..9=fields, 10=partial, 11=pass,
    // 12=passes.
    Program {
        code: vec![
            Inst::LoadSmi { dst: 0, imm: 0 },           // 0 acc = 0
            Inst::LoadSmi { dst: 11, imm: 0 },          // 1
            Inst::LoadSmi { dst: 1, imm: 0 },           // 2 outer head
            Inst::LoadElem { dst: 5, arr: 0, idx: 1 },  // 3 inner head
            Inst::LoadField { dst: 6, obj: 5, slot: 0 }, // 4
            Inst::LoadField { dst: 7, obj: 5, slot: 1 }, // 5
            Inst::LoadField { dst: 8, obj: 5, slot: 2 }, // 6
            Inst::LoadField { dst: 9, obj: 5, slot: 3 }, // 7
            Inst::Add { dst: 10, a: 6, b: 7 },          // 8
            Inst::Add { dst: 10, a: 10, b: 8 },         // 9
            Inst::Add { dst: 10, a: 10, b: 9 },         // 10
            Inst::Add { dst: 0, a: 0, b: 10 },          // 11
            Inst::Add { dst: 1, a: 1, b: 2 },           // 12
            Inst::Lt { dst: 3, a: 1, b: 4 },            // 13
            Inst::JmpIfFalse { cond: 3, target: 16 },   // 14
            Inst::Jmp { target: 3 },                    // 15
            Inst::Add { dst: 11, a: 11, b: 2 },         // 16 outer tail
            Inst::Lt { dst: 3, a: 11, b: 12 },          // 17
            Inst::JmpIfFalse { cond: 3, target: 20 },   // 18
            Inst::Jmp { target: 2 },                    // 19
            Inst::Ret { src: 0 },                       // 20
        ],
        consts: vec![],
    }
}

fn field_chain_state<V: V2Value>() -> InterpState<V> {
    const NOBJ: usize = 1 << 11;
    const PASSES: i32 = 1024;
    let mut st = InterpState::<V>::new(24);
    let refs: Vec<V> = (0..NOBJ).map(|i| V::from_object(i, false)).collect();
    st.arrays.push(refs);
    for _ in 0..NOBJ {
        let slots: Vec<V> = (0..8).map(|k| V::from_smi((k + 1) as i32)).collect();
        st.objects.push(slots);
    }
    st.regs[2] = V::from_smi(1);
    st.regs[4] = V::from_smi(NOBJ as i32);
    st.regs[12] = V::from_smi(PASSES);
    st
}

fn indirect_walk_program() -> Program {
    // Pointer chase: idx = perm[idx] over a single-cycle permutation
    // (Sattolo shuffle) and elem = data[idx], 2^22 iterations. Every load
    // stays in range by construction. regs: 0=acc, 1=i, 2=1, 3=cond, 4=n,
    // 5=idx, 6=elem.
    Program {
        code: vec![
            Inst::LoadConst { dst: 0, imm: 0 },        // 0 acc = 0.0
            Inst::LoadSmi { dst: 5, imm: 0 },          // 1 idx = 0
            Inst::LoadSmi { dst: 1, imm: 0 },          // 2 i = 0
            Inst::LoadElem { dst: 5, arr: 0, idx: 5 }, // 3 loop head: idx = perm[idx]
            Inst::LoadElem { dst: 6, arr: 1, idx: 5 }, // 4 elem = data[idx]
            Inst::Add { dst: 0, a: 0, b: 6 },          // 5
            Inst::Add { dst: 1, a: 1, b: 2 },          // 6
            Inst::Lt { dst: 3, a: 1, b: 4 },           // 7
            Inst::JmpIfFalse { cond: 3, target: 10 },  // 8
            Inst::Jmp { target: 3 },                   // 9
            Inst::Ret { src: 0 },                      // 10
        ],
        consts: vec![0.0],
    }
}

fn indirect_walk_state<V: V2Value>() -> InterpState<V> {
    const WALK: usize = 1 << 14;
    const N: i32 = 1 << 22;
    let mut st = InterpState::<V>::new(8);
    // Sattolo's shuffle: j is drawn below i, which always yields a single
    // cycle, so the chase visits every entry before repeating.
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut perm: Vec<u32> = (0..WALK as u32).collect();
    for i in (1..WALK).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed as usize) % i;
        perm.swap(i, j);
    }
    let perm_vals: Vec<V> = perm.iter().map(|&p| V::from_smi(p as i32)).collect();
    let data: Vec<V> = (0..WALK).map(|i| V::from_smi(((i * 7) % 997) as i32)).collect();
    st.arrays.push(perm_vals);
    st.arrays.push(data);
    st.regs[2] = V::from_smi(1);
    st.regs[4] = V::from_smi(N);
    st
}

#[derive(Clone, Copy)]
enum Which {
    SmiLoop,
    DoubleChain,
    ArraySum,
    FieldChain,
    IndirectWalk,
}

const WHICH: [Which; 5] = [
    Which::SmiLoop,
    Which::DoubleChain,
    Which::ArraySum,
    Which::FieldChain,
    Which::IndirectWalk,
];

impl Which {
    fn name(self) -> &'static str {
        match self {
            Which::SmiLoop => "smi_loop",
            Which::DoubleChain => "double_chain",
            Which::ArraySum => "array_sum",
            Which::FieldChain => "field_chain",
            Which::IndirectWalk => "indirect_walk",
        }
    }
}

// ---------------------------------------------------------------------------
// Counted interpreter: an exact mirror of `v2::bench_interp::run` that additionally
// counts executed instructions, used to express results as ns/op. The
// checksum assertion against the timed run catches any divergence between
// the two implementations.
// ---------------------------------------------------------------------------

fn counted_run<V: V2Value>(program: &Program, st: &mut InterpState<V>) -> (V, u64) {
    let mut pc = 0usize;
    let mut ops = 0u64;
    loop {
        ops += 1;
        match program.code[pc] {
            Inst::LoadConst { dst, imm } => {
                let c = program.consts[imm as usize];
                st.regs[dst as usize] = V::from_f64(c, &mut st.ctx);
                pc += 1;
            }
            Inst::LoadSmi { dst, imm } => {
                st.regs[dst as usize] = V::from_smi(imm);
                pc += 1;
            }
            Inst::Move { dst, src } => {
                st.regs[dst as usize] = st.regs[src as usize].clone();
                pc += 1;
            }
            Inst::Add { dst, a, b } => {
                let x = st.regs[a as usize].clone();
                let y = st.regs[b as usize].clone();
                st.regs[dst as usize] = x.add(y, &mut st.ctx);
                pc += 1;
            }
            Inst::Mul { dst, a, b } => {
                let x = st.regs[a as usize].clone();
                let y = st.regs[b as usize].clone();
                st.regs[dst as usize] = x.mul(y, &mut st.ctx);
                pc += 1;
            }
            Inst::Lt { dst, a, b } => {
                let x = st.regs[a as usize].clone();
                let y = st.regs[b as usize].clone();
                st.regs[dst as usize] = x.lt(y, &st.ctx);
                pc += 1;
            }
            Inst::Jmp { target } => pc = target as usize,
            Inst::JmpIfFalse { cond, target } => {
                let c = st.regs[cond as usize].clone();
                let falsy = if let Some(b) = c.as_bool() {
                    !b
                } else if let Some(i) = c.as_smi() {
                    i == 0
                } else if let Some(d) = c.as_f64(&st.ctx) {
                    d == 0.0 || d.is_nan()
                } else {
                    panic!("JmpIfFalse on non-boolean condition");
                };
                pc = if falsy { target as usize } else { pc + 1 };
            }
            Inst::LoadElem { dst, arr, idx } => {
                let iv = st.regs[idx as usize].clone();
                let i = if let Some(i) = iv.as_smi() {
                    usize::try_from(i).ok()
                } else {
                    iv.as_f64(&st.ctx).and_then(|f| {
                        (f >= 0.0 && f < 9_007_199_254_740_992.0 && f.fract() == 0.0)
                            .then(|| f as usize)
                    })
                };
                let val = i
                    .and_then(|i| st.arrays[arr as usize].get(i))
                    .cloned()
                    .unwrap_or_else(|| V::undefined());
                st.regs[dst as usize] = val;
                pc += 1;
            }
            Inst::LoadField { dst, obj, slot } => {
                let ov = st.regs[obj as usize].clone();
                let val = ov
                    .as_object()
                    .and_then(|(i, _)| st.objects.get(i))
                    .and_then(|slots| slots.get(slot as usize))
                    .cloned()
                    .unwrap_or_else(|| V::undefined());
                st.regs[dst as usize] = val;
                pc += 1;
            }
            Inst::Ret { src } => return (st.regs[src as usize].clone(), ops),
        }
    }
}

/// One benchmark of a workload over one representation.
/// Returns (ops_per_exec, checksum bits summed over timed reps, ns/op).
fn measure<V: V2Value, F: Fn() -> InterpState<V>>(
    program: &Program,
    state: F,
) -> (u64, u64, f64) {
    // Exact op count and reference checksum via the mirror interpreter.
    let (ops, mirror_bits) = {
        let mut st = state();
        let (r, ops) = counted_run::<V>(program, &mut st);
        let f = r.as_f64(&st.ctx).expect("workload result must be a number");
        let _ = black_box(f);
        (ops, f.to_bits())
    };
    for _ in 0..WARMUP {
        let mut st = state();
        let r = black_box(run::<V>(black_box(program), &mut st));
        let _ = black_box(r.as_f64(&st.ctx));
    }
    let mut total = Duration::ZERO;
    let mut bits: u64 = 0;
    for _ in 0..REPS {
        let mut st = state();
        let t0 = Instant::now();
        let r = run::<V>(black_box(program), &mut st);
        total += t0.elapsed();
        let f = r.as_f64(&st.ctx).expect("workload result must be a number");
        bits = bits.wrapping_add(f.to_bits());
        let _ = black_box(&st);
    }
    // Every timed rep must match the mirror result bit for bit.
    assert_eq!(
        bits,
        mirror_bits.wrapping_mul(REPS as u64),
        "interpreter/mirror divergence"
    );
    let ns_per_op = total.as_secs_f64() * 1e9 / (REPS as f64 * ops as f64);
    (ops, bits, ns_per_op)
}

fn bench_one(which: Which, imp: Impl) -> (u64, u64, f64) {
    macro_rules! run_case {
        ($v:ty, $prog:expr, $state:ident) => {
            measure::<$v, _>(&$prog, $state::<$v>)
        };
    }
    match (which, imp) {
        (Which::SmiLoop, Impl::JsVal) => run_case!(JsVal, smi_loop_program(), smi_loop_state),
        (Which::SmiLoop, Impl::NanBox) => run_case!(NanBox, smi_loop_program(), smi_loop_state),
        (Which::SmiLoop, Impl::TagPayload) => {
            run_case!(TagPayload, smi_loop_program(), smi_loop_state)
        }
        (Which::DoubleChain, Impl::JsVal) => {
            run_case!(JsVal, double_chain_program(), double_chain_state)
        }
        (Which::DoubleChain, Impl::NanBox) => {
            run_case!(NanBox, double_chain_program(), double_chain_state)
        }
        (Which::DoubleChain, Impl::TagPayload) => {
            run_case!(TagPayload, double_chain_program(), double_chain_state)
        }
        (Which::ArraySum, Impl::JsVal) => run_case!(JsVal, array_sum_program(), array_sum_state),
        (Which::ArraySum, Impl::NanBox) => run_case!(NanBox, array_sum_program(), array_sum_state),
        (Which::ArraySum, Impl::TagPayload) => {
            run_case!(TagPayload, array_sum_program(), array_sum_state)
        }
        (Which::FieldChain, Impl::JsVal) => {
            run_case!(JsVal, field_chain_program(), field_chain_state)
        }
        (Which::FieldChain, Impl::NanBox) => {
            run_case!(NanBox, field_chain_program(), field_chain_state)
        }
        (Which::FieldChain, Impl::TagPayload) => {
            run_case!(TagPayload, field_chain_program(), field_chain_state)
        }
        (Which::IndirectWalk, Impl::JsVal) => {
            run_case!(JsVal, indirect_walk_program(), indirect_walk_state)
        }
        (Which::IndirectWalk, Impl::NanBox) => {
            run_case!(NanBox, indirect_walk_program(), indirect_walk_state)
        }
        (Which::IndirectWalk, Impl::TagPayload) => {
            run_case!(TagPayload, indirect_walk_program(), indirect_walk_state)
        }
    }
}

// ---------------------------------------------------------------------------
// Boundary conversion benchmarks.
// ---------------------------------------------------------------------------

/// Mixed JsVal corpus: 4096 numbers, 2048 strings (half inline, half long),
/// 512 symbols, 1544 object refs. Bigints are covered by the crate-internal
/// unit tests: `BigInt` has no constructor public to this example target.
fn mixed_vals() -> Vec<JsVal> {
    let mut vals = Vec::with_capacity(8192);
    for i in 0..4096i32 {
        let n = match i % 8 {
            0 => i as f64,
            1 => i as f64 * 0.5,
            2 => -0.0,
            3 => f64::NAN,
            4 => 2f64.powi(53),
            5 => i32::MAX as f64 + 1.0,
            6 => f64::MIN,
            _ => i as f64 * 1e-300,
        };
        vals.push(JsVal::Number(n));
    }
    for i in 0..2048 {
        let s = if i % 2 == 0 {
            format!("s{i}")
        } else {
            format!("a considerably longer string payload #{i} for the table")
        };
        vals.push(JsVal::str(s));
    }
    for i in 0..512 {
        let sym: Rc<str> = Rc::from(format!("sym#{i}").as_str());
        vals.push(JsVal::Symbol(sym));
    }
    for i in 0..1544usize {
        vals.push(JsVal::Object(ObjId::new(i)));
    }
    vals
}

fn time_iters<F: FnMut() -> u64>(mut f: F) -> f64 {
    // Warmup pass (absorbs interning misses and pool growth), then time
    // CONV_REPS passes of the closure.
    let mut sink = 0u64;
    for _ in 0..WARMUP {
        sink = sink.wrapping_add(f());
    }
    let t0 = Instant::now();
    for _ in 0..CONV_REPS {
        sink = sink.wrapping_add(f());
    }
    let _ = black_box(sink);
    t0.elapsed().as_secs_f64() * 1e9 / CONV_REPS as f64
}

/// ns per JsVal -> V2 conversion over the mixed corpus (steady state:
/// interning hits after the first pass).
fn conv_js_to_v2<V: V2Value>(vals: &[JsVal]) -> f64 {
    let mut heap = HeapTable::new();
    let mut ctx = V::Ctx::default();
    let per_pass = |heap: &mut HeapTable, ctx: &mut V::Ctx| {
        let mut sink = 0u64;
        for v in vals {
            // Barrier on the encoded value: without it LLVM folds the pure
            // tag computation across iterations and the row undercounts.
            let c = black_box(js_to_v2::<V>(v, heap, ctx));
            sink = sink.wrapping_add(c.digest());
        }
        sink
    };
    time_iters(|| per_pass(&mut heap, &mut ctx)) / vals.len() as f64
}

/// ns per V2 -> JsVal conversion over the mixed corpus (includes string
/// unpacking through the descriptor table).
fn conv_v2_to_js<V: V2Value>(vals: &[JsVal]) -> f64 {
    let mut heap = HeapTable::new();
    let mut ctx = V::Ctx::default();
    let compact: Vec<V> = vals
        .iter()
        .map(|v| js_to_v2::<V>(v, &mut heap, &mut ctx))
        .collect();
    let heap_ref = &heap;
    let ctx_ref = &ctx;
    let per_pass = || {
        let mut sink = 0u64;
        for c in &compact {
            let j = black_box(ferrum_js::v2::v2_to_js::<V>(c.clone(), heap_ref, ctx_ref));
            sink = sink.wrapping_add(j.digest());
        }
        sink
    };
    time_iters(per_pass) / compact.len() as f64
}

/// ns per f64 -> V2 -> f64 round trip (numeric-VM boundary cost).
fn conv_f64_round<V: V2Value>() -> f64 {
    let mut ctx = V::Ctx::default();
    const N: usize = 4096;
    let per_pass = |ctx: &mut V::Ctx| {
        let mut sink = 0u64;
        for i in 0..N {
            let x = (i as f64) * 0.5 - 1000.0;
            let v = black_box(V::from_f64(x, ctx));
            let y = v.as_f64(ctx).expect("f64 round trip");
            sink = sink.wrapping_add(y.to_bits());
        }
        sink
    };
    time_iters(|| per_pass(&mut ctx)) / N as f64
}

/// ns per smi -> V2 -> smi round trip (unboxed fast path).
fn conv_smi_round<V: V2Value>() -> f64 {
    const N: usize = 4096;
    let per_pass = || {
        let mut sink = 0u64;
        for i in 0..N {
            let v = black_box(V::from_smi(((i as u32).wrapping_mul(2654435761)) as i32));
            sink = sink.wrapping_add(v.as_smi().unwrap_or(0) as u64);
        }
        sink
    };
    time_iters(per_pass) / N as f64
}

/// ns per string interning call: fresh distinct strings (miss path, a new
/// table per pass so map growth stays bounded) vs repeat hits.
fn conv_intern(fresh: bool) -> f64 {
    const N: usize = 4096;
    let strings: Vec<JsString> = (0..N)
        .map(|i| {
            if fresh {
                JsString::from(format!("interning-fresh-string-payload-#{i}-distinct"))
            } else {
                JsString::from(format!("interning-repeat-hit-#{}", i % 64))
            }
        })
        .collect();
    if fresh {
        let per_pass = || {
            let mut heap = HeapTable::new();
            let mut sink = 0u64;
            for s in &strings {
                sink = sink.wrapping_add(heap.intern_str(s) as u64);
            }
            sink
        };
        time_iters(per_pass) / N as f64
    } else {
        let mut heap = HeapTable::new();
        for s in &strings {
            heap.intern_str(s);
        }
        let per_pass = || {
            let mut sink = 0u64;
            for s in &strings {
                sink = sink.wrapping_add(heap.intern_str(s) as u64);
            }
            sink
        };
        time_iters(per_pass) / N as f64
    }
}

/// ns per strict equality on ~44-byte strings: JsVal content compare vs
/// descriptor payload compare (interned). Pairs are half equal (distinct
/// objects with equal content) and half unequal.
fn conv_string_eq() -> (f64, f64) {
    const N: usize = 4096;
    let js_strings: Vec<JsString> = (0..N)
        .map(|i| JsString::from(format!("equality benchmark string payload, class {}", i % 2)))
        .collect();
    let mut heap = HeapTable::new();
    let refs: Vec<u32> = js_strings.iter().map(|s| heap.intern_str(s)).collect();
    let partner = |i: usize| -> usize {
        // Equal-content partner for even i (same parity), unequal for odd i.
        if i % 2 == 0 {
            (i + 2) % N
        } else {
            i - 1
        }
    };
    let mut eq_count = 0usize;
    for i in 0..N {
        if refs[i] == refs[partner(i)] {
            eq_count += 1;
        }
    }
    assert_eq!(eq_count, N / 2, "equality pairs must be split half/half");
    let js_eq = {
        let per_pass = || {
            let mut sink = 0u64;
            for i in 0..N {
                let a = &js_strings[i];
                let b = &js_strings[partner(i)];
                sink = sink.wrapping_add((&**a == &**b) as u64);
            }
            sink
        };
        time_iters(per_pass) / N as f64
    };
    let payload_eq = {
        let per_pass = || {
            let mut sink = 0u64;
            for i in 0..N {
                let a = NanBox::heap_ref(refs[i]);
                let b = NanBox::heap_ref(refs[partner(i)]);
                sink = sink.wrapping_add((a == b) as u64);
            }
            sink
        };
        time_iters(per_pass) / N as f64
    };
    (js_eq, payload_eq)
}

// ---------------------------------------------------------------------------

fn main() {
    println!("v2 value representation benchmark");
    println!(
        "sizes: JsVal={}B NanBox={}B TagPayload={}B Inst={}B",
        std::mem::size_of::<JsVal>(),
        std::mem::size_of::<NanBox>(),
        std::mem::size_of::<TagPayload>(),
        std::mem::size_of::<Inst>(),
    );
    println!(
        "protocol: {ROUNDS} rounds, warmup {WARMUP} + timed {REPS} execs per round, median"
    );

    // Workload section: samples per implementation across rounds.
    let mut samples: Vec<[Vec<f64>; 3]> = Vec::new();
    let mut ops_per_impl: Vec<[u64; 3]> = Vec::new();
    let mut checks: Vec<[u64; 3]> = Vec::new();
    for _ in WHICH {
        samples.push([Vec::new(), Vec::new(), Vec::new()]);
        ops_per_impl.push([0; 3]);
        checks.push([0; 3]);
    }
    for round in 0..ROUNDS {
        for imp in ROUND_ORDERS[round] {
            let col = imp as usize;
            for (wi, which) in WHICH.iter().enumerate() {
                let (ops, bits, ns) = bench_one(*which, imp);
                samples[wi][col].push(ns);
                ops_per_impl[wi][col] = ops;
                checks[wi][col] = bits;
            }
        }
    }
    // Differential gate: identical results across representations.
    for (wi, which) in WHICH.iter().enumerate() {
        let [a, b, c] = checks[wi];
        if !(a == b && b == c) {
            panic!(
                "checksum mismatch on {}: {a:016x} / {b:016x} / {c:016x}",
                which.name()
            );
        }
        let ops = ops_per_impl[wi][0];
        assert!(ops_per_impl[wi].iter().all(|&o| o == ops), "op count drift");
    }
    println!(
        "{:14} {:>13}  {:>10} {:>10} {:>10}  ns/op (median of {ROUNDS})",
        "workload", "ops/exec", IMPL_NAMES[0], IMPL_NAMES[1], IMPL_NAMES[2]
    );
    for (wi, which) in WHICH.iter().enumerate() {
        println!(
            "{:14} {:>13}  {:>10} {:>10} {:>10}",
            which.name(),
            ops_per_impl[wi][0],
            format!("{:.3}", median(samples[wi][0].clone())),
            format!("{:.3}", median(samples[wi][1].clone())),
            format!("{:.3}", median(samples[wi][2].clone())),
        );
    }
    for (wi, which) in WHICH.iter().enumerate() {
        for col in 0..3 {
            let raw: Vec<String> = samples[wi][col].iter().map(|v| format!("{v:.3}")).collect();
            println!(
                "  rounds {}: {:14} {}",
                which.name(),
                IMPL_NAMES[col],
                raw.join(" ")
            );
        }
    }

    // Conversion section.
    println!();
    println!("boundary conversions, ns/value (median of {ROUNDS} rounds)");
    let vals = black_box(mixed_vals());
    // rows: 0 js->v2, 1 v2->js, 2 f64 round, 3 smi round, 4 intern fresh,
    // 5 intern hit, 6 string equality.
    let mut conv_samples: Vec<[Vec<f64>; 3]> = (0..7).map(|_| [Vec::new(), Vec::new(), Vec::new()]).collect();
    for round in 0..ROUNDS {
        for imp in ROUND_ORDERS[round] {
            let col = imp as usize;
            match imp {
                Impl::JsVal => {
                    // Heap-ref conversions do not exist for the baseline.
                    conv_samples[2][col].push(conv_f64_round::<JsVal>());
                }
                Impl::NanBox => {
                    conv_samples[0][col].push(conv_js_to_v2::<NanBox>(&vals));
                    conv_samples[1][col].push(conv_v2_to_js::<NanBox>(&vals));
                    conv_samples[2][col].push(conv_f64_round::<NanBox>());
                    conv_samples[3][col].push(conv_smi_round::<NanBox>());
                }
                Impl::TagPayload => {
                    conv_samples[0][col].push(conv_js_to_v2::<TagPayload>(&vals));
                    conv_samples[1][col].push(conv_v2_to_js::<TagPayload>(&vals));
                    conv_samples[2][col].push(conv_f64_round::<TagPayload>());
                    conv_samples[3][col].push(conv_smi_round::<TagPayload>());
                }
            }
        }
        // Interning and equality use the shared HeapTable harness; one
        // sample per round, stored in the first column for the table.
        let fresh = conv_intern(true);
        let hit = conv_intern(false);
        let (js_eq, payload_eq) = conv_string_eq();
        conv_samples[4][0].push(fresh);
        conv_samples[5][0].push(hit);
        conv_samples[6][0].push(js_eq);
        conv_samples[6][1].push(payload_eq);
    }
    let conv_rows: [(&str, usize); 7] = [
        ("JsVal -> V2 (mixed 8192)", 0),
        ("V2 -> JsVal (unpack strings)", 1),
        ("f64 -> V2 -> f64", 2),
        ("smi -> V2 -> smi", 3),
        ("intern_str fresh (HeapTable)", 4),
        ("intern_str repeat hit", 5),
        ("strict-eq 44B strings JsVal/NanBox", 6),
    ];
    for (name, row) in conv_rows {
        let cells: Vec<String> = (0..3)
            .map(|col| {
                let s = &conv_samples[row][col];
                if s.is_empty() {
                    "n/a".to_string()
                } else {
                    format!("{:.3}", median(s.clone()))
                }
            })
            .collect();
        println!("{:36} {:>10} {:>10} {:>10}", name, cells[0], cells[1], cells[2]);
    }
    println!();
    println!(
        "note: TagPayload doubles are boxed into a nursery stand-in pool;\n\
         conversion rows measure the full boundary cost including string\n\
         interning/unpacking through the descriptor table."
    );
}
