//! Platform-isolated ABI boundary and static native backends for the numeric
//! loop bytecode VM used by `ferrum_js`.
//!
//! Design guarantees (§4.6):
//! - **Zero reverse dependency**: `ferrum_platform` defines only the `#[repr(C)]`
//!   ABI descriptors (`BcInst`, `SeqDesc`, `DeferredStore`, `VmHelpers`,
//!   `VmExecCtx`), opcode/exit/sequence constants, and static machine backends.
//!   JS-specific arithmetic/conversion helpers (`fmod`, `pow`, `store_slow`) are
//!   injected through [`VmHelpers`] using the target C ABI (`extern "C"`).
//! - **100% ACG-safe**: bytecode stays immutable data; no runtime RWX memory or
//!   JIT codegen is ever allocated.
//! - **Portable fallback**: when `portable-js-kernels` is enabled or on targets
//!   without a verified native backend (including AArch64 and non-Win64 targets),
//!   [`has_native_x64_vm`] returns `false` and [`try_exec_native`] returns
//!   `false` so the caller executes `exec_bytecode_portable`.

use core::mem::{offset_of, size_of};

#[cfg(all(
    target_arch = "x86_64",
    windows,
    not(feature = "portable-js-kernels")
))]
mod asm_x64;

pub const REGISTERS: usize = 128;

// Opcode table (must match `.L_vm_jt` in native backends 1-to-1).
pub const OP_DONE: u8 = 0;
pub const OP_LOAD_CONST: u8 = 1;
pub const OP_MOVE: u8 = 2;
pub const OP_ADD: u8 = 3;
pub const OP_SUB: u8 = 4;
pub const OP_MUL: u8 = 5;
pub const OP_DIV: u8 = 6;
pub const OP_REM: u8 = 7;
pub const OP_POW: u8 = 8;
pub const OP_BIT_AND: u8 = 9;
pub const OP_BIT_OR: u8 = 10;
pub const OP_BIT_XOR: u8 = 11;
pub const OP_SHL: u8 = 12;
pub const OP_SHR: u8 = 13;
pub const OP_USHR: u8 = 14;
pub const OP_NEG: u8 = 15;
pub const OP_BIT_NOT: u8 = 16;
pub const OP_NOT: u8 = 17;
pub const OP_INC: u8 = 18;
pub const OP_DEC: u8 = 19;
pub const OP_LT: u8 = 20;
pub const OP_LE: u8 = 21;
pub const OP_GT: u8 = 22;
pub const OP_GE: u8 = 23;
pub const OP_EQ: u8 = 24;
pub const OP_NE: u8 = 25;
pub const OP_JUMP: u8 = 26;
pub const OP_JUMP_IF_FALSE: u8 = 27;
pub const OP_SIDE_EXIT: u8 = 28;
pub const OP_TEST_EXIT: u8 = 29;
pub const OP_CHECK_INDEX: u8 = 30;
pub const OP_LOAD_SEQ: u8 = 31;
pub const OP_FORWARD_F64: u8 = 32;
pub const OP_COMMIT_STORES: u8 = 33;
pub const OP_BACKEDGE: u8 = 34;
pub const OP_RETURN: u8 = 35;
/// `OP_LOOP_END_LT dst, step, limit, target`: fused counted loop tail.
/// Adds `regs[step]` to the counter in `regs[dst]` (IEEE-754), increments
/// `iters_done`, charges one budget unit (exiting `EXIT_BUDGET` at zero) and
/// jumps to `target` when the updated counter is `< regs[limit]`; otherwise
/// finishes with `EXIT_FINISHED` (NaN compares false).
pub const OP_LOOP_END_LT: u8 = 36;
/// Same as `OP_LOOP_END_LT` with `<=` instead of `<`.
pub const OP_LOOP_END_LE: u8 = 37;
/// `OP_CHECK_LOAD_SEQ dst, seq, index_reg, guard_seq`: fused
/// `OP_CHECK_INDEX guard_seq, index_reg` + `OP_LOAD_SEQ seq, index_reg`.
/// Validates `index_reg` against `guard_seq.len`, then loads from `seq` with
/// its own bounds/defined checks into `dst`; any failure exits `EXIT_DEOPT`
/// without writing `dst`.
pub const OP_CHECK_LOAD_SEQ: u8 = 38;
/// `OP_BIT_AND_IMM dst, a, imm`: `dst = (ToInt32(regs[a]) & imm) as f64`
/// with the same non-representable deopt as `OP_BIT_AND`.
pub const OP_BIT_AND_IMM: u8 = 39;
/// `OP_ADD_ADD dst, a, b, c`: `dst = regs[a] + (regs[b] + regs[c])` with the
/// intermediate rounded before the outer addition; `c` is stored in `imm`.
pub const OP_ADD_ADD: u8 = 40;
/// `OP_ADD_AND_IMM dst, a, b, imm`: `dst = regs[a] + (ToInt32(regs[b]) & imm)`
/// with the same deopt as `OP_BIT_AND_IMM`.
pub const OP_ADD_AND_IMM: u8 = 41;

