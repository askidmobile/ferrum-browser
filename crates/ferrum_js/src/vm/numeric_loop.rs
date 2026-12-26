//! A small register machine for hot, numeric for-loops. It interprets Rust
//! data, never writes executable memory. Each iteration reads a stable set
//! of bindings and commits its stores only after all guards succeed. A
//! failed guard replays *that iteration* in the ordinary interpreter.
use super::*;
use std::borrow::Cow;
mod compiler;
mod reduction;
pub(crate) use compiler::Template;

const WARMUP: u8 = 12;
const REGISTERS: usize = 128;
const MAX_CODE: usize = 384;
const MAX_STORES: usize = 8;
type Reg = u8;

#[cfg(any(test, feature = "conformance"))]
std::thread_local! {
    /// Per-thread observability counters for `Plan::try_run_bytecode`:
    /// `(entries, chunks, iters, defined_bitmap_snapshots)`.
    static NUMERIC_BYTECODE_STATS: std::cell::Cell<(u64, u64, u64, u64)> =
        const { std::cell::Cell::new((0, 0, 0, 0)) };
}

#[cfg(test)]
std::thread_local! {
    /// Test-only switch allowing unit tests in `numeric_loop` to route
    /// `try_run_bytecode` directly into `exec_bytecode_portable`.
    static FORCE_PORTABLE_BYTECODE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Optional deterministic hook to trigger `Interrupt::cancel` after N chunks
    /// inside `try_run_bytecode`, testing chunk-boundary interruption cleanly.
    static CANCEL_AFTER_CHUNKS: std::cell::RefCell<Option<(crate::Interrupt, u64)>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Arithmetic(JsBinOp, Reg, Reg, Reg),
    Unary(JsUnaryOp, Reg, Reg),
    Copy(Reg, Reg),
    Read(usize, Reg, Reg),
    Forward(usize, Reg, Reg, u8),
    CheckIndex(usize, Reg),
    Test(Reg),
    SideExit(Reg),
    Jump(usize),
    JumpIfFalse(Reg, usize),
    /// Commit every pending store right now (used by nested loops whose
    /// outer writes must be visible to the inner loop).
    CommitStores,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::vm::numeric_loop) enum FieldKind {
    Number,
    Bool,
}

/// Flat snapshot of one own data property across a deduplicated object
/// table. The trailing `values` slot is a scratch dump slot so mid-plan
/// commits can safely ignore store entries that are not active yet.
pub(in crate::vm::numeric_loop) struct FieldTable {
    pub(in crate::vm::numeric_loop) prop: String,
    /// `Some(object)` where the property is present as an own data field.
    pub(in crate::vm::numeric_loop) objects: Vec<Option<ObjId>>,
    /// `objects.len()` readable values followed by one dump slot.
    pub(in crate::vm::numeric_loop) values: Vec<f64>,
    pub(in crate::vm::numeric_loop) kinds: Vec<FieldKind>,
    pub(in crate::vm::numeric_loop) written: bool,
}

impl FieldTable {
    pub(in crate::vm::numeric_loop) fn new(prop: String) -> Self {
        Self {
            prop,
            objects: Vec::new(),
            values: vec![0.0],
            kinds: Vec::new(),
            written: false,
        }
    }
    pub(in crate::vm::numeric_loop) fn push(&mut self, value: f64, kind: FieldKind, object: Option<ObjId>) {
        let at = self.objects.len();
        self.values.insert(at, value);
        self.objects.push(object);
        self.kinds.push(kind);
    }
}
struct Scalar<'a> {
    name: &'a str,
    env: EnvId,
    global: bool,
    entry: Reg,
    current: Reg,
    writable: bool,
}
enum Elements {
    Dense(ObjId),
    Properties(Vec<f64>),
    FieldTable(FieldTable),
    Ascii(JsString),
    Utf16(Box<[u16]>),
    Typed(TypedKind, Storage, usize, usize),
}
enum BorrowedBuf<'a> {
    Read(std::cell::Ref<'a, Vec<u8>>),
    Write(std::cell::RefMut<'a, Vec<u8>>),
}
impl BorrowedBuf<'_> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Read(r) => r,
            Self::Write(w) => w,
        }
    }
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Self::Write(w) => w,
            Self::Read(_) => unreachable!("validated writable typed buffer"),
        }
    }
}
struct Sequence {
    id: Option<ObjId>,
    elements: Elements,
    length: usize,
    writable: bool,
    /// Empty dense array that the loop appends to; stores may grow it.
    growable: bool,
}
#[derive(Clone, Copy)]
struct Store {
    sequence: usize,
    index: Reg,
    value: Reg,
}

/// A loop with one append statement and no observable calls can build a
/// UTF-16 suffix in one buffer. The old value stays intact until commit.
struct Append<'a> {
    name: &'a str,
    env: EnvId,
    global: bool,
    original: JsString,
    unit: Reg,
    suffix: Vec<u16>,
}
#[derive(Clone, Copy)]
enum Completion {
    Empty,
    Undefined,
    Number(Reg),
}
#[derive(Clone)]
struct Branch {
    fnid: ObjId,
    proto: Option<ObjId>,
    shape: u32,
}

/// Revalidated on every activation of a cached method template: the array,
/// per-element class, prototype, shape and own numeric snapshot fields.
struct MethodGuard {
    base: String,
    method: String,
    len: usize,
    branches: Vec<Branch>,
    guard_seq: usize,
    class_seq: Option<usize>,
    fields: Vec<(String, usize)>,
}

/// A closure created by an inlined factory in the loop body. Its captured
/// cell lives in a register; one real closure is materialized on flush.
struct VirtualClosure<'a> {
    name: &'a str,
    decl: &'a JsStmt,
    factory: Box<str>,
    cell: Box<str>,
    params: Box<[Box<str>]>,
    init: JsExpr,
    inner: std::sync::Arc<crate::ast::FunctionAst>,
    env: EnvId,
    global: bool,
    lexical: bool,
    state_entry: Reg,
    current: Reg,
    declared: bool,
}

struct Plan<'a> {
    scalars: Vec<Scalar<'a>>,
    arrays: Vec<Sequence>,
    buffers: Vec<Rc<std::cell::RefCell<Vec<u8>>>>,
    buffer_written: Vec<bool>,
    code: Cow<'a, [Op]>,
    const_regs: Vec<(f64, Reg)>,
    stores: Cow<'a, [Store]>,
    regs: Box<[f64; REGISTERS]>,
    count: usize,
    inspected: usize,
    completion: Completion,
    append: Option<Append<'a>>,
    method_guards: Vec<MethodGuard>,
    closures: Vec<VirtualClosure<'a>>,
    /// DR-1 closure-table metadata captured from compilation (used by the
    /// template cache; runtime execution reads only `arrays`/`stores`).
    table: Option<compiler::TableMeta>,
    // All references into the live heap and environment stay in this plan.
    template: Option<&'a Template>,
    inputs: Option<compiler::Inputs<'a>>,
}

struct Lowered {
    code: Vec<super::numeric_vm::BcInst>,
    stores: Vec<super::numeric_vm::DeferredStore>,
    completion_reg: i32,
    reduction: Option<reduction::Reduction>,
}

/// A counted `for` loop tail fused into `OP_LOOP_END_LT/LE`:
/// `counter = counter + step; iters++; if (counter <[/=] limit) goto body`.
struct LoopFuse {
    scalar: usize,
    lt: bool,
    entry: Reg,
    step: Reg,
    limit: Reg,
    step_idx: usize,
    old_current: Reg,
}

fn op_reads(op: Op, reg: Reg) -> bool {
    match op {
        Op::Arithmetic(_, l, r, _) => l == reg || r == reg,
        Op::Unary(_, a, _) | Op::Copy(a, _) | Op::Read(_, a, _) | Op::Forward(_, a, _, _) => {
            a == reg
        }
        Op::CheckIndex(_, i) => i == reg,
        Op::Test(v) | Op::SideExit(v) | Op::JumpIfFalse(v, _) => v == reg,
        Op::Jump(_) | Op::CommitStores => false,
    }
}

fn op_writes(op: Op, reg: Reg) -> bool {
    match op {
        Op::Arithmetic(_, _, _, d)
        | Op::Unary(_, _, d)
        | Op::Copy(_, d)
        | Op::Read(_, _, d)
        | Op::Forward(_, _, d, _) => d == reg,
        Op::CheckIndex(_, _)
        | Op::Test(_)
        | Op::SideExit(_)
        | Op::Jump(_)
        | Op::JumpIfFalse(_, _)
        | Op::CommitStores => false,
    }
}

/// Operations that may return `None`/exit `EXIT_DEOPT` halfway through an
/// iteration. Coalescing into a scalar entry register is only safe when no
/// such operation runs after the write, so a deopt never exposes uncommitted
/// iteration state in the entry register.
fn op_may_deopt(op: Op) -> bool {
    match op {
        Op::Read(..) | Op::Forward(..) | Op::CheckIndex(..) | Op::SideExit(..) => true,
        Op::Arithmetic(op, ..) => matches!(
            op,
            JsBinOp::BitAnd | JsBinOp::BitOr | JsBinOp::BitXor | JsBinOp::Shl | JsBinOp::Shr | JsBinOp::UShr
        ),
        Op::Unary(JsUnaryOp::BitNot, ..) => true,
        // A commit never fails; when it follows a write it is a safe point.
        _ => false,
    }
}

