//! x86-64 Direct-Threaded Bytecode VM Tier (JSC LLInt / LuaJIT style).
//!
//! Security & ABI Guarantees:
//! - **100% ACG-safe**: all executable handlers live in static in-binary `.text`
//!   via `core::arch::global_asm!`; ZERO runtime RWX / `VirtualAlloc` codegen.
//! - **PIC / ASLR-safe**: intra-function relative 32-bit jump table inside `.text`
//!   with zero dynamic relocations.
//! - **Windows x64 ABI**: preserves all callee-saved GP registers
//!   (`rbx, rbp, rdi, rsi, r12..r15`), uses only volatile `xmm0..xmm5` (never
//!   clobbers callee-saved `xmm6..xmm15`), and maintains 16-byte stack alignment
//!   + 32-byte shadow space before calling any slow-path helper (`fmod`/`pow`/clamped store).
//! - **Bit-exact JS semantics**: every opcode matches IEEE-754 `f64`, ECMAScript
//!   `ToInt32`/`ToUint32`, `NaN`/`-0.0`, and bounds/deopt semantics identically to
//!   [`exec_bytecode_portable`].

use core::mem::{offset_of, size_of};

pub const REGISTERS: usize = 128;

// Opcode table (must match `.L_vm_jt` in `global_asm!` 1-to-1).
#[allow(dead_code)]
pub const OP_DONE: u8 = 0;
#[allow(dead_code)]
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
#[allow(dead_code)]
pub const OP_INC: u8 = 18;
#[allow(dead_code)]
pub const OP_DEC: u8 = 19;
pub const OP_LT: u8 = 20;
pub const OP_LE: u8 = 21;
pub const OP_GT: u8 = 22;
pub const OP_GE: u8 = 23;
pub const OP_EQ: u8 = 24;
pub const OP_NE: u8 = 25;
#[allow(dead_code)]
pub const OP_JUMP: u8 = 26;
pub const OP_JUMP_IF_FALSE: u8 = 27;
pub const OP_SIDE_EXIT: u8 = 28;
pub const OP_TEST_EXIT: u8 = 29;
pub const OP_CHECK_INDEX: u8 = 30;
pub const OP_LOAD_SEQ: u8 = 31;
pub const OP_FORWARD_F64: u8 = 32;
pub const OP_COMMIT_STORES: u8 = 33;
pub const OP_BACKEDGE: u8 = 34;
#[allow(dead_code)]
pub const OP_RETURN: u8 = 35;

pub const EXIT_FINISHED: u32 = 0;
pub const EXIT_BUDGET: u32 = 1;
pub const EXIT_DEOPT: u32 = 2;
#[allow(dead_code)]
pub const EXIT_RETURN: u32 = 3;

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

/// 32-byte contiguous numeric sequence descriptor (`TypedArray`, snapshotted dense
/// `Array`, or read-only indexed object properties).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SeqDesc {
    pub ptr: *mut u8,
    pub len: usize,
    pub kind: u32,
    pub _pad: u32,
    /// Optional bitset for snapshotted dense arrays: bit i is set when slot i
    /// currently holds a Number. Zero means all slots are numeric.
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

/// Execution context shared between Rust and the x86-64 direct-threaded VM.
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
};

/// Slow-path helpers called from x86-64 assembly via Windows x64 ABI (never panic).
#[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
#[unsafe(no_mangle)]
extern "win64" fn ferrum_js_vm_fmod(a: f64, b: f64) -> f64 {
    a % b
}

#[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
#[unsafe(no_mangle)]
extern "win64" fn ferrum_js_vm_pow(a: f64, b: f64) -> f64 {
    crate::vm::bigints::numeric(crate::ast::JsBinOp::Pow, a, b)
}