// Call protocol opcodes (range 48..=55 is reserved for numeric function
// frames; 36..=41 are counted-loop/checked-load/immediate extensions, 42..=47
// stay free).
/// `OP_CALL dst, arg_base, argc, callee_id`: copy `argc` arguments from
/// `regs[arg_base..]` into a new frame window, push a call frame and continue
/// at pc 0 of the callee. `callee_id` 0 means the current function (direct
/// self-recursion); other ids exit with `EXIT_DEOPT` for now.
pub const OP_CALL: u8 = 48;
/// `OP_RET reg`: return `regs[reg]` to the caller frame (`dst` of the frame)
/// or finish the invocation with `completion_val` / `EXIT_RETURN` at depth 0.
pub const OP_RET: u8 = 49;

pub const EXIT_FINISHED: u32 = 0;
pub const EXIT_BUDGET: u32 = 1;
pub const EXIT_DEOPT: u32 = 2;
pub const EXIT_RETURN: u32 = 3;
pub const EXIT_STACK_OVERFLOW: u32 = 4;

pub const SEQ_F64: u32 = 0;
pub const SEQ_U8: u32 = 1;
pub const SEQ_I8: u32 = 2;
pub const SEQ_U16: u32 = 3;
pub const SEQ_I16: u32 = 4;
pub const SEQ_U32: u32 = 5;
pub const SEQ_I32: u32 = 6;
pub const SEQ_F32: u32 = 7;
pub const SEQ_U8_CLAMPED: u32 = 8;

/// Fixed 8-byte bytecode instruction (8 instructions per 64-byte cache line).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BcInst {
    pub op: u8,
    pub dst: u8,
    pub a: u8,
    pub b: u8,
    pub imm: i32,
}

impl BcInst {
    #[inline]
    pub const fn new(op: u8, dst: u8, a: u8, b: u8, imm: i32) -> Self {
        Self { op, dst, a, b, imm }
    }
}

/// 32-byte contiguous numeric sequence descriptor (`TypedArray`, snapshotted
/// dense `Array`, or read-only indexed object properties).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SeqDesc {
    pub ptr: *mut u8,
    pub len: usize,
    pub kind: u32,
    pub _pad: u32,
    /// Optional bitset for snapshotted dense arrays: bit `i` is set when slot
    /// `i` currently holds a Number. Zero means all slots are numeric.
    pub defined: usize,
}

/// 8-byte deferred element store committed atomically at end of iteration.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DeferredStore {
    pub seq: u32,
    pub idx_reg: u8,
    pub val_reg: u8,
    pub _pad: u16,
}

/// Typed slow-path helper table supplied by the JS engine across the ABI
/// boundary (`extern "C"` matches Win64 ABI on Windows x64 and the platform C
/// ABI on all 64-bit targets). Helper bodies MUST NOT unwind/panic.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VmHelpers {
    pub fmod: extern "C" fn(f64, f64) -> f64,
    pub pow: extern "C" fn(f64, f64) -> f64,
    pub store_slow: unsafe extern "C" fn(*const SeqDesc, usize, f64),
}

/// One pushed numeric call frame (16 bytes): where the caller resumes and
/// which register receives the callee result. Frames live in a caller-owned
/// array pointed to by [`VmExecCtx::frames`], never on the native stack.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VmCallFrame {
    /// Caller instruction index to resume at after the callee returns.
    pub return_pc: u32,
    /// Caller register receiving the callee result.
    pub dst: u32,
    /// Reserved callee id (0 = current function); kept for future extensions.
    pub callee: u32,
    pub _pad: u32,
}

