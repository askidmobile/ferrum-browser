//! High-speed WebAssembly 1.0 Stack & Structured Control-Flow Execution Virtual Machine.

use crate::types::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub type HostFunc =
    Rc<RefCell<dyn FnMut(&[WasmVal], Option<&WasmMemory>) -> Result<Vec<WasmVal>, String>>>;

#[derive(Default)]
pub struct WasmImports {
    pub funcs: HashMap<(String, String), HostFunc>,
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
        self.funcs
            .insert((module.to_owned(), name.to_owned()), Rc::new(RefCell::new(f)));
    }
}

#[derive(Clone)]
enum RuntimeFunc {
    Host {
        type_idx: u32,
        callback: HostFunc,
    },
    Defined {
        type_idx: u32,
        code_idx: usize,
    },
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

pub struct WasmInstance {
    pub module: Rc<WasmModule>,
    funcs: Vec<RuntimeFunc>,
    pub memories: Vec<WasmMemory>,
    pub tables: Vec<WasmTable>,
    pub globals: Vec<WasmGlobal>,
    pub passive_datas: Vec<Vec<u8>>,
    pub exports: HashMap<String, ExportValue>,
}

impl WasmInstance {
    pub fn instantiate(module: Rc<WasmModule>, imports: WasmImports) -> Result<Self, String> {
        let mut funcs = Vec::new();
        let mut memories = Vec::new();
        let mut tables = Vec::new();
        let mut globals = Vec::new();

        // 1. Link imports
        for imp in &module.imports {
            let key = (imp.module.clone(), imp.name.clone());
            match imp.kind {
                ImportKind::Func(type_idx) => {
                    let cb = imports
                        .funcs
                        .get(&key)
                        .cloned()
                        .ok_or_else(|| format!("Missing Wasm function import {}.{}", imp.module, imp.name))?;
                    funcs.push(RuntimeFunc::Host {
                        type_idx,
                        callback: cb,
                    });
                }
                ImportKind::Memory(lim) => {
                    let mem = match imports.memories.get(&key) {
                        Some(m) => m.clone(),
                        None => WasmMemory::new(lim.min, lim.max)?,
                    };
                    memories.push(mem);
                }
                ImportKind::Table(tt) => {
                    let tbl = match imports.tables.get(&key) {
                        Some(t) => t.clone(),
                        None => WasmTable::new(tt),
                    };
                    tables.push(tbl);
                }
                ImportKind::Global(gt) => {
                    let gl = match imports.globals.get(&key) {
                        Some(g) => g.clone(),
                        None => WasmGlobal {
                            ty: gt,
                            value: Rc::new(RefCell::new(WasmVal::default_for(gt.val_type))),
                        },
                    };
                    globals.push(gl);
                }
            }
        }

        // 2. Module-defined functions, tables, memories, globals
        for (code_idx, &type_idx) in module.func_types.iter().enumerate() {
            funcs.push(RuntimeFunc::Defined { type_idx, code_idx });
        }
        for &tt in &module.tables {
            tables.push(WasmTable::new(tt));
        }
        for &lim in &module.memories {
            memories.push(WasmMemory::new(lim.min, lim.max)?);
        }
        for (gt, init_expr) in &module.globals {
            let val = eval_const_expr(init_expr, &globals)?;
            globals.push(WasmGlobal {
                ty: *gt,
                value: Rc::new(RefCell::new(val)),
            });
        }

        // 3. Active element segments (initialize function tables)
        for seg in &module.elements {
            if let Some((tidx, off_expr)) = &seg.active_table {
                let offset = eval_const_expr(off_expr, &globals)?.as_i32()? as usize;
                let tbl = tables
                    .get(*tidx as usize)
                    .ok_or("Element segment references invalid table")?;
                let mut elems = tbl.elements.borrow_mut();
                if offset + seg.func_indices.len() > elems.len() {
                    return Err(String::from("Element segment out of table bounds"));
                }
                for (i, &fidx) in seg.func_indices.iter().enumerate() {
                    elems[offset + i] = fidx;
                }
            }
        }

        // 4. Active data segments (initialize linear memory)
        let mut passive_datas = Vec::with_capacity(module.datas.len());
        for seg in &module.datas {
            if let Some((midx, off_expr)) = &seg.active_memory {
                let offset = eval_const_expr(off_expr, &globals)?.as_i32()? as usize;
                let mem = memories
                    .get(*midx as usize)
                    .ok_or("Data segment references invalid memory")?;
                let mut buf = mem.data.borrow_mut();
                if offset + seg.bytes.len() > buf.len() {
                    return Err(String::from("Data segment out of linear memory bounds"));
                }
                buf[offset..offset + seg.bytes.len()].copy_from_slice(&seg.bytes);
                passive_datas.push(Vec::new());
            } else {
                passive_datas.push(seg.bytes.clone());
            }
        }

        // 5. Build export table
        let mut exports = HashMap::with_capacity(module.exports.len());
        for exp in &module.exports {
            let val = match exp.kind {
                ExportKind::Func(idx) => ExportValue::Func(idx),
                ExportKind::Table(idx) => {
                    ExportValue::Table(tables.get(idx as usize).ok_or("Invalid exported table")?.clone())
                }
                ExportKind::Memory(idx) => {
                    ExportValue::Memory(memories.get(idx as usize).ok_or("Invalid exported memory")?.clone())
                }
                ExportKind::Global(idx) => {
                    ExportValue::Global(globals.get(idx as usize).ok_or("Invalid exported global")?.clone())
                }
            };
            exports.insert(exp.name.clone(), val);
        }

        let mut inst = Self {
            module: Rc::clone(&module),
            funcs,
            memories,
            tables,
            globals,
            passive_datas,
            exports,
        };

        // 6. Execute optional start function
        if let Some(start_idx) = module.start {
            let mut budget = 2_000_000usize;
            inst.invoke_func(start_idx, &[], &mut budget, 0)?;
        }

        Ok(inst)
    }

