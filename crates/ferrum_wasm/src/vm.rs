//! Structured stack interpreter with bounded explicit call frames.
//! No native recursion is needed for WebAssembly-to-WebAssembly calls.

use crate::types::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub type HostFunc =
    Rc<RefCell<dyn FnMut(&[WasmVal], Option<&WasmMemory>) -> Result<Vec<WasmVal>, String>>>;

#[derive(Default)]
pub struct WasmImports {
    pub funcs: HashMap<(String, String), HostFunc>,
    /// Resolved at call time through the supplied embedder, without storing
    /// a runtime pointer or a borrowed JavaScript value in a native closure.
    pub external: HashMap<usize, usize>,
    /// Optional embedder handles for addressable functions. This separates
    /// function addresses in shared tables from module-local indices.
    pub function_refs: Option<HashMap<u32, u32>>,
    pub memories: HashMap<(String, String), WasmMemory>,
    pub tables: HashMap<(String, String), WasmTable>,
    pub globals: HashMap<(String, String), WasmGlobal>,
}

impl WasmImports {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_func<F>(&mut self, module: &str, name: &str, f: F)
    where
        F: FnMut(&[WasmVal], Option<&WasmMemory>) -> Result<Vec<WasmVal>, String> + 'static,
    {
        self.funcs.insert(
            (module.to_owned(), name.to_owned()),
            Rc::new(RefCell::new(f)),
        );
    }
}

#[derive(Clone)]
enum RuntimeFunc {
    External { type_idx: u32, slot: usize },
    Host { type_idx: u32, callback: HostFunc },
    Defined { type_idx: u32, code_idx: usize },
}

#[derive(Debug, Clone)]
pub enum ExportValue {
    Func(u32),
    Memory(WasmMemory),
    Table(WasmTable),
    Global(WasmGlobal),
}

#[derive(Clone, Copy)]
struct LabelFrame {
    stack_height: usize,
    branch_arity: usize,
    target_pc: usize,
    is_loop: bool,
}

struct CallFrame {
    pc: usize,
    code_idx: usize,
    local: usize,
    label: usize,
    base: usize,
    results: usize,
}

fn check_limits(expected: Limits, min: u32, max: Option<u32>) -> Result<(), String> {
    if min < expected.min
        || expected
            .max
            .is_some_and(|n| max.is_none_or(|actual| actual > n))
    {
        return Err("WebAssembly import limits are incompatible".into());
    }
    Ok(())
}

fn compatible(types: &[ValType], vals: &[WasmVal]) -> bool {
    types.len() == vals.len()
        && types.iter().zip(vals).all(|(ty, v)| {
            matches!(
                (ty, v),
                (ValType::I32, WasmVal::I32(_))
                    | (ValType::I64, WasmVal::I64(_))
                    | (ValType::F32, WasmVal::F32(_))
                    | (ValType::F64, WasmVal::F64(_))
                    | (ValType::FuncRef | ValType::ExternRef, WasmVal::Ref(_))
            )
        })
}

fn table_span(start: usize, n: usize, len: usize) -> Result<std::ops::Range<usize>, String> {
    let end = start
        .checked_add(n)
        .filter(|end| *end <= len)
        .ok_or("Table access out of bounds")?;
    Ok(start..end)
}

fn bulk_cost(budget: &mut usize, n: usize) -> Result<(), String> {
    *budget = budget
        .checked_sub(n.div_ceil(64))
        .ok_or("WebAssembly bulk operation budget exceeded")?;
    Ok(())
}

fn pop_index(stack: &mut Vec<WasmVal>) -> Result<usize, String> {
    Ok(pop_val(stack)?.as_i32()? as u32 as usize)
}
fn pop_ref(stack: &mut Vec<WasmVal>) -> Result<Option<u32>, String> {
    let WasmVal::Ref(v) = pop_val(stack)? else {
        return Err("Expected reference".into());
    };
    Ok(v)
}

pub struct WasmInstance {
    pub module: Rc<WasmModule>,
    funcs: Vec<RuntimeFunc>,
    references: Option<HashMap<u32, u32>>,
    indices: HashMap<u32, u32>,
    pub memories: Vec<WasmMemory>,
    pub tables: Vec<WasmTable>,
    pub globals: Vec<WasmGlobal>,
    dropped_datas: RefCell<Vec<bool>>,
    dropped_elements: RefCell<Vec<bool>>,
    pub exports: HashMap<String, ExportValue>,
}

impl WasmInstance {
    pub fn instantiate(module: Rc<WasmModule>, imports: WasmImports) -> Result<Self, String> {
        let instance = Self::link(module, imports)?;
        if let Some(idx) = instance.module.start {
            instance.call_func_by_index(idx, &[], 2_000_000)?;
        }
        Ok(instance)
    }

