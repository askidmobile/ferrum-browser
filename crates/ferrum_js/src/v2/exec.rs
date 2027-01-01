//! The v2 interpreter: a flat frame stack executed by one portable loop,
//! over `V2Val` (NaN-boxed) registers.
//!
//! Entry is a user-function call site (`call_generic`): `try_call` compiles
//! the function lazily on first invocation (or reuses the compiled form on
//! the `FunctionAst`) and runs it here. A v2 → v2 call pushes a frame and
//! jumps — no Rust recursion and no `invoke` bookkeeping; a call to anything
//! else (natives, AST-only or quick-only functions, getters, constructors)
//! goes through the runtime bridge (`invoke_simple` → `invoke`), which keeps
//! realm switches, `this` coercion, stack-depth guards and error handling
//! identical to the AST path. Budget, interrupts and the profiler are
//! checked through the same `check_budget` on charged ops (statement entry,
//! loop back edges, calls) — `TASK_STEP_BUDGET` is never bypassed.
//!
//! GC contract (plan §1.4): every `V2Val` word the interpreter can hold
//! lives in [`V2Frame`]s (register file, string-const cache, `this`). The
//! frames are moved out of `JsRuntime::v2` only while the loop owns them —
//! and no GC can run then, because any allocation inside the bridge happens
//! under `call_depth >= 1`. At a collection point the frames are roots:
//! `collect_garbage_inner` marks their object indices into the object arena
//! worklist and their heap descriptors into the v2 `HeapTable` marks, whose
//! sweep then frees unreachable string/symbol/bigint slots.

use super::bytecode::{
    bin_op_from_u8, op_from_u8, unary_op_from_u8, HINT_EXPR, Inst, Op, Reject, REJECT_COUNT,
    V2Function,
};
use super::heap::HeapTable;
use super::value::{js_to_v2, v2_to_js, V2Value};
use super::{NanBox, V2Val};
use crate::ast::{FunctionAst, JsUnaryOp, MemberIc};
use crate::value::{EnvId, JsFunction, JsString, JsVal, ObjectKind, ObjId};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Reused interpreter frames (register vectors kept warm across calls).
const MAX_FREE_FRAMES: usize = 64;

/// One activation of a compiled v2 function. All `V2Val` words held by the
/// v2 engine live here (and in `HeapTable`, which owns its entries strongly).
pub(crate) struct V2Frame {
    pub code: Arc<V2Function>,
    pub fn_obj: ObjId,
    pub closure: EnvId,
    pub this: V2Val,
    pub pc: u32,
    pub regs: Vec<V2Val>,
    /// Per-activation materialization of the string-constant pool: the first
    /// `LoadStr` interns the string, later loads reuse the descriptor.
    pub consts: Vec<V2Val>,
    /// TDZ bitmap over registers (empty when `num_lexical == 0`).
    pub tdz: Vec<u64>,
    /// External-name write references resolved before the RHS of a plain
    /// assignment (`NameRef` / `NameSetPop` pairs). Lives within one
    /// statement; no collection point can observe it (`call_depth >= 1`).
    pub refs: Vec<crate::vm::assignment::NameRef>,
    /// Realm state saved on entry (mirrors `invoke`'s switch bookkeeping).
    pub saved_realm: u16,
    pub saved_caller: u16,
}

impl V2Frame {
    fn blank() -> Self {
        Self {
            code: blank_code(),
            fn_obj: ObjId::new(0),
            closure: EnvId(0),
            this: V2Val::undefined(),
            pc: 0,
            regs: Vec::new(),
            consts: Vec::new(),
            tdz: Vec::new(),
            refs: Vec::new(),
            saved_realm: 0,
            saved_caller: 0,
        }
    }

    /// Fresh frame for tests that install v2 frames as GC roots directly.
    #[cfg(test)]
    pub(crate) fn blank_for_test() -> Self {
        Self::blank()
    }

    fn clear(&mut self) {
        self.code = blank_code();
        self.fn_obj = ObjId::new(0);
        self.regs.clear();
        self.consts.clear();
        self.tdz.clear();
        self.refs.clear();
    }
}

/// Placeholder for recycled frames so a dropped frame never keeps a compiled
/// function alive by accident.
fn blank_code() -> Arc<V2Function> {
    static BLANK: std::sync::OnceLock<Arc<V2Function>> = std::sync::OnceLock::new();
    BLANK
        .get_or_init(|| {
            Arc::new(V2Function {
                name: JsString::from(""),
                code: Vec::new(),
                nums: Vec::new(),
                strs: Vec::new(),
                member_ics: Vec::new(),
                exc_handlers: Vec::new(),
                num_registers: 0,
                num_params: 0,
                num_lexical: 0,
                const_bits: Vec::new(),
                src_map: Vec::new(),
                source_len: 0,
            })
        })
        .clone()
}

/// Persistent per-runtime v2 state: descriptor table, live frames and
/// coverage counters.
pub struct V2State {
    pub heap: HeapTable,
    pub(crate) frames: Vec<V2Frame>,
    free: Vec<V2Frame>,
    /// Coverage counters (read by the coverage example and tests).
    pub calls: std::sync::atomic::AtomicU64,
    pub flat_calls: std::sync::atomic::AtomicU64,
    pub bridge_calls: std::sync::atomic::AtomicU64,
    pub rejects: [std::sync::atomic::AtomicU64; REJECT_COUNT],
}

impl Default for V2State {
    fn default() -> Self {
        Self {
            heap: HeapTable::new(),
            frames: Vec::new(),
            free: Vec::new(),
            calls: std::sync::atomic::AtomicU64::new(0),
            flat_calls: std::sync::atomic::AtomicU64::new(0),
            bridge_calls: std::sync::atomic::AtomicU64::new(0),
            rejects: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)),
        }
    }
}

impl V2State {
    /// Sweep the descriptor table after a collection: entries not marked
    /// from live v2 frames are freed and their slots reused.
    pub fn sweep_heap(&mut self) -> usize {
        self.heap.sweep()
    }

