//! Pure-Rust baseline x86-64 JIT compiler for `BcInst` numeric bytecode
//! (`JS-16` / `P0-01`).
//!
//! Guarantees:
//! - Zero external crates and zero inline assembly / `std::arch` / `target_arch`
//!   in `ferrum_js`: machine-code bytes are emitted portably as a `Vec<u8>`,
//!   then handed to [`ferrum_platform::jit_mem::JitCode`] (strict W^X: RW -> RX).
//! - **Pure leaf Win64 ABI**: emitted functions never make indirect calls,
//!   never touch stack shadow space, and preserve all Win64 callee-saved
//!   registers (`rbx`, `rsi`, `rdi`, `r12`, `r13`). Struct offsets are derived
//!   at compile time via `core::mem::offset_of!`.
//! - **Graceful fallback**: unsupported opcodes, oversized code,
//!   non-Win64 targets, `portable-kernels`, or ACG-blocked processes
//!   (`ERROR_DYNAMIC_CODE_BLOCKED`) fall back cleanly to
//!   [`crate::vm::numeric_vm::exec_bytecode_portable`].

use crate::vm::numeric_vm::{
    exec_bytecode_portable, BcInst, EXIT_BUDGET, EXIT_DEOPT, EXIT_FINISHED, EXIT_RETURN,
    OP_ADD, OP_ADD_ADD, OP_ADD_AND_IMM, OP_BACKEDGE, OP_BIT_AND, OP_BIT_AND_IMM, OP_BIT_NOT,
    OP_BIT_OR, OP_BIT_XOR, OP_DEC, OP_DIV, OP_DONE, OP_EQ, OP_GE, OP_GT, OP_INC, OP_JUMP,
    OP_JUMP_IF_FALSE, OP_LE, OP_LOAD_CONST, OP_LOOP_END_LE, OP_LOOP_END_LT, OP_LT, OP_MOVE,
    OP_MUL, OP_NE, OP_NEG, OP_NOT, OP_RETURN, OP_SHL, OP_SHR, OP_SIDE_EXIT, OP_SUB, OP_TEST_EXIT,
    OP_USHR, REGISTERS, VmExecCtx,
};
use core::mem::offset_of;
use ferrum_platform::jit_mem::{JitCode, JitMemError};

/// Maximum number of `BcInst` instructions compiled into one baseline JIT unit.
pub const MAX_JIT_INSTS: usize = 2048;

/// Why a bytecode unit could not be compiled/executed by the baseline JIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitReject {
    EmptyCode,
    TooLarge,
    UnsupportedOpcode(u8),
    InvalidRegister(u8),
    InvalidConst(i32),
    InvalidTarget(i32),
    JumpOverflow,
    PortableForced,
    Memory(JitMemError),
}

impl From<JitMemError> for JitReject {
    fn from(err: JitMemError) -> Self {
        Self::Memory(err)
    }
}

/// Machine-code bytes produced by the pure-Rust x86-64 baseline emitter.
#[derive(Debug, Clone)]
pub struct EmittedX64 {
    bytes: Vec<u8>,
    consts_len: usize,
    inst_count: usize,
}

impl EmittedX64 {
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[inline]
    pub fn inst_count(&self) -> usize {
        self.inst_count
    }

    /// Seals emitted bytes into strict W^X RX memory via `ferrum_platform::jit_mem`.
    pub fn seal(&self) -> Result<CompiledJit, JitReject> {
        if cfg!(feature = "portable-kernels") {
            return Err(JitReject::PortableForced);
        }
        let code = JitCode::from_bytes(&self.bytes)?;
        Ok(CompiledJit {
            code,
            consts_min: self.consts_len,
            inst_count: self.inst_count,
        })
    }
}

/// Sealed, executable W^X baseline JIT kernel for a validated `BcInst` program.
#[derive(Debug)]
pub struct CompiledJit {
    code: JitCode,
    consts_min: usize,
    inst_count: usize,
}

impl CompiledJit {
    /// Compiles and seals `code` into W^X RX memory.
    pub fn compile(code: &[BcInst], consts_len: usize) -> Result<Self, JitReject> {
        let emitted = emit_x64_win64(code, consts_len)?;
        if cfg!(feature = "portable-kernels") {
            return Err(JitReject::PortableForced);
        }
        let mem = JitCode::from_bytes(emitted.bytes())?;
        Ok(Self {
            code: mem,
            consts_min: consts_len,
            inst_count: emitted.inst_count,
        })
    }

    #[inline]
    pub fn code_bytes(&self) -> usize {
        self.code.len()
    }

    #[inline]
    pub fn inst_count(&self) -> usize {
        self.inst_count
    }