    /// Link and initialize the store. The embedder must invoke the optional
    /// start function with its host callback before publishing exports.
    pub fn link(module: Rc<WasmModule>, imports: WasmImports) -> Result<Self, String> {
        let mut funcs = Vec::new();
        let mut memories = Vec::new();
        let mut tables = Vec::new();
        let mut globals = Vec::new();

        let references = imports.function_refs;
        let indices = references
            .iter()
            .flat_map(|m| m.iter().map(|(&i, &addr)| (addr, i)))
            .collect();
        // 1. Link imports
        for (index, imp) in module.imports.iter().enumerate() {
            let key = (imp.module.clone(), imp.name.clone());
            match imp.kind {
                ImportKind::Func(type_idx) => {
                    if let Some(&slot) = imports.external.get(&index) {
                        funcs.push(RuntimeFunc::External { type_idx, slot });
                        continue;
                    }
                    let cb = imports.funcs.get(&key).cloned().ok_or_else(|| {
                        format!("Missing Wasm function import {}.{}", imp.module, imp.name)
                    })?;
                    funcs.push(RuntimeFunc::Host {
                        type_idx,
                        callback: cb,
                    });
                }
                ImportKind::Memory(lim) => {
                    let mem = imports.memories.get(&key).ok_or("Missing memory import")?;
                    if lim.shared != mem.is_shared() {
                        return Err("WebAssembly memory import sharedness mismatch".into());
                    }
                    check_limits(lim, mem.pages(), mem.max_pages)?;
                    memories.push(mem.clone());
                }
                ImportKind::Table(tt) => {
                    let table = imports.tables.get(&key).ok_or("Missing table import")?;
                    if tt.elem_type != table.elem_type {
                        return Err("Table import element type mismatch".into());
                    }
                    check_limits(tt.limits, table.elements.borrow().len() as u32, table.max)?;
                    tables.push(table.clone());
                }
                ImportKind::Global(gt) => {
                    let g = imports.globals.get(&key).ok_or("Missing global import")?;
                    if gt.mutable != g.ty.mutable || gt.val_type != g.ty.val_type {
                        return Err("Global import type mismatch".into());
                    }
                    globals.push(g.clone());
                }
            }
        }

        // 2. Module-defined functions, tables, memories, globals
        for (code_idx, &type_idx) in module.func_types.iter().enumerate() {
            funcs.push(RuntimeFunc::Defined { type_idx, code_idx });
        }
        let mut total_slots = 0u32;
        for &tt in &module.tables {
            total_slots = total_slots
                .checked_add(tt.limits.min)
                .filter(|n| *n <= MAX_TABLE_SLOTS)
                .ok_or("WebAssembly instance table limit")?;
            tables.push(WasmTable::new(tt)?);
        }
        for &lim in &module.memories {
            if lim.shared {
                let max = lim
                    .max
                    .ok_or_else(|| String::from("Shared memory requires maximum"))?;
                memories.push(WasmMemory::new_shared(lim.min, max)?);
            } else {
                memories.push(WasmMemory::new(lim.min, lim.max)?);
            }
        }
        for (gt, init_expr) in &module.globals {
            let val = eval_const_expr(init_expr, &globals, &references)?;
            globals.push(WasmGlobal {
                ty: *gt,
                value: Rc::new(RefCell::new(val)),
            });
        }

        // 3. Active element segments (initialize function tables)
        for seg in &module.elements {
            if let Some((tidx, off_expr)) = &seg.active_table {
                let offset =
                    eval_const_expr(off_expr, &globals, &references)?.as_i32()? as u32 as usize;
                let tbl = tables
                    .get(*tidx as usize)
                    .ok_or("Element segment references invalid table")?;
                let mut elems = tbl.elements.borrow_mut();
                if offset
                    .checked_add(seg.func_indices.len())
                    .is_none_or(|end| end > elems.len())
                {
                    return Err(String::from("Element segment out of table bounds"));
                }
                for (i, &fidx) in seg.func_indices.iter().enumerate() {
                    elems[offset + i] = fidx.map(|f| address(&references, f)).transpose()?;
                }
            }
        }

        // 4. Active data segments (initialize linear memory)
        let mut dropped_datas = Vec::with_capacity(module.datas.len());
        for seg in &module.datas {
            if let Some((midx, off_expr)) = &seg.active_memory {
                let offset =
                    eval_const_expr(off_expr, &globals, &references)?.as_i32()? as u32 as usize;
                let mem = memories
                    .get(*midx as usize)
                    .ok_or("Data segment references invalid memory")?;
                mem.write_bytes(offset, &seg.bytes)
                    .map_err(|_| String::from("Data segment out of linear memory bounds"))?;
                dropped_datas.push(true);
            } else {
                dropped_datas.push(false);
            }
        }

        // 5. Build export table
        let mut exports = HashMap::with_capacity(module.exports.len());
        for exp in &module.exports {
            let val = match exp.kind {
                ExportKind::Func(idx) => ExportValue::Func(idx),
                ExportKind::Table(idx) => ExportValue::Table(
                    tables
                        .get(idx as usize)
                        .ok_or("Invalid exported table")?
                        .clone(),
                ),
                ExportKind::Memory(idx) => ExportValue::Memory(
                    memories
                        .get(idx as usize)
                        .ok_or("Invalid exported memory")?
                        .clone(),
                ),
                ExportKind::Global(idx) => ExportValue::Global(
                    globals
                        .get(idx as usize)
                        .ok_or("Invalid exported global")?
                        .clone(),
                ),
            };
            exports.insert(exp.name.clone(), val);
        }

        let dropped_elements = module
            .elements
            .iter()
            .map(|seg| seg.declarative || seg.active_table.is_some())
            .collect();
        let inst = Self {
            module: Rc::clone(&module),
            funcs,
            references,
            indices,
            memories,
            tables,
            globals,
            dropped_datas: RefCell::new(dropped_datas),
            dropped_elements: RefCell::new(dropped_elements),
            exports,
        };

        Ok(inst)
    }

    pub fn primary_memory(&self) -> Option<&WasmMemory> {
        self.memories.first()
    }