    /// Snapshot of the coverage counters for tooling and tests.
    pub fn coverage(&self) -> V2Coverage {
        V2Coverage {
            calls: self.calls.load(Ordering::Relaxed),
            flat_calls: self.flat_calls.load(Ordering::Relaxed),
            bridge_calls: self.bridge_calls.load(Ordering::Relaxed),
            rejects: std::array::from_fn(|i| self.rejects[i].load(Ordering::Relaxed)),
        }
    }
}

/// Public read-only snapshot of v2 coverage counters (see
/// `JsRuntime::v2_coverage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct V2Coverage {
    /// Function activations that entered the v2 interpreter.
    pub calls: u64,
    /// Inner v2 → v2 calls executed as frame pushes.
    pub flat_calls: u64,
    /// Inner calls handed to the runtime bridge (`invoke_simple`).
    pub bridge_calls: u64,
    /// Compile rejections per [`Reject`] discriminant.
    pub rejects: [u64; REJECT_COUNT],
}

// ---------------------------------------------------------------------------
// Boundary conversions
// ---------------------------------------------------------------------------

#[inline]
fn to_js(heap: &HeapTable, v: V2Val) -> JsVal {
    v2_to_js::<NanBox>(v, heap, &())
}

#[inline]
fn to_v2(heap: &mut HeapTable, v: &JsVal) -> V2Val {
    js_to_v2::<NanBox>(v, heap, &mut ())
}

#[inline]
fn truthy(heap: &HeapTable, v: V2Val) -> bool {
    if let Some(i) = v.as_smi() {
        return i != 0;
    }
    if let Some(d) = v.as_f64(&()) {
        return d != 0.0 && !d.is_nan();
    }
    if let Some(b) = v.as_bool() {
        return b;
    }
    if v.is_undefined() || v.is_null() || v.is_hole() {
        return false;
    }
    if let Some(h) = v.as_heap_ref() {
        return heap.is_truthy(h);
    }
    // Objects are truthy except the [[IsHTMLDDA]] document.all wrapper
    // (`JsVal::to_bool` gives it the same treatment).
    if let Some((_, dda)) = v.as_object() {
        return !dda;
    }
    true
}

#[inline]
fn strict_eq(heap: &HeapTable, a: V2Val, b: V2Val) -> bool {
    let a_num = a.is_number();
    if a_num != b.is_number() {
        return false;
    }
    if a_num {
        // smi/smi, mixed and double pairs: f64 semantics give NaN !== NaN
        // and +0 === -0 for free.
        let (x, y) = (a.as_f64(&()).unwrap(), b.as_f64(&()).unwrap());
        return x == y;
    }
    if let (Some(ha), Some(hb)) = (a.as_heap_ref(), b.as_heap_ref()) {
        return heap.strict_eq(ha, hb);
    }
    a.bits() == b.bits()
}

/// Numeric fast arithmetic; non-number operands fall back to the runtime
/// bridge with exactly the AST path's semantics (`eval_bin_op`).
fn arith(rt: &mut crate::vm::JsRuntime, op: Op, a: V2Val, b: V2Val) -> Result<V2Val, JsVal> {
    if let (Some(x), Some(y)) = (a.as_smi(), b.as_smi()) {
        let r = match op {
            Op::Add => x.checked_add(y).map(NanBox::smi),
            Op::Sub => x.checked_sub(y).map(NanBox::smi),
            Op::Mul => {
                let p = x as i64 * y as i64;
                if p >= i32::MIN as i64 && p <= i32::MAX as i64 && p != 0 {
                    Some(NanBox::smi(p as i32))
                } else {
                    // Zero products keep the f64 sign (0 * -1 is -0) and
                    // overflowing products are exact in f64.
                    None
                }
            }
            Op::Div => {
                // `y == -1` must fall back to f64: `i32::MIN % -1` traps in
                // Rust, and `i32::MIN / -1` overflows the smi range anyway.
                if y != 0 && y != -1 && x % y == 0 {
                    let q = x / y;
                    if q != 0 {
                        Some(NanBox::smi(q))
                    } else {
                        // Exact zero keeps the JS sign: (x<0) xor (y<0).
                        Some(V2Val::from_f64(
                            if (x < 0) != (y < 0) { -0.0 } else { 0.0 },
                            &mut (),
                        ))
                    }
                } else {
                    None // inexact quotient, x/0 (±Infinity, NaN for 0/0),
                         // or the i32::MIN / -1 pair
                }
            }
            Op::Rem => {
                // `y == -1` traps on i32::MIN; the f64 path yields the
                // correctly signed -0.0 for that pair.
                if y != 0 && y != -1 {
                    // Rust's % truncates toward zero, matching JS for the
                    // sign of the result; zero keeps the dividend's sign.
                    let r = x % y;
                    if r != 0 {
                        Some(NanBox::smi(r))
                    } else {
                        Some(V2Val::from_f64(if x < 0 { -0.0 } else { 0.0 }, &mut ()))
                    }
                } else {
                    None // x % 0 is NaN; x % -1 is a signed zero
                }
            }
            _ => unreachable!("arith on non-arithmetic op"),
        };
        if let Some(r) = r {
            return Ok(r);
        }
    } else if a.is_number() && b.is_number() {
        let (x, y) = (a.as_f64(&()).unwrap(), b.as_f64(&()).unwrap());
        let r = match op {
            Op::Add => x + y,
            Op::Sub => x - y,
            Op::Mul => x * y,
            Op::Div => x / y,
            Op::Rem => x % y,
            _ => unreachable!("arith on non-arithmetic op"),
        };
        return Ok(V2Val::from_f64(r, &mut ()));
    }
    // Slow path through the runtime; identical to `eval_bin_op` on JsVals
    // (string concatenation, BigInt, coercions).
    let (l, r) = {
        let heap = &rt.v2.heap;
        (to_js(heap, a), to_js(heap, b))
    };
    let js_op = match op {
        Op::Add => crate::ast::JsBinOp::Add,
        Op::Sub => crate::ast::JsBinOp::Sub,
        Op::Mul => crate::ast::JsBinOp::Mul,
        Op::Div => crate::ast::JsBinOp::Div,
        Op::Rem => crate::ast::JsBinOp::Rem,
        _ => unreachable!("arith fallback on non-arithmetic op"),
    };
    let out = rt.eval_bin_op(js_op, l, r)?;
    Ok(to_v2(&mut rt.v2.heap, &out))
}

