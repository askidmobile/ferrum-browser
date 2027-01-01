//! Register bytecode for compiled v2 functions (plan §2.3).
//!
//! Every instruction is a fixed 64-bit word: byte 0 is the opcode, bytes
//! 1..7 are operands. Registers, constants and branch targets use separate
//! operand bytes so decoding is a shift-and-mask per field:
//!
//! ```text
//! 63        56 47        40 39        32 31        24 23        16 15         8 7         0
//! | op7 (g) | op6 (f) | op5 (e) | op4 (d) | op3 (c) | op2 (b) | op1 (a) | opcode |
//! ```
//!
//! Two u16 fields overlay the operand bytes: `w()` reads bytes 4..6
//! (targets, pool indices) and `x()` reads bytes 6..8; `imm()` reads bytes
//! 4..8 as an i32 (smi immediates). Anything that does not fit — more than
//! 255 registers, more than 65 535 instructions or constants — rejects the
//! function outright (see [`Reject`]); a rejected function always runs on
//! the AST path whole, never as an effectful prefix.
//!
//! Constant pools are GC-independent by construction: numbers are plain
//! `f64` words and strings are owned `JsString` clones. Nothing in a
//! `V2Function` holds a GC pointer; the only `V2Val` words the collector can
//! see live in interpreter frames (marked as roots in `collect_garbage_inner`)
//! and in the frame-local string-const cache materialized from this pool.

use crate::ast::MemberIc;
use crate::value::JsString;

/// One decoded register instruction (fixed 64-bit layout, see module docs).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Inst(pub u64);

/// Opcode byte values. Kept as plain constants so [`Inst`] stays a single
/// 64-bit word with no discriminant overhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    /// Charge one interpreter step (`check_budget`).
    Check = 0,
    /// `regs[a] = imm` (unboxed smi immediate).
    LoadSmi = 1,
    /// `regs[a] = nums[w]` (f64 pool word, copied bit-exact).
    LoadNum = 2,
    /// `regs[a] = intern(strs[w])` — per-frame cached heap descriptor.
    LoadStr = 3,
    LoadUndef = 4,
    LoadNull = 5,
    /// `regs[a] = bool(b != 0)`.
    LoadBool = 6,
    /// `regs[a] = regs[b]`.
    Move = 7,
    /// Numeric fast paths; non-number operands fall back to the runtime.
    Add = 8,
    Sub = 9,
    Mul = 10,
    Div = 11,
    Rem = 12,
    /// Generic binary op via the runtime (`eval_bin_op`), operator in `x()`.
    Bin = 13,
    /// Numeric `<`/`<=`/`>`/`>=` fast paths with runtime fallback.
    Lt = 14,
    Le = 15,
    Gt = 16,
    Ge = 17,
    /// Strict equality/inequality with structural fast paths.
    Seq = 18,
    Sne = 19,
    /// Generic unary op, operator in `c()` (`JsUnaryOp` as u8).
    Un = 20,
    /// `pc = w`.
    Jmp = 21,
    /// `if falsy(regs[a]) { pc = w }`.
    JmpIfFalse = 22,
    /// `if truthy(regs[a]) { pc = w }` (do-while back edge).
    JmpIfTrue = 23,
    /// Charged backward branch (loop back edge): `check_budget`, `pc = w`.
    JmpBack = 24,
    /// `return regs[a]`.
    Ret = 25,
    /// Call: `regs[a] = call(regs[b])(regs[c] as this, regs[e..e+d])`.
    Call = 26,
    /// `regs[a] = regs[b][keys[w]]` (runtime bridge).
    GetProp = 27,
    /// `regs[b][keys[w]] = regs[c]`, `regs[a] = regs[c]`; strict in `g` bit 0.
    SetProp = 28,
    /// `regs[a] = regs[b][regs[c]]` (runtime bridge).
    GetElem = 29,
    /// `regs[b][regs[c]] = regs[d]`, `regs[a] = regs[d]`; strict in `g` bit 0.
    SetElem = 30,
    /// Increment/decrement a local register via the runtime (`increment`).
    /// `a` = result (old for postfix, new for prefix), `b` = local,
    /// `c` bit 0 = prefix, `c` bit 1 = negative delta.
    UpdLocal = 31,
    /// Same for `obj[key]++`; `b` = object register, `w` = key index.
    UpdProp = 32,
    /// Same for `obj[expr]++`; `b` = object, `c` = index register, `d` flags.
    UpdElem = 33,
    /// Same for an outer/global name; `w` = name index, `c` flags.
    UpdName = 34,
    /// `regs[a] = resolve name strs[w]` from the closure environment.
    NameGet = 35,
    /// Write `regs[b]` to name `strs[w]`; `regs[a] = regs[b]`.
    NameSet = 36,
    /// `regs[a] = {}` (a fresh ordinary object).
    NewObj = 37,
    /// Define own data property: `regs[a][keys[w]] = regs[b]`.
    Define = 38,
    /// `regs[a] = [regs[b..b+c]]`.
    NewArr = 39,
    /// `regs[a] = this` (the frame's effective `this`).
    This = 40,
    /// Mark register `a` uninitialized (lexical TDZ) at scope entry.
    TdzMark = 41,
    /// Clear the TDZ mark: register `a` is being initialized.
    TdzClear = 42,
    /// Throw if register `a` belongs to a const binding.
    CheckConst = 43,
    Throw = 44,
    /// Charged conditional back edge (do-while): `check_budget`, then
    /// `if truthy(regs[a]) { pc = w }`.
    JmpBackIf = 45,
    /// Resolve the external/global name in `w` into a write reference and
    /// push it onto the frame reference stack (before the RHS of a plain
    /// assignment, mirroring `eval_assign_expr`).
    NameRef = 46,
    /// Pop the reference pushed by `NameRef` and write `regs[b]` to it;
    /// `regs[a]` receives the stored value. Strict flag in `g` bit 0.
    NameSetPop = 47,
    /// `if regs[a] !== null && regs[a] !== undefined { pc = w }` (`??` short-circuit).
    JmpIfNotNullish = 48,
}