    pub fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let rf = self.funcs.get(func_idx as usize)?;
        let tidx = match rf {
            RuntimeFunc::External { type_idx, .. }
            | RuntimeFunc::Host { type_idx, .. }
            | RuntimeFunc::Defined { type_idx, .. } => *type_idx,
        };
        self.module.types.get(tidx as usize)
    }

    pub fn call_export(
        &self,
        name: &str,
        args: &[WasmVal],
        step_budget: usize,
    ) -> Result<Vec<WasmVal>, String> {
        let Some(&ExportValue::Func(fidx)) = self.exports.get(name) else {
            return Err(format!("WebAssembly export '{name}' is not a function"));
        };
        self.call_func_by_index(fidx, args, step_budget)
    }

    pub fn call_func_by_index(
        &self,
        func_idx: u32,
        args: &[WasmVal],
        step_budget: usize,
    ) -> Result<Vec<WasmVal>, String> {
        self.call_with(func_idx, args, step_budget, |_, _, _| {
            Err("Missing WebAssembly host".into())
        })
    }

    pub fn call_with(
        &self,
        func_idx: u32,
        args: &[WasmVal],
        step_budget: usize,
        external: impl FnMut(usize, &FuncType, &[WasmVal]) -> Result<Vec<WasmVal>, String>,
    ) -> Result<Vec<WasmVal>, String> {
        self.call_with_options(func_idx, args, step_budget, true, || false, external)
    }

    pub fn call_with_options(
        &self,
        func_idx: u32,
        args: &[WasmVal],
        step_budget: usize,
        can_block: bool,
        interrupted: impl Fn() -> bool,
        mut external: impl FnMut(usize, &FuncType, &[WasmVal]) -> Result<Vec<WasmVal>, String>,
    ) -> Result<Vec<WasmVal>, String> {
        let mut remaining = step_budget;
        let budget = &mut remaining;
        let mut stack = Vec::with_capacity(64);
        let mut locals = Vec::with_capacity(32);
        let mut labels = Vec::with_capacity(16);
        let mut calls = Vec::<CallFrame>::new();
        let mut pc = 0;
        let mut code: &[Instr] = &[];
        let mut next = Some(func_idx);
        let mut current: Option<CallFrame> = None;
        stack.extend_from_slice(args);
        if self
            .func_type(func_idx)
            .is_none_or(|f| !compatible(&f.params, args))
        {
            return Err("Invalid WebAssembly entry arguments".into());
        }
        loop {
            if let Some(callee) = next.take() {
                let sig = self.func_type(callee).ok_or("Invalid callee")?;
                let n = sig.params.len();
                let base = stack
                    .len()
                    .checked_sub(n)
                    .ok_or("Call argument underflow")?;
                *budget = budget
                    .checked_sub(1)
                    .ok_or("WebAssembly call budget exceeded")?;
                let results = match &self.funcs[callee as usize] {
                    RuntimeFunc::Host { callback, .. } => {
                        let mut f = callback
                            .try_borrow_mut()
                            .map_err(|_| "Host function already executing")?;
                        f(&stack[base..], self.primary_memory())?
                    }
                    RuntimeFunc::External { slot, .. } => external(*slot, sig, &stack[base..])?,
                    RuntimeFunc::Defined { code_idx, .. } => {
                        let body = &self.module.codes[*code_idx];
                        if calls.len() >= 4096
                            || locals.len() + n + body.locals.len() > 1_048_576
                            || labels.len() > 131072
                        {
                            return Err("WebAssembly call stack overflow".into());
                        }
                        if let Some(mut previous) = current.take() {
                            previous.pc = pc;
                            calls.push(previous);
                        }
                        let frame = CallFrame {
                            pc: 0,
                            code_idx: *code_idx,
                            local: locals.len(),
                            label: labels.len(),
                            base,
                            results: sig.results.len(),
                        };
                        locals.extend_from_slice(&stack[base..]);
                        stack.truncate(base);
                        locals.extend(body.locals.iter().copied().map(WasmVal::default_for));
                        code = &body.code;
                        pc = 0;
                        labels.push(LabelFrame {
                            stack_height: base,
                            branch_arity: frame.results,
                            target_pc: code.len(),
                            is_loop: false,
                        });
                        current = Some(frame);
                        continue;
                    }
                };
                if !compatible(&sig.results, &results) {
                    return Err("Host result type mismatch".into());
                }
                stack.truncate(base);
                stack.extend(results);
                if current.is_none() {
                    return Ok(stack);
                }
            }
            let frame = current.as_ref().ok_or("Missing function frame")?;
            if pc >= code.len() {
                let src = stack
                    .len()
                    .checked_sub(frame.results)
                    .filter(|s| *s >= frame.base)
                    .ok_or("Function result underflow")?;
                stack.copy_within(src.., frame.base);
                stack.truncate(frame.base + frame.results);
                labels.truncate(frame.label);
                locals.truncate(frame.local);
                let Some(parent) = calls.pop() else {
                    return Ok(stack);
                };
                code = &self.module.codes[parent.code_idx].code;
                pc = parent.pc;
                current = Some(parent);
                continue;
            }
            if stack.len() > 1_048_576 || labels.len() > 131072 {
                return Err("WebAssembly stack limit".into());
            }
            let local_base = frame.local;
            if *budget == 0 {
                return Err(String::from("WebAssembly execution step budget exceeded"));
            }
            *budget -= 1;

            let ins = &code[pc];
            pc += 1;

            match ins {
                Instr::Unreachable => {
                    return Err(String::from("WebAssembly trap: unreachable executed"));
                }
                Instr::Nop => {}
                Instr::Block { arity, end_pc } => {
                    let h = stack.len().saturating_sub(arity.params as usize);
                    labels.push(LabelFrame {
                        stack_height: h,
                        branch_arity: arity.results as usize,
                        target_pc: *end_pc,
                        is_loop: false,
                    });
                }
                Instr::Loop {
                    arity, start_pc, ..
                } => {
                    let h = stack.len().saturating_sub(arity.params as usize);
                    labels.push(LabelFrame {
                        stack_height: h,
                        branch_arity: arity.params as usize,
                        target_pc: *start_pc,
                        is_loop: true,
                    });
                }
                Instr::If {
                    arity,
                    else_pc,
                    end_pc,
                } => {
                    let cond = pop_val(&mut stack)?.as_i32()?;
                    let h = stack.len().saturating_sub(arity.params as usize);
                    if cond != 0 {
                        labels.push(LabelFrame {
                            stack_height: h,
                            branch_arity: arity.results as usize,
                            target_pc: *end_pc,
                            is_loop: false,
                        });
                    } else if let Some(epc) = else_pc {
                        labels.push(LabelFrame {
                            stack_height: h,
                            branch_arity: arity.results as usize,
                            target_pc: *end_pc,
                            is_loop: false,
                        });
                        pc = *epc;
                    } else {
                        pc = *end_pc;
                    }
                }
                Instr::Else { end_pc } => {
                    labels.pop();
                    pc = *end_pc;
                }
                Instr::End => {
                    labels.pop();
                }
                Instr::Br(depth) => {
                    pc = branch_to(&mut stack, &mut labels, *depth as usize)?;
                }
                Instr::BrIf(depth) => {
                    let cond = pop_val(&mut stack)?.as_i32()?;
                    if cond != 0 {
                        pc = branch_to(&mut stack, &mut labels, *depth as usize)?;
                    }
                }
                Instr::BrTable(targets, def) => {
                    let idx = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let depth = targets.get(idx).copied().unwrap_or(*def) as usize;
                    pc = branch_to(&mut stack, &mut labels, depth)?;
                }
                Instr::Return => pc = code.len(),
                Instr::Call(callee) => next = Some(*callee),
                Instr::CallIndirect {
                    type_idx: exp_tidx,
                    table_idx,
                } => {
                    let elem_idx = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let callee = {
                        let tbl = self
                            .tables
                            .get(*table_idx as usize)
                            .ok_or("Invalid table in call_indirect")?;
                        let elems = tbl.elements.borrow();
                        elems.get(elem_idx).copied().flatten().ok_or_else(|| {
                            format!("Wasm trap: uninitialized table element {elem_idx}")
                        })?
                    };
                    let callee = if self.references.is_none() {
                        callee
                    } else if let Some(&i) = self.indices.get(&callee) {
                        i
                    } else {
                        let sig = self
                            .module
                            .types
                            .get(*exp_tidx as usize)
                            .ok_or("Invalid indirect function type")?;
                        let base = stack
                            .len()
                            .checked_sub(sig.params.len())
                            .ok_or("Call argument underflow")?;
                        let out = external(callee as usize, sig, &stack[base..])?;
                        if !compatible(&sig.results, &out) {
                            return Err("Indirect call return type mismatch".into());
                        }
                        stack.truncate(base);
                        stack.extend(out);
                        continue;
                    };
                    let actual = self.func_type(callee).ok_or("Invalid indirect function")?;
                    if Some(actual) != self.module.types.get(*exp_tidx as usize) {
                        return Err("Wasm trap: indirect call signature mismatch".into());
                    }
                    next = Some(callee);
                }

                Instr::Drop => {
                    let _ = pop_val(&mut stack)?;
                }
                Instr::Select(_) => {
                    let c = pop_val(&mut stack)?.as_i32()?;
                    let v2 = pop_val(&mut stack)?;
                    let v1 = pop_val(&mut stack)?;
                    stack.push(if c != 0 { v1 } else { v2 });
                }

                Instr::LocalGet(idx) => {
                    stack.push(
                        *locals
                            .get(local_base + *idx as usize)
                            .ok_or("Invalid local.get")?,
                    );
                }
                Instr::LocalSet(idx) => {
                    let v = pop_val(&mut stack)?;
                    *locals
                        .get_mut(local_base + *idx as usize)
                        .ok_or("Invalid local.set")? = v;
                }
                Instr::LocalTee(idx) => {
                    let v = *stack.last().ok_or("Stack underflow on local.tee")?;
                    *locals
                        .get_mut(local_base + *idx as usize)
                        .ok_or("Invalid local.tee")? = v;
                }
                Instr::GlobalGet(idx) => {
                    let g = self
                        .globals
                        .get(*idx as usize)
                        .ok_or("Invalid global.get")?;
                    stack.push(*g.value.borrow());
                }
                Instr::GlobalSet(idx) => {
                    let v = pop_val(&mut stack)?;
                    let g = self
                        .globals
                        .get(*idx as usize)
                        .ok_or("Invalid global.set")?;
                    *g.value.borrow_mut() = v;
                }
                Instr::TableGet(tidx) => {
                    let i = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let tbl = self.tables.get(*tidx as usize).ok_or("Invalid table")?;
                    let v = *tbl
                        .elements
                        .borrow()
                        .get(i)
                        .ok_or("Table access out of bounds")?;
                    stack.push(WasmVal::Ref(v));
                }
                Instr::TableSet(tidx) => {
                    let r = pop_ref(&mut stack)?;
                    let i = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let tbl = self.tables.get(*tidx as usize).ok_or("Invalid table")?;
                    let mut elems = tbl.elements.borrow_mut();
                    *elems.get_mut(i).ok_or("Table set out of bounds")? = r;
                }

                Instr::TableInit(segment, i) => {
                    let n = pop_index(&mut stack)?;
                    let src = pop_index(&mut stack)?;
                    let dst = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let seg = if self.dropped_elements.borrow()[*segment as usize] {
                        &[][..]
                    } else {
                        &self.module.elements[*segment as usize].func_indices[..]
                    };
                    let mut tbl = self.tables[*i as usize].elements.borrow_mut();
                    let from = table_span(src, n, seg.len())?;
                    let to = table_span(dst, n, tbl.len())?;
                    for (slot, fidx) in tbl[to].iter_mut().zip(&seg[from]) {
                        *slot = fidx.map(|f| address(&self.references, f)).transpose()?;
                    }
                }
                Instr::ElemDrop(i) => self.dropped_elements.borrow_mut()[*i as usize] = true,
                Instr::TableCopy(to, from) => {
                    let n = pop_index(&mut stack)?;
                    let src = pop_index(&mut stack)?;
                    let dst = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let a = &self.tables[*from as usize].elements;
                    let b = &self.tables[*to as usize].elements;
                    let range = table_span(src, n, a.borrow().len())?;
                    let dest = table_span(dst, n, b.borrow().len())?;
                    if Rc::ptr_eq(a, b) {
                        b.borrow_mut().copy_within(range, dst)
                    } else {
                        b.borrow_mut()[dest].copy_from_slice(&a.borrow()[range]);
                    }
                }
                Instr::TableGrow(i) => {
                    let delta = pop_index(&mut stack)? as u32;
                    let v = pop_ref(&mut stack)?;
                    let size = self
                        .tables
                        .iter()
                        .map(|t| t.elements.borrow().len())
                        .sum::<usize>();
                    let prev = if size.saturating_add(delta as usize) > MAX_TABLE_SLOTS as usize {
                        None
                    } else {
                        bulk_cost(budget, delta as usize)?;
                        self.tables[*i as usize].grow(delta, v)
                    };
                    stack.push(WasmVal::I32(prev.map_or(-1, |n| n as i32)));
                }
                Instr::TableSize(i) => stack.push(WasmVal::I32(
                    self.tables[*i as usize].elements.borrow().len() as i32,
                )),
                Instr::TableFill(i) => {
                    let n = pop_index(&mut stack)?;
                    let v = pop_ref(&mut stack)?;
                    let start = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let mut table = self.tables[*i as usize].elements.borrow_mut();
                    let range = table_span(start, n, table.len())?;
                    table[range].fill(v);
                }
                // Memory loads
                Instr::I32Load(off) => {
                    let b = self.mem_read(&mut stack, *off, 4)?;
                    stack.push(WasmVal::I32(i32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                }
                Instr::I64Load(off) => {
                    let b = self.mem_read(&mut stack, *off, 8)?;
                    stack.push(WasmVal::I64(i64::from_le_bytes([
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    ])));
                }
                Instr::F32Load(off) => {
                    let b = self.mem_read(&mut stack, *off, 4)?;
                    stack.push(WasmVal::F32(f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                }
                Instr::F64Load(off) => {
                    let b = self.mem_read(&mut stack, *off, 8)?;
                    stack.push(WasmVal::F64(f64::from_le_bytes([
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    ])));
                }
                Instr::I32Load8S(off) => {
                    let b = self.mem_read(&mut stack, *off, 1)?;
                    stack.push(WasmVal::I32((b[0] as i8) as i32));
                }
                Instr::I32Load8U(off) => {
                    let b = self.mem_read(&mut stack, *off, 1)?;
                    stack.push(WasmVal::I32(b[0] as i32));
                }
                Instr::I32Load16S(off) => {
                    let b = self.mem_read(&mut stack, *off, 2)?;
                    stack.push(WasmVal::I32(i16::from_le_bytes([b[0], b[1]]) as i32));
                }
                Instr::I32Load16U(off) => {
                    let b = self.mem_read(&mut stack, *off, 2)?;
                    stack.push(WasmVal::I32(u16::from_le_bytes([b[0], b[1]]) as i32));
                }
                Instr::I64Load8S(off) => {
                    let b = self.mem_read(&mut stack, *off, 1)?;
                    stack.push(WasmVal::I64((b[0] as i8) as i64));
                }
                Instr::I64Load8U(off) => {
                    let b = self.mem_read(&mut stack, *off, 1)?;
                    stack.push(WasmVal::I64(b[0] as i64));
                }
                Instr::I64Load16S(off) => {
                    let b = self.mem_read(&mut stack, *off, 2)?;
                    stack.push(WasmVal::I64(i16::from_le_bytes([b[0], b[1]]) as i64));
                }
                Instr::I64Load16U(off) => {
                    let b = self.mem_read(&mut stack, *off, 2)?;
                    stack.push(WasmVal::I64(u16::from_le_bytes([b[0], b[1]]) as i64));
                }
                Instr::I64Load32S(off) => {
                    let b = self.mem_read(&mut stack, *off, 4)?;
                    stack.push(WasmVal::I64(
                        i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64
                    ));
                }
                Instr::I64Load32U(off) => {
                    let b = self.mem_read(&mut stack, *off, 4)?;
                    stack.push(WasmVal::I64(
                        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64
                    ));
                }

                // Memory stores
                Instr::I32Store(off) => {
                    let v = pop_val(&mut stack)?.as_i32()?;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::I64Store(off) => {
                    let v = pop_val(&mut stack)?.as_i64()?;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::F32Store(off) => {
                    let v = pop_val(&mut stack)?.as_f32()?;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::F64Store(off) => {
                    let v = pop_val(&mut stack)?.as_f64()?;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::I32Store8(off) => {
                    let v = pop_val(&mut stack)?.as_i32()? as u8;
                    self.mem_write(&mut stack, *off, &[v])?;
                }
                Instr::I32Store16(off) => {
                    let v = pop_val(&mut stack)?.as_i32()? as u16;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::I64Store8(off) => {
                    let v = pop_val(&mut stack)?.as_i64()? as u8;
                    self.mem_write(&mut stack, *off, &[v])?;
                }
                Instr::I64Store16(off) => {
                    let v = pop_val(&mut stack)?.as_i64()? as u16;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::I64Store32(off) => {
                    let v = pop_val(&mut stack)?.as_i64()? as u32;
                    self.mem_write(&mut stack, *off, &v.to_le_bytes())?;
                }
                Instr::MemorySize => {
                    let pages = self.memories.first().map(|m| m.pages() as i32).unwrap_or(0);
                    stack.push(WasmVal::I32(pages));
                }
                Instr::MemoryGrow => {
                    let delta = pop_val(&mut stack)?.as_i32()? as u32;
                    let prev = self.memories.first().map(|m| m.grow(delta)).unwrap_or(-1);
                    stack.push(WasmVal::I32(prev));
                }
                Instr::MemoryCopy => {
                    let n = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let src = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let dst = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let mem = self.memories.first().ok_or("No memory for memory.copy")?;
                    mem.copy_within(src, dst, n)?;
                }
                Instr::MemoryFill => {
                    let n = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let val = pop_val(&mut stack)?.as_i32()? as u8;
                    let dst = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let mem = self.memories.first().ok_or("No memory for memory.fill")?;
                    mem.fill_bytes(dst, n, val)?;
                }
                Instr::MemoryInit(didx) => {
                    let n = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let s = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let d = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let seg = if self.dropped_datas.borrow()[*didx as usize] {
                        &[][..]
                    } else {
                        &self.module.datas[*didx as usize].bytes[..]
                    };
                    let mem = self.memories.first().ok_or("No memory")?;
                    let s_end = s.checked_add(n).ok_or("Wasm trap: memory.init overflow")?;
                    if s_end > seg.len() {
                        return Err(String::from("Wasm trap: memory.init out of bounds"));
                    }
                    mem.write_bytes(d, &seg[s..s_end])
                        .map_err(|_| String::from("Wasm trap: memory.init out of bounds"))?;
                }
                Instr::AtomicFence => {
                    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                }
                Instr::MemoryAtomicNotify(off) => {
                    let count = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*off as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    if !addr.is_multiple_of(4) {
                        return Err(String::from("Wasm trap: unaligned atomic"));
                    }
                    let end = addr.checked_add(4).ok_or("Wasm memory address overflow")?;
                    if end > mem.byte_len() {
                        return Err(String::from("Wasm trap: out of bounds atomic notify"));
                    }
                    let woken = mem
                        .shared_block()
                        .map_or(0, |b| b.waiters.notify(addr, count));
                    stack.push(WasmVal::I32(woken as i32));
                }
                Instr::MemoryAtomicWait32(off) => {
                    let timeout = pop_val(&mut stack)?.as_i64()?;
                    let expected = pop_val(&mut stack)?.as_i32()? as u32 as u64;
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*off as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    if !addr.is_multiple_of(4) {
                        return Err(String::from("Wasm trap: unaligned atomic"));
                    }
                    let end = addr.checked_add(4).ok_or("Wasm memory address overflow")?;
                    if end > mem.byte_len() {
                        return Err(String::from("Wasm trap: out of bounds atomic wait"));
                    }
                    let Some(block) = mem.shared_block() else {
                        return Err(String::from("Wasm trap: atomic wait on non-shared memory"));
                    };
                    if !can_block {
                        return Err(String::from("Wasm trap: cannot block on main thread"));
                    }
                    let res = block.wait_blocking(addr, 4, expected, timeout, &interrupted)?;
                    stack.push(WasmVal::I32(res));
                }
                Instr::MemoryAtomicWait64(off) => {
                    let timeout = pop_val(&mut stack)?.as_i64()?;
                    let expected = pop_val(&mut stack)?.as_i64()? as u64;
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*off as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    if !addr.is_multiple_of(8) {
                        return Err(String::from("Wasm trap: unaligned atomic"));
                    }
                    let end = addr.checked_add(8).ok_or("Wasm memory address overflow")?;
                    if end > mem.byte_len() {
                        return Err(String::from("Wasm trap: out of bounds atomic wait"));
                    }
                    let Some(block) = mem.shared_block() else {
                        return Err(String::from("Wasm trap: atomic wait on non-shared memory"));
                    };
                    if !can_block {
                        return Err(String::from("Wasm trap: cannot block on main thread"));
                    }
                    let res = block.wait_blocking(addr, 8, expected, timeout, &interrupted)?;
                    stack.push(WasmVal::I32(res));
                }
                Instr::AtomicLoad { width, i64, offset } => {
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*offset as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    let val = mem.atomic_load(addr, *width as usize)?;
                    stack.push(if *i64 {
                        WasmVal::I64(val as i64)
                    } else {
                        WasmVal::I32(val as i32)
                    });
                }
                Instr::AtomicStore { width, i64, offset } => {
                    let val = if *i64 {
                        pop_val(&mut stack)?.as_i64()? as u64
                    } else {
                        pop_val(&mut stack)?.as_i32()? as u32 as u64
                    };
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*offset as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    let mask = u64::MAX >> ((8 - *width as usize) * 8);
                    mem.atomic_update(addr, *width as usize, |_| val & mask)?;
                }
                Instr::AtomicRmw { op, width, i64, offset } => {
                    let rhs = if *i64 {
                        pop_val(&mut stack)?.as_i64()? as u64
                    } else {
                        pop_val(&mut stack)?.as_i32()? as u32 as u64
                    };
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*offset as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    let w = *width as usize;
                    let mask = u64::MAX >> ((8 - w) * 8);
                    let rhs_m = rhs & mask;
                    let old = mem.atomic_update(addr, w, |cur| {
                        let next = match op {
                            AtomicRmwOp::Add => cur.wrapping_add(rhs_m),
                            AtomicRmwOp::Sub => cur.wrapping_sub(rhs_m),
                            AtomicRmwOp::And => cur & rhs_m,
                            AtomicRmwOp::Or => cur | rhs_m,
                            AtomicRmwOp::Xor => cur ^ rhs_m,
                            AtomicRmwOp::Xchg => rhs_m,
                        };
                        next & mask
                    })?;
                    stack.push(if *i64 {
                        WasmVal::I64(old as i64)
                    } else {
                        WasmVal::I32(old as i32)
                    });
                }
                Instr::AtomicCmpxchg { width, i64, offset } => {
                    let replacement = if *i64 {
                        pop_val(&mut stack)?.as_i64()? as u64
                    } else {
                        pop_val(&mut stack)?.as_i32()? as u32 as u64
                    };
                    let expected = if *i64 {
                        pop_val(&mut stack)?.as_i64()? as u64
                    } else {
                        pop_val(&mut stack)?.as_i32()? as u32 as u64
                    };
                    let base = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let addr = base
                        .checked_add(*offset as usize)
                        .ok_or("Wasm memory address overflow")?;
                    let mem = self.memories.first().ok_or("No Wasm memory defined")?;
                    let w = *width as usize;
                    let mask = u64::MAX >> ((8 - w) * 8);
                    let exp_m = expected & mask;
                    let rep_m = replacement & mask;
                    let old = mem.atomic_update(addr, w, |cur| {
                        if cur == exp_m { rep_m } else { cur }
                    })?;
                    stack.push(if *i64 {
                        WasmVal::I64(old as i64)
                    } else {
                        WasmVal::I32(old as i32)
                    });
                }
                Instr::DataDrop(didx) => {
                    self.dropped_datas.borrow_mut()[*didx as usize] = true;
                }

                Instr::I32Const(v) => stack.push(WasmVal::I32(*v)),
                Instr::I64Const(v) => stack.push(WasmVal::I64(*v)),
                Instr::F32Const(v) => stack.push(WasmVal::F32(*v)),
                Instr::F64Const(v) => stack.push(WasmVal::F64(*v)),

                // i32 ALU
                Instr::I32Eqz => {
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::I32(i32::from(a == 0)));
                }
                Instr::I32Eq => bin_i32(&mut stack, |a, b| i32::from(a == b))?,
                Instr::I32Ne => bin_i32(&mut stack, |a, b| i32::from(a != b))?,
                Instr::I32LtS => bin_i32(&mut stack, |a, b| i32::from(a < b))?,
                Instr::I32LtU => bin_i32(&mut stack, |a, b| i32::from((a as u32) < (b as u32)))?,
                Instr::I32GtS => bin_i32(&mut stack, |a, b| i32::from(a > b))?,
                Instr::I32GtU => bin_i32(&mut stack, |a, b| i32::from((a as u32) > (b as u32)))?,
                Instr::I32LeS => bin_i32(&mut stack, |a, b| i32::from(a <= b))?,
                Instr::I32LeU => bin_i32(&mut stack, |a, b| i32::from((a as u32) <= (b as u32)))?,
                Instr::I32GeS => bin_i32(&mut stack, |a, b| i32::from(a >= b))?,
                Instr::I32GeU => bin_i32(&mut stack, |a, b| i32::from((a as u32) >= (b as u32)))?,
                Instr::I32Clz => un_i32(&mut stack, |a| a.leading_zeros() as i32)?,
                Instr::I32Ctz => un_i32(&mut stack, |a| a.trailing_zeros() as i32)?,
                Instr::I32Popcnt => un_i32(&mut stack, |a| a.count_ones() as i32)?,
                Instr::I32Add => bin_i32(&mut stack, i32::wrapping_add)?,
                Instr::I32Sub => bin_i32(&mut stack, i32::wrapping_sub)?,
                Instr::I32Mul => bin_i32(&mut stack, i32::wrapping_mul)?,
                Instr::I32DivS => {
                    let b = pop_val(&mut stack)?.as_i32()?;
                    let a = pop_val(&mut stack)?.as_i32()?;
                    if b == 0 || (a == i32::MIN && b == -1) {
                        return Err(String::from("Wasm trap: integer divide error"));
                    }
                    stack.push(WasmVal::I32(a / b));
                }
                Instr::I32DivU => {
                    let b = pop_val(&mut stack)?.as_i32()? as u32;
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    if b == 0 {
                        return Err(String::from("Wasm trap: integer divide by zero"));
                    }
                    stack.push(WasmVal::I32((a / b) as i32));
                }
                Instr::I32RemS => {
                    let b = pop_val(&mut stack)?.as_i32()?;
                    let a = pop_val(&mut stack)?.as_i32()?;
                    if b == 0 {
                        return Err(String::from("Wasm trap: integer remainder by zero"));
                    }
                    stack.push(WasmVal::I32(a.wrapping_rem(b)));
                }
                Instr::I32RemU => {
                    let b = pop_val(&mut stack)?.as_i32()? as u32;
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    if b == 0 {
                        return Err(String::from("Wasm trap: integer remainder by zero"));
                    }
                    stack.push(WasmVal::I32((a % b) as i32));
                }
                Instr::I32And => bin_i32(&mut stack, |a, b| a & b)?,
                Instr::I32Or => bin_i32(&mut stack, |a, b| a | b)?,
                Instr::I32Xor => bin_i32(&mut stack, |a, b| a ^ b)?,
                Instr::I32Shl => bin_i32(&mut stack, |a, b| a.wrapping_shl(b as u32))?,
                Instr::I32ShrS => bin_i32(&mut stack, |a, b| a.wrapping_shr(b as u32))?,
                Instr::I32ShrU => bin_i32(&mut stack, |a, b| {
                    ((a as u32).wrapping_shr(b as u32)) as i32
                })?,
                Instr::I32Rotl => bin_i32(&mut stack, |a, b| a.rotate_left(b as u32))?,
                Instr::I32Rotr => bin_i32(&mut stack, |a, b| a.rotate_right(b as u32))?,
                Instr::I32Extend8S => un_i32(&mut stack, |a| (a as i8) as i32)?,
                Instr::I32Extend16S => un_i32(&mut stack, |a| (a as i16) as i32)?,

                // i64 ALU
                Instr::I64Eqz => {
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(WasmVal::I32(i32::from(a == 0)));
                }
                Instr::I64Eq => cmp_i64(&mut stack, |a, b| a == b)?,
                Instr::I64Ne => cmp_i64(&mut stack, |a, b| a != b)?,
                Instr::I64LtS => cmp_i64(&mut stack, |a, b| a < b)?,
                Instr::I64LtU => cmp_i64(&mut stack, |a, b| (a as u64) < (b as u64))?,
                Instr::I64GtS => cmp_i64(&mut stack, |a, b| a > b)?,
                Instr::I64GtU => cmp_i64(&mut stack, |a, b| (a as u64) > (b as u64))?,
                Instr::I64LeS => cmp_i64(&mut stack, |a, b| a <= b)?,
                Instr::I64LeU => cmp_i64(&mut stack, |a, b| (a as u64) <= (b as u64))?,
                Instr::I64GeS => cmp_i64(&mut stack, |a, b| a >= b)?,
                Instr::I64GeU => cmp_i64(&mut stack, |a, b| (a as u64) >= (b as u64))?,
                Instr::I64Clz => un_i64(&mut stack, |a| a.leading_zeros() as i64)?,
                Instr::I64Ctz => un_i64(&mut stack, |a| a.trailing_zeros() as i64)?,
                Instr::I64Popcnt => un_i64(&mut stack, |a| a.count_ones() as i64)?,
                Instr::I64Add => bin_i64(&mut stack, i64::wrapping_add)?,
                Instr::I64Sub => bin_i64(&mut stack, i64::wrapping_sub)?,
                Instr::I64Mul => bin_i64(&mut stack, i64::wrapping_mul)?,
                Instr::I64DivS => {
                    let b = pop_val(&mut stack)?.as_i64()?;
                    let a = pop_val(&mut stack)?.as_i64()?;
                    if b == 0 || (a == i64::MIN && b == -1) {
                        return Err(String::from("Wasm trap: i64 divide error"));
                    }
                    stack.push(WasmVal::I64(a / b));
                }
                Instr::I64DivU => {
                    let b = pop_val(&mut stack)?.as_i64()? as u64;
                    let a = pop_val(&mut stack)?.as_i64()? as u64;
                    if b == 0 {
                        return Err(String::from("Wasm trap: i64 divide by zero"));
                    }
                    stack.push(WasmVal::I64((a / b) as i64));
                }
                Instr::I64RemS => {
                    let b = pop_val(&mut stack)?.as_i64()?;
                    let a = pop_val(&mut stack)?.as_i64()?;
                    if b == 0 {
                        return Err(String::from("Wasm trap: i64 rem by zero"));
                    }
                    stack.push(WasmVal::I64(a.wrapping_rem(b)));
                }
                Instr::I64RemU => {
                    let b = pop_val(&mut stack)?.as_i64()? as u64;
                    let a = pop_val(&mut stack)?.as_i64()? as u64;
                    if b == 0 {
                        return Err(String::from("Wasm trap: i64 rem by zero"));
                    }
                    stack.push(WasmVal::I64((a % b) as i64));
                }
                Instr::I64And => bin_i64(&mut stack, |a, b| a & b)?,
                Instr::I64Or => bin_i64(&mut stack, |a, b| a | b)?,
                Instr::I64Xor => bin_i64(&mut stack, |a, b| a ^ b)?,
                Instr::I64Shl => bin_i64(&mut stack, |a, b| a.wrapping_shl(b as u32))?,
                Instr::I64ShrS => bin_i64(&mut stack, |a, b| a.wrapping_shr(b as u32))?,
                Instr::I64ShrU => bin_i64(&mut stack, |a, b| {
                    ((a as u64).wrapping_shr(b as u32)) as i64
                })?,
                Instr::I64Rotl => bin_i64(&mut stack, |a, b| a.rotate_left(b as u32))?,
                Instr::I64Rotr => bin_i64(&mut stack, |a, b| a.rotate_right(b as u32))?,
                Instr::I64Extend8S => un_i64(&mut stack, |a| (a as i8) as i64)?,
                Instr::I64Extend16S => un_i64(&mut stack, |a| (a as i16) as i64)?,
                Instr::I64Extend32S => un_i64(&mut stack, |a| (a as i32) as i64)?,

                // f32 FPU
                Instr::F32Eq => cmp_f32(&mut stack, |a, b| a == b)?,
                Instr::F32Ne => cmp_f32(&mut stack, |a, b| a != b)?,
                Instr::F32Lt => cmp_f32(&mut stack, |a, b| a < b)?,
                Instr::F32Gt => cmp_f32(&mut stack, |a, b| a > b)?,
                Instr::F32Le => cmp_f32(&mut stack, |a, b| a <= b)?,
                Instr::F32Ge => cmp_f32(&mut stack, |a, b| a >= b)?,
                Instr::F32Abs => un_f32(&mut stack, f32::abs)?,
                Instr::F32Neg => un_f32(&mut stack, |a| -a)?,
                Instr::F32Ceil => un_f32(&mut stack, f32::ceil)?,
                Instr::F32Floor => un_f32(&mut stack, f32::floor)?,
                Instr::F32Trunc => un_f32(&mut stack, f32::trunc)?,
                Instr::F32Nearest => un_f32(&mut stack, f32::round_ties_even)?,
                Instr::F32Sqrt => un_f32(&mut stack, f32::sqrt)?,
                Instr::F32Add => bin_f32(&mut stack, |a, b| a + b)?,
                Instr::F32Sub => bin_f32(&mut stack, |a, b| a - b)?,
                Instr::F32Mul => bin_f32(&mut stack, |a, b| a * b)?,
                Instr::F32Div => bin_f32(&mut stack, |a, b| a / b)?,
                Instr::F32Min => bin_f32(&mut stack, wasm_min_f32)?,
                Instr::F32Max => bin_f32(&mut stack, wasm_max_f32)?,
                Instr::F32Copysign => bin_f32(&mut stack, f32::copysign)?,

                // f64 FPU
                Instr::F64Eq => cmp_f64(&mut stack, |a, b| a == b)?,
                Instr::F64Ne => cmp_f64(&mut stack, |a, b| a != b)?,
                Instr::F64Lt => cmp_f64(&mut stack, |a, b| a < b)?,
                Instr::F64Gt => cmp_f64(&mut stack, |a, b| a > b)?,
                Instr::F64Le => cmp_f64(&mut stack, |a, b| a <= b)?,
                Instr::F64Ge => cmp_f64(&mut stack, |a, b| a >= b)?,
                Instr::F64Abs => un_f64(&mut stack, f64::abs)?,
                Instr::F64Neg => un_f64(&mut stack, |a| -a)?,
                Instr::F64Ceil => un_f64(&mut stack, f64::ceil)?,
                Instr::F64Floor => un_f64(&mut stack, f64::floor)?,
                Instr::F64Trunc => un_f64(&mut stack, f64::trunc)?,
                Instr::F64Nearest => un_f64(&mut stack, f64::round_ties_even)?,
                Instr::F64Sqrt => un_f64(&mut stack, f64::sqrt)?,
                Instr::F64Add => bin_f64(&mut stack, |a, b| a + b)?,
                Instr::F64Sub => bin_f64(&mut stack, |a, b| a - b)?,
                Instr::F64Mul => bin_f64(&mut stack, |a, b| a * b)?,
                Instr::F64Div => bin_f64(&mut stack, |a, b| a / b)?,
                Instr::F64Min => bin_f64(&mut stack, wasm_min_f64)?,
                Instr::F64Max => bin_f64(&mut stack, wasm_max_f64)?,
                Instr::F64Copysign => bin_f64(&mut stack, f64::copysign)?,

                // Conversions
                Instr::I32WrapI64 => {
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(WasmVal::I32(a as i32));
                }
                Instr::I32TruncF32S | Instr::I32TruncSatF32S => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    if matches!(ins, Instr::I32TruncF32S)
                        && !(-2147483648.0..2147483648.0).contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I32(a as i32));
                }
                Instr::I32TruncF32U | Instr::I32TruncSatF32U => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    if matches!(ins, Instr::I32TruncF32U)
                        && !(0.0..4294967296.0).contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I32((a as u32) as i32));
                }
                Instr::I32TruncF64S | Instr::I32TruncSatF64S => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I32TruncF64S)
                        && !(-2147483648.0..2147483648.0).contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I32(a as i32));
                }
                Instr::I32TruncF64U | Instr::I32TruncSatF64U => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I32TruncF64U)
                        && !(0.0..4294967296.0).contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I32((a as u32) as i32));
                }
                Instr::I64ExtendI32S => {
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::I64(a as i64));
                }
                Instr::I64ExtendI32U => {
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    stack.push(WasmVal::I64(a as i64));
                }
                Instr::I64TruncF32S | Instr::I64TruncSatF32S => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    if matches!(ins, Instr::I64TruncF32S)
                        && !(-9223372036854775808.0..9223372036854775808.0)
                            .contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I64(a as i64));
                }
                Instr::I64TruncF32U | Instr::I64TruncSatF32U => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    if matches!(ins, Instr::I64TruncF32U)
                        && !(0.0..18446744073709551616.0).contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I64((a as u64) as i64));
                }
                Instr::I64TruncF64S | Instr::I64TruncSatF64S => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I64TruncF64S)
                        && !(-9223372036854775808.0..9223372036854775808.0)
                            .contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I64(a as i64));
                }
                Instr::I64TruncF64U | Instr::I64TruncSatF64U => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I64TruncF64U)
                        && !(0.0..18446744073709551616.0).contains(&f64::from(a).trunc())
                    {
                        return Err("Wasm trap: invalid conversion to integer".into());
                    }
                    stack.push(WasmVal::I64((a as u64) as i64));
                }
                Instr::F32ConvertI32S => {
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::F32(a as f32));
                }
                Instr::F32ConvertI32U => {
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    stack.push(WasmVal::F32(a as f32));
                }
                Instr::F32ConvertI64S => {
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(WasmVal::F32(a as f32));
                }
                Instr::F32ConvertI64U => {
                    let a = pop_val(&mut stack)?.as_i64()? as u64;
                    stack.push(WasmVal::F32(a as f32));
                }
                Instr::F32DemoteF64 => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    stack.push(WasmVal::F32(a as f32));
                }
                Instr::F64ConvertI32S => {
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::F64(a as f64));
                }
                Instr::F64ConvertI32U => {
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    stack.push(WasmVal::F64(a as f64));
                }
                Instr::F64ConvertI64S => {
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(WasmVal::F64(a as f64));
                }
                Instr::F64ConvertI64U => {
                    let a = pop_val(&mut stack)?.as_i64()? as u64;
                    stack.push(WasmVal::F64(a as f64));
                }
                Instr::F64PromoteF32 => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    stack.push(WasmVal::F64(a as f64));
                }
                Instr::I32ReinterpretF32 => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    stack.push(WasmVal::I32(a.to_bits() as i32));
                }
                Instr::I64ReinterpretF64 => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    stack.push(WasmVal::I64(a.to_bits() as i64));
                }
                Instr::F32ReinterpretI32 => {
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::F32(f32::from_bits(a as u32)));
                }
                Instr::F64ReinterpretI64 => {
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(WasmVal::F64(f64::from_bits(a as u64)));
                }

                Instr::RefNull(_) => stack.push(WasmVal::Ref(None)),
                Instr::RefIsNull => {
                    let is_null = matches!(pop_val(&mut stack)?, WasmVal::Ref(None));
                    stack.push(WasmVal::I32(i32::from(is_null)));
                }
                Instr::RefFunc(fidx) => {
                    stack.push(WasmVal::Ref(Some(address(&self.references, *fidx)?)))
                }
            }
        }
    }

    #[inline]
    fn mem_read(
        &self,
        stack: &mut Vec<WasmVal>,
        offset: u32,
        len: usize,
    ) -> Result<[u8; 8], String> {
        let base = pop_val(stack)?.as_i32()? as u32 as usize;
        let addr = base
            .checked_add(offset as usize)
            .ok_or("Wasm memory address overflow")?;
        let mem = self.memories.first().ok_or("No Wasm memory defined")?;
        let mut out = [0u8; 8];
        mem.read_bytes(addr, &mut out[..len])?;
        Ok(out)
    }

    #[inline]
    fn mem_write(&self, stack: &mut Vec<WasmVal>, offset: u32, src: &[u8]) -> Result<(), String> {
        let base = pop_val(stack)?.as_i32()? as u32 as usize;
        let addr = base
            .checked_add(offset as usize)
            .ok_or("Wasm memory address overflow")?;
        let mem = self.memories.first().ok_or("No Wasm memory defined")?;
        mem.write_bytes(addr, src)
    }
}

