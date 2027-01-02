//! Type-check the decoded module before a start function (including a host
//! callback) can run. The verifier is iterative and supports Wasm 2.0/3.0
//! subtyping, multi-memory, memory64, tail calls, exception handling, GC,
//! typed function references, and SIMD (`v128`).
use crate::types::*;
use std::collections::HashSet;
use ValType::*;

type Check<T = ()> = Result<T, &'static str>;

struct Context<'a> {
    m: &'a WasmModule,
    functions: Vec<u32>, // maps func_idx -> type_idx
    tables: Vec<ValType>,
    globals: Vec<GlobalType>,
    memories: Vec<Limits>,
    tags: Vec<u32>, // maps tag_idx -> type_idx
    declared: HashSet<u32>,
}

impl<'a> Context<'a> {
    fn type_def(&self, idx: u32) -> Check<&'a SubType> {
        self.m.type_defs.get(idx as usize).ok_or("Invalid type index")
    }
    fn func_sig(&self, idx: u32) -> Check<&'a FuncType> {
        self.m.func_sig(idx).ok_or("Expected function type index")
    }
    fn struct_def(&self, idx: u32) -> Check<&'a [FieldType]> {
        self.m.struct_def(idx).ok_or("Expected struct type index")
    }
    fn array_def(&self, idx: u32) -> Check<FieldType> {
        self.m.array_def(idx).ok_or("Expected array type index")
    }
    fn func_type_idx(&self, idx: u32) -> Check<u32> {
        self.functions
            .get(idx as usize)
            .copied()
            .ok_or("Invalid function index")
    }
    fn function(&self, idx: u32) -> Check<&'a FuncType> {
        self.func_sig(self.func_type_idx(idx)?)
    }
    fn tag(&self, idx: u32) -> Check<&'a FuncType> {
        let tidx = self.tags.get(idx as usize).copied().ok_or("Invalid tag index")?;
        self.func_sig(tidx)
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
        if lim.shared && lim.max.is_none() {
            return Err("Shared memory requires a maximum limit");
        }
        let spec_max = if lim.memory64 {
            MAX_MEMORY64_PAGES
        } else {
            65_536
        };
        if lim.min > spec_max || lim.max.is_some_and(|n| n > spec_max || n < lim.min) {
            return Err("Invalid memory limits");
        }
        self.memories.push(lim);
        Ok(())
    }
    fn mem(&self, idx: u32) -> Check<Limits> {
        self.memories
            .get(idx as usize)
            .copied()
            .ok_or("Unknown memory")
    }
    fn memarg(&self, ma: MemArg) -> Check<Limits> {
        let lim = self.mem(ma.mem_idx)?;
        if !lim.memory64 && ma.offset > u32::MAX as u64 {
            return Err("Memory32 offset exceeds 32-bit range");
        }
        Ok(lim)
    }
    fn valid_heap_type(&self, ht: HeapType) -> Check {
        if let HeapType::TypeIdx(idx) = ht {
            self.type_def(idx)?;
        }
        Ok(())
    }
    fn valid_val_type(&self, ty: ValType) -> Check {
        if let Some((ht, _)) = ty.as_ref_type() {
            self.valid_heap_type(ht)?;
        }
        Ok(())
    }
    fn valid_storage_type(&self, st: StorageType) -> Check {
        if let StorageType::Val(v) = st {
            self.valid_val_type(v)?;
        }
        Ok(())
    }
    fn field_subtype(&self, sub: FieldType, sup: FieldType) -> bool {
        if sub.mutable != sup.mutable {
            return false;
        }
        match (sub.storage, sup.storage) {
            (StorageType::I8, StorageType::I8) | (StorageType::I16, StorageType::I16) => true,
            (StorageType::Val(a), StorageType::Val(b)) => {
                if sub.mutable {
                    a.is_subtype_of(b, &self.m.type_defs)
                        && b.is_subtype_of(a, &self.m.type_defs)
                } else {
                    a.is_subtype_of(b, &self.m.type_defs)
                }
            }
            _ => false,
        }
    }
    fn check_tag_type(&self, tidx: u32) -> Check {
        let sig = self.func_sig(tidx)?;
        if !sig.results.is_empty() {
            return Err("Tag type must have empty result type");
        }
        Ok(())
    }
    fn charge(work: &mut usize, n: usize) -> Check {
        *work = work
            .checked_sub(n)
            .ok_or("WebAssembly validation work limit exceeded")?;
        Ok(())
    }
    fn constant(&mut self, code: &'a [Instr], ty: ValType, work: &mut usize) -> Check {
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
                | Instr::RefI31
                | Instr::StructNew(_)
                | Instr::StructNewDefault(_)
                | Instr::ArrayNew(_)
                | Instr::ArrayNewDefault(_)
                | Instr::ArrayNewFixed(_, _)
                | Instr::AnyConvertExtern
                | Instr::ExternConvertAny
                | Instr::End => {}
                Instr::Simd(s) if matches!(**s, SimdOp::V128Const(_)) => {}
                Instr::RefFunc(i) => {
                    self.declared.insert(*i);
                }
                Instr::GlobalGet(i) if !self.global(*i)?.mutable => {}
                _ => return Err("Expected a constant initializer"),
            }
        }
        let result = std::slice::from_ref(&ty);
        check_code(self, work, &[], code, result, &[])
    }
}