    pub fn primary_memory(&self) -> Option<&WasmMemory> {
        self.memories.first()
    }

    pub fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let rf = self.funcs.get(func_idx as usize)?;
        let tidx = match rf {
            RuntimeFunc::Host { type_idx, .. } | RuntimeFunc::Defined { type_idx, .. } => *type_idx,
        };
        self.module.types.get(tidx as usize)
    }

    pub fn call_export(
        &mut self,
        name: &str,
        args: &[WasmVal],
        step_budget: usize,
    ) -> Result<Vec<WasmVal>, String> {
        let Some(&ExportValue::Func(fidx)) = self.exports.get(name) else {
            return Err(format!("WebAssembly export '{name}' is not a function"));
        };
        let mut budget = step_budget;
        self.invoke_func(fidx, args, &mut budget, 0)
    }

    pub fn call_func_by_index(
        &mut self,
        func_idx: u32,
        args: &[WasmVal],
        step_budget: usize,
    ) -> Result<Vec<WasmVal>, String> {
        let mut budget = step_budget;
        self.invoke_func(func_idx, args, &mut budget, 0)
    }

    fn invoke_func(
        &mut self,
        func_idx: u32,
        args: &[WasmVal],
        budget: &mut usize,
        call_depth: usize,
    ) -> Result<Vec<WasmVal>, String> {
        if call_depth > 512 {
            return Err(String::from("WebAssembly call stack overflow"));
        }
        let rf = self
            .funcs
            .get(func_idx as usize)
            .cloned()
            .ok_or_else(|| format!("Invalid Wasm function index {func_idx}"))?;

        match rf {
            RuntimeFunc::Host { callback, .. } => {
                let mem_opt = self.memories.first();
                let res = (callback.borrow_mut())(args, mem_opt)?;
                Ok(res)
            }
            RuntimeFunc::Defined { type_idx, code_idx } => {
                let sig = self
                    .module
                    .types
                    .get(type_idx as usize)
                    .ok_or("Invalid function type index")?
                    .clone();
                let result_arity = sig.results.len();
                let body = &self.module.codes[code_idx];

                let mut locals = Vec::with_capacity(sig.params.len() + body.locals.len());
                for (i, &pty) in sig.params.iter().enumerate() {
                    locals.push(args.get(i).copied().unwrap_or_else(|| WasmVal::default_for(pty)));
                }
                for &lty in &body.locals {
                    locals.push(WasmVal::default_for(lty));
                }

                // Clone Arc/Vec instr reference cheaply via Rc<WasmModule>
                let module_rc = Rc::clone(&self.module);
                let code = &module_rc.codes[code_idx].code;

                let mut stack: Vec<WasmVal> = Vec::with_capacity(32);
                let mut labels: Vec<LabelFrame> = Vec::with_capacity(16);
                labels.push(LabelFrame {
                    stack_height: 0,
                    branch_arity: result_arity,
                    target_pc: code.len(),
                    is_loop: false,
                });

                let mut pc = 0usize;
                while pc < code.len() {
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
                            arity,
                            start_pc,
                            ..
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
                        Instr::Return => break,
                        Instr::Call(callee) => {
                            let c_sig = self
                                .func_type(*callee)
                                .ok_or("Invalid callee signature")?
                                .clone();
                            let n_args = c_sig.params.len();
                            if stack.len() < n_args {
                                return Err(String::from("Wasm stack underflow on call"));
                            }
                            let call_args: Vec<WasmVal> =
                                stack.drain(stack.len() - n_args..).collect();
                            let results =
                                self.invoke_func(*callee, &call_args, budget, call_depth + 1)?;
                            stack.extend(results);
                        }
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
                                elems
                                    .get(elem_idx)
                                    .copied()
                                    .flatten()
                                    .ok_or_else(|| {
                                        format!("Wasm trap: uninitialized table element {elem_idx}")
                                    })?
                            };
                            let actual_sig = self
                                .func_type(callee)
                                .ok_or("Invalid indirect function")?
                                .clone();
                            let expected_sig = &module_rc.types[*exp_tidx as usize];
                            if &actual_sig != expected_sig {
                                return Err(String::from(
                                    "Wasm trap: indirect call signature mismatch",
                                ));
                            }
                            let n_args = actual_sig.params.len();
                            if stack.len() < n_args {
                                return Err(String::from("Wasm stack underflow on call_indirect"));
                            }
                            let call_args: Vec<WasmVal> =
                                stack.drain(stack.len() - n_args..).collect();
                            let results =
                                self.invoke_func(callee, &call_args, budget, call_depth + 1)?;
                            stack.extend(results);
                        }

                        Instr::Drop => {
                            let _ = pop_val(&mut stack)?;
                        }
                        Instr::Select => {
                            let c = pop_val(&mut stack)?.as_i32()?;
                            let v2 = pop_val(&mut stack)?;
                            let v1 = pop_val(&mut stack)?;
                            stack.push(if c != 0 { v1 } else { v2 });
                        }

                        Instr::LocalGet(idx) => {
                            stack.push(*locals.get(*idx as usize).ok_or("Invalid local.get")?);
                        }
                        Instr::LocalSet(idx) => {
                            let v = pop_val(&mut stack)?;
                            *locals.get_mut(*idx as usize).ok_or("Invalid local.set")? = v;
                        }
                        Instr::LocalTee(idx) => {
                            let v = *stack.last().ok_or("Stack underflow on local.tee")?;
                            *locals.get_mut(*idx as usize).ok_or("Invalid local.tee")? = v;
                        }
                        Instr::GlobalGet(idx) => {
                            let g = self.globals.get(*idx as usize).ok_or("Invalid global.get")?;
                            stack.push(*g.value.borrow());
                        }
                        Instr::GlobalSet(idx) => {
                            let v = pop_val(&mut stack)?;
                            let g = self.globals.get(*idx as usize).ok_or("Invalid global.set")?;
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
                            let r = match pop_val(&mut stack)? {
                                WasmVal::Ref(v) => v,
                                _ => None,
                            };
                            let i = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let tbl = self.tables.get(*tidx as usize).ok_or("Invalid table")?;
                            let mut elems = tbl.elements.borrow_mut();
                            *elems.get_mut(i).ok_or("Table set out of bounds")? = r;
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
                                i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64,
                            ));
                        }
                        Instr::I64Load32U(off) => {
                            let b = self.mem_read(&mut stack, *off, 4)?;
                            stack.push(WasmVal::I64(
                                u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64,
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
                            let prev = self
                                .memories
                                .first()
                                .map(|m| m.grow(delta))
                                .unwrap_or(-1);
                            stack.push(WasmVal::I32(prev));
                        }
                        Instr::MemoryCopy => {
                            let n = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let src = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let dst = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let mem = self.memories.first().ok_or("No memory for memory.copy")?;
                            let mut buf = mem.data.borrow_mut();
                            let src_end = src.checked_add(n).ok_or("Wasm trap: memory.copy overflow")?;
                            let dst_end = dst.checked_add(n).ok_or("Wasm trap: memory.copy overflow")?;
                            if src_end > buf.len() || dst_end > buf.len() {
                                return Err(String::from("Wasm trap: memory.copy out of bounds"));
                            }
                            buf.copy_within(src..src_end, dst);
                        }
                        Instr::MemoryFill => {
                            let n = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let val = pop_val(&mut stack)?.as_i32()? as u8;
                            let dst = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let mem = self.memories.first().ok_or("No memory for memory.fill")?;
                            let mut buf = mem.data.borrow_mut();
                            let dst_end = dst.checked_add(n).ok_or("Wasm trap: memory.fill overflow")?;
                            if dst_end > buf.len() {
                                return Err(String::from("Wasm trap: memory.fill out of bounds"));
                            }
                            buf[dst..dst_end].fill(val);
                        }
                        Instr::MemoryInit(didx) => {
                            let n = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let s = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let d = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                            let seg = self
                                .passive_datas
                                .get(*didx as usize)
                                .ok_or("Invalid data segment")?;
                            let mem = self.memories.first().ok_or("No memory")?;
                            let mut buf = mem.data.borrow_mut();
                            let s_end = s.checked_add(n).ok_or("Wasm trap: memory.init overflow")?;
                            let d_end = d.checked_add(n).ok_or("Wasm trap: memory.init overflow")?;
                            if s_end > seg.len() || d_end > buf.len() {
                                return Err(String::from("Wasm trap: memory.init out of bounds"));
                            }
                            buf[d..d_end].copy_from_slice(&seg[s..s_end]);
                        }
                        Instr::DataDrop(didx) => {
                            if let Some(seg) = self.passive_datas.get_mut(*didx as usize) {
                                seg.clear();
                            }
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
                        Instr::I32ShrU => {
                            bin_i32(&mut stack, |a, b| ((a as u32).wrapping_shr(b as u32)) as i32)?
                        }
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
                        Instr::I64ShrU => {
                            bin_i64(&mut stack, |a, b| ((a as u64).wrapping_shr(b as u32)) as i64)?
                        }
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
                            stack.push(WasmVal::I32(a as i32));
                        }
                        Instr::I32TruncF32U | Instr::I32TruncSatF32U => {
                            let a = pop_val(&mut stack)?.as_f32()?;
                            stack.push(WasmVal::I32((a as u32) as i32));
                        }
                        Instr::I32TruncF64S | Instr::I32TruncSatF64S => {
                            let a = pop_val(&mut stack)?.as_f64()?;
                            stack.push(WasmVal::I32(a as i32));
                        }
                        Instr::I32TruncF64U | Instr::I32TruncSatF64U => {
                            let a = pop_val(&mut stack)?.as_f64()?;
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
                            stack.push(WasmVal::I64(a as i64));
                        }
                        Instr::I64TruncF32U | Instr::I64TruncSatF32U => {
                            let a = pop_val(&mut stack)?.as_f32()?;
                            stack.push(WasmVal::I64((a as u64) as i64));
                        }
                        Instr::I64TruncF64S | Instr::I64TruncSatF64S => {
                            let a = pop_val(&mut stack)?.as_f64()?;
                            stack.push(WasmVal::I64(a as i64));
                        }
                        Instr::I64TruncF64U | Instr::I64TruncSatF64U => {
                            let a = pop_val(&mut stack)?.as_f64()?;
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

                        Instr::RefNull => stack.push(WasmVal::Ref(None)),
                        Instr::RefIsNull => {
                            let is_null = matches!(pop_val(&mut stack)?, WasmVal::Ref(None));
                            stack.push(WasmVal::I32(i32::from(is_null)));
                        }
                        Instr::RefFunc(fidx) => stack.push(WasmVal::Ref(Some(*fidx))),
                    }
                }

                if stack.len() < result_arity {
                    return Err(String::from("WebAssembly stack underflow at function return"));
                }
                Ok(stack.drain(stack.len() - result_arity..).collect())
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
        let buf = mem.data.borrow();
        let end = addr
            .checked_add(len)
            .ok_or("Wasm memory address overflow")?;
        if end > buf.len() {
            return Err(format!(
                "Wasm trap: out of bounds memory load at {addr}..{end} (len {})",
                buf.len()
            ));
        }
        let mut out = [0u8; 8];
        out[..len].copy_from_slice(&buf[addr..end]);
        Ok(out)
    }