#[inline]
fn pop_val(stack: &mut Vec<WasmVal>) -> Result<WasmVal, String> {
    stack
        .pop()
        .ok_or_else(|| String::from("WebAssembly operand stack underflow"))
}

fn branch_to(
    stack: &mut Vec<WasmVal>,
    labels: &mut Vec<LabelFrame>,
    depth: usize,
) -> Result<usize, String> {
    if depth >= labels.len() {
        return Err(String::from("Invalid WebAssembly branch depth"));
    }
    let target_label_idx = labels.len() - 1 - depth;
    let frame = labels[target_label_idx];
    // Per Wasm spec, branching to a `loop` jumps back to its start and KEEPS the loop label active;
    // branching to a `block`/`if` exits it and POPS its label.
    if frame.is_loop {
        labels.truncate(target_label_idx + 1);
    } else {
        labels.truncate(target_label_idx);
    }

    if stack.len() < frame.stack_height + frame.branch_arity {
        return Err(String::from("WebAssembly stack underflow on branch"));
    }
    let src = stack.len() - frame.branch_arity;
    stack.copy_within(src.., frame.stack_height);
    stack.truncate(frame.stack_height + frame.branch_arity);
    Ok(frame.target_pc)
}

fn address(refs: &Option<HashMap<u32, u32>>, f: u32) -> Result<u32, String> {
    match refs {
        Some(map) => map
            .get(&f)
            .copied()
            .ok_or_else(|| "Missing function reference".to_owned()),
        None => Ok(f),
    }
}