#[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
#[unsafe(no_mangle)]
extern "win64" fn ferrum_js_vm_store_slow(seq: *const SeqDesc, idx: usize, val: f64) {
    // SAFETY: `seq` points to a validated `SeqDesc` and `idx < seq.len` was checked by OP_CHECK_INDEX.
    unsafe {
        let s = &*seq;
        store_seq_elem(s, idx, val);
    }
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

#[cfg(any(
    test,
    not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))
))]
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

#[cfg(any(
    test,
    not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))
))]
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

// Real x86-64 Direct-Threaded Bytecode VM (Windows x64 ABI, ACG-safe).
//
// Pinned registers across the entire dispatch loop:
// - `rbx`: `ctx: *mut VmExecCtx`
// - `rsi`: `code_base: *const BcInst`
// - `rdi`: `seqs: *const SeqDesc`
// - `r12`: `pc: *const BcInst`
// - `r13`: `jt: *const i32` (relative 32-bit jump table base)
// - `r14`: `regs: *mut f64`
// - `r15`: `budget_iters: u64`
// - `rbp`: callee-saved loop scratch (survives slow-path helper calls)
#[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl ferrum_js_vm_exec_x64",
    "ferrum_js_vm_exec_x64:",
    // Prologue: save all Win64 callee-saved GP registers + align stack & 32B shadow space.
    "push rbx",
    "push rbp",
    "push rdi",
    "push rsi",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "sub rsp, 40",

    "mov rbx, rcx",                   // rbx = ctx
    "mov rsi, qword ptr [rbx + 0]",   // rsi = code_base
    "mov r12, rsi",                   // r12 = pc = code_base
    "mov r14, qword ptr [rbx + 8]",   // r14 = regs
    "mov rdi, qword ptr [rbx + 16]",  // rdi = seqs
    "mov r15, qword ptr [rbx + 48]",  // r15 = budget_iters
    "lea r13, [rip + .L_vm_jt]",      // r13 = jump table base

    // Initial direct-threaded dispatch
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 0: OP_DONE ----
    ".p2align 4",
    ".L_op_done:",
    "mov dword ptr [rbx + 44], 0",
    "jmp .L_vm_epilogue",

    // ---- 1: OP_LOAD_CONST (dst = consts[imm]) ----
    ".p2align 4",
    ".L_op_load_const:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movsxd rdx, dword ptr [r12 + 4]",
    "mov rax, qword ptr [rbx + 24]",
    "movsd xmm0, qword ptr [rax + rdx*8]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 2: OP_MOVE (dst = a) ----
    ".p2align 4",
    ".L_op_move:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "mov rax, qword ptr [r14 + rdx*8]",
    "mov qword ptr [r14 + rcx*8], rax",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 3: OP_ADD (dst = a + b) ----
    ".p2align 4",
    ".L_op_add:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "addsd xmm0, qword ptr [r14 + r8*8]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 4: OP_SUB (dst = a - b) ----
    ".p2align 4",
    ".L_op_sub:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "subsd xmm0, qword ptr [r14 + r8*8]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 5: OP_MUL (dst = a * b) ----
    ".p2align 4",
    ".L_op_mul:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "mulsd xmm0, qword ptr [r14 + r8*8]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 6: OP_DIV (dst = a / b) ----
    ".p2align 4",
    ".L_op_div:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "divsd xmm0, qword ptr [r14 + r8*8]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 7: OP_REM (dst = fmod(a, b)) ----
    ".p2align 4",
    ".L_op_rem:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "movsd xmm1, qword ptr [r14 + r8*8]",
    "call ferrum_js_vm_fmod",
    "movzx ecx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 8: OP_POW (dst = pow(a, b)) ----
    ".p2align 4",
    ".L_op_pow:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "movsd xmm1, qword ptr [r14 + r8*8]",
    "call ferrum_js_vm_pow",
    "movzx ecx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 9: OP_BIT_AND ----
    ".p2align 4",
    ".L_op_bit_and:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "cvttsd2si rcx, qword ptr [r14 + r8*8]",
    "cmp rcx, r11",
    "je .L_vm_deopt",
    "and eax, ecx",
    "cvtsi2sd xmm0, eax",
    "movzx edx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rdx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 10: OP_BIT_OR ----
    ".p2align 4",
    ".L_op_bit_or:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "cvttsd2si rcx, qword ptr [r14 + r8*8]",
    "cmp rcx, r11",
    "je .L_vm_deopt",
    "or eax, ecx",
    "cvtsi2sd xmm0, eax",
    "movzx edx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rdx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 11: OP_BIT_XOR ----
    ".p2align 4",
    ".L_op_bit_xor:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "cvttsd2si rcx, qword ptr [r14 + r8*8]",
    "cmp rcx, r11",
    "je .L_vm_deopt",
    "xor eax, ecx",
    "cvtsi2sd xmm0, eax",
    "movzx edx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rdx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 12: OP_SHL ----
    ".p2align 4",
    ".L_op_shl:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "cvttsd2si rcx, qword ptr [r14 + r8*8]",
    "cmp rcx, r11",
    "je .L_vm_deopt",
    "shl eax, cl",
    "cvtsi2sd xmm0, eax",
    "movzx edx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rdx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 13: OP_SHR ----
    ".p2align 4",
    ".L_op_shr:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "cvttsd2si rcx, qword ptr [r14 + r8*8]",
    "cmp rcx, r11",
    "je .L_vm_deopt",
    "sar eax, cl",
    "cvtsi2sd xmm0, eax",
    "movzx edx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rdx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 14: OP_USHR ----
    ".p2align 4",
    ".L_op_ushr:",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "cvttsd2si rcx, qword ptr [r14 + r8*8]",
    "cmp rcx, r11",
    "je .L_vm_deopt",
    "mov eax, eax",
    "shr eax, cl",
    "cvtsi2sd xmm0, rax",
    "movzx edx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rdx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 15: OP_NEG ----
    ".p2align 4",
    ".L_op_neg:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "mov rax, qword ptr [r14 + rdx*8]",
    "xor rax, qword ptr [rip + .L_vm_signbit]",
    "mov qword ptr [r14 + rcx*8], rax",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 16: OP_BIT_NOT ----
    ".p2align 4",
    ".L_op_bit_not:",
    "movzx edx, byte ptr [r12 + 2]",
    "mov r11, qword ptr [rip + .L_vm_signbit]",
    "cvttsd2si rax, qword ptr [r14 + rdx*8]",
    "cmp rax, r11",
    "je .L_vm_deopt",
    "not eax",
    "cvtsi2sd xmm0, eax",
    "movzx ecx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 17: OP_NOT (truthiness negation: 1.0 if a==0 || is_nan, else 0.0) ----
    ".p2align 4",
    ".L_op_not:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "xorpd xmm1, xmm1",
    "ucomisd xmm0, xmm1",
    "sete al",
    "setp dl",
    "or al, dl",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 18: OP_INC (dst = a + 1.0) ----
    ".p2align 4",
    ".L_op_inc:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "addsd xmm0, qword ptr [rip + .L_vm_one]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 19: OP_DEC (dst = a - 1.0) ----
    ".p2align 4",
    ".L_op_dec:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "subsd xmm0, qword ptr [rip + .L_vm_one]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 20: OP_LT (b > a, NaN-safe) ----
    ".p2align 4",
    ".L_op_lt:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + r8*8]",
    "ucomisd xmm0, qword ptr [r14 + rdx*8]",
    "seta al",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 21: OP_LE (b >= a, NaN-safe) ----
    ".p2align 4",
    ".L_op_le:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + r8*8]",
    "ucomisd xmm0, qword ptr [r14 + rdx*8]",
    "setae al",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 22: OP_GT (a > b, NaN-safe) ----
    ".p2align 4",
    ".L_op_gt:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "ucomisd xmm0, qword ptr [r14 + r8*8]",
    "seta al",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 23: OP_GE (a >= b, NaN-safe) ----
    ".p2align 4",
    ".L_op_ge:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "ucomisd xmm0, qword ptr [r14 + r8*8]",
    "setae al",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 24: OP_EQ (a == b && !NaN) ----
    ".p2align 4",
    ".L_op_eq:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "ucomisd xmm0, qword ptr [r14 + r8*8]",
    "sete al",
    "setnp dl",
    "and al, dl",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 25: OP_NE (a != b || NaN) ----
    ".p2align 4",
    ".L_op_ne:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movzx edx, byte ptr [r12 + 2]",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "ucomisd xmm0, qword ptr [r14 + r8*8]",
    "setne al",
    "setp dl",
    "or al, dl",
    "movzx eax, al",
    "cvtsi2sd xmm0, eax",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 26: OP_JUMP (pc = code + imm * 8) ----
    ".p2align 4",
    ".L_op_jump:",
    "movsxd rax, dword ptr [r12 + 4]",
    "lea r12, [rsi + rax*8]",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 27: OP_JUMP_IF_FALSE (if !truth(a) pc = code + imm*8) ----
    ".p2align 4",
    ".L_op_jump_if_false:",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "xorpd xmm1, xmm1",
    "ucomisd xmm0, xmm1",
    "jp .L_jif_taken",
    "je .L_jif_taken",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",
    ".L_jif_taken:",
    "movsxd rax, dword ptr [r12 + 4]",
    "lea r12, [rsi + rax*8]",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 28: OP_SIDE_EXIT (if truth(a) deopt) ----
    ".p2align 4",
    ".L_op_side_exit:",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "xorpd xmm1, xmm1",
    "ucomisd xmm0, xmm1",
    "jp .L_side_ok",
    "jne .L_vm_deopt",
    ".L_side_ok:",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 29: OP_TEST_EXIT (if !truth(a) exit finished) ----
    ".p2align 4",
    ".L_op_test_exit:",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "xorpd xmm1, xmm1",
    "ucomisd xmm0, xmm1",
    "jp .L_op_done",
    "je .L_op_done",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 30: OP_CHECK_INDEX (validate 0 <= regs[b] < seqs[a].len and exact int) ----
    ".p2align 4",
    ".L_op_check_index:",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + r8*8]",
    "cvttsd2si rax, xmm0",
    "test rax, rax",
    "js .L_vm_deopt",
    "cvtsi2sd xmm1, rax",
    "ucomisd xmm0, xmm1",
    "jne .L_vm_deopt",
    "jp .L_vm_deopt",
    "movzx ecx, byte ptr [r12 + 2]",
    "shl rcx, 5",
    "cmp rax, qword ptr [rdi + rcx + 8]",
    "jae .L_vm_deopt",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 31: OP_LOAD_SEQ (dst = seqs[a][regs[b]]) ----
    ".p2align 4",
    ".L_op_load_seq:",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + r8*8]",
    "cvttsd2si rax, xmm0",
    "test rax, rax",
    "js .L_vm_deopt",
    "cvtsi2sd xmm1, rax",
    "ucomisd xmm0, xmm1",
    "jne .L_vm_deopt",
    "jp .L_vm_deopt",
    "movzx ecx, byte ptr [r12 + 2]",
    "shl rcx, 5",
    "cmp rax, qword ptr [rdi + rcx + 8]",
    "jae .L_vm_deopt",
    "mov r9, qword ptr [rdi + rcx + 0]",
    "mov edx, dword ptr [rdi + rcx + 16]",
    "test edx, edx",
    "jnz .L_load_typed",
    // Hot path: SEQ_F64 (Dense array / Properties / Float64Array)
    "mov r10, qword ptr [rdi + rcx + 24]",
    "test r10, r10",
    "jz .L_load_f64_ok",
    "mov r11d, eax",
    "shr r11d, 3",
    "movzx r11d, byte ptr [r10 + r11]",
    "mov ecx, eax",
    "and ecx, 7",
    "bt r11d, ecx",
    "jnc .L_vm_deopt",
    ".L_load_f64_ok:",
    "movsd xmm0, qword ptr [r9 + rax*8]",
    ".L_load_store_reg:",
    "movzx ecx, byte ptr [r12 + 1]",
    "movsd qword ptr [r14 + rcx*8], xmm0",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",
    ".L_load_typed:",
    "cmp edx, 1",
    "je .L_load_u8",
    "cmp edx, 5",
    "je .L_load_u32",
    "cmp edx, 6",
    "je .L_load_i32",
    "cmp edx, 8",
    "je .L_load_u8",
    "cmp edx, 2",
    "je .L_load_i8",
    "cmp edx, 3",
    "je .L_load_u16",
    "cmp edx, 4",
    "je .L_load_i16",
    "cmp edx, 7",
    "je .L_load_f32",
    "jmp .L_vm_deopt",
    ".L_load_u8:",
    "movzx eax, byte ptr [r9 + rax]",
    "cvtsi2sd xmm0, eax",
    "jmp .L_load_store_reg",
    ".L_load_i8:",
    "movsx eax, byte ptr [r9 + rax]",
    "cvtsi2sd xmm0, eax",
    "jmp .L_load_store_reg",
    ".L_load_u16:",
    "movzx eax, word ptr [r9 + rax*2]",
    "cvtsi2sd xmm0, eax",
    "jmp .L_load_store_reg",
    ".L_load_i16:",
    "movsx eax, word ptr [r9 + rax*2]",
    "cvtsi2sd xmm0, eax",
    "jmp .L_load_store_reg",
    ".L_load_u32:",
    "mov eax, dword ptr [r9 + rax*4]",
    "cvtsi2sd xmm0, rax",
    "jmp .L_load_store_reg",
    ".L_load_i32:",
    "movsxd rax, dword ptr [r9 + rax*4]",
    "cvtsi2sd xmm0, rax",
    "jmp .L_load_store_reg",
    ".L_load_f32:",
    "cvtss2sd xmm0, dword ptr [r9 + rax*4]",
    "jmp .L_load_store_reg",

    // ---- 32: OP_FORWARD_F64 (dst = forwarded or seqs[a][regs[b]], mask = imm) ----
    ".p2align 4",
    ".L_op_forward_f64:",
    "movzx r8d, byte ptr [r12 + 3]",
    "movsd xmm0, qword ptr [r14 + r8*8]",
    "cvttsd2si rax, xmm0",
    "test rax, rax",
    "js .L_vm_deopt",
    "cvtsi2sd xmm1, rax",
    "ucomisd xmm0, xmm1",
    "jne .L_vm_deopt",
    "jp .L_vm_deopt",
    "movzx r10d, byte ptr [r12 + 2]",
    "shl r10, 5",
    "cmp rax, qword ptr [rdi + r10 + 8]",
    "jae .L_vm_deopt",
    // Scan pending stores in reverse order for exact index match
    "mov ecx, dword ptr [rbx + 40]",  // store_count
    "mov r9, qword ptr [rbx + 32]",   // stores ptr
    "mov r11d, dword ptr [r12 + 4]",  // mask
    ".L_fwd_loop:",
    "dec ecx",
    "js .L_fwd_miss",
    "bt r11d, ecx",
    "jnc .L_fwd_loop",
    "movzx edx, byte ptr [r9 + rcx*8 + 4]", // store.idx_reg
    "ucomisd xmm0, qword ptr [r14 + rdx*8]",
    "jne .L_fwd_loop",
    "jp .L_fwd_loop",
    // Hit! Read store.val_reg
    "movzx edx, byte ptr [r9 + rcx*8 + 5]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "jmp .L_load_store_reg",
    ".L_fwd_miss:",
    "mov r9, qword ptr [rdi + r10 + 0]",
    "mov r11, qword ptr [rdi + r10 + 24]",
    "test r11, r11",
    "jz .L_fwd_f64_ok",
    "mov ecx, eax",
    "shr ecx, 3",
    "movzx ecx, byte ptr [r11 + rcx]",
    "mov r8d, eax",
    "and r8d, 7",
    "bt ecx, r8d",
    "jnc .L_vm_deopt",
    ".L_fwd_f64_ok:",
    "movsd xmm0, qword ptr [r9 + rax*8]",
    "jmp .L_load_store_reg",

    // ---- 33: OP_COMMIT_STORES ----
    ".p2align 4",
    ".L_op_commit_stores:",
    "xor ebp, ebp",
    ".L_cs_loop:",
    "cmp ebp, dword ptr [rbx + 40]",
    "jae .L_cs_done",
    "mov r9, qword ptr [rbx + 32]",
    "mov eax, dword ptr [r9 + rbp*8 + 0]",  // seq index
    "shl rax, 5",
    "lea rcx, [rdi + rax]",                 // rcx = &seqs[seq]
    "movzx edx, byte ptr [r9 + rbp*8 + 4]", // idx_reg
    "movzx r8d, byte ptr [r9 + rbp*8 + 5]", // val_reg
    "cvttsd2si rdx, qword ptr [r14 + rdx*8]", // idx (validated by OP_CHECK_INDEX)
    "movsd xmm0, qword ptr [r14 + r8*8]",   // val
    "mov r10, qword ptr [rcx + 0]",         // seq.ptr
    "mov r11d, dword ptr [rcx + 16]",       // seq.kind
    "test r11d, r11d",
    "jnz .L_cs_typed",
    // Fast path: SEQ_F64
    "movsd qword ptr [r10 + rdx*8], xmm0",
    "mov r9, qword ptr [rcx + 24]",
    "test r9, r9",
    "jz .L_cs_f64_done",
    "mov rax, rdx",
    "shr rax, 3",
    "mov ecx, edx",
    "and ecx, 7",
    "mov r8d, 1",
    "shl r8d, cl",
    "or byte ptr [r9 + rax], r8b",
    ".L_cs_f64_done:",
    "inc ebp",
    "jmp .L_cs_loop",
    ".L_cs_typed:",
    "cmp r11d, 1",
    "je .L_cs_u8",
    "cmp r11d, 5",
    "je .L_cs_u32",
    "cmp r11d, 6",
    "je .L_cs_u32",
    "cmp r11d, 7",
    "je .L_cs_f32",
    "cmp r11d, 2",
    "je .L_cs_u8",
    "cmp r11d, 3",
    "je .L_cs_u16",
    "cmp r11d, 4",
    "je .L_cs_u16",
    // SEQ_U8_CLAMPED or unknown -> slow helper
    ".L_cs_slow:",
    "movsd xmm2, xmm0",               // Win64 3rd arg (f64) = xmm2
    // rcx = seq ptr (1st arg), rdx = idx (2nd arg)
    "call ferrum_js_vm_store_slow",
    "inc ebp",
    "jmp .L_cs_loop",
    ".L_cs_u8:",
    "cvttsd2si rax, xmm0",
    "cmp rax, qword ptr [rip + .L_vm_signbit]",
    "je .L_cs_slow",
    "mov byte ptr [r10 + rdx], al",
    "inc ebp",
    "jmp .L_cs_loop",
    ".L_cs_u16:",
    "cvttsd2si rax, xmm0",
    "cmp rax, qword ptr [rip + .L_vm_signbit]",
    "je .L_cs_slow",
    "mov word ptr [r10 + rdx*2], ax",
    "inc ebp",
    "jmp .L_cs_loop",
    ".L_cs_u32:",
    "cvttsd2si rax, xmm0",
    "cmp rax, qword ptr [rip + .L_vm_signbit]",
    "je .L_cs_slow",
    "mov dword ptr [r10 + rdx*4], eax",
    "inc ebp",
    "jmp .L_cs_loop",
    ".L_cs_f32:",
    "cvtsd2ss xmm1, xmm0",
    "movss dword ptr [r10 + rdx*4], xmm1",
    "inc ebp",
    "jmp .L_cs_loop",
    ".L_cs_done:",
    "add r12, 8",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 34: OP_BACKEDGE (iters_done++, if --budget == 0 exit budget, else jump imm) ----
    ".p2align 4",
    ".L_op_backedge:",
    "inc qword ptr [rbx + 56]",
    "dec r15",
    "jz .L_vm_budget",
    "movsxd rax, dword ptr [r12 + 4]",
    "lea r12, [rsi + rax*8]",
    "movzx eax, byte ptr [r12]",
    "movsxd rax, dword ptr [r13 + rax*4]",
    "add rax, r13",
    "jmp rax",

    // ---- 35: OP_RETURN (completion_val = regs[a], exit_status = 3) ----
    ".p2align 4",
    ".L_op_return:",
    "movzx edx, byte ptr [r12 + 2]",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "movsd qword ptr [rbx + 64], xmm0",
    "mov dword ptr [rbx + 44], 3",
    "jmp .L_vm_epilogue",

    ".L_vm_budget:",
    "mov dword ptr [rbx + 44], 1",
    "jmp .L_vm_epilogue",

    ".L_vm_deopt:",
    "mov dword ptr [rbx + 44], 2",

    ".L_vm_epilogue:",
    // Persist completion register (if configured and not OP_RETURN)
    "mov eax, dword ptr [rbx + 44]",
    "cmp eax, 3",
    "je .L_vm_ret",
    "mov edx, dword ptr [rbx + 72]",
    "test edx, edx",
    "js .L_vm_ret",
    "movsd xmm0, qword ptr [r14 + rdx*8]",
    "movsd qword ptr [rbx + 64], xmm0",
    ".L_vm_ret:",
    "add rsp, 40",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rsi",
    "pop rdi",
    "pop rbp",
    "pop rbx",
    "ret",

    // Constants & PIC-safe relative 32-bit jump table in `.text` (zero relocations).
    ".p2align 3",
    ".L_vm_one:",
    ".quad 0x3ff0000000000000",
    ".L_vm_signbit:",
    ".quad 0x8000000000000000",
    ".p2align 2",
    ".L_vm_jt:",
    ".long .L_op_done - .L_vm_jt",
    ".long .L_op_load_const - .L_vm_jt",
    ".long .L_op_move - .L_vm_jt",
    ".long .L_op_add - .L_vm_jt",
    ".long .L_op_sub - .L_vm_jt",
    ".long .L_op_mul - .L_vm_jt",
    ".long .L_op_div - .L_vm_jt",
    ".long .L_op_rem - .L_vm_jt",
    ".long .L_op_pow - .L_vm_jt",
    ".long .L_op_bit_and - .L_vm_jt",
    ".long .L_op_bit_or - .L_vm_jt",
    ".long .L_op_bit_xor - .L_vm_jt",
    ".long .L_op_shl - .L_vm_jt",
    ".long .L_op_shr - .L_vm_jt",
    ".long .L_op_ushr - .L_vm_jt",
    ".long .L_op_neg - .L_vm_jt",
    ".long .L_op_bit_not - .L_vm_jt",
    ".long .L_op_not - .L_vm_jt",
    ".long .L_op_inc - .L_vm_jt",
    ".long .L_op_dec - .L_vm_jt",
    ".long .L_op_lt - .L_vm_jt",
    ".long .L_op_le - .L_vm_jt",
    ".long .L_op_gt - .L_vm_jt",
    ".long .L_op_ge - .L_vm_jt",
    ".long .L_op_eq - .L_vm_jt",
    ".long .L_op_ne - .L_vm_jt",
    ".long .L_op_jump - .L_vm_jt",
    ".long .L_op_jump_if_false - .L_vm_jt",
    ".long .L_op_side_exit - .L_vm_jt",
    ".long .L_op_test_exit - .L_vm_jt",
    ".long .L_op_check_index - .L_vm_jt",
    ".long .L_op_load_seq - .L_vm_jt",
    ".long .L_op_forward_f64 - .L_vm_jt",
    ".long .L_op_commit_stores - .L_vm_jt",
    ".long .L_op_backedge - .L_vm_jt",
    ".long .L_op_return - .L_vm_jt",
);