pub(crate) fn module(m: &WasmModule) -> Check {
    let mut c = Context {
        m,
        functions: vec![],
        tables: vec![],
        globals: vec![],
        memories: vec![],
        tags: vec![],
        declared: HashSet::new(),
    };
    let mut work = 40_000_000usize;
    if m.data_count
        .is_some_and(|count| count as usize != m.datas.len())
    {
        return Err("Data count mismatch");
    }
    // Validate type definitions (including GC subtyping & rec group bounds).
    for (idx, st) in m.type_defs.iter().enumerate() {
        for &sup_idx in &st.supers {
            if sup_idx as usize >= idx {
                return Err("Forward or cyclic supertype reference");
            }
            let sup = &m.type_defs[sup_idx as usize];
            if sup.is_final {
                return Err("Cannot subtype a final type");
            }
            match (&st.composite, &sup.composite) {
                (CompositeType::Func(a), CompositeType::Func(b)) => {
                    if a.params.len() != b.params.len() || a.results.len() != b.results.len() {
                        return Err("Incompatible function supertype arity");
                    }
                    // Function params contravariant, results covariant.
                    for (&pa, &pb) in a.params.iter().zip(&b.params) {
                        if !pb.is_subtype_of(pa, &m.type_defs) {
                            return Err("Incompatible function supertype parameter");
                        }
                    }
                    for (&ra, &rb) in a.results.iter().zip(&b.results) {
                        if !ra.is_subtype_of(rb, &m.type_defs) {
                            return Err("Incompatible function supertype result");
                        }
                    }
                }
                (CompositeType::Struct(a), CompositeType::Struct(b)) => {
                    if a.len() < b.len() {
                        return Err("Struct subtype has fewer fields than supertype");
                    }
                    for (&fa, &fb) in a.iter().zip(b.iter()) {
                        if !c.field_subtype(fa, fb) {
                            return Err("Incompatible struct supertype field");
                        }
                    }
                }
                (CompositeType::Array(a), CompositeType::Array(b)) => {
                    if !c.field_subtype(*a, *b) {
                        return Err("Incompatible array supertype element");
                    }
                }
                _ => return Err("Mismatched composite supertype kind"),
            }
        }
        match &st.composite {
            CompositeType::Func(ft) => {
                for &t in ft.params.iter().chain(&ft.results) {
                    c.valid_val_type(t)?;
                }
            }
            CompositeType::Struct(fields) => {
                for f in fields {
                    c.valid_storage_type(f.storage)?;
                }
            }
            CompositeType::Array(f) => {
                c.valid_storage_type(f.storage)?;
            }
        }
    }
    for e in &m.imports {
        match e.kind {
            ImportKind::Func(i) => {
                c.func_sig(i)?;
                c.functions.push(i);
            }
            ImportKind::Global(g) => {
                c.valid_val_type(g.val_type)?;
                c.globals.push(g);
            }
            ImportKind::Table(t) => {
                c.valid_val_type(t.elem_type)?;
                c.tables.push(t.elem_type);
            }
            ImportKind::Memory(l) => c.add_memory(l)?,
            ImportKind::Tag(tidx) => {
                c.check_tag_type(tidx)?;
                c.tags.push(tidx);
            }
        }
    }
    for &i in &m.func_types {
        c.func_sig(i)?;
        c.functions.push(i);
    }
    for &mem in &m.memories {
        c.add_memory(mem)?;
    }
    for &tidx in &m.tags {
        c.check_tag_type(tidx)?;
        c.tags.push(tidx);
    }
    for tt in &m.tables {
        c.valid_val_type(tt.elem_type)?;
        c.tables.push(tt.elem_type);
    }
    for (g, init) in &m.globals {
        c.valid_val_type(g.val_type)?;
        c.constant(init, g.val_type, &mut work)?;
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
                c.mem(i)?;
            }
            ExportKind::Tag(i) => {
                c.tag(i)?;
            }
        }
    }
    for elem in &m.elements {
        c.valid_val_type(elem.elem_type)?;
        if let Some((i, offset)) = &elem.active_table {
            let tbl_ty = c.table(*i)?;
            if !elem.elem_type.is_subtype_of(tbl_ty, &m.type_defs) {
                return Err("Incompatible table element type");
            }
            c.constant(offset, I32, &mut work)?;
        }
        if let Some(exprs) = &elem.exprs {
            for expr in exprs {
                c.constant(expr, elem.elem_type, &mut work)?;
            }
        } else {
            for &f in elem.func_indices.iter().flatten() {
                c.function(f)?;
                c.declared.insert(f);
            }
        }
    }
    for data in &m.datas {
        if let Some((i, offset)) = &data.active_memory {
            let lim = c.mem(*i)?;
            c.constant(offset, if lim.memory64 { I64 } else { I32 }, &mut work)?;
        }
    }
    for (&i, body) in m.func_types.iter().zip(&m.codes) {
        let sig = c.func_sig(i)?;
        Context::charge(&mut work, sig.params.len() + body.locals.len())?;
        let mut locals = Vec::with_capacity(sig.params.len() + body.locals.len());
        locals.extend_from_slice(&sig.params);
        let mut initial_set = vec![true; sig.params.len()];
        for &lt in &body.locals {
            c.valid_val_type(lt)?;
            locals.push(lt);
            initial_set.push(lt.is_defaultable());
        }
        check_code(&c, &mut work, &locals, &body.code, &sig.results, &initial_set)?;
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
    Try,
    Catch,
    TryTable,
}
#[derive(Clone)]
struct Frame<'a> {
    kind: Kind,
    height: usize,
    params: &'a [ValType],
    results: &'a [ValType],
    unreachable: bool,
    has_catch_all: bool,
    saved_locals_len: usize,
}
struct Stacks<'a> {
    vals: Vec<Option<ValType>>,
    frames: Vec<Frame<'a>>,
    init_locals: Vec<bool>,
    init_trail: Vec<usize>,
}
impl<'a> Stacks<'a> {
    fn enter(&mut self, kind: Kind, params: &'a [ValType], results: &'a [ValType], types: &[SubType]) -> Check {
        self.take(params, types)?;
        self.frames.push(Frame {
            kind,
            height: self.vals.len(),
            params,
            results,
            unreachable: false,
            has_catch_all: false,
            saved_locals_len: self.init_trail.len(),
        });
        self.push_all(params)
    }
    fn exit(&mut self, types: &[SubType]) -> Check<Frame<'a>> {
        let f = self.frames.last().ok_or("Unexpected end")?.clone();
        self.take(f.results, types)?;
        if self.vals.len() != f.height {
            return Err("Unexpected extra value on WebAssembly stack");
        }
        while self.init_trail.len() > f.saved_locals_len {
            let idx = self.init_trail.pop().unwrap();
            if let Some(slot) = self.init_locals.get_mut(idx) {
                *slot = false;
            }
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
    fn expect(&mut self, ty: ValType, types: &[SubType]) -> Check {
        if let Some(v) = self.pop()? {
            if !v.is_subtype_of(ty, types) {
                return Err("WebAssembly operand type mismatch");
            }
        }
        Ok(())
    }
    fn expect_ref(&mut self) -> Check<Option<(HeapType, bool)>> {
        match self.pop()? {
            None => Ok(None),
            Some(v) => v
                .as_ref_type()
                .map(Some)
                .ok_or("Expected reference type"),
        }
    }
    fn ref_hierarchy(ht: HeapType, types: &[SubType]) -> Option<u8> {
        Some(match ht {
            HeapType::Func | HeapType::NoFunc => 0,
            HeapType::Extern | HeapType::NoExtern => 1,
            HeapType::Exn | HeapType::NoExn => 3,
            HeapType::Any | HeapType::Eq | HeapType::I31 | HeapType::Struct | HeapType::Array | HeapType::None => 2,
            HeapType::TypeIdx(t) => match types.get(t as usize)?.composite {
                CompositeType::Func(_) => 0,
                CompositeType::Struct(_) | CompositeType::Array(_) => 2,
            },
        })
    }
    fn take(&mut self, expected: &[ValType], types: &[SubType]) -> Check {
        for &t in expected.iter().rev() {
            self.expect(t, types)?;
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
    fn unary(&mut self, ty: ValType, out: ValType, types: &[SubType]) -> Check {
        self.expect(ty, types)?;
        self.push(out);
        Ok(())
    }
    fn binary(&mut self, ty: ValType, out: ValType, types: &[SubType]) -> Check {
        self.expect(ty, types)?;
        self.unary(ty, out, types)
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
    fn mark_local_set(&mut self, idx: usize) {
        if let Some(slot) = self.init_locals.get_mut(idx) {
            if !*slot {
                *slot = true;
                self.init_trail.push(idx);
            }
        }
    }
}

fn check_mem_idx_ty(lim: Limits) -> ValType {
    if lim.memory64 { I64 } else { I32 }
}

fn check_code<'a>(
    c: &Context<'a>,
    work: &mut usize,
    locals: &[ValType],
    code: &'a [Instr],
    returns: &'a [ValType],
    initial_locals: &[bool],
) -> Check {
    use Instr::*;
    let td = &c.m.type_defs;
    let mut s = Stacks {
        vals: Vec::new(),
        frames: Vec::new(),
        init_locals: if initial_locals.len() == locals.len() {
            initial_locals.to_vec()
        } else {
            locals.iter().map(|t| t.is_defaultable()).collect()
        },
        init_trail: Vec::new(),
    };
    s.enter(Kind::Function, &[], returns, td)?;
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
            Block { arity, .. } | Loop { arity, .. } | If { arity, .. } | Try { arity, .. } => {
                let kind = match op {
                    If { .. } => {
                        s.expect(I32, td)?;
                        Kind::If
                    }
                    Loop { .. } => Kind::Loop,
                    Try { .. } => Kind::Try,
                    _ => Kind::Block,
                };
                let (params, results): (&[ValType], &[ValType]) = match &arity.ty {
                    BlockType::Empty => (&[], &[]),
                    BlockType::Value(v) => {
                        c.valid_val_type(*v)?;
                        (&[], std::slice::from_ref(v))
                    }
                    BlockType::Index(idx) => {
                        let f = c.func_sig(*idx)?;
                        (&f.params, &f.results)
                    }
                };
                Context::charge(work, params.len() + results.len())?;
                s.enter(kind, params, results, td)?;
            }
            TryTable { arity, clauses, .. } => {
                let (params, results): (&[ValType], &[ValType]) = match &arity.ty {
                    BlockType::Empty => (&[], &[]),
                    BlockType::Value(v) => {
                        c.valid_val_type(*v)?;
                        (&[], std::slice::from_ref(v))
                    }
                    BlockType::Index(idx) => {
                        let f = c.func_sig(*idx)?;
                        (&f.params, &f.results)
                    }
                };
                // Validate catch clauses against enclosing labels BEFORE pushing TryTable frame.
                for clause in clauses {
                    match *clause {
                        CatchClause::Catch { tag_idx, label_idx } => {
                            let tag_sig = c.tag(tag_idx)?;
                            let lbl = s.label(label_idx)?;
                            if tag_sig.params.len() != lbl.len()
                                || !tag_sig
                                    .params
                                    .iter()
                                    .zip(lbl)
                                    .all(|(a, b)| a.is_subtype_of(*b, td))
                            {
                                return Err("try_table catch label type mismatch");
                            }
                        }
                        CatchClause::CatchRef { tag_idx, label_idx } => {
                            let tag_sig = c.tag(tag_idx)?;
                            let lbl = s.label(label_idx)?;
                            if tag_sig.params.len() + 1 != lbl.len()
                                || !tag_sig
                                    .params
                                    .iter()
                                    .zip(lbl)
                                    .all(|(a, b)| a.is_subtype_of(*b, td))
                                || !ValType::Ref(HeapType::Exn, false)
                                    .is_subtype_of(*lbl.last().unwrap(), td)
                            {
                                return Err("try_table catch_ref label type mismatch");
                            }
                        }
                        CatchClause::CatchAll { label_idx } => {
                            if !s.label(label_idx)?.is_empty() {
                                return Err("try_table catch_all label must take no values");
                            }
                        }
                        CatchClause::CatchAllRef { label_idx } => {
                            let lbl = s.label(label_idx)?;
                            if lbl.len() != 1
                                || !ValType::Ref(HeapType::Exn, false).is_subtype_of(lbl[0], td)
                            {
                                return Err("try_table catch_all_ref label type mismatch");
                            }
                        }
                    }
                }
                Context::charge(work, params.len() + results.len())?;
                s.enter(Kind::TryTable, params, results, td)?;
            }
            Else { .. } => {
                let f = s.exit(td)?;
                if f.kind != Kind::If {
                    return Err("Unexpected else");
                }
                s.frames.push(Frame {
                    kind: Kind::Else,
                    unreachable: false,
                    saved_locals_len: s.init_trail.len(),
                    ..f
                });
                s.push_all(f.params)?;
            }
            Catch { tag_idx, .. } => {
                let f = s.exit(td)?;
                if !matches!(f.kind, Kind::Try | Kind::Catch) || f.has_catch_all {
                    return Err("Unexpected catch");
                }
                let tag_sig = c.tag(*tag_idx)?;
                s.frames.push(Frame {
                    kind: Kind::Catch,
                    unreachable: false,
                    saved_locals_len: s.init_trail.len(),
                    ..f
                });
                s.push_all(&tag_sig.params)?;
            }
            CatchAll { .. } => {
                let f = s.exit(td)?;
                if !matches!(f.kind, Kind::Try | Kind::Catch) || f.has_catch_all {
                    return Err("Unexpected catch_all");
                }
                s.frames.push(Frame {
                    kind: Kind::Catch,
                    unreachable: false,
                    has_catch_all: true,
                    saved_locals_len: s.init_trail.len(),
                    ..f
                });
            }
            Delegate { depth, .. } => {
                let f = s.exit(td)?;
                if f.kind != Kind::Try {
                    return Err("Unexpected delegate");
                }
                // Check target label depth exists (0 = enclosing frame, len = function exit).
                if (*depth as usize) > s.frames.len() {
                    return Err("Invalid delegate label depth");
                }
                s.push_all(f.results)?;
            }
            End => {
                let f = s.exit(td)?;
                if f.kind == Kind::If && f.params != f.results {
                    return Err("Invalid implicit else result");
                }
                s.push_all(f.results)?;
            }
            Throw(tag_idx) => {
                let tag_sig = c.tag(*tag_idx)?;
                s.take(&tag_sig.params, td)?;
                s.stop()?;
            }
            Rethrow(depth) => {
                let i = s
                    .frames
                    .len()
                    .checked_sub(*depth as usize + 1)
                    .ok_or("Invalid rethrow label")?;
                if s.frames[i].kind != Kind::Catch {
                    return Err("rethrow must target a catch block");
                }
                s.stop()?;
            }
            ThrowRef => {
                s.expect(ValType::Ref(HeapType::Exn, true), td)?;
                s.stop()?;
            }
            Br(d) | BrIf(d) => {
                let conditional = matches!(op, BrIf(_));
                if conditional {
                    s.expect(I32, td)?;
                }
                let types = s.label(*d)?;
                Context::charge(work, types.len())?;
                s.take(types, td)?;
                if conditional {
                    s.push_all(types)?;
                } else {
                    s.stop()?;
                }
            }
            BrTable(targets, default) => {
                s.expect(I32, td)?;
                let types = s.label(*default)?;
                Context::charge(work, (targets.len() + 1) * types.len())?;
                for d in targets {
                    let other = s.label(*d)?;
                    if other.len() != types.len() {
                        return Err("Inconsistent branch table arity");
                    }
                    let frame = s.frames.last().ok_or("Missing control frame")?;
                    for (v, t) in s.vals[frame.height..].iter().rev().zip(other.iter().rev()) {
                        if let Some(x) = v {
                            if !x.is_subtype_of(*t, td) {
                                return Err("Branch table label type mismatch");
                            }
                        }
                    }
                }
                s.take(types, td)?;
                s.stop()?;
            }
            Return => {
                Context::charge(work, returns.len())?;
                s.take(returns, td)?;
                s.stop()?;
            }
            Call(_) | CallIndirect { .. } | CallRef(_) => {
                let f = match *op {
                    Call(i) => c.function(i)?,
                    CallIndirect {
                        type_idx,
                        table_idx,
                    } => {
                        if !c.table(table_idx)?.is_subtype_of(FuncRef, td) {
                            return Err("call_indirect expects a function table");
                        }
                        s.expect(I32, td)?;
                        c.func_sig(type_idx)?
                    }
                    CallRef(type_idx) => {
                        let sig = c.func_sig(type_idx)?;
                        s.expect(ValType::Ref(HeapType::TypeIdx(type_idx), true), td)?;
                        sig
                    }
                    _ => unreachable!(),
                };
                Context::charge(work, f.params.len() + f.results.len())?;
                s.take(&f.params, td)?;
                s.push_all(&f.results)?;
            }
            ReturnCall(_) | ReturnCallIndirect { .. } | ReturnCallRef(_) => {
                let f = match *op {
                    ReturnCall(i) => c.function(i)?,
                    ReturnCallIndirect {
                        type_idx,
                        table_idx,
                    } => {
                        if !c.table(table_idx)?.is_subtype_of(FuncRef, td) {
                            return Err("return_call_indirect expects a function table");
                        }
                        s.expect(I32, td)?;
                        c.func_sig(type_idx)?
                    }
                    ReturnCallRef(type_idx) => {
                        let sig = c.func_sig(type_idx)?;
                        s.expect(ValType::Ref(HeapType::TypeIdx(type_idx), true), td)?;
                        sig
                    }
                    _ => unreachable!(),
                };
                if f.results.len() != returns.len()
                    || !f
                        .results
                        .iter()
                        .zip(returns)
                        .all(|(a, b)| a.is_subtype_of(*b, td))
                {
                    return Err("Tail call result type mismatch");
                }
                Context::charge(work, f.params.len() + f.results.len())?;
                s.take(&f.params, td)?;
                s.stop()?;
            }
            Drop => {
                s.pop()?;
            }
            Select(t) => {
                s.expect(I32, td)?;
                if let Some(v) = t {
                    c.valid_val_type(*v)?;
                    s.binary(*v, *v, td)?;
                } else {
                    let b = s.pop()?;
                    let a = s.pop()?;
                    if (a.is_some() && b.is_some() && a != b) || a.or(b).is_some_and(ValType::is_ref)
                    {
                        return Err("Invalid untyped select");
                    }
                    s.vals.push(a.or(b));
                }
            }
            LocalGet(i) => {
                let idx = *i as usize;
                let t = *locals.get(idx).ok_or("Invalid local index")?;
                if !s.init_locals.get(idx).copied().unwrap_or(false) {
                    let top = s.frames.last().ok_or("Missing control frame")?;
                    if !top.unreachable {
                        return Err("Read of uninitialized non-nullable local");
                    }
                }
                s.push(t);
            }
            LocalSet(i) => {
                let idx = *i as usize;
                let t = *locals.get(idx).ok_or("Invalid local index")?;
                s.expect(t, td)?;
                s.mark_local_set(idx);
            }
            LocalTee(i) => {
                let idx = *i as usize;
                let t = *locals.get(idx).ok_or("Invalid local index")?;
                s.expect(t, td)?;
                s.mark_local_set(idx);
                s.push(t);
            }
            GlobalGet(i) => s.push(c.global(*i)?.val_type),
            GlobalSet(i) => {
                let g = c.global(*i)?;
                if !g.mutable {
                    return Err("Write to immutable global");
                }
                s.expect(g.val_type, td)?;
            }
            RefFunc(f) => {
                let tidx = c.func_type_idx(*f)?;
                if !c.declared.contains(f) {
                    return Err("Undeclared function reference");
                }
                s.push(ValType::Ref(HeapType::TypeIdx(tidx), false));
            }
            RefNull(ht) => {
                c.valid_heap_type(*ht)?;
                s.push(ValType::canonical_ref(*ht, true));
            }
            RefIsNull => {
                s.expect_ref()?;
                s.push(I32);
            }
            RefEq => {
                s.expect(ValType::Ref(HeapType::Eq, true), td)?;
                s.expect(ValType::Ref(HeapType::Eq, true), td)?;
                s.push(I32);
            }
            RefAsNonNull => {
                match s.expect_ref()? {
                    Some((ht, _)) => s.push(ValType::canonical_ref(ht, false)),
                    None => s.vals.push(None),
                }
            }
            BrOnNull(d) => {
                let lbl = s.label(*d)?;
                let popped = s.expect_ref()?;
                Context::charge(work, lbl.len())?;
                s.take(lbl, td)?;
                s.push_all(lbl)?;
                match popped {
                    Some((ht, _)) => s.push(ValType::canonical_ref(ht, false)),
                    None => s.vals.push(None),
                }
            }
            BrOnNonNull(d) => {
                let lbl = s.label(*d)?;
                let popped = s.expect_ref()?;
                let Some(&last) = lbl.last() else {
                    return Err("br_on_non_null target label requires a reference value");
                };
                if let Some((ht, _)) = popped {
                    let non_null = ValType::canonical_ref(ht, false);
                    if !non_null.is_subtype_of(last, td) {
                        return Err("br_on_non_null label type mismatch");
                    }
                }
                Context::charge(work, lbl.len())?;
                let prefix = &lbl[..lbl.len() - 1];
                s.take(prefix, td)?;
                s.push_all(prefix)?;
            }
            StructNew(tidx) => {
                let fields = c.struct_def(*tidx)?;
                for f in fields.iter().rev() {
                    s.expect(f.storage.val_type(), td)?;
                }
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            StructNewDefault(tidx) => {
                let fields = c.struct_def(*tidx)?;
                if !fields.iter().all(|f| f.storage.is_defaultable()) {
                    return Err("struct.new_default requires defaultable fields");
                }
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            StructGet(tidx, fidx) => {
                let fields = c.struct_def(*tidx)?;
                let f = fields.get(*fidx as usize).ok_or("Invalid struct field index")?;
                if f.storage.is_packed() {
                    return Err("struct.get cannot read packed field (use get_s/get_u)");
                }
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
                s.push(f.storage.val_type());
            }
            StructGetS(tidx, fidx) | StructGetU(tidx, fidx) => {
                let fields = c.struct_def(*tidx)?;
                let f = fields.get(*fidx as usize).ok_or("Invalid struct field index")?;
                if !f.storage.is_packed() {
                    return Err("struct.get_s/u requires packed field");
                }
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
                s.push(I32);
            }
            StructSet(tidx, fidx) => {
                let fields = c.struct_def(*tidx)?;
                let f = fields.get(*fidx as usize).ok_or("Invalid struct field index")?;
                if !f.mutable {
                    return Err("Write to immutable struct field");
                }
                s.expect(f.storage.val_type(), td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
            }
            ArrayNew(tidx) => {
                let f = c.array_def(*tidx)?;
                s.expect(I32, td)?;
                s.expect(f.storage.val_type(), td)?;
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            ArrayNewDefault(tidx) => {
                let f = c.array_def(*tidx)?;
                if !f.storage.is_defaultable() {
                    return Err("array.new_default requires defaultable element type");
                }
                s.expect(I32, td)?;
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            ArrayNewFixed(tidx, len) => {
                let f = c.array_def(*tidx)?;
                let elem_ty = f.storage.val_type();
                for _ in 0..*len {
                    s.expect(elem_ty, td)?;
                }
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            ArrayNewData(tidx, didx) => {
                let f = c.array_def(*tidx)?;
                if f.storage.byte_width().is_none() {
                    return Err("array.new_data requires numeric/vector/packed element type");
                }
                if c.m.data_count.is_none_or(|n| *didx >= n) {
                    return Err("Missing or invalid data count");
                }
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            ArrayNewElem(tidx, eidx) => {
                let f = c.array_def(*tidx)?;
                let elem_ty = c.element(*eidx)?;
                if !elem_ty.is_subtype_of(f.storage.val_type(), td) {
                    return Err("array.new_elem element type mismatch");
                }
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.push(ValType::Ref(HeapType::TypeIdx(*tidx), false));
            }
            ArrayGet(tidx) => {
                let f = c.array_def(*tidx)?;
                if f.storage.is_packed() {
                    return Err("array.get cannot read packed element");
                }
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
                s.push(f.storage.val_type());
            }
            ArrayGetS(tidx) | ArrayGetU(tidx) => {
                let f = c.array_def(*tidx)?;
                if !f.storage.is_packed() {
                    return Err("array.get_s/u requires packed element");
                }
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
                s.push(I32);
            }
            ArraySet(tidx) => {
                let f = c.array_def(*tidx)?;
                if !f.mutable {
                    return Err("Write to immutable array element");
                }
                s.expect(f.storage.val_type(), td)?;
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
            }
            ArrayLen => {
                s.expect(ValType::Ref(HeapType::Array, true), td)?;
                s.push(I32);
            }
            ArrayFill(tidx) => {
                let f = c.array_def(*tidx)?;
                if !f.mutable {
                    return Err("array.fill on immutable array");
                }
                s.expect(I32, td)?;
                s.expect(f.storage.val_type(), td)?;
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
            }
            ArrayCopy(dst_t, src_t) => {
                let df = c.array_def(*dst_t)?;
                let sf = c.array_def(*src_t)?;
                if !df.mutable {
                    return Err("array.copy destination is immutable");
                }
                let ok = match (sf.storage, df.storage) {
                    (StorageType::I8, StorageType::I8) | (StorageType::I16, StorageType::I16) => {
                        true
                    }
                    (StorageType::Val(a), StorageType::Val(b)) => a.is_subtype_of(b, td),
                    _ => false,
                };
                if !ok {
                    return Err("array.copy element type mismatch");
                }
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*src_t), true), td)?;
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*dst_t), true), td)?;
            }
            ArrayInitData(tidx, didx) => {
                let f = c.array_def(*tidx)?;
                if !f.mutable || f.storage.byte_width().is_none() {
                    return Err("Invalid array.init_data target");
                }
                if c.m.data_count.is_none_or(|n| *didx >= n) {
                    return Err("Missing or invalid data count");
                }
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
            }
            ArrayInitElem(tidx, eidx) => {
                let f = c.array_def(*tidx)?;
                if !f.mutable {
                    return Err("array.init_elem on immutable array");
                }
                let elem_ty = c.element(*eidx)?;
                if !elem_ty.is_subtype_of(f.storage.val_type(), td) {
                    return Err("array.init_elem element type mismatch");
                }
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.expect(I32, td)?;
                s.expect(ValType::Ref(HeapType::TypeIdx(*tidx), true), td)?;
            }
            RefTest { heap_type, .. } => {
                c.valid_heap_type(*heap_type)?;
                if let Some((src_ht, _)) = s.expect_ref()?
                    && Stacks::ref_hierarchy(src_ht, td) != Stacks::ref_hierarchy(*heap_type, td)
                {
                    return Err("WebAssembly ref.test across unrelated reference hierarchies");
                }
                s.push(I32);
            }
            RefCast {
                heap_type,
                nullable,
            } => {
                c.valid_heap_type(*heap_type)?;
                if let Some((src_ht, _)) = s.expect_ref()?
                    && Stacks::ref_hierarchy(src_ht, td) != Stacks::ref_hierarchy(*heap_type, td)
                {
                    return Err("WebAssembly ref.cast across unrelated reference hierarchies");
                }
                s.push(ValType::canonical_ref(*heap_type, *nullable));
            }
            BrOnCast {
                flags,
                label_idx,
                src_ht,
                dst_ht,
            } => {
                c.valid_heap_type(*src_ht)?;
                c.valid_heap_type(*dst_ht)?;
                let src_ty = ValType::canonical_ref(*src_ht, (flags & 1) != 0);
                let dst_ty = ValType::canonical_ref(*dst_ht, (flags & 2) != 0);
                if !dst_ty.is_subtype_of(src_ty, td) {
                    return Err("br_on_cast target must be subtype of source");
                }
                s.expect(src_ty, td)?;
                let lbl = s.label(*label_idx)?;
                if lbl.is_empty() || !dst_ty.is_subtype_of(*lbl.last().unwrap(), td) {
                    return Err("br_on_cast label type mismatch");
                }
                let prefix = &lbl[..lbl.len() - 1];
                s.take(prefix, td)?;
                s.push_all(prefix)?;
                s.push(ValType::canonical_ref(*src_ht, (flags & 1) != 0 && (flags & 2) == 0));
            }
            BrOnCastFail {
                flags,
                label_idx,
                src_ht,
                dst_ht,
            } => {
                c.valid_heap_type(*src_ht)?;
                c.valid_heap_type(*dst_ht)?;
                let src_ty = ValType::canonical_ref(*src_ht, (flags & 1) != 0);
                let dst_ty = ValType::canonical_ref(*dst_ht, (flags & 2) != 0);
                if !dst_ty.is_subtype_of(src_ty, td) {
                    return Err("br_on_cast_fail target must be subtype of source");
                }
                s.expect(src_ty, td)?;
                let fail_ty = ValType::canonical_ref(*src_ht, (flags & 1) != 0 && (flags & 2) == 0);
                let lbl = s.label(*label_idx)?;
                if lbl.is_empty() || !fail_ty.is_subtype_of(*lbl.last().unwrap(), td) {
                    return Err("br_on_cast_fail label type mismatch");
                }
                let prefix = &lbl[..lbl.len() - 1];
                s.take(prefix, td)?;
                s.push_all(prefix)?;
                s.push(dst_ty);
            }
            AnyConvertExtern => {
                s.expect(ExternRef, td)?;
                s.push(ValType::Ref(HeapType::Any, true));
            }
            ExternConvertAny => {
                s.expect(ValType::Ref(HeapType::Any, true), td)?;
                s.push(ExternRef);
            }
            RefI31 => {
                s.expect(I32, td)?;
                s.push(ValType::Ref(HeapType::I31, false));
            }
            I31GetS | I31GetU => {
                s.expect(ValType::Ref(HeapType::I31, true), td)?;
                s.push(I32);
            }
            TableGet(i) => s.unary(I32, c.table(*i)?, td)?,
            TableSet(i) => s.take(&[I32, c.table(*i)?], td)?,
            TableSize(i) => {
                c.table(*i)?;
                s.push(I32);
            }
            TableGrow(i) => {
                s.take(&[c.table(*i)?, I32], td)?;
                s.push(I32);
            }
            TableFill(i) => s.take(&[I32, c.table(*i)?, I32], td)?,
            TableInit(e, t) => {
                if !c.element(*e)?.is_subtype_of(c.table(*t)?, td) {
                    return Err("Table initializer type mismatch");
                }
                s.take(&[I32; 3], td)?;
            }
            TableCopy(d, src) => {
                if !c.table(*src)?.is_subtype_of(c.table(*d)?, td) {
                    return Err("Table copy type mismatch");
                }
                s.take(&[I32; 3], td)?;
            }
            ElemDrop(i) => {
                c.element(*i)?;
            }
            MemorySize(m) => {
                let lim = c.mem(*m)?;
                s.push(check_mem_idx_ty(lim));
            }
            MemoryGrow(m) => {
                let ty = check_mem_idx_ty(c.mem(*m)?);
                s.unary(ty, ty, td)?;
            }
            DataDrop(i) => {
                if c.m.data_count.is_none_or(|n| *i >= n) {
                    return Err("Missing or invalid data count");
                }
            }
            MemoryInit { data_idx, mem_idx } => {
                if c.m.data_count.is_none_or(|n| *data_idx >= n) {
                    return Err("Missing or invalid data count");
                }
                let ty = check_mem_idx_ty(c.mem(*mem_idx)?);
                s.take(&[ty, I32, I32], td)?;
            }
            MemoryCopy { dst_mem, src_mem } => {
                let dlim = c.mem(*dst_mem)?;
                let slim = c.mem(*src_mem)?;
                let n_ty = if dlim.memory64 && slim.memory64 {
                    I64
                } else {
                    I32
                };
                s.take(&[check_mem_idx_ty(dlim), check_mem_idx_ty(slim), n_ty], td)?;
            }
            MemoryFill(m) => {
                let ty = check_mem_idx_ty(c.mem(*m)?);
                s.take(&[ty, I32, ty], td)?;
            }
            I32Load(ma) | I32Load8S(ma) | I32Load8U(ma) | I32Load16S(ma) | I32Load16U(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.unary(ty, I32, td)?;
            }
            I64Load(ma) | I64Load8S(ma) | I64Load8U(ma) | I64Load16S(ma) | I64Load16U(ma)
            | I64Load32S(ma) | I64Load32U(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.unary(ty, I64, td)?;
            }
            F32Load(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.unary(ty, F32, td)?;
            }
            F64Load(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.unary(ty, F64, td)?;
            }
            I32Store(ma) | I32Store8(ma) | I32Store16(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, I32], td)?;
            }
            I64Store(ma) | I64Store8(ma) | I64Store16(ma) | I64Store32(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, I64], td)?;
            }
            F32Store(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, F32], td)?;
            }
            F64Store(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, F64], td)?;
            }
            Simd(simd_op) => {
                if let Some(ty) = crate::simd::validate_simd(
                    simd_op,
                    &|ma| c.memarg(ma),
                    &mut |ty| s.expect(ty, td),
                )? {
                    s.push(ty);
                }
            }
            AtomicFence => {}
            MemoryAtomicNotify(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, I32], td)?;
                s.push(I32);
            }
            MemoryAtomicWait32(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, I32, I64], td)?;
                s.push(I32);
            }
            MemoryAtomicWait64(ma) => {
                let ty = check_mem_idx_ty(c.memarg(*ma)?);
                s.take(&[ty, I64, I64], td)?;
                s.push(I32);
            }
            AtomicLoad { i64, memarg, .. } => {
                let ty = check_mem_idx_ty(c.memarg(*memarg)?);
                s.unary(ty, if *i64 { I64 } else { I32 }, td)?;
            }
            AtomicStore { i64, memarg, .. } => {
                let ty = check_mem_idx_ty(c.memarg(*memarg)?);
                s.take(&[ty, if *i64 { I64 } else { I32 }], td)?;
            }
            AtomicRmw { i64, memarg, .. } => {
                let ty = check_mem_idx_ty(c.memarg(*memarg)?);
                let vty = if *i64 { I64 } else { I32 };
                s.take(&[ty, vty], td)?;
                s.push(vty);
            }
            AtomicCmpxchg { i64, memarg, .. } => {
                let ty = check_mem_idx_ty(c.memarg(*memarg)?);
                let vty = if *i64 { I64 } else { I32 };
                s.take(&[ty, vty, vty], td)?;
                s.push(vty);
            }
            I32Const(_) => s.push(I32),
            I64Const(_) => s.push(I64),
            F32Const(_) => s.push(F32),
            F64Const(_) => s.push(F64),
            I32Eqz | I32Clz | I32Ctz | I32Popcnt | I32Extend8S | I32Extend16S => {
                s.unary(I32, I32, td)?
            }
            I32Eq | I32Ne | I32LtS | I32LtU | I32GtS | I32GtU | I32LeS | I32LeU | I32GeS
            | I32GeU | I32Add | I32Sub | I32Mul | I32DivS | I32DivU | I32RemS | I32RemU
            | I32And | I32Or | I32Xor | I32Shl | I32ShrS | I32ShrU | I32Rotl | I32Rotr => {
                s.binary(I32, I32, td)?
            }
            I64Eqz | I32WrapI64 => s.unary(I64, I32, td)?,
            I64Clz | I64Ctz | I64Popcnt | I64Extend8S | I64Extend16S | I64Extend32S => {
                s.unary(I64, I64, td)?
            }
            I64Eq | I64Ne | I64LtS | I64LtU | I64GtS | I64GtU | I64LeS | I64LeU | I64GeS
            | I64GeU => s.binary(I64, I32, td)?,
            I64Add | I64Sub | I64Mul | I64DivS | I64DivU | I64RemS | I64RemU | I64And | I64Or
            | I64Xor | I64Shl | I64ShrS | I64ShrU | I64Rotl | I64Rotr => s.binary(I64, I64, td)?,
            F32Eq | F32Ne | F32Lt | F32Gt | F32Le | F32Ge => s.binary(F32, I32, td)?,
            F32Abs | F32Neg | F32Ceil | F32Floor | F32Trunc | F32Nearest | F32Sqrt => {
                s.unary(F32, F32, td)?
            }
            F32Add | F32Sub | F32Mul | F32Div | F32Min | F32Max | F32Copysign => {
                s.binary(F32, F32, td)?
            }
            F64Eq | F64Ne | F64Lt | F64Gt | F64Le | F64Ge => s.binary(F64, I32, td)?,
            F64Abs | F64Neg | F64Ceil | F64Floor | F64Trunc | F64Nearest | F64Sqrt => {
                s.unary(F64, F64, td)?
            }
            F64Add | F64Sub | F64Mul | F64Div | F64Min | F64Max | F64Copysign => {
                s.binary(F64, F64, td)?
            }
            I32TruncF32S | I32TruncF32U | I32TruncSatF32S | I32TruncSatF32U | I32ReinterpretF32 => {
                s.unary(F32, I32, td)?
            }
            I32TruncF64S | I32TruncF64U | I32TruncSatF64S | I32TruncSatF64U => {
                s.unary(F64, I32, td)?
            }
            I64ExtendI32S | I64ExtendI32U => s.unary(I32, I64, td)?,
            I64TruncF32S | I64TruncF32U | I64TruncSatF32S | I64TruncSatF32U => {
                s.unary(F32, I64, td)?
            }
            I64TruncF64S | I64TruncF64U | I64TruncSatF64S | I64TruncSatF64U | I64ReinterpretF64 => {
                s.unary(F64, I64, td)?
            }
            F32ConvertI32S | F32ConvertI32U | F32ReinterpretI32 => s.unary(I32, F32, td)?,
            F32ConvertI64S | F32ConvertI64U => s.unary(I64, F32, td)?,
            F32DemoteF64 => s.unary(F64, F32, td)?,
            F64ConvertI32S | F64ConvertI32U => s.unary(I32, F64, td)?,
            F64ConvertI64S | F64ConvertI64U | F64ReinterpretI64 => s.unary(I64, F64, td)?,
            F64PromoteF32 => s.unary(F32, F64, td)?,
        }
    }
    if !s.frames.is_empty() {
        return Err("Expression missing end");
    }
    Ok(())
}