fn eval_const_expr(
    expr: &[Instr],
    globals: &[WasmGlobal],
    refs: &Option<HashMap<u32, u32>>,
) -> Result<WasmVal, String> {
    let mut stack = Vec::new();
    for ins in expr {
        match ins {
            Instr::I32Const(v) => stack.push(WasmVal::I32(*v)),
            Instr::I64Const(v) => stack.push(WasmVal::I64(*v)),
            Instr::F32Const(v) => stack.push(WasmVal::F32(*v)),
            Instr::F64Const(v) => stack.push(WasmVal::F64(*v)),
            Instr::GlobalGet(idx) => {
                let g = globals
                    .get(*idx as usize)
                    .ok_or("Invalid global in const expr")?;
                stack.push(*g.value.borrow());
            }
            Instr::I64Add => bin_i64(&mut stack, i64::wrapping_add)?,
            Instr::I64Sub => bin_i64(&mut stack, i64::wrapping_sub)?,
            Instr::I64Mul => bin_i64(&mut stack, i64::wrapping_mul)?,
            Instr::I32Add => bin_i32(&mut stack, i32::wrapping_add)?,
            Instr::I32Sub => bin_i32(&mut stack, i32::wrapping_sub)?,
            Instr::I32Mul => bin_i32(&mut stack, i32::wrapping_mul)?,
            Instr::RefNull(_) => stack.push(WasmVal::Ref(None)),
            Instr::RefFunc(idx) => stack.push(WasmVal::Ref(Some(address(refs, *idx)?))),
            Instr::End => break,
            _ => {
                return Err(format!(
                    "Unsupported instruction in Wasm const expr: {ins:?}"
                ));
            }
        }
    }
    stack
        .pop()
        .ok_or_else(|| String::from("Empty Wasm constant expression"))
}

