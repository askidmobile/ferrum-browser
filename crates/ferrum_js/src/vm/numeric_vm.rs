//! Platform-neutral numeric loop bytecode VM entry point and portable
//! reference interpreter.
//!
//! Architecture-specific static machine backends and `#[repr(C)]` ABI types
//! (`BcInst`, `SeqDesc`, `DeferredStore`, `VmHelpers`, `VmExecCtx`) live in
//! [`ferrum_platform::js_vm`]. This module supplies the JS arithmetic/storage
//! helper table ([`JS_VM_HELPERS`]), the portable Rust reference interpreter
//! ([`exec_bytecode_portable`]), and the neutral dispatcher ([`exec_bytecode`]).
//!
//! Every opcode matches IEEE-754 `f64`, ECMAScript `ToInt32`/`ToUint32`,
//! `NaN`/`-0.0`, `SeqDesc::defined`, and bounds/deopt semantics identically
//! between native backends and [`exec_bytecode_portable`].

pub use ferrum_platform::js_vm::*;

/// Slow-path helpers injected across the `ferrum_platform::js_vm` ABI boundary
/// via `VmHelpers` (panic-free, target C ABI).
extern "C" fn js_vm_fmod(a: f64, b: f64) -> f64 {
    a % b
}

extern "C" fn js_vm_pow(a: f64, b: f64) -> f64 {
    crate::vm::bigints::numeric(crate::ast::JsBinOp::Pow, a, b)
}

unsafe extern "C" fn js_vm_store_slow(seq: *const SeqDesc, idx: usize, val: f64) {
    // SAFETY: `seq` points to a validated `SeqDesc` and `idx < seq.len` was
    // checked by `OP_CHECK_INDEX`.
    unsafe {
        let s = &*seq;
        store_seq_elem(s, idx, val);
    }
}

/// Typed slow-path helper table passed to `ferrum_platform::js_vm`.
pub static JS_VM_HELPERS: VmHelpers = VmHelpers {
    fmod: js_vm_fmod,
    pow: js_vm_pow,
    store_slow: js_vm_store_slow,
};