/// Range-based exception handler descriptor for `try`/`catch` inside a v2 function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExcHandler {
    /// Inclusive start pc of the protected `try` body.
    pub start: u16,
    /// Exclusive end pc of the protected `try` body.
    pub end: u16,
    /// Entry pc of the `catch` handler.
    pub target: u16,
    /// Destination register for the caught value, or `u8::MAX` for optional catch binding.
    pub catch_reg: u8,
    /// Clear the frame TDZ bit on `catch_reg` before writing the caught value.
    pub clear_tdz: bool,
}

/// Compiled v2 function: immutable code plus GC-independent constant pools.
/// `Clone`/`Debug` exist so the cache slot on `FunctionAst` (which derives
/// both) can hold an `Arc` of it.
#[derive(Clone, Debug)]
pub struct V2Function {
    pub name: JsString,
    /// Straight-line instruction stream; branch targets are indices into it.
    pub code: Vec<Inst>,
    /// f64 constants (non-smi numeric literals).
    pub nums: Vec<f64>,
    /// String literals, property keys and resolved names (owned clones).
    pub strs: Vec<JsString>,
    /// Per-site polymorphic inline caches for `GetProp`/`SetProp`/`UpdProp`.
    pub member_ics: Vec<MemberIc>,
    /// Innermost-last exception handler ranges covering `try` blocks.
    pub exc_handlers: Vec<ExcHandler>,
    /// Register file size: params `[0..num_params)`, then locals and temps.
    pub num_registers: u8,
    pub num_params: u8,
    /// Registers whose loads must check the frame TDZ bitmap (>0 only when
    /// the function declares `let`/`const`).
    pub num_lexical: u8,
    /// Const-register bitmap (one bit per register, little-endian u64 words).
    pub const_bits: Vec<u64>,
    /// Sorted `(pc, source position)` pairs for stack traces; lookups find
    /// the last entry with `pc <= target`.
    pub src_map: Vec<(u32, u32)>,
    /// Byte length of the function source span (compile-size accounting).
    pub source_len: u32,
}