#[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
unsafe extern "win64" {
    fn ferrum_js_vm_exec_x64(ctx: *mut VmExecCtx);
}

#[cfg(any(
    test,
    not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))
))]
#[inline]
fn js_truth(v: f64) -> bool {
    v != 0.0 && !v.is_nan()
}

#[cfg(any(
    test,
    not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))
))]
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

#[cfg(any(
    test,
    not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))
))]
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
/// `ferrum_js_vm_exec_x64`; used on non-Win64 targets, under `portable-kernels`,
/// and in equivalence tests).
///
/// # Safety
/// - All pointers in `ctx` (`code`, `regs`, `seqs`, `consts`, `stores`) and
///   jump targets / register indices (`< 128`) must be valid as produced by the compiler.
#[cfg(any(
    test,
    not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))
))]
pub unsafe fn exec_bytecode_portable(ctx: &mut VmExecCtx) {
    let mut pc = 0usize;
    let mut budget = ctx.budget_iters;
    // SAFETY: Caller validates bytecode registers, constants, jump targets, and sequence pointers.
    unsafe {
        let regs = std::slice::from_raw_parts_mut(ctx.regs, REGISTERS);
        loop {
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
                OP_RETURN => {
                    ctx.completion_val = regs[a];
                    ctx.exit_status = EXIT_RETURN;
                    return;
                }
                _ => {
                    ctx.exit_status = EXIT_DEOPT;
                    break;
                }
            }
            pc += 1;
        }
        if ctx.completion_reg >= 0 {
            ctx.completion_val = regs[ctx.completion_reg as usize];
        }
    }
}