/// Execution context shared between the JS engine and native bytecode VM
/// backends.
#[repr(C)]
pub struct VmExecCtx {
    pub code: *const BcInst,
    pub regs: *mut f64,
    pub seqs: *const SeqDesc,
    pub consts: *const f64,
    pub stores: *const DeferredStore,
    pub store_count: u32,
    pub exit_status: u32,
    pub budget_iters: u64,
    pub iters_done: u64,
    pub completion_val: f64,
    pub completion_reg: i32,
    pub _pad: u32,
    pub helpers: *const VmHelpers,
    /// Frame array for `OP_CALL`/`OP_RET` (capacity `frame_limit`).
    pub frames: *mut VmCallFrame,
    /// Maximum number of simultaneously pushed call frames.
    pub frame_limit: u32,
    /// Current pushed frame depth; register window base is
    /// `regs + REGISTERS * frame_depth`.
    pub frame_depth: u32,
    /// Instruction index to start at / resume from (updated on every exit).
    pub resume_pc: u32,
    /// Step-budget units charged per `OP_CALL`.
    pub call_cost: u32,
    /// Remaining `budget_iters` at the last exit (for exact step accounting).
    pub budget_left: u64,
}

const _: () = {
    assert!(size_of::<BcInst>() == 8);
    assert!(offset_of!(BcInst, op) == 0);
    assert!(offset_of!(BcInst, dst) == 1);
    assert!(offset_of!(BcInst, a) == 2);
    assert!(offset_of!(BcInst, b) == 3);
    assert!(offset_of!(BcInst, imm) == 4);

    assert!(size_of::<SeqDesc>() == 32);
    assert!(offset_of!(SeqDesc, ptr) == 0);
    assert!(offset_of!(SeqDesc, len) == 8);
    assert!(offset_of!(SeqDesc, kind) == 16);
    assert!(offset_of!(SeqDesc, defined) == 24);

    assert!(size_of::<DeferredStore>() == 8);
    assert!(offset_of!(DeferredStore, seq) == 0);
    assert!(offset_of!(DeferredStore, idx_reg) == 4);
    assert!(offset_of!(DeferredStore, val_reg) == 5);

    assert!(size_of::<VmHelpers>() == 24);
    assert!(offset_of!(VmHelpers, fmod) == 0);
    assert!(offset_of!(VmHelpers, pow) == 8);
    assert!(offset_of!(VmHelpers, store_slow) == 16);

    assert!(size_of::<VmCallFrame>() == 16);
    assert!(offset_of!(VmCallFrame, return_pc) == 0);
    assert!(offset_of!(VmCallFrame, dst) == 4);
    assert!(offset_of!(VmCallFrame, callee) == 8);

    assert!(size_of::<VmExecCtx>() == 120);
    assert!(offset_of!(VmExecCtx, code) == 0);
    assert!(offset_of!(VmExecCtx, regs) == 8);
    assert!(offset_of!(VmExecCtx, seqs) == 16);
    assert!(offset_of!(VmExecCtx, consts) == 24);
    assert!(offset_of!(VmExecCtx, stores) == 32);
    assert!(offset_of!(VmExecCtx, store_count) == 40);
    assert!(offset_of!(VmExecCtx, exit_status) == 44);
    assert!(offset_of!(VmExecCtx, budget_iters) == 48);
    assert!(offset_of!(VmExecCtx, iters_done) == 56);
    assert!(offset_of!(VmExecCtx, completion_val) == 64);
    assert!(offset_of!(VmExecCtx, completion_reg) == 72);
    assert!(offset_of!(VmExecCtx, helpers) == 80);
    assert!(offset_of!(VmExecCtx, frames) == 88);
    assert!(offset_of!(VmExecCtx, frame_limit) == 96);
    assert!(offset_of!(VmExecCtx, frame_depth) == 100);
    assert!(offset_of!(VmExecCtx, resume_pc) == 104);
    assert!(offset_of!(VmExecCtx, call_cost) == 108);
    assert!(offset_of!(VmExecCtx, budget_left) == 112);
};

/// Returns `true` when the native Windows x64 direct-threaded bytecode VM
/// backend is compiled and active in this build.
#[inline]
pub const fn has_native_x64_vm() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        windows,
        not(feature = "portable-js-kernels")
    ))
}