    /// Executes the sealed machine-code kernel on `ctx`, returning `false`
    /// when `ctx` requires interpreter entry (non-zero `frame_depth`/`resume_pc`
    /// or zero `budget_iters`).
    ///
    /// # Safety
    /// - Caller must uphold the same `VmExecCtx` invariants as
    ///   [`exec_bytecode_portable`], and `ctx.consts` must contain at least the
    ///   `consts_len` passed to [`Self::compile`].
    pub unsafe fn try_run(&self, ctx: &mut VmExecCtx) -> bool {
        if !ferrum_platform::jit_mem::target_supports_wx()
            || cfg!(feature = "portable-kernels")
            || ctx.frame_depth != 0
            || ctx.resume_pc != 0
            || ctx.budget_iters == 0
            || ctx.regs.is_null()
            || (self.consts_min > 0 && ctx.consts.is_null())
        {
            return false;
        }
        let Some(entry) = self.code.code_addr(0) else {
            return false;
        };
        // SAFETY: `emit_x64_win64` emits a valid Win64 ABI leaf function taking
        // `*mut VmExecCtx` in `rcx`, saving/restoring `rbx, rsi, rdi, r12, r13`,
        // and validating every register, constant, and jump offset at compile time.
        let func: unsafe extern "C" fn(*mut VmExecCtx) = unsafe { std::mem::transmute(entry) };
        unsafe { func(ctx as *mut VmExecCtx) };
        true
    }
}

/// Compiles `code` with the baseline JIT when eligible and runs it on `ctx`,
/// falling back cleanly to [`exec_bytecode_portable`] on any rejection or
/// runtime guard mismatch.
///
/// # Safety
/// Same invariants as [`exec_bytecode_portable`].
pub unsafe fn run_with_jit_or_portable(
    ctx: &mut VmExecCtx,
    code: &[BcInst],
    consts_len: usize,
) -> Result<usize, JitReject> {
    match CompiledJit::compile(code, consts_len) {
        Ok(jit) => {
            let bytes = jit.code_bytes();
            // SAFETY: Caller upholds `VmExecCtx` invariants.
            if unsafe { jit.try_run(ctx) } {
                Ok(bytes)
            } else {
                unsafe { exec_bytecode_portable(ctx) };
                Ok(0)
            }
        }
        Err(reason) => {
            // SAFETY: Caller upholds `VmExecCtx` invariants.
            unsafe { exec_bytecode_portable(ctx) };
            Err(reason)
        }
    }
}

