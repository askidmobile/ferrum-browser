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
#[cfg(all(target_arch = "x86_64", windows))]
#[unsafe(no_mangle)]
extern "win64" fn ferrum_js_vm_fmod(a: f64, b: f64) -> f64 {
    a % b
}

#[cfg(all(target_arch = "x86_64", windows))]
#[unsafe(no_mangle)]
extern "win64" fn ferrum_js_vm_pow(a: f64, b: f64) -> f64 {
    crate::vm::bigints::numeric(crate::ast::JsBinOp::Pow, a, b)
}

#[cfg(all(target_arch = "x86_64", windows))]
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

#[cfg(any(test, not(all(target_arch = "x86_64", windows))))]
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

#[cfg(any(test, not(all(target_arch = "x86_64", windows))))]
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
#[cfg(all(target_arch = "x86_64", windows))]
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

#[cfg(all(target_arch = "x86_64", windows))]
unsafe extern "win64" {
    fn ferrum_js_vm_exec_x64(ctx: *mut VmExecCtx);
}

#[cfg(any(test, not(all(target_arch = "x86_64", windows))))]
#[inline]
fn js_truth(v: f64) -> bool {
    v != 0.0 && !v.is_nan()
}

#[cfg(any(test, not(all(target_arch = "x86_64", windows))))]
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

#[cfg(any(test, not(all(target_arch = "x86_64", windows))))]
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
/// `ferrum_js_vm_exec_x64`; used on non-Win64 targets and in equivalence tests).
///
/// # Safety
/// - All pointers in `ctx` (`code`, `regs`, `seqs`, `consts`, `stores`) and
///   jump targets / register indices (`< 128`) must be valid as produced by the compiler.
#[cfg(any(test, not(all(target_arch = "x86_64", windows))))]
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

/// Executes compiled bytecode using the x86-64 `global_asm!` direct-threaded VM
/// on Windows x64, or [`exec_bytecode_portable`] elsewhere.
///
/// # Safety
/// Same invariants as [`exec_bytecode_portable`].
#[inline]
pub unsafe fn exec_bytecode(ctx: &mut VmExecCtx) {
    #[cfg(all(target_arch = "x86_64", windows))]
    {
        // SAFETY: Validated `VmExecCtx` passed to ABI-compliant `ferrum_js_vm_exec_x64`.
        unsafe { ferrum_js_vm_exec_x64(ctx as *mut VmExecCtx) };
    }
    #[cfg(not(all(target_arch = "x86_64", windows)))]
    {
        // SAFETY: Validated `VmExecCtx`.
        unsafe { exec_bytecode_portable(ctx) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAS_NATIVE_X64_VM: bool = cfg!(all(target_arch = "x86_64", windows));

    #[derive(Clone, Debug)]
    struct SeqInit {
        bytes: Vec<u8>,
        len: usize,
        kind: u32,
        defined: Option<Vec<u8>>,
    }

    impl SeqInit {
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

    fn run_single(
        exec_fn: unsafe fn(&mut VmExecCtx),
        code: &[BcInst],
        consts: &[f64],
        init_regs: &[f64],
        seqs_init: &[SeqInit],
        stores: &[DeferredStore],
        budget: u64,
        completion_reg: i32,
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
            completion_val: 0.0,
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
        let portable = run_single(
            exec_bytecode_portable,
            code,
            consts,
            init_regs,
            seqs_init,
            stores,
            budget,
            completion_reg,
        );
        if HAS_NATIVE_X64_VM {
            let native = run_single(
                exec_bytecode,
                code,
                consts,
                init_regs,
                seqs_init,
                stores,
                budget,
                completion_reg,
            );
            assert_outcomes_match(label, &native, &portable);
            native
        } else {
            // Non-Win64 targets only compile `exec_bytecode_portable`; native comparison is skipped.
            portable
        }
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
        let mut buf_a = [0u8; 64];
        let mut buf_b = [0u8; 64];
        let mut f64_a = [0.0f64; 16];
        let mut f64_b = [0.0f64; 16];

        let seqs_a = [
            SeqDesc { ptr: buf_a.as_mut_ptr(), len: 64, kind: SEQ_U8, _pad: 0, defined: 0 },
            SeqDesc { ptr: f64_a.as_mut_ptr().cast(), len: 16, kind: SEQ_F64, _pad: 0, defined: 0 },
        ];
        let seqs_b = [
            SeqDesc { ptr: buf_b.as_mut_ptr(), len: 64, kind: SEQ_U8, _pad: 0, defined: 0 },
            SeqDesc { ptr: f64_b.as_mut_ptr().cast(), len: 16, kind: SEQ_F64, _pad: 0, defined: 0 },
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

        let mut regs_a = [0.0f64; REGISTERS];
        regs_a[1] = 64.0;
        regs_a[3] = 15.0;
        regs_a[4] = 255.0;
        let mut regs_b = regs_a;

        let mut ctx_a = VmExecCtx {
            code: code.as_ptr(),
            regs: regs_a.as_mut_ptr(),
            seqs: seqs_a.as_ptr(),
            consts: std::ptr::null(),
            stores: stores.as_ptr(),
            store_count: 2,
            exit_status: 99,
            budget_iters: 1000,
            iters_done: 0,
            completion_val: 0.0,
            completion_reg: 2,
            _pad: 0,
        };
        let mut ctx_b = VmExecCtx {
            code: code.as_ptr(),
            regs: regs_b.as_mut_ptr(),
            seqs: seqs_b.as_ptr(),
            consts: std::ptr::null(),
            stores: stores.as_ptr(),
            store_count: 2,
            exit_status: 99,
            budget_iters: 1000,
            iters_done: 0,
            completion_val: 0.0,
            completion_reg: 2,
            _pad: 0,
        };
        // SAFETY: Valid slices and bytecode indices.
        unsafe {
            exec_bytecode(&mut ctx_a);
            exec_bytecode_portable(&mut ctx_b);
        }
        assert_eq!(ctx_a.exit_status, EXIT_FINISHED);
        assert_eq!(ctx_a.exit_status, ctx_b.exit_status);
        assert_eq!(ctx_a.iters_done, 64);
        assert_eq!(ctx_a.completion_val, 2016.0);
        assert_eq!(buf_a, buf_b);
        assert_eq!(f64_a, f64_b);
    }
}
