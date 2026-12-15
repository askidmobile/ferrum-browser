//! Type-check the decoded module before a start function (including a host
//! callback) can run. The verifier is iterative. A control frame owns only
//! the operand stack above its entry height, even in unreachable code.
use crate::types::*;
use ValType::*;
use std::collections::HashSet;

type Check<T = ()> = Result<T, &'static str>;

struct Context<'a> {
    m: &'a WasmModule,
    functions: Vec<&'a FuncType>,
    tables: Vec<ValType>,
    globals: Vec<GlobalType>,
    declared: HashSet<u32>,
    memory: bool,
    work: usize,
}

impl<'a> Context<'a> {
    fn signature(&self, idx: u32) -> Check<&'a FuncType> {
        self.m.types.get(idx as usize).ok_or("Invalid type index")
    }
    fn function(&self, idx: u32) -> Check<&'a FuncType> {
        self.functions
            .get(idx as usize)
            .copied()
            .ok_or("Invalid function index")
    }
    fn table(&self, idx: u32) -> Check<ValType> {
        self.tables
            .get(idx as usize)
            .copied()
            .ok_or("Invalid table index")
    }
    fn global(&self, idx: u32) -> Check<GlobalType> {
        self.globals
            .get(idx as usize)
            .copied()
            .ok_or("Invalid global index")
    }
    fn element(&self, idx: u32) -> Check<ValType> {
        self.m
            .elements
            .get(idx as usize)
            .map(|e| e.elem_type)
            .ok_or("Invalid element index")
    }
    fn add_memory(&mut self, lim: Limits) -> Check {
        if self.memory {
            return Err("Multiple memories are unsupported");
        }
        if lim.shared && lim.max.is_none() {
            return Err("Shared memory requires a maximum limit");
        }
        if lim.min > 65536 || lim.max.is_some_and(|n| n > 65536 || n < lim.min) {
            return Err("Invalid 32-bit memory limits");
        }
        self.memory = true;
        Ok(())
    }
    fn mem(&self) -> Check {
        self.memory.then_some(()).ok_or("Unknown memory")
    }
    fn charge(&mut self, n: usize) -> Check {
        self.work = self
            .work
            .checked_sub(n)
            .ok_or("WebAssembly validation work limit exceeded")?;
        Ok(())
    }
    fn constant(&mut self, code: &'a [Instr], ty: ValType) -> Check {
        for op in code {
            match op {
                Instr::I32Const(_)
                | Instr::I64Const(_)
                | Instr::F32Const(_)
                | Instr::F64Const(_)
                | Instr::I32Add
                | Instr::I32Sub
                | Instr::I32Mul
                | Instr::I64Add
                | Instr::I64Sub
                | Instr::I64Mul
                | Instr::RefNull(_)
                | Instr::End => {}
                Instr::RefFunc(i) => {
                    self.declared.insert(*i);
                }
                Instr::GlobalGet(i) if !self.global(*i)?.mutable => {}
                _ => return Err("Expected a constant initializer"),
            }
        }
        let result = match ty {
            I32 => &[I32][..],
            I64 => &[I64],
            F32 => &[F32],
            F64 => &[F64],
            FuncRef => &[FuncRef],
            ExternRef => &[ExternRef],
        };
        check_code(self, &[], code, result)
    }
}