impl V2Function {
    #[inline]
    pub fn is_const_reg(&self, reg: u8) -> bool {
        let i = reg as usize;
        self.const_bits.get(i >> 6).is_some_and(|w| w >> (i & 63) & 1 != 0)
    }

    #[inline]
    pub fn needs_tdz(&self) -> bool {
        self.num_lexical != 0
    }

    /// Source position covering `pc` (function start when nothing recorded).
    pub fn pos_for(&self, pc: u32) -> u32 {
        match self.src_map.binary_search_by_key(&pc, |&(at, _)| at) {
            Ok(i) => self.src_map[i].1,
            Err(0) => self.src_map.first().map_or(0, |&(_, p)| p),
            Err(i) => self.src_map[i - 1].1,
        }
    }
}

impl std::fmt::Debug for Inst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let op = num_to_op(self.op());
        write!(f, "{:?}({})", op, self.op())?;
        let a = self.a();
        let b = self.b();
        let c = self.c();
        let d = self.d();
        let e = self.e();
        let w = self.w();
        let x = self.x();
        let imm = self.imm();
        match op {
            Op::LoadSmi => write!(f, " r{a}, {imm}")?,
            Op::LoadNum | Op::LoadStr => write!(f, " r{a}, [{w}]")?,
            Op::Move => write!(f, " r{a}, r{b}")?,
            Op::Bin => write!(f, " r{a}, r{b}, r{c}, op{x}")?,
            Op::Un => write!(f, " r{a}, r{b}, op{c}")?,
            Op::Jmp | Op::JmpBack => write!(f, " -> {w}")?,
            Op::JmpIfFalse | Op::JmpIfTrue | Op::JmpIfNotNullish => {
                write!(f, " if!r{a} -> {w}")?
            }
            Op::JmpBackIf => write!(f, " if r{a} -> {w}")?,
            Op::Call => write!(f, " r{a} = r{b}(this r{c}, args r{e}..r{}", e + d as u16)?,
            Op::Ret => write!(f, " r{a}")?,
            Op::GetProp => write!(f, " r{a}, r{b}, [{w}]")?,
            Op::SetProp => write!(f, " r{b}[{w}] = r{c} -> r{a}")?,
            Op::GetElem => write!(f, " r{a}, r{b}[r{c}]")?,
            Op::SetElem => write!(f, " r{b}[r{c}] = r{d} -> r{a}")?,
            Op::NameGet | Op::UpdName => write!(f, " r{a}, [{w}]")?,
            Op::NameSet => write!(f, " [{w}] = r{b} -> r{a}")?,
            Op::Define => write!(f, " r{a}[{w}] = r{b}")?,
            Op::NewArr => write!(f, " r{a} = [r{b}..r{}", b as u16 + c as u16)?,
            _ => {}
        }
        Ok(())
    }
}

fn num_to_op(n: u8) -> Op {
    op_from_u8(n)
}