#[inline]
fn un_i32(stack: &mut Vec<WasmVal>, f: impl FnOnce(i32) -> i32) -> Result<(), String> {
    let a = pop_val(stack)?.as_i32()?;
    stack.push(WasmVal::I32(f(a)));
    Ok(())
}

#[inline]
fn bin_i32(stack: &mut Vec<WasmVal>, f: impl FnOnce(i32, i32) -> i32) -> Result<(), String> {
    let b = pop_val(stack)?.as_i32()?;
    let a = pop_val(stack)?.as_i32()?;
    stack.push(WasmVal::I32(f(a, b)));
    Ok(())
}

#[inline]
fn un_i64(stack: &mut Vec<WasmVal>, f: impl FnOnce(i64) -> i64) -> Result<(), String> {
    let a = pop_val(stack)?.as_i64()?;
    stack.push(WasmVal::I64(f(a)));
    Ok(())
}

#[inline]
fn bin_i64(stack: &mut Vec<WasmVal>, f: impl FnOnce(i64, i64) -> i64) -> Result<(), String> {
    let b = pop_val(stack)?.as_i64()?;
    let a = pop_val(stack)?.as_i64()?;
    stack.push(WasmVal::I64(f(a, b)));
    Ok(())
}

#[inline]
fn cmp_i64(stack: &mut Vec<WasmVal>, f: impl FnOnce(i64, i64) -> bool) -> Result<(), String> {
    let b = pop_val(stack)?.as_i64()?;
    let a = pop_val(stack)?.as_i64()?;
    stack.push(WasmVal::I32(i32::from(f(a, b))));
    Ok(())
}