/// Attempts to execute validated bytecode via the active native machine VM
/// backend. Returns `true` if a native backend executed `ctx`, or `false` if
/// no native backend is enabled (caller must execute its portable interpreter).
///
/// # Safety
/// - All pointers in `ctx` (`code`, `regs`, `seqs`, `consts`, `stores`,
///   `helpers`) must be valid for the duration of the call (`helpers` must be
///   non-null whenever any slow-path opcode is reachable; callers should always
///   provide a valid `&VmHelpers`).
/// - All opcodes (`<= OP_RETURN`, `OP_CALL`, `OP_RET`), register indices
///   (`< REGISTERS`), constant indices, jump targets, sequence bounds, and
///   deferred-store index checks must uphold the bytecode VM invariants.
/// - `ctx.budget_iters` must be `>= 1` if `OP_BACKEDGE` is reachable.
/// - If `OP_CALL` is reachable, `frames` must point to `frame_limit` valid
///   `VmCallFrame`s and the register buffer must hold `(frame_limit + 1) *
///   REGISTERS` `f64`s; `call_cost >= 1`.
#[inline]
pub unsafe fn try_exec_native(ctx: &mut VmExecCtx) -> bool {
    #[cfg(all(
        target_arch = "x86_64",
        windows,
        not(feature = "portable-js-kernels")
    ))]
    {
        debug_assert!(!ctx.helpers.is_null(), "VmExecCtx::helpers must be non-null");
        // SAFETY: Caller upholds all `VmExecCtx` invariants; `asm_x64::exec`
        // obeys Win64 ABI and reads helper pointers from `ctx.helpers`.
        unsafe { asm_x64::exec(ctx) };
        true
    }
    #[cfg(not(all(
        target_arch = "x86_64",
        windows,
        not(feature = "portable-js-kernels")
    )))]
    {
        let _ = ctx;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static FMOD_CALLS: Cell<u32> = const { Cell::new(0) };
        static POW_CALLS: Cell<u32> = const { Cell::new(0) };
        static STORE_SLOW_CALLS: Cell<u32> = const { Cell::new(0) };
        static LAST_SLOW_ARGS: Cell<(usize, usize, u64)> = const { Cell::new((0, 0, 0)) };
        static STACK_ALIGNED_OK: Cell<bool> = const { Cell::new(true) };
    }

    extern "C" fn test_fmod(a: f64, b: f64) -> f64 {
        let probe = [0u128; 1];
        if (probe.as_ptr() as usize) % 16 != 0 {
            STACK_ALIGNED_OK.set(false);
        }
        FMOD_CALLS.set(FMOD_CALLS.get() + 1);
        a % b
    }

    extern "C" fn test_pow(a: f64, b: f64) -> f64 {
        let probe = [0u128; 1];
        if (probe.as_ptr() as usize) % 16 != 0 {
            STACK_ALIGNED_OK.set(false);
        }
        POW_CALLS.set(POW_CALLS.get() + 1);
        a.powf(b)
    }

    unsafe extern "C" fn test_store_slow(seq: *const SeqDesc, idx: usize, val: f64) {
        let probe = [0u128; 1];
        if (probe.as_ptr() as usize) % 16 != 0 {
            STACK_ALIGNED_OK.set(false);
        }
        STORE_SLOW_CALLS.set(STORE_SLOW_CALLS.get() + 1);
        LAST_SLOW_ARGS.set((seq as usize, idx, val.to_bits()));
        // SAFETY: Test passes a valid `SeqDesc` and checked `idx < seq.len`.
        unsafe {
            let s = &*seq;
            match s.kind {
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
                SEQ_U8 => {
                    let b = if val.is_finite() {
                        (val.trunc() as i64) as u8
                    } else {
                        0u8
                    };
                    s.ptr.add(idx).write(b);
                }
                _ => {}
            }
        }
    }

    static TEST_HELPERS: VmHelpers = VmHelpers {
        fmod: test_fmod,
        pow: test_pow,
        store_slow: test_store_slow,
    };

    #[test]
    fn js_vm_abi_layout_and_backend_availability() {
        assert_eq!(size_of::<BcInst>(), 8);
        assert_eq!(size_of::<SeqDesc>(), 32);
        assert!(offset_of!(SeqDesc, defined) == 24);
        assert_eq!(size_of::<DeferredStore>(), 8);
        assert_eq!(size_of::<VmHelpers>(), 24);
        assert_eq!(size_of::<VmCallFrame>(), 16);
        assert_eq!(size_of::<VmExecCtx>(), 120);
        assert!(offset_of!(VmExecCtx, helpers) == 80);
        assert!(offset_of!(VmExecCtx, frames) == 88);
        assert!(offset_of!(VmExecCtx, frame_limit) == 96);
        assert!(offset_of!(VmExecCtx, frame_depth) == 100);
        assert!(offset_of!(VmExecCtx, resume_pc) == 104);
        assert!(offset_of!(VmExecCtx, call_cost) == 108);
        assert!(offset_of!(VmExecCtx, budget_left) == 112);

        let expected_native = cfg!(all(
            target_arch = "x86_64",
            windows,
            not(feature = "portable-js-kernels")
        ));
        assert_eq!(has_native_x64_vm(), expected_native);
    }

    #[test]
    fn native_vm_helpers_abi_stack_alignment_and_callee_saved_registers() {
        FMOD_CALLS.set(0);
        POW_CALLS.set(0);
        STORE_SLOW_CALLS.set(0);
        LAST_SLOW_ARGS.set((0, 0, 0));
        STACK_ALIGNED_OK.set(true);

        let mut clamped = [0u8; 4];
        let mut u8_buf = [0xAAu8; 4];
        let mut f64_buf = [0.0f64; 9];
        let mut defined_bits = [0xFFu8, 0x00u8];

        let seqs = [
            SeqDesc {
                ptr: clamped.as_mut_ptr(),
                len: clamped.len(),
                kind: SEQ_U8_CLAMPED,
                _pad: 0,
                defined: 0,
            },
            SeqDesc {
                ptr: u8_buf.as_mut_ptr(),
                len: u8_buf.len(),
                kind: SEQ_U8,
                _pad: 0,
                defined: 0,
            },
            SeqDesc {
                ptr: f64_buf.as_mut_ptr().cast(),
                len: f64_buf.len(),
                kind: SEQ_F64,
                _pad: 0,
                defined: defined_bits.as_mut_ptr() as usize,
            },
        ];

        // Deferred stores:
        // #0 -> SEQ_U8_CLAMPED[2] = 254.5 (direct slow helper -> 254)
        // #1 -> SEQ_U8[1] = NaN (cvttsd2si overflow -> slow helper -> 0)
        // #2 -> SEQ_F64[8] = pow(2, 5) + rem(10, 3) = 33.0 (sets defined bit 8 -> 0x01)
        let stores = [
            DeferredStore {
                seq: 0,
                idx_reg: 4,
                val_reg: 5,
                _pad: 0,
            },
            DeferredStore {
                seq: 1,
                idx_reg: 6,
                val_reg: 7,
                _pad: 0,
            },
            DeferredStore {
                seq: 2,
                idx_reg: 8,
                val_reg: 9,
                _pad: 0,
            },
        ];

        let consts = [10.0f64, 3.0, 2.0, 5.0, 2.0, 254.5, 1.0, f64::NAN, 8.0];
        let code = [
            BcInst::new(OP_LOAD_CONST, 0, 0, 0, 0), // r0 = 10.0
            BcInst::new(OP_LOAD_CONST, 1, 0, 0, 1), // r1 = 3.0
            BcInst::new(OP_REM, 10, 0, 1, 0),       // r10 = 10 % 3 = 1.0 (helpers.fmod)
            BcInst::new(OP_LOAD_CONST, 2, 0, 0, 2), // r2 = 2.0
            BcInst::new(OP_LOAD_CONST, 3, 0, 0, 3), // r3 = 5.0
            BcInst::new(OP_POW, 11, 2, 3, 0),       // r11 = 2**5 = 32.0 (helpers.pow)
            BcInst::new(OP_ADD, 9, 10, 11, 0),      // r9 = 33.0
            BcInst::new(OP_LOAD_CONST, 4, 0, 0, 4), // r4 = 2.0 (clamped idx)
            BcInst::new(OP_LOAD_CONST, 5, 0, 0, 5), // r5 = 254.5 (clamped val)
            BcInst::new(OP_LOAD_CONST, 6, 0, 0, 6), // r6 = 1.0 (u8 idx)
            BcInst::new(OP_LOAD_CONST, 7, 0, 0, 7), // r7 = NaN (u8 slow val)
            BcInst::new(OP_LOAD_CONST, 8, 0, 0, 8), // r8 = 8.0 (f64 idx)
            BcInst::new(OP_CHECK_INDEX, 0, 0, 4, 0),
            BcInst::new(OP_CHECK_INDEX, 0, 1, 6, 0),
            BcInst::new(OP_CHECK_INDEX, 0, 2, 8, 0),
            BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0),
            BcInst::new(OP_LOAD_SEQ, 12, 2, 8, 0),  // read newly defined f64[8] -> 33.0
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];

        let mut regs = [0.0f64; REGISTERS];
        let mut ctx = VmExecCtx {
            code: code.as_ptr(),
            regs: regs.as_mut_ptr(),
            seqs: seqs.as_ptr(),
            consts: consts.as_ptr(),
            stores: stores.as_ptr(),
            store_count: stores.len() as u32,
            exit_status: 99,
            budget_iters: 2,
            iters_done: 0,
            completion_val: 0.0,
            completion_reg: 12,
            _pad: 0,
            helpers: &TEST_HELPERS,
            frames: core::ptr::null_mut(),
            frame_limit: 0,
            frame_depth: 0,
            resume_pc: 0,
            call_cost: 0,
            budget_left: 0,
        };

        // Keep live values across the native call to check callee-saved preservation.
        let live_a = std::hint::black_box(0x1122_3344_5566_7788u64);
        let live_b = std::hint::black_box(0x8877_6655_4433_2211u64);
        let live_f = std::hint::black_box(std::f64::consts::PI);

        // SAFETY: All pointers, indices, bounds, and helpers are valid.
        let ran_native = unsafe { try_exec_native(&mut ctx) };
        assert_eq!(ran_native, has_native_x64_vm());
        assert_eq!(live_a, 0x1122_3344_5566_7788u64);
        assert_eq!(live_b, 0x8877_6655_4433_2211u64);
        assert_eq!(live_f.to_bits(), std::f64::consts::PI.to_bits());

        if !ran_native {
            assert_eq!(ctx.exit_status, 99);
            assert_eq!(FMOD_CALLS.get(), 0);
            assert_eq!(POW_CALLS.get(), 0);
            assert_eq!(STORE_SLOW_CALLS.get(), 0);
            return;
        }

        assert!(STACK_ALIGNED_OK.get(), "Win64 16-byte stack alignment violated in helper call");
        assert_eq!(ctx.exit_status, EXIT_BUDGET);
        assert_eq!(ctx.iters_done, 2);
        assert_eq!(ctx.completion_val, 33.0);
        assert_eq!(regs[10], 1.0);
        assert_eq!(regs[11], 32.0);
        assert_eq!(regs[12], 33.0);
        assert_eq!(FMOD_CALLS.get(), 2);
        assert_eq!(POW_CALLS.get(), 2);
        assert_eq!(STORE_SLOW_CALLS.get(), 4);
        assert_eq!(
            LAST_SLOW_ARGS.get(),
            (seqs.as_ptr().wrapping_add(1) as usize, 1usize, f64::NAN.to_bits())
        );
        assert_eq!(clamped[2], 254);
        assert_eq!(u8_buf[1], 0);
        assert_eq!(f64_buf[8], 33.0);
        assert_eq!(defined_bits, [0xFF, 0x01]);
    }

    #[cfg(windows)]
    #[test]
    fn native_vm_a12_fused_terminators_never_read_past_code_page() {
        use core::ffi::c_void;
        use core::ptr::null_mut;

        if !has_native_x64_vm() {
            return;
        }

        const MEM_COMMIT: u32 = 0x1000;
        const MEM_RESERVE: u32 = 0x2000;
        const MEM_RELEASE: u32 = 0x8000;
        const PAGE_NOACCESS: u32 = 0x01;
        const PAGE_READWRITE: u32 = 0x04;

        #[repr(C)]
        struct SystemInfo {
            arch_or_oem: u32,
            page_size: u32,
            min_addr: *mut c_void,
            max_addr: *mut c_void,
            active_proc_mask: usize,
            num_processors: u32,
            proc_type: u32,
            alloc_granularity: u32,
            proc_level: u16,
            proc_rev: u16,
        }

        unsafe extern "system" {
            fn GetSystemInfo(info: *mut SystemInfo);
            fn VirtualAlloc(
                addr: *mut c_void,
                size: usize,
                alloc_type: u32,
                protect: u32,
            ) -> *mut c_void;
            fn VirtualProtect(
                addr: *mut c_void,
                size: usize,
                new_protect: u32,
                old_protect: *mut u32,
            ) -> i32;
            fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
        }

        struct GuardedCodePage {
            base: *mut u8,
            rw: *mut u8,
            page_size: usize,
        }

        impl GuardedCodePage {
            fn new() -> Self {
                let mut info = SystemInfo {
                    arch_or_oem: 0,
                    page_size: 0,
                    min_addr: null_mut(),
                    max_addr: null_mut(),
                    active_proc_mask: 0,
                    num_processors: 0,
                    proc_type: 0,
                    alloc_granularity: 0,
                    proc_level: 0,
                    proc_rev: 0,
                };
                // SAFETY: `info` is a valid writable `SystemInfo`.
                unsafe { GetSystemInfo(&mut info) };
                let page_size = (info.page_size as usize).max(4096);
                let total = page_size * 3;
                // SAFETY: Allocate [NOACCESS][READWRITE][NOACCESS].
                let base = unsafe {
                    VirtualAlloc(null_mut(), total, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
                } as *mut u8;
                assert!(!base.is_null(), "VirtualAlloc failed");
                let mut old = 0u32;
                // SAFETY: Protect leading and trailing guard pages with PAGE_NOACCESS.
                let ok1 = unsafe {
                    VirtualProtect(base as *mut c_void, page_size, PAGE_NOACCESS, &mut old)
                };
                let ok2 = unsafe {
                    VirtualProtect(
                        base.add(page_size * 2) as *mut c_void,
                        page_size,
                        PAGE_NOACCESS,
                        &mut old,
                    )
                };
                assert!(ok1 != 0 && ok2 != 0, "VirtualProtect failed");
                Self {
                    base,
                    rw: unsafe { base.add(page_size) },
                    page_size,
                }
            }

            fn run_at_page_end(
                &self,
                code: &[BcInst],
                init_regs: &[f64],
                budget_iters: u64,
                completion_reg: i32,
            ) -> (u32, u64, f64, [f64; REGISTERS]) {
                let byte_len = core::mem::size_of_val(code);
                assert!(byte_len <= self.page_size && byte_len % align_of::<BcInst>() == 0);
                // Place `code` flush against the trailing PAGE_NOACCESS guard page:
                // any read of even 1 byte past the last instruction faults immediately.
                let code_ptr = unsafe { self.rw.add(self.page_size - byte_len) as *mut BcInst };
                unsafe {
                    core::ptr::copy_nonoverlapping(code.as_ptr(), code_ptr, code.len());
                }
                let mut regs = [0.0f64; REGISTERS];
                regs[..init_regs.len()].copy_from_slice(init_regs);
                let mut ctx = VmExecCtx {
                    code: code_ptr as *const BcInst,
                    regs: regs.as_mut_ptr(),
                    seqs: core::ptr::null(),
                    consts: core::ptr::null(),
                    stores: core::ptr::null(),
                    store_count: 0,
                    exit_status: 99,
                    budget_iters,
                    iters_done: 0,
                    completion_val: -1.0,
                    completion_reg,
                    _pad: 0,
                    helpers: &TEST_HELPERS,
                    frames: core::ptr::null_mut(),
                    frame_limit: 0,
                    frame_depth: 0,
                    resume_pc: 0,
                    call_cost: 0,
                    budget_left: 0,
                };
                // SAFETY: `code_ptr` points to valid `BcInst`s inside the RW page and all
                // sequences below terminate at or before the last instruction.
                let ran = unsafe { try_exec_native(&mut ctx) };
                assert!(ran);
                (ctx.exit_status, ctx.iters_done, ctx.completion_val, regs)
            }
        }

        impl Drop for GuardedCodePage {
            fn drop(&mut self) {
                // SAFETY: `self.base` was allocated by `VirtualAlloc`.
                unsafe {
                    let _ = VirtualFree(self.base as *mut c_void, 0, MEM_RELEASE);
                }
            }
        }

        let gp = GuardedCodePage::new();

        // 1. Fused LT -> TEST_EXIT (next.a == cur.dst) on false/NaN/±0: must exit without over-read.
        let lt_same = [
            BcInst::new(OP_LT, 2, 0, 1, 0),
            BcInst::new(OP_TEST_EXIT, 0, 2, 0, 0),
        ];
        for (a, b) in [
            (5.0, 5.0),
            (9.0, 2.0),
            (-0.0, 0.0),
            (0.0, -0.0),
            (f64::NAN, 1.0),
            (1.0, f64::NAN),
            (f64::NAN, f64::NAN),
        ] {
            let (st, iters, comp, regs) = gp.run_at_page_end(&lt_same, &[a, b, 99.0], 1, 2);
            assert_eq!(st, EXIT_FINISHED);
            assert_eq!(iters, 0);
            assert_eq!(comp.to_bits(), 0.0f64.to_bits());
            assert_eq!(regs[2].to_bits(), 0.0f64.to_bits());
        }

        // 2. Fused LE -> TEST_EXIT (next.a == cur.dst) on false/NaN: must exit without over-read.
        let le_same = [
            BcInst::new(OP_LE, 2, 0, 1, 0),
            BcInst::new(OP_TEST_EXIT, 0, 2, 0, 0),
        ];
        for (a, b) in [(6.0, 5.0), (f64::NAN, 1.0), (1.0, f64::NAN)] {
            let (st, iters, comp, regs) = gp.run_at_page_end(&le_same, &[a, b, 99.0], 1, 2);
            assert_eq!(st, EXIT_FINISHED);
            assert_eq!(iters, 0);
            assert_eq!(comp.to_bits(), 0.0f64.to_bits());
            assert_eq!(regs[2].to_bits(), 0.0f64.to_bits());
        }

        // 3. Negative guard: (LT|LE) -> TEST_EXIT where next.a != cur.dst, comparison true but r3 falsy.
        let lt_diff = [
            BcInst::new(OP_LT, 2, 0, 1, 0),
            BcInst::new(OP_TEST_EXIT, 0, 3, 0, 0),
        ];
        let le_diff = [
            BcInst::new(OP_LE, 2, 0, 1, 0),
            BcInst::new(OP_TEST_EXIT, 0, 3, 0, 0),
        ];
        for r3 in [0.0, -0.0, f64::NAN] {
            let (st, _, comp, regs) = gp.run_at_page_end(&lt_diff, &[1.0, 5.0, -7.0, r3], 1, 2);
            assert_eq!(st, EXIT_FINISHED);
            assert_eq!(comp.to_bits(), 1.0f64.to_bits());
            assert_eq!(regs[2].to_bits(), 1.0f64.to_bits());

            let (st, _, comp, regs) = gp.run_at_page_end(&le_diff, &[5.0, 5.0, -7.0, r3], 1, 2);
            assert_eq!(st, EXIT_FINISHED);
            assert_eq!(comp.to_bits(), 1.0f64.to_bits());
            assert_eq!(regs[2].to_bits(), 1.0f64.to_bits());
        }

        // 4. MOVE -> BACKEDGE hitting budget=1, MOVE -> DONE, ADD -> DONE/RETURN flush at page end.
        let move_backedge = [
            BcInst::new(OP_MOVE, 1, 0, 0, 0),
            BcInst::new(OP_BACKEDGE, 0, 0, 0, 0),
        ];
        let (st, iters, comp, regs) = gp.run_at_page_end(&move_backedge, &[42.5, 0.0], 1, 1);
        assert_eq!(st, EXIT_BUDGET);
        assert_eq!(iters, 1);
        assert_eq!(comp, 42.5);
        assert_eq!(regs[1], 42.5);

        let move_done = [
            BcInst::new(OP_MOVE, 1, 0, 0, 0),
            BcInst::new(OP_DONE, 0, 0, 0, 0),
        ];
        let (st, _, comp, _) = gp.run_at_page_end(&move_done, &[-0.0, 1.0], 1, 1);
        assert_eq!(st, EXIT_FINISHED);
        assert_eq!(comp.to_bits(), (-0.0f64).to_bits());

        let add_return = [
            BcInst::new(OP_ADD, 2, 0, 1, 0),
            BcInst::new(OP_RETURN, 0, 2, 0, 0),
        ];
        let (st, _, comp, _) = gp.run_at_page_end(&add_return, &[19.5, 22.5, 0.0], 1, -1);
        assert_eq!(st, EXIT_RETURN);
        assert_eq!(comp, 42.0);
    }
}