impl Inst {
    #[inline]
    pub fn op(self) -> u8 {
        self.0 as u8
    }
    #[inline]
    pub fn a(self) -> u8 {
        (self.0 >> 8) as u8
    }
    #[inline]
    pub fn b(self) -> u8 {
        (self.0 >> 16) as u8
    }
    #[inline]
    pub fn c(self) -> u8 {
        (self.0 >> 24) as u8
    }
    #[inline]
    pub fn d(self) -> u8 {
        (self.0 >> 32) as u8
    }
    /// u16 spanning operand bytes 4..6 (branch targets, pool indices).
    #[inline]
    pub fn w(self) -> u16 {
        (self.0 >> 32) as u16
    }
    /// Fifth operand byte (call argument base).
    #[inline]
    pub fn e(self) -> u16 {
        ((self.0 >> 40) & 0xFF) as u16
    }
    /// Sixth operand byte (byte 6, used for `SetProp` IC slot index).
    #[inline]
    pub fn f(self) -> u8 {
        (self.0 >> 48) as u8
    }
    /// u16 spanning operand bytes 6..8.
    #[inline]
    pub fn x(self) -> u16 {
        (self.0 >> 48) as u16
    }
    /// i32 spanning operand bytes 4..8.
    #[inline]
    pub fn imm(self) -> i32 {
        (self.0 >> 32) as u32 as i32
    }
    #[inline]
    pub fn flag_g(self) -> bool {
        (self.0 >> 56) & 1 != 0
    }

    #[inline]
    fn base(op: Op, a: u8, b: u8, c: u8, d: u8) -> Self {
        debug_assert!(op as u64 <= u8::MAX as u64);
        Inst(op as u64 | (a as u64) << 8 | (b as u64) << 16 | (c as u64) << 24 | (d as u64) << 32)
    }
    /// One operand: `op a`.
    #[inline]
    pub fn new1(op: Op, a: u8) -> Self {
        Self::base(op, a, 0, 0, 0)
    }
    /// Two register operands: `op a, b`.
    #[inline]
    pub fn new2(op: Op, a: u8, b: u8) -> Self {
        Self::base(op, a, b, 0, 0)
    }
    /// Three register operands: `op a, b, c`.
    #[inline]
    pub fn new3(op: Op, a: u8, b: u8, c: u8) -> Self {
        Self::base(op, a, b, c, 0)
    }
    /// Four register operands: `op a, b, c, d`.
    #[inline]
    pub fn new4(op: Op, a: u8, b: u8, c: u8, d: u8) -> Self {
        Self::base(op, a, b, c, d)
    }
    /// Register target + u16 index: `op a, w`.
    #[inline]
    pub fn new_w(op: Op, a: u8, w: u16) -> Self {
        Self::base(op, a, 0, 0, 0).with_w(w)
    }
    /// Three operands with u16: `op a, b, c` plus `w`.
    #[inline]
    pub fn new3_w(op: Op, a: u8, b: u8, c: u8, w: u16) -> Self {
        Self::base(op, a, b, c, 0).with_w(w)
    }
    /// Four operands with u16 index.
    #[inline]
    pub fn new4_w(op: Op, a: u8, b: u8, c: u8, d: u8, w: u16) -> Self {
        Self::base(op, a, b, c, d).with_w(w)
    }
    /// Smi immediate in bytes 4..8.
    #[inline]
    pub fn new_imm(op: Op, a: u8, imm: i32) -> Self {
        Inst(
            op as u64
                | (a as u64) << 8
                | ((imm as u32 as u64) & 0xFFFF_FFFF) << 32,
        )
    }
    /// u64 payload op with a `w` target (jump family).
    #[inline]
    pub fn jump(op: Op, target: u16) -> Self {
        Inst(op as u64 | (target as u64) << 32)
    }
    /// Conditional jump: cond register + target.
    #[inline]
    pub fn branch(op: Op, cond: u8, target: u16) -> Self {
        Inst(op as u64 | (cond as u64) << 8 | (target as u64) << 32)
    }
    /// Generic binary op with the `JsBinOp` discriminant in bytes 6..8.
    #[inline]
    pub fn bin(a: u8, b: u8, c: u8, js_op: u8) -> Self {
        Self::base(Op::Bin, a, b, c, 0).with_x(js_op as u16)
    }
    #[inline]
    fn with_w(self, w: u16) -> Self {
        Inst((self.0 & !0xFFFF_0000_0000) | (w as u64) << 32)
    }
    /// Overwrite operand byte 6 (`SetProp` IC slot index).
    #[inline]
    pub(crate) fn with_f(self, f: u8) -> Self {
        Inst((self.0 & !0x00FF_0000_0000_0000) | (f as u64) << 48)
    }
    #[inline]
    pub(crate) fn with_x(self, x: u16) -> Self {
        Inst((self.0 & !0xFFFF_0000_0000_0000) | (x as u64) << 48)
    }
    /// Set or clear the strict flag (operand byte 7 bit 0).
    #[inline]
    pub fn with_strict(self, strict: bool) -> Self {
        Inst(if strict {
            self.0 | 0x0100_0000_0000_0000
        } else {
            self.0 & !0x0100_0000_0000_0000
        })
    }
    /// Overwrite operand byte 2 (register `b`).
    #[inline]
    pub fn with_b(self, b: u8) -> Self {
        Inst((self.0 & !0x00FF_0000) | (b as u64) << 16)
    }
    /// Overwrite operand byte 3 (register `c`).
    #[inline]
    pub fn with_c(self, c: u8) -> Self {
        Inst((self.0 & !0xFF00_0000) | (c as u64) << 24)
    }
    /// Overwrite operand byte 5 (call argument base).
    #[inline]
    pub fn with_base(self, e: u8) -> Self {
        Inst((self.0 & !0x0000_FF00_0000_0000) | (e as u64) << 40)
    }
}