#[inline]
fn un_f32(stack: &mut Vec<WasmVal>, f: impl FnOnce(f32) -> f32) -> Result<(), String> {
    let a = pop_val(stack)?.as_f32()?;
    stack.push(WasmVal::F32(f(a)));
    Ok(())
}

#[inline]
fn bin_f32(stack: &mut Vec<WasmVal>, f: impl FnOnce(f32, f32) -> f32) -> Result<(), String> {
    let b = pop_val(stack)?.as_f32()?;
    let a = pop_val(stack)?.as_f32()?;
    stack.push(WasmVal::F32(f(a, b)));
    Ok(())
}

#[inline]
fn cmp_f32(stack: &mut Vec<WasmVal>, f: impl FnOnce(f32, f32) -> bool) -> Result<(), String> {
    let b = pop_val(stack)?.as_f32()?;
    let a = pop_val(stack)?.as_f32()?;
    stack.push(WasmVal::I32(i32::from(f(a, b))));
    Ok(())
}

#[inline]
fn un_f64(stack: &mut Vec<WasmVal>, f: impl FnOnce(f64) -> f64) -> Result<(), String> {
    let a = pop_val(stack)?.as_f64()?;
    stack.push(WasmVal::F64(f(a)));
    Ok(())
}

#[inline]
fn bin_f64(stack: &mut Vec<WasmVal>, f: impl FnOnce(f64, f64) -> f64) -> Result<(), String> {
    let b = pop_val(stack)?.as_f64()?;
    let a = pop_val(stack)?.as_f64()?;
    stack.push(WasmVal::F64(f(a, b)));
    Ok(())
}

#[inline]
fn cmp_f64(stack: &mut Vec<WasmVal>, f: impl FnOnce(f64, f64) -> bool) -> Result<(), String> {
    let b = pop_val(stack)?.as_f64()?;
    let a = pop_val(stack)?.as_f64()?;
    stack.push(WasmVal::I32(i32::from(f(a, b))));
    Ok(())
}

fn wasm_min_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a.min(b)
    }
}

fn wasm_max_f32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_positive() || b.is_sign_positive()) {
        0.0
    } else {
        a.max(b)
    }
}

fn wasm_min_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a.min(b)
    }
}

fn wasm_max_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_positive() || b.is_sign_positive()) {
        0.0
    } else {
        a.max(b)
    }
}