#[cfg(test)]
std::thread_local! {
    /// Test switch allowing end-to-end tests (e.g. `numeric_fn`) to force the
    /// portable reference interpreter for `exec_bytecode`.
    static FORCE_PORTABLE_EXEC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_force_portable(on: bool) -> bool {
    FORCE_PORTABLE_EXEC.with(|cell| cell.replace(on))
}

#[inline]
unsafe fn store_seq_elem(s: &SeqDesc, idx: usize, val: f64) {
    // SAFETY: Caller guarantees `idx < s.len` and `s.ptr` is writable for `s.kind`.
    unsafe {
        match s.kind {
            SEQ_F64 => {
                s.ptr.cast::<f64>().add(idx).write_unaligned(val);
                if s.defined != 0 {
                    let slot = (s.defined as *mut u8).add(idx >> 3);
                    *slot |= 1u8 << (idx & 7);
                }
            }
            SEQ_U8 => {
                let b = crate::value::JsVal::Number(val).to_i32() as u8;
                s.ptr.add(idx).write(b);
            }
            SEQ_I8 => {
                let b = crate::value::JsVal::Number(val).to_i32() as i8 as u8;
                s.ptr.add(idx).write(b);
            }
            SEQ_U8_CLAMPED => {
                let b = if val.is_nan() || val <= 0.0 {
                    0u8
                } else if val >= 255.0 {
                    255u8
                } else {
                    val.round_ties_even() as u8
                };
                s.ptr.add(idx).write(b);
            }
            SEQ_U16 => {
                let w = crate::value::JsVal::Number(val).to_i32() as u16;
                s.ptr.cast::<u16>().add(idx).write_unaligned(w);
            }
            SEQ_I16 => {
                let w = crate::value::JsVal::Number(val).to_i32() as i16;
                s.ptr.cast::<i16>().add(idx).write_unaligned(w);
            }
            SEQ_U32 => {
                let d = crate::value::JsVal::Number(val).to_u32();
                s.ptr.cast::<u32>().add(idx).write_unaligned(d);
            }
            SEQ_I32 => {
                let d = crate::value::JsVal::Number(val).to_i32();
                s.ptr.cast::<i32>().add(idx).write_unaligned(d);
            }
            SEQ_F32 => {
                s.ptr.cast::<f32>().add(idx).write_unaligned(val as f32);
            }
            _ => {}
        }
    }
}

#[inline]
unsafe fn seq_f64_is_defined(s: &SeqDesc, idx: usize) -> bool {
    if s.defined == 0 {
        return true;
    }
    // SAFETY: Caller guarantees `idx < s.len` and `s.defined` points to at least
    // `s.len.div_ceil(8)` readable bytes when non-zero.
    let byte = unsafe { *(s.defined as *const u8).add(idx >> 3) };
    (byte & (1u8 << (idx & 7))) != 0
}

#[inline]
unsafe fn load_seq_elem(s: &SeqDesc, idx: usize) -> Option<f64> {
    // SAFETY: Caller guarantees `idx < s.len` and `s.ptr` is readable for `s.kind`.
    unsafe {
        match s.kind {
            SEQ_F64 => {
                if !seq_f64_is_defined(s, idx) {
                    return None;
                }
                Some(s.ptr.cast::<f64>().add(idx).read_unaligned())
            }
            SEQ_U8 | SEQ_U8_CLAMPED => Some(s.ptr.add(idx).read() as f64),
            SEQ_I8 => Some(s.ptr.add(idx).read() as i8 as f64),
            SEQ_U16 => Some(s.ptr.cast::<u16>().add(idx).read_unaligned() as f64),
            SEQ_I16 => Some(s.ptr.cast::<i16>().add(idx).read_unaligned() as f64),
            SEQ_U32 => Some(s.ptr.cast::<u32>().add(idx).read_unaligned() as f64),
            SEQ_I32 => Some(s.ptr.cast::<i32>().add(idx).read_unaligned() as f64),
            SEQ_F32 => Some(s.ptr.cast::<f32>().add(idx).read_unaligned() as f64),
            _ => None,
        }
    }
}

#[inline]
fn js_truth(v: f64) -> bool {
    v != 0.0 && !v.is_nan()
}

#[inline]
fn fast_to_i32(v: f64) -> Option<i32> {
    // Mirrors `cvttsd2si rax, xmm0` + `0x8000_0000_0000_0000` sentinel check.
    if !v.is_finite() || v < -9223372036854774784.0 || v >= 9223372036854775808.0 {
        return None;
    }
    let i = v as i64;
    if i == i64::MIN {
        return None;
    }
    Some(i as i32)
}

#[inline]
fn check_index(v: f64, len: usize) -> Option<usize> {
    if !v.is_finite() || v < 0.0 || v >= 9223372036854775808.0 {
        return None;
    }
    let i = v as i64;
    if i < 0 || (i as f64) != v {
        return None;
    }
    let u = i as usize;
    (u < len).then_some(u)
}

/// Portable reference bytecode interpreter (100% identical semantics to
/// native backends in `ferrum_platform::js_vm`; used on targets without a
/// verified native backend, under `portable-kernels`, and in equivalence tests).
///
/// # Safety
/// - All pointers in `ctx` (`code`, `regs`, `seqs`, `consts`, `stores`) and
///   jump targets / register indices (`< 128`) must be valid as produced by the compiler.
pub unsafe fn exec_bytecode_portable(ctx: &mut VmExecCtx) {
    let mut pc = ctx.resume_pc as usize;
    let mut budget = ctx.budget_iters;
    let mut regs_off = ctx.frame_depth as usize * REGISTERS;
    let regs_ptr = ctx.regs;
    // SAFETY: Caller validates bytecode registers, constants, jump targets, and sequence pointers.
    unsafe {
        loop {
            let regs = std::slice::from_raw_parts_mut(regs_ptr.add(regs_off), REGISTERS);
            let inst = *ctx.code.add(pc);
            let dst = inst.dst as usize;
            let a = inst.a as usize;
            let b = inst.b as usize;
            match inst.op {
                OP_DONE => {
                    ctx.exit_status = EXIT_FINISHED;
                    break;
                }
                OP_LOAD_CONST => regs[dst] = *ctx.consts.add(inst.imm as usize),
                OP_MOVE => regs[dst] = regs[a],
                OP_ADD => regs[dst] = regs[a] + regs[b],
                OP_SUB => regs[dst] = regs[a] - regs[b],
                OP_MUL => regs[dst] = regs[a] * regs[b],
                OP_DIV => regs[dst] = regs[a] / regs[b],
                OP_REM => regs[dst] = regs[a] % regs[b],
                OP_POW => {
                    regs[dst] =
                        crate::vm::bigints::numeric(crate::ast::JsBinOp::Pow, regs[a], regs[b]);
                }
                OP_BIT_AND => {
                    let (Some(x), Some(y)) = (fast_to_i32(regs[a]), fast_to_i32(regs[b])) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = (x & y) as f64;
                }
                OP_BIT_OR => {
                    let (Some(x), Some(y)) = (fast_to_i32(regs[a]), fast_to_i32(regs[b])) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = (x | y) as f64;
                }
                OP_BIT_XOR => {
                    let (Some(x), Some(y)) = (fast_to_i32(regs[a]), fast_to_i32(regs[b])) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = (x ^ y) as f64;
                }
                OP_SHL => {
                    let (Some(x), Some(y)) = (fast_to_i32(regs[a]), fast_to_i32(regs[b])) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = x.wrapping_shl(y as u32) as f64;
                }
                OP_SHR => {
                    let (Some(x), Some(y)) = (fast_to_i32(regs[a]), fast_to_i32(regs[b])) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = x.wrapping_shr(y as u32) as f64;
                }
                OP_USHR => {
                    let (Some(x), Some(y)) = (fast_to_i32(regs[a]), fast_to_i32(regs[b])) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = (x as u32).wrapping_shr(y as u32) as f64;
                }
                OP_NEG => regs[dst] = -regs[a],
                OP_BIT_NOT => {
                    let Some(x) = fast_to_i32(regs[a]) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = (!x) as f64;
                }
                OP_NOT => regs[dst] = f64::from(!js_truth(regs[a])),
                OP_INC => regs[dst] = regs[a] + 1.0,
                OP_DEC => regs[dst] = regs[a] - 1.0,
                OP_LT => regs[dst] = f64::from(regs[a] < regs[b]),
                OP_LE => regs[dst] = f64::from(regs[a] <= regs[b]),
                OP_GT => regs[dst] = f64::from(regs[a] > regs[b]),
                OP_GE => regs[dst] = f64::from(regs[a] >= regs[b]),
                OP_EQ => regs[dst] = f64::from(regs[a] == regs[b]),
                OP_NE => regs[dst] = f64::from(regs[a] != regs[b]),
                OP_JUMP => {
                    pc = inst.imm as usize;
                    continue;
                }
                OP_JUMP_IF_FALSE => {
                    if !js_truth(regs[a]) {
                        pc = inst.imm as usize;
                        continue;
                    }
                }
                OP_SIDE_EXIT => {
                    if js_truth(regs[a]) {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                }
                OP_TEST_EXIT => {
                    if !js_truth(regs[a]) {
                        ctx.exit_status = EXIT_FINISHED;
                        break;
                    }
                }
                OP_CHECK_INDEX => {
                    let s = &*ctx.seqs.add(a);
                    if check_index(regs[b], s.len).is_none() {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                }
                OP_LOAD_SEQ => {
                    let s = &*ctx.seqs.add(a);
                    let Some(idx) = check_index(regs[b], s.len) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    let Some(val) = load_seq_elem(s, idx) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = val;
                }
                OP_FORWARD_F64 => {
                    let s = &*ctx.seqs.add(a);
                    let at = regs[b];
                    let Some(idx) = check_index(at, s.len) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    let mask = inst.imm as u32;
                    let mut hit = None;
                    for j in (0..ctx.store_count as usize).rev() {
                        if j < 32 && (mask & (1u32 << j)) != 0 {
                            let st = &*ctx.stores.add(j);
                            if regs[st.idx_reg as usize] == at {
                                hit = Some(regs[st.val_reg as usize]);
                                break;
                            }
                        }
                    }
                    regs[dst] = if let Some(val) = hit {
                        val
                    } else {
                        if !seq_f64_is_defined(s, idx) {
                            ctx.exit_status = EXIT_DEOPT;
                            break;
                        }
                        s.ptr.cast::<f64>().add(idx).read_unaligned()
                    };
                }
                OP_COMMIT_STORES => {
                    for j in 0..ctx.store_count as usize {
                        let st = &*ctx.stores.add(j);
                        let s = &*ctx.seqs.add(st.seq as usize);
                        let idx = regs[st.idx_reg as usize] as usize;
                        store_seq_elem(s, idx, regs[st.val_reg as usize]);
                    }
                }
                OP_BACKEDGE => {
                    ctx.iters_done += 1;
                    budget -= 1;
                    if budget == 0 {
                        ctx.exit_status = EXIT_BUDGET;
                        break;
                    }
                    pc = inst.imm as usize;
                    continue;
                }
                OP_LOOP_END_LT | OP_LOOP_END_LE => {
                    let next = regs[dst] + regs[a];
                    regs[dst] = next;
                    ctx.iters_done += 1;
                    budget -= 1;
                    if budget == 0 {
                        ctx.exit_status = EXIT_BUDGET;
                        break;
                    }
                    let limit = regs[b];
                    let cont = if inst.op == OP_LOOP_END_LT {
                        next < limit
                    } else {
                        next <= limit
                    };
                    if cont {
                        pc = inst.imm as usize;
                        continue;
                    }
                    ctx.exit_status = EXIT_FINISHED;
                    break;
                }
                OP_CHECK_LOAD_SEQ => {
                    let guard = &*ctx.seqs.add(inst.imm as usize);
                    if check_index(regs[b], guard.len).is_none() {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                    let s = &*ctx.seqs.add(a);
                    let Some(idx) = check_index(regs[b], s.len) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    let Some(val) = load_seq_elem(s, idx) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = val;
                }
                OP_BIT_AND_IMM => {
                    let Some(x) = fast_to_i32(regs[a]) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    regs[dst] = (x & inst.imm) as f64;
                }
                OP_ADD_ADD => {
                    let c = inst.imm as usize;
                    if c >= REGISTERS {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                    let t = regs[b] + regs[c];
                    regs[dst] = regs[a] + t;
                }
                OP_ADD_AND_IMM => {
                    let Some(x) = fast_to_i32(regs[b]) else {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    };
                    let t = (x & inst.imm) as f64;
                    regs[dst] = regs[a] + t;
                }
                OP_RETURN => {
                    ctx.completion_val = regs[a];
                    ctx.exit_status = EXIT_RETURN;
                    ctx.resume_pc = pc as u32;
                    ctx.budget_left = budget;
                    return;
                }
                OP_CALL => {
                    if inst.imm != 0 {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                    let depth = ctx.frame_depth as usize;
                    if depth >= ctx.frame_limit as usize || ctx.frames.is_null() {
                        ctx.exit_status = EXIT_STACK_OVERFLOW;
                        break;
                    }
                    let cost = ctx.call_cost as u64;
                    if budget < cost {
                        ctx.exit_status = EXIT_BUDGET;
                        break;
                    }
                    let argc = inst.b as usize;
                    let arg_base = inst.a as usize;
                    if arg_base + argc > REGISTERS || inst.dst as usize >= REGISTERS {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                    budget -= cost;
                    let frame = &mut *ctx.frames.add(depth);
                    frame.return_pc = (pc + 1) as u32;
                    frame.dst = inst.dst as u32;
                    frame.callee = 0;
                    frame._pad = 0;
                    for i in 0..argc {
                        let value = regs[arg_base + i];
                        *regs_ptr.add(regs_off + REGISTERS + i) = value;
                    }
                    ctx.frame_depth = (depth + 1) as u32;
                    regs_off += REGISTERS;
                    pc = 0;
                    continue;
                }
                OP_RET => {
                    if a >= REGISTERS {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                    let value = regs[a];
                    if ctx.frame_depth == 0 {
                        ctx.completion_val = value;
                        ctx.exit_status = EXIT_RETURN;
                        ctx.resume_pc = pc as u32;
                        ctx.budget_left = budget;
                        return;
                    }
                    let depth = (ctx.frame_depth - 1) as usize;
                    let frame = &*ctx.frames.add(depth);
                    let dst = frame.dst as usize;
                    let return_pc = frame.return_pc as usize;
                    if dst >= REGISTERS {
                        ctx.exit_status = EXIT_DEOPT;
                        break;
                    }
                    ctx.frame_depth = depth as u32;
                    regs_off -= REGISTERS;
                    *regs_ptr.add(regs_off + dst) = value;
                    pc = return_pc;
                    continue;
                }
                _ => {
                    ctx.exit_status = EXIT_DEOPT;
                    break;
                }
            }
            pc += 1;
        }
        ctx.resume_pc = pc as u32;
        ctx.budget_left = budget;
        if ctx.completion_reg >= 0 && ctx.exit_status != EXIT_RETURN {
            ctx.completion_val = *regs_ptr.add(regs_off + ctx.completion_reg as usize);
        }
    }
}

/// Returns `true` when [`exec_bytecode`] dispatches to the native machine VM
/// backend in `ferrum_platform::js_vm` rather than [`exec_bytecode_portable`].
#[inline]
pub const fn uses_native_vm() -> bool {
    ferrum_platform::js_vm::has_native_x64_vm() && !cfg!(feature = "portable-kernels")
}

/// Executes compiled bytecode using the native direct-threaded VM in
/// `ferrum_platform::js_vm` when enabled, or [`exec_bytecode_portable`]
/// otherwise.
///
/// # Safety
/// Same invariants as [`exec_bytecode_portable`].
#[inline]
pub unsafe fn exec_bytecode(ctx: &mut VmExecCtx) {
    if ctx.helpers.is_null() {
        ctx.helpers = &JS_VM_HELPERS;
    }
    #[cfg(test)]
    let force_portable = FORCE_PORTABLE_EXEC.with(|cell| cell.get());
    #[cfg(not(test))]
    let force_portable = false;
    if uses_native_vm() && !force_portable {
        // SAFETY: Validated `VmExecCtx` with non-null `helpers`.
        if unsafe { ferrum_platform::js_vm::try_exec_native(ctx) } {
            return;
        }
    }
    // SAFETY: Validated `VmExecCtx`.
    unsafe { exec_bytecode_portable(ctx) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAS_NATIVE_X64_VM: bool = uses_native_vm();

    #[derive(Clone, Debug)]
    struct SeqInit {
        bytes: Vec<u8>,
        len: usize,
        kind: u32,
        defined: Option<Vec<u8>>,
    }

    impl SeqInit {
        fn elem_width(kind: u32) -> usize {
            match kind {
                SEQ_F64 => 8,
                SEQ_U8 | SEQ_I8 | SEQ_U8_CLAMPED => 1,
                SEQ_U16 | SEQ_I16 => 2,
                SEQ_U32 | SEQ_I32 | SEQ_F32 => 4,
                _ => 1,
            }
        }

        fn f64_slice(vals: &[f64], defined: Option<Vec<u8>>) -> Self {
            if let Some(ref bits) = defined {
                assert!(
                    bits.len() >= vals.len().div_ceil(8),
                    "defined bitmap too small for {} elements",
                    vals.len()
                );
            }
            let mut bytes = Vec::with_capacity(vals.len() * 8);
            for &v in vals {
                bytes.extend_from_slice(&v.to_ne_bytes());
            }
            Self {
                bytes,
                len: vals.len(),
                kind: SEQ_F64,
                defined,
            }
        }

        fn typed_zeros(kind: u32, len: usize) -> Self {
            Self {
                bytes: vec![0u8; len * Self::elem_width(kind)],
                len,
                kind,
                defined: None,
            }
        }

        fn typed_bytes(kind: u32, len: usize, bytes: Vec<u8>) -> Self {
            assert_eq!(bytes.len(), len * Self::elem_width(kind));
            Self {
                bytes,
                len,
                kind,
                defined: None,
            }
        }

        fn f64_values(bytes: &[u8]) -> Vec<f64> {
            assert_eq!(bytes.len() % 8, 0);
            bytes
                .chunks_exact(8)
                .map(|c| f64::from_ne_bytes(c.try_into().unwrap()))
                .collect()
        }
    }

    #[derive(Clone, Debug)]
    struct ExecOutcome {
        exit_status: u32,
        iters_done: u64,
        completion_val: f64,
        regs: [f64; REGISTERS],
        seqs_bytes: Vec<Vec<u8>>,
        seqs_defined: Vec<Option<Vec<u8>>>,
    }

    #[allow(clippy::too_many_arguments)]
    fn run_single_with_completion(
        exec_fn: unsafe fn(&mut VmExecCtx),
        code: &[BcInst],
        consts: &[f64],
        init_regs: &[f64],
        seqs_init: &[SeqInit],
        stores: &[DeferredStore],
        budget: u64,
        completion_reg: i32,
        init_completion_val: f64,
    ) -> ExecOutcome {
        let mut regs = [0.0f64; REGISTERS];
        regs[..init_regs.len()].copy_from_slice(init_regs);

        let mut seq_buffers: Vec<Vec<u8>> = seqs_init.iter().map(|s| s.bytes.clone()).collect();
        let mut seq_bitmaps: Vec<Option<Vec<u8>>> =
            seqs_init.iter().map(|s| s.defined.clone()).collect();

        let seq_descs: Vec<SeqDesc> = seqs_init
            .iter()
            .enumerate()
            .map(|(i, s)| SeqDesc {
                ptr: seq_buffers[i].as_mut_ptr(),
                len: s.len,
                kind: s.kind,
                _pad: 0,
                defined: match &mut seq_bitmaps[i] {
                    Some(bits) => bits.as_mut_ptr() as usize,
                    None => 0,
                },
            })
            .collect();

        let mut ctx = VmExecCtx {
            code: code.as_ptr(),
            regs: regs.as_mut_ptr(),
            seqs: if seq_descs.is_empty() {
                std::ptr::null()
            } else {
                seq_descs.as_ptr()
            },
            consts: if consts.is_empty() {
                std::ptr::null()
            } else {
                consts.as_ptr()
            },
            stores: if stores.is_empty() {
                std::ptr::null()
            } else {
                stores.as_ptr()
            },
            store_count: stores.len() as u32,
            exit_status: 99,
            budget_iters: budget,
            iters_done: 0,
            completion_val: init_completion_val,
            completion_reg,
            _pad: 0,
            helpers: &JS_VM_HELPERS,
            frames: std::ptr::null_mut(),
            frame_limit: 0,
            frame_depth: 0,
            resume_pc: 0,
            call_cost: 0,
            budget_left: 0,
        };

        // SAFETY: Test harness allocates independent buffers, bitmaps, and registers
        // matching all invariants of `VmExecCtx`.
        unsafe { exec_fn(&mut ctx) };

        ExecOutcome {
            exit_status: ctx.exit_status,
            iters_done: ctx.iters_done,
            completion_val: ctx.completion_val,
            regs,
            seqs_bytes: seq_buffers,
            seqs_defined: seq_bitmaps,
        }
    }

    fn assert_outcomes_match(label: &str, a: &ExecOutcome, b: &ExecOutcome) {
        assert_eq!(a.exit_status, b.exit_status, "{label}: exit_status mismatch");
        assert_eq!(a.iters_done, b.iters_done, "{label}: iters_done mismatch");
        assert_eq!(
            a.completion_val.to_bits(),
            b.completion_val.to_bits(),
            "{label}: completion_val mismatch: primary={} portable={}",
            a.completion_val,
            b.completion_val
        );
        for i in 0..REGISTERS {
            assert_eq!(
                a.regs[i].to_bits(),
                b.regs[i].to_bits(),
                "{label}: register {i} bit mismatch: primary={} ({:#018x}) portable={} ({:#018x})",
                a.regs[i],
                a.regs[i].to_bits(),
                b.regs[i],
                b.regs[i].to_bits()
            );
        }
        assert_eq!(a.seqs_bytes.len(), b.seqs_bytes.len(), "{label}: seq count mismatch");
        for (i, (ba, bb)) in a.seqs_bytes.iter().zip(&b.seqs_bytes).enumerate() {
            assert_eq!(ba, bb, "{label}: seq[{i}] memory bytes mismatch");
        }
        assert_eq!(
            a.seqs_defined, b.seqs_defined,
            "{label}: seq defined bitmaps mismatch"
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn run_both_full(
        label: &str,
        code: &[BcInst],
        consts: &[f64],
        init_regs: &[f64],
        seqs_init: &[SeqInit],
        stores: &[DeferredStore],
        budget: u64,
        completion_reg: i32,
        init_completion_val: f64,
    ) -> ExecOutcome {
        let portable = run_single_with_completion(
            exec_bytecode_portable,
            code,
            consts,
            init_regs,
            seqs_init,
            stores,
            budget,
            completion_reg,
            init_completion_val,
        );
        if HAS_NATIVE_X64_VM {
            let native = run_single_with_completion(
                exec_bytecode,
                code,
                consts,
                init_regs,
                seqs_init,
                stores,
                budget,
                completion_reg,
                init_completion_val,
            );
            assert_outcomes_match(label, &native, &portable);
            native
        } else {
            static NOTE_SKIPPED: std::sync::Once = std::sync::Once::new();
            NOTE_SKIPPED.call_once(|| {
                eprintln!(
                    "[vm::numeric_vm] note: native x64 VM unavailable on this target; \
                     machine comparison skipped (running portable assertions only)"
                );
            });
            portable
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_both_with_state(
        label: &str,
        code: &[BcInst],
        consts: &[f64],
        init_regs: &[f64],
        seqs_init: &[SeqInit],
        stores: &[DeferredStore],
        budget: u64,
        completion_reg: i32,
    ) -> ExecOutcome {
        run_both_full(
            label,
            code,
            consts,
            init_regs,
            seqs_init,
            stores,
            budget,
            completion_reg,
            0.0,
        )
    }

    fn run_both(
        code: &[BcInst],
        consts: &[f64],
        init_regs: &[f64],
        budget: u64,
        completion_reg: i32,
    ) -> (u32, u64, f64, [f64; REGISTERS]) {
        let out = run_both_with_state(
            "run_both",
            code,
            consts,
            init_regs,
            &[],
            &[],
            budget,
            completion_reg,
        );
        (out.exit_status, out.iters_done, out.completion_val, out.regs)
    }

    #[test]
    fn defined_bitmap_load_seq_respects_present_missing_boundaries_and_null_bitmap() {
        // §4.5 table: 9-elem f64 snapshot of zeros, bitmap [0xFF, 0x00], budget=1, completion_reg=-1
        let load_code = [
            BcInst::new(OP_LOAD_SEQ, 1, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];

        // Indices 0 and 7 have bit set -> genuine 0.0 read succeeds, EXIT_BUDGET, 1 iter.
        for idx in [0.0f64, 7.0f64] {
            let seqs = [SeqInit::f64_slice(&[0.0; 9], Some(vec![0xFF, 0x00]))];
            let out = run_both_with_state(
                &format!("load_seq present idx={idx}"),
                &load_code,
                &[],
                &[idx, 99.0],
                &seqs,
                &[],
                1,
                -1,
            );
            assert_eq!(out.exit_status, EXIT_BUDGET);
            assert_eq!(out.iters_done, 1);
            assert_eq!(out.regs[1].to_bits(), 0.0f64.to_bits());
            assert_eq!(out.seqs_defined[0].as_deref(), Some(&[0xFFu8, 0x00u8][..]));
        }

        // Index 8 has bit 0 -> must EXIT_DEOPT with 0 iterations without writing dst.
        let seqs_missing = [SeqInit::f64_slice(&[0.0; 9], Some(vec![0xFF, 0x00]))];
        let out_missing = run_both_with_state(
            "load_seq missing idx=8",
            &load_code,
            &[],
            &[8.0, 99.0],
            &seqs_missing,
            &[],
            1,
            -1,
        );
        assert_eq!(out_missing.exit_status, EXIT_DEOPT);
        assert_eq!(out_missing.iters_done, 0);
        assert_eq!(out_missing.regs[1], 99.0);
        assert_eq!(
            out_missing.seqs_defined[0].as_deref(),
            Some(&[0xFFu8, 0x00u8][..])
        );

        // Multi-byte array (25 elems): check last index (24) both unset and set, plus neighbor bytes.
        let seqs_last_unset = [SeqInit::f64_slice(&[0.0; 25], Some(vec![0xFF, 0xFF, 0xFF, 0x00]))];
        let out_last_unset = run_both_with_state(
            "load_seq last idx=24 unset",
            &load_code,
            &[],
            &[24.0, -7.0],
            &seqs_last_unset,
            &[],
            1,
            -1,
        );
        assert_eq!(out_last_unset.exit_status, EXIT_DEOPT);
        assert_eq!(out_last_unset.iters_done, 0);

        let seqs_last_set = [SeqInit::f64_slice(&[0.0; 25], Some(vec![0x00, 0x00, 0x00, 0x01]))];
        let out_last_set = run_both_with_state(
            "load_seq last idx=24 set",
            &load_code,
            &[],
            &[24.0, -7.0],
            &seqs_last_set,
            &[],
            1,
            -1,
        );
        assert_eq!(out_last_set.exit_status, EXIT_BUDGET);
        assert_eq!(out_last_set.iters_done, 1);
        assert_eq!(out_last_set.regs[1].to_bits(), 0.0f64.to_bits());

        // defined == 0 (null bitmap): all elements numeric, index 8 reads 0.0 cleanly.
        let seqs_null = [SeqInit::f64_slice(&[0.0; 9], None)];
        let out_null = run_both_with_state(
            "load_seq defined==0 idx=8",
            &load_code,
            &[],
            &[8.0, 99.0],
            &seqs_null,
            &[],
            1,
            -1,
        );
        assert_eq!(out_null.exit_status, EXIT_BUDGET);
        assert_eq!(out_null.iters_done, 1);
        assert_eq!(out_null.regs[1].to_bits(), 0.0f64.to_bits());
        assert_eq!(out_null.seqs_defined[0], None);
    }

    #[test]
    fn defined_bitmap_forward_miss_deopts_before_committing_deferred_store() {
        // §4.5 table: defer store 42 at idx 7, then OP_FORWARD_F64 miss at idx 8 (mask 1).
        // Must EXIT_DEOPT with 0 iters and leave idx 7 and bitmap completely unchanged.
        let code = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),    // check seq[0] at r0 (=7)
            BcInst::new(OP_FORWARD_F64, 3, 0, 2, 1),    // forward seq[0] at r2 (=8), mask=1 -> miss
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let stores = [DeferredStore {
            seq: 0,
            idx_reg: 0,
            val_reg: 1,
            _pad: 0,
        }];
        let seqs = [SeqInit::f64_slice(&[0.0; 9], Some(vec![0xFF, 0x00]))];
        // r0 = 7 (store idx), r1 = 42 (store val), r2 = 8 (read idx), r3 = -1 (sentinel)
        let out = run_both_with_state(
            "forward miss on idx=8 after deferred store at idx=7",
            &code,
            &[],
            &[7.0, 42.0, 8.0, -1.0],
            &seqs,
            &stores,
            1,
            -1,
        );
        assert_eq!(out.exit_status, EXIT_DEOPT);
        assert_eq!(out.iters_done, 0);
        assert_eq!(out.regs[3], -1.0);
        assert_eq!(SeqInit::f64_values(&out.seqs_bytes[0]), vec![0.0; 9]);
        assert_eq!(out.seqs_defined[0].as_deref(), Some(&[0xFFu8, 0x00u8][..]));
    }

    #[test]
    fn defined_bitmap_commit_sets_bit_with_and_without_forward_hit_and_allows_subsequent_read() {
        // Case A: store 42 at idx 8 WITHOUT OP_FORWARD_F64, then read idx 8 on next execution.
        let store_only = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let stores = [DeferredStore {
            seq: 0,
            idx_reg: 0,
            val_reg: 1,
            _pad: 0,
        }];
        let seqs = [SeqInit::f64_slice(&[0.0; 9], Some(vec![0xFF, 0x00]))];
        let out_a = run_both_with_state(
            "commit store at idx=8 without forward",
            &store_only,
            &[],
            &[8.0, 42.0],
            &seqs,
            &stores,
            1,
            -1,
        );
        assert_eq!(out_a.exit_status, EXIT_BUDGET);
        assert_eq!(out_a.iters_done, 1);
        let vals_a = SeqInit::f64_values(&out_a.seqs_bytes[0]);
        assert_eq!(vals_a[8], 42.0);
        assert_eq!(out_a.seqs_defined[0].as_deref(), Some(&[0xFFu8, 0x01u8][..]));

        // Subsequent OP_LOAD_SEQ on idx 8 using committed snapshot + bitmap must succeed and read 42.
        let load_code = [
            BcInst::new(OP_LOAD_SEQ, 2, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let after_a = [SeqInit::f64_slice(&vals_a, out_a.seqs_defined[0].clone())];
        let read_a = run_both_with_state(
            "load_seq idx=8 after commit",
            &load_code,
            &[],
            &[8.0, 0.0, -1.0],
            &after_a,
            &[],
            1,
            -1,
        );
        assert_eq!(read_a.exit_status, EXIT_BUDGET);
        assert_eq!(read_a.iters_done, 1);
        assert_eq!(read_a.regs[2], 42.0);

        // Case B: store 42 at idx 8 WITH OP_FORWARD_F64 hit (mask 1), then commit.
        let store_and_fwd = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_FORWARD_F64, 2, 0, 0, 1),
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let out_b = run_both_with_state(
            "commit store at idx=8 with forward hit",
            &store_and_fwd,
            &[],
            &[8.0, 42.0, -1.0],
            &seqs,
            &stores,
            1,
            -1,
        );
        assert_eq!(out_b.exit_status, EXIT_BUDGET);
        assert_eq!(out_b.iters_done, 1);
        assert_eq!(out_b.regs[2], 42.0);
        assert_eq!(SeqInit::f64_values(&out_b.seqs_bytes[0])[8], 42.0);
        assert_eq!(out_b.seqs_defined[0].as_deref(), Some(&[0xFFu8, 0x01u8][..]));

        // Case C: OP_FORWARD_F64 hit on originally undefined idx 8 followed by true SIDE_EXIT before commit.
        let fwd_then_side_exit = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_FORWARD_F64, 2, 0, 0, 1), // hits -> r2 = 42
            BcInst::new(OP_SIDE_EXIT, 0, 3, 0, 0),   // r3 = 1 -> deopt before commit
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let out_c = run_both_with_state(
            "forward hit on idx=8 then side_exit before commit",
            &fwd_then_side_exit,
            &[],
            &[8.0, 42.0, -1.0, 1.0],
            &seqs,
            &stores,
            1,
            -1,
        );
        assert_eq!(out_c.exit_status, EXIT_DEOPT);
        assert_eq!(out_c.iters_done, 0);
        assert_eq!(out_c.regs[2], 42.0);
        assert_eq!(SeqInit::f64_values(&out_c.seqs_bytes[0]), vec![0.0; 9]);
        assert_eq!(out_c.seqs_defined[0].as_deref(), Some(&[0xFFu8, 0x00u8][..]));

        // Case D: Multiple deferred stores to the same undefined index (last store wins)
        // plus checking every bit 0..=7 of modified byte 1 without disturbing neighbor bytes 0 and 2.
        let multi_code = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_FORWARD_F64, 3, 0, 0, 0b01), // sees first store (11)
            BcInst::new(OP_FORWARD_F64, 4, 0, 0, 0b11), // sees second store (42)
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let multi_stores = [
            DeferredStore {
                seq: 0,
                idx_reg: 0,
                val_reg: 1,
                _pad: 0,
            },
            DeferredStore {
                seq: 0,
                idx_reg: 0,
                val_reg: 2,
                _pad: 0,
            },
        ];
        for bit in 0usize..8 {
            let idx = 8 + bit;
            let seqs_24 = [SeqInit::f64_slice(&[0.0; 24], Some(vec![0xA5, 0x00, 0x5A]))];
            let out_d = run_both_with_state(
                &format!("multi deferred store bit={bit} idx={idx}"),
                &multi_code,
                &[],
                &[idx as f64, 11.0, 42.0, -1.0, -1.0],
                &seqs_24,
                &multi_stores,
                1,
                -1,
            );
            assert_eq!(out_d.exit_status, EXIT_BUDGET);
            assert_eq!(out_d.iters_done, 1);
            assert_eq!(out_d.regs[3], 11.0);
            assert_eq!(out_d.regs[4], 42.0);
            let vals = SeqInit::f64_values(&out_d.seqs_bytes[0]);
            assert_eq!(vals[idx], 42.0);
            assert_eq!(
                out_d.seqs_defined[0].as_deref(),
                Some(&[0xA5u8, 1u8 << bit, 0x5Au8][..])
            );
        }

        // Case E: Commit store when defined == 0 (null bitmap) writes value cleanly.
        let seqs_null = [SeqInit::f64_slice(&[0.0; 9], None)];
        let out_e = run_both_with_state(
            "commit store at idx=8 with defined==0",
            &store_only,
            &[],
            &[8.0, 42.0],
            &seqs_null,
            &stores,
            1,
            -1,
        );
        assert_eq!(out_e.exit_status, EXIT_BUDGET);
        assert_eq!(out_e.iters_done, 1);
        assert_eq!(SeqInit::f64_values(&out_e.seqs_bytes[0])[8], 42.0);
        assert_eq!(out_e.seqs_defined[0], None);

        // Case F: Forwarding & commit across -0.0 and +0.0 on originally undefined idx 0.
        let neg_zero_fwd = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_FORWARD_F64, 3, 0, 2, 1),
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        for (store_idx, read_idx) in [(-0.0f64, 0.0f64), (0.0f64, -0.0f64)] {
            let seqs_zero = [SeqInit::f64_slice(&[0.0; 9], Some(vec![0xFE, 0x00]))];
            let out_z = run_both_with_state(
                &format!("forward -0/+0 store={store_idx:?} read={read_idx:?}"),
                &neg_zero_fwd,
                &[],
                &[store_idx, 123.5, read_idx, -1.0],
                &seqs_zero,
                &stores,
                1,
                -1,
            );
            assert_eq!(out_z.exit_status, EXIT_BUDGET);
            assert_eq!(out_z.iters_done, 1);
            assert_eq!(out_z.regs[3], 123.5);
            assert_eq!(SeqInit::f64_values(&out_z.seqs_bytes[0])[0], 123.5);
            assert_eq!(out_z.seqs_defined[0].as_deref(), Some(&[0xFFu8, 0x00u8][..]));
        }
    }

    #[test]
    fn differential_backend_comparison_status() {
        if !HAS_NATIVE_X64_VM {
            eprintln!(
                "[vm::numeric_vm] native x64 VM is not enabled on this target/configuration; \
                 machine-vs-portable differential comparison is skipped"
            );
        }
        assert_eq!(
            HAS_NATIVE_X64_VM,
            ferrum_platform::js_vm::has_native_x64_vm() && !cfg!(feature = "portable-kernels"),
            "uses_native_vm() must match ferrum_platform::js_vm::has_native_x64_vm() && !portable-kernels"
        );
        #[cfg(feature = "portable-kernels")]
        assert!(
            !HAS_NATIVE_X64_VM,
            "portable-kernels build must execute exec_bytecode_portable rather than native x64 VM"
        );

        // Verify defensive auto-population of `VmExecCtx::helpers` when caller passes null.
        let code = [
            BcInst::new(OP_POW, 2, 0, 1, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let mut regs = [0.0f64; REGISTERS];
        regs[0] = 2.0;
        regs[1] = 10.0;
        let mut ctx = VmExecCtx {
            code: code.as_ptr(),
            regs: regs.as_mut_ptr(),
            seqs: std::ptr::null(),
            consts: std::ptr::null(),
            stores: std::ptr::null(),
            store_count: 0,
            exit_status: 99,
            budget_iters: 1,
            iters_done: 0,
            completion_val: 0.0,
            completion_reg: 2,
            _pad: 0,
            helpers: std::ptr::null(),
            frames: std::ptr::null_mut(),
            frame_limit: 0,
            frame_depth: 0,
            resume_pc: 0,
            call_cost: 0,
            budget_left: 0,
        };
        // SAFETY: Valid test context; `exec_bytecode` populates `helpers` when null.
        unsafe { exec_bytecode(&mut ctx) };
        assert_eq!(ctx.exit_status, EXIT_FINISHED);
        assert_eq!(ctx.completion_val, 1024.0);
        assert!(!ctx.helpers.is_null());
    }

    #[test]
    fn x64_threaded_vm_matches_portable_on_arithmetic_bitwise_and_edge_cases() {
        // Sum 1..=1000 via OP_LE, OP_TEST_EXIT, OP_ADD, OP_INC, OP_BACKEDGE
        let code = [
            BcInst::new(OP_LE, 3, 0, 1, 0),          // r3 = r0 <= r1
            BcInst::new(OP_TEST_EXIT, 0, 3, 0, 0),   // if !r3 finish
            BcInst::new(OP_ADD, 2, 2, 0, 0),         // r2 += r0
            BcInst::new(OP_INC, 0, 0, 0, 0),         // r0 += 1
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),    // jump 0
        ];
        let (st, iters, comp, _) = run_both(&code, &[], &[1.0, 1000.0, 0.0], 10_000, 2);
        assert_eq!(st, EXIT_FINISHED);
        assert_eq!(iters, 1000);
        assert_eq!(comp, 500500.0);

        // Bitwise / shift / unsigned shift / neg / rem / pow / NaN comparisons
        let consts = [-1.0, 0.0, 13.0, 17.0, 5.0, 255.0, 3.0, f64::NAN, -0.0, 2.0, 10.0];
        let code2 = [
            BcInst::new(OP_LOAD_CONST, 0, 0, 0, 0),  // r0 = -1.0
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 1),  // r1 = 0.0
            BcInst::new(OP_USHR, 2, 0, 1, 0),        // r2 = (-1 >>> 0) = 4294967295
            BcInst::new(OP_LOAD_CONST, 3, 0, 0, 2),  // r3 = 13
            BcInst::new(OP_SHL, 4, 0, 3, 0),         // r4 = -1 << 13
            BcInst::new(OP_SHR, 5, 4, 3, 0),         // r5 = r4 >> 13
            BcInst::new(OP_BIT_NOT, 6, 0, 0, 0),     // r6 = ~(-1) = 0
            BcInst::new(OP_NEG, 7, 1, 0, 0),         // r7 = -0.0
            BcInst::new(OP_LOAD_CONST, 8, 0, 0, 7),  // r8 = NaN
            BcInst::new(OP_LT, 9, 8, 1, 0),          // NaN < 0 => 0
            BcInst::new(OP_LE, 10, 8, 1, 0),         // NaN <= 0 => 0
            BcInst::new(OP_GT, 11, 8, 1, 0),         // NaN > 0 => 0
            BcInst::new(OP_GE, 12, 8, 1, 0),         // NaN >= 0 => 0
            BcInst::new(OP_EQ, 13, 8, 8, 0),         // NaN == NaN => 0
            BcInst::new(OP_NE, 14, 8, 8, 0),         // NaN != NaN => 1
            BcInst::new(OP_NOT, 15, 8, 0, 0),        // !NaN => 1
            BcInst::new(OP_NOT, 16, 7, 0, 0),        // !(-0.0) => 1
            BcInst::new(OP_LOAD_CONST, 17, 0, 0, 9), // 2.0
            BcInst::new(OP_LOAD_CONST, 18, 0, 0, 10),// 10.0
            BcInst::new(OP_POW, 19, 17, 18, 0),      // 2**10 = 1024
            BcInst::new(OP_LOAD_CONST, 20, 0, 0, 6), // 3.0
            BcInst::new(OP_REM, 21, 18, 20, 0),      // 10 % 3 = 1
            BcInst::new(OP_RETURN, 0, 2, 0, 0),
        ];
        let (st2, _, ret2, regs2) = run_both(&code2, &consts, &[], 10, -1);
        assert_eq!(st2, EXIT_RETURN);
        assert_eq!(ret2, 4294967295.0);
        assert_eq!(regs2[9], 0.0);
        assert_eq!(regs2[13], 0.0);
        assert_eq!(regs2[14], 1.0);
        assert_eq!(regs2[15], 1.0);
        assert_eq!(regs2[16], 1.0);
        assert_eq!(regs2[19], 1024.0);
        assert_eq!(regs2[21], 1.0);
    }

    #[test]
    fn x64_threaded_vm_matches_portable_on_typed_and_forwarded_memory() {
        let seqs = [
            SeqInit::typed_zeros(SEQ_U8, 64),
            SeqInit::f64_slice(&[0.0f64; 16], None),
        ];
        let stores = [
            DeferredStore { seq: 0, idx_reg: 0, val_reg: 5, _pad: 0 },
            DeferredStore { seq: 1, idx_reg: 6, val_reg: 0, _pad: 0 },
        ];
        // r0=i (0), r1=64, r2=sum (0), r3=15, r4=255
        let code = [
            BcInst::new(OP_LT, 7, 0, 1, 0),
            BcInst::new(OP_TEST_EXIT, 0, 7, 0, 0),
            BcInst::new(OP_BIT_AND, 5, 0, 4, 0),     // r5 = i & 255
            BcInst::new(OP_BIT_AND, 6, 0, 3, 0),     // r6 = i & 15
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0), // check buf[r0]
            BcInst::new(OP_CHECK_INDEX, 0, 1, 6, 0), // check f64[r6]
            BcInst::new(OP_FORWARD_F64, 8, 1, 6, 2), // forward store #1 -> r8 = i
            BcInst::new(OP_ADD, 2, 2, 8, 0),         // sum += r8
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_INC, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let out = run_both_with_state(
            "typed_and_forwarded_memory",
            &code,
            &[],
            &[0.0, 64.0, 0.0, 15.0, 255.0],
            &seqs,
            &stores,
            1000,
            2,
        );
        assert_eq!(out.exit_status, EXIT_FINISHED);
        assert_eq!(out.iters_done, 64);
        assert_eq!(out.completion_val, 2016.0);
        assert_eq!(out.seqs_bytes[0], (0u8..64).collect::<Vec<u8>>());
        assert_eq!(
            SeqInit::f64_values(&out.seqs_bytes[1]),
            (48..64).map(|n| n as f64).collect::<Vec<f64>>()
        );
    }

    #[test]
    fn all_36_opcodes_arithmetic_bitwise_comparisons_and_control_flow_match() {
        const TOTAL_OPCODES: usize = (OP_RETURN as usize) + 1;
        assert_eq!(TOTAL_OPCODES, 36);
        let mut covered = [false; TOTAL_OPCODES];

        let mut run_covered = |label: &str,
                               code: &[BcInst],
                               consts: &[f64],
                               init_regs: &[f64],
                               seqs: &[SeqInit],
                               stores: &[DeferredStore],
                               budget: u64,
                               completion_reg: i32,
                               init_comp: f64|
         -> ExecOutcome {
            for inst in code {
                covered[inst.op as usize] = true;
            }
            run_both_full(
                label,
                code,
                consts,
                init_regs,
                seqs,
                stores,
                budget,
                completion_reg,
                init_comp,
            )
        };

        let subnormal_pos = f64::from_bits(1);
        let subnormal_neg = f64::from_bits(0x8000_0000_0000_0001);
        let custom_qnan = f64::from_bits(0x7ff8_0000_0000_1234);
        let max_safe_i64_f64 = 9223372036854774784.0f64; // 2^63 - 1024
        let min_safe_i64_f64 = -9223372036854774784.0f64;
        let pos_2p63 = 9223372036854775808.0f64; // 2^63 (deopt)
        let neg_2p63 = -9223372036854775808.0f64; // -2^63 (deopt)

        // 1. OP_LOAD_CONST, OP_MOVE, OP_DONE + completion_reg (-1 vs valid)
        let consts = [
            0.0,
            -0.0,
            subnormal_pos,
            subnormal_neg,
            f64::MIN_POSITIVE,
            f64::INFINITY,
            f64::NEG_INFINITY,
            custom_qnan,
            2147483648.0,
            -2147483648.0,
            pos_2p63,
            neg_2p63,
        ];
        let load_move_code = [
            BcInst::new(OP_LOAD_CONST, 0, 0, 0, 1), // -0.0
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 7), // custom_qnan
            BcInst::new(OP_LOAD_CONST, 2, 0, 0, 2), // subnormal_pos
            BcInst::new(OP_MOVE, 3, 0, 0, 0),       // copy -0.0
            BcInst::new(OP_MOVE, 4, 1, 0, 0),       // copy custom_qnan
            BcInst::new(OP_MOVE, 2, 2, 0, 0),       // self-move
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let out_neg_comp = run_covered(
            "load_const_move_done completion_reg=-1",
            &load_move_code,
            &consts,
            &[],
            &[],
            &[],
            4,
            -1,
            777.5,
        );
        assert_eq!(out_neg_comp.exit_status, EXIT_FINISHED);
        assert_eq!(out_neg_comp.completion_val, 777.5);
        assert_eq!(out_neg_comp.regs[3].to_bits(), (-0.0f64).to_bits());
        assert_eq!(out_neg_comp.regs[4].to_bits(), custom_qnan.to_bits());

        let out_pos_comp = run_covered(
            "load_const_move_done completion_reg=2",
            &load_move_code,
            &consts,
            &[],
            &[],
            &[],
            4,
            2,
            777.5,
        );
        assert_eq!(out_pos_comp.exit_status, EXIT_FINISHED);
        assert_eq!(out_pos_comp.completion_val.to_bits(), subnormal_pos.to_bits());

        // 2. OP_RETURN ignores completion_reg even when completion_reg >= 0
        let ret_code = [
            BcInst::new(OP_RETURN, 0, 1, 0, 0),
        ];
        let out_ret = run_covered(
            "op_return ignores completion_reg",
            &ret_code,
            &[],
            &[11.0, 22.5],
            &[],
            &[],
            4,
            0,
            777.5,
        );
        assert_eq!(out_ret.exit_status, EXIT_RETURN);
        assert_eq!(out_ret.completion_val, 22.5);

        // 3. Binary floating-point ops: ADD, SUB, MUL, DIV, REM, POW on edge pairs
        let arith_pairs: &[(f64, f64)] = &[
            (0.0, 0.0),
            (-0.0, -0.0),
            (-0.0, 0.0),
            (1.0, 0.0),
            (1.0, -0.0),
            (-1.0, 0.0),
            (0.0, f64::INFINITY),
            (f64::INFINITY, f64::NEG_INFINITY),
            (f64::INFINITY, f64::INFINITY),
            (f64::NAN, 3.0),
            (3.0, f64::NAN),
            (5.5, 2.0),
            (-5.5, 2.0),
            (5.5, -2.0),
            (1.0, f64::INFINITY),
            (-1.0, f64::INFINITY),
            (-0.0, -3.0),
            (-2.0, 0.5),
            (-2.0, 3.0),
            (f64::NAN, 0.0),
            (subnormal_pos, subnormal_pos),
            (subnormal_pos, 0.5),
            (subnormal_neg, -1.0),
            (2147483648.0, -2147483648.0),
            (pos_2p63, neg_2p63),
        ];
        for &op in &[OP_ADD, OP_SUB, OP_MUL, OP_DIV, OP_REM, OP_POW] {
            let code = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &(lhs, rhs) in arith_pairs {
                let out = run_covered(
                    &format!("arith op={op} lhs={lhs:?} rhs={rhs:?}"),
                    &code,
                    &[],
                    &[lhs, rhs],
                    &[],
                    &[],
                    1,
                    2,
                    0.0,
                );
                assert_eq!(out.exit_status, EXIT_FINISHED);
            }
        }

        // 4. Unary ops: NEG, NOT, INC, DEC
        let unary_vals = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            42.5,
            subnormal_pos,
            subnormal_neg,
            f64::MIN_POSITIVE,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            custom_qnan,
        ];
        for &op in &[OP_NEG, OP_NOT, OP_INC, OP_DEC] {
            let code = [
                BcInst::new(op, 1, 0, 0, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &v in &unary_vals {
                let out = run_covered(
                    &format!("unary op={op} v={v:?}"),
                    &code,
                    &[],
                    &[v],
                    &[],
                    &[],
                    1,
                    1,
                    0.0,
                );
                assert_eq!(out.exit_status, EXIT_FINISHED);
            }
        }
        // Explicit DEC value check (1 -> 0, 0 -> -1, -0 -> -1)
        let dec_code = [
            BcInst::new(OP_DEC, 1, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        assert_eq!(
            run_covered("dec 1.0", &dec_code, &[], &[1.0], &[], &[], 1, 1, 0.0)
                .regs[1]
                .to_bits(),
            0.0f64.to_bits()
        );
        assert_eq!(
            run_covered("dec -0.0", &dec_code, &[], &[-0.0], &[], &[], 1, 1, 0.0).regs[1],
            -1.0
        );

        // 5. Bitwise & shift ops: BIT_AND, BIT_OR, BIT_XOR, SHL, SHR, USHR, BIT_NOT
        let bit_lhs = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            3.9,
            -3.9,
            0x55AA_55AAu32 as i32 as f64,
            2147483647.0,
            2147483648.0,
            -2147483648.0,
            max_safe_i64_f64,
            min_safe_i64_f64,
        ];
        let shift_counts = [0.0, -0.0, 1.0, 7.0, 31.0, 32.0, 33.0, -1.0, 2147483648.0];
        for &op in &[OP_BIT_AND, OP_BIT_OR, OP_BIT_XOR] {
            let code = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &a in &bit_lhs {
                for &b in &[0.0, -1.0, 5.9, -2147483648.0, 2147483648.0, max_safe_i64_f64] {
                    let out = run_covered(
                        &format!("bit op={op} a={a:?} b={b:?}"),
                        &code,
                        &[],
                        &[a, b],
                        &[],
                        &[],
                        1,
                        2,
                        0.0,
                    );
                    assert_eq!(out.exit_status, EXIT_FINISHED);
                }
            }
        }
        for &op in &[OP_SHL, OP_SHR, OP_USHR] {
            let code = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &a in &bit_lhs {
                for &s in &shift_counts {
                    let out = run_covered(
                        &format!("shift op={op} a={a:?} s={s:?}"),
                        &code,
                        &[],
                        &[a, s],
                        &[],
                        &[],
                        1,
                        2,
                        0.0,
                    );
                    assert_eq!(out.exit_status, EXIT_FINISHED);
                }
            }
        }
        // BIT_NOT valid values
        let bit_not_code = [
            BcInst::new(OP_BIT_NOT, 1, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        for &a in &bit_lhs {
            let out = run_covered(
                &format!("bit_not a={a:?}"),
                &bit_not_code,
                &[],
                &[a],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
        }
        // Bitwise DEOPT boundaries (NaN, ±Inf, ±2^63) in both LHS and RHS
        let bit_deopt_vals = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, pos_2p63, neg_2p63];
        for &op in &[OP_BIT_AND, OP_BIT_OR, OP_BIT_XOR, OP_SHL, OP_SHR, OP_USHR] {
            let code = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &bad in &bit_deopt_vals {
                let o1 = run_covered(
                    &format!("bit deopt lhs op={op} bad={bad:?}"),
                    &code,
                    &[],
                    &[bad, 1.0, 99.0],
                    &[],
                    &[],
                    1,
                    2,
                    0.0,
                );
                assert_eq!(o1.exit_status, EXIT_DEOPT);
                assert_eq!(o1.completion_val, 99.0);
                let o2 = run_covered(
                    &format!("bit deopt rhs op={op} bad={bad:?}"),
                    &code,
                    &[],
                    &[1.0, bad, 99.0],
                    &[],
                    &[],
                    1,
                    -1,
                    555.0,
                );
                assert_eq!(o2.exit_status, EXIT_DEOPT);
                assert_eq!(o2.completion_val, 555.0);
            }
        }
        for &bad in &bit_deopt_vals {
            let o = run_covered(
                &format!("bit_not deopt bad={bad:?}"),
                &bit_not_code,
                &[],
                &[bad, 99.0],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(o.exit_status, EXIT_DEOPT);
        }

        // 6. All 6 comparisons across full Cartesian product of edge values
        let cmp_vals = [
            f64::NEG_INFINITY,
            -1.0,
            subnormal_neg,
            -0.0,
            0.0,
            subnormal_pos,
            1.0,
            f64::INFINITY,
            f64::NAN,
        ];
        for &op in &[OP_LT, OP_LE, OP_GT, OP_GE, OP_EQ, OP_NE] {
            let code = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &a in &cmp_vals {
                for &b in &cmp_vals {
                    let out = run_covered(
                        &format!("cmp op={op} a={a:?} b={b:?}"),
                        &code,
                        &[],
                        &[a, b],
                        &[],
                        &[],
                        1,
                        2,
                        0.0,
                    );
                    assert_eq!(out.exit_status, EXIT_FINISHED);
                }
            }
        }

        // 7. Control flow: OP_JUMP (forward & backward), OP_JUMP_IF_FALSE (both branches),
        //    OP_SIDE_EXIT (both branches), OP_TEST_EXIT (both branches)
        let jump_code = [
            // Forward jump over pc 1, then countdown loop using backward OP_JUMP:
            // r0 = 5, r1 = 0 (acc)
            BcInst::new(OP_JUMP, 0, 0, 0, 2),          // pc 0 -> pc 2
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 0),    // pc 1: skipped (999)
            BcInst::new(OP_TEST_EXIT, 0, 0, 0, 0),     // pc 2: exit if r0 == 0
            BcInst::new(OP_ADD, 1, 1, 0, 0),           // pc 3: r1 += r0
            BcInst::new(OP_DEC, 0, 0, 0, 0),           // pc 4: r0 -= 1
            BcInst::new(OP_JUMP, 0, 0, 0, 2),          // pc 5 -> pc 2
        ];
        let out_jump = run_covered(
            "op_jump forward+backward",
            &jump_code,
            &[999.0],
            &[5.0, 0.0],
            &[],
            &[],
            10,
            1,
            0.0,
        );
        assert_eq!(out_jump.exit_status, EXIT_FINISHED);
        assert_eq!(out_jump.regs[1], 15.0);

        let pred_truthy = [1.0, -1.0, subnormal_pos, subnormal_neg, f64::INFINITY, f64::NEG_INFINITY];
        let pred_falsy = [0.0, -0.0, f64::NAN];

        let jif_code = [
            BcInst::new(OP_JUMP_IF_FALSE, 0, 0, 0, 3), // pc 0 -> pc 3 if !truth(r0)
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 0),    // pc 1: r1 = 10 (truthy path)
            BcInst::new(OP_DONE, 0, 0, 0, 0),          // pc 2
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 1),    // pc 3: r1 = 20 (falsy path)
            BcInst::new(OP_DONE, 0, 0, 0, 0),          // pc 4
        ];
        for &v in &pred_truthy {
            let out = run_covered(
                &format!("jif truthy v={v:?}"),
                &jif_code,
                &[10.0, 20.0],
                &[v],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[1], 10.0);
        }
        for &v in &pred_falsy {
            let out = run_covered(
                &format!("jif falsy v={v:?}"),
                &jif_code,
                &[10.0, 20.0],
                &[v],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[1], 20.0);
        }

        let side_exit_code = [
            BcInst::new(OP_SIDE_EXIT, 0, 0, 0, 0),
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        for &v in &pred_truthy {
            let out = run_covered(
                &format!("side_exit taken v={v:?}"),
                &side_exit_code,
                &[42.0],
                &[v, 7.0],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_DEOPT);
            assert_eq!(out.regs[1], 7.0);
        }
        for &v in &pred_falsy {
            let out = run_covered(
                &format!("side_exit not taken v={v:?}"),
                &side_exit_code,
                &[42.0],
                &[v, 7.0],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[1], 42.0);
        }

        let test_exit_code = [
            BcInst::new(OP_TEST_EXIT, 0, 0, 0, 0),
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        for &v in &pred_truthy {
            let out = run_covered(
                &format!("test_exit continue v={v:?}"),
                &test_exit_code,
                &[42.0],
                &[v, 7.0],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[1], 42.0);
        }
        for &v in &pred_falsy {
            let out = run_covered(
                &format!("test_exit finish early v={v:?}"),
                &test_exit_code,
                &[42.0],
                &[v, 7.0],
                &[],
                &[],
                1,
                1,
                0.0,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[1], 7.0);
        }

        // 8. Sequence & backedge opcodes (OP_CHECK_INDEX, OP_LOAD_SEQ, OP_FORWARD_F64,
        //    OP_COMMIT_STORES, OP_BACKEDGE) so all 36 opcodes are explicitly checked in this test.
        let mem_code = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_LOAD_SEQ, 2, 0, 0, 0),
            BcInst::new(OP_ADD, 1, 2, 3, 0),
            BcInst::new(OP_FORWARD_F64, 4, 0, 0, 1),
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let mem_stores = [DeferredStore {
            seq: 0,
            idx_reg: 0,
            val_reg: 1,
            _pad: 0,
        }];
        let mem_seqs = [SeqInit::f64_slice(&[5.0, 10.0], Some(vec![0b11]))];
        let out_mem = run_covered(
            "mem_and_backedge_budget",
            &mem_code,
            &[],
            &[1.0, 0.0, 0.0, 2.5, 0.0],
            &mem_seqs,
            &mem_stores,
            2,
            4,
            0.0,
        );
        assert_eq!(out_mem.exit_status, EXIT_BUDGET);
        assert_eq!(out_mem.iters_done, 2);
        assert_eq!(out_mem.completion_val, 15.0);
        assert_eq!(SeqInit::f64_values(&out_mem.seqs_bytes[0]), vec![5.0, 15.0]);

        for (op, is_cov) in covered.iter().enumerate() {
            assert!(is_cov, "opcode {op} was not explicitly covered");
        }
    }

    #[test]
    fn all_nine_seq_kinds_reads_writes_clamped_helper_and_index_validation_match() {
        let all_kinds: [u32; 9] = [
            SEQ_F64,
            SEQ_U8,
            SEQ_I8,
            SEQ_U16,
            SEQ_I16,
            SEQ_U32,
            SEQ_I32,
            SEQ_F32,
            SEQ_U8_CLAMPED,
        ];
        const LEN: usize = 8;

        // 1. Seed representative bytes for every SEQ_* kind and verify reads at 0, -0.0, len - 1
        let seeded_seqs: Vec<SeqInit> = all_kinds
            .iter()
            .map(|&kind| {
                let mut bytes = Vec::new();
                match kind {
                    SEQ_F64 => {
                        for v in [
                            -0.0f64,
                            1.5,
                            f64::MIN_POSITIVE,
                            f64::from_bits(1),
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::NAN,
                            -123456.75,
                        ] {
                            bytes.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    SEQ_U8 | SEQ_U8_CLAMPED => {
                        bytes.extend_from_slice(&[0, 1, 127, 128, 200, 254, 255, 42]);
                    }
                    SEQ_I8 => {
                        for v in [0i8, 1, 127, -128, -1, -42, 64, -100] {
                            bytes.push(v as u8);
                        }
                    }
                    SEQ_U16 => {
                        for v in [0u16, 1, 255, 256, 32767, 32768, 65534, 65535] {
                            bytes.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    SEQ_I16 => {
                        for v in [0i16, 1, -1, 32767, -32768, 12345, -12345, -2] {
                            bytes.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    SEQ_U32 => {
                        for v in [0u32, 1, 65535, 0x7FFF_FFFF, 0x8000_0000, 0xDEAD_BEEF, u32::MAX - 1, u32::MAX] {
                            bytes.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    SEQ_I32 => {
                        for v in [0i32, 1, -1, i32::MAX, i32::MIN, 1_000_000, -1_000_000, -42] {
                            bytes.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    SEQ_F32 => {
                        for v in [
                            -0.0f32,
                            0.5,
                            f32::MIN_POSITIVE,
                            f32::from_bits(1),
                            f32::INFINITY,
                            f32::NEG_INFINITY,
                            f32::NAN,
                            -42.25,
                        ] {
                            bytes.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    _ => unreachable!(),
                }
                SeqInit::typed_bytes(kind, LEN, bytes)
            })
            .collect();

        let load_code = [
            BcInst::new(OP_LOAD_SEQ, 1, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let check_code = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let invalid_indices = [
            -1.0,
            -0.5,
            0.5,
            1.25,
            LEN as f64,
            (LEN + 1) as f64,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            9223372036854775808.0,
            -9223372036854775808.0,
        ];

        for (k_idx, &kind) in all_kinds.iter().enumerate() {
            let seq = std::slice::from_ref(&seeded_seqs[k_idx]);

            // Valid reads including -0.0 and len - 1
            for idx in [0.0, -0.0, 1.0, 3.0, (LEN - 1) as f64] {
                let out = run_both_with_state(
                    &format!("seq read kind={kind} idx={idx:?}"),
                    &load_code,
                    &[],
                    &[idx, 999.0],
                    seq,
                    &[],
                    1,
                    1,
                );
                assert_eq!(out.exit_status, EXIT_FINISHED);
            }

            // Invalid indices must DEOPT on both OP_CHECK_INDEX and OP_LOAD_SEQ
            for &bad_idx in &invalid_indices {
                let o_chk = run_both_with_state(
                    &format!("check_index invalid kind={kind} idx={bad_idx:?}"),
                    &check_code,
                    &[],
                    &[bad_idx],
                    seq,
                    &[],
                    1,
                    -1,
                );
                assert_eq!(o_chk.exit_status, EXIT_DEOPT);

                let o_ld = run_both_with_state(
                    &format!("load_seq invalid kind={kind} idx={bad_idx:?}"),
                    &load_code,
                    &[],
                    &[bad_idx, 999.0],
                    seq,
                    &[],
                    1,
                    -1,
                );
                assert_eq!(o_ld.exit_status, EXIT_DEOPT);
                assert_eq!(o_ld.regs[1], 999.0);

                if kind == SEQ_F64 {
                    let fwd_no_store = [
                        BcInst::new(OP_FORWARD_F64, 1, 0, 0, 0),
                        BcInst::new(OP_DONE, 0, 0, 0, 0),
                    ];
                    let o_fwd0 = run_both_with_state(
                        &format!("forward_f64 invalid (mask=0) idx={bad_idx:?}"),
                        &fwd_no_store,
                        &[],
                        &[bad_idx, 999.0],
                        seq,
                        &[],
                        1,
                        -1,
                    );
                    assert_eq!(o_fwd0.exit_status, EXIT_DEOPT);
                    assert_eq!(o_fwd0.iters_done, 0);
                    assert_eq!(o_fwd0.regs[1], 999.0);
                    assert_eq!(o_fwd0.seqs_bytes[0], seq[0].bytes);

                    // Even with an active pending deferred store at valid idx 0, invalid lookup
                    // index on OP_FORWARD_F64 must DEOPT without touching dst or memory.
                    let fwd_with_store = [
                        BcInst::new(OP_CHECK_INDEX, 0, 0, 2, 0),
                        BcInst::new(OP_FORWARD_F64, 1, 0, 0, 1),
                        BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
                        BcInst::new(OP_DONE, 0, 0, 0, 0),
                    ];
                    let pending = [DeferredStore {
                        seq: 0,
                        idx_reg: 2,
                        val_reg: 3,
                        _pad: 0,
                    }];
                    let o_fwd1 = run_both_with_state(
                        &format!("forward_f64 invalid (mask=1) idx={bad_idx:?}"),
                        &fwd_with_store,
                        &[],
                        &[bad_idx, 999.0, 0.0, 77.0],
                        seq,
                        &pending,
                        1,
                        -1,
                    );
                    assert_eq!(o_fwd1.exit_status, EXIT_DEOPT);
                    assert_eq!(o_fwd1.iters_done, 0);
                    assert_eq!(o_fwd1.regs[1], 999.0);
                    assert_eq!(o_fwd1.seqs_bytes[0], seq[0].bytes);
                }
            }

            // Valid writes with BOTH fast-path values and slow-path conversion values
            // (NaN, ±Inf, ±2^63, 1e20 -> valid index MUST NOT deopt; slow helper converts value).
            let write_vals = [
                0.0,
                -0.0,
                1.0,
                -1.0,
                0.5,
                1.5,
                2.5,
                3.5,
                -1.7,
                1.9,
                127.0,
                128.0,
                254.5,
                255.0,
                255.5,
                256.0,
                32767.0,
                -32768.0,
                65535.0,
                65536.0,
                2147483647.0,
                -2147483648.0,
                2147483648.0,
                4294967295.0,
                4294967296.0,
                9223372036854775808.0,  // +2^63 -> triggers x64 .L_cs_slow
                -9223372036854775808.0, // -2^63 -> triggers x64 .L_cs_slow
                1e20,                   // slow conversion
                -1e20,                  // slow conversion
                f64::NAN,               // slow conversion
                f64::INFINITY,          // slow conversion
                f64::NEG_INFINITY,      // slow conversion
            ];
            let store_and_reload = [
                BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
                BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
                BcInst::new(OP_LOAD_SEQ, 2, 0, 0, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            let stores = [DeferredStore {
                seq: 0,
                idx_reg: 0,
                val_reg: 1,
                _pad: 0,
            }];
            for &idx in &[-0.0, 0.0, (LEN - 1) as f64] {
                for &val in &write_vals {
                    let target_seq = [SeqInit::typed_zeros(kind, LEN)];
                    let out = run_both_with_state(
                        &format!("seq write kind={kind} idx={idx:?} val={val:?}"),
                        &store_and_reload,
                        &[],
                        &[idx, val, -1.0],
                        &target_seq,
                        &stores,
                        1,
                        2,
                    );
                    assert_eq!(
                        out.exit_status, EXIT_FINISHED,
                        "valid index must succeed even for slow value conversion (kind={kind}, val={val:?})"
                    );
                }
            }
        }

        // 2. Explicit SEQ_U8_CLAMPED rounding/clamping helper table verification
        let clamped_cases: &[(f64, u8)] = &[
            (f64::NAN, 0),
            (f64::NEG_INFINITY, 0),
            (-1e20, 0),
            (-1.0, 0),
            (-0.0, 0),
            (0.0, 0),
            (0.49, 0),
            (0.5, 0),
            (0.51, 1),
            (1.5, 2),
            (2.5, 2),
            (3.5, 4),
            (254.5, 254),
            (255.0, 255),
            (255.5, 255),
            (1e20, 255),
            (f64::INFINITY, 255),
        ];
        let clamped_code = [
            BcInst::new(OP_CHECK_INDEX, 0, 0, 0, 0),
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_LOAD_SEQ, 2, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let clamped_stores = [DeferredStore {
            seq: 0,
            idx_reg: 0,
            val_reg: 1,
            _pad: 0,
        }];
        for &(input, expected) in clamped_cases {
            let seq = [SeqInit::typed_zeros(SEQ_U8_CLAMPED, 4)];
            let out = run_both_with_state(
                &format!("u8_clamped input={input:?}"),
                &clamped_code,
                &[],
                &[2.0, input, -1.0],
                &seq,
                &clamped_stores,
                1,
                2,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.seqs_bytes[0][2], expected, "u8_clamped byte for {input:?}");
            assert_eq!(out.regs[2], f64::from(expected));
        }

        // 3. Unknown SeqDesc::kind on OP_LOAD_SEQ must EXIT_DEOPT in both executors
        let bad_kind_seq = [SeqInit {
            bytes: vec![0u8; 8],
            len: 4,
            kind: 99,
            defined: None,
        }];
        let out_bad_kind = run_both_with_state(
            "load_seq unknown kind=99",
            &load_code,
            &[],
            &[0.0, 123.0],
            &bad_kind_seq,
            &[],
            1,
            -1,
        );
        assert_eq!(out_bad_kind.exit_status, EXIT_DEOPT);
        assert_eq!(out_bad_kind.regs[1], 123.0);
    }

    #[test]
    fn bytecode_budgets_1_2_4095_4096_4097_and_chunked_resumption_have_no_duplicate_writes() {
        // Loop for i = 0..5000:
        //   slot = i & 63
        //   u32_counts[slot] += 1
        //   f64_last[slot] = i + 1  (starts with defined bitmap all 0 -> sets bits on commit)
        //   sum += i
        //   i += 1
        let code = [
            BcInst::new(OP_LT, 5, 0, 1, 0),          // r5 = i < 5000
            BcInst::new(OP_TEST_EXIT, 0, 5, 0, 0),   // exit if done
            BcInst::new(OP_BIT_AND, 6, 0, 3, 0),     // r6 = i & 63
            BcInst::new(OP_LOAD_SEQ, 7, 0, 6, 0),    // r7 = u32_counts[slot]
            BcInst::new(OP_INC, 8, 7, 0, 0),         // r8 = r7 + 1
            BcInst::new(OP_INC, 9, 0, 0, 0),         // r9 = i + 1
            BcInst::new(OP_CHECK_INDEX, 0, 0, 6, 0), // check u32_counts[slot]
            BcInst::new(OP_CHECK_INDEX, 0, 1, 6, 0), // check f64_last[slot]
            BcInst::new(OP_ADD, 2, 2, 0, 0),         // sum += i
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_INC, 0, 0, 0, 0),         // i += 1
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),    // back to pc 0
        ];
        let stores = [
            DeferredStore { seq: 0, idx_reg: 6, val_reg: 8, _pad: 0 },
            DeferredStore { seq: 1, idx_reg: 6, val_reg: 9, _pad: 0 },
        ];
        let init_regs = [0.0, 5000.0, 0.0, 63.0];
        let init_seqs = [
            SeqInit::typed_zeros(SEQ_U32, 64),
            SeqInit::f64_slice(&[0.0; 64], Some(vec![0u8; 8])),
        ];

        // Single-shot budgets: 1, 2, 4095, 4096, 4097
        for budget in [1u64, 2, 4095, 4096, 4097] {
            let out = run_both_with_state(
                &format!("budget={budget}"),
                &code,
                &[],
                &init_regs,
                &init_seqs,
                &stores,
                budget,
                2,
            );
            assert_eq!(out.exit_status, EXIT_BUDGET, "budget={budget}");
            assert_eq!(out.iters_done, budget, "budget={budget}");
            assert_eq!(out.regs[0], budget as f64);
            let expected_sum = (budget * (budget - 1) / 2) as f64;
            assert_eq!(out.completion_val, expected_sum);
            let counts: Vec<u32> = out.seqs_bytes[0]
                .chunks_exact(4)
                .map(|c| u32::from_ne_bytes(c.try_into().unwrap()))
                .collect();
            let total_writes: u64 = counts.iter().map(|&c| u64::from(c)).sum();
            assert_eq!(total_writes, budget, "duplicate or missing writes for budget={budget}");
            if budget >= 64 {
                assert_eq!(out.seqs_defined[1].as_deref(), Some(&[0xFFu8; 8][..]));
            }
        }

        // Full reference run in one shot (budget = 5001 -> hits OP_TEST_EXIT -> EXIT_FINISHED)
        let full = run_both_with_state(
            "budget=5001 full",
            &code,
            &[],
            &init_regs,
            &init_seqs,
            &stores,
            5001,
            2,
        );
        assert_eq!(full.exit_status, EXIT_FINISHED);
        assert_eq!(full.iters_done, 5000);
        assert_eq!(full.completion_val, (5000u64 * 4999 / 2) as f64);

        // Multi-chunk resumption across mixed boundary schedules must match `full` bit-for-bit
        for schedule in [&[1u64, 1, 4095, 1, 1, 901, 1][..], &[4096u64, 4096][..]] {
            let mut regs = [0.0f64; REGISTERS];
            regs[..init_regs.len()].copy_from_slice(&init_regs);
            let mut seqs = init_seqs.to_vec();
            let mut total_iters = 0u64;
            let mut last_status = 99u32;
            let mut last_comp = 0.0f64;

            for (step_idx, &chunk) in schedule.iter().enumerate() {
                let out = run_both_with_state(
                    &format!("chunked schedule={schedule:?} step={step_idx}"),
                    &code,
                    &[],
                    &regs,
                    &seqs,
                    &stores,
                    chunk,
                    2,
                );
                total_iters += out.iters_done;
                last_status = out.exit_status;
                last_comp = out.completion_val;
                regs = out.regs;
                for i in 0..seqs.len() {
                    seqs[i].bytes = out.seqs_bytes[i].clone();
                    seqs[i].defined = out.seqs_defined[i].clone();
                }
                if last_status != EXIT_BUDGET {
                    break;
                }
            }
            assert_eq!(last_status, EXIT_FINISHED, "schedule={schedule:?}");
            assert_eq!(total_iters, 5000, "schedule={schedule:?}");
            assert_eq!(last_comp.to_bits(), full.completion_val.to_bits());
            assert_eq!(regs.map(f64::to_bits), full.regs.map(f64::to_bits));
            assert_eq!(seqs[0].bytes, full.seqs_bytes[0]);
            assert_eq!(seqs[1].bytes, full.seqs_bytes[1]);
            assert_eq!(seqs[1].defined, full.seqs_defined[1]);
        }
    }

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn gen_range(&mut self, upper: usize) -> usize {
            (self.next_u64() as usize) % upper
        }
    }

    /// Independently proves all safety invariants before passing generated bytecode
    /// to `unsafe exec_bytecode` / `exec_bytecode_portable`.
    fn validate_bytecode_program(
        code: &[BcInst],
        consts: &[f64],
        seqs: &[SeqInit],
        stores: &[DeferredStore],
        budget: u64,
        completion_reg: i32,
    ) {
        const MAX_STORES: usize = 8;
        assert!(!code.is_empty(), "empty bytecode");
        assert!(budget >= 1, "budget must be >= 1");
        assert!(stores.len() <= MAX_STORES, "store_count exceeds MAX_STORES");
        assert!(
            completion_reg == -1 || (completion_reg >= 0 && (completion_reg as usize) < REGISTERS),
            "invalid completion_reg {completion_reg}"
        );

        for st in stores {
            assert!((st.seq as usize) < seqs.len(), "store seq out of bounds");
            assert!((st.idx_reg as usize) < REGISTERS, "store idx_reg out of bounds");
            assert!((st.val_reg as usize) < REGISTERS, "store val_reg out of bounds");
        }

        // Track forward-only jump targets and straight-line checked stores.
        let mut checked = vec![false; stores.len()];
        let mut reachable_jump_target = vec![false; code.len()];
        let mut terminated_end = false;

        for (pc, inst) in code.iter().enumerate() {
            assert!(
                inst.op <= OP_RETURN || inst.op == OP_CALL || inst.op == OP_RET,
                "invalid opcode {} at pc {pc}",
                inst.op
            );
            assert!((inst.dst as usize) < REGISTERS, "dst out of range at pc {pc}");
            if !matches!(inst.op, OP_CHECK_INDEX | OP_LOAD_SEQ | OP_FORWARD_F64) {
                assert!((inst.a as usize) < REGISTERS, "a out of range at pc {pc}");
            }
            assert!((inst.b as usize) < REGISTERS, "b out of range at pc {pc}");

            if reachable_jump_target[pc] {
                // Any jump landing here could have skipped prior checks.
                checked.fill(false);
            }

            match inst.op {
                OP_LOAD_CONST => {
                    assert!(
                        inst.imm >= 0 && (inst.imm as usize) < consts.len(),
                        "const index out of range at pc {pc}"
                    );
                }
                OP_JUMP | OP_JUMP_IF_FALSE => {
                    assert!(
                        inst.imm >= 0 && (inst.imm as usize) > pc && (inst.imm as usize) < code.len(),
                        "jump at pc {pc} must be strictly forward and in-bounds (target={})",
                        inst.imm
                    );
                    reachable_jump_target[inst.imm as usize] = true;
                }
                OP_CHECK_INDEX => {
                    assert!((inst.a as usize) < seqs.len(), "seq out of bounds at pc {pc}");
                    for (j, st) in stores.iter().enumerate() {
                        if st.seq as u8 == inst.a && st.idx_reg == inst.b {
                            checked[j] = true;
                        }
                    }
                }
                OP_LOAD_SEQ => {
                    assert!((inst.a as usize) < seqs.len(), "seq out of bounds at pc {pc}");
                    for (j, st) in stores.iter().enumerate() {
                        if st.seq as u8 == inst.a && st.idx_reg == inst.b {
                            checked[j] = true;
                        }
                    }
                }
                OP_FORWARD_F64 => {
                    let seq_idx = inst.a as usize;
                    assert!(seq_idx < seqs.len(), "forward seq out of bounds at pc {pc}");
                    assert_eq!(seqs[seq_idx].kind, SEQ_F64, "OP_FORWARD_F64 requires SEQ_F64");
                    let mask = inst.imm as u32;
                    let allowed = if stores.is_empty() {
                        0u32
                    } else {
                        (1u32 << stores.len()) - 1
                    };
                    assert_eq!(mask & !allowed, 0, "forward mask sets out-of-range store bit");
                    for (j, st) in stores.iter().enumerate() {
                        if mask & (1u32 << j) != 0 {
                            assert_eq!(
                                st.seq as usize, seq_idx,
                                "forward mask bit {j} targets different sequence"
                            );
                        }
                    }
                }
                OP_COMMIT_STORES => {
                    for (j, &is_checked) in checked.iter().enumerate() {
                        assert!(
                            is_checked,
                            "deferred store #{j} not proven index-checked before OP_COMMIT_STORES at pc {pc}"
                        );
                    }
                }
                OP_BACKEDGE => {
                    assert_eq!(
                        inst.imm, 0,
                        "backedge at pc {pc} must target loop header pc 0 (got {})",
                        inst.imm
                    );
                    if pc + 1 == code.len() {
                        terminated_end = true;
                    }
                }
                OP_CALL => {
                    assert_eq!(inst.imm, 0, "OP_CALL callee_id must be 0 at pc {pc}");
                    assert!(
                        (inst.a as usize) + (inst.b as usize) <= REGISTERS,
                        "OP_CALL argument window out of range at pc {pc}"
                    );
                    assert!(inst.b as usize <= 8, "OP_CALL argc too large at pc {pc}");
                }
                OP_DONE | OP_RETURN | OP_RET => {
                    if pc + 1 == code.len() {
                        terminated_end = true;
                    }
                }
                _ => {}
            }

            // Writing to a store's idx_reg invalidates its prior check (including
            // OP_LOAD_SEQ when inst.dst == inst.b).
            let writes_dst = matches!(
                inst.op,
                OP_LOAD_CONST
                    | OP_MOVE
                    | OP_CALL
                    | OP_ADD
                    | OP_SUB
                    | OP_MUL
                    | OP_DIV
                    | OP_REM
                    | OP_POW
                    | OP_BIT_AND
                    | OP_BIT_OR
                    | OP_BIT_XOR
                    | OP_SHL
                    | OP_SHR
                    | OP_USHR
                    | OP_NEG
                    | OP_BIT_NOT
                    | OP_NOT
                    | OP_INC
                    | OP_DEC
                    | OP_LT
                    | OP_LE
                    | OP_GT
                    | OP_GE
                    | OP_EQ
                    | OP_NE
                    | OP_LOAD_SEQ
                    | OP_FORWARD_F64
            );
            if writes_dst {
                for (j, st) in stores.iter().enumerate() {
                    if st.idx_reg == inst.dst {
                        checked[j] = false;
                    }
                }
            }
        }
        assert!(terminated_end, "bytecode stream must end with DONE, RETURN, or BACKEDGE");
    }

    #[test]
    fn fixed_seed_valid_bytecode_generator_matches_x64_and_portable() {
        const SEED: u64 = 0x5EED_F344_0002_4501;
        const CASES: usize = 240;
        let mut rng = SplitMix64(SEED);

        let const_pool: [f64; 24] = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            2.0,
            3.0,
            7.0,
            8.0,
            15.0,
            31.0,
            32.0,
            0.5,
            1.5,
            2.5,
            254.5,
            255.5,
            f64::from_bits(1),
            f64::MIN_POSITIVE,
            2147483648.0,
            -2147483648.0,
            9223372036854774784.0,
            -9223372036854774784.0,
            f64::NAN,
            f64::INFINITY,
        ];
        let all_seq_kinds = [
            SEQ_F64,
            SEQ_U8,
            SEQ_I8,
            SEQ_U16,
            SEQ_I16,
            SEQ_U32,
            SEQ_I32,
            SEQ_F32,
            SEQ_U8_CLAMPED,
        ];

        let mut seen_opcodes = [false; (OP_RETURN as usize) + 1];
        let mut seen_exits = [false; 4];

        for case_idx in 0..CASES {
            // Build 3..=5 sequences: seq 0 is SEQ_F64 with defined bitmap, seq 1 is SEQ_F64 with defined==0,
            // remaining are random typed sequences covering all 9 SEQ_* kinds.
            let extra_seqs = 1 + rng.gen_range(3);
            let mut seqs = Vec::with_capacity(2 + extra_seqs);

            let len0 = 9 + rng.gen_range(16);
            let mut vals0 = vec![0.0f64; len0];
            let mut bits0 = vec![0u8; len0.div_ceil(8)];
            for i in 0..len0 {
                if rng.gen_range(4) != 0 {
                    vals0[i] = const_pool[rng.gen_range(18)];
                    bits0[i >> 3] |= 1u8 << (i & 7);
                }
            }
            seqs.push(SeqInit::f64_slice(&vals0, Some(bits0)));

            let len1 = 8 + rng.gen_range(12);
            let vals1: Vec<f64> = (0..len1)
                .map(|_| const_pool[rng.gen_range(18)])
                .collect();
            seqs.push(SeqInit::f64_slice(&vals1, None));

            for s in 0..extra_seqs {
                let kind = all_seq_kinds[(case_idx + s) % all_seq_kinds.len()];
                let len = 8 + rng.gen_range(12);
                let width = SeqInit::elem_width(kind);
                let bytes: Vec<u8> = (0..len * width)
                    .map(|_| (rng.next_u64() & 0xFF) as u8)
                    .collect();
                seqs.push(SeqInit::typed_bytes(kind, len, bytes));
            }

            // Initial registers:
            // r0 = i (0), r1 = limit (2..=20), r2..r10 = small values, r26..r42 = working regs
            let limit = (2 + rng.gen_range(18)) as f64;
            let mut init_regs = vec![0.0f64; 44];
            init_regs[0] = 0.0;
            init_regs[1] = limit;
            for r in 2..10 {
                init_regs[r] = const_pool[rng.gen_range(16)];
            }
            for r in 26..44 {
                init_regs[r] = const_pool[rng.gen_range(18)];
            }

            let mut code: Vec<BcInst> = Vec::new();
            // Loop header: r26 = r0 < r1; TEST_EXIT r26
            code.push(BcInst::new(OP_LT, 26, 0, 1, 0));
            code.push(BcInst::new(OP_TEST_EXIT, 0, 26, 0, 0));

            // Generate 8..=18 valid working instructions across registers 26..44
            let body_len = 8 + rng.gen_range(11);
            for _ in 0..body_len {
                let dst = (26 + rng.gen_range(18)) as u8;
                let a = if rng.gen_range(3) == 0 {
                    rng.gen_range(10) as u8
                } else {
                    (26 + rng.gen_range(18)) as u8
                };
                let b = if rng.gen_range(3) == 0 {
                    rng.gen_range(10) as u8
                } else {
                    (26 + rng.gen_range(18)) as u8
                };

                match rng.gen_range(29) {
                    0 => {
                        let cidx = rng.gen_range(const_pool.len()) as i32;
                        code.push(BcInst::new(OP_LOAD_CONST, dst, 0, 0, cidx));
                    }
                    1 => code.push(BcInst::new(OP_MOVE, dst, a, 0, 0)),
                    2 => code.push(BcInst::new(OP_ADD, dst, a, b, 0)),
                    3 => code.push(BcInst::new(OP_SUB, dst, a, b, 0)),
                    4 => code.push(BcInst::new(OP_MUL, dst, a, b, 0)),
                    5 => code.push(BcInst::new(OP_DIV, dst, a, b, 0)),
                    6 => code.push(BcInst::new(OP_REM, dst, a, b, 0)),
                    7 => code.push(BcInst::new(OP_POW, dst, a, b, 0)),
                    8 => code.push(BcInst::new(OP_BIT_AND, dst, a, b, 0)),
                    9 => code.push(BcInst::new(OP_BIT_OR, dst, a, b, 0)),
                    10 => code.push(BcInst::new(OP_BIT_XOR, dst, a, b, 0)),
                    11 => code.push(BcInst::new(OP_SHL, dst, a, b, 0)),
                    12 => code.push(BcInst::new(OP_SHR, dst, a, b, 0)),
                    13 => code.push(BcInst::new(OP_USHR, dst, a, b, 0)),
                    14 => code.push(BcInst::new(OP_NEG, dst, a, 0, 0)),
                    15 => code.push(BcInst::new(OP_BIT_NOT, dst, a, 0, 0)),
                    16 => code.push(BcInst::new(OP_NOT, dst, a, 0, 0)),
                    17 => code.push(BcInst::new(OP_INC, dst, a, 0, 0)),
                    18 => code.push(BcInst::new(OP_DEC, dst, a, 0, 0)),
                    19 => code.push(BcInst::new(OP_LT, dst, a, b, 0)),
                    20 => code.push(BcInst::new(OP_LE, dst, a, b, 0)),
                    21 => code.push(BcInst::new(OP_GT, dst, a, b, 0)),
                    22 => code.push(BcInst::new(OP_GE, dst, a, b, 0)),
                    23 => code.push(BcInst::new(OP_EQ, dst, a, b, 0)),
                    24 => code.push(BcInst::new(OP_NE, dst, a, b, 0)),
                    25 => {
                        // Forward conditional jump skipping one instruction
                        let j_pc = code.len();
                        code.push(BcInst::new(OP_JUMP_IF_FALSE, 0, a, 0, (j_pc + 2) as i32));
                        code.push(BcInst::new(OP_ADD, dst, a, b, 0));
                    }
                    26 => {
                        // Forward unconditional jump skipping an optional DONE/RETURN
                        let j_pc = code.len();
                        if rng.gen_range(2) == 0 {
                            code.push(BcInst::new(OP_JUMP, 0, 0, 0, (j_pc + 2) as i32));
                            code.push(BcInst::new(OP_DONE, 0, 0, 0, 0));
                        } else {
                            // Guarded early RETURN or DONE when i >= 3
                            code.push(BcInst::new(OP_LOAD_CONST, 27, 0, 0, 5)); // 3.0
                            code.push(BcInst::new(OP_GE, 28, 0, 27, 0));
                            let jif = code.len();
                            code.push(BcInst::new(OP_JUMP_IF_FALSE, 0, 28, 0, (jif + 2) as i32));
                            if rng.gen_range(2) == 0 {
                                code.push(BcInst::new(OP_RETURN, 0, a, 0, 0));
                            } else {
                                code.push(BcInst::new(OP_DONE, 0, 0, 0, 0));
                            }
                        }
                    }
                    27 => {
                        // Safe OP_LOAD_SEQ using masked index or edge index
                        let seq_idx = rng.gen_range(seqs.len()) as u8;
                        let idx_reg = if rng.gen_range(5) == 0 {
                            a // may trigger out-of-bounds / fractional / NaN deopt
                        } else {
                            code.push(BcInst::new(OP_LOAD_CONST, 27, 0, 0, 6)); // 7.0
                            code.push(BcInst::new(OP_BIT_AND, 28, 0, 27, 0));
                            28
                        };
                        code.push(BcInst::new(OP_LOAD_SEQ, dst, seq_idx, idx_reg, 0));
                    }
                    _ => {
                        // Occasional guarded SIDE_EXIT
                        if rng.gen_range(4) == 0 {
                            code.push(BcInst::new(OP_SIDE_EXIT, 0, a, 0, 0));
                        } else {
                            code.push(BcInst::new(OP_LOAD_CONST, 27, 0, 0, 0)); // 0.0 -> non-taken
                            code.push(BcInst::new(OP_SIDE_EXIT, 0, 27, 0, 0));
                        }
                    }
                }
            }

            // Straight-line deferred stores block (0..=8 stores, dedicated r10..r18 idx, r18..r26 val)
            let store_count = rng.gen_range(9); // 0..=8 (<= MAX_STORES)
            let mut stores = Vec::with_capacity(store_count);
            for j in 0..store_count {
                let seq_idx = rng.gen_range(seqs.len()) as u32;
                let idx_reg = (10 + j) as u8;
                let val_reg = (18 + j) as u8;

                // Pick valid index inside seq most of the time, occasionally an invalid one to test deopt
                if rng.gen_range(6) == 0 {
                    let cidx = rng.gen_range(const_pool.len()) as i32;
                    code.push(BcInst::new(OP_LOAD_CONST, idx_reg, 0, 0, cidx));
                } else {
                    // Use i & 7 (always < 8 <= seq.len), or 8 when len > 8 (to hit byte-1 bitmap!)
                    if seqs[seq_idx as usize].len > 8 && rng.gen_range(3) == 0 {
                        code.push(BcInst::new(OP_LOAD_CONST, idx_reg, 0, 0, 7)); // 8.0
                    } else {
                        code.push(BcInst::new(OP_LOAD_CONST, 27, 0, 0, 6)); // 7.0
                        code.push(BcInst::new(OP_BIT_AND, idx_reg, 0, 27, 0));
                    }
                }
                let src_val = (26 + rng.gen_range(18)) as u8;
                code.push(BcInst::new(OP_MOVE, val_reg, src_val, 0, 0));
                code.push(BcInst::new(OP_CHECK_INDEX, 0, seq_idx as u8, idx_reg, 0));

                stores.push(DeferredStore {
                    seq: seq_idx,
                    idx_reg,
                    val_reg,
                    _pad: 0,
                });

                // Emit OP_FORWARD_F64 against seq 0 or seq 1 (both SEQ_F64) using valid store mask
                if seqs[seq_idx as usize].kind == SEQ_F64 {
                    let mut mask = 0i32;
                    for (prev, prev_st) in stores.iter().enumerate() {
                        if prev_st.seq == seq_idx {
                            mask |= 1 << prev;
                        }
                    }
                    let probe_idx_reg = if rng.gen_range(2) == 0 {
                        idx_reg // likely hit
                    } else {
                        code.push(BcInst::new(OP_LOAD_CONST, 29, 0, 0, 7)); // 8.0 (tests miss on byte 1!)
                        29
                    };
                    let fwd_dst = (26 + rng.gen_range(18)) as u8;
                    code.push(BcInst::new(OP_FORWARD_F64, fwd_dst, seq_idx as u8, probe_idx_reg, mask));
                }
            }

            // Occasional SIDE_EXIT right before OP_COMMIT_STORES to test rollback of stores & bitmaps
            if !stores.is_empty() && rng.gen_range(5) == 0 {
                let pred_reg = (26 + rng.gen_range(18)) as u8;
                code.push(BcInst::new(OP_SIDE_EXIT, 0, pred_reg, 0, 0));
            }

            if !stores.is_empty() {
                code.push(BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0));
            }
            code.push(BcInst::new(OP_INC, 0, 0, 0, 0));
            code.push(BcInst::new(OP_BACKEDGE, 0, 0, 0, 0));

            let budget = (1 + rng.gen_range(24)) as u64;
            let completion_reg = if rng.gen_range(3) == 0 {
                -1
            } else {
                (26 + rng.gen_range(18)) as i32
            };

            validate_bytecode_program(&code, &const_pool, &seqs, &stores, budget, completion_reg);
            for inst in &code {
                seen_opcodes[inst.op as usize] = true;
            }

            let out = run_both_full(
                &format!("seeded_gen seed={SEED:#x} case={case_idx}"),
                &code,
                &const_pool,
                &init_regs,
                &seqs,
                &stores,
                budget,
                completion_reg,
                -42.25,
            );
            assert!(out.exit_status < 4, "invalid exit status {}", out.exit_status);
            seen_exits[out.exit_status as usize] = true;
        }

        for (op, &seen) in seen_opcodes.iter().enumerate() {
            assert!(seen, "fixed-seed generator never emitted opcode {op}");
        }
        for (exit, &seen) in seen_exits.iter().enumerate() {
            assert!(seen, "fixed-seed generator never observed exit status {exit}");
        }
    }

    #[test]
    fn a12_tail_dispatch_fusion_boundaries_guards_and_standalone_targets_match() {
        let subnormal_pos = f64::from_bits(1);
        let subnormal_neg = f64::from_bits(0x8000_0000_0000_0001);
        let custom_nan = f64::from_bits(0x7ff8_0000_0000_1234);

        // 1. (LT|LE) -> TEST_EXIT with next.a == cur.dst across edge values (false/NaN/±0/true),
        //    including exact 2-instruction buffer termination on false/NaN and self-clobbering dst.
        let cmp_edges = [
            f64::NEG_INFINITY,
            -2.0,
            subnormal_neg,
            -0.0,
            0.0,
            subnormal_pos,
            2.0,
            f64::INFINITY,
            f64::NAN,
        ];
        for &op in &[OP_LT, OP_LE] {
            let two_inst_end = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_TEST_EXIT, 0, 2, 0, 0),
            ];
            let with_body = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_TEST_EXIT, 0, 2, 0, 0),
                BcInst::new(OP_LOAD_CONST, 4, 0, 0, 0), // r4 = 77.0 if loop continues
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &a in &cmp_edges {
                for &b in &cmp_edges {
                    let expected = if op == OP_LT { a < b } else { a <= b };
                    let out = run_both_full(
                        &format!("a12 cmp->test_exit same_reg op={op} a={a:?} b={b:?}"),
                        &with_body,
                        &[77.0],
                        &[a, b, -123.5, 5.0, -1.0],
                        &[],
                        &[],
                        1,
                        2,
                        -99.0,
                    );
                    assert_eq!(out.exit_status, EXIT_FINISHED);
                    assert_eq!(out.iters_done, 0);
                    assert_eq!(
                        out.regs[2].to_bits(),
                        (if expected { 1.0f64 } else { 0.0f64 }).to_bits()
                    );
                    assert_eq!(out.completion_val.to_bits(), out.regs[2].to_bits());
                    assert_eq!(out.regs[4], if expected { 77.0 } else { -1.0 });

                    // On false/NaN, TEST_EXIT at the exact end of `code` must not read past it.
                    if !expected {
                        let out_end = run_both_full(
                            &format!("a12 cmp->test_exit exact_end op={op} a={a:?} b={b:?}"),
                            &two_inst_end,
                            &[],
                            &[a, b, f64::NAN],
                            &[],
                            &[],
                            1,
                            2,
                            -99.0,
                        );
                        assert_eq!(out_end.exit_status, EXIT_FINISHED);
                        assert_eq!(out_end.regs[2].to_bits(), 0.0f64.to_bits());
                        assert_eq!(out_end.completion_val.to_bits(), 0.0f64.to_bits());
                    }
                }
            }

            // Self-clobbering dst (dst == a and dst == b)
            for &(dst, a_val, b_val) in &[
                (0u8, 1.0, 2.0),
                (0u8, 2.0, 1.0),
                (1u8, 1.0, 2.0),
                (1u8, 2.0, 1.0),
                (0u8, f64::NAN, 1.0),
            ] {
                let code_self = [
                    BcInst::new(op, dst, 0, 1, 0),
                    BcInst::new(OP_TEST_EXIT, 0, dst, 0, 0),
                    BcInst::new(OP_LOAD_CONST, 3, 0, 0, 0),
                    BcInst::new(OP_DONE, 0, 0, 0, 0),
                ];
                let out = run_both_with_state(
                    &format!("a12 self_clobber op={op} dst={dst} a={a_val:?} b={b_val:?}"),
                    &code_self,
                    &[55.0],
                    &[a_val, b_val, 0.0, -1.0],
                    &[],
                    &[],
                    1,
                    dst as i32,
                );
                assert_eq!(out.exit_status, EXIT_FINISHED);
                let expected = if op == OP_LT { a_val < b_val } else { a_val <= b_val };
                assert_eq!(out.regs[3], if expected { 55.0 } else { -1.0 });
            }

            // 2. Negative guard: (LT|LE) -> TEST_EXIT where next.a != cur.dst
            let diff_reg = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_TEST_EXIT, 0, 3, 0, 0),
                BcInst::new(OP_LOAD_CONST, 4, 0, 0, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &(a, b) in &[(1.0, 5.0), (5.0, 5.0), (9.0, 5.0), (f64::NAN, 5.0)] {
                for &r3 in &[0.0, -0.0, f64::NAN, 1.0, -42.5, f64::INFINITY] {
                    let out = run_both_with_state(
                        &format!("a12 cmp->test_exit diff_reg op={op} a={a:?} b={b:?} r3={r3:?}"),
                        &diff_reg,
                        &[88.0],
                        &[a, b, -7.0, r3, -1.0],
                        &[],
                        &[],
                        1,
                        4,
                    );
                    let cmp_res = if op == OP_LT { a < b } else { a <= b };
                    let r3_truthy = r3 != 0.0 && !r3.is_nan();
                    assert_eq!(out.exit_status, EXIT_FINISHED);
                    assert_eq!(
                        out.regs[2].to_bits(),
                        (if cmp_res { 1.0f64 } else { 0.0f64 }).to_bits()
                    );
                    assert_eq!(out.regs[4], if r3_truthy { 88.0 } else { -1.0 });
                }
            }

            // 3. Fallback when (LT|LE) is followed by a non-TEST_EXIT opcode
            let fallback_code = [
                BcInst::new(op, 2, 0, 1, 0),
                BcInst::new(OP_ADD, 4, 2, 3, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            for &(a, b) in &[(1.0, 2.0), (2.0, 2.0), (3.0, 2.0), (f64::NAN, 2.0)] {
                let out = run_both_with_state(
                    &format!("a12 cmp->add fallback op={op} a={a:?} b={b:?}"),
                    &fallback_code,
                    &[],
                    &[a, b, 9.0, 10.0, 0.0],
                    &[],
                    &[],
                    1,
                    4,
                );
                assert_eq!(out.exit_status, EXIT_FINISHED);
                let expected = if op == OP_LT { a < b } else { a <= b };
                assert_eq!(out.regs[4], 10.0 + if expected { 1.0 } else { 0.0 });
            }
        }

        // 4. MOVE -> MOVE chain (bit-exact -0.0 and NaN payload, self-move) & MOVE -> BACKEDGE
        let move_chain = [
            BcInst::new(OP_MOVE, 1, 0, 0, 0),
            BcInst::new(OP_MOVE, 2, 1, 0, 0),
            BcInst::new(OP_MOVE, 3, 2, 0, 0),
            BcInst::new(OP_MOVE, 3, 3, 0, 0), // self-move
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        for &v in &[-0.0f64, 0.0, custom_nan, subnormal_neg, 1234.5] {
            let out = run_both_with_state(
                &format!("a12 move->move chain v={:#018x}", v.to_bits()),
                &move_chain,
                &[],
                &[v, 1.0, 2.0, 3.0],
                &[],
                &[],
                1,
                3,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[1].to_bits(), v.to_bits());
            assert_eq!(out.regs[2].to_bits(), v.to_bits());
            assert_eq!(out.regs[3].to_bits(), v.to_bits());
            assert_eq!(out.completion_val.to_bits(), v.to_bits());
        }

        let move_backedge = [
            BcInst::new(OP_MOVE, 1, 0, 0, 0),
            BcInst::new(OP_MOVE, 2, 1, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        for &budget in &[1u64, 2, 5] {
            let out = run_both_with_state(
                &format!("a12 move->move->backedge budget={budget}"),
                &move_backedge,
                &[],
                &[42.25, 0.0, 0.0],
                &[],
                &[],
                budget,
                2,
            );
            assert_eq!(out.exit_status, EXIT_BUDGET);
            assert_eq!(out.iters_done, budget);
            assert_eq!(out.completion_val, 42.25);
        }

        // 5. ADD -> ADD chain & full fused hot loop (LE->TEST_EXIT + ADD->ADD + ADD->MOVE + MOVE->MOVE + MOVE->BACKEDGE)
        let add_chain = [
            BcInst::new(OP_ADD, 2, 0, 1, 0),
            BcInst::new(OP_ADD, 3, 2, 0, 0),
            BcInst::new(OP_ADD, 3, 3, 1, 0),
            BcInst::new(OP_MOVE, 4, 3, 0, 0),
            BcInst::new(OP_RETURN, 0, 4, 0, 0),
        ];
        for &(a, b) in &[
            (1.5, 2.25),
            (-0.0, -0.0),
            (f64::INFINITY, f64::NEG_INFINITY),
            (subnormal_pos, subnormal_pos),
        ] {
            let out = run_both_with_state(
                &format!("a12 add->add->add->move->return a={a:?} b={b:?}"),
                &add_chain,
                &[],
                &[a, b, 0.0, 0.0, 0.0],
                &[],
                &[],
                1,
                -1,
            );
            assert_eq!(out.exit_status, EXIT_RETURN);
        }

        let hot_sum_loop = [
            BcInst::new(OP_LE, 3, 0, 1, 0),        // r3 = (i <= n)
            BcInst::new(OP_TEST_EXIT, 0, 3, 0, 0), // fused LE -> TEST_EXIT
            BcInst::new(OP_ADD, 4, 2, 0, 0),       // next_sum = sum + i
            BcInst::new(OP_ADD, 5, 0, 6, 0),       // fused ADD -> ADD: next_i = i + 1
            BcInst::new(OP_MOVE, 2, 4, 0, 0),      // fused ADD -> MOVE: sum = next_sum
            BcInst::new(OP_MOVE, 0, 5, 0, 0),      // fused MOVE -> MOVE: i = next_i
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),  // fused MOVE -> BACKEDGE
        ];
        let out_b1 = run_both_with_state(
            "a12 hot_sum_loop budget=1",
            &hot_sum_loop,
            &[],
            &[1.0, 250.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            &[],
            &[],
            1,
            2,
        );
        assert_eq!(out_b1.exit_status, EXIT_BUDGET);
        assert_eq!(out_b1.iters_done, 1);
        assert_eq!(out_b1.regs[2], 1.0);
        assert_eq!(out_b1.regs[0], 2.0);

        let out_full = run_both_with_state(
            "a12 hot_sum_loop full 1..=250",
            &hot_sum_loop,
            &[],
            &[1.0, 250.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            &[],
            &[],
            500,
            2,
        );
        assert_eq!(out_full.exit_status, EXIT_FINISHED);
        assert_eq!(out_full.iters_done, 250);
        assert_eq!(out_full.completion_val, 31375.0);
        assert_eq!(out_full.regs[3].to_bits(), 0.0f64.to_bits());

        // 6. Standalone jump-table targets remain intact when jumping straight onto the 2nd
        //    instruction of every fused pair (TEST_EXIT, MOVE, BACKEDGE, ADD).
        let jump_into_test_exit = [
            BcInst::new(OP_JUMP, 0, 0, 0, 2),      // pc 0 -> pc 2 (skip OP_LT at pc 1!)
            BcInst::new(OP_LT, 2, 0, 1, 0),        // pc 1: skipped
            BcInst::new(OP_TEST_EXIT, 0, 2, 0, 0), // pc 2: standalone TEST_EXIT on r2
            BcInst::new(OP_LOAD_CONST, 3, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        for &r2 in &[0.0, -0.0, f64::NAN, 1.0, -5.0] {
            let out = run_both_with_state(
                &format!("a12 standalone jump->TEST_EXIT r2={r2:?}"),
                &jump_into_test_exit,
                &[99.0],
                &[10.0, 1.0, r2, -1.0],
                &[],
                &[],
                1,
                3,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            let r2_truthy = r2 != 0.0 && !r2.is_nan();
            assert_eq!(out.regs[3], if r2_truthy { 99.0 } else { -1.0 });
        }

        // Jump straight onto 2nd ADD, 2nd MOVE, and BACKEDGE via OP_JUMP_IF_FALSE
        let jump_into_add_and_move = [
            BcInst::new(OP_JUMP_IF_FALSE, 0, 0, 0, 2), // if !r0 jump straight to pc 2 (2nd ADD)
            BcInst::new(OP_ADD, 1, 1, 2, 0),           // pc 1: skipped when r0 == 0
            BcInst::new(OP_ADD, 1, 1, 3, 0),           // pc 2: standalone ADD -> MOVE
            BcInst::new(OP_MOVE, 4, 1, 0, 0),          // pc 3
            BcInst::new(OP_JUMP_IF_FALSE, 0, 5, 0, 6), // if !r5 jump straight to pc 6 (BACKEDGE)
            BcInst::new(OP_MOVE, 4, 2, 0, 0),          // pc 5: skipped when r5 == 0
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 3),      // pc 6 -> pc 3 (standalone MOVE)
        ];
        let out_j1 = run_both_with_state(
            "a12 standalone jump->ADD and BACKEDGE->MOVE",
            &jump_into_add_and_move,
            &[],
            &[0.0, 10.0, 100.0, 5.0, 0.0, 0.0],
            &[],
            &[],
            2,
            4,
        );
        assert_eq!(out_j1.exit_status, EXIT_BUDGET);
        assert_eq!(out_j1.iters_done, 2);
        assert_eq!(out_j1.regs[1], 15.0);
        assert_eq!(out_j1.regs[4], 15.0);
    }

    #[test]
    fn loop_end_lt_le_native_and_portable_match_edge_semantics() {
        let run = |label: &str, op: u8, init: [f64; 3], budget: u64| -> ExecOutcome {
            let code = [
                BcInst::new(OP_ADD, 4, 4, 0, 0),
                BcInst::new(op, 0, 2, 1, 0),
            ];
            run_both_full(label, &code, &[], &init, &[], &[], budget, 0, -1.0)
        };
        let lt = run("lt sum 0..5", OP_LOOP_END_LT, [0.0, 5.0, 1.0], 100);
        assert_eq!(lt.exit_status, EXIT_FINISHED);
        assert_eq!(lt.iters_done, 5);
        assert_eq!(lt.regs[0].to_bits(), 5.0f64.to_bits());
        assert_eq!(lt.regs[4].to_bits(), 10.0f64.to_bits());
        assert_eq!(lt.completion_val.to_bits(), 5.0f64.to_bits());

        let le = run("le sum 0..=5", OP_LOOP_END_LE, [0.0, 5.0, 1.0], 100);
        assert_eq!(le.exit_status, EXIT_FINISHED);
        assert_eq!(le.iters_done, 6);
        assert_eq!(le.regs[0].to_bits(), 6.0f64.to_bits());
        assert_eq!(le.regs[4].to_bits(), 15.0f64.to_bits());
        assert_eq!(le.completion_val.to_bits(), 6.0f64.to_bits());

        let frac = run("lt fractional step", OP_LOOP_END_LT, [0.0, 3.0, 0.5], 100);
        assert_eq!(frac.exit_status, EXIT_FINISHED);
        assert_eq!(frac.iters_done, 6);
        assert_eq!(frac.regs[0].to_bits(), 3.0f64.to_bits());
        assert_eq!(frac.regs[4].to_bits(), 7.5f64.to_bits());

        let neg = run("lt negative step budget", OP_LOOP_END_LT, [5.0, 10.0, -1.0], 4);
        assert_eq!(neg.exit_status, EXIT_BUDGET);
        assert_eq!(neg.iters_done, 4);
        assert_eq!(neg.regs[0].to_bits(), 1.0f64.to_bits());
        assert_eq!(neg.regs[4].to_bits(), 14.0f64.to_bits());

        let nan_counter = run("lt nan counter", OP_LOOP_END_LT, [f64::NAN, 5.0, 1.0], 100);
        assert_eq!(nan_counter.exit_status, EXIT_FINISHED);
        assert_eq!(nan_counter.iters_done, 1);
        assert!(nan_counter.regs[0].is_nan());
        let nan_limit = run("le nan limit", OP_LOOP_END_LE, [0.0, f64::NAN, 1.0], 100);
        assert_eq!(nan_limit.exit_status, EXIT_FINISHED);
        assert_eq!(nan_limit.iters_done, 1);
        assert_eq!(nan_limit.regs[0].to_bits(), 1.0f64.to_bits());

        let overflow = run(
            "lt overflow",
            OP_LOOP_END_LT,
            [f64::MAX, 5.0, f64::MAX],
            100,
        );
        assert_eq!(overflow.exit_status, EXIT_FINISHED);
        assert_eq!(overflow.iters_done, 1);
        assert_eq!(overflow.regs[0].to_bits(), f64::INFINITY.to_bits());

        let neg_zero = run("lt -0", OP_LOOP_END_LT, [-0.0, 0.0, -0.0], 100);
        assert_eq!(neg_zero.exit_status, EXIT_FINISHED);
        assert_eq!(neg_zero.iters_done, 1);
        assert_eq!(neg_zero.regs[0].to_bits(), (-0.0f64).to_bits());

        let budget = run("lt budget exit", OP_LOOP_END_LT, [0.0, 10.0, 1.0], 3);
        assert_eq!(budget.exit_status, EXIT_BUDGET);
        assert_eq!(budget.iters_done, 3);
        assert_eq!(budget.regs[0].to_bits(), 3.0f64.to_bits());
        assert_eq!(budget.regs[4].to_bits(), 3.0f64.to_bits());
        assert_eq!(budget.completion_val.to_bits(), 3.0f64.to_bits());
    }

    #[test]
    fn check_load_seq_native_and_portable_match_bounds_defined_and_types() {
        let run = |label: &str,
                   guard_len: usize,
                   load: SeqInit,
                   idx: f64|
         -> ExecOutcome {
            let guard = SeqInit::f64_slice(&vec![0.0; guard_len], None);
            let seqs = [guard, load];
            let code = [
                BcInst::new(OP_CHECK_LOAD_SEQ, 5, 1, 0, 0),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            let init = [idx, 0.0, 0.0, 0.0, 0.0, -7.0];
            run_both_full(label, &code, &[], &init, &seqs, &[], 1, -1, -1.0)
        };
        for (idx, expected) in [(0.0f64, 10.0f64), (2.0, 30.0)] {
            let out = run(
                "check_load f64",
                3,
                SeqInit::f64_slice(&[10.0, 20.0, 30.0], None),
                idx,
            );
            assert_eq!(out.exit_status, EXIT_FINISHED);
            assert_eq!(out.regs[5].to_bits(), expected.to_bits());
        }
        for (label, idx) in [
            ("guard bounds", 3.0),
            ("negative", -1.0),
            ("fractional", 1.5),
            ("nan", f64::NAN),
            ("inf", f64::INFINITY),
        ] {
            let out = run(
                label,
                3,
                SeqInit::f64_slice(&[10.0, 20.0, 30.0], None),
                idx,
            );
            assert_eq!(out.exit_status, EXIT_DEOPT, "{label}");
            assert_eq!(out.regs[5].to_bits(), (-7.0f64).to_bits(), "{label}");
        }
        let short_guard = run(
            "short guard",
            2,
            SeqInit::f64_slice(&[10.0, 20.0, 30.0], None),
            2.0,
        );
        assert_eq!(short_guard.exit_status, EXIT_DEOPT);
        assert_eq!(short_guard.regs[5].to_bits(), (-7.0f64).to_bits());
        let short_load = run(
            "short load",
            4,
            SeqInit::f64_slice(&[10.0, 20.0, 30.0], None),
            3.0,
        );
        assert_eq!(short_load.exit_status, EXIT_DEOPT);
        assert_eq!(short_load.regs[5].to_bits(), (-7.0f64).to_bits());

        let holes = SeqInit::f64_slice(&[7.0, 8.0, 9.0, 10.0], Some(vec![0b0000_0101]));
        for (idx, expected) in [
            (0.0f64, Some(7.0f64)),
            (1.0, None),
            (2.0, Some(9.0)),
            (3.0, None),
        ] {
            let out = run("defined bitmap", 4, holes.clone(), idx);
            match expected {
                Some(v) => {
                    assert_eq!(out.exit_status, EXIT_FINISHED);
                    assert_eq!(out.regs[5].to_bits(), v.to_bits());
                }
                None => {
                    assert_eq!(out.exit_status, EXIT_DEOPT);
                    assert_eq!(out.regs[5].to_bits(), (-7.0f64).to_bits());
                }
            }
        }
        let typed = run(
            "typed u8",
            4,
            SeqInit::typed_bytes(SEQ_U8, 4, vec![1, 2, 3, 4]),
            3.0,
        );
        assert_eq!(typed.exit_status, EXIT_FINISHED);
        assert_eq!(typed.regs[5].to_bits(), 4.0f64.to_bits());
    }

    #[test]
    fn superinstructions_match_native_portable_and_deopt_on_bad_bitwise_operand() {
        let run_bit = |label: &str, x: f64| -> ExecOutcome {
            let code = [
                BcInst::new(OP_BIT_AND_IMM, 1, 0, 0, 0xff),
                BcInst::new(OP_DONE, 0, 0, 0, 0),
            ];
            run_both_full(label, &code, &[], &[x, -7.0], &[], &[], 1, -1, -1.0)
        };
        for (label, x, expected) in [
            ("bit imm 0x1ff", 0x1ff as f64, 255.0f64),
            ("bit imm fractional", 1.9, 1.0),
            ("bit imm negative", -1.0, 255.0),
        ] {
            let out = run_bit(label, x);
            assert_eq!(out.exit_status, EXIT_FINISHED, "{label}");
            assert_eq!(out.regs[1].to_bits(), expected.to_bits(), "{label}");
        }
        for (label, x) in [
            ("bit imm nan", f64::NAN),
            ("bit imm inf", f64::INFINITY),
            ("bit imm sentinel", 9223372036854775808.0),
        ] {
            let out = run_bit(label, x);
            assert_eq!(out.exit_status, EXIT_DEOPT, "{label}");
            assert_eq!(out.regs[1].to_bits(), (-7.0f64).to_bits(), "{label}");
        }

        let add_add = [
            BcInst::new(OP_ADD_ADD, 4, 0, 2, 3),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let out = run_both_full(
            "add add",
            &add_add,
            &[],
            &[1.0, -7.0, 2.5, 0.1],
            &[],
            &[],
            1,
            -1,
            -1.0,
        );
        assert_eq!(out.exit_status, EXIT_FINISHED);
        let expected = 1.0f64 + (2.5f64 + 0.1f64);
        assert_eq!(out.regs[4].to_bits(), expected.to_bits());
        let nan_out = run_both_full(
            "add add nan",
            &add_add,
            &[],
            &[1.0, -7.0, f64::NAN, 0.1],
            &[],
            &[],
            1,
            -1,
            -1.0,
        );
        assert_eq!(nan_out.exit_status, EXIT_FINISHED);
        assert!(nan_out.regs[4].is_nan());

        let add_and = [
            BcInst::new(OP_ADD_AND_IMM, 4, 0, 1, 3),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let ok = run_both_full(
            "add and imm",
            &add_and,
            &[],
            &[10.5, 3.9, 0.0, 0.0, -7.0],
            &[],
            &[],
            1,
            -1,
            -1.0,
        );
        assert_eq!(ok.exit_status, EXIT_FINISHED);
        assert_eq!(ok.regs[4].to_bits(), 13.5f64.to_bits());
        let bad = run_both_full(
            "add and imm deopt",
            &add_and,
            &[],
            &[10.5, f64::NAN, 0.0, 0.0, -7.0],
            &[],
            &[],
            1,
            -1,
            -1.0,
        );
        assert_eq!(bad.exit_status, EXIT_DEOPT);
        assert_eq!(bad.regs[4].to_bits(), (-7.0f64).to_bits());
    }
}