/// Why a function stays on the AST path. Compile decisions are whole-function:
/// a rejection never leaves a partially compiled prefix behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reject {
    /// `function*`/`async` bodies run on the coroutine machinery.
    Coroutine = 0,
    /// Constructors, `new` expressions and `new.target`.
    Constructor = 1,
    /// Default values, rest or destructured parameters.
    Parameters = 2,
    /// `eval`, `arguments`, `with` and other dynamic-scope constructs.
    DynamicScope = 3,
    /// Nested function/class declarations and closures.
    Closure = 4,
    /// `throw` (full exception semantics land in the control-flow PR).
    Throw = 5,
    /// `try`/`catch`/`finally` (exception table is the next PR).
    Try = 6,
    /// `switch`.
    Switch = 7,
    /// `for-in`/`for-of` and the await flavor.
    ForInOf = 8,
    /// Ternary conditionals.
    Ternary = 9,
    /// `&&`/`||`/`??` short-circuit evaluation.
    Logical = 10,
    /// Binding patterns beyond plain identifiers.
    Pattern = 11,
    /// Unsupported expression shape (regex, template, optional chain, ...).
    Expression = 12,
    /// Unsupported statement shape (labeled block, delete, ...).
    Statement = 13,
    /// Unsupported call shape (spread args, optional call, tagged template).
    Call = 14,
    /// Size caps: registers, instructions, constants or source span.
    Limit = 15,
    /// Function has no source span to compile from.
    NoSource = 16,
}

pub const REJECT_COUNT: usize = 17;

/// Every reason in declaration order — coverage reports iterate this table.
pub const REJECT_ALL: [Reject; REJECT_COUNT] = [
    Reject::Coroutine,
    Reject::Constructor,
    Reject::Parameters,
    Reject::DynamicScope,
    Reject::Closure,
    Reject::Throw,
    Reject::Try,
    Reject::Switch,
    Reject::ForInOf,
    Reject::Ternary,
    Reject::Logical,
    Reject::Pattern,
    Reject::Expression,
    Reject::Statement,
    Reject::Call,
    Reject::Limit,
    Reject::NoSource,
];

/// Sentinel in the call-op hint slot meaning `<expr>` (no simple name),
/// matching the AST path's "not a function" message for unnamed callees.
pub const HINT_EXPR: u16 = u16::MAX;