pub(crate) fn module(m: &WasmModule) -> Check {
    let mut c = Context {
        m,
        functions: vec![],
        tables: vec![],
        globals: vec![],
        declared: HashSet::new(),
        memory: false,
        work: 40_000_000,
    };
    if m.data_count
        .is_some_and(|count| count as usize != m.datas.len())
    {
        return Err("Data count mismatch");
    }
    for e in &m.imports {
        match e.kind {
            ImportKind::Func(i) => c.functions.push(c.signature(i)?),
            ImportKind::Global(g) => c.globals.push(g),
            ImportKind::Table(t) => c.tables.push(t.elem_type),
            ImportKind::Memory(l) => c.add_memory(l)?,
        }
    }
    for &i in &m.func_types {
        c.functions.push(c.signature(i)?);
    }
    for &mem in &m.memories {
        c.add_memory(mem)?;
    }
    c.tables.extend(m.tables.iter().map(|tt| tt.elem_type));
    for (g, init) in &m.globals {
        c.constant(init, g.val_type)?;
        c.globals.push(*g);
    }
    if let Some(i) = m.start {
        let sig = c.function(i)?;
        if !sig.params.is_empty() || !sig.results.is_empty() {
            return Err("Start function must have type [] -> []");
        }
    }
    let mut names = HashSet::new();
    for exp in &m.exports {
        if !names.insert(&exp.name) {
            return Err("Repeated export name");
        }
        match exp.kind {
            ExportKind::Func(i) => {
                c.function(i)?;
                c.declared.insert(i);
            }
            ExportKind::Global(i) => {
                c.global(i)?;
            }
            ExportKind::Table(i) => {
                c.table(i)?;
            }
            ExportKind::Memory(i) => {
                if i != 0 {
                    return Err("Unknown memory export");
                }
                c.mem()?;
            }
        }
    }
    for elem in &m.elements {
        if let Some((i, offset)) = &elem.active_table {
            if c.table(*i)? != elem.elem_type {
                return Err("Incompatible table element type");
            }
            c.constant(offset, I32)?;
        }
        for &f in elem.func_indices.iter().flatten() {
            c.function(f)?;
            c.declared.insert(f);
        }
    }
    for data in &m.datas {
        if let Some((i, offset)) = &data.active_memory {
            if *i != 0 {
                return Err("Invalid memory index in data segment");
            }
            c.mem()?;
            c.constant(offset, I32)?;
        }
    }
    for (&i, body) in m.func_types.iter().zip(&m.codes) {
        let sig = c.signature(i)?;
        c.charge(sig.params.len() + body.locals.len())?;
        let mut locals = Vec::with_capacity(sig.params.len() + body.locals.len());
        locals.extend_from_slice(&sig.params);
        locals.extend_from_slice(&body.locals);
        check_code(&mut c, &locals, &body.code, &sig.results)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Function,
    Block,
    Loop,
    If,
    Else,
}
#[derive(Clone, Copy)]
struct Frame<'a> {
    kind: Kind,
    height: usize,
    params: &'a [ValType],
    results: &'a [ValType],
    unreachable: bool,
}
struct Stacks<'a> {
    // None is bottom (polymorphic stack below an unreachable instruction).
    vals: Vec<Option<ValType>>,
    frames: Vec<Frame<'a>>,
}
impl<'a> Stacks<'a> {
    fn enter(&mut self, kind: Kind, params: &'a [ValType], results: &'a [ValType]) -> Check {
        self.take(params)?;
        self.frames.push(Frame {
            kind,
            height: self.vals.len(),
            params,
            results,
            unreachable: false,
        });
        self.push_all(params)
    }
    fn exit(&mut self) -> Check<Frame<'a>> {
        let f = *self.frames.last().ok_or("Unexpected end")?;
        self.take(f.results)?;
        if self.vals.len() != f.height {
            return Err("Unexpected extra value on WebAssembly stack");
        }
        self.frames.pop();
        Ok(f)
    }
    fn pop(&mut self) -> Check<Option<ValType>> {
        let top = self
            .frames
            .last()
            .ok_or("Unexpected instruction after function end")?;
        if self.vals.len() == top.height && top.unreachable {
            return Ok(None);
        }
        if self.vals.len() <= top.height {
            return Err("WebAssembly stack underflow");
        }
        Ok(self.vals.pop().unwrap())
    }
    fn expect(&mut self, ty: ValType) -> Check {
        if self.pop()?.is_some_and(|v| v != ty) {
            Err("WebAssembly operand type mismatch")
        } else {
            Ok(())
        }
    }
    fn take(&mut self, types: &[ValType]) -> Check {
        for &t in types.iter().rev() {
            self.expect(t)?;
        }
        Ok(())
    }
    fn push_all(&mut self, types: &[ValType]) -> Check {
        if self.vals.len() + types.len() > 1_000_000 {
            return Err("Operand stack limit exceeded");
        }
        self.vals.extend(types.iter().copied().map(Some));
        Ok(())
    }
    fn push(&mut self, ty: ValType) {
        self.vals.push(Some(ty))
    }
    fn unary(&mut self, ty: ValType, out: ValType) -> Check {
        self.expect(ty)?;
        self.push(out);
        Ok(())
    }
    fn binary(&mut self, ty: ValType, out: ValType) -> Check {
        self.expect(ty)?;
        self.unary(ty, out)
    }
    fn label(&self, depth: u32) -> Check<&'a [ValType]> {
        let i = self
            .frames
            .len()
            .checked_sub(depth as usize + 1)
            .ok_or("Invalid branch label")?;
        let f = &self.frames[i];
        Ok(if f.kind == Kind::Loop {
            f.params
        } else {
            f.results
        })
    }
    fn stop(&mut self) -> Check {
        let f = self.frames.last_mut().ok_or("Missing control frame")?;
        self.vals.truncate(f.height);
        f.unreachable = true;
        Ok(())
    }
}