/// Validates and emits Win64 x86-64 machine code for `code` without allocating
/// executable memory (safe to test on every OS/architecture).
pub fn emit_x64_win64(code: &[BcInst], consts_len: usize) -> Result<EmittedX64, JitReject> {
    if code.is_empty() {
        return Err(JitReject::EmptyCode);
    }
    if code.len() > MAX_JIT_INSTS {
        return Err(JitReject::TooLarge);
    }

    // Validate registers, constants, targets, and opcode support up front.
    for inst in code {
        let chk_reg = |r: u8| -> Result<(), JitReject> {
            if (r as usize) >= REGISTERS {
                Err(JitReject::InvalidRegister(r))
            } else {
                Ok(())
            }
        };
        let chk_target = |t: i32| -> Result<(), JitReject> {
            if t < 0 || (t as usize) >= code.len() {
                Err(JitReject::InvalidTarget(t))
            } else {
                Ok(())
            }
        };
        match inst.op {
            OP_DONE => {}
            OP_LOAD_CONST => {
                chk_reg(inst.dst)?;
                if inst.imm < 0 || (inst.imm as usize) >= consts_len {
                    return Err(JitReject::InvalidConst(inst.imm));
                }
            }
            OP_MOVE | OP_NEG | OP_BIT_NOT | OP_NOT | OP_INC | OP_DEC | OP_BIT_AND_IMM => {
                chk_reg(inst.dst)?;
                chk_reg(inst.a)?;
            }
            OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_BIT_AND | OP_BIT_OR | OP_BIT_XOR | OP_SHL
            | OP_SHR | OP_USHR | OP_LT | OP_LE | OP_GT | OP_GE | OP_EQ | OP_NE
            | OP_ADD_AND_IMM => {
                chk_reg(inst.dst)?;
                chk_reg(inst.a)?;
                chk_reg(inst.b)?;
            }
            OP_ADD_ADD => {
                chk_reg(inst.dst)?;
                chk_reg(inst.a)?;
                chk_reg(inst.b)?;
                if inst.imm < 0 || (inst.imm as usize) >= REGISTERS {
                    return Err(JitReject::InvalidRegister(inst.imm as u8));
                }
            }
            OP_JUMP | OP_BACKEDGE => {
                chk_target(inst.imm)?;
            }
            OP_JUMP_IF_FALSE => {
                chk_reg(inst.a)?;
                chk_target(inst.imm)?;
            }
            OP_SIDE_EXIT | OP_TEST_EXIT | OP_RETURN => {
                chk_reg(inst.a)?;
            }
            OP_LOOP_END_LT | OP_LOOP_END_LE => {
                chk_reg(inst.dst)?;
                chk_reg(inst.a)?;
                chk_reg(inst.b)?;
                chk_target(inst.imm)?;
            }
            other => return Err(JitReject::UnsupportedOpcode(other)),
        }
    }

    let off_regs = offset_of!(VmExecCtx, regs) as i32;
    let off_consts = offset_of!(VmExecCtx, consts) as i32;
    let off_exit = offset_of!(VmExecCtx, exit_status) as i32;
    let off_budget_iters = offset_of!(VmExecCtx, budget_iters) as i32;
    let off_iters_done = offset_of!(VmExecCtx, iters_done) as i32;
    let off_comp_val = offset_of!(VmExecCtx, completion_val) as i32;
    let off_comp_reg = offset_of!(VmExecCtx, completion_reg) as i32;
    let off_resume_pc = offset_of!(VmExecCtx, resume_pc) as i32;
    let off_budget_left = offset_of!(VmExecCtx, budget_left) as i32;

    let mut em = X64Emitter::new();
    // Prologue: save Win64 callee-saved registers used by the JIT kernel.
    // Register map:
    //   rbx = ctx (*mut VmExecCtx)
    //   rsi = ctx.regs (*mut f64)
    //   rdi = ctx.consts (*const f64)
    //   r12 = remaining budget (u64)
    //   r13 = iters_done (u64)
    em.push_rbx();
    em.push_rsi();
    em.push_rdi();
    em.push_r12();
    em.push_r13();
    em.mov_rbx_rcx();
    em.mov_rsi_rbx_disp(off_regs);
    em.mov_rdi_rbx_disp(off_consts);
    em.mov_r12_rbx_disp(off_budget_iters);
    em.mov_r13_rbx_disp(off_iters_done);

    let mut pc_offsets = Vec::with_capacity(code.len());
    let mut pc_jumps: Vec<(usize, usize)> = Vec::new();
    let mut exit_jumps: Vec<(usize, u32, u32)> = Vec::new();
    let mut ret_jumps: Vec<usize> = Vec::new();

    for (pc, inst) in code.iter().enumerate() {
        pc_offsets.push(em.pos());
        let dst_off = (inst.dst as i32) * 8;
        let a_off = (inst.a as i32) * 8;
        let b_off = (inst.b as i32) * 8;
        let pc_u32 = pc as u32;

        match inst.op {
            OP_DONE => {
                let p = em.emit_jmp_rel32();
                exit_jumps.push((p, EXIT_FINISHED, pc_u32));
            }
            OP_LOAD_CONST => {
                let c_off = inst.imm * 8;
                em.movsd_xmm_rdi(0, c_off);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_MOVE => {
                em.movsd_xmm_rsi(0, a_off);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_ADD => {
                em.movsd_xmm_rsi(0, a_off);
                em.bin_sd_xmm_rsi(0x58, 0, b_off);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_SUB => {
                em.movsd_xmm_rsi(0, a_off);
                em.bin_sd_xmm_rsi(0x5C, 0, b_off);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_MUL => {
                em.movsd_xmm_rsi(0, a_off);
                em.bin_sd_xmm_rsi(0x59, 0, b_off);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_DIV => {
                em.movsd_xmm_rsi(0, a_off);
                em.bin_sd_xmm_rsi(0x5E, 0, b_off);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_NEG => {
                em.mov_rax_rsi_disp(a_off);
                em.mov_rdx_imm64(0x8000_0000_0000_0000);
                em.xor_rax_rdx();
                em.mov_rsi_disp_rax(dst_off);
            }
            OP_INC => {
                em.mov_rax_imm64(1.0f64.to_bits());
                em.movq_xmm_rax(1);
                em.movsd_xmm_rsi(0, a_off);
                em.bin_sd_xmm_xmm(0x58, 0, 1);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_DEC => {
                em.mov_rax_imm64(1.0f64.to_bits());
                em.movq_xmm_rax(1);
                em.movsd_xmm_rsi(0, a_off);
                em.bin_sd_xmm_xmm(0x5C, 0, 1);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_NOT => {
                em.xorpd(1, 1);
                em.movsd_xmm_rsi(0, a_off);
                em.xor_eax_eax();
                em.ucomisd(0, 1);
                // ZF=1 iff NaN or ±0.0 (i.e. !js_truth).
                em.sete_al();
                em.cvtsi2sd_eax(0);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_BIT_NOT => {
                em.movsd_xmm_rsi(0, a_off);
                let deopt = em.emit_to_i32_or_deopt();
                exit_jumps.push((deopt, EXIT_DEOPT, pc_u32));
                em.not_eax();
                em.cvtsi2sd_eax(0);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_BIT_AND | OP_BIT_OR | OP_BIT_XOR => {
                em.movsd_xmm_rsi(0, a_off);
                let d1 = em.emit_to_i32_or_deopt();
                exit_jumps.push((d1, EXIT_DEOPT, pc_u32));
                em.mov_r8d_eax();
                em.movsd_xmm_rsi(0, b_off);
                let d2 = em.emit_to_i32_or_deopt();
                exit_jumps.push((d2, EXIT_DEOPT, pc_u32));
                match inst.op {
                    OP_BIT_AND => em.and_eax_r8d(),
                    OP_BIT_OR => em.or_eax_r8d(),
                    _ => em.xor_eax_r8d(),
                }
                em.cvtsi2sd_eax(0);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_BIT_AND_IMM => {
                em.movsd_xmm_rsi(0, a_off);
                let deopt = em.emit_to_i32_or_deopt();
                exit_jumps.push((deopt, EXIT_DEOPT, pc_u32));
                em.and_eax_imm32(inst.imm);
                em.cvtsi2sd_eax(0);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_SHL | OP_SHR | OP_USHR => {
                em.movsd_xmm_rsi(0, a_off);
                let d1 = em.emit_to_i32_or_deopt();
                exit_jumps.push((d1, EXIT_DEOPT, pc_u32));
                em.mov_r8d_eax();
                em.movsd_xmm_rsi(0, b_off);
                let d2 = em.emit_to_i32_or_deopt();
                exit_jumps.push((d2, EXIT_DEOPT, pc_u32));
                em.mov_ecx_eax();
                em.mov_eax_r8d();
                match inst.op {
                    OP_SHL => {
                        em.shl_eax_cl();
                        em.cvtsi2sd_eax(0);
                    }
                    OP_SHR => {
                        em.sar_eax_cl();
                        em.cvtsi2sd_eax(0);
                    }
                    _ => {
                        // 32-bit `shr` zero-extends into `rax`; convert as signed
                        // 64-bit so values in `2^31..=2^32-1` remain positive.
                        em.shr_eax_cl();
                        em.cvtsi2sd_rax(0);
                    }
                }
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_ADD_ADD => {
                let c_off = inst.imm * 8;
                em.movsd_xmm_rsi(0, b_off);
                em.bin_sd_xmm_rsi(0x58, 0, c_off);
                em.movsd_xmm_rsi(1, a_off);
                em.bin_sd_xmm_xmm(0x58, 1, 0);
                em.movsd_rsi_xmm(dst_off, 1);
            }
            OP_ADD_AND_IMM => {
                em.movsd_xmm_rsi(0, b_off);
                let deopt = em.emit_to_i32_or_deopt();
                exit_jumps.push((deopt, EXIT_DEOPT, pc_u32));
                em.and_eax_imm32(inst.imm);
                em.cvtsi2sd_eax(0);
                em.movsd_xmm_rsi(1, a_off);
                em.bin_sd_xmm_xmm(0x58, 1, 0);
                em.movsd_rsi_xmm(dst_off, 1);
            }
            OP_LT | OP_LE | OP_GT | OP_GE => {
                em.movsd_xmm_rsi(0, a_off);
                em.movsd_xmm_rsi(1, b_off);
                em.xor_eax_eax();
                match inst.op {
                    // `a < b` <=> `b > a` (CF=0 && ZF=0, false for NaN).
                    OP_LT => {
                        em.ucomisd(1, 0);
                        em.seta_al();
                    }
                    // `a <= b` <=> `b >= a` (CF=0, false for NaN).
                    OP_LE => {
                        em.ucomisd(1, 0);
                        em.setae_al();
                    }
                    OP_GT => {
                        em.ucomisd(0, 1);
                        em.seta_al();
                    }
                    _ => {
                        em.ucomisd(0, 1);
                        em.setae_al();
                    }
                }
                em.cvtsi2sd_eax(0);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_EQ | OP_NE => {
                em.movsd_xmm_rsi(0, a_off);
                em.movsd_xmm_rsi(1, b_off);
                em.xor_eax_eax();
                em.ucomisd(0, 1);
                if inst.op == OP_EQ {
                    // Equal iff ZF=1 && PF=0 (unordered sets PF=1).
                    em.sete_al();
                    em.setnp_cl();
                    em.and_al_cl();
                } else {
                    // Not-equal iff ZF=0 || PF=1 (unordered/NaN compares true).
                    em.setne_al();
                    em.setp_cl();
                    em.or_al_cl();
                }
                em.cvtsi2sd_eax(0);
                em.movsd_rsi_xmm(dst_off, 0);
            }
            OP_JUMP => {
                let p = em.emit_jmp_rel32();
                pc_jumps.push((p, inst.imm as usize));
            }
            OP_JUMP_IF_FALSE => {
                em.xorpd(1, 1);
                em.movsd_xmm_rsi(0, a_off);
                em.ucomisd(0, 1);
                let p = em.emit_jcc_rel32(0x84); // je: NaN or ±0.0
                pc_jumps.push((p, inst.imm as usize));
            }
            OP_SIDE_EXIT => {
                em.xorpd(1, 1);
                em.movsd_xmm_rsi(0, a_off);
                em.ucomisd(0, 1);
                let p = em.emit_jcc_rel32(0x85); // jne: truthy -> deopt
                exit_jumps.push((p, EXIT_DEOPT, pc_u32));
            }
            OP_TEST_EXIT => {
                em.xorpd(1, 1);
                em.movsd_xmm_rsi(0, a_off);
                em.ucomisd(0, 1);
                let p = em.emit_jcc_rel32(0x84); // je: falsy -> finished
                exit_jumps.push((p, EXIT_FINISHED, pc_u32));
            }
            OP_BACKEDGE => {
                em.inc_r13();
                em.dec_r12();
                let b_exit = em.emit_jcc_rel32(0x84); // jz -> EXIT_BUDGET
                exit_jumps.push((b_exit, EXIT_BUDGET, pc_u32));
                let p = em.emit_jmp_rel32();
                pc_jumps.push((p, inst.imm as usize));
            }
            OP_LOOP_END_LT | OP_LOOP_END_LE => {
                em.movsd_xmm_rsi(0, dst_off);
                em.bin_sd_xmm_rsi(0x58, 0, a_off);
                em.movsd_rsi_xmm(dst_off, 0);
                em.inc_r13();
                em.dec_r12();
                let b_exit = em.emit_jcc_rel32(0x84); // jz -> EXIT_BUDGET
                exit_jumps.push((b_exit, EXIT_BUDGET, pc_u32));
                em.movsd_xmm_rsi(1, b_off);
                em.ucomisd(1, 0); // limit vs next
                let cc = if inst.op == OP_LOOP_END_LT {
                    0x87 // ja: limit > next (next < limit), false for NaN
                } else {
                    0x83 // jae: limit >= next (next <= limit), false for NaN
                };
                let p = em.emit_jcc_rel32(cc);
                pc_jumps.push((p, inst.imm as usize));
                let done = em.emit_jmp_rel32();
                exit_jumps.push((done, EXIT_FINISHED, pc_u32));
            }
            OP_RETURN => {
                em.mov_rax_rsi_disp(a_off);
                em.mov_rbx_disp_rax(off_comp_val);
                em.mov_rbx_disp_imm32(off_exit, EXIT_RETURN);
                em.mov_rbx_disp_imm32(off_resume_pc, pc_u32);
                ret_jumps.push(em.emit_jmp_rel32());
            }
            other => return Err(JitReject::UnsupportedOpcode(other)),
        }
    }

    // Fallthrough guard: if execution somehow walks past the last instruction,
    // finish cleanly with `EXIT_FINISHED`.
    let fallthrough_exit = em.emit_jmp_rel32();
    exit_jumps.push((fallthrough_exit, EXIT_FINISHED, code.len() as u32));

    // Emit deduplicated exit stubs that set `exit_status` + `resume_pc`.
    let mut epilogue_comp_jumps: Vec<usize> = Vec::new();
    let mut stub_offsets: Vec<((u32, u32), usize)> = Vec::new();
    for (patch_pos, status, pc_val) in exit_jumps {
        let stub_at = if let Some(&(_, at)) = stub_offsets.iter().find(|&&(k, _)| k == (status, pc_val)) {
            at
        } else {
            let at = em.pos();
            em.mov_rbx_disp_imm32(off_exit, status);
            em.mov_rbx_disp_imm32(off_resume_pc, pc_val);
            epilogue_comp_jumps.push(em.emit_jmp_rel32());
            stub_offsets.push(((status, pc_val), at));
            at
        };
        em.patch_rel32(patch_pos, stub_at)?;
    }

    // Shared epilogue for non-RETURN exits: copy `regs[completion_reg]` if >= 0.
    let epilogue_comp = em.pos();
    for p in epilogue_comp_jumps {
        em.patch_rel32(p, epilogue_comp)?;
    }
    em.movsxd_rax_rbx_disp(off_comp_reg);
    em.test_eax_eax();
    let skip_comp = em.emit_jcc_rel32(0x88); // js -> skip completion store
    em.mov_rcx_rsi_rax8();
    em.mov_rbx_disp_rcx(off_comp_val);

    // Shared final epilogue (`OP_RETURN` jumps here directly so `completion_val`
    // is never overwritten by `completion_reg`).
    let epilogue_final = em.pos();
    em.patch_rel32(skip_comp, epilogue_final)?;
    for p in ret_jumps {
        em.patch_rel32(p, epilogue_final)?;
    }
    em.mov_rbx_disp_r13(off_iters_done);
    em.mov_rbx_disp_r12(off_budget_left);
    em.pop_r13();
    em.pop_r12();
    em.pop_rdi();
    em.pop_rsi();
    em.pop_rbx();
    em.ret();

    // Patch all internal bytecode branch targets.
    for (patch_pos, target_pc) in pc_jumps {
        em.patch_rel32(patch_pos, pc_offsets[target_pc])?;
    }

    Ok(EmittedX64 {
        bytes: em.bytes,
        consts_len,
        inst_count: code.len(),
    })
}

/// Minimal typed x86-64 byte emitter with checked relative-jump patching.
struct X64Emitter {
    bytes: Vec<u8>,
}

impl X64Emitter {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(256),
        }
    }

    #[inline]
    fn pos(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    fn push(&mut self, b: u8) {
        self.bytes.push(b);
    }

    #[inline]
    fn push_slice(&mut self, s: &[u8]) {
        self.bytes.extend_from_slice(s);
    }

    #[inline]
    fn i32_le(&mut self, v: i32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn u32_le(&mut self, v: u32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn u64_le(&mut self, v: u64) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    fn patch_rel32(&mut self, disp_pos: usize, target: usize) -> Result<(), JitReject> {
        let next_ip = disp_pos.checked_add(4).ok_or(JitReject::JumpOverflow)?;
        let delta = (target as i128) - (next_ip as i128);
        let rel = i32::try_from(delta).map_err(|_| JitReject::JumpOverflow)?;
        self.bytes[disp_pos..disp_pos + 4].copy_from_slice(&rel.to_le_bytes());
        Ok(())
    }

    // Prologue / epilogue pushes & pops
    fn push_rbx(&mut self) { self.push(0x53); }
    fn push_rsi(&mut self) { self.push(0x56); }
    fn push_rdi(&mut self) { self.push(0x57); }
    fn push_r12(&mut self) { self.push_slice(&[0x41, 0x54]); }
    fn push_r13(&mut self) { self.push_slice(&[0x41, 0x55]); }
    fn pop_r13(&mut self) { self.push_slice(&[0x41, 0x5D]); }
    fn pop_r12(&mut self) { self.push_slice(&[0x41, 0x5C]); }
    fn pop_rdi(&mut self) { self.push(0x5F); }
    fn pop_rsi(&mut self) { self.push(0x5E); }
    fn pop_rbx(&mut self) { self.push(0x5B); }
    fn ret(&mut self) { self.push(0xC3); }

    // GPR moves & stores against rbx/rsi/rdi (all disp32, no SIB needed)
    fn mov_rbx_rcx(&mut self) { self.push_slice(&[0x48, 0x89, 0xCB]); }
    fn mov_rsi_rbx_disp(&mut self, d: i32) { self.push_slice(&[0x48, 0x8B, 0xB3]); self.i32_le(d); }
    fn mov_rdi_rbx_disp(&mut self, d: i32) { self.push_slice(&[0x48, 0x8B, 0xBB]); self.i32_le(d); }
    fn mov_r12_rbx_disp(&mut self, d: i32) { self.push_slice(&[0x4C, 0x8B, 0xA3]); self.i32_le(d); }
    fn mov_r13_rbx_disp(&mut self, d: i32) { self.push_slice(&[0x4C, 0x8B, 0xAB]); self.i32_le(d); }
    fn mov_rbx_disp_r13(&mut self, d: i32) { self.push_slice(&[0x4C, 0x89, 0xAB]); self.i32_le(d); }
    fn mov_rbx_disp_r12(&mut self, d: i32) { self.push_slice(&[0x4C, 0x89, 0xA3]); self.i32_le(d); }
    fn mov_rbx_disp_rax(&mut self, d: i32) { self.push_slice(&[0x48, 0x89, 0x83]); self.i32_le(d); }
    fn mov_rbx_disp_rcx(&mut self, d: i32) { self.push_slice(&[0x48, 0x89, 0x8B]); self.i32_le(d); }
    fn mov_rbx_disp_imm32(&mut self, d: i32, imm: u32) {
        self.push_slice(&[0xC7, 0x83]);
        self.i32_le(d);
        self.u32_le(imm);
    }
    fn mov_rax_rsi_disp(&mut self, d: i32) { self.push_slice(&[0x48, 0x8B, 0x86]); self.i32_le(d); }
    fn mov_rsi_disp_rax(&mut self, d: i32) { self.push_slice(&[0x48, 0x89, 0x86]); self.i32_le(d); }
    fn mov_rax_imm64(&mut self, imm: u64) { self.push_slice(&[0x48, 0xB8]); self.u64_le(imm); }
    fn mov_rdx_imm64(&mut self, imm: u64) { self.push_slice(&[0x48, 0xBA]); self.u64_le(imm); }
    fn mov_r8d_eax(&mut self) { self.push_slice(&[0x41, 0x89, 0xC0]); }
    fn mov_eax_r8d(&mut self) { self.push_slice(&[0x44, 0x89, 0xC0]); }
    fn mov_ecx_eax(&mut self) { self.push_slice(&[0x89, 0xC1]); }
    fn movsxd_rax_rbx_disp(&mut self, d: i32) { self.push_slice(&[0x48, 0x63, 0x83]); self.i32_le(d); }
    fn mov_rcx_rsi_rax8(&mut self) { self.push_slice(&[0x48, 0x8B, 0x0C, 0xC6]); }

    // ALU & counters
    fn xor_rax_rdx(&mut self) { self.push_slice(&[0x48, 0x31, 0xD0]); }
    fn xor_eax_eax(&mut self) { self.push_slice(&[0x31, 0xC0]); }
    fn test_eax_eax(&mut self) { self.push_slice(&[0x85, 0xC0]); }
    fn cmp_rax_rdx(&mut self) { self.push_slice(&[0x48, 0x39, 0xD0]); }
    fn inc_r13(&mut self) { self.push_slice(&[0x49, 0xFF, 0xC5]); }
    fn dec_r12(&mut self) { self.push_slice(&[0x49, 0xFF, 0xCC]); }
    fn not_eax(&mut self) { self.push_slice(&[0xF7, 0xD0]); }
    fn and_eax_r8d(&mut self) { self.push_slice(&[0x44, 0x21, 0xC0]); }
    fn or_eax_r8d(&mut self) { self.push_slice(&[0x44, 0x09, 0xC0]); }
    fn xor_eax_r8d(&mut self) { self.push_slice(&[0x44, 0x31, 0xC0]); }
    fn and_eax_imm32(&mut self, imm: i32) { self.push(0x25); self.i32_le(imm); }
    fn shl_eax_cl(&mut self) { self.push_slice(&[0xD3, 0xE0]); }
    fn sar_eax_cl(&mut self) { self.push_slice(&[0xD3, 0xF8]); }
    fn shr_eax_cl(&mut self) { self.push_slice(&[0xD3, 0xE8]); }

    // Flag materialization
    fn sete_al(&mut self) { self.push_slice(&[0x0F, 0x94, 0xC0]); }
    fn setne_al(&mut self) { self.push_slice(&[0x0F, 0x95, 0xC0]); }
    fn seta_al(&mut self) { self.push_slice(&[0x0F, 0x97, 0xC0]); }
    fn setae_al(&mut self) { self.push_slice(&[0x0F, 0x93, 0xC0]); }
    fn setp_cl(&mut self) { self.push_slice(&[0x0F, 0x9A, 0xC1]); }
    fn setnp_cl(&mut self) { self.push_slice(&[0x0F, 0x9B, 0xC1]); }
    fn and_al_cl(&mut self) { self.push_slice(&[0x20, 0xC8]); }
    fn or_al_cl(&mut self) { self.push_slice(&[0x08, 0xC8]); }

    // SSE2 scalar double operations (xmm0..xmm1 only)
    fn movsd_xmm_rsi(&mut self, xmm: u8, d: i32) {
        self.push_slice(&[0xF2, 0x0F, 0x10, 0x86 | (xmm << 3)]);
        self.i32_le(d);
    }
    fn movsd_xmm_rdi(&mut self, xmm: u8, d: i32) {
        self.push_slice(&[0xF2, 0x0F, 0x10, 0x87 | (xmm << 3)]);
        self.i32_le(d);
    }
    fn movsd_rsi_xmm(&mut self, d: i32, xmm: u8) {
        self.push_slice(&[0xF2, 0x0F, 0x11, 0x86 | (xmm << 3)]);
        self.i32_le(d);
    }
    fn bin_sd_xmm_rsi(&mut self, op2: u8, xmm: u8, d: i32) {
        self.push_slice(&[0xF2, 0x0F, op2, 0x86 | (xmm << 3)]);
        self.i32_le(d);
    }
    fn bin_sd_xmm_xmm(&mut self, op2: u8, dst: u8, src: u8) {
        self.push_slice(&[0xF2, 0x0F, op2, 0xC0 | (dst << 3) | src]);
    }
    fn xorpd(&mut self, dst: u8, src: u8) {
        self.push_slice(&[0x66, 0x0F, 0x57, 0xC0 | (dst << 3) | src]);
    }
    fn ucomisd(&mut self, a: u8, b: u8) {
        self.push_slice(&[0x66, 0x0F, 0x2E, 0xC0 | (a << 3) | b]);
    }
    fn movq_xmm_rax(&mut self, xmm: u8) {
        self.push_slice(&[0x66, 0x48, 0x0F, 0x6E, 0xC0 | (xmm << 3)]);
    }
    fn cvtsi2sd_eax(&mut self, xmm: u8) {
        self.push_slice(&[0xF2, 0x0F, 0x2A, 0xC0 | (xmm << 3)]);
    }
    fn cvtsi2sd_rax(&mut self, xmm: u8) {
        self.push_slice(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0 | (xmm << 3)]);
    }
    fn emit_to_i32_or_deopt(&mut self) -> usize {
        // `cvttsd2si rax, xmm0` returns `i64::MIN` for NaN, ±Inf, or out-of-range.
        self.push_slice(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]);
        self.mov_rdx_imm64(i64::MIN as u64);
        self.cmp_rax_rdx();
        self.emit_jcc_rel32(0x84) // je -> deopt
    }

    // Rel32 jumps (returns offset of the 4-byte displacement to patch later)
    fn emit_jmp_rel32(&mut self) -> usize {
        self.push(0xE9);
        let at = self.pos();
        self.i32_le(0);
        at
    }
    fn emit_jcc_rel32(&mut self, op2: u8) -> usize {
        self.push_slice(&[0x0F, op2]);
        let at = self.pos();
        self.i32_le(0);
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::numeric_vm::{JS_VM_HELPERS, OP_LOAD_SEQ};

    fn run_compare(code: &[BcInst], consts: &[f64], init: &[f64], budget: u64, comp_reg: i32) {
        let mut regs_p = [0.0f64; REGISTERS];
        let mut regs_j = [0.0f64; REGISTERS];
        regs_p[..init.len()].copy_from_slice(init);
        regs_j[..init.len()].copy_from_slice(init);

        let make_ctx = |regs: &mut [f64; REGISTERS]| VmExecCtx {
            code: code.as_ptr(),
            regs: regs.as_mut_ptr(),
            seqs: std::ptr::null(),
            consts: if consts.is_empty() {
                std::ptr::null()
            } else {
                consts.as_ptr()
            },
            stores: std::ptr::null(),
            store_count: 0,
            exit_status: 99,
            budget_iters: budget,
            iters_done: 0,
            completion_val: 123.5,
            completion_reg: comp_reg,
            _pad: 0,
            helpers: &JS_VM_HELPERS,
            frames: std::ptr::null_mut(),
            frame_limit: 0,
            frame_depth: 0,
            resume_pc: 0,
            call_cost: 0,
            budget_left: 0,
        };

        let mut cp = make_ctx(&mut regs_p);
        let mut cj = make_ctx(&mut regs_j);
        unsafe { exec_bytecode_portable(&mut cp) };
        let jit_res = unsafe { run_with_jit_or_portable(&mut cj, code, consts.len()) };

        match jit_res {
            Ok(_) | Err(JitReject::Memory(JitMemError::DynamicCodeBlocked(_)))
            | Err(JitReject::Memory(JitMemError::Unsupported))
            | Err(JitReject::PortableForced) => {}
            Err(e) => panic!("unexpected JIT failure: {e:?}"),
        }

        assert_eq!(cj.exit_status, cp.exit_status, "exit_status mismatch");
        assert_eq!(cj.iters_done, cp.iters_done, "iters_done mismatch");
        assert_eq!(cj.budget_left, cp.budget_left, "budget_left mismatch");
        assert_eq!(cj.resume_pc, cp.resume_pc, "resume_pc mismatch");
        assert_eq!(
            cj.completion_val.to_bits(),
            cp.completion_val.to_bits(),
            "completion_val mismatch"
        );
        for i in 0..REGISTERS {
            assert_eq!(
                regs_j[i].to_bits(),
                regs_p[i].to_bits(),
                "reg[{i}] mismatch: jit={} portable={}",
                regs_j[i],
                regs_p[i]
            );
        }
    }

    #[test]
    fn emitter_rejects_invalid_and_unsupported_inputs() {
        assert_eq!(emit_x64_win64(&[], 0).unwrap_err(), JitReject::EmptyCode);
        let bad_op = [BcInst { op: OP_LOAD_SEQ, dst: 0, a: 0, b: 0, imm: 0 }];
        assert_eq!(
            emit_x64_win64(&bad_op, 0).unwrap_err(),
            JitReject::UnsupportedOpcode(OP_LOAD_SEQ)
        );
        let bad_reg = [BcInst { op: OP_MOVE, dst: REGISTERS as u8, a: 0, b: 0, imm: 0 }];
        assert_eq!(
            emit_x64_win64(&bad_reg, 0).unwrap_err(),
            JitReject::InvalidRegister(REGISTERS as u8)
        );
        let bad_const = [BcInst { op: OP_LOAD_CONST, dst: 0, a: 0, b: 0, imm: 1 }];
        assert_eq!(emit_x64_win64(&bad_const, 1).unwrap_err(), JitReject::InvalidConst(1));
        let bad_jump = [BcInst { op: OP_JUMP, dst: 0, a: 0, b: 0, imm: 5 }];
        assert_eq!(emit_x64_win64(&bad_jump, 0).unwrap_err(), JitReject::InvalidTarget(5));
    }

    #[test]
    fn jit_matches_portable_on_loops_arithmetic_comparisons_and_bitwise() {
        // Sum 0..100 with OP_LOOP_END_LT.
        let sum_loop = [
            BcInst { op: OP_LOAD_CONST, dst: 0, a: 0, b: 0, imm: 0 }, // sum = 0
            BcInst { op: OP_LOAD_CONST, dst: 1, a: 0, b: 0, imm: 0 }, // i = 0
            BcInst { op: OP_LOAD_CONST, dst: 2, a: 0, b: 0, imm: 1 }, // step = 1
            BcInst { op: OP_LOAD_CONST, dst: 3, a: 0, b: 0, imm: 2 }, // limit = 100
            BcInst { op: OP_ADD, dst: 0, a: 0, b: 1, imm: 0 },
            BcInst { op: OP_LOOP_END_LT, dst: 1, a: 2, b: 3, imm: 4 },
        ];
        run_compare(&sum_loop, &[0.0, 1.0, 100.0], &[], 500, 0);
        // Budget exhaustion path.
        run_compare(&sum_loop, &[0.0, 1.0, 100.0], &[], 10, 0);

        // NaN comparisons, -0.0 negation, bitwise and unsigned shift.
        let misc = [
            BcInst { op: OP_EQ, dst: 4, a: 0, b: 0, imm: 0 },      // NaN == NaN -> 0
            BcInst { op: OP_NE, dst: 5, a: 0, b: 0, imm: 0 },      // NaN != NaN -> 1
            BcInst { op: OP_LT, dst: 6, a: 0, b: 1, imm: 0 },      // NaN < 5 -> 0
            BcInst { op: OP_LE, dst: 7, a: 0, b: 1, imm: 0 },      // NaN <= 5 -> 0
            BcInst { op: OP_NOT, dst: 8, a: 0, b: 0, imm: 0 },     // !NaN -> 1
            BcInst { op: OP_NEG, dst: 9, a: 2, b: 0, imm: 0 },     // -0.0
            BcInst { op: OP_BIT_AND, dst: 10, a: 1, b: 3, imm: 0 },
            BcInst { op: OP_USHR, dst: 11, a: 3, b: 2, imm: 0 },   // (-1) >>> 0 == 4294967295
            BcInst { op: OP_ADD_AND_IMM, dst: 12, a: 1, b: 3, imm: 0xFF },
            BcInst { op: OP_ADD_ADD, dst: 13, a: 1, b: 1, imm: 3 },
            BcInst { op: OP_BIT_NOT, dst: 14, a: 1, b: 0, imm: 0 },
            BcInst { op: OP_INC, dst: 15, a: 1, b: 0, imm: 0 },
            BcInst { op: OP_DEC, dst: 16, a: 1, b: 0, imm: 0 },
            BcInst { op: OP_RETURN, dst: 0, a: 11, b: 0, imm: 0 },
        ];
        run_compare(&misc, &[], &[f64::NAN, 5.0, 0.0, -1.0], 50, 0);

        // Non-representable double triggers EXIT_DEOPT cleanly.
        let deopt = [
            BcInst { op: OP_BIT_AND_IMM, dst: 1, a: 0, b: 0, imm: 7 },
            BcInst { op: OP_DONE, dst: 0, a: 0, b: 0, imm: 0 },
        ];
        run_compare(&deopt, &[], &[1e30], 50, 1);
    }
}