/// Decode an opcode byte (the compiler only emits valid opcodes; the
/// fallback keeps a corrupt stream from mis-dispatching).
pub(crate) fn op_from_u8(v: u8) -> Op {
    match v {
        0 => Op::Check,
        1 => Op::LoadSmi,
        2 => Op::LoadNum,
        3 => Op::LoadStr,
        4 => Op::LoadUndef,
        5 => Op::LoadNull,
        6 => Op::LoadBool,
        7 => Op::Move,
        8 => Op::Add,
        9 => Op::Sub,
        10 => Op::Mul,
        11 => Op::Div,
        12 => Op::Rem,
        13 => Op::Bin,
        14 => Op::Lt,
        15 => Op::Le,
        16 => Op::Gt,
        17 => Op::Ge,
        18 => Op::Seq,
        19 => Op::Sne,
        20 => Op::Un,
        21 => Op::Jmp,
        22 => Op::JmpIfFalse,
        23 => Op::JmpIfTrue,
        24 => Op::JmpBack,
        25 => Op::Ret,
        26 => Op::Call,
        27 => Op::GetProp,
        28 => Op::SetProp,
        29 => Op::GetElem,
        30 => Op::SetElem,
        31 => Op::UpdLocal,
        32 => Op::UpdProp,
        33 => Op::UpdElem,
        34 => Op::UpdName,
        35 => Op::NameGet,
        36 => Op::NameSet,
        37 => Op::NewObj,
        38 => Op::Define,
        39 => Op::NewArr,
        40 => Op::This,
        41 => Op::TdzMark,
        42 => Op::TdzClear,
        43 => Op::CheckConst,
        44 => Op::Throw,
        45 => Op::JmpBackIf,
        46 => Op::NameRef,
        47 => Op::NameSetPop,
        _ => Op::JmpIfNotNullish,
    }
}

/// Decode the `JsBinOp` discriminant stored in a `Bin` instruction
/// (`ast.rs` variant order; unknown bytes fall back to `Add`).
pub(crate) fn bin_op_from_u8(v: u8) -> crate::ast::JsBinOp {
    use crate::ast::JsBinOp::*;
    match v {
        0 => Add,
        1 => Sub,
        2 => Mul,
        3 => Div,
        4 => Rem,
        5 => Pow,
        6 => BitAnd,
        7 => BitOr,
        8 => BitXor,
        9 => Shl,
        10 => Shr,
        11 => UShr,
        12 => Eq,
        13 => Ne,
        14 => StrictEq,
        15 => StrictNe,
        16 => Lt,
        17 => Le,
        18 => Gt,
        19 => Ge,
        20 => In,
        21 => Instanceof,
        22 => And,
        23 => Or,
        _ => Nullish,
    }
}

/// Decode the `JsUnaryOp` discriminant stored in a `Un` instruction.
pub(crate) fn unary_op_from_u8(v: u8) -> crate::ast::JsUnaryOp {
    use crate::ast::JsUnaryOp::*;
    match v {
        0 => Plus,
        1 => Minus,
        2 => Not,
        3 => BitNot,
        4 => Typeof,
        _ => Void,
    }
}

impl Reject {
    /// Safe decode of the u8 stored in `FunctionAst::v2` on rejection.
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Reject::Coroutine),
            1 => Some(Reject::Constructor),
            2 => Some(Reject::Parameters),
            3 => Some(Reject::DynamicScope),
            4 => Some(Reject::Closure),
            5 => Some(Reject::Throw),
            6 => Some(Reject::Try),
            7 => Some(Reject::Switch),
            8 => Some(Reject::ForInOf),
            9 => Some(Reject::Ternary),
            10 => Some(Reject::Logical),
            11 => Some(Reject::Pattern),
            12 => Some(Reject::Expression),
            13 => Some(Reject::Statement),
            14 => Some(Reject::Call),
            15 => Some(Reject::Limit),
            16 => Some(Reject::NoSource),
            _ => None,
        }
    }

    /// Stable names for coverage counters and reports.
    pub fn name(self) -> &'static str {
        match self {
            Reject::Coroutine => "coroutine",
            Reject::Constructor => "constructor",
            Reject::Parameters => "parameters",
            Reject::DynamicScope => "dynamic-scope",
            Reject::Closure => "closure",
            Reject::Throw => "throw",
            Reject::Try => "try",
            Reject::Switch => "switch",
            Reject::ForInOf => "for-in-of",
            Reject::Ternary => "ternary",
            Reject::Logical => "logical",
            Reject::Pattern => "pattern",
            Reject::Expression => "expression",
            Reject::Statement => "statement",
            Reject::Call => "call",
            Reject::Limit => "limit",
            Reject::NoSource => "no-source",
        }
    }
}