fn check_code<'a>(
    c: &mut Context<'a>,
    locals: &[ValType],
    code: &'a [Instr],
    returns: &'a [ValType],
) -> Check {
    use Instr::*;
    let mut s = Stacks {
        vals: Vec::new(),
        frames: Vec::new(),
    };
    s.enter(Kind::Function, &[], returns)?;
    for op in code {
        if s.frames.is_empty() {
            return Err("Unexpected bytes after expression end");
        }
        if s.vals.len() > 1_000_000 {
            return Err("Operand stack limit exceeded");
        }
        match op {
            Nop => {}
            Unreachable => s.stop()?,
            Block { arity, .. } | Loop { arity, .. } | If { arity, .. } => {
                let kind = match op {
                    If { .. } => {
                        s.expect(I32)?;
                        Kind::If
                    }
                    Loop { .. } => Kind::Loop,
                    _ => Kind::Block,
                };
                let (params, results): (&[ValType], &[ValType]) = match &arity.ty {
                    BlockType::Empty => (&[], &[]),
                    BlockType::Value(v) => (&[], std::slice::from_ref(v)),
                    BlockType::Index(idx) => {
                        let f = c.signature(*idx)?;
                        (&f.params, &f.results)
                    }
                };
                c.charge(params.len() + results.len())?;
                s.enter(kind, params, results)?;
            }
            Else {..} => {
                let f = s.exit()?;
                if f.kind != Kind::If {
                    return Err("Unexpected else");
                }
                // Alternative arm starts from the same entry stack.
                s.frames.push(Frame {
                    kind: Kind::Else,
                    unreachable: false,
                    ..f
                });
                s.push_all(f.params)?;
            }
            End => {
                let f = s.exit()?;
                if f.kind == Kind::If && f.params != f.results {
                    return Err("Invalid implicit else result");
                }
                s.push_all(f.results)?;
            }
            Br(d) | BrIf(d) => {
                let conditional = matches!(op, BrIf(_));
                if conditional {
                    s.expect(I32)?;
                }
                let types = s.label(*d)?;
                c.charge(types.len())?;
                s.take(types)?;
                if conditional {
                    s.push_all(types)?;
                } else {
                    s.stop()?;
                }
            }
            BrTable(targets, default) => {
                s.expect(I32)?;
                let types = s.label(*default)?;
                c.charge((targets.len() + 1) * types.len())?;
                for d in targets {
                    let other = s.label(*d)?;
                    if other.len() != types.len() {
                        return Err("Inconsistent branch table arity");
                    }
                    // In polymorphic code the same unknown operand may be
                    // checked against different types at different targets.
                    let frame = s.frames.last().ok_or("Missing control frame")?;
                    for (v, t) in s.vals[frame.height..].iter().rev().zip(other.iter().rev()) {
                        if v.is_some_and(|x| x != *t) {
                            return Err("Branch table label type mismatch");
                        }
                    }
                }
                s.take(types)?;
                s.stop()?;
            }
            Return => {
                c.charge(returns.len())?;
                s.take(returns)?;
                s.stop()?;
            }
            Call(_) | CallIndirect { .. } => {
                let f = match *op {
                    Call(i) => c.function(i)?,
                    CallIndirect {
                        type_idx,
                        table_idx,
                    } => {
                        if c.table(table_idx)? != FuncRef {
                            return Err("call_indirect expects a function table");
                        }
                        s.expect(I32)?;
                        c.signature(type_idx)?
                    }
                    _ => unreachable!(),
                };
                c.charge(f.params.len() + f.results.len())?;
                s.take(&f.params)?;
                s.push_all(&f.results)?;
            }
            Drop => {
                s.pop()?;
            }
            Select(t) => {
                s.expect(I32)?;
                if let Some(v) = t {
                    s.binary(*v, *v)?;
                } else {
                    let b = s.pop()?;
                    let a = s.pop()?;
                    if (a.is_some() && b.is_some() && a != b)
                        || matches!(a.or(b), Some(FuncRef | ExternRef))
                    {
                        return Err("Invalid untyped select");
                    }
                    s.vals.push(a.or(b));
                }
            }
            LocalGet(i) | LocalSet(i) | LocalTee(i) => {
                let t = *locals.get(*i as usize).ok_or("Invalid local index")?;
                if !matches!(op, LocalGet(_)) {
                    s.expect(t)?;
                }
                if !matches!(op, LocalSet(_)) {
                    s.push(t);
                }
            }
            GlobalGet(i) => s.push(c.global(*i)?.val_type),
            GlobalSet(i) => {
                let g = c.global(*i)?;
                if !g.mutable {
                    return Err("Write to immutable global");
                }
                s.expect(g.val_type)?;
            }
            RefFunc(f) => {
                c.function(*f)?;
                if !c.declared.contains(f) {
                    return Err("Undeclared function reference");
                }
                s.push(FuncRef);
            }
            RefNull(t) => s.push(*t),
            RefIsNull => {
                if !matches!(s.pop()?, None | Some(FuncRef | ExternRef)) {
                    return Err("Expected reference");
                }
                s.push(I32);
            }
            TableGet(i) => s.unary(I32, c.table(*i)?)?,
            TableSet(i) => s.take(&[I32, c.table(*i)?])?,
            TableSize(i) => {
                c.table(*i)?;
                s.push(I32);
            }
            TableGrow(i) => {
                s.take(&[c.table(*i)?, I32])?;
                s.push(I32);
            }
            TableFill(i) => s.take(&[I32, c.table(*i)?, I32])?,
            TableInit(e, t) => {
                if c.element(*e)? != c.table(*t)? {
                    return Err("Table initializer type mismatch");
                }
                s.take(&[I32; 3])?;
            }
            TableCopy(d, src) => {
                if c.table(*d)? != c.table(*src)? {
                    return Err("Table copy type mismatch");
                }
                s.take(&[I32; 3])?;
            }
            ElemDrop(i) => {
                c.element(*i)?;
            }
            MemorySize => {
                c.mem()?;
                s.push(I32);
            }
            MemoryGrow => {
                c.mem()?;
                s.unary(I32, I32)?;
            }
            DataDrop(i) | MemoryInit(i) => {
                if c.m.data_count.is_none_or(|n| *i >= n) {
                    return Err("Missing or invalid data count");
                }
                if matches!(op, MemoryInit(_)) {
                    c.mem()?;
                    s.take(&[I32; 3])?;
                }
            }
            MemoryCopy | MemoryFill => {
                c.mem()?;
                s.take(&[I32; 3])?;
            }
            I32Load(_) | I32Load8S(_) | I32Load8U(_) | I32Load16S(_) | I32Load16U(_) => {
                c.mem()?;
                s.unary(I32, I32)?;
            }
            I64Load(_) | I64Load8S(_) | I64Load8U(_) | I64Load16S(_) | I64Load16U(_)
            | I64Load32S(_) | I64Load32U(_) => {
                c.mem()?;
                s.unary(I32, I64)?;
            }
            F32Load(_) => {
                c.mem()?;
                s.unary(I32, F32)?;
            }
            F64Load(_) => {
                c.mem()?;
                s.unary(I32, F64)?;
            }
            I32Store(_) | I32Store8(_) | I32Store16(_) => {
                c.mem()?;
                s.take(&[I32, I32])?;
            }
            I64Store(_) | I64Store8(_) | I64Store16(_) | I64Store32(_) => {
                c.mem()?;
                s.take(&[I32, I64])?;
            }
            F32Store(_) => {
                c.mem()?;
                s.take(&[I32, F32])?;
            }
            F64Store(_) => {
                c.mem()?;
                s.take(&[I32, F64])?;
            }
            AtomicFence => {}
            MemoryAtomicNotify(_) => {
                c.mem()?;
                s.take(&[I32, I32])?;
                s.push(I32);
            }
            MemoryAtomicWait32(_) => {
                c.mem()?;
                s.take(&[I32, I32, I64])?;
                s.push(I32);
            }
            MemoryAtomicWait64(_) => {
                c.mem()?;
                s.take(&[I32, I64, I64])?;
                s.push(I32);
            }
            AtomicLoad { i64, .. } => {
                c.mem()?;
                s.unary(I32, if *i64 { I64 } else { I32 })?;
            }
            AtomicStore { i64, .. } => {
                c.mem()?;
                s.take(&[I32, if *i64 { I64 } else { I32 }])?;
            }
            AtomicRmw { i64, .. } => {
                c.mem()?;
                let ty = if *i64 { I64 } else { I32 };
                s.take(&[I32, ty])?;
                s.push(ty);
            }
            AtomicCmpxchg { i64, .. } => {
                c.mem()?;
                let ty = if *i64 { I64 } else { I32 };
                s.take(&[I32, ty, ty])?;
                s.push(ty);
            }
            I32Const(_) => s.push(I32),
            I64Const(_) => s.push(I64),
            F32Const(_) => s.push(F32),
            F64Const(_) => s.push(F64),
            I32Eqz | I32Clz | I32Ctz | I32Popcnt | I32Extend8S | I32Extend16S => {
                s.unary(I32, I32)?
            }
            I32Eq | I32Ne | I32LtS | I32LtU | I32GtS | I32GtU | I32LeS | I32LeU | I32GeS
            | I32GeU | I32Add | I32Sub | I32Mul | I32DivS | I32DivU | I32RemS | I32RemU
            | I32And | I32Or | I32Xor | I32Shl | I32ShrS | I32ShrU | I32Rotl | I32Rotr => {
                s.binary(I32, I32)?
            }
            I64Eqz | I32WrapI64 => s.unary(I64, I32)?,
            I64Clz | I64Ctz | I64Popcnt | I64Extend8S | I64Extend16S | I64Extend32S => {
                s.unary(I64, I64)?
            }
            I64Eq | I64Ne | I64LtS | I64LtU | I64GtS | I64GtU | I64LeS | I64LeU | I64GeS
            | I64GeU => s.binary(I64, I32)?,
            I64Add | I64Sub | I64Mul | I64DivS | I64DivU | I64RemS | I64RemU | I64And | I64Or
            | I64Xor | I64Shl | I64ShrS | I64ShrU | I64Rotl | I64Rotr => s.binary(I64, I64)?,
            F32Eq | F32Ne | F32Lt | F32Gt | F32Le | F32Ge => s.binary(F32, I32)?,
            F32Abs | F32Neg | F32Ceil | F32Floor | F32Trunc | F32Nearest | F32Sqrt => {
                s.unary(F32, F32)?
            }
            F32Add | F32Sub | F32Mul | F32Div | F32Min | F32Max | F32Copysign => {
                s.binary(F32, F32)?
            }
            F64Eq | F64Ne | F64Lt | F64Gt | F64Le | F64Ge => s.binary(F64, I32)?,
            F64Abs | F64Neg | F64Ceil | F64Floor | F64Trunc | F64Nearest | F64Sqrt => {
                s.unary(F64, F64)?
            }
            F64Add | F64Sub | F64Mul | F64Div | F64Min | F64Max | F64Copysign => {
                s.binary(F64, F64)?
            }
            I32TruncF32S | I32TruncF32U | I32TruncSatF32S | I32TruncSatF32U | I32ReinterpretF32 => {
                s.unary(F32, I32)?
            }
            I32TruncF64S | I32TruncF64U | I32TruncSatF64S | I32TruncSatF64U => s.unary(F64, I32)?,
            I64ExtendI32S | I64ExtendI32U => s.unary(I32, I64)?,
            I64TruncF32S | I64TruncF32U | I64TruncSatF32S | I64TruncSatF32U => s.unary(F32, I64)?,
            I64TruncF64S | I64TruncF64U | I64TruncSatF64S | I64TruncSatF64U | I64ReinterpretF64 => {
                s.unary(F64, I64)?
            }
            F32ConvertI32S | F32ConvertI32U | F32ReinterpretI32 => s.unary(I32, F32)?,
            F32ConvertI64S | F32ConvertI64U => s.unary(I64, F32)?,
            F32DemoteF64 => s.unary(F64, F32)?,
            F64ConvertI32S | F64ConvertI32U => s.unary(I32, F64)?,
            F64ConvertI64S | F64ConvertI64U | F64ReinterpretI64 => s.unary(I64, F64)?,
            F64PromoteF32 => s.unary(F32, F64)?,
        }
    }
    if !s.frames.is_empty() {
        return Err("Expression missing end");
    }
    Ok(())
}