    #[inline]
    fn mem_write(
        &self,
        stack: &mut Vec<WasmVal>,
        offset: u32,
        src: &[u8],
    ) -> Result<(), String> {
        let base = pop_val(stack)?.as_i32()? as u32 as usize;
        let addr = base
            .checked_add(offset as usize)
            .ok_or("Wasm memory address overflow")?;
        let mem = self.memories.first().ok_or("No Wasm memory defined")?;
        let mut buf = mem.data.borrow_mut();
        let end = addr
            .checked_add(src.len())
            .ok_or("Wasm memory address overflow")?;
        if end > buf.len() {
            return Err(format!(
                "Wasm trap: out of bounds memory store at {addr}..{end} (len {})",
                buf.len()
            ));
        }
        buf[addr..end].copy_from_slice(src);
        Ok(())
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
    let kept: Vec<WasmVal> = stack
        .drain(stack.len() - frame.branch_arity..)
        .collect();
    stack.truncate(frame.stack_height);
    stack.extend(kept);
    Ok(frame.target_pc)
}

fn eval_const_expr(expr: &[Instr], globals: &[WasmGlobal]) -> Result<WasmVal, String> {
    let mut stack = Vec::new();
    for ins in expr {
        match ins {
            Instr::I32Const(v) => stack.push(WasmVal::I32(*v)),
            Instr::I64Const(v) => stack.push(WasmVal::I64(*v)),
            Instr::F32Const(v) => stack.push(WasmVal::F32(*v)),
            Instr::F64Const(v) => stack.push(WasmVal::F64(*v)),
            Instr::GlobalGet(idx) => {
                let g = globals.get(*idx as usize).ok_or("Invalid global in const expr")?;
                stack.push(*g.value.borrow());
            }
            Instr::I32Add => bin_i32(&mut stack, i32::wrapping_add)?,
            Instr::I32Sub => bin_i32(&mut stack, i32::wrapping_sub)?,
            Instr::I32Mul => bin_i32(&mut stack, i32::wrapping_mul)?,
            Instr::RefNull => stack.push(WasmVal::Ref(None)),
            Instr::RefFunc(idx) => stack.push(WasmVal::Ref(Some(*idx))),
            Instr::End => break,
            _ => return Err(format!("Unsupported instruction in Wasm const expr: {ins:?}")),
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