/// Returns `true` when [`exec_bytecode`] dispatches to the hand-written
/// Windows x64 `global_asm!` VM rather than [`exec_bytecode_portable`].
#[inline]
pub const fn uses_native_vm() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        windows,
        not(feature = "portable-kernels")
    ))
}

/// Executes compiled bytecode using the x86-64 `global_asm!` direct-threaded VM
/// on Windows x64 (unless `portable-kernels` is enabled), or
/// [`exec_bytecode_portable`] elsewhere.
///
/// # Safety
/// Same invariants as [`exec_bytecode_portable`].
#[inline]
pub unsafe fn exec_bytecode(ctx: &mut VmExecCtx) {
    #[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
    {
        // SAFETY: Validated `VmExecCtx` passed to ABI-compliant `ferrum_js_vm_exec_x64`.
        unsafe { ferrum_js_vm_exec_x64(ctx as *mut VmExecCtx) };
    }
    #[cfg(not(all(target_arch = "x86_64", windows, not(feature = "portable-kernels"))))]
    {
        // SAFETY: Validated `VmExecCtx`.
        unsafe { exec_bytecode_portable(ctx) };
    }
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
                    "[vm::asm_x64] note: native x64 VM unavailable on this target; \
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
                "[vm::asm_x64] native x64 VM is not enabled on this target/configuration; \
                 machine-vs-portable differential comparison is skipped"
            );
        }
        #[cfg(all(target_arch = "x86_64", windows, not(feature = "portable-kernels")))]
        assert!(
            HAS_NATIVE_X64_VM,
            "Windows x64 default build must exercise both native and portable VMs"
        );
        #[cfg(feature = "portable-kernels")]
        assert!(
            !HAS_NATIVE_X64_VM,
            "portable-kernels build must execute exec_bytecode_portable rather than native x64 VM"
        );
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
            assert!(inst.op <= OP_RETURN, "invalid opcode {} at pc {pc}", inst.op);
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
                OP_DONE | OP_RETURN => {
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
}