fn compare(rt: &mut crate::vm::JsRuntime, op: Op, a: V2Val, b: V2Val) -> Result<V2Val, JsVal> {
    if let (Some(x), Some(y)) = (a.as_smi(), b.as_smi()) {
        let r = match op {
            Op::Lt => x < y,
            Op::Le => x <= y,
            Op::Gt => x > y,
            _ => x >= y,
        };
        return Ok(V2Val::bool_(r));
    }
    if a.is_number() && b.is_number() {
        let (x, y) = (a.as_f64(&()).unwrap(), b.as_f64(&()).unwrap());
        let r = match op {
            Op::Lt => x < y,
            Op::Le => x <= y,
            Op::Gt => x > y,
            _ => x >= y,
        };
        return Ok(V2Val::bool_(r));
    }
    let (l, r) = {
        let heap = &rt.v2.heap;
        (to_js(heap, a), to_js(heap, b))
    };
    let js_op = match op {
        Op::Lt => crate::ast::JsBinOp::Lt,
        Op::Le => crate::ast::JsBinOp::Le,
        Op::Gt => crate::ast::JsBinOp::Gt,
        _ => crate::ast::JsBinOp::Ge,
    };
    let out = rt.eval_bin_op(js_op, l, r)?;
    Ok(to_v2(&mut rt.v2.heap, &out))
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

/// The call-site hook: run `fn_obj` on the v2 bytecode path. `None` means
/// the function stays on the existing path (not compilable, or a rejected
/// compile) — the caller must fall through to the AST tier unchanged.
pub(crate) fn try_call(
    rt: &mut crate::vm::JsRuntime,
    fn_obj: ObjId,
    ast: &Arc<FunctionAst>,
    closure: EnvId,
    this: JsVal,
    args: &[JsVal],
) -> Option<Result<JsVal, JsVal>> {
    let code = match compiled(ast) {
        Ok(code) => code,
        Err(reason) => {
            rt.v2.rejects[reason as usize].fetch_add(1, Ordering::Relaxed);
            return None;
        }
    };
    rt.v2.calls.fetch_add(1, Ordering::Relaxed);
    let mut frame = take_frame(rt);
    // `call_generic` already switched to the callee's realm before the hook
    // and set `caller` to the caller's realm (invoke's bookkeeping), so the
    // frame saves exactly what `invoke` would.
    let saved = rt.realms.caller;
    setup_frame(rt, &mut frame, code, fn_obj, closure, this, args, saved, saved);
    Some(run_top(rt, frame))
}

/// Compiled code for an AST (lazily compiled on first use, cached on the
/// `FunctionAst` so the program's lifetime follows the function's).
pub(crate) fn compiled(ast: &Arc<FunctionAst>) -> Result<Arc<V2Function>, Reject> {
    match ast.v2.get_or_init(|| super::compiler::compile(ast).map_err(|r| r as u8)) {
        Ok(code) => Ok(code.clone()),
        Err(reason) => Err(Reject::from_u8(*reason).unwrap_or(Reject::Limit)),
    }
}

#[allow(clippy::too_many_arguments)]
fn setup_frame(
    rt: &mut crate::vm::JsRuntime,
    frame: &mut V2Frame,
    code: Arc<V2Function>,
    fn_obj: ObjId,
    closure: EnvId,
    this: JsVal,
    args: &[JsVal],
    saved_realm: u16,
    saved_caller: u16,
) {
    frame.code = code;
    frame.fn_obj = fn_obj;
    frame.closure = closure;
    frame.pc = 0;
    frame.regs.clear();
    frame
        .regs
        .resize(frame.code.num_registers as usize, V2Val::undefined());
    let num_params = frame.code.num_params as usize;
    let heap = &mut rt.v2.heap;
    for (i, a) in args.iter().take(num_params).enumerate() {
        frame.regs[i] = to_v2(heap, a);
    }
    frame.consts.clear();
    frame.consts.resize(frame.code.strs.len(), V2Val::undefined());
    if frame.code.needs_tdz() {
        frame.tdz.clear();
        frame.tdz.resize((frame.code.num_registers as usize + 63) / 64, 0);
    }
    // Realm bookkeeping mirrors `invoke`: the caller passes the values it
    // saved before switching, and the callee's realm must already be
    // current so `this` coercion sees the callee's intrinsics.
    frame.saved_realm = saved_realm;
    frame.saved_caller = saved_caller;
    let fn_realm = rt.heap[fn_obj.0].realm;
    if rt.realms.current != fn_realm {
        rt.switch_realm(fn_realm);
    }
    rt.realms.caller = saved_realm;
    frame.this = to_v2(&mut rt.v2.heap, &this);
}

fn take_frame(rt: &mut crate::vm::JsRuntime) -> V2Frame {
    rt.v2.free.pop().unwrap_or_else(V2Frame::blank)
}

fn recycle_frame(rt: &mut crate::vm::JsRuntime, mut f: V2Frame) {
    if rt.v2.free.len() < MAX_FREE_FRAMES {
        f.clear();
        rt.v2.free.push(f);
    }
}

fn leave_frame(rt: &mut crate::vm::JsRuntime, f: &V2Frame) {
    if rt.realms.current != f.saved_realm {
        rt.switch_realm(f.saved_realm);
    }
    rt.realms.caller = f.saved_caller;
}

/// Run one v2 activation to completion (the entry frame). The frame stack
/// lives in `rt.v2.frames` at all times — bridge calls can re-enter v2 with
/// their own activations, and mid-execution descriptor sweeps must see the
/// whole stack. Errors unwind to this activation's base, restoring realm
/// state and active-call mirrors; the entry frame's `CallFrame` belongs to
/// the invoking machinery and stays.
fn run_top(rt: &mut crate::vm::JsRuntime, entry: V2Frame) -> Result<JsVal, JsVal> {
    let base = rt.v2.frames.len();
    rt.v2.frames.push(entry);
    let result = run_loop(rt, base);
    // Defensive unwind: `run_loop` already drains to `base` on errors.
    while rt.v2.frames.len() > base {
        let f = rt.v2.frames.pop().expect("frame");
        leave_frame(rt, &f);
        if rt.v2.frames.len() > base {
            rt.active_calls.pop();
        }
        recycle_frame(rt, f);
    }
    result
}

enum Flow {
    Continue,
    /// The current frame returned `v`.
    Return(V2Val),
}

fn run_loop(rt: &mut crate::vm::JsRuntime, base: usize) -> Result<JsVal, JsVal> {
    loop {
        let fi = rt.v2.frames.len() - 1;
        let inst = {
            let f = &rt.v2.frames[fi];
            f.code.code.get(f.pc as usize).copied().unwrap_or_else(|| panic!("v2 pc out of bounds: {}", f.pc))
        };
        rt.v2.frames[fi].pc += 1;
        match step(rt, inst) {
            Ok(Flow::Continue) => {}
            Ok(Flow::Return(v)) => {
                let f = rt.v2.frames.pop().expect("frame under Ret");
                leave_frame(rt, &f);
                if rt.v2.frames.len() == base {
                    recycle_frame(rt, f);
                    return Ok(to_js(&rt.v2.heap, v));
                }
                rt.active_calls.pop();
                recycle_frame(rt, f);
                // The call instruction sits at the caller's `pc - 1`.
                let cf = rt.v2.frames.last_mut().expect("caller frame");
                let call = cf.code.code[(cf.pc - 1) as usize];
                debug_assert_eq!(call.op(), Op::Call as u8);
                cf.regs[call.a() as usize] = v;
            }
            Err(err) => {
                // Search for an enclosing `try`/`catch` handler from the
                // throwing frame down to this activation's base, unwinding
                // callee frames that lack a matching handler.
                let mut caught = false;
                while rt.v2.frames.len() > base {
                    let match_h = {
                        let f = rt.v2.frames.last().unwrap();
                        let err_pc = f.pc.wrapping_sub(1);
                        f.code
                            .exc_handlers
                            .iter()
                            .find(|h| (h.start as u32) <= err_pc && err_pc < (h.end as u32))
                            .copied()
                    };
                    if let Some(h) = match_h {
                        rt.grant_catch_grace();
                        let caught_v2 = to_v2(&mut rt.v2.heap, &err);
                        let f = rt.v2.frames.last_mut().unwrap();
                        f.refs.clear();
                        if h.catch_reg != u8::MAX {
                            if h.clear_tdz {
                                tdz_clear(f, h.catch_reg);
                            }
                            f.regs[h.catch_reg as usize] = caught_v2;
                        }
                        f.pc = h.target as u32;
                        caught = true;
                        break;
                    }
                    {
                        let f = rt.v2.frames.last().unwrap();
                        let pos = f.code.pos_for(f.pc.wrapping_sub(1));
                        rt.set_frame_pos(pos);
                    }
                    let f = rt.v2.frames.pop().expect("frame");
                    leave_frame(rt, &f);
                    if rt.v2.frames.len() > base {
                        rt.active_calls.pop();
                    }
                    recycle_frame(rt, f);
                }
                if !caught {
                    return Err(err);
                }
            }
        }
    }
}

#[inline]
fn tdz_mark(f: &mut V2Frame, reg: u8) {
    let i = reg as usize;
    if f.tdz.len() > i >> 6 {
        f.tdz[i >> 6] |= 1 << (i & 63);
    }
}

#[inline]
fn tdz_clear(f: &mut V2Frame, reg: u8) {
    let i = reg as usize;
    if f.tdz.len() > i >> 6 {
        f.tdz[i >> 6] &= !(1 << (i & 63));
    }
}

#[inline]
fn tdz_is_set(f: &V2Frame, reg: u8) -> bool {
    let i = reg as usize;
    f.tdz.get(i >> 6).is_some_and(|w| w >> (i & 63) & 1 != 0)
}

const TDZ_ERROR: &str = "ReferenceError: binding is not initialized";

/// Descriptor-reclamation threshold for mid-execution sweeps: string-heavy
/// loops (`s += 'x'`) intern every intermediate result, and the runtime
/// collector cannot run under `call_depth >= 1`, so the interpreter sweeps
/// unreachable descriptors itself once fresh allocations cross this bound.
const DESCRIPTOR_SWEEP_THRESHOLD: usize = 16 * 1024;

/// Mark every descriptor reachable from live v2 frames and sweep the rest.
/// Safe at any execution point: the only `V2Val` words outside `HeapTable`
/// live in the frames, and `HeapTable::sweep` touches nothing else.
fn sweep_unreachable_descriptors(rt: &mut crate::vm::JsRuntime) {
    use crate::v2::value::V2Value;
    for f in rt.v2.frames.iter() {
        for v in f.regs.iter().chain(&f.consts).chain(std::iter::once(&f.this)) {
            if let Some(d) = v.as_heap_ref() {
                rt.v2.heap.mark(d);
            }
        }
    }
    rt.v2.heap.sweep();
}

/// Cheap check on charged loop back edges: only walks frames when enough
/// fresh descriptors accumulated since the last sweep.
fn maybe_sweep_descriptors(rt: &mut crate::vm::JsRuntime) {
    if rt.v2.heap.allocations_since_sweep() > DESCRIPTOR_SWEEP_THRESHOLD {
        sweep_unreachable_descriptors(rt);
    }
}

/// The const-write TypeError for `UpdLocal`, with the binding's name.
fn self_const_error(
    rt: &mut crate::vm::JsRuntime,
    fi: usize,
    name_idx: usize,
) -> JsVal {
    let name = rt.v2.frames[fi]
        .code
        .strs
        .get(name_idx)
        .cloned()
        .unwrap_or_else(|| JsString::from(""));
    rt.throw_str(format!("TypeError: Assignment to constant '{}'", name))
}

/// Execute one instruction. Reads registers before writing destinations so
/// in-place ops stay correct.
fn step(
    rt: &mut crate::vm::JsRuntime,
    inst: Inst,
) -> Result<Flow, JsVal> {
    let op = op_from_u8(inst.op());
    let fi = rt.v2.frames.len() - 1;
    macro_rules! reg {
        ($i:expr) => {
            rt.v2.frames[fi].regs[$i as usize]
        };
    }
    match op {
        Op::Check => {
            rt.check_budget()?;
            Ok(Flow::Continue)
        }
        Op::LoadSmi => {
            reg!(inst.a()) = V2Val::from_smi(inst.imm());
            Ok(Flow::Continue)
        }
        Op::LoadNum => {
            let n = rt.v2.frames[fi].code.nums[inst.w() as usize];
            reg!(inst.a()) = V2Val::from_f64(n, &mut ());
            Ok(Flow::Continue)
        }
        Op::LoadStr => {
            let idx = inst.w() as usize;
            let cached = rt.v2.frames[fi].consts[idx];
            if !cached.is_undefined() {
                reg!(inst.a()) = cached;
                return Ok(Flow::Continue);
            }
            let s = rt.v2.frames[fi].code.strs[idx].clone();
            let desc = rt.v2.heap.intern_str(&s);
            let v = V2Val::heap_ref(desc);
            rt.v2.frames[fi].consts[idx] = v;
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::LoadUndef => {
            reg!(inst.a()) = V2Val::undefined();
            Ok(Flow::Continue)
        }
        Op::LoadNull => {
            reg!(inst.a()) = V2Val::null();
            Ok(Flow::Continue)
        }
        Op::LoadBool => {
            reg!(inst.a()) = V2Val::bool_(inst.b() != 0);
            Ok(Flow::Continue)
        }
        Op::Move => {
            let (dst, src) = (inst.a(), inst.b());
            if rt.v2.frames[fi].code.needs_tdz()
                && (tdz_is_set(&rt.v2.frames[fi], src) || tdz_is_set(&rt.v2.frames[fi], dst))
            {
                return Err(rt.throw_str(TDZ_ERROR));
            }
            let v = reg!(src);
            reg!(dst) = v;
            Ok(Flow::Continue)
        }
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem => {
            let (a, b) = (reg!(inst.b()), reg!(inst.c()));
            let v = arith(rt, op, a, b)?;
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            let (a, b) = (reg!(inst.b()), reg!(inst.c()));
            let v = compare(rt, op, a, b)?;
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::Seq | Op::Sne => {
            let (a, b) = (reg!(inst.b()), reg!(inst.c()));
            let eq = {
                let heap = &rt.v2.heap;
                strict_eq(heap, a, b)
            };
            reg!(inst.a()) = V2Val::bool_(if op == Op::Sne { !eq } else { eq });
            Ok(Flow::Continue)
        }
        Op::Bin => {
            let (a, b) = (reg!(inst.b()), reg!(inst.c()));
            let js_op = bin_op_from_u8(inst.x() as u8);
            let (l, r) = {
                let heap = &rt.v2.heap;
                (to_js(heap, a), to_js(heap, b))
            };
            let out = rt.eval_bin_op(js_op, l, r)?;
            reg!(inst.a()) = to_v2(&mut rt.v2.heap, &out);
            Ok(Flow::Continue)
        }
        Op::Un => {
            let v = reg!(inst.b());
            let uop = unary_op_from_u8(inst.c());
            let out = match uop {
                JsUnaryOp::Not => {
                    let t = {
                        let heap = &rt.v2.heap;
                        truthy(heap, v)
                    };
                    JsVal::Bool(!t)
                }
                JsUnaryOp::Void => JsVal::Undefined,
                JsUnaryOp::Typeof => {
                    let jv = {
                        let heap = &rt.v2.heap;
                        to_js(heap, v)
                    };
                    JsVal::str(jv.typeof_str(&rt.heap))
                }
                other => {
                    let jv = {
                        let heap = &rt.v2.heap;
                        to_js(heap, v)
                    };
                    rt.numeric_unary(other, &jv)?
                }
            };
            reg!(inst.a()) = to_v2(&mut rt.v2.heap, &out);
            Ok(Flow::Continue)
        }
        Op::Jmp => {
            rt.v2.frames[fi].pc = inst.w() as u32;
            Ok(Flow::Continue)
        }
        Op::JmpIfFalse | Op::JmpIfTrue => {
            let v = reg!(inst.a());
            let t = {
                let heap = &rt.v2.heap;
                truthy(heap, v)
            };
            let taken = if op == Op::JmpIfFalse { !t } else { t };
            if taken {
                rt.v2.frames[fi].pc = inst.w() as u32;
            }
            Ok(Flow::Continue)
        }
        Op::JmpIfNotNullish => {
            let v = reg!(inst.a());
            if !v.is_undefined() && !v.is_null() {
                rt.v2.frames[fi].pc = inst.w() as u32;
            }
            Ok(Flow::Continue)
        }
        Op::JmpBack => {
            rt.check_budget()?;
            maybe_sweep_descriptors(rt);
            rt.v2.frames[fi].pc = inst.w() as u32;
            Ok(Flow::Continue)
        }
        Op::JmpBackIf => {
            rt.check_budget()?;
            maybe_sweep_descriptors(rt);
            let v = reg!(inst.a());
            let t = {
                let heap = &rt.v2.heap;
                truthy(heap, v)
            };
            if t {
                rt.v2.frames[fi].pc = inst.w() as u32;
            }
            Ok(Flow::Continue)
        }
        Op::Ret => {
            let v = reg!(inst.a());
            Ok(Flow::Return(v))
        }
        Op::Call => call(rt, inst),
        Op::GetProp => {
            let obj = reg!(inst.b());
            let code = Arc::clone(&rt.v2.frames[fi].code);
            let key = code.strs[inst.w() as usize].clone();
            let pos = code.pos_for(rt.v2.frames[fi].pc - 1);
            let ic_idx = inst.x() as usize;
            let obj_js = {
                let heap = &rt.v2.heap;
                to_js(heap, obj)
            };
            rt.set_frame_pos(pos);
            let fallback_ic;
            let ic = if let Some(slot) = code.member_ics.get(ic_idx) {
                slot
            } else {
                fallback_ic = MemberIc::new();
                &fallback_ic
            };
            let out = rt.get_member_ic(&obj_js, &key, ic)?;
            reg!(inst.a()) = to_v2(&mut rt.v2.heap, &out);
            Ok(Flow::Continue)
        }
        Op::SetProp => {
            let (obj, value) = (reg!(inst.b()), reg!(inst.c()));
            let code = Arc::clone(&rt.v2.frames[fi].code);
            let key = code.strs[inst.w() as usize].clone();
            let pos = code.pos_for(rt.v2.frames[fi].pc - 1);
            let strict = inst.flag_g();
            let ic_idx = inst.f() as usize;
            let (obj_js, value_js) = {
                let heap = &rt.v2.heap;
                (to_js(heap, obj), to_js(heap, value))
            };
            rt.set_frame_pos(pos);
            let fallback_ic;
            let ic = if ic_idx != u8::MAX as usize
                && let Some(slot) = code.member_ics.get(ic_idx)
            {
                slot
            } else {
                fallback_ic = MemberIc::new();
                &fallback_ic
            };
            rt.set_member_ic(&obj_js, &key, value_js, strict, ic)?;
            let v = reg!(inst.c());
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::GetElem => {
            let (obj, idx) = (reg!(inst.b()), reg!(inst.c()));
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let (obj_js, idx_js) = {
                let heap = &rt.v2.heap;
                (to_js(heap, obj), to_js(heap, idx))
            };
            rt.set_frame_pos(pos);
            let out = rt.get_computed(&obj_js, idx_js)?;
            reg!(inst.a()) = to_v2(&mut rt.v2.heap, &out);
            Ok(Flow::Continue)
        }
        Op::SetElem => {
            let (obj, idx, value) = (reg!(inst.b()), reg!(inst.c()), reg!(inst.d()));
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let strict = inst.flag_g();
            let (obj_js, idx_js, value_js) = {
                let heap = &rt.v2.heap;
                (to_js(heap, obj), to_js(heap, idx), to_js(heap, value))
            };
            rt.set_frame_pos(pos);
            let key = rt.reference_key(&obj_js, idx_js, true)?;
            rt.write_property(&obj_js, &key, value_js, true, strict)?;
            let v = reg!(inst.d());
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::UpdLocal => {
            let reg_i = inst.b();
            if rt.v2.frames[fi].code.needs_tdz() && tdz_is_set(&rt.v2.frames[fi], reg_i) {
                return Err(rt.throw_str(TDZ_ERROR));
            }
            let old = reg!(reg_i);
            let prefix = inst.c() & 1 != 0;
            let delta = if inst.c() & 2 != 0 { -1i32 } else { 1i32 };
            // smi fast path: identical to `rt.increment` for numeric values
            // (the bridge handles strings, BigInt and other exotics).
            if let Some(v) = old.as_smi() {
                let new = match v.checked_add(delta) {
                    Some(n) => V2Val::from_smi(n),
                    // i32 ± 1 is exact in f64, so the overflow path is
                    // lossless.
                    None => V2Val::from_f64(v as f64 + delta as f64, &mut ()),
                };
                // Const enforcement runs AFTER the conversion, so observable
                // `valueOf` side effects still happen before the TypeError
                // (matching `eval_update_expr` and the quick tier).
                if rt.v2.frames[fi].code.is_const_reg(reg_i) {
                    return Err(self_const_error(rt, fi, inst.w() as usize));
                }
                reg!(reg_i) = new;
                reg!(inst.a()) = if prefix { new } else { old };
                return Ok(Flow::Continue);
            }
            let old_js = {
                let heap = &rt.v2.heap;
                to_js(heap, old)
            };
            let (old_v, new_v) = rt.increment(&old_js, delta as f64)?;
            let new = to_v2(&mut rt.v2.heap, &new_v);
            if rt.v2.frames[fi].code.is_const_reg(reg_i) {
                return Err(self_const_error(rt, fi, inst.w() as usize));
            }
            reg!(reg_i) = new;
            let result = if prefix { new } else { to_v2(&mut rt.v2.heap, &old_v) };
            reg!(inst.a()) = result;
            Ok(Flow::Continue)
        }
        Op::UpdProp => {
            let obj = reg!(inst.b());
            let code = Arc::clone(&rt.v2.frames[fi].code);
            let key = code.strs[inst.w() as usize].clone();
            let pos = code.pos_for(rt.v2.frames[fi].pc - 1);
            let flags = inst.c();
            let strict = flags & 4 != 0;
            let ic_idx = inst.x() as usize;
            let obj_js = {
                let heap = &rt.v2.heap;
                to_js(heap, obj)
            };
            rt.set_frame_pos(pos);
            let fallback_ic;
            let ic = if let Some(slot) = code.member_ics.get(ic_idx) {
                slot
            } else {
                fallback_ic = MemberIc::new();
                &fallback_ic
            };
            let old = rt.get_member_ic(&obj_js, &key, ic)?;
            let delta = if flags & 2 != 0 { -1.0 } else { 1.0 };
            let (old_v, new_v) = rt.increment(&old, delta)?;
            rt.set_member_ic(&obj_js, &key, new_v.clone(), strict, ic)?;
            let result = if flags & 1 != 0 {
                to_v2(&mut rt.v2.heap, &new_v)
            } else {
                to_v2(&mut rt.v2.heap, &old_v)
            };
            reg!(inst.a()) = result;
            Ok(Flow::Continue)
        }
        Op::UpdElem => {
            let (obj, idx) = (reg!(inst.b()), reg!(inst.c()));
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let flags = inst.d();
            let strict = flags & 4 != 0;
            let (obj_js, idx_js) = {
                let heap = &rt.v2.heap;
                (to_js(heap, obj), to_js(heap, idx))
            };
            rt.set_frame_pos(pos);
            // Convert the key once (mirrors `eval_update_expr`): an
            // object-valued key with an observable `toString` must not be
            // coerced separately for the read and for the write. The read
            // goes through `get_prop` — like the AST update path — so
            // string-index semantics (`s[0]++`) survive the bridge.
            let key = rt.reference_key(&obj_js, idx_js, true)?;
            let old = rt.get_prop(&obj_js, &key)?;
            let delta = if flags & 2 != 0 { -1.0 } else { 1.0 };
            let (old_v, new_v) = rt.increment(&old, delta)?;
            rt.write_property(&obj_js, &key, new_v.clone(), true, strict)?;
            let result = if flags & 1 != 0 {
                to_v2(&mut rt.v2.heap, &new_v)
            } else {
                to_v2(&mut rt.v2.heap, &old_v)
            };
            reg!(inst.a()) = result;
            Ok(Flow::Continue)
        }
        Op::UpdName => {
            let name = rt.v2.frames[fi].code.strs[inst.w() as usize].clone();
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let flags = inst.c();
            let prefix = flags & 1 != 0;
            let strict = flags & 4 != 0;
            let delta = if flags & 2 != 0 { -1.0 } else { 1.0 };
            rt.set_frame_pos(pos);
            let closure = rt.v2.frames[fi].closure;
            let reference = rt.resolve_name_ref(closure, &name)?;
            let old = reference.read(rt, &name, strict)?;
            let (old_v, new_v) = rt.increment(&old, delta)?;
            reference.write(rt, &name, new_v.clone(), strict)?;
            let result = if prefix {
                to_v2(&mut rt.v2.heap, &new_v)
            } else {
                to_v2(&mut rt.v2.heap, &old_v)
            };
            reg!(inst.a()) = result;
            Ok(Flow::Continue)
        }
        Op::NameGet => {
            let name = rt.v2.frames[fi].code.strs[inst.w() as usize].clone();
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let closure = rt.v2.frames[fi].closure;
            rt.set_frame_pos(pos);
            let out = rt.lookup_ident(closure, &name)?;
            reg!(inst.a()) = to_v2(&mut rt.v2.heap, &out);
            Ok(Flow::Continue)
        }
        Op::NameSet => {
            let name = rt.v2.frames[fi].code.strs[inst.w() as usize].clone();
            let value = reg!(inst.b());
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let strict = inst.flag_g();
            let value_js = {
                let heap = &rt.v2.heap;
                to_js(heap, value)
            };
            rt.set_frame_pos(pos);
            let closure = rt.v2.frames[fi].closure;
            let reference = rt.resolve_name_ref(closure, &name)?;
            reference.write(rt, &name, value_js, strict)?;
            let v = reg!(inst.b());
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::NewObj => {
            let id = rt.alloc_plain_obj();
            reg!(inst.a()) = V2Val::object(id.0, false);
            Ok(Flow::Continue)
        }
        Op::Define => {
            let (obj, value) = (reg!(inst.a()), reg!(inst.b()));
            let key = rt.v2.frames[fi].code.strs[inst.w() as usize].clone();
            let Some((idx, dda)) = obj.as_object() else {
                unreachable!("object literal receiver is always an object")
            };
            let value_js = {
                let heap = &rt.v2.heap;
                to_js(heap, value)
            };
            rt.set_prop_raw(ObjId::allocated(idx, dda), &key, value_js);
            Ok(Flow::Continue)
        }
        Op::NewArr => {
            let base = inst.b() as usize;
            let argc = inst.c() as usize;
            debug_assert!(base + argc <= rt.v2.frames[fi].regs.len());
            let items: Vec<JsVal> = {
                let heap = &rt.v2.heap;
                rt.v2.frames[fi].regs[base..base + argc]
                    .iter()
                    .map(|&v| to_js(heap, v))
                    .collect()
            };
            let id = rt.alloc_array(items);
            reg!(inst.a()) = V2Val::object(id.0, false);
            Ok(Flow::Continue)
        }
        Op::This => {
            // Derived constructors park a `DerivedThis` wrapper in `this`
            // until `super()` runs; `resolve_this` maps it to the real
            // instance (or throws the required ReferenceError) on every
            // load, matching the AST path.
            let t = rt.v2.frames[fi].this;
            let raw = {
                let heap = &rt.v2.heap;
                to_js(heap, t)
            };
            let resolved = rt.resolve_this(&raw)?;
            reg!(inst.a()) = to_v2(&mut rt.v2.heap, &resolved);
            Ok(Flow::Continue)
        }
        Op::TdzMark => {
            tdz_mark(&mut rt.v2.frames[fi], inst.a());
            Ok(Flow::Continue)
        }
        Op::TdzClear => {
            tdz_clear(&mut rt.v2.frames[fi], inst.a());
            Ok(Flow::Continue)
        }
        Op::CheckConst => {
            let reg_i = inst.a();
            if rt.v2.frames[fi].code.is_const_reg(reg_i) {
                if rt.v2.frames[fi].code.needs_tdz() && tdz_is_set(&rt.v2.frames[fi], reg_i) {
                    return Err(rt.throw_str(TDZ_ERROR));
                }
                let name = rt.v2.frames[fi]
                    .code
                    .strs
                    .get(inst.w() as usize)
                    .cloned()
                    .unwrap_or_else(|| JsString::from(""));
                return Err(rt.throw_str(format!(
                    "TypeError: Assignment to constant '{}'",
                    name
                )));
            }
            Ok(Flow::Continue)
        }
        Op::NameRef => {
            let name = rt.v2.frames[fi].code.strs[inst.w() as usize].clone();
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let closure = rt.v2.frames[fi].closure;
            rt.set_frame_pos(pos);
            let reference = rt.resolve_name_ref(closure, &name)?;
            rt.v2.frames[fi].refs.push(reference);
            Ok(Flow::Continue)
        }
        Op::NameSetPop => {
            let name = rt.v2.frames[fi].code.strs[inst.w() as usize].clone();
            let value = reg!(inst.b());
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let strict = inst.flag_g();
            let value_js = {
                let heap = &rt.v2.heap;
                to_js(heap, value)
            };
            rt.set_frame_pos(pos);
            // The reference was resolved before the RHS ran: an unresolvable
            // strict assignment throws after evaluating the value, exactly
            // like `eval_assign_expr`.
            let reference = rt.v2.frames[fi]
                .refs
                .pop()
                .expect("NameSetPop without a matching NameRef");
            reference.write(rt, &name, value_js, strict)?;
            let v = reg!(inst.b());
            reg!(inst.a()) = v;
            Ok(Flow::Continue)
        }
        Op::Throw => {
            let v = reg!(inst.a());
            let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
            let val_js = {
                let heap = &rt.v2.heap;
                to_js(heap, v)
            };
            rt.set_frame_pos(pos);
            Err(val_js)
        }
    }
}

/// The call op: v2 → v2 pushes a frame on the flat stack; everything else
/// goes through the runtime bridge (`invoke_simple`).
fn call(
    rt: &mut crate::vm::JsRuntime,
    inst: Inst,
) -> Result<Flow, JsVal> {
    rt.check_budget()?;
    let fi = rt.v2.frames.len() - 1;
    let argc = inst.d() as usize;
    let base = inst.e() as usize;
    let hint_idx = inst.x();
    let callee = rt.v2.frames[fi].regs[inst.b() as usize];
    let receiver = rt.v2.frames[fi].regs[inst.c() as usize];
    let pos = rt.v2.frames[fi].code.pos_for(rt.v2.frames[fi].pc - 1);
    let hint: String = if hint_idx == HINT_EXPR {
        "<expr>".to_string()
    } else {
        rt.v2.frames[fi].code.strs[hint_idx as usize].to_string()
    };
    let Some((idx, dda)) = callee.as_object() else {
        rt.set_frame_pos(pos);
        return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
    };
    let id = ObjId::allocated(idx, dda);
    if !rt.is_callable(id) {
        rt.set_frame_pos(pos);
        return Err(rt.throw_str("TypeError: Value is not a function"));
    }
    // Flat frames replace `invoke` recursion for v2 callees; enforce the
    // same logical depth cap so runaway recursion fails identically.
    let max_depth = ferrum_platform::js_call_depth_cap();
    if rt.v2.frames.len() + rt.call_depth >= max_depth {
        rt.set_frame_pos(pos);
        return Err(rt.throw_str("RangeError: Maximum call stack size exceeded"));
    }
    debug_assert!(base + argc <= rt.v2.frames[fi].regs.len());
    // One conversion feeds both the flat path and the bridge; the argument
    // vector comes from the runtime's pooled storage like quick's calls do.
    let mut args = rt.free_args.pop().unwrap_or_default();
    args.clear();
    {
        let heap = &rt.v2.heap;
        args.extend(rt.v2.frames[fi].regs[base..base + argc].iter().map(|&v| to_js(heap, v)));
    }
    // v2 → v2: push a frame when the callee is compiled (or compiles now)
    // and no dynamic scope intervenes. Clone the AST handle first so the
    // mutable runtime work below cannot alias the heap borrow.
    let user = match &rt.heap[id.0].kind {
        ObjectKind::Function(JsFunction::User { ast, closure, extra })
            if !rt.envs[closure.0].with_active =>
        {
            Some((
                Arc::clone(ast),
                *closure,
                extra.as_ref().and_then(|e| e.lexical_this.clone()),
            ))
        }
        _ => None,
    };
    let mut flat = false;
    if let Some((ast, closure, lexical_this)) = user {
        match compiled(&ast) {
            Ok(code) => {
                flat = true;
                // Switch to the callee's realm BEFORE coercing `this`: a
                // nullish receiver becomes the callee's global object and a
                // primitive is boxed with the callee's intrinsics, exactly
                // like `call_generic` does for the AST path.
                let saved_realm = rt.realms.current;
                let saved_caller = rt.realms.caller;
                let fn_realm = rt.heap[id.0].realm;
                if saved_realm != fn_realm {
                    rt.switch_realm(fn_realm);
                }
                rt.realms.caller = saved_realm;
                let receiver_js = {
                    let heap = &rt.v2.heap;
                    to_js(heap, receiver)
                };
                // `this` coercion for the callee, mirroring `call_generic`.
                let effective_this = if let Some(lexical) = lexical_this {
                    lexical
                } else if !ast.strict && receiver_js.is_nullish() {
                    JsVal::Object(rt.global_obj)
                } else if !ast.strict && !matches!(receiver_js, JsVal::Object(_)) {
                    JsVal::Object(rt.box_primitive(receiver_js.clone()))
                } else {
                    receiver_js
                };
                let mut frame = take_frame(rt);
                setup_frame(
                    rt,
                    &mut frame,
                    code,
                    id,
                    closure,
                    effective_this,
                    &args,
                    saved_realm,
                    saved_caller,
                );
                let origin = ast.source.as_ref().map(|s| std::sync::Arc::clone(&s.origin));
                let start = ast.source.as_ref().map_or(0, |s| s.start);
                // Record the caller's call-site position before installing
                // the mirror: an error inside the callee snapshots this
                // frame's `pos` at that moment.
                rt.set_frame_pos(pos);
                let positioned = origin.is_some();
                rt.active_calls.push(crate::vm::CallFrame {
                    fn_obj: Some(id),
                    label: None,
                    origin,
                    pos: start,
                    is_constructor: false,
                    positioned,
                });
                rt.v2.frames.push(frame);
            }
            Err(reason) => {
                rt.v2.rejects[reason as usize].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if flat {
        rt.v2.flat_calls.fetch_add(1, Ordering::Relaxed);
        // The pooled args vector is handed to the callee's registers; the
        // copy is done, recycle the buffer.
        rt.recycle_args(args);
        return Ok(Flow::Continue);
    }
    // Bridge call: identical to the AST path. `invoke_simple` is the
    // lower-cost dispatcher but is contracted for at most 8 arguments;
    // larger lists go through the general `call_function`.
    rt.v2.bridge_calls.fetch_add(1, Ordering::Relaxed);
    let receiver_js = {
        let heap = &rt.v2.heap;
        to_js(heap, receiver)
    };
    rt.set_frame_pos(pos);
    let out = if args.len() <= 8 {
        rt.invoke_simple(id, receiver_js, &args, pos)
    } else {
        rt.call_function(id, receiver_js, &args)
    };
    rt.recycle_args(args);
    match out {
        Ok(v) => {
            let fv = to_v2(&mut rt.v2.heap, &v);
            rt.v2.frames[fi].regs[inst.a() as usize] = fv;
            Ok(Flow::Continue)
        }
        Err(e) => Err(e),
    }
}