fn commit_plan_stores(
    rt: &mut JsRuntime,
    bufs: &mut [BorrowedBuf<'_>],
    arrays: &mut [Sequence],
    stores: &[Store],
    regs: &[f64],
) {
    for s in stores {
        arrays[s.sequence].save(
            rt,
            bufs,
            regs[s.index as usize] as usize,
            regs[s.value as usize],
        );
    }
}

fn retargetable(op: JsBinOp) -> bool {
    matches!(
        op,
        JsBinOp::Add
            | JsBinOp::Sub
            | JsBinOp::Mul
            | JsBinOp::Div
            | JsBinOp::Rem
            | JsBinOp::Pow
            | JsBinOp::BitAnd
            | JsBinOp::BitOr
            | JsBinOp::BitXor
            | JsBinOp::Shl
            | JsBinOp::Shr
            | JsBinOp::UShr
            | JsBinOp::Eq
            | JsBinOp::StrictEq
            | JsBinOp::Ne
            | JsBinOp::StrictNe
            | JsBinOp::Lt
            | JsBinOp::Le
            | JsBinOp::Gt
            | JsBinOp::Ge
    )
}

#[inline]
fn truth(v: f64) -> bool {
    v != 0. && !v.is_nan()
}
#[inline]
fn eval(op: JsBinOp, l: f64, r: f64) -> f64 {
    use JsBinOp::*;
    match op {
        // These operations only feed predicates. Numeric expressions
        // cannot observe the internal 0 / 1 representation of a boolean.
        Eq | StrictEq => f64::from(l == r),
        Ne | StrictNe => f64::from(l != r),
        Lt => f64::from(l < r),
        Gt => f64::from(l > r),
        Le => f64::from(l <= r),
        Ge => f64::from(l >= r),
        And => f64::from(truth(l) && truth(r)),
        Or => f64::from(truth(l) || truth(r)),
        _ => bigints::numeric(op, l, r),
    }
}
impl Sequence {
    #[inline]
    fn index(&self, n: f64) -> Option<usize> {
        let i = n as usize;
        (i < self.length && i as f64 == n).then_some(i)
    }
    #[inline]
    fn load(&self, rt: &JsRuntime, bufs: &[BorrowedBuf<'_>], n: f64) -> Option<f64> {
        let i = self.index(n)?;
        match &self.elements {
            Elements::Properties(data) => Some(data[i]),
            Elements::FieldTable(table) => Some(table.values[i]),
            Elements::Ascii(text) => Some(f64::from(text.as_bytes()[i])),
            Elements::Utf16(units) => Some(f64::from(units[i])),
            Elements::Dense(id) => {
                let ObjectKind::Array(a) = &rt.heap[id.0].kind else {
                    return None;
                };
                a.get_number(i)
            }
            Elements::Typed(kind, _, offset, slot) => {
                Some(kind.read_elem(bufs[*slot].as_slice(), *offset, i))
            }
        }
    }
    #[inline]
    fn save(&mut self, rt: &mut JsRuntime, bufs: &mut [BorrowedBuf<'_>], i: usize, n: f64) {
        match &mut self.elements {
            Elements::Dense(id) => {
                let id = *id;
                let obj = &mut rt.heap[id.0];
                let (old_len, new_len) = {
                    let ObjectKind::Array(a) = &mut obj.kind else {
                        unreachable!()
                    };
                    let old = a.len();
                    if i > old {
                        // Skipping indices creates holes; the object records
                        // them below, so keep the previous promotion fallback.
                        a.resize(i + 1, JsVal::Undefined);
                        a.set_value(i, JsVal::Number(n));
                    } else if i == old {
                        // Appending at the end keeps a compact numeric payload.
                        a.push_number(n);
                    } else {
                        a.set_value(i, JsVal::Number(n));
                    }
                    (old, a.len())
                };
                if i > old_len {
                    let holes = obj.array_holes_mut();
                    for h in old_len..i {
                        if let Err(at) = holes.binary_search(&h) {
                            holes.insert(at, h);
                        }
                    }
                }
                if let Some(s) = obj.sparse.as_deref_mut() {
                    if let Ok(at) = s.holes.binary_search(&i) {
                        s.holes.remove(at);
                    }
                    if new_len >= s.len as usize {
                        s.len = 0;
                    }
                    if s.len == 0 && s.holes.is_empty() {
                        obj.sparse = None;
                    }
                }
            }
            Elements::Typed(kind, _, offset, slot) => {
                let kind = *kind;
                let offset = *offset;
                let slot = *slot;
                kind.write_elem(bufs[slot].as_mut_slice(), offset, i, n)
            }
            Elements::FieldTable(table) => {
                if let Some(slot) = table.values.get_mut(i) {
                    *slot = n;
                } else {
                    table.values[table.objects.len()] = n;
                }
            }
            Elements::Properties(_) | Elements::Ascii(_) | Elements::Utf16(_) => unreachable!(),
        }
    }
    fn aliases(&self, other: &Self) -> bool {
        match (&self.elements, &other.elements) {
            (Elements::Typed(_, a, _, _), Elements::Typed(_, b, _, _)) => a.aliases(b),
            _ => self.id.is_some() && self.id == other.id,
        }
    }
}
impl Plan<'_> {
    // Only the stores preceding this read are visible. For typed views
    // overlay their byte intersections in program order. This gives precisely
    // the conversion and rounding of an ordinary write, even if the reader
    // has a different element size, type or byte offset.
    fn forwarded(
        &self,
        rt: &JsRuntime,
        bufs: &[BorrowedBuf<'_>],
        array: usize,
        at: f64,
        pending: u8,
    ) -> Option<f64> {
        let a = &self.arrays[array];
        let index = a.index(at)?;
        let reg = |r: Reg| self.regs[r as usize];
        match &a.elements {
            Elements::Dense(_) => {
                for (j, s) in self.stores.iter().enumerate().rev() {
                    if pending & (1 << j) != 0 && reg(s.index) == at {
                        return Some(reg(s.value));
                    }
                }
                a.load(rt, bufs, at)
            }
            Elements::Typed(kind, _, offset, slot) => {
                let width = kind.bytes_per_element();
                let start = offset + width * index;
                let mut value = [0u8; 8];
                value[..width].copy_from_slice(bufs[*slot].as_slice().get(start..start + width)?);
                for (j, s) in self.stores.iter().enumerate() {
                    if pending & (1 << j) == 0 {
                        continue;
                    }
                    let Elements::Typed(writer, _, base, _) = &self.arrays[s.sequence].elements else {
                        return None;
                    };
                    let size = writer.bytes_per_element();
                    let first = base + size * (reg(s.index) as usize);
                    let low = first.max(start);
                    let high = (first + size).min(start + width);
                    if low < high {
                        let mut bytes = [0u8; 8];
                        writer.write_elem(&mut bytes, 0, 0, reg(s.value));
                        value[low - start..high - start]
                            .copy_from_slice(&bytes[low - first..high - first]);
                    }
                }
                Some(kind.read_elem(&value, 0, 0))
            }
            Elements::Properties(_) | Elements::FieldTable(_) | Elements::Ascii(_) | Elements::Utf16(_) => None,
        }
    }
    // None -> deoptimize. Some(false) -> the test finished the loop.
    #[inline]
    fn one(
        &mut self,
        rt: &mut JsRuntime,
        bufs: &mut [BorrowedBuf<'_>],
        last: &mut JsVal,
    ) -> Option<bool> {
        let mut pc = 0usize;
        while pc < self.code.len() {
            let op = self.code[pc];
            pc += 1;
            match op {
                Op::Arithmetic(op, l, b, d) => {
                    let r = &mut self.regs;
                    r[d as usize] = eval(op, r[l as usize], r[b as usize])
                }
                Op::Unary(op, a, d) => {
                    let r = &mut self.regs;
                    let a = r[a as usize];
                    r[d as usize] = match op {
                        JsUnaryOp::Minus => -a,
                        JsUnaryOp::BitNot => (!integer_bits(a) as i32) as f64,
                        JsUnaryOp::Not => f64::from(!truth(a)),
                        _ => unreachable!(),
                    }
                }
                Op::Copy(a, d) => self.regs[d as usize] = self.regs[a as usize],
                Op::Read(array, i, d) => {
                    let v = self.arrays[array].load(rt, bufs, self.regs[i as usize])?;
                    self.regs[d as usize] = v;
                }
                Op::Forward(array, i, d, mask) => {
                    let index = self.regs[i as usize];
                    self.regs[d as usize] = self.forwarded(rt, bufs, array, index, mask)?;
                }
                Op::CheckIndex(array, i) => {
                    let n = self.regs[i as usize];
                    if self.arrays[array].growable {
                        if !(n >= 0. && n.is_finite() && n.fract() == 0. && n <= 1_000_000.) {
                            return None;
                        }
                    } else {
                        self.arrays[array].index(n)?;
                    }
                }
                Op::Test(v) => {
                    if !truth(self.regs[v as usize]) {
                        return Some(false);
                    }
                }
                Op::SideExit(v) => {
                    if truth(self.regs[v as usize]) {
                        return None;
                    }
                }
                Op::Jump(target) => pc = target,
                Op::JumpIfFalse(v, target) => {
                    if !truth(self.regs[v as usize]) {
                        pc = target;
                    }
                }
                Op::CommitStores => commit_plan_stores(
                    rt,
                    bufs,
                    &mut self.arrays,
                    &self.stores,
                    &self.regs[..],
                ),
            }
        }
        let r = &mut self.regs;
        // Register sources are immutable until the back edge. All array
        // writes have been bounds checked, including the last one.
        if let Some(output) = &mut self.append {
            // Limit transient storage and leave exact byte-length errors
            // near the string limit to the interpreter.
            if output.suffix.len() == 1 << 20
                || output.original.len() + (output.suffix.len() + 1) * 3 > MAX_CONCAT
            {
                return None;
            }
            output.suffix.push(integer_bits(r[output.unit as usize]) as u16);
        }
        commit_plan_stores(rt, bufs, &mut self.arrays, &self.stores, &r[..]);
        match self.completion {
            Completion::Empty => {}
            Completion::Undefined => *last = JsVal::Undefined,
            Completion::Number(n) => *last = JsVal::Number(r[n as usize]),
        }
        for scalar in &self.scalars {
            if scalar.entry != scalar.current {
                r[scalar.entry as usize] = r[scalar.current as usize];
            }
        }
        for closure in &self.closures {
            if closure.current != closure.state_entry {
                r[closure.state_entry as usize] = r[closure.current as usize];
            }
        }
        Some(true)
    }
    fn lower(&self) -> Option<Lowered> {
        use super::numeric_vm::*;
        let n = self.code.len();
        let allow = self.closures.is_empty() && self.append.is_none();
        let mut loop_fuse: Option<LoopFuse> = None;
        if allow && n >= 4 {
            let first = self.code[0];
            let second = self.code[1];
            let last = self.code[n - 1];
            if let (
                Op::Arithmetic(cmp, l, r, cd),
                Op::Test(t),
                Op::Arithmetic(JsBinOp::Add, sl, sr, sd),
            ) = (first, second, last)
                && matches!(cmp, JsBinOp::Lt | JsBinOp::Le)
                && t == cd
                && l != r
                && sl == l
                && let Some(si) = self
                    .scalars
                    .iter()
                    .position(|s| s.writable && s.entry == l && s.current == sd)
                && !self.scalars.iter().any(|s| s.entry == sd)
                && !self.code.iter().any(|op| op_writes(*op, l))
                && !matches!(
                    self.completion,
                    Completion::Number(cn) if cn == l || cn == sd
                )
            {
                loop_fuse = Some(LoopFuse {
                    scalar: si,
                    lt: cmp == JsBinOp::Lt,
                    entry: l,
                    step: sr,
                    limit: r,
                    step_idx: n - 1,
                    old_current: sd,
                });
            }
        }

        let mut map: [Reg; REGISTERS] = std::array::from_fn(|i| i as Reg);
        let mut scalar_eff: Vec<Reg> = self.scalars.iter().map(|s| s.current).collect();
        if let Some(f) = &loop_fuse {
            scalar_eff[f.scalar] = f.entry;
            map[f.old_current as usize] = f.entry;
        }
        if allow {
            for (si, s) in self.scalars.iter().enumerate() {
                if loop_fuse.as_ref().is_some_and(|f| f.scalar == si) || s.current == s.entry {
                    continue;
                }
                let r = s.current;
                let e = s.entry;
                if map[r as usize] != r
                    || self.scalars.iter().filter(|o| o.current == r).count() != 1
                {
                    continue;
                }
                let mut def = None;
                let mut dup = false;
                for (i, op) in self.code.iter().enumerate() {
                    if op_writes(*op, r) {
                        if def.is_some() {
                            dup = true;
                        }
                        def = Some(i);
                    }
                }
                if dup {
                    continue;
                }
                let Some(k) = def else { continue };
                let Op::Arithmetic(bop, l, rr, d) = self.code[k] else {
                    continue;
                };
                if d != r || l == r || rr == r || !retargetable(bop) {
                    continue;
                }
                if self.code[..k]
                    .iter()
                    .any(|op| op_reads(*op, r) || op_writes(*op, r))
                {
                    continue;
                }
                if self.code[k + 1..]
                    .iter()
                    .any(|op| op_reads(*op, e) || op_writes(*op, e) || op_may_deopt(*op))
                {
                    continue;
                }
                if matches!(self.completion, Completion::Number(cn) if cn == e)
                    || self.stores.iter().any(|st| st.index == e || st.value == e)
                {
                    continue;
                }
                map[r as usize] = e;
                scalar_eff[si] = e;
            }
        }
        let m = |r: Reg| map[r as usize];

        let mut targeted = vec![false; n + 1];
        for op in self.code.iter() {
            match *op {
                Op::Jump(target) | Op::JumpIfFalse(_, target) if target <= n => {
                    targeted[target] = true;
                }
                _ => {}
            }
        }

        let const_i32 = |reg: Reg| -> Option<i32> {
            let (v, _) = self.const_regs.iter().find(|(_, r)| *r == reg)?;
            if v.is_finite() && *v >= i32::MIN as f64 && *v <= i32::MAX as f64 {
                Some(*v as i64 as i32)
            } else {
                None
            }
        };
        let used_elsewhere = |reg: Reg, skip_a: usize, skip_b: Option<usize>| -> bool {
            for (j, op) in self.code.iter().enumerate() {
                if j == skip_a || Some(j) == skip_b {
                    continue;
                }
                if op_reads(*op, reg) || op_writes(*op, reg) {
                    return true;
                }
            }
            if matches!(self.completion, Completion::Number(cn) if m(cn) == reg) {
                return true;
            }
            if self
                .stores
                .iter()
                .any(|st| m(st.index) == reg || m(st.value) == reg)
            {
                return true;
            }
            scalar_eff.iter().any(|&r| r == reg)
        };

        // Lower the SSA `Op` stream into flat 8-byte `BcInst` bytecode.
        let mut code: Vec<BcInst> = Vec::with_capacity(n + self.scalars.len() + 4);
        let mut starts: Vec<usize> = vec![0; n + 1];
        let mut next_reg = self.count;
        let mut body_start = 0usize;
        let mut i = 0usize;
        while i < n {
            starts[i] = code.len();
            if i == 2 && loop_fuse.is_some() {
                body_start = code.len();
            }
            if let Some(f) = &loop_fuse
                && i == f.step_idx
            {
                i += 1;
                continue;
            }
            let op = self.code[i];
            if allow
                && i + 1 < n
                && !targeted[i + 1]
                && !loop_fuse.as_ref().is_some_and(|f| f.step_idx == i + 1)
            {
                let next = self.code[i + 1];
                if let (Op::Arithmetic(JsBinOp::BitAnd, bl, br, bd), Op::Arithmetic(JsBinOp::Add, al, ar, ad)) =
                    (op, next)
                    && m(ar) == bd
                    && m(bd) == bd
                    && m(al) != bd
                    && !used_elsewhere(bd, i, Some(i + 1))
                    && let Some((var, ci)) = if let Some(ci) = const_i32(bl) {
                        Some((br, ci))
                    } else if let Some(ci) = const_i32(br) {
                        Some((bl, ci))
                    } else {
                        None
                    }
                {
                    code.push(BcInst::new(OP_ADD_AND_IMM, m(ad), m(al), m(var), ci));
                    starts[i + 1] = code.len();
                    i += 2;
                    continue;
                }
                if let (Op::Arithmetic(JsBinOp::Add, l1, r1, d1), Op::Arithmetic(JsBinOp::Add, l2, r2, d2)) =
                    (op, next)
                    && m(r2) == m(d1)
                    && m(d1) == d1
                    && m(l2) != d1
                    && m(l1) != d1
                    && m(r1) != d1
                    && !used_elsewhere(d1, i, Some(i + 1))
                {
                    code.push(BcInst::new(
                        OP_ADD_ADD,
                        m(d2),
                        m(l2),
                        m(l1),
                        i32::from(m(r1)),
                    ));
                    starts[i + 1] = code.len();
                    i += 2;
                    continue;
                }
            }
            if allow
                && let Op::Arithmetic(JsBinOp::BitAnd, bl, br, bd) = op
                && let Some((var, ci)) = if let Some(ci) = const_i32(bl) {
                    Some((br, ci))
                } else if let Some(ci) = const_i32(br) {
                    Some((bl, ci))
                } else {
                    None
                }
            {
                code.push(BcInst::new(OP_BIT_AND_IMM, m(bd), m(var), 0, ci));
                i += 1;
                continue;
            }
            if allow
                && i + 1 < n
                && !targeted[i + 1]
                && let Op::CheckIndex(guard, ki) = op
                && let Op::Read(seq, ri, rd) = self.code[i + 1]
                && ki == ri
                && guard <= u8::MAX as usize
                && seq <= u8::MAX as usize
            {
                code.push(BcInst::new(
                    OP_CHECK_LOAD_SEQ,
                    m(rd),
                    seq as u8,
                    m(ki),
                    guard as i32,
                ));
                starts[i + 1] = code.len();
                i += 2;
                continue;
            }
            match op {
                Op::Test(v) => code.push(BcInst::new(OP_TEST_EXIT, 0, m(v), 0, 0)),
                Op::SideExit(v) => code.push(BcInst::new(OP_SIDE_EXIT, 0, m(v), 0, 0)),
                Op::Copy(a, d) => code.push(BcInst::new(OP_MOVE, m(d), m(a), 0, 0)),
                Op::Unary(uop, a, d) => {
                    let opc = match uop {
                        JsUnaryOp::Minus => OP_NEG,
                        JsUnaryOp::BitNot => OP_BIT_NOT,
                        JsUnaryOp::Not => OP_NOT,
                        _ => return None,
                    };
                    code.push(BcInst::new(opc, m(d), m(a), 0, 0));
                }
                Op::Arithmetic(bop, l, r, d) => {
                    use JsBinOp::*;
                    match bop {
                        And => {
                            code.push(BcInst::new(OP_MOVE, m(d), m(l), 0, 0));
                            let j = code.len();
                            code.push(BcInst::new(OP_JUMP_IF_FALSE, 0, m(l), 0, 0));
                            code.push(BcInst::new(OP_MOVE, m(d), m(r), 0, 0));
                            code[j].imm = code.len() as i32;
                        }
                        Or => {
                            if next_reg >= REGISTERS {
                                return None;
                            }
                            let tmp = next_reg as Reg;
                            next_reg += 1;
                            code.push(BcInst::new(OP_MOVE, m(d), m(l), 0, 0));
                            code.push(BcInst::new(OP_NOT, tmp, m(l), 0, 0));
                            let j = code.len();
                            code.push(BcInst::new(OP_JUMP_IF_FALSE, 0, tmp, 0, 0));
                            code.push(BcInst::new(OP_MOVE, m(d), m(r), 0, 0));
                            code[j].imm = code.len() as i32;
                        }
                        _ => {
                            let opc = match bop {
                                Add => OP_ADD,
                                Sub => OP_SUB,
                                Mul => OP_MUL,
                                Div => OP_DIV,
                                Rem => OP_REM,
                                Pow => OP_POW,
                                BitAnd => OP_BIT_AND,
                                BitOr => OP_BIT_OR,
                                BitXor => OP_BIT_XOR,
                                Shl => OP_SHL,
                                Shr => OP_SHR,
                                UShr => OP_USHR,
                                Lt => OP_LT,
                                Le => OP_LE,
                                Gt => OP_GT,
                                Ge => OP_GE,
                                Eq | StrictEq => OP_EQ,
                                Ne | StrictNe => OP_NE,
                                _ => return None,
                            };
                            code.push(BcInst::new(opc, m(d), m(l), m(r), 0));
                        }
                    }
                }
                Op::CheckIndex(arr, idx) => {
                    code.push(BcInst::new(OP_CHECK_INDEX, 0, arr as u8, m(idx), 0))
                }
                Op::Jump(_) => code.push(BcInst::new(OP_JUMP, 0, 0, 0, 0)),
                Op::JumpIfFalse(v, _) => {
                    code.push(BcInst::new(OP_JUMP_IF_FALSE, 0, m(v), 0, 0))
                }
                Op::Read(arr, idx, d) => {
                    code.push(BcInst::new(OP_LOAD_SEQ, m(d), arr as u8, m(idx), 0))
                }
                Op::CommitStores => code.push(BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0)),
                Op::Forward(arr, idx, d, mask) => {
                    if !matches!(self.arrays[arr].elements, Elements::Dense(_)) {
                        return None;
                    }
                    code.push(BcInst::new(
                        OP_FORWARD_F64,
                        m(d),
                        arr as u8,
                        m(idx),
                        mask as i32,
                    ));
                }
            }
            i += 1;
        }
        starts[n] = code.len();

        for (idx, op) in self.code.iter().enumerate() {
            let target = match *op {
                Op::Jump(target) | Op::JumpIfFalse(_, target) => target,
                _ => continue,
            };
            let to = *starts.get(target)?;
            let at = *starts.get(idx)?;
            let inst = code.get_mut(at)?;
            if !matches!(inst.op, OP_JUMP | OP_JUMP_IF_FALSE) {
                return None;
            }
            inst.imm = i32::try_from(to).ok()?;
        }

        let stores: Vec<DeferredStore> = self
            .stores
            .iter()
            .map(|s| DeferredStore {
                seq: s.sequence as u32,
                idx_reg: m(s.index),
                val_reg: m(s.value),
                _pad: 0,
            })
            .collect();
        if !stores.is_empty() {
            code.push(BcInst::new(OP_COMMIT_STORES, 0, 0, 0, 0));
        }

        let completion_reg: i32 = match self.completion {
            Completion::Number(n) => {
                let n = m(n);
                let copied = self
                    .scalars
                    .iter()
                    .enumerate()
                    .any(|(i, s)| s.entry == n && scalar_eff[i] != s.entry);
                if copied {
                    if next_reg >= REGISTERS {
                        return None;
                    }
                    let comp = next_reg as Reg;
                    code.push(BcInst::new(OP_MOVE, comp, n, 0, 0));
                    comp as i32
                } else {
                    n as i32
                }
            }
            Completion::Empty | Completion::Undefined => -1,
        };

        for (i, s) in self.scalars.iter().enumerate() {
            let cur = m(scalar_eff[i]);
            if s.entry != cur {
                code.push(BcInst::new(OP_MOVE, s.entry, cur, 0, 0));
            }
        }
        for closure in &self.closures {
            if closure.current != closure.state_entry {
                code.push(BcInst::new(
                    OP_MOVE,
                    closure.state_entry,
                    closure.current,
                    0,
                    0,
                ));
            }
        }
        if let Some(f) = &loop_fuse {
            let opc = if f.lt { OP_LOOP_END_LT } else { OP_LOOP_END_LE };
            code.push(BcInst::new(
                opc,
                f.entry,
                m(f.step),
                m(f.limit),
                i32::try_from(body_start).ok()?,
            ));
        } else {
            code.push(BcInst::new(OP_BACKEDGE, 0, 0, 0, 0));
        }

        Some(Lowered {
            code,
            stores,
            completion_reg,
            reduction: reduction::Reduction::detect(self),
        })
    }

    fn try_run_bytecode(
        &mut self,
        rt: &mut JsRuntime,
        bufs: &mut [BorrowedBuf<'_>],
        last: &mut JsVal,
        cost: usize,
    ) -> Option<(bool, bool, u32)> {
        use super::numeric_vm::*;
        if self.append.is_some() || self.arrays.iter().any(|a| a.growable) {
            return None;
        }

        // 1. Prepare contiguous `SeqDesc` descriptors (snapshotting small dense numeric arrays).
        let mut dense_snapshots: Vec<(usize, ObjId, Vec<f64>, bool, Option<Vec<u8>>)> =
            Vec::new();
        let mut seq_kinds: Vec<u32> = Vec::with_capacity(self.arrays.len());
        let mut array_written = vec![false; self.arrays.len()];
        for s in self.stores.iter() {
            array_written[s.sequence] = true;
        }
        for (idx, arr) in self.arrays.iter().enumerate() {
            match &arr.elements {
                Elements::Properties(_) | Elements::FieldTable(_) => seq_kinds.push(SEQ_F64),
                Elements::Ascii(_) | Elements::Utf16(_) if array_written[idx] => return None,
                Elements::Ascii(_) => seq_kinds.push(SEQ_U8),
                Elements::Utf16(_) => seq_kinds.push(SEQ_U16),
                Elements::Dense(id) => {
                    if arr.length > 8192 {
                        return None;
                    }
                    let ObjectKind::Array(items) = &rt.heap[id.0].kind else {
                        return None;
                    };
                    let mut snap = Vec::with_capacity(items.len());
                    let mut defined: Option<Vec<u8>> = None;
                    for (i, item) in items.iter().enumerate() {
                        match item {
                            JsVal::Number(v) => snap.push(v),
                            _ => {
                                snap.push(0.0);
                                // Allocate a validity map only for a mixed or
                                // sparse array. All preceding values are numbers.
                                let bits = defined.get_or_insert_with(|| vec![0xff; items.len().div_ceil(8)]);
                                bits[i >> 3] &= !(1 << (i & 7));
                            }
                        }
                    }
                    dense_snapshots.push((idx, *id, snap, array_written[idx], defined));
                    seq_kinds.push(SEQ_F64);
                }
                Elements::Typed(kind, _, _, _) => {
                    let sk = match kind {
                        TypedKind::Float64 => SEQ_F64,
                        TypedKind::Uint8 => SEQ_U8,
                        TypedKind::Int8 => SEQ_I8,
                        TypedKind::Uint8Clamped => SEQ_U8_CLAMPED,
                        TypedKind::Uint16 => SEQ_U16,
                        TypedKind::Int16 => SEQ_I16,
                        TypedKind::Uint32 => SEQ_U32,
                        TypedKind::Int32 => SEQ_I32,
                        TypedKind::Float32 => SEQ_F32,
                        TypedKind::Float16 | TypedKind::BigInt64 | TypedKind::BigUint64 => {
                            return None;
                        }
                    };
                    seq_kinds.push(sk);
                }
            }
        }

        // 2. Lower once for an immutable, validated template. Nothing
        // pointing into this activation is stored in the bytecode.
        let local;
        let lowered = if let Some(template) = self.template {
            template.lowered.get_or_init(|| self.lower()).as_ref()?
        } else {
            local = self.lower()?;
            &local
        };
        let code = &lowered.code;
        let stores = &lowered.stores;
        let completion_reg = lowered.completion_reg;

        // 3. Build `SeqDesc` pointer table (borrowing `bufs`, `Properties`, and `dense_snapshots`).
        let mut seqs: Vec<SeqDesc> = Vec::with_capacity(self.arrays.len());
        let mut snap_cursor = 0usize;
        for (idx, arr) in self.arrays.iter().enumerate() {
            let kind = seq_kinds[idx];
            let (ptr, defined) = match &arr.elements {
                Elements::Properties(data) => (data.as_ptr() as *mut u8, 0usize),
                Elements::FieldTable(table) => (table.values.as_ptr() as *mut u8, 0usize),
                // Read-only. The plan retains every string until all chunks
                // have completed, and only Op::Read can refer to these slots.
                Elements::Ascii(text) => (text.as_ptr().cast_mut(), 0usize),
                Elements::Utf16(units) => (units.as_ptr().cast::<u8>().cast_mut(), 0usize),
                Elements::Dense(_) => {
                    let (_, _, snap, _, bits) = &mut dense_snapshots[snap_cursor];
                    snap_cursor += 1;
                    let defined = match bits {
                        Some(bits) => bits.as_mut_ptr() as usize,
                        None => 0,
                    };
                    (snap.as_mut_ptr().cast::<u8>(), defined)
                }
                Elements::Typed(_, _, offset, slot) => {
                    let p = match &mut bufs[*slot] {
                        BorrowedBuf::Read(r) => r.as_ptr().wrapping_add(*offset) as *mut u8,
                        BorrowedBuf::Write(w) => w.as_mut_ptr().wrapping_add(*offset),
                    };
                    (p, 0usize)
                }
            };
            seqs.push(SeqDesc {
                ptr,
                len: arr.length,
                kind,
                _pad: 0,
                defined,
            });
        }

        #[cfg(any(test, feature = "conformance"))]
        NUMERIC_BYTECODE_STATS.with(|c| {
            let (entries, chunks, iters, bitmaps) = c.get();
            let defined_snaps = seqs.iter().filter(|d| d.defined != 0).count() as u64;
            c.set((entries + 1, chunks, iters, bitmaps + defined_snaps));
        });

        // 4. Execute in 4096-iteration chunks inside the bytecode VM so
        //    interrupts remain responsive within microseconds with zero per-iter overhead.
        let mut total_iters = 0u32;
        let mut last_comp = 0.0f64;
        let (finished, interrupted) = loop {
            if crate::interrupt::requested() {
                break (false, true);
            }
            let max_iters = (rt.step_budget / cost) as u64;
            if max_iters == 0 {
                break (false, false);
            }
            let chunk = max_iters.min(4096);
            let fused = lowered.reduction.and_then(|sum| {
                let array = &self.arrays[0];
                let dense = match &array.elements {
                    Elements::Dense(_) => {
                        let (_, _, values, _, bitmap) = dense_snapshots.first()?;
                        if bitmap.is_some() { return None; }
                        Some(values.as_slice())
                    }
                    Elements::Properties(data) => Some(data.as_slice()),
                    _ => None,
                };
                sum.run(&mut self.regs, array, bufs, dense, chunk)
            });
            let mut ctx = VmExecCtx {
                code: code.as_ptr(),
                regs: self.regs.as_mut_ptr(),
                seqs: seqs.as_ptr(),
                consts: std::ptr::null(),
                stores: stores.as_ptr(),
                store_count: stores.len() as u32,
                exit_status: EXIT_DEOPT,
                budget_iters: chunk,
                iters_done: 0,
                completion_val: 0.0,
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
            if let Some((count, value)) = fused {
                ctx.iters_done = count;
                ctx.completion_val = value;
                ctx.exit_status = if count == chunk { EXIT_BUDGET } else { EXIT_FINISHED };
            } else {
                // SAFETY: All pointers, register indices (< 128), sequence bounds, and jump
                // targets were validated during lowering above and live across this call.
                #[cfg(test)]
                if FORCE_PORTABLE_BYTECODE.with(|f| f.get()) {
                    unsafe { exec_bytecode_portable(&mut ctx) };
                } else {
                    unsafe { exec_bytecode(&mut ctx) };
                }
                #[cfg(not(test))]
                unsafe {
                    exec_bytecode(&mut ctx)
                };
            }
            #[cfg(any(test, feature = "conformance"))]
            NUMERIC_BYTECODE_STATS.with(|c| {
                let (entries, chunks, iters, bitmaps) = c.get();
                c.set((entries, chunks + 1, iters + ctx.iters_done, bitmaps));
            });
            #[cfg(test)]
            CANCEL_AFTER_CHUNKS.with_borrow_mut(|hook| {
                if let Some((interrupt, remaining)) = hook.as_mut() {
                    if *remaining <= 1 {
                        interrupt.cancel();
                        *hook = None;
                    } else {
                        *remaining -= 1;
                    }
                }
            });
            let done = ctx.iters_done as usize;
            crate::profiler::sample(rt);
            if done > 0 {
                rt.step_budget = rt.step_budget.saturating_sub(done * cost);
                total_iters = total_iters.saturating_add(done as u32);
                last_comp = ctx.completion_val;
            }
            match ctx.exit_status {
                EXIT_FINISHED => {
                    rt.step_budget = rt.step_budget.saturating_sub(1);
                    break (true, false);
                }
                EXIT_BUDGET => continue,
                _ => break (false, false),
            }
        };

        // 5. Commit written dense array snapshots & completion value back to VM heap.
        if total_iters > 0 {
            for (_, id, snap, written, bits) in dense_snapshots {
                if written && let ObjectKind::Array(items) = &mut rt.heap[id.0].kind {
                    match bits {
                        None => {
                            for (i, v) in snap.into_iter().enumerate() {
                                if i < items.len() {
                                    items.set_value(i, JsVal::Number(v));
                                }
                            }
                        }
                        Some(bits) => {
                            for (i, v) in snap.into_iter().enumerate() {
                                if bits[i >> 3] & (1 << (i & 7)) != 0 && i < items.len() {
                                    items.set_value(i, JsVal::Number(v));
                                }
                            }
                            let len = items.len();
                            if let Some(s) = rt.heap[id.0].sparse.as_deref_mut() {
                                s.holes.retain(|&h| {
                                    h >= len || bits[h >> 3] & (1 << (h & 7)) == 0
                                });
                            }
                        }
                    }
                }
            }
            match self.completion {
                Completion::Empty => {}
                Completion::Undefined => *last = JsVal::Undefined,
                Completion::Number(_) => *last = JsVal::Number(last_comp),
            }
        }

        Some((finished, interrupted, total_iters))
    }

    fn flush(&mut self, rt: &mut JsRuntime, last: &mut JsVal) {
        if let Some(mut output) = self.append.take() {
            output.original.append_js(&JsString::from_units(&output.suffix));
            let result = JsVal::Str(output.original);
            rt.envs[output.env.0].bindings.get_mut(output.name).unwrap().val = result.clone();
            if output.global {
                rt.heap[rt.global_obj.0].props.get_mut(output.name).unwrap().value = result.clone();
            }
            *last = result;
        }
        for s in &self.scalars {
            if s.current == s.entry {
                continue;
            }
            let n = self.regs[s.entry as usize];
            let binding = rt.envs[s.env.0].bindings.get_mut(s.name).unwrap();
            binding.val = JsVal::Number(n);
            if s.global {
                rt.heap[rt.global_obj.0]
                    .props
                    .get_mut(s.name)
                    .unwrap()
                    .value = JsVal::Number(n);
            }
        }
        for array in &self.arrays {
            let Elements::FieldTable(table) = &array.elements else {
                continue;
            };
            if !table.written {
                continue;
            }
            let mut at = 0usize;
            while at < table.objects.len() {
                let Some(oid) = table.objects[at] else {
                    at += 1;
                    continue;
                };
                let value = JsVal::Number(table.values[at]);
                if let Some(slot) = rt.heap[oid.0].props.get_mut(table.prop.as_str()) {
                    slot.value = value;
                }
                at += 1;
            }
        }
        for closure in &self.closures {
            if closure.lexical {
                continue;
            }
            let value = JsVal::Number(self.regs[closure.state_entry as usize]);
            let parent = rt.global_env;
            let env = rt.alloc_env(Some(parent), false);
            rt.envs[env.0].bindings.insert(
                JsString::from(&*closure.cell),
                EnvEntry {
                    val: value,
                    is_const: false,
                    readonly_silent: false,
                    uninitialized: false,
                    lexical: false,
                    deletable: false,
                },
            );
            let fn_val = rt.instantiate_user_fn(closure.inner.clone(), env, None, None);
            if closure.global {
                let strict = rt.envs[closure.env.0].strict;
                let assigned = match rt.global_cache_entry(closure.name) {
                    IdentCacheEntry::Global(_, env_idx, prop_idx) => {
                        rt.assign_global_cached(closure.name, &fn_val, strict, env_idx, prop_idx)
                    }
                    _ => None,
                };
                if !matches!(assigned, Some(Ok(()))) {
                    if let Some(entry) = rt.envs[closure.env.0].bindings.get_mut(closure.name) {
                        entry.val = fn_val.clone();
                    }
                    if let Some(slot) = rt.heap[rt.global_obj.0].props.get_mut(closure.name) {
                        slot.value = fn_val;
                    }
                }
            } else if let Some(entry) = rt.envs[closure.env.0].bindings.get_mut(closure.name) {
                entry.val = fn_val;
            }
        }
    }
}

impl JsRuntime {
    /// Resets per-thread numeric bytecode observability counters.
    #[cfg(any(test, feature = "conformance"))]
    pub fn reset_numeric_bytecode_stats(&self) {
        NUMERIC_BYTECODE_STATS.with(|c| c.set((0, 0, 0, 0)));
    }

    /// Returns `(entries, chunks, iters, defined_bitmap_snapshots)` recorded by
    /// `Plan::try_run_bytecode` on the current thread since the last reset.
    #[cfg(any(test, feature = "conformance"))]
    pub fn numeric_bytecode_stats(&self) -> (u64, u64, u64, u64) {
        NUMERIC_BYTECODE_STATS.with(|c| c.get())
    }

    /// Enter after the ordinary initializer and increment, before the
    /// condition. The current per-iteration lexical environment is fresh.
    pub(super) fn numeric_loop(
        &mut self,
        env: EnvId,
        test: &JsExpr,
        body: &JsStmt,
        step: Option<&JsExpr>,
        this_val: &JsVal,
        hot: &crate::ast::LoopHot,
        last: &mut JsVal,
        warm: &mut u8,
    ) -> Result<bool, JsVal> {
        *warm = u8::MAX;
        if self.step_budget < 64 || ferrum_platform::stack_is_low() {
            return Ok(false);
        }
        let Some(mut plan) = Plan::prepare(self, env, test, body, step, this_val, hot) else {
            return Ok(false);
        };
        hot.mark_hot(self.runtime_id);
        let owned_buffers = std::mem::take(&mut plan.buffers);
        let mut bufs = Vec::with_capacity(owned_buffers.len());
        for (buf, &written) in owned_buffers.iter().zip(&plan.buffer_written) {
            if written {
                let Ok(m) = buf.try_borrow_mut() else {
                    return Ok(false);
                };
                bufs.push(BorrowedBuf::Write(m));
            } else {
                let Ok(r) = buf.try_borrow() else {
                    return Ok(false);
                };
                bufs.push(BorrowedBuf::Read(r));
            }
        }
        self.step_budget = self.step_budget.saturating_sub(plan.inspected.div_ceil(8));
        let cost = plan.code.len().div_ceil(16).max(1);
        let (finished, interrupted, iters) = if let Some(res) =
            plan.try_run_bytecode(self, &mut bufs, last, cost)
        {
            res
        } else {
            let mut iters = 0u32;
            let (finished, interrupted) = loop {
                if iters & 1023 == 0 {
                    crate::profiler::sample(self);
                }
                if iters & 255 == 0 && crate::interrupt::requested() {
                    break (false, true);
                }
                if self.step_budget < cost {
                    break (false, false);
                }
                match plan.one(self, &mut bufs, last) {
                    Some(true) => {
                        self.step_budget -= cost;
                        iters += 1;
                    }
                    Some(false) => {
                        self.step_budget -= 1;
                        break (true, false);
                    }
                    None => break (false, false),
                }
            };
            (finished, interrupted, iters)
        };
        drop(bufs);
        drop(owned_buffers);
        if iters != 0 {
            plan.flush(self, last);
        }
        if interrupted {
            self.step_budget = 0;
            return Err(self.throw_str("AbortError: Script interrupted"));
        }
        if iters >= u32::from(WARMUP) {
            // A hot straight-line loop may inline a numeric helper. Keep
            // this fast path when the surrounding function later warms up.
            if finished {
                hot.accelerated.store(true, Ordering::Relaxed);
            }
            *warm = 0;
        }
        Ok(finished)
    }
}

#[inline]
pub(super) fn warm_start(hot: bool) -> u8 {
    if hot { WARMUP - 1 } else { 0 }
}

#[inline]
pub(super) fn hot(warm: &mut u8) -> bool {
    *warm = warm.saturating_add(1);
    *warm == WARMUP
}

#[cfg(test)]
mod tests {
    use super::*;
    mod reuse;
    mod closures;
    mod dependent;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    struct ForcePortableGuard(bool);

    impl ForcePortableGuard {
        fn set(force: bool) -> Self {
            let prev = FORCE_PORTABLE_BYTECODE.with(|f| f.replace(force));
            Self(prev)
        }
    }

    impl Drop for ForcePortableGuard {
        fn drop(&mut self) {
            FORCE_PORTABLE_BYTECODE.with(|f| f.set(self.0));
        }
    }

    fn test_runtime() -> JsRuntime {
        JsRuntime::new(
            parse_html("<body>"),
            Url::parse("https://test.example/").unwrap(),
            HttpClient::new(),
        )
    }

    fn eval_with_mode(source: &str, force_portable: bool) -> (String, (u64, u64, u64, u64)) {
        let _guard = ForcePortableGuard::set(force_portable);
        let mut rt = test_runtime();
        rt.reset_numeric_bytecode_stats();
        let val = rt.eval_script(source).unwrap_or_else(|e| panic!("{e}"));
        let stats = rt.numeric_bytecode_stats();
        (rt.val_to_string(&val), stats)
    }

    #[test]
    fn js_sparse_and_non_numeric_loops_match_across_portable_and_default_vm() {
        let expected_undefined_and_string =
            format!("true|true|true|35X{}|true|true", "1".repeat(28));
        let scenarios: &[(&str, &str, &str)] = &[
            (
                "hole_read_with_proto_getter_and_no_duplicate_effects",
                r#"
                let protoHits = 0;
                let a = new Array(80).fill(1);
                a[25] = 0;
                delete a[40];
                let hits = new Array(80).fill(0);
                let sum = 0;
                Object.defineProperty(Array.prototype, 40, {
                    configurable: true,
                    get() { protoHits++; return 1000; }
                });
                let out;
                try {
                    for (let i = 0; i < a.length; i++) {
                        hits[i] += 1;
                        sum += a[i];
                    }
                    let allOnce = hits.every(x => x === 1);
                    out = [sum, protoHits, 40 in a, Object.hasOwn(a, 40), allOnce, a[25]].join('|');
                } finally {
                    delete Array.prototype[40];
                }
                out
                "#,
                "1078|1|true|false|true|0",
            ),
            (
                "undefined_and_string_after_warmup",
                r#"
                let a = new Array(64).fill(2);
                a[20] = 0;
                a[35] = undefined;
                let hits1 = new Array(64).fill(0);
                let s1 = 0;
                for (let i = 0; i < a.length; i++) {
                    hits1[i] += 1;
                    s1 += a[i];
                }

                let b = new Array(64).fill(1);
                b[35] = "X";
                let hits2 = new Array(64).fill(0);
                let s2 = 0;
                for (let i = 0; i < b.length; i++) {
                    hits2[i] += 1;
                    s2 += b[i];
                }
                [
                    Number.isNaN(s1), 35 in a, hits1.every(x => x === 1),
                    s2, 35 in b, hits2.every(x => x === 1)
                ].join('|')
                "#,
                &expected_undefined_and_string,
            ),
            (
                "write_into_holes_sets_defined_and_keeps_untouched_holes",
                r#"
                let a = new Array(80);
                for (let i = 0; i < 20; i++) a[i] = i;
                a[45] = undefined;
                a[50] = "str";
                for (let i = 0; i < 60; i++) {
                    a[i] = i * 3 + 1;
                }
                let readSum = 0;
                for (let i = 0; i < 60; i++) {
                    readSum += a[i];
                }
                [
                    readSum,
                    30 in a, a[30],
                    45 in a, a[45],
                    50 in a, a[50],
                    59 in a, a[59],
                    60 in a, 79 in a
                ].join('|')
                "#,
                "5370|true|91|true|136|true|151|true|178|false|false",
            ),
            (
                "deferred_write_then_forward_miss_on_hole_does_not_commit_or_duplicate",
                r#"
                let a = new Array(64).fill(5);
                delete a[36];
                let writes = new Array(64).fill(0);
                let sum = 0;
                for (let i = 0; i < 63; i++) {
                    a[i] = i + 10;
                    writes[i] += 1;
                    sum += a[i + 1];
                }
                [
                    Number.isNaN(sum),
                    a[35], a[36], 36 in a,
                    writes.slice(0, 63).every(x => x === 1)
                ].join('|')
                "#,
                "true|45|46|true|true",
            ),
        ];

        for &(name, src, expected) in scenarios {
            let (native_res, native_stats) = eval_with_mode(src, false);
            let (portable_res, portable_stats) = eval_with_mode(src, true);
            assert!(
                native_stats.0 > 0 && native_stats.2 > 0 && native_stats.3 > 0,
                "{name}: default VM did not enter bytecode with defined bitmap: {native_stats:?}"
            );
            assert!(
                portable_stats.0 > 0 && portable_stats.2 > 0 && portable_stats.3 > 0,
                "{name}: portable VM did not enter bytecode with defined bitmap: {portable_stats:?}"
            );
            assert_eq!(
                native_res, expected,
                "{name}: default VM result differed from expected output"
            );
            assert_eq!(
                portable_res, expected,
                "{name}: portable VM result differed from expected output"
            );
        }
    }

    struct CancelHookGuard;
    impl Drop for CancelHookGuard {
        fn drop(&mut self) {
            CANCEL_AFTER_CHUNKS.with_borrow_mut(|h| *h = None);
        }
    }

    #[test]
    fn outer_loop_budgets_chunks_zero_budget_flush_last_and_interrupt_match_portable() {
        // 1. Exact bytecode iteration counts 1, 2, 4095, 4096, 4097 after warmup (WARMUP - 1 = 11):
        //    verify chunk counts, exact iters, step_budget, `last` completion value, global/local flush,
        //    and zero duplicate writes on BOTH default (x64) and portable executors.
        let warmup_iters = usize::from(WARMUP - 1);
        for bc_iters in [1usize, 2, 4095, 4096, 4097] {
            let total_n = warmup_iters + bc_iters;
            let expected_sum: usize = (0..total_n).sum();
            let expected_last = (total_n - 1) * 3;
            let script = format!(
                r#"
                var gSum = 0;
                let a = new Array({total_n}).fill(0);
                let u = new Uint32Array(64);
                let lastVal = eval("for (let i = 0; i < {total_n}; i++) {{ gSum += i; a[i] += 1; u[i & 63] += 1; i * 3; }}");
                let emptyLoop = eval("var e = 0; for (let i = 0; i < {total_n}; i++) {{ e += 1; if (i < 0) e--; }}");
                let allOne = true, k = 0;
                do {{ if (a[k] !== 1) allOne = false; k++; }} while (k < a.length);
                let uSum = 0; k = 0;
                do {{ uSum += u[k]; k++; }} while (k < u.length);
                [gSum, globalThis.gSum, lastVal, emptyLoop === undefined, allOne, uSum, e].join('|')
                "#
            );
            let parsed = crate::parser::parse_script(&script).unwrap();

            let mut results = Vec::new();
            for force_portable in [false, true] {
                let _guard = ForcePortableGuard::set(force_portable);
                let mut rt = test_runtime();
                rt.reset_numeric_bytecode_stats();
                let start_budget = 500_000usize;
                let val = rt.eval_parsed(&parsed, start_budget).unwrap();
                let remaining = rt.step_budget;
                let stats = rt.numeric_bytecode_stats();
                assert!(
                    remaining < start_budget,
                    "step_budget must decrease for bc_iters={bc_iters}"
                );
                assert_eq!(
                    stats.0, 2,
                    "expected exactly 2 bytecode loop entries for bc_iters={bc_iters}, portable={force_portable}: {stats:?}"
                );
                assert_eq!(
                    stats.2,
                    (bc_iters as u64) * 2,
                    "expected exact bytecode iter count for bc_iters={bc_iters}, portable={force_portable}: {stats:?}"
                );
                let expected_chunks_per_loop = if bc_iters >= 4096 { 2u64 } else { 1u64 };
                assert_eq!(
                    stats.1,
                    expected_chunks_per_loop * 2,
                    "expected exact chunk count for bc_iters={bc_iters}, portable={force_portable}: {stats:?}"
                );
                let text = rt.val_to_string(&val);
                assert_eq!(
                    text,
                    format!("{expected_sum}|{expected_sum}|{expected_last}|true|true|{total_n}|{total_n}")
                );
                results.push((text, remaining, stats));
            }
            assert_eq!(results[0].0, results[1].0);
            assert_eq!(results[0].1, results[1].1, "step_budget mismatch for bc_iters={bc_iters}");
            assert_eq!(results[0].2, results[1].2, "bytecode stats mismatch for bc_iters={bc_iters}");
        }

        // 2. Zero-budget outer loop behavior (`vm/numeric_loop.rs:564-567`):
        //    when `rt.step_budget / cost == 0`, `try_run_bytecode` must NOT invoke `exec_bytecode`
        //    with `budget_iters == 0`, and must leave `last`, scalars, and arrays completely untouched.
        for force_portable in [false, true] {
            let _guard = ForcePortableGuard::set(force_portable);
            let mut rt = test_runtime();
            rt.eval_script("var i = 0, s = 0, arr = [10, 20, 30, 40];").unwrap();
            let loop_ast = crate::parser::parse_script(
                "for (; i < 4; i++) { arr[i] = i + 100; s += i; }",
            )
            .unwrap();
            let JsStmt::For(for_stmt) = &loop_ast[0] else {
                panic!("expected for loop");
            };
            let Some(test) = &for_stmt.cond else {
                panic!("expected for cond");
            };
            let env = rt.global_env;
            let this_val = JsVal::Object(rt.global_obj);
            let mut plan =
                Plan::compile(&mut rt, env, test, &for_stmt.body, for_stmt.step.as_ref(), &this_val)
                    .expect("loop must compile to Plan");
            let mut bufs = Vec::new();
            let mut last = JsVal::Number(987.5);

            // Test both `step_budget == 0` and `0 < step_budget < cost` (e.g. cost = 2, step_budget = 1).
            for (budget, cost) in [(0usize, 1usize), (1usize, 2usize)] {
                rt.reset_numeric_bytecode_stats();
                rt.step_budget = budget;
                let res = plan.try_run_bytecode(&mut rt, &mut bufs, &mut last, cost);
                assert_eq!(
                    res,
                    Some((false, false, 0)),
                    "zero max_iters must return (false, false, 0) (portable={force_portable})"
                );
                let (entries, chunks, iters, _) = rt.numeric_bytecode_stats();
                assert_eq!(entries, 1);
                assert_eq!(chunks, 0, "exec_bytecode must NOT be called when max_iters == 0");
                assert_eq!(iters, 0);
                assert_eq!(rt.step_budget, budget);
                assert_eq!(rt.val_to_string(&last), "987.5");
            }
            let arr_after = rt.eval_script("[i, s, arr.join(',')].join('|')").unwrap();
            assert_eq!(rt.val_to_string(&arr_after), "0|0|10,20,30,40");
        }

        // 3. Deterministic interruption between 4096-iteration chunks:
        //    chunk 1 executes 4096 iterations, then Interrupt cancels before chunk 2.
        //    Verify AbortError, step_budget==0, flushed chunk-1 state, and zero duplicate writes.
        let mut interrupt_states = Vec::new();
        for force_portable in [false, true] {
            let _guard = ForcePortableGuard::set(force_portable);
            let _cancel_guard = CancelHookGuard;
            let mut rt = test_runtime();
            rt.eval_script("var i = 0, sum = 0; var hits = new Uint8Array(6000); var arr = new Array(6000).fill(0);")
                .unwrap();
            let loop_prog = crate::parser::parse_script(
                "for (; i < 6000; i++) { hits[i] += 1; arr[i] = i + 1; sum += i; }",
            )
            .unwrap();
            let interrupt = crate::Interrupt::default();
            let version = interrupt.version();
            CANCEL_AFTER_CHUNKS.with_borrow_mut(|h| *h = Some((interrupt.clone(), 1)));
            rt.reset_numeric_bytecode_stats();

            let err = interrupt
                .run(version, || rt.eval_parsed(&loop_prog, 500_000))
                .expect_err("loop must abort on inter-chunk interrupt");
            let err_str = rt.val_to_string(&err);
            assert!(
                err_str.contains("AbortError: Script interrupted"),
                "unexpected error: {err_str}"
            );
            assert_eq!(rt.step_budget, 0, "interrupted execution must zero step_budget");

            let stats = rt.numeric_bytecode_stats();
            assert_eq!(stats.0, 1, "expected 1 bytecode entry: {stats:?}");
            assert_eq!(stats.1, 1, "expected exactly 1 completed chunk before interrupt: {stats:?}");
            assert_eq!(stats.2, 4096, "expected exactly 4096 bytecode iters in chunk 1: {stats:?}");

            // Inspect flushed state after interruption (use a fresh budget for inspection script).
            // Warmup executes WARMUP - 1 = 11 iterations before entering bytecode; chunk 1 runs 4096.
            let expected_done = u64::from(WARMUP - 1) + 4096;
            let expected_sum = expected_done * (expected_done - 1) / 2;
            let check = rt
                .eval_script(&format!(
                    r#"
                    let expectedDone = {expected_done};
                    let preOk = true, postOk = true, k = 0;
                    do {{
                        if (hits[k] !== 1 || arr[k] !== k + 1) preOk = false;
                        k++;
                    }} while (k < expectedDone);
                    do {{
                        if (hits[k] !== 0 || arr[k] !== 0) postOk = false;
                        k++;
                    }} while (k < 6000);
                    [i, sum, preOk, postOk].join('|')
                    "#
                ))
                .unwrap();
            let state_str = rt.val_to_string(&check);
            assert_eq!(
                state_str,
                format!("{expected_done}|{expected_sum}|true|true"),
                "inter-chunk flushed state mismatch (portable={force_portable})"
            );
            interrupt_states.push((state_str, stats));
        }
        assert_eq!(interrupt_states[0], interrupt_states[1]);
    }

    #[test]
    fn fixed_seed_plan_generated_js_loops_match_interpreter_x64_and_portable() {
        const SEED: u64 = 0x5EED_41A9_0002_4502;
        const CASES: usize = 36;
        let mut state = SEED;
        let mut next_u64 = || -> u64 {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let typed_ctors = [
            "Float64Array",
            "Float32Array",
            "Uint8Array",
            "Int8Array",
            "Uint8ClampedArray",
            "Uint16Array",
            "Int16Array",
            "Uint32Array",
            "Int32Array",
        ];
        let bin_ops = ["+", "-", "*", "|", "^", "&"];

        for case_idx in 0..CASES {
            let ctor = typed_ctors[case_idx % typed_ctors.len()];
            let n = 48 + (next_u64() as usize % 48);
            let hole_idx = 20 + (next_u64() as usize % (n - 24));
            let op1 = bin_ops[next_u64() as usize % bin_ops.len()];
            let op2 = bin_ops[next_u64() as usize % bin_ops.len()];
            let k1 = 1 + (next_u64() as usize % 13);
            let k2 = 1 + (next_u64() as usize % 7);
            let side_at = 18 + (next_u64() as usize % (n - 20));
            let mode = case_idx % 3;

            let setup = format!(
                r#"
                let ta = new {ctor}(32);
                let t = 0;
                do {{ ta[t] = (t * {k1}) - 11.5; t++; }} while (t < 32);
                let dense = new Array({n}).fill(0);
                t = 0;
                do {{ dense[t] = (t * {k2}) - 5; t++; }} while (t < {n});
                delete dense[{hole_idx}];
                let hits = new Uint8Array({n});
                let acc = 17, sideCount = 0, i = 0, v = 0, f = 0, x = 0;
                "#
            );

            let body = match mode {
                0 => {
                    // Dense write into hole + forwarded read + typed read then write
                    format!(
                        r#"
                        hits[i] += 1;
                        v = ta[i & 31];
                        dense[i] = (v {op1} i) + 0.5;
                        f = dense[i];
                        ta[(i + 3) & 31] = (f {op2} {k1}) - 2.25;
                        acc = ((acc + f) | 0) + (v | 0);
                        "#
                    )
                }
                1 => {
                    // Read dense array hitting hole after warmup + side exit guard
                    format!(
                        r#"
                        hits[i] += 1;
                        if (i === {side_at}) sideCount += 1;
                        acc = ((acc + dense[i]) | 0) + {k2};
                        ta[i & 31] = (i * {k1}) / 2;
                        "#
                    )
                }
                _ => {
                    // Typed read + bit shifts + typed write + dense write/forward + side exit
                    format!(
                        r#"
                        hits[i] += 1;
                        v = ta[i & 31];
                        x = ((i * {k1}) << (i & 3)) ^ ((i + {k2}) >>> 1);
                        ta[i & 31] = x / 4;
                        dense[i] = (v {op1} {k2});
                        f = dense[i];
                        if (i === {side_at}) sideCount += 7;
                        acc = (acc + (f | 0)) | 0;
                        "#
                    )
                }
            };

            let tail = format!(
                r#"
                let hOk = true;
                t = 0;
                do {{ if (hits[t] !== 1) hOk = false; t++; }} while (t < hits.length);
                [acc, sideCount, hOk, {hole_idx} in dense, dense[{hole_idx}], String(ta)].join('|')
                "#
            );

            let ref_src = format!("{setup} do {{ {body} i++; }} while (i < {n}); {tail}");
            let for_src = format!("{setup} for (; i < {n}; i++) {{ {body} }} {tail}");

            let (ref_res, ref_stats) = eval_with_mode(&ref_src, false);
            assert_eq!(
                ref_stats.0, 0,
                "seed={SEED:#x} case={case_idx}: do..while reference must not enter bytecode"
            );

            let (native_res, native_stats) = eval_with_mode(&for_src, false);
            let (portable_res, portable_stats) = eval_with_mode(&for_src, true);

            assert!(
                native_stats.0 > 0 && native_stats.2 > 0,
                "seed={SEED:#x} case={case_idx} mode={mode} ctor={ctor}: default VM did not enter bytecode: {native_stats:?}"
            );
            assert!(
                portable_stats.0 > 0 && portable_stats.2 > 0,
                "seed={SEED:#x} case={case_idx} mode={mode} ctor={ctor}: portable VM did not enter bytecode: {portable_stats:?}"
            );
            assert_eq!(
                native_res, ref_res,
                "seed={SEED:#x} case={case_idx} mode={mode} ctor={ctor}: default VM vs interpreter mismatch"
            );
            assert_eq!(
                portable_res, ref_res,
                "seed={SEED:#x} case={case_idx} mode={mode} ctor={ctor}: portable VM vs interpreter mismatch"
            );
        }
    }

    #[test]
    fn numeric_calls_try_methods_and_guards_match_portable() {
        struct Case {
            name: &'static str,
            src: &'static str,
            expected: &'static str,
            numeric: bool,
        }
        let cases = [
            Case {
                name: "global_call_short_fn",
                src: r#"
                    function add1(x){return x+1}
                    var s=0;for(var j=0;j<4096;j++)s+=add1(j&255);s
                "#,
                expected: "526336",
                numeric: true,
            },
            Case {
                name: "inline_locals_if_returns",
                src: r#"
                    function f(x){var y=x*3;let z=y+1;if(y>300){return z-2}return z+5}
                    function g(a,b){var t=a+b;t+=a;if(t>30)return t-3;return t*2}
                    var s=0;for(var j=0;j<512;j++)s+=f(j&255);
                    var t=0;for(var j=0;j<64;j++)t+=g(j&7,8);
                    s+":"+t
                "#,
                expected: "196742:1920",
                numeric: true,
            },
            Case {
                name: "try_catch_hot",
                src: "var s=0;for(var j=0;j<4096;j++){try{s+=j&255}catch(e){s-=1}}s",
                expected: "522240",
                numeric: true,
            },
            Case {
                name: "throw_catch_branch",
                src: "var s=0;for(var j=0;j<2048;j++){try{if(j&1)throw j;s+=2}catch(e){s+=e}}s",
                expected: "1050624",
                numeric: true,
            },
            Case {
                name: "direct_throw_catch",
                src: "var s=0;for(var j=0;j<300;j++){try{throw j}catch(e){s+=e}}s",
                expected: "44850",
                numeric: true,
            },
            Case {
                name: "method_mono",
                src: r#"
                    function P(v){this.v=v}
                    P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<16;i++)objs.push(new P(i));
                    var s=0;for(var j=0;j<256;j++)s+=objs[j&15].step(2);s
                "#,
                expected: "2432",
                numeric: true,
            },
            Case {
                name: "reassign_global_between_calls",
                src: r#"
                    function f(x){return x+1}
                    function run(n){var s=0;for(var i=0;i<n;i++)s+=f(i&7);return s}
                    var a=run(100);
                    f=function(x){return x*2};
                    var b=run(100);
                    a+":"+b
                "#,
                expected: "442:684",
                numeric: true,
            },
            Case {
                name: "reassign_global_mid_loop_side_exit",
                src: r#"
                    function f(x){return x+1}
                    var s=0;for(var i=0;i<100;i++){if(i===50)f=function(x){return x+100};s+=f(i&7)}
                    s
                "#,
                expected: "5392",
                numeric: false,
            },
            Case {
                name: "with_loop_exits_plan",
                src: r#"
                    function f(x){return x+1}
                    var s=0;with({}){for(var i=0;i<100;i++)s+=f(i&7)}s
                "#,
                expected: "442",
                numeric: false,
            },
            Case {
                name: "eval_in_loop_exits_plan",
                src: r#"
                    function f(x){return x+1}
                    function g(){var s=0;for(var i=0;i<100;i++){if(i===50)eval("f=function(x){return x+100}");s+=f(i&7)}return s}
                    g()
                "#,
                expected: "5392",
                numeric: false,
            },
            Case {
                name: "shape_change_between_calls",
                src: r#"
                    function P(v){this.v=v}
                    P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<16;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&15].step(2);return s}
                    var a=run(256);
                    objs[3].w=1;
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "2432:2432",
                numeric: true,
            },
            Case {
                name: "prototype_method_change_between_calls",
                src: r#"
                    function P(v){this.v=v}
                    P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<16;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&15].step(2);return s}
                    var a=run(256);
                    P.prototype.step=function(d){return this.v+d*2};
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "2432:2944",
                numeric: true,
            },
            Case {
                name: "own_method_same_shape_different_fns",
                src: r#"
                    function P(fn){this.step=fn}
                    var objs=[new P(function(d){return d+1}),new P(function(d){return d+100})];
                    var s=0;for(var j=0;j<256;j++)s+=objs[j&1].step(2);s
                "#,
                expected: "13440",
                numeric: false,
            },
            Case {
                name: "own_method_same_fn_all_receivers",
                src: r#"
                    function P(fn){this.step=fn}
                    function step(d){return d+5}
                    var objs=[];for(var k=0;k<16;k++)objs.push(new P(step));
                    var s=0;for(var j=0;j<256;j++)s+=objs[j&15].step(2);s
                "#,
                expected: "1792",
                numeric: true,
            },
            Case {
                name: "receiver_index_guard",
                src: r#"
                    function P(){}
                    P.prototype.step=function(d){return d+1};
                    var objs=[];for(var k=0;k<15;k++)objs.push(new P());
                    var s=0,hit=false;
                    for(var j=0;j<25;j++){try{s+=objs[j].step(2)}catch(e){hit=true;break}}
                    s+":"+hit
                "#,
                expected: "45:true",
                numeric: true,
            },
            Case {
                name: "conditional_stores_in_try_catch",
                src: r#"
                    var a=[0];for(var i=0;i<99;i++){try{if(i&1)throw i;a[0]=1}catch(e){a[0]=2}}a[0]
                "#,
                expected: "1",
                numeric: false,
            },
            Case {
                name: "inline_local_shadows_callee",
                src: r#"
                    function f(x){return x+1}
                    function g(n){var f=0;if(n>20)return f(n);return n}
                    var s=0;for(var i=0;i<30;i++){try{s+=g(i)}catch(e){s=-1;break}}
                    s
                "#,
                expected: "-1",
                numeric: false,
            },
            Case {
                name: "tdz_assignment_before_lexical_decl",
                src: r#"
                    function f(n){if(n>20){x=1}let x=2;return x}
                    var s=0;for(var i=0;i<30;i++){try{s+=f(i)}catch(e){s=-1;break}}
                    s
                "#,
                expected: "-1",
                numeric: false,
            },
            Case {
                name: "catch_only_scalar_refresh",
                src: "var s=0;for(var i=0;i<100;i++){try{if(i&1)throw i;0}catch(e){s+=1}s+=10}s",
                expected: "1050",
                numeric: true,
            },
            Case {
                name: "hoisted_function_declaration_after_return",
                src: r#"
                    function f(x){return x+1}
                    function g(n){return f(n);function f(x){return x+100}}
                    var s=0;for(var i=0;i<100;i++)s+=g(i);s
                "#,
                expected: "14950",
                numeric: false,
            },
            Case {
                name: "catch_param_shadows_indexed_base",
                src: r#"
                    var a=[10];var s=0;
                    for(var i=0;i<100;i++){try{if(i>20)throw i;s+=1}catch(a){s+=a[0]}}
                    s
                "#,
                expected: "NaN",
                numeric: false,
            },
            Case {
                name: "nested_rethrow_into_outer_catch",
                src: r#"
                    var s=0;
                    for(var i=0;i<100;i++){try{try{if(i&1)throw i;1}catch(e){0;throw e}}catch(e){s+=1}}
                    s
                "#,
                expected: "50",
                numeric: false,
            },
        ];
        for case in cases {
            let (native_res, native_stats) = eval_with_mode(case.src, false);
            let (portable_res, portable_stats) = eval_with_mode(case.src, true);
            assert_eq!(native_res, case.expected, "{}: native result", case.name);
            assert_eq!(portable_res, case.expected, "{}: portable result", case.name);
            assert_eq!(
                native_stats, portable_stats,
                "{}: native/portable bytecode stats differ",
                case.name
            );
            if case.numeric {
                assert!(
                    native_stats.0 > 0 && native_stats.2 > 0,
                    "{}: expected numeric bytecode execution, got {:?}",
                    case.name,
                    native_stats
                );
            }
        }
    }

    #[test]
    fn numeric_polymorphic_methods_and_guards_match_portable() {
        struct Case {
            name: &'static str,
            src: &'static str,
            expected: &'static str,
            numeric: bool,
        }
        let cases = [
            Case {
                name: "poly8_bodies",
                src: r#"
                    function K0(v){this.v=v}K0.prototype.step=function(d){return this.v+d+0};
                    function K1(v){this.v=v}K1.prototype.step=function(d){return this.v+d+1};
                    function K2(v){this.v=v}K2.prototype.step=function(d){return this.v+d+2};
                    function K3(v){this.v=v}K3.prototype.step=function(d){return this.v+d+3};
                    function K4(v){this.v=v}K4.prototype.step=function(d){return this.v+d+4};
                    function K5(v){this.v=v}K5.prototype.step=function(d){return this.v+d+5};
                    function K6(v){this.v=v}K6.prototype.step=function(d){return this.v+d+6};
                    function K7(v){this.v=v}K7.prototype.step=function(d){return this.v+d+7};
                    var kinds=[K0,K1,K2,K3,K4,K5,K6,K7],items=[];
                    for(var i=0;i<64;i++){var C=kinds[i&7];items.push(new C(i))}
                    var s=0;for(var j=0;j<512;j++)s+=items[j&63].step(2);s
                "#,
                expected: "18944",
                numeric: true,
            },
            Case {
                name: "poly2_bodies",
                src: r#"
                    function A(v){this.v=v}A.prototype.step=function(d){return this.v+d+5};
                    function B(v){this.v=v}B.prototype.step=function(d){return this.v+d+20};
                    var items=[];for(var i=0;i<32;i++)items.push(i&1?new B(i):new A(i));
                    var s=0;for(var j=0;j<256;j++)s+=items[j&31].step(2);s
                "#,
                expected: "7680",
                numeric: true,
            },
            Case {
                name: "poly_same_fn_two_prototypes",
                src: r#"
                    function step(d){return this.v+d+9}
                    function A(v){this.v=v}A.prototype.step=step;
                    function B(v){this.v=v}B.prototype.step=step;
                    var items=[];for(var i=0;i<32;i++)items.push(i&1?new B(i):new A(i));
                    var s=0;for(var j=0;j<256;j++)s+=items[j&31].step(2);s
                "#,
                expected: "6784",
                numeric: true,
            },
            Case {
                name: "poly_shapes",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d+3};
                    var objs=[];for(var i=0;i<32;i++){var o=new P(i);if(i&1)o.pad=1;objs.push(o)}
                    var s=0;for(var j=0;j<256;j++)s+=objs[j&31].step(2);s
                "#,
                expected: "5248",
                numeric: true,
            },
            Case {
                name: "poly_prototype_change_between_calls",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    P.prototype.step=function(d){return this.v+d*2};
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:4992",
                numeric: true,
            },
            Case {
                name: "poly_shape_change_between_calls",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    objs[3].extra=1;
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:4480",
                numeric: true,
            },
            Case {
                name: "poly_step_getter",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    Object.defineProperty(P.prototype,'step',{configurable:true,get:function(){return function(d){return this.v+d+7}}});
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:6272",
                numeric: true,
            },
            Case {
                name: "poly_v_getter",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    Object.defineProperty(objs[5],'v',{configurable:true,get:function(){return 100}});
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:5240",
                numeric: true,
            },
            Case {
                name: "poly_delete_v",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    delete objs[4].v;
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:NaN",
                numeric: true,
            },
            Case {
                name: "poly_delete_step",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    delete P.prototype.step;
                    var hit=false;try{run(256)}catch(e){hit=true}
                    a+":"+hit
                "#,
                expected: "4480:true",
                numeric: true,
            },
            Case {
                name: "poly_proxy_element",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    objs[3]=new Proxy(objs[3],{});
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:4480",
                numeric: true,
            },
            Case {
                name: "poly_primitive_element",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    objs[2]=7;
                    var hit=false;try{run(256)}catch(e){hit=true}
                    a+":"+hit
                "#,
                expected: "4480:true",
                numeric: true,
            },
            Case {
                name: "poly_length_change_between_calls",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    function run(n){var s=0;for(var j=0;j<n;j++)s+=objs[j&31].step(2);return s}
                    var a=run(256);
                    objs.push(new P(32));
                    var b=run(256);
                    a+":"+b
                "#,
                expected: "4480:4480",
                numeric: true,
            },
            Case {
                name: "poly_write_to_receiver",
                src: r#"
                    function P(v){this.v=v}P.prototype.step=function(d){return this.v+d};
                    var objs=[];for(var i=0;i<32;i++)objs.push(new P(i));
                    var s=0;for(var j=0;j<128;j++){objs[j&31].v=j;s+=objs[j&31].step(2)}s
                "#,
                expected: "8384",
                numeric: false,
            },
        ];
        for case in cases {
            let (native_res, native_stats) = eval_with_mode(case.src, false);
            let (portable_res, portable_stats) = eval_with_mode(case.src, true);
            assert_eq!(native_res, case.expected, "{}: native result", case.name);
            assert_eq!(portable_res, case.expected, "{}: portable result", case.name);
            assert_eq!(
                native_stats, portable_stats,
                "{}: native/portable bytecode stats differ",
                case.name
            );
            if case.numeric {
                assert!(
                    native_stats.0 > 0 && native_stats.2 > 0,
                    "{}: expected numeric bytecode execution, got {:?}",
                    case.name,
                    native_stats
                );
            }
        }
    }

}