pub(super) type Build<T = ()> = Result<T, Reject>;

/// Compile caps. Registers and branch targets are bounded by the fixed
/// instruction format; instruction count bounds compile time on hostile input.
pub(super) const MAX_REGISTERS: u8 = 255;
pub(super) const MAX_INSTS: usize = 1 << 16;
pub(super) const MAX_CONSTS: usize = 1 << 16;
pub(super) const MAX_SOURCE: u32 = 128 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instruction_round_trip() {
        let i = Inst::new3_w(Op::SetProp, 3, 7, 9, 1234).with_strict(true);
        assert_eq!(i.op(), Op::SetProp as u8);
        assert_eq!(i.a(), 3);
        assert_eq!(i.b(), 7);
        assert_eq!(i.c(), 9);
        assert_eq!(i.w(), 1234);
        assert!(i.flag_g());
        assert!(!Inst::new3_w(Op::SetProp, 3, 7, 9, 1234).flag_g());

        let j = Inst::new_imm(Op::LoadSmi, 2, -5);
        assert_eq!(j.imm(), -5);
        assert_eq!(j.a(), 2);

        let k = Inst::branch(Op::JmpIfFalse, 4, 65000);
        assert_eq!(k.w(), 65000);
        assert_eq!(k.a(), 4);

        let b = Inst::bin(1, 2, 3, 44);
        assert_eq!(b.x(), 44);
        assert_eq!((b.a(), b.b(), b.c()), (1, 2, 3));
    }

    #[test]
    fn pos_lookup() {
        let f = V2Function {
            name: JsString::from("f"),
            code: vec![Inst::new1(Op::Check, 0)],
            nums: vec![],
            strs: vec![],
            member_ics: vec![],
            exc_handlers: vec![],
            num_registers: 1,
            num_params: 0,
            num_lexical: 0,
            const_bits: vec![],
            src_map: vec![(2, 100), (5, 200), (9, 300)],
            source_len: 0,
        };
        assert_eq!(f.pos_for(0), 100);
        assert_eq!(f.pos_for(2), 100);
        assert_eq!(f.pos_for(4), 100);
        assert_eq!(f.pos_for(5), 200);
        assert_eq!(f.pos_for(8), 200);
        assert_eq!(f.pos_for(9), 300);
        assert_eq!(f.pos_for(100), 300);
    }

    #[test]
    fn const_bits_and_reject_names() {
        let mut bits = vec![0u64; 4];
        bits[1] |= 1 << 5;
        let f = V2Function {
            name: JsString::from("f"),
            code: vec![],
            nums: vec![],
            strs: vec![],
            member_ics: vec![],
            exc_handlers: vec![],
            num_registers: 70,
            num_params: 0,
            num_lexical: 0,
            const_bits: bits,
            src_map: vec![],
            source_len: 0,
        };
        assert!(f.is_const_reg(64 + 5));
        assert!(!f.is_const_reg(5));
        assert_eq!(Reject::from_u8(Reject::Logical as u8), Some(Reject::Logical));
        assert_eq!(Reject::from_u8(REJECT_COUNT as u8), None);
        assert_eq!(Reject::Limit.name(), "limit");
    }
}
