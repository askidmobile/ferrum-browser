//! Structured stack interpreter with bounded explicit call frames,
//! constant-stack tail calls, multi-memory, memory64, exception handling,
//! GC objects (`struct`/`array`/`i31`), typed function references, and SIMD.

use crate::types::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_INSTANCE_OWNER_ID: AtomicU64 = AtomicU64::new(1);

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
    pub tags: HashMap<(String, String), Rc<WasmTag>>,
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
    Tag(Rc<WasmTag>),
}

#[derive(Clone, Copy)]
struct LabelFrame {
    stack_height: usize,
    branch_arity: usize,
    target_pc: usize,
    is_loop: bool,
}

enum HandlerKind {
    TryTable {
        clauses: Vec<CatchClause>,
        outer_label_len: usize,
    },
    LegacyTry {
        catches: Vec<LegacyCatch>,
        delegate_depth: Option<u32>,
        label_height: usize,
        stack_height: usize,
    },
    LegacyCatch {
        exn: Rc<WasmException>,
        label_idx: usize,
    },
}

struct HandlerFrame {
    call_depth: usize,
    kind: HandlerKind,
}

impl HandlerFrame {
    fn label_anchor(&self) -> usize {
        match &self.kind {
            HandlerKind::TryTable { outer_label_len, .. } => *outer_label_len,
            HandlerKind::LegacyTry { label_height, .. } => *label_height,
            HandlerKind::LegacyCatch { label_idx, .. } => *label_idx,
        }
    }
}

struct CallFrame {
    pc: usize,
    code_idx: usize,
    local: usize,
    label: usize,
    handler: usize,
    base: usize,
    results: usize,
}

fn check_limits(expected: Limits, min: u64, max: Option<u64>) -> Result<(), String> {
    if min < expected.min
        || expected
            .max
            .is_some_and(|n| max.is_none_or(|actual| actual > n))
    {
        return Err("WebAssembly import limits are incompatible".into());
    }
    Ok(())
}

fn compatible_val(ty: ValType, v: &WasmVal, type_defs: &[SubType]) -> bool {
    match (ty, v) {
        (ValType::I32, WasmVal::I32(_))
        | (ValType::I64, WasmVal::I64(_))
        | (ValType::F32, WasmVal::F32(_))
        | (ValType::F64, WasmVal::F64(_))
        | (ValType::V128, WasmVal::V128(_)) => true,
        (t, WasmVal::Ref(r)) if t.is_ref() => r.is_some() || t.as_ref_type().is_some_and(|(_, n)| n),
        (t, WasmVal::I31(_)) => {
            t.as_ref_type()
                .is_some_and(|(ht, _)| is_heap_subtype(HeapType::I31, ht, type_defs))
        }
        (t, WasmVal::GcRef(r)) if t.is_ref() => r.is_some() || t.as_ref_type().is_some_and(|(_, n)| n),
        (t, WasmVal::ExnRef(r)) if t.is_ref() => r.is_some() || t.as_ref_type().is_some_and(|(_, n)| n),
        _ => false,
    }
}

fn compatible(types: &[ValType], vals: &[WasmVal], type_defs: &[SubType]) -> bool {
    types.len() == vals.len()
        && types
            .iter()
            .zip(vals)
            .all(|(&ty, v)| compatible_val(ty, v, type_defs))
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

fn pop_mem_index(stack: &mut Vec<WasmVal>, mem: &WasmMemory) -> Result<usize, String> {
    if mem.memory64 {
        usize::try_from(pop_val(stack)?.as_i64()? as u64)
            .map_err(|_| String::from("Wasm memory address overflow"))
    } else {
        Ok(pop_val(stack)?.as_i32()? as u32 as usize)
    }
}

fn pack_val(storage: StorageType, v: WasmVal) -> Result<WasmVal, String> {
    match storage {
        StorageType::I8 => Ok(WasmVal::I32((v.as_i32()? as u8) as i32)),
        StorageType::I16 => Ok(WasmVal::I32((v.as_i32()? as u16) as i32)),
        StorageType::Val(_) => Ok(v),
    }
}

fn read_data_elem(storage: StorageType, bytes: &[u8]) -> Result<WasmVal, String> {
    Ok(match storage {
        StorageType::I8 => WasmVal::I32(bytes[0] as i32),
        StorageType::I16 => WasmVal::I32(u16::from_le_bytes([bytes[0], bytes[1]]) as i32),
        StorageType::Val(ValType::I32) => {
            WasmVal::I32(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        StorageType::Val(ValType::F32) => {
            WasmVal::F32(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        StorageType::Val(ValType::I64) => WasmVal::I64(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        StorageType::Val(ValType::F64) => WasmVal::F64(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        StorageType::Val(ValType::V128) => {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(bytes);
            WasmVal::V128(u128::from_le_bytes(arr))
        }
        StorageType::Val(_) => return Err("Unsupported element storage type for data init".into()),
    })
}

fn trim_handlers(handlers: &mut Vec<HandlerFrame>, call_depth: usize, label_len: usize) {
    while let Some(top) = handlers.last() {
        if top.call_depth > call_depth
            || (top.call_depth == call_depth && top.label_anchor() >= label_len)
        {
            handlers.pop();
        } else {
            break;
        }
    }
}

pub struct WasmInstance {
    pub module: Rc<WasmModule>,
    funcs: Vec<RuntimeFunc>,
    references: Option<HashMap<u32, u32>>,
    indices: HashMap<u32, u32>,
    foreign_funcs: RefCell<HashMap<u32, (Rc<[SubType]>, u32)>>,
    pub memories: Vec<WasmMemory>,
    pub tables: Vec<WasmTable>,
    pub globals: Vec<WasmGlobal>,
    pub tags: Vec<Rc<WasmTag>>,
    owner_id: u64,
    type_defs_rc: Rc<[SubType]>,
    gc_heap: RefCell<Vec<Rc<GcObject>>>,
    gc_intern: RefCell<HashMap<usize, u32>>,
    exn_heap: RefCell<Vec<Rc<WasmException>>>,
    dropped_datas: RefCell<Vec<bool>>,
    dropped_elements: RefCell<Vec<bool>>,
    evaluated_elements: Vec<Vec<WasmVal>>,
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
        let mut tags = Vec::new();
        let owner_id = NEXT_INSTANCE_OWNER_ID.fetch_add(1, Ordering::Relaxed);
        let type_defs_rc: Rc<[SubType]> = Rc::from(module.type_defs.as_slice());
        let mut gc_heap: Vec<Rc<GcObject>> = Vec::new();
        let mut gc_intern: HashMap<usize, u32> = HashMap::new();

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
                    if lim.memory64 != mem.memory64 {
                        return Err("WebAssembly memory import address type mismatch".into());
                    }
                    check_limits(lim, mem.pages(), mem.max_pages)?;
                    memories.push(mem.clone());
                }
                ImportKind::Table(tt) => {
                    let table = imports.tables.get(&key).ok_or("Missing table import")?;
                    if !table.matches_elem_type_across(tt.elem_type, &module.type_defs) {
                        return Err("Table import element type mismatch".into());
                    }
                    check_limits(
                        tt.limits,
                        table.elements.borrow().len() as u64,
                        table.meta.max.map(u64::from),
                    )?;
                    tables.push(table.clone());
                }
                ImportKind::Global(gt) => {
                    let g = imports.globals.get(&key).ok_or("Missing global import")?;
                    if !g.matches_type_across(gt, &module.type_defs) {
                        return Err("Global import type mismatch".into());
                    }
                    globals.push(g.clone());
                }
                ImportKind::Tag(tidx) => {
                    let tag = imports.tags.get(&key).ok_or("Missing tag import")?;
                    let expected = module
                        .func_sig(tidx)
                        .ok_or("Invalid tag signature index")?;
                    if !tag.matches_sig_across(expected, &module.type_defs) {
                        return Err("Tag import signature mismatch".into());
                    }
                    tags.push(tag.clone());
                }
            }
        }

        // 2. Module-defined functions, tables, memories, tags, globals
        for (code_idx, &type_idx) in module.func_types.iter().enumerate() {
            funcs.push(RuntimeFunc::Defined { type_idx, code_idx });
        }
        let mut total_slots = 0u32;
        for &tt in &module.tables {
            let min = u32::try_from(tt.limits.min)
                .map_err(|_| "WebAssembly instance table limit")?;
            total_slots = total_slots
                .checked_add(min)
                .filter(|n| *n <= MAX_TABLE_SLOTS)
                .ok_or("WebAssembly instance table limit")?;
            tables.push(WasmTable::new_with_types(tt, Rc::clone(&type_defs_rc))?);
        }
        for &lim in &module.memories {
            memories.push(WasmMemory::new_with_limits(lim)?);
        }
        for &tidx in &module.tags {
            let sig = module
                .func_sig(tidx)
                .ok_or("Invalid tag type index")?
                .clone();
            tags.push(Rc::new(WasmTag::new_with_types(
                sig,
                Rc::clone(&type_defs_rc),
            )));
        }
        for (gt, init_expr) in &module.globals {
            let val = eval_const_expr(
                &module,
                &type_defs_rc,
                owner_id,
                init_expr,
                &globals,
                &references,
                &mut gc_heap,
                &mut gc_intern,
            )?;
            let fv = pack_field_val_init_opt(owner_id, val, &gc_heap)?;
            globals.push(WasmGlobal::new_with_types(
                *gt,
                val,
                fv,
                Rc::clone(&type_defs_rc),
            ));
        }

        // 3. Active element segments (initialize function tables)
        for seg in &module.elements {
            if let Some((tidx, off_expr)) = &seg.active_table {
                let offset = eval_const_expr(
                    &module,
                    &type_defs_rc,
                    owner_id,
                    off_expr,
                    &globals,
                    &references,
                    &mut gc_heap,
                    &mut gc_intern,
                )?
                .as_i32()? as u32 as usize;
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
                if let Some(exprs) = &seg.exprs {
                    let mut kinds = tbl.kinds.borrow_mut();
                    let mut gc = tbl.gc_entries.borrow_mut();
                    for (i, expr) in exprs.iter().enumerate() {
                        let v = eval_const_expr(
                            &module,
                            &type_defs_rc,
                            owner_id,
                            expr,
                            &globals,
                            &references,
                            &mut gc_heap,
                            &mut gc_intern,
                        )?;
                        let (r, k) = TableRefKind::from_val(v)?;
                        let fv = pack_field_val_init_opt(owner_id, v, &gc_heap)?;
                        elems[offset + i] = r;
                        kinds[offset + i] = k;
                        gc[offset + i] = fv;
                    }
                } else {
                    let mut kinds = tbl.kinds.borrow_mut();
                    let mut gc = tbl.gc_entries.borrow_mut();
                    for (i, &fidx) in seg.func_indices.iter().enumerate() {
                        let r = fidx.map(|f| address(&references, f)).transpose()?;
                        elems[offset + i] = r;
                        kinds[offset + i] = TableRefKind::Ref;
                        gc[offset + i] = r.map(|slot| GcFieldVal::Extern { owner_id, slot });
                    }
                }
            }
        }

        // 4. Active data segments (initialize linear memory)
        let mut dropped_datas = Vec::with_capacity(module.datas.len());
        for seg in &module.datas {
            if let Some((midx, off_expr)) = &seg.active_memory {
                let mem = memories
                    .get(*midx as usize)
                    .ok_or("Data segment references invalid memory")?;
                let off_val = eval_const_expr(
                    &module,
                    &type_defs_rc,
                    owner_id,
                    off_expr,
                    &globals,
                    &references,
                    &mut gc_heap,
                    &mut gc_intern,
                )?;
                let offset = if mem.memory64 {
                    usize::try_from(off_val.as_i64()? as u64)
                        .map_err(|_| String::from("Data segment offset overflow"))?
                } else {
                    off_val.as_i32()? as u32 as usize
                };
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
                ExportKind::Tag(idx) => ExportValue::Tag(
                    tags.get(idx as usize)
                        .ok_or("Invalid exported tag")?
                        .clone(),
                ),
            };
            exports.insert(exp.name.clone(), val);
        }

        let dropped_elements: Vec<bool> = module
            .elements
            .iter()
            .map(|seg| seg.declarative || seg.active_table.is_some())
            .collect();
        let mut evaluated_elements = Vec::with_capacity(module.elements.len());
        for (idx, seg) in module.elements.iter().enumerate() {
            if dropped_elements[idx] {
                evaluated_elements.push(Vec::new());
                continue;
            }
            if let Some(exprs) = &seg.exprs {
                let mut vals = Vec::with_capacity(exprs.len());
                for expr in exprs {
                    vals.push(eval_const_expr(
                        &module,
                        &type_defs_rc,
                        owner_id,
                        expr,
                        &globals,
                        &references,
                        &mut gc_heap,
                        &mut gc_intern,
                    )?);
                }
                evaluated_elements.push(vals);
            } else {
                let mut vals = Vec::with_capacity(seg.func_indices.len());
                for &fidx in &seg.func_indices {
                    let r = fidx.map(|f| address(&references, f)).transpose()?;
                    vals.push(WasmVal::Ref(r));
                }
                evaluated_elements.push(vals);
            }
        }
        let inst = Self {
            module: Rc::clone(&module),
            funcs,
            references,
            indices,
            foreign_funcs: RefCell::new(HashMap::new()),
            memories,
            tables,
            globals,
            tags,
            owner_id,
            type_defs_rc,
            gc_heap: RefCell::new(gc_heap),
            gc_intern: RefCell::new(gc_intern),
            exn_heap: RefCell::new(Vec::new()),
            dropped_datas: RefCell::new(dropped_datas),
            dropped_elements: RefCell::new(dropped_elements),
            evaluated_elements,
            exports,
        };

        Ok(inst)
    }

    pub fn primary_memory(&self) -> Option<&WasmMemory> {
        self.memories.first()
    }

    pub fn func_type_idx(&self, func_idx: u32) -> Option<u32> {
        match self.funcs.get(func_idx as usize)? {
            RuntimeFunc::External { type_idx, .. }
            | RuntimeFunc::Host { type_idx, .. }
            | RuntimeFunc::Defined { type_idx, .. } => Some(*type_idx),
        }
    }

    /// Returns the shared `Rc<GcObject>` handle for `id` so embedders can
    /// preserve JS wrapper identity across instances sharing GC references.
    pub fn gc_rc(&self, id: u32) -> Option<Rc<GcObject>> {
        self.gc_heap.borrow().get(id as usize).cloned()
    }

    pub fn owner_id(&self) -> u64 {
        self.owner_id
    }

    pub fn type_defs_rc(&self) -> Rc<[SubType]> {
        Rc::clone(&self.type_defs_rc)
    }

    pub fn register_foreign_func(&self, addr: u32, type_defs: Rc<[SubType]>, type_idx: u32) {
        self.foreign_funcs
            .borrow_mut()
            .insert(addr, (type_defs, type_idx));
    }

    pub fn copy_func_meta_from(&self, source: &WasmInstance, addr: u32) {
        let meta = source.foreign_funcs.borrow().get(&addr).cloned();
        if let Some(entry) = meta {
            self.foreign_funcs.borrow_mut().insert(addr, entry);
            return;
        }
        let is_own_defined = self
            .resolve_func_idx_for_ref(addr)
            .and_then(|fidx| self.funcs.get(fidx as usize))
            .is_some_and(|f| matches!(f, RuntimeFunc::Defined { .. }));
        if is_own_defined {
            return;
        }
        if let Some(fidx) = source.resolve_func_idx_for_ref(addr)
            && matches!(
                source.funcs.get(fidx as usize),
                Some(RuntimeFunc::Defined { .. })
            )
            && let Some(tidx) = source.func_type_idx(fidx)
        {
            self.foreign_funcs
                .borrow_mut()
                .insert(addr, (source.type_defs_rc(), tidx));
            return;
        }
        if self.resolve_func_idx_for_ref(addr).is_none()
            && let Some(fidx) = source.resolve_func_idx_for_ref(addr)
            && let Some(tidx) = source.func_type_idx(fidx)
        {
            self.foreign_funcs
                .borrow_mut()
                .insert(addr, (source.type_defs_rc(), tidx));
        }
    }

    pub fn unwrap_extern_ref(&self, id: u32) -> Option<Option<u32>> {
        let shared = self.references.is_some();
        match self.gc_heap.borrow().get(id as usize).map(|rc| rc.as_ref())? {
            GcObject::ExternWrap { owner_id, slot } if *owner_id == self.owner_id || shared => {
                Some(*slot)
            }
            _ => None,
        }
    }

    pub fn wrap_extern_ref(&self, ext: Option<u32>) -> Result<WasmVal, String> {
        let id = self.alloc_gc(GcObject::ExternWrap {
            owner_id: self.owner_id,
            slot: ext,
        })?;
        Ok(WasmVal::GcRef(Some(id)))
    }

    pub fn unwrap_extern_of_any(&self, id: u32) -> Option<Result<WasmVal, String>> {
        let fv = match self.gc_heap.borrow().get(id as usize).map(|rc| rc.as_ref())? {
            GcObject::ExternOfAny { val } => val.clone(),
            _ => return None,
        };
        Some(self.unpack_field_val(&fv))
    }

    pub fn wrap_any_as_extern(&self, id: u32) -> Result<WasmVal, String> {
        let rc = self
            .gc_heap
            .borrow()
            .get(id as usize)
            .cloned()
            .ok_or("Invalid WebAssembly GC reference")?;
        let obj = match rc.as_ref() {
            GcObject::ExternOfAny { .. } => return Ok(WasmVal::GcRef(Some(id))),
            GcObject::ExternWrap { owner_id, slot } => {
                if *owner_id == self.owner_id || self.references.is_some() {
                    return Ok(WasmVal::Ref(*slot));
                }
                return Err(String::from(
                    "Foreign externref cannot be unwrapped in another standalone instance",
                ));
            }
            _ => GcObject::ExternOfAny {
                val: GcFieldVal::Gc(rc),
            },
        };
        let wrap_id = self.alloc_gc(obj)?;
        Ok(WasmVal::GcRef(Some(wrap_id)))
    }

    pub fn wrap_i31_as_extern(&self, val: i32) -> Result<WasmVal, String> {
        let wrap_id = self.alloc_gc(GcObject::ExternOfAny {
            val: GcFieldVal::Scalar(WasmVal::I31(val & 0x7FFF_FFFF)),
        })?;
        Ok(WasmVal::GcRef(Some(wrap_id)))
    }

    fn type_matches_across(&self, src_tidx: u32, src_defs: &[SubType], target_tidx: u32) -> bool {
        is_type_subtype_across(src_tidx, src_defs, target_tidx, &self.module.type_defs)
    }

    /// Share a GC object from another instance's heap while preserving its
    /// exact `Rc<GcObject>` identity, dynamic subtype, and nested reference ownership.
    pub fn import_gc_ref(
        &self,
        source: &WasmInstance,
        src_id: u32,
        expected: HeapType,
    ) -> Result<u32, String> {
        let src_rc = source
            .gc_heap
            .borrow()
            .get(src_id as usize)
            .cloned()
            .ok_or("Invalid WebAssembly GC reference")?;
        match src_rc.as_ref() {
            GcObject::Struct {
                type_defs,
                type_idx,
                ..
            } => match expected {
                HeapType::TypeIdx(t) => {
                    if !self.type_matches_across(*type_idx, type_defs, t) {
                        return Err("WebAssembly GC struct type mismatch".into());
                    }
                }
                HeapType::Any | HeapType::Eq | HeapType::Struct => {}
                _ => return Err("WebAssembly GC reference type mismatch".into()),
            },
            GcObject::Array {
                type_defs,
                type_idx,
                ..
            } => match expected {
                HeapType::TypeIdx(t) => {
                    if !self.type_matches_across(*type_idx, type_defs, t) {
                        return Err("WebAssembly GC array type mismatch".into());
                    }
                }
                HeapType::Any | HeapType::Eq | HeapType::Array => {}
                _ => return Err("WebAssembly GC reference type mismatch".into()),
            },
            GcObject::ExternWrap { .. } => {
                if !matches!(expected, HeapType::Any | HeapType::Extern) {
                    return Err("WebAssembly GC reference type mismatch".into());
                }
            }
            GcObject::ExternOfAny { .. } => {
                if !matches!(expected, HeapType::Extern) {
                    return Err("WebAssembly GC reference type mismatch".into());
                }
            }
        }
        self.intern_gc(src_rc)
    }

    pub fn is_func_type(&self, tidx: u32) -> bool {
        self.module.func_sig(tidx).is_some()
    }

    pub fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let tidx = self.func_type_idx(func_idx)?;
        self.module.func_sig(tidx)
    }

    pub fn type_defs(&self) -> &[SubType] {
        &self.module.type_defs
    }

    /// Returns all embedder JS exception handles still retained by live `exn_heap` entries.
    pub fn retained_js_handles(&self) -> Vec<u32> {
        self.exn_heap
            .borrow()
            .iter()
            .filter_map(|e| e.js_handle)
            .collect()
    }

    /// Trace any JS externref handles retained inside this instance's GC or exception heaps
    /// (including nested shared `GcObject` graphs not yet unpacked into this instance).
    pub fn trace_extern_refs(&self, mark: impl FnMut(u32)) {
        self.trace_refs(mark, |_| {});
    }

    pub fn trace_refs(&self, mut mark: impl FnMut(u32), mut mark_js_exn: impl FnMut(u32)) {
        let owner_filter = if self.references.is_some() {
            None
        } else {
            Some(self.owner_id)
        };
        let work: Vec<Rc<GcObject>> = self.gc_heap.borrow().iter().cloned().collect();
        trace_gc_graph(work, owner_filter, &mut mark, &mut mark_js_exn);
        for exn in self.exn_heap.borrow().iter() {
            exn.trace_refs(&mut mark, &mut mark_js_exn);
        }
        let dropped = self.dropped_elements.borrow();
        for (idx, seg) in self.evaluated_elements.iter().enumerate() {
            if dropped.get(idx).copied().unwrap_or(true) {
                continue;
            }
            for v in seg {
                if let WasmVal::Ref(Some(slot)) = *v {
                    mark(slot);
                }
            }
        }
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
        self.call_with_eh(
            func_idx,
            args,
            step_budget,
            can_block,
            interrupted,
            |slot, _exp_tidx, sig, vals| external(slot, sig, vals).map_err(WasmExecError::Trap),
        )
        .map_err(|e| e.to_string())
    }

    fn intern_gc(&self, obj: Rc<GcObject>) -> Result<u32, String> {
        let ptr = Rc::as_ptr(&obj) as usize;
        if let Some(&id) = self.gc_intern.borrow().get(&ptr) {
            return Ok(id);
        }
        let mut heap = self.gc_heap.borrow_mut();
        if heap.len() >= MAX_GC_OBJECTS {
            return Err(String::from("Wasm GC heap limit exceeded"));
        }
        let id = heap.len() as u32;
        heap.push(obj);
        self.gc_intern.borrow_mut().insert(ptr, id);
        Ok(id)
    }

    fn alloc_gc(&self, obj: GcObject) -> Result<u32, String> {
        self.intern_gc(Rc::new(obj))
    }

    fn pack_field_val(&self, val: WasmVal) -> Result<GcFieldVal, String> {
        match val {
            WasmVal::GcRef(Some(cid)) => {
                let rc = self
                    .gc_heap
                    .borrow()
                    .get(cid as usize)
                    .cloned()
                    .ok_or("Invalid WebAssembly GC reference")?;
                Ok(GcFieldVal::Gc(rc))
            }
            WasmVal::Ref(Some(slot)) => Ok(GcFieldVal::Extern {
                owner_id: self.owner_id,
                slot,
            }),
            WasmVal::ExnRef(Some(id)) => {
                let exn = self
                    .exn_heap
                    .borrow()
                    .get(id as usize)
                    .cloned()
                    .ok_or("Invalid WebAssembly exception reference")?;
                Ok(GcFieldVal::LocalExn {
                    owner_id: self.owner_id,
                    id,
                    exn,
                })
            }
            other => Ok(GcFieldVal::Scalar(other)),
        }
    }

    fn pack_field_val_opt(&self, val: WasmVal) -> Result<Option<GcFieldVal>, String> {
        match val {
            WasmVal::GcRef(Some(_)) | WasmVal::Ref(Some(_)) | WasmVal::ExnRef(Some(_)) => {
                Ok(Some(self.pack_field_val(val)?))
            }
            _ => Ok(None),
        }
    }

    pub fn table_get_val(&self, tbl: &WasmTable, idx: usize) -> Result<WasmVal, String> {
        let (raw, kind, entry) = tbl
            .get_field(idx)
            .ok_or("Table access out of bounds")?;
        if let Some(fv) = entry {
            self.unpack_field_val(&fv)
        } else {
            Ok(kind.into_val(raw, tbl.elem_type))
        }
    }

    pub fn table_set_val(&self, tbl: &WasmTable, idx: usize, val: WasmVal) -> Result<(), String> {
        let fv = self.pack_field_val_opt(val)?;
        tbl.set_field(idx, val, fv)
    }

    pub fn table_fill_val(
        &self,
        tbl: &WasmTable,
        range: std::ops::Range<usize>,
        val: WasmVal,
    ) -> Result<(), String> {
        let fv = self.pack_field_val_opt(val)?;
        tbl.fill_field(range, val, fv)
    }

    pub fn table_grow_val(&self, tbl: &WasmTable, delta: u32, val: WasmVal) -> Option<u32> {
        let fv = self.pack_field_val_opt(val).ok()?;
        tbl.grow_field(delta, val, fv)
    }

    pub fn global_get_val(&self, g: &WasmGlobal) -> Result<WasmVal, String> {
        let entry = g.gc_entry.borrow().clone();
        if let Some(fv) = entry {
            self.unpack_field_val(&fv)
        } else {
            Ok(*g.value.borrow())
        }
    }

    pub fn global_set_val(&self, g: &WasmGlobal, val: WasmVal) -> Result<(), String> {
        let fv = self.pack_field_val_opt(val)?;
        *g.value.borrow_mut() = val;
        *g.gc_entry.borrow_mut() = fv;
        Ok(())
    }

    pub fn exn_get_arg_val(&self, exn: &WasmException, idx: usize) -> Result<WasmVal, String> {
        let &fallback = exn
            .payload
            .get(idx)
            .ok_or("Exception argument index out of range")?;
        if let Some(Some(fv)) = exn.gc_payload.get(idx) {
            self.unpack_field_val(fv)
        } else {
            Ok(fallback)
        }
    }

    fn push_exn_payload(
        &self,
        exn: &WasmException,
        stack: &mut Vec<WasmVal>,
    ) -> Result<(), String> {
        for (i, &fallback) in exn.payload.iter().enumerate() {
            let v = if let Some(Some(fv)) = exn.gc_payload.get(i) {
                self.unpack_field_val(fv)?
            } else {
                fallback
            };
            stack.push(v);
        }
        Ok(())
    }

    /// Translate a native `WasmVal` produced by `source` into `self`'s GC/exn
    /// ownership space, preserving exact `Rc<GcObject>` identity and leaving
    /// scalars, `v128`, `i31`, and function/extern slots intact.
    pub fn translate_val_from(
        &self,
        source: &WasmInstance,
        val: WasmVal,
        expected: ValType,
    ) -> Result<WasmVal, String> {
        match val {
            WasmVal::GcRef(Some(id)) => {
                let ht = expected
                    .as_ref_type()
                    .map(|(h, _)| h)
                    .ok_or("WebAssembly GC reference type mismatch")?;
                let local_id = self.import_gc_ref(source, id, ht)?;
                Ok(WasmVal::GcRef(Some(local_id)))
            }
            WasmVal::ExnRef(Some(id)) => {
                let exn = source
                    .exn_heap
                    .borrow()
                    .get(id as usize)
                    .cloned()
                    .ok_or("Invalid WebAssembly exception reference")?;
                let local_id = self.intern_exn(exn)?;
                Ok(WasmVal::ExnRef(Some(local_id)))
            }
            other => Ok(other),
        }
    }

    fn unpack_field_val(&self, fv: &GcFieldVal) -> Result<WasmVal, String> {
        match fv {
            GcFieldVal::Scalar(v) => Ok(*v),
            GcFieldVal::Gc(rc) => Ok(WasmVal::GcRef(Some(self.intern_gc(Rc::clone(rc))?))),
            GcFieldVal::Extern { owner_id, slot } => {
                if *owner_id == self.owner_id || self.references.is_some() {
                    Ok(WasmVal::Ref(Some(*slot)))
                } else {
                    Err(String::from(
                        "Foreign reference cannot be accessed in another standalone instance",
                    ))
                }
            }
            GcFieldVal::LocalExn { owner_id, id, exn } => {
                if *owner_id == self.owner_id {
                    Ok(WasmVal::ExnRef(Some(*id)))
                } else {
                    let local_id = self.intern_exn(Rc::clone(exn))?;
                    Ok(WasmVal::ExnRef(Some(local_id)))
                }
            }
        }
    }

    fn intern_exn(&self, exn: Rc<WasmException>) -> Result<u32, String> {
        if let Some(pos) = self
            .exn_heap
            .borrow()
            .iter()
            .position(|e| Rc::ptr_eq(e, &exn))
        {
            return Ok(pos as u32);
        }
        self.store_exn(exn)
    }

    fn store_exn(&self, exn: Rc<WasmException>) -> Result<u32, String> {
        let mut heap = self.exn_heap.borrow_mut();
        if heap.len() >= MAX_EXN_OBJECTS {
            return Err(String::from("Wasm exception table limit exceeded"));
        }
        let id = heap.len() as u32;
        heap.push(exn);
        Ok(id)
    }

    fn resolve_func_idx_for_ref(&self, addr: u32) -> Option<u32> {
        if self.references.is_none() {
            ((addr as usize) < self.funcs.len()).then_some(addr)
        } else {
            self.indices.get(&addr).copied()
        }
    }

    pub fn matches_heap_type(&self, val: WasmVal, ht: HeapType, nullable: bool) -> bool {
        match val {
            WasmVal::Ref(None) | WasmVal::GcRef(None) | WasmVal::ExnRef(None) => nullable,
            WasmVal::I31(_) => matches!(ht, HeapType::Any | HeapType::Eq | HeapType::I31),
            WasmVal::GcRef(Some(id)) => {
                let heap = self.gc_heap.borrow();
                match heap.get(id as usize).map(|rc| rc.as_ref()) {
                    Some(GcObject::Struct {
                        type_defs,
                        type_idx,
                        ..
                    }) => match ht {
                        HeapType::Any | HeapType::Eq | HeapType::Struct => true,
                        HeapType::TypeIdx(sup) => {
                            self.type_matches_across(*type_idx, type_defs, sup)
                        }
                        _ => false,
                    },
                    Some(GcObject::Array {
                        type_defs,
                        type_idx,
                        ..
                    }) => match ht {
                        HeapType::Any | HeapType::Eq | HeapType::Array => true,
                        HeapType::TypeIdx(sup) => {
                            self.type_matches_across(*type_idx, type_defs, sup)
                        }
                        _ => false,
                    },
                    Some(GcObject::ExternWrap { .. }) => {
                        matches!(ht, HeapType::Any | HeapType::Extern)
                    }
                    Some(GcObject::ExternOfAny { .. }) => matches!(ht, HeapType::Extern),
                    None => false,
                }
            }
            WasmVal::ExnRef(Some(_)) => matches!(ht, HeapType::Exn),
            WasmVal::Ref(Some(addr)) => match ht {
                HeapType::Extern => {
                    self.resolve_func_idx_for_ref(addr).is_none()
                        && !self.foreign_funcs.borrow().contains_key(&addr)
                }
                HeapType::Func => {
                    self.resolve_func_idx_for_ref(addr).is_some()
                        || self.foreign_funcs.borrow().contains_key(&addr)
                }
                HeapType::TypeIdx(sup) => {
                    if let Some((src_defs, src_tidx)) =
                        self.foreign_funcs.borrow().get(&addr).cloned()
                    {
                        return is_type_subtype_across(
                            src_tidx,
                            &src_defs,
                            sup,
                            &self.module.type_defs,
                        );
                    }
                    if let Some(fidx) = self.resolve_func_idx_for_ref(addr) {
                        if let Some(actual_tidx) = self.func_type_idx(fidx) {
                            return is_heap_subtype(
                                HeapType::TypeIdx(actual_tidx),
                                HeapType::TypeIdx(sup),
                                &self.module.type_defs,
                            );
                        }
                    }
                    false
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn unwind_exception(
        &self,
        exn: Rc<WasmException>,
        stack: &mut Vec<WasmVal>,
        locals: &mut Vec<WasmVal>,
        labels: &mut Vec<LabelFrame>,
        calls: &mut Vec<CallFrame>,
        handlers: &mut Vec<HandlerFrame>,
        current: &mut Option<CallFrame>,
        code_pc: &mut usize,
    ) -> Result<(), WasmExecError> {
        let mut skip_in_call: Option<(usize, usize)> = None;
        let mut skip_to_caller: Option<usize> = None;

        while let Some(hf) = handlers.pop() {
            let mut active_depth = calls.len();
            while hf.call_depth < active_depth {
                if let Some(cur) = current.take() {
                    stack.truncate(cur.base);
                    labels.truncate(cur.label);
                    locals.truncate(cur.local);
                }
                let Some(parent) = calls.pop() else {
                    return Err(WasmExecError::Exception(exn));
                };
                *current = Some(parent);
                active_depth = calls.len();
            }
            if let Some(skip_depth) = skip_to_caller {
                if hf.call_depth == skip_depth {
                    continue;
                }
                skip_to_caller = None;
            }
            if let Some((sd, max_label_pos)) = skip_in_call {
                if hf.call_depth == sd && hf.label_anchor() > max_label_pos {
                    continue;
                }
                if hf.call_depth == sd {
                    skip_in_call = None;
                }
            }
            let Some(cur) = current.as_ref() else {
                return Err(WasmExecError::Exception(exn));
            };
            match hf.kind {
                HandlerKind::LegacyCatch { .. } => {
                    // Exceptions thrown inside a catch body are not caught by that same catch.
                }
                HandlerKind::TryTable {
                    clauses,
                    outer_label_len,
                } => {
                    for clause in clauses {
                        let matched = match clause {
                            CatchClause::Catch { tag_idx, label_idx } => {
                                let t = self.tags.get(tag_idx as usize);
                                if !exn.tag.is_js_exception()
                                    && t.is_some_and(|tag| tag.identity == exn.tag.identity)
                                {
                                    Some((label_idx, true, false))
                                } else {
                                    None
                                }
                            }
                            CatchClause::CatchRef { tag_idx, label_idx } => {
                                let t = self.tags.get(tag_idx as usize);
                                if !exn.tag.is_js_exception()
                                    && t.is_some_and(|tag| tag.identity == exn.tag.identity)
                                {
                                    Some((label_idx, true, true))
                                } else {
                                    None
                                }
                            }
                            CatchClause::CatchAll { label_idx } => Some((label_idx, false, false)),
                            CatchClause::CatchAllRef { label_idx } => {
                                Some((label_idx, false, true))
                            }
                        };
                        if let Some((label_idx, push_payload, push_ref)) = matched {
                            let target_idx = outer_label_len
                                .checked_sub(label_idx as usize + 1)
                                .ok_or("Invalid try_table branch label")?;
                            if target_idx < cur.label {
                                return Err(WasmExecError::Trap(
                                    "try_table branch crossed call boundary".into(),
                                ));
                            }
                            let frame = labels[target_idx];
                            if push_payload {
                                self.push_exn_payload(&exn, stack)?;
                            }
                            if push_ref {
                                let exn_id = self.store_exn(exn.clone())?;
                                stack.push(WasmVal::ExnRef(Some(exn_id)));
                            }
                            if frame.is_loop {
                                labels.truncate(target_idx + 1);
                            } else {
                                labels.truncate(target_idx);
                            }
                            if stack.len() < frame.stack_height + frame.branch_arity {
                                return Err(WasmExecError::Trap(
                                    "WebAssembly stack underflow on catch branch".into(),
                                ));
                            }
                            let src = stack.len() - frame.branch_arity;
                            stack.copy_within(src.., frame.stack_height);
                            stack.truncate(frame.stack_height + frame.branch_arity);
                            trim_handlers(handlers, active_depth, labels.len());
                            *code_pc = frame.target_pc;
                            return Ok(());
                        }
                    }
                }
                HandlerKind::LegacyTry {
                    catches,
                    delegate_depth,
                    label_height,
                    stack_height,
                } => {
                    if let Some(d) = delegate_depth {
                        let target_pos = (d as usize)
                            .checked_add(1)
                            .and_then(|off| label_height.checked_sub(off));
                        match target_pos {
                            None => skip_to_caller = Some(hf.call_depth),
                            Some(p) if p < cur.label => skip_to_caller = Some(hf.call_depth),
                            Some(p) => skip_in_call = Some((hf.call_depth, p)),
                        }
                        continue;
                    }
                    for lc in catches {
                        let matched = match lc.tag_idx {
                            None => true,
                            Some(tidx) => {
                                !exn.tag.is_js_exception()
                                    && self
                                        .tags
                                        .get(tidx as usize)
                                        .is_some_and(|tag| tag.identity == exn.tag.identity)
                            }
                        };
                        if matched {
                            labels.truncate(label_height + 1);
                            stack.truncate(stack_height);
                            if lc.tag_idx.is_some() {
                                self.push_exn_payload(&exn, stack)?;
                            }
                            trim_handlers(handlers, active_depth, labels.len());
                            handlers.push(HandlerFrame {
                                call_depth: active_depth,
                                kind: HandlerKind::LegacyCatch {
                                    exn: exn.clone(),
                                    label_idx: label_height,
                                },
                            });
                            *code_pc = lc.handler_pc;
                            return Ok(());
                        }
                    }
                }
            }
        }
        Err(WasmExecError::Exception(exn))
    }

    pub fn call_with_eh(
        &self,
        func_idx: u32,
        args: &[WasmVal],
        step_budget: usize,
        can_block: bool,
        interrupted: impl Fn() -> bool,
        mut external: impl FnMut(usize, u32, &FuncType, &[WasmVal]) -> Result<Vec<WasmVal>, WasmExecError>,
    ) -> Result<Vec<WasmVal>, WasmExecError> {
        let mut remaining = step_budget;
        let budget = &mut remaining;
        let mut stack = Vec::with_capacity(64);
        let mut locals = Vec::with_capacity(32);
        let mut labels = Vec::with_capacity(16);
        let mut handlers = Vec::<HandlerFrame>::new();
        let mut calls = Vec::<CallFrame>::new();
        let mut pc = 0;
        let mut code: &[Instr] = &[];
        let mut next = Some(func_idx);
        let mut current: Option<CallFrame> = None;
        stack.extend_from_slice(args);
        if self
            .func_type(func_idx)
            .is_none_or(|f| !compatible(&f.params, args, &self.module.type_defs))
        {
            return Err(WasmExecError::Trap("Invalid WebAssembly entry arguments".into()));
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
                let call_res = match &self.funcs[callee as usize] {
                    RuntimeFunc::Host { callback, .. } => {
                        let mut f = callback
                            .try_borrow_mut()
                            .map_err(|_| "Host function already executing")?;
                        f(&stack[base..], self.primary_memory()).map_err(WasmExecError::Trap)
                    }
                    RuntimeFunc::External { type_idx, slot } => {
                        external(*slot, *type_idx, sig, &stack[base..])
                    }
                    RuntimeFunc::Defined { code_idx, .. } => {
                        let body = &self.module.codes[*code_idx];
                        if calls.len() >= 4096
                            || locals.len() + n + body.locals.len() > 1_048_576
                            || labels.len() > 131072
                        {
                            return Err(WasmExecError::Trap("WebAssembly call stack overflow".into()));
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
                            handler: handlers.len(),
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
                let results = match call_res {
                    Ok(v) => v,
                    Err(WasmExecError::Trap(msg)) => return Err(WasmExecError::Trap(msg)),
                    Err(WasmExecError::Exception(exn)) => {
                        self.unwind_exception(
                            exn,
                            &mut stack,
                            &mut locals,
                            &mut labels,
                            &mut calls,
                            &mut handlers,
                            &mut current,
                            &mut pc,
                        )?;
                        if let Some(cur) = current.as_ref() {
                            code = &self.module.codes[cur.code_idx].code;
                        }
                        continue;
                    }
                };
                if !compatible(&sig.results, &results, &self.module.type_defs) {
                    return Err(WasmExecError::Trap("Host result type mismatch".into()));
                }
                stack.truncate(base);
                stack.extend(results);
                if current.is_none() {
                    if let Some(parent) = calls.pop() {
                        code = &self.module.codes[parent.code_idx].code;
                        pc = parent.pc;
                        current = Some(parent);
                        continue;
                    }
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
                handlers.truncate(frame.handler);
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
                return Err(WasmExecError::Trap("WebAssembly stack limit".into()));
            }
            let local_base = frame.local;
            if *budget == 0 {
                return Err(WasmExecError::Trap(String::from(
                    "WebAssembly execution step budget exceeded",
                )));
            }
            *budget -= 1;

            let ins = &code[pc];
            pc += 1;

            match ins {
                Instr::Unreachable => {
                    return Err(WasmExecError::Trap(String::from(
                        "WebAssembly trap: unreachable executed",
                    )));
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
                    trim_handlers(&mut handlers, calls.len(), labels.len());
                    pc = *end_pc;
                }
                Instr::Try {
                    arity,
                    catches,
                    delegate_depth,
                    end_pc,
                } => {
                    let h = stack.len().saturating_sub(arity.params as usize);
                    let label_height = labels.len();
                    labels.push(LabelFrame {
                        stack_height: h,
                        branch_arity: arity.results as usize,
                        target_pc: *end_pc,
                        is_loop: false,
                    });
                    handlers.push(HandlerFrame {
                        call_depth: calls.len(),
                        kind: HandlerKind::LegacyTry {
                            catches: catches.clone(),
                            delegate_depth: *delegate_depth,
                            label_height,
                            stack_height: h,
                        },
                    });
                }
                Instr::Catch { end_pc, .. }
                | Instr::CatchAll { end_pc }
                | Instr::Delegate { end_pc, .. } => {
                    labels.pop();
                    trim_handlers(&mut handlers, calls.len(), labels.len());
                    pc = *end_pc;
                }
                Instr::TryTable {
                    arity,
                    clauses,
                    end_pc,
                } => {
                    let h = stack.len().saturating_sub(arity.params as usize);
                    let outer_label_len = labels.len();
                    labels.push(LabelFrame {
                        stack_height: h,
                        branch_arity: arity.results as usize,
                        target_pc: *end_pc,
                        is_loop: false,
                    });
                    handlers.push(HandlerFrame {
                        call_depth: calls.len(),
                        kind: HandlerKind::TryTable {
                            clauses: clauses.clone(),
                            outer_label_len,
                        },
                    });
                }
                Instr::End => {
                    labels.pop();
                    trim_handlers(&mut handlers, calls.len(), labels.len());
                }
                Instr::Br(depth) => {
                    pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), *depth as usize)?;
                }
                Instr::BrIf(depth) => {
                    let cond = pop_val(&mut stack)?.as_i32()?;
                    if cond != 0 {
                        pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), *depth as usize)?;
                    }
                }
                Instr::BrTable(targets, def) => {
                    let idx = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let depth = targets.get(idx).copied().unwrap_or(*def) as usize;
                    pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), depth)?;
                }
                Instr::Return => pc = code.len(),
                Instr::Throw(tag_idx) => {
                    let tag = self
                        .tags
                        .get(*tag_idx as usize)
                        .ok_or("Invalid tag index")?
                        .clone();
                    let n = tag.func_type.params.len();
                    let base = stack
                        .len()
                        .checked_sub(n)
                        .ok_or("Throw operand stack underflow")?;
                    let payload = stack.split_off(base);
                    let mut gc_payload = Vec::with_capacity(payload.len());
                    for &val in &payload {
                        gc_payload.push(self.pack_field_val_opt(val)?);
                    }
                    let exn = Rc::new(WasmException {
                        tag,
                        payload,
                        gc_payload,
                        js_handle: None,
                    });
                    self.unwind_exception(
                        exn,
                        &mut stack,
                        &mut locals,
                        &mut labels,
                        &mut calls,
                        &mut handlers,
                        &mut current,
                        &mut pc,
                    )?;
                    if let Some(cur) = current.as_ref() {
                        code = &self.module.codes[cur.code_idx].code;
                    }
                }
                Instr::Rethrow(depth) => {
                    let target_idx = labels
                        .len()
                        .checked_sub(*depth as usize + 1)
                        .ok_or("Invalid rethrow label")?;
                    let cur_depth = calls.len();
                    let found = handlers.iter().rev().find_map(|hf| {
                        if hf.call_depth == cur_depth {
                            if let HandlerKind::LegacyCatch { exn, label_idx } = &hf.kind {
                                if *label_idx == target_idx {
                                    return Some(exn.clone());
                                }
                            }
                        }
                        None
                    });
                    let Some(exn) = found else {
                        return Err(WasmExecError::Trap("rethrow target is not a catch frame".into()));
                    };
                    self.unwind_exception(
                        exn,
                        &mut stack,
                        &mut locals,
                        &mut labels,
                        &mut calls,
                        &mut handlers,
                        &mut current,
                        &mut pc,
                    )?;
                    if let Some(cur) = current.as_ref() {
                        code = &self.module.codes[cur.code_idx].code;
                    }
                }
                Instr::ThrowRef => {
                    let WasmVal::ExnRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null exception reference".into()));
                    };
                    let exn = self
                        .exn_heap
                        .borrow()
                        .get(id as usize)
                        .cloned()
                        .ok_or("Invalid exception reference")?;
                    self.unwind_exception(
                        exn,
                        &mut stack,
                        &mut locals,
                        &mut labels,
                        &mut calls,
                        &mut handlers,
                        &mut current,
                        &mut pc,
                    )?;
                    if let Some(cur) = current.as_ref() {
                        code = &self.module.codes[cur.code_idx].code;
                    }
                }
                Instr::Call(callee) => next = Some(*callee),
                Instr::ReturnCall(callee) => {
                    let sig = self.func_type(*callee).ok_or("Invalid tail callee")?;
                    let n = sig.params.len();
                    let arg_base = stack
                        .len()
                        .checked_sub(n)
                        .ok_or("Tail call argument underflow")?;
                    let frame = current.take().ok_or("Missing function frame")?;
                    stack.copy_within(arg_base.., frame.base);
                    stack.truncate(frame.base + n);
                    handlers.truncate(frame.handler);
                    labels.truncate(frame.label);
                    locals.truncate(frame.local);
                    next = Some(*callee);
                }
                Instr::CallIndirect {
                    type_idx: exp_tidx,
                    table_idx,
                }
                | Instr::ReturnCallIndirect {
                    type_idx: exp_tidx,
                    table_idx,
                } => {
                    let is_tail = matches!(ins, Instr::ReturnCallIndirect { .. });
                    let elem_idx = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let elem_addr = {
                        let tbl = self
                            .tables
                            .get(*table_idx as usize)
                            .ok_or("Invalid table in call_indirect")?;
                        let elems = tbl.elements.borrow();
                        elems.get(elem_idx).copied().flatten().ok_or_else(|| {
                            format!("Wasm trap: uninitialized table element {elem_idx}")
                        })?
                    };
                    let exp_sig = self
                        .module
                        .func_sig(*exp_tidx)
                        .ok_or("Invalid indirect function type")?;
                    if is_tail {
                        let n = exp_sig.params.len();
                        let arg_base = stack
                            .len()
                            .checked_sub(n)
                            .ok_or("Tail call argument underflow")?;
                        let frame = current.take().ok_or("Missing function frame")?;
                        stack.copy_within(arg_base.., frame.base);
                        stack.truncate(frame.base + n);
                        handlers.truncate(frame.handler);
                        labels.truncate(frame.label);
                        locals.truncate(frame.local);
                    }
                    let callee = if self.references.is_none() {
                        elem_addr
                    } else if let Some(&i) = self.indices.get(&elem_addr) {
                        i
                    } else {
                        let base = stack
                            .len()
                            .checked_sub(exp_sig.params.len())
                            .ok_or("Call argument underflow")?;
                        match external(elem_addr as usize, *exp_tidx, exp_sig, &stack[base..]) {
                            Ok(out) => {
                                if !compatible(&exp_sig.results, &out, &self.module.type_defs) {
                                    return Err(WasmExecError::Trap("Indirect call return type mismatch".into()));
                                }
                                stack.truncate(base);
                                stack.extend(out);
                                if is_tail {
                                    if let Some(parent) = calls.pop() {
                                        code = &self.module.codes[parent.code_idx].code;
                                        pc = parent.pc;
                                        current = Some(parent);
                                        continue;
                                    }
                                    return Ok(stack);
                                }
                                continue;
                            }
                            Err(WasmExecError::Trap(msg)) => return Err(WasmExecError::Trap(msg)),
                            Err(WasmExecError::Exception(exn)) => {
                                self.unwind_exception(
                                    exn,
                                    &mut stack,
                                    &mut locals,
                                    &mut labels,
                                    &mut calls,
                                    &mut handlers,
                                    &mut current,
                                    &mut pc,
                                )?;
                                if let Some(cur) = current.as_ref() {
                                    code = &self.module.codes[cur.code_idx].code;
                                }
                                continue;
                            }
                        }
                    };
                    let sig_ok = if let Some((src_defs, src_tidx)) =
                        self.foreign_funcs.borrow().get(&elem_addr).cloned()
                    {
                        is_type_subtype_across(
                            src_tidx,
                            &src_defs,
                            *exp_tidx,
                            &self.module.type_defs,
                        )
                    } else {
                        let actual_tidx = self
                            .func_type_idx(callee)
                            .ok_or("Invalid indirect function")?;
                        is_heap_subtype(
                            HeapType::TypeIdx(actual_tidx),
                            HeapType::TypeIdx(*exp_tidx),
                            &self.module.type_defs,
                        )
                    };
                    if !sig_ok {
                        return Err(WasmExecError::Trap(
                            "Wasm trap: indirect call signature mismatch".into(),
                        ));
                    }
                    next = Some(callee);
                }
                Instr::CallRef(type_idx) | Instr::ReturnCallRef(type_idx) => {
                    let is_tail = matches!(ins, Instr::ReturnCallRef(_));
                    let WasmVal::Ref(Some(callee_addr)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null function reference".into()));
                    };
                    let exp_sig = self
                        .module
                        .func_sig(*type_idx)
                        .ok_or("Invalid call_ref type index")?;
                    if is_tail {
                        let n = exp_sig.params.len();
                        let arg_base = stack
                            .len()
                            .checked_sub(n)
                            .ok_or("Tail call argument underflow")?;
                        let frame = current.take().ok_or("Missing function frame")?;
                        stack.copy_within(arg_base.., frame.base);
                        stack.truncate(frame.base + n);
                        handlers.truncate(frame.handler);
                        labels.truncate(frame.label);
                        locals.truncate(frame.local);
                    }
                    let callee = if self.references.is_none() {
                        callee_addr
                    } else if let Some(&i) = self.indices.get(&callee_addr) {
                        i
                    } else {
                        let base = stack
                            .len()
                            .checked_sub(exp_sig.params.len())
                            .ok_or("Call argument underflow")?;
                        match external(callee_addr as usize, *type_idx, exp_sig, &stack[base..]) {
                            Ok(out) => {
                                if !compatible(&exp_sig.results, &out, &self.module.type_defs) {
                                    return Err(WasmExecError::Trap("call_ref return type mismatch".into()));
                                }
                                stack.truncate(base);
                                stack.extend(out);
                                if is_tail {
                                    if let Some(parent) = calls.pop() {
                                        code = &self.module.codes[parent.code_idx].code;
                                        pc = parent.pc;
                                        current = Some(parent);
                                        continue;
                                    }
                                    return Ok(stack);
                                }
                                continue;
                            }
                            Err(WasmExecError::Trap(msg)) => return Err(WasmExecError::Trap(msg)),
                            Err(WasmExecError::Exception(exn)) => {
                                self.unwind_exception(
                                    exn,
                                    &mut stack,
                                    &mut locals,
                                    &mut labels,
                                    &mut calls,
                                    &mut handlers,
                                    &mut current,
                                    &mut pc,
                                )?;
                                if let Some(cur) = current.as_ref() {
                                    code = &self.module.codes[cur.code_idx].code;
                                }
                                continue;
                            }
                        }
                    };
                    let sig_ok = if let Some((src_defs, src_tidx)) =
                        self.foreign_funcs.borrow().get(&callee_addr).cloned()
                    {
                        is_type_subtype_across(
                            src_tidx,
                            &src_defs,
                            *type_idx,
                            &self.module.type_defs,
                        )
                    } else {
                        let actual_tidx = self
                            .func_type_idx(callee)
                            .ok_or("Invalid call_ref target")?;
                        is_heap_subtype(
                            HeapType::TypeIdx(actual_tidx),
                            HeapType::TypeIdx(*type_idx),
                            &self.module.type_defs,
                        )
                    };
                    if !sig_ok {
                        return Err(WasmExecError::Trap(
                            "Wasm trap: call_ref signature mismatch".into(),
                        ));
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
                    stack.push(self.global_get_val(g)?);
                }
                Instr::GlobalSet(idx) => {
                    let v = pop_val(&mut stack)?;
                    let g = self
                        .globals
                        .get(*idx as usize)
                        .ok_or("Invalid global.set")?;
                    self.global_set_val(g, v)?;
                }
                Instr::TableGet(tidx) => {
                    let i = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let tbl = self.tables.get(*tidx as usize).ok_or("Invalid table")?;
                    let v = self.table_get_val(tbl, i)?;
                    stack.push(v);
                }
                Instr::TableSet(tidx) => {
                    let v = pop_val(&mut stack)?;
                    let i = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let tbl = self.tables.get(*tidx as usize).ok_or("Invalid table")?;
                    self.table_set_val(tbl, i, v)?;
                }

                Instr::TableInit(segment, i) => {
                    let n = pop_index(&mut stack)?;
                    let src = pop_index(&mut stack)?;
                    let dst = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let seg_vals: Vec<WasmVal> = {
                        let dropped = self.dropped_elements.borrow();
                        let seg = if dropped[*segment as usize] {
                            &[][..]
                        } else {
                            &self.evaluated_elements[*segment as usize][..]
                        };
                        let from = table_span(src, n, seg.len())?;
                        seg[from].to_vec()
                    };
                    let tbl = &self.tables[*i as usize];
                    let to = table_span(dst, n, tbl.elements.borrow().len())?;
                    let mut packed = Vec::with_capacity(seg_vals.len());
                    for val in seg_vals {
                        let (raw, k) = TableRefKind::from_val(val)?;
                        let fv = self.pack_field_val_opt(val)?;
                        packed.push((raw, k, fv));
                    }
                    let mut tbl_elems = tbl.elements.borrow_mut();
                    let mut tbl_kinds = tbl.kinds.borrow_mut();
                    let mut tbl_gc = tbl.gc_entries.borrow_mut();
                    for (((slot, kind), gc_slot), (raw, k, fv)) in tbl_elems[to.clone()]
                        .iter_mut()
                        .zip(&mut tbl_kinds[to.clone()])
                        .zip(&mut tbl_gc[to])
                        .zip(packed)
                    {
                        *slot = raw;
                        *kind = k;
                        *gc_slot = fv;
                    }
                }
                Instr::ElemDrop(i) => self.dropped_elements.borrow_mut()[*i as usize] = true,
                Instr::TableCopy(to, from) => {
                    let n = pop_index(&mut stack)?;
                    let src = pop_index(&mut stack)?;
                    let dst = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let a = &self.tables[*from as usize];
                    let b = &self.tables[*to as usize];
                    let range = table_span(src, n, a.elements.borrow().len())?;
                    let dest = table_span(dst, n, b.elements.borrow().len())?;
                    if Rc::ptr_eq(&a.elements, &b.elements) {
                        b.elements.borrow_mut().copy_within(range.clone(), dst);
                        b.kinds.borrow_mut().copy_within(range.clone(), dst);
                        let cloned = b.gc_entries.borrow()[range].to_vec();
                        b.gc_entries.borrow_mut()[dest].clone_from_slice(&cloned);
                    } else {
                        b.elements.borrow_mut()[dest.clone()]
                            .copy_from_slice(&a.elements.borrow()[range.clone()]);
                        b.kinds.borrow_mut()[dest.clone()]
                            .copy_from_slice(&a.kinds.borrow()[range.clone()]);
                        let cloned = a.gc_entries.borrow()[range].to_vec();
                        b.gc_entries.borrow_mut()[dest].clone_from_slice(&cloned);
                    }
                }
                Instr::TableGrow(i) => {
                    let delta = pop_index(&mut stack)? as u32;
                    let v = pop_val(&mut stack)?;
                    let _ = TableRefKind::from_val(v)?;
                    let size = self
                        .tables
                        .iter()
                        .map(|t| t.elements.borrow().len())
                        .sum::<usize>();
                    let prev = if size.saturating_add(delta as usize) > MAX_TABLE_SLOTS as usize {
                        None
                    } else {
                        bulk_cost(budget, delta as usize)?;
                        self.table_grow_val(&self.tables[*i as usize], delta, v)
                    };
                    stack.push(WasmVal::I32(prev.map_or(-1, |n| n as i32)));
                }
                Instr::TableSize(i) => stack.push(WasmVal::I32(
                    self.tables[*i as usize].elements.borrow().len() as i32,
                )),
                Instr::TableFill(i) => {
                    let n = pop_index(&mut stack)?;
                    let v = pop_val(&mut stack)?;
                    let start = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let table = &self.tables[*i as usize];
                    let range = table_span(start, n, table.elements.borrow().len())?;
                    self.table_fill_val(table, range, v)?;
                }
                // Memory loads (multi-memory + memory64)
                Instr::I32Load(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 4)?;
                    stack.push(WasmVal::I32(i32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                }
                Instr::I64Load(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 8)?;
                    stack.push(WasmVal::I64(i64::from_le_bytes(b)));
                }
                Instr::F32Load(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 4)?;
                    stack.push(WasmVal::F32(f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                }
                Instr::F64Load(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 8)?;
                    stack.push(WasmVal::F64(f64::from_le_bytes(b)));
                }
                Instr::I32Load8S(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 1)?;
                    stack.push(WasmVal::I32((b[0] as i8) as i32));
                }
                Instr::I32Load8U(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 1)?;
                    stack.push(WasmVal::I32(b[0] as i32));
                }
                Instr::I32Load16S(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 2)?;
                    stack.push(WasmVal::I32(i16::from_le_bytes([b[0], b[1]]) as i32));
                }
                Instr::I32Load16U(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 2)?;
                    stack.push(WasmVal::I32(u16::from_le_bytes([b[0], b[1]]) as i32));
                }
                Instr::I64Load8S(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 1)?;
                    stack.push(WasmVal::I64((b[0] as i8) as i64));
                }
                Instr::I64Load8U(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 1)?;
                    stack.push(WasmVal::I64(b[0] as i64));
                }
                Instr::I64Load16S(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 2)?;
                    stack.push(WasmVal::I64(i16::from_le_bytes([b[0], b[1]]) as i64));
                }
                Instr::I64Load16U(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 2)?;
                    stack.push(WasmVal::I64(u16::from_le_bytes([b[0], b[1]]) as i64));
                }
                Instr::I64Load32S(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 4)?;
                    stack.push(WasmVal::I64(
                        i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64
                    ));
                }
                Instr::I64Load32U(ma) => {
                    let b = self.mem_read(&mut stack, *ma, 4)?;
                    stack.push(WasmVal::I64(
                        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64
                    ));
                }

                // Memory stores (multi-memory + memory64)
                Instr::I32Store(ma) => {
                    let v = pop_val(&mut stack)?.as_i32()?;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::I64Store(ma) => {
                    let v = pop_val(&mut stack)?.as_i64()?;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::F32Store(ma) => {
                    let v = pop_val(&mut stack)?.as_f32()?;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::F64Store(ma) => {
                    let v = pop_val(&mut stack)?.as_f64()?;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::I32Store8(ma) => {
                    let v = pop_val(&mut stack)?.as_i32()? as u8;
                    self.mem_write(&mut stack, *ma, &[v])?;
                }
                Instr::I32Store16(ma) => {
                    let v = pop_val(&mut stack)?.as_i32()? as u16;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::I64Store8(ma) => {
                    let v = pop_val(&mut stack)?.as_i64()? as u8;
                    self.mem_write(&mut stack, *ma, &[v])?;
                }
                Instr::I64Store16(ma) => {
                    let v = pop_val(&mut stack)?.as_i64()? as u16;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::I64Store32(ma) => {
                    let v = pop_val(&mut stack)?.as_i64()? as u32;
                    self.mem_write(&mut stack, *ma, &v.to_le_bytes())?;
                }
                Instr::MemorySize(midx) => {
                    let mem = self.memories.get(*midx as usize).ok_or("No memory")?;
                    let pages = mem.pages();
                    stack.push(if mem.memory64 {
                        WasmVal::I64(pages as i64)
                    } else {
                        WasmVal::I32(pages as i32)
                    });
                }
                Instr::MemoryGrow(midx) => {
                    let mem = self.memories.get(*midx as usize).ok_or("No memory")?;
                    if mem.memory64 {
                        let delta = pop_val(&mut stack)?.as_i64()? as u64;
                        stack.push(WasmVal::I64(mem.grow(delta)));
                    } else {
                        let delta = u64::from(pop_val(&mut stack)?.as_i32()? as u32);
                        stack.push(WasmVal::I32(mem.grow(delta) as i32));
                    }
                }
                Instr::MemoryCopy { dst_mem, src_mem } => {
                    let dmem = self.memories.get(*dst_mem as usize).ok_or("No dst memory")?;
                    let smem = self.memories.get(*src_mem as usize).ok_or("No src memory")?;
                    let n = if dmem.memory64 && smem.memory64 {
                        usize::try_from(pop_val(&mut stack)?.as_i64()? as u64)
                            .map_err(|_| String::from("Wasm trap: memory.copy overflow"))?
                    } else {
                        pop_index(&mut stack)?
                    };
                    bulk_cost(budget, n)?;
                    let src = pop_mem_index(&mut stack, smem)?;
                    let dst = pop_mem_index(&mut stack, dmem)?;
                    if *dst_mem == *src_mem {
                        dmem.copy_within(src, dst, n)?;
                    } else {
                        let mut tmp = vec![0u8; n];
                        smem.read_bytes(src, &mut tmp)?;
                        dmem.write_bytes(dst, &tmp)?;
                    }
                }
                Instr::MemoryFill(midx) => {
                    let mem = self.memories.get(*midx as usize).ok_or("No memory for memory.fill")?;
                    let n = pop_mem_index(&mut stack, mem)?;
                    bulk_cost(budget, n)?;
                    let val = pop_val(&mut stack)?.as_i32()? as u8;
                    let dst = pop_mem_index(&mut stack, mem)?;
                    mem.fill_bytes(dst, n, val)?;
                }
                Instr::MemoryInit { data_idx, mem_idx } => {
                    let mem = self.memories.get(*mem_idx as usize).ok_or("No memory")?;
                    let n = pop_index(&mut stack)?;
                    bulk_cost(budget, n)?;
                    let s = pop_index(&mut stack)?;
                    let d = pop_mem_index(&mut stack, mem)?;
                    let seg = if self.dropped_datas.borrow()[*data_idx as usize] {
                        &[][..]
                    } else {
                        &self.module.datas[*data_idx as usize].bytes[..]
                    };
                    let s_end = s.checked_add(n).ok_or("Wasm trap: memory.init overflow")?;
                    if s_end > seg.len() {
                        return Err(WasmExecError::Trap(String::from(
                            "Wasm trap: memory.init out of bounds",
                        )));
                    }
                    mem.write_bytes(d, &seg[s..s_end])
                        .map_err(|_| String::from("Wasm trap: memory.init out of bounds"))?;
                }
                Instr::DataDrop(didx) => {
                    self.dropped_datas.borrow_mut()[*didx as usize] = true;
                }

                // SIMD (0xFD prefix)
                Instr::Simd(simd_op) => {
                    crate::simd::exec_simd(simd_op, &mut stack, &self.memories)?;
                }

                // Atomics (0xFE prefix)
                Instr::AtomicFence => {
                    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                }
                Instr::MemoryAtomicNotify(ma) => {
                    let count = pop_val(&mut stack)?.as_i32()? as u32 as usize;
                    let mem = self.memories.get(ma.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, ma.offset)?;
                    if !addr.is_multiple_of(4) {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: unaligned atomic")));
                    }
                    let end = addr.checked_add(4).ok_or("Wasm memory address overflow")?;
                    if end > mem.byte_len() {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: out of bounds atomic notify")));
                    }
                    let woken = mem
                        .shared_block()
                        .map_or(0, |b| b.waiters.notify(addr, count));
                    stack.push(WasmVal::I32(woken as i32));
                }
                Instr::MemoryAtomicWait32(ma) => {
                    let timeout = pop_val(&mut stack)?.as_i64()?;
                    let expected = pop_val(&mut stack)?.as_i32()? as u32 as u64;
                    let mem = self.memories.get(ma.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, ma.offset)?;
                    if !addr.is_multiple_of(4) {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: unaligned atomic")));
                    }
                    let end = addr.checked_add(4).ok_or("Wasm memory address overflow")?;
                    if end > mem.byte_len() {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: out of bounds atomic wait")));
                    }
                    let Some(block) = mem.shared_block() else {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: atomic wait on non-shared memory")));
                    };
                    if !can_block {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: cannot block on main thread")));
                    }
                    let res = block.wait_blocking(addr, 4, expected, timeout, &interrupted)?;
                    stack.push(WasmVal::I32(res));
                }
                Instr::MemoryAtomicWait64(ma) => {
                    let timeout = pop_val(&mut stack)?.as_i64()?;
                    let expected = pop_val(&mut stack)?.as_i64()? as u64;
                    let mem = self.memories.get(ma.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, ma.offset)?;
                    if !addr.is_multiple_of(8) {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: unaligned atomic")));
                    }
                    let end = addr.checked_add(8).ok_or("Wasm memory address overflow")?;
                    if end > mem.byte_len() {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: out of bounds atomic wait")));
                    }
                    let Some(block) = mem.shared_block() else {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: atomic wait on non-shared memory")));
                    };
                    if !can_block {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: cannot block on main thread")));
                    }
                    let res = block.wait_blocking(addr, 8, expected, timeout, &interrupted)?;
                    stack.push(WasmVal::I32(res));
                }
                Instr::AtomicLoad { width, i64, memarg } => {
                    let mem = self.memories.get(memarg.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, memarg.offset)?;
                    let val = mem.atomic_load(addr, *width as usize)?;
                    stack.push(if *i64 {
                        WasmVal::I64(val as i64)
                    } else {
                        WasmVal::I32(val as i32)
                    });
                }
                Instr::AtomicStore { width, i64, memarg } => {
                    let val = if *i64 {
                        pop_val(&mut stack)?.as_i64()? as u64
                    } else {
                        pop_val(&mut stack)?.as_i32()? as u32 as u64
                    };
                    let mem = self.memories.get(memarg.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, memarg.offset)?;
                    let mask = u64::MAX >> ((8 - *width as usize) * 8);
                    mem.atomic_update(addr, *width as usize, |_| val & mask)?;
                }
                Instr::AtomicRmw { op, width, i64, memarg } => {
                    let rhs = if *i64 {
                        pop_val(&mut stack)?.as_i64()? as u64
                    } else {
                        pop_val(&mut stack)?.as_i32()? as u32 as u64
                    };
                    let mem = self.memories.get(memarg.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, memarg.offset)?;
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
                Instr::AtomicCmpxchg { width, i64, memarg } => {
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
                    let mem = self.memories.get(memarg.mem_idx as usize).ok_or("No Wasm memory defined")?;
                    let addr = self.resolve_mem_addr(&mut stack, mem, memarg.offset)?;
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
                        return Err(WasmExecError::Trap(String::from("Wasm trap: integer divide error")));
                    }
                    stack.push(WasmVal::I32(a / b));
                }
                Instr::I32DivU => {
                    let b = pop_val(&mut stack)?.as_i32()? as u32;
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    if b == 0 {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: integer divide by zero")));
                    }
                    stack.push(WasmVal::I32((a / b) as i32));
                }
                Instr::I32RemS => {
                    let b = pop_val(&mut stack)?.as_i32()?;
                    let a = pop_val(&mut stack)?.as_i32()?;
                    if b == 0 {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: integer remainder by zero")));
                    }
                    stack.push(WasmVal::I32(a.wrapping_rem(b)));
                }
                Instr::I32RemU => {
                    let b = pop_val(&mut stack)?.as_i32()? as u32;
                    let a = pop_val(&mut stack)?.as_i32()? as u32;
                    if b == 0 {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: integer remainder by zero")));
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
                        return Err(WasmExecError::Trap(String::from("Wasm trap: i64 divide error")));
                    }
                    stack.push(WasmVal::I64(a / b));
                }
                Instr::I64DivU => {
                    let b = pop_val(&mut stack)?.as_i64()? as u64;
                    let a = pop_val(&mut stack)?.as_i64()? as u64;
                    if b == 0 {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: i64 divide by zero")));
                    }
                    stack.push(WasmVal::I64((a / b) as i64));
                }
                Instr::I64RemS => {
                    let b = pop_val(&mut stack)?.as_i64()?;
                    let a = pop_val(&mut stack)?.as_i64()?;
                    if b == 0 {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: i64 rem by zero")));
                    }
                    stack.push(WasmVal::I64(a.wrapping_rem(b)));
                }
                Instr::I64RemU => {
                    let b = pop_val(&mut stack)?.as_i64()? as u64;
                    let a = pop_val(&mut stack)?.as_i64()? as u64;
                    if b == 0 {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: i64 rem by zero")));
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
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
                    }
                    stack.push(WasmVal::I32(a as i32));
                }
                Instr::I32TruncF32U | Instr::I32TruncSatF32U => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    if matches!(ins, Instr::I32TruncF32U)
                        && !(0.0..4294967296.0).contains(&f64::from(a).trunc())
                    {
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
                    }
                    stack.push(WasmVal::I32((a as u32) as i32));
                }
                Instr::I32TruncF64S | Instr::I32TruncSatF64S => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I32TruncF64S)
                        && !(-2147483648.0..2147483648.0).contains(&f64::from(a).trunc())
                    {
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
                    }
                    stack.push(WasmVal::I32(a as i32));
                }
                Instr::I32TruncF64U | Instr::I32TruncSatF64U => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I32TruncF64U)
                        && !(0.0..4294967296.0).contains(&f64::from(a).trunc())
                    {
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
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
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
                    }
                    stack.push(WasmVal::I64(a as i64));
                }
                Instr::I64TruncF32U | Instr::I64TruncSatF32U => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    if matches!(ins, Instr::I64TruncF32U)
                        && !(0.0..18446744073709551616.0).contains(&f64::from(a).trunc())
                    {
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
                    }
                    stack.push(WasmVal::I64((a as u64) as i64));
                }
                Instr::I64TruncF64S | Instr::I64TruncSatF64S => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I64TruncF64S)
                        && !(-9223372036854775808.0..9223372036854775808.0)
                            .contains(&f64::from(a).trunc())
                    {
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
                    }
                    stack.push(WasmVal::I64(a as i64));
                }
                Instr::I64TruncF64U | Instr::I64TruncSatF64U => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    if matches!(ins, Instr::I64TruncF64U)
                        && !(0.0..18446744073709551616.0).contains(&f64::from(a).trunc())
                    {
                        return Err(WasmExecError::Trap("Wasm trap: invalid conversion to integer".into()));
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

                // Reference types & Wasm GC
                Instr::RefNull(ht) => {
                    stack.push(WasmVal::default_for(ValType::canonical_ref(*ht, true)));
                }
                Instr::RefIsNull => {
                    let is_null = pop_val(&mut stack)?.is_null_ref();
                    stack.push(WasmVal::I32(i32::from(is_null)));
                }
                Instr::RefFunc(fidx) => {
                    stack.push(WasmVal::Ref(Some(address(&self.references, *fidx)?)));
                }
                Instr::RefEq => {
                    let b = pop_val(&mut stack)?;
                    let a = pop_val(&mut stack)?;
                    let eq = match (a, b) {
                        (x, y) if x.is_null_ref() && y.is_null_ref() => true,
                        (WasmVal::I31(x), WasmVal::I31(y)) => {
                            (x & 0x7FFF_FFFF) == (y & 0x7FFF_FFFF)
                        }
                        (WasmVal::GcRef(Some(x)), WasmVal::GcRef(Some(y))) => x == y,
                        _ => false,
                    };
                    stack.push(WasmVal::I32(i32::from(eq)));
                }
                Instr::RefAsNonNull => {
                    let v = pop_val(&mut stack)?;
                    if v.is_null_ref() {
                        return Err(WasmExecError::Trap(String::from(
                            "Wasm trap: null reference",
                        )));
                    }
                    stack.push(v);
                }
                Instr::BrOnNull(depth) => {
                    let v = pop_val(&mut stack)?;
                    if v.is_null_ref() {
                        pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), *depth as usize)?;
                    } else {
                        stack.push(v);
                    }
                }
                Instr::BrOnNonNull(depth) => {
                    let v = pop_val(&mut stack)?;
                    if !v.is_null_ref() {
                        stack.push(v);
                        pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), *depth as usize)?;
                    }
                }
                Instr::StructNew(tidx) => {
                    let def = self.module.struct_def(*tidx).ok_or("Invalid struct type")?;
                    let n = def.len();
                    let base = stack.len().checked_sub(n).ok_or("Stack underflow")?;
                    let raw = stack.split_off(base);
                    let mut fields = Vec::with_capacity(n);
                    for (val, ft) in raw.into_iter().zip(def) {
                        fields.push(self.pack_field_val(pack_val(ft.storage, val)?)?);
                    }
                    let id = self.alloc_gc(GcObject::Struct {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        fields: RefCell::new(fields),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::StructNewDefault(tidx) => {
                    let def = self.module.struct_def(*tidx).ok_or("Invalid struct type")?;
                    let fields = def
                        .iter()
                        .map(|ft| GcFieldVal::Scalar(WasmVal::default_for_storage(ft.storage)))
                        .collect();
                    let id = self.alloc_gc(GcObject::Struct {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        fields: RefCell::new(fields),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::StructGet(_tidx, fidx) => {
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null struct reference".into()));
                    };
                    let fv = {
                        let heap = self.gc_heap.borrow();
                        let Some(GcObject::Struct { fields, .. }) =
                            heap.get(id as usize).map(|rc| rc.as_ref())
                        else {
                            return Err(WasmExecError::Trap(
                                "Wasm trap: invalid struct reference".into(),
                            ));
                        };
                        fields
                            .borrow()
                            .get(*fidx as usize)
                            .cloned()
                            .ok_or("Invalid struct field")?
                    };
                    stack.push(self.unpack_field_val(&fv)?);
                }
                Instr::StructGetS(tidx, fidx) | Instr::StructGetU(tidx, fidx) => {
                    let signed = matches!(ins, Instr::StructGetS(..));
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null struct reference".into()));
                    };
                    let def = self.module.struct_def(*tidx).ok_or("Invalid struct type")?;
                    let ft = def.get(*fidx as usize).ok_or("Invalid struct field")?;
                    let fv = {
                        let heap = self.gc_heap.borrow();
                        let Some(GcObject::Struct { fields, .. }) =
                            heap.get(id as usize).map(|rc| rc.as_ref())
                        else {
                            return Err(WasmExecError::Trap(
                                "Wasm trap: invalid struct reference".into(),
                            ));
                        };
                        fields
                            .borrow()
                            .get(*fidx as usize)
                            .cloned()
                            .ok_or("Invalid struct field")?
                    };
                    let raw = self.unpack_field_val(&fv)?.as_i32()?;
                    let out = match (ft.storage, signed) {
                        (StorageType::I8, true) => (raw as u8 as i8) as i32,
                        (StorageType::I8, false) => (raw as u8) as i32,
                        (StorageType::I16, true) => (raw as u16 as i16) as i32,
                        (StorageType::I16, false) => (raw as u16) as i32,
                        _ => raw,
                    };
                    stack.push(WasmVal::I32(out));
                }
                Instr::StructSet(tidx, fidx) => {
                    let val = pop_val(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null struct reference".into()));
                    };
                    let def = self.module.struct_def(*tidx).ok_or("Invalid struct type")?;
                    let ft = def.get(*fidx as usize).ok_or("Invalid struct field")?;
                    let packed = self.pack_field_val(pack_val(ft.storage, val)?)?;
                    let heap = self.gc_heap.borrow();
                    let Some(GcObject::Struct { fields, .. }) =
                        heap.get(id as usize).map(|rc| rc.as_ref())
                    else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid struct reference".into()));
                    };
                    *fields.borrow_mut().get_mut(*fidx as usize).ok_or("Invalid struct field")? =
                        packed;
                }
                Instr::ArrayNew(tidx) => {
                    let len = pop_index(&mut stack)?;
                    let init = pop_val(&mut stack)?;
                    bulk_cost(budget, len)?;
                    let ft = self.module.array_def(*tidx).ok_or("Invalid array type")?;
                    let packed = self.pack_field_val(pack_val(ft.storage, init)?)?;
                    if len > MAX_TABLE_SLOTS as usize {
                        return Err(WasmExecError::Trap("Wasm array size limit exceeded".into()));
                    }
                    let id = self.alloc_gc(GcObject::Array {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(vec![packed; len]),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::ArrayNewDefault(tidx) => {
                    let len = pop_index(&mut stack)?;
                    bulk_cost(budget, len)?;
                    let ft = self.module.array_def(*tidx).ok_or("Invalid array type")?;
                    if len > MAX_TABLE_SLOTS as usize {
                        return Err(WasmExecError::Trap("Wasm array size limit exceeded".into()));
                    }
                    let id = self.alloc_gc(GcObject::Array {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(vec![
                            GcFieldVal::Scalar(WasmVal::default_for_storage(ft.storage));
                            len
                        ]),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::ArrayNewFixed(tidx, len) => {
                    let n = *len as usize;
                    let ft = self.module.array_def(*tidx).ok_or("Invalid array type")?;
                    let base = stack.len().checked_sub(n).ok_or("Stack underflow")?;
                    let raw = stack.split_off(base);
                    let mut elems = Vec::with_capacity(n);
                    for v in raw {
                        elems.push(self.pack_field_val(pack_val(ft.storage, v)?)?);
                    }
                    let id = self.alloc_gc(GcObject::Array {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(elems),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::ArrayNewData(tidx, didx) => {
                    let len = pop_index(&mut stack)?;
                    let off = pop_index(&mut stack)?;
                    bulk_cost(budget, len)?;
                    let ft = self.module.array_def(*tidx).ok_or("Invalid array type")?;
                    let w = ft.storage.byte_width().ok_or("Invalid array.new_data element")?;
                    let seg = if self.dropped_datas.borrow()[*didx as usize] {
                        &[][..]
                    } else {
                        &self.module.datas[*didx as usize].bytes[..]
                    };
                    let total = len.checked_mul(w).ok_or("array.new_data overflow")?;
                    let end = off.checked_add(total).ok_or("array.new_data overflow")?;
                    if end > seg.len() {
                        return Err(WasmExecError::Trap("Wasm trap: array.new_data out of bounds".into()));
                    }
                    let mut elems = Vec::with_capacity(len);
                    for i in 0..len {
                        let start = off + i * w;
                        elems.push(GcFieldVal::Scalar(read_data_elem(
                            ft.storage,
                            &seg[start..start + w],
                        )?));
                    }
                    let id = self.alloc_gc(GcObject::Array {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(elems),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::ArrayNewElem(tidx, eidx) => {
                    let len = pop_index(&mut stack)?;
                    let off = pop_index(&mut stack)?;
                    bulk_cost(budget, len)?;
                    let ft = self.module.array_def(*tidx).ok_or("Invalid array type")?;
                    let seg = if self.dropped_elements.borrow()[*eidx as usize] {
                        &[][..]
                    } else {
                        &self.evaluated_elements[*eidx as usize][..]
                    };
                    let range = table_span(off, len, seg.len())?;
                    let mut elems = Vec::with_capacity(len);
                    for &v in &seg[range] {
                        elems.push(self.pack_field_val(v)?);
                    }
                    let id = self.alloc_gc(GcObject::Array {
                        type_defs: Rc::clone(&self.type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(elems),
                    })?;
                    stack.push(WasmVal::GcRef(Some(id)));
                }
                Instr::ArrayGet(_tidx) => {
                    let idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    let fv = {
                        let heap = self.gc_heap.borrow();
                        let Some(GcObject::Array { elems, .. }) =
                            heap.get(id as usize).map(|rc| rc.as_ref())
                        else {
                            return Err(WasmExecError::Trap(
                                "Wasm trap: invalid array reference".into(),
                            ));
                        };
                        elems
                            .borrow()
                            .get(idx)
                            .cloned()
                            .ok_or("Wasm trap: array access out of bounds")?
                    };
                    stack.push(self.unpack_field_val(&fv)?);
                }
                Instr::ArrayGetS(_tidx) | Instr::ArrayGetU(_tidx) => {
                    let signed = matches!(ins, Instr::ArrayGetS(_));
                    let idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    let (storage, fv) = {
                        let heap = self.gc_heap.borrow();
                        let Some(GcObject::Array {
                            elem_storage,
                            elems,
                            ..
                        }) = heap.get(id as usize).map(|rc| rc.as_ref())
                        else {
                            return Err(WasmExecError::Trap(
                                "Wasm trap: invalid array reference".into(),
                            ));
                        };
                        (
                            *elem_storage,
                            elems
                                .borrow()
                                .get(idx)
                                .cloned()
                                .ok_or("Wasm trap: array access out of bounds")?,
                        )
                    };
                    let raw = self.unpack_field_val(&fv)?.as_i32()?;
                    let out = match (storage, signed) {
                        (StorageType::I8, true) => (raw as u8 as i8) as i32,
                        (StorageType::I8, false) => (raw as u8) as i32,
                        (StorageType::I16, true) => (raw as u16 as i16) as i32,
                        (StorageType::I16, false) => (raw as u16) as i32,
                        _ => raw,
                    };
                    stack.push(WasmVal::I32(out));
                }
                Instr::ArraySet(_tidx) => {
                    let val = pop_val(&mut stack)?;
                    let idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    let elem_storage = {
                        let heap = self.gc_heap.borrow();
                        let Some(GcObject::Array { elem_storage, .. }) =
                            heap.get(id as usize).map(|rc| rc.as_ref())
                        else {
                            return Err(WasmExecError::Trap(
                                "Wasm trap: invalid array reference".into(),
                            ));
                        };
                        *elem_storage
                    };
                    let packed = self.pack_field_val(pack_val(elem_storage, val)?)?;
                    let heap = self.gc_heap.borrow();
                    let Some(GcObject::Array { elems, .. }) =
                        heap.get(id as usize).map(|rc| rc.as_ref())
                    else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid array reference".into()));
                    };
                    *elems
                        .borrow_mut()
                        .get_mut(idx)
                        .ok_or("Wasm trap: array set out of bounds")? = packed;
                }
                Instr::ArrayLen => {
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    let heap = self.gc_heap.borrow();
                    let Some(GcObject::Array { elems, .. }) =
                        heap.get(id as usize).map(|rc| rc.as_ref())
                    else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid array reference".into()));
                    };
                    stack.push(WasmVal::I32(elems.borrow().len() as i32));
                }
                Instr::ArrayFill(_tidx) => {
                    let len = pop_index(&mut stack)?;
                    let val = pop_val(&mut stack)?;
                    let dst = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    bulk_cost(budget, len)?;
                    let elem_storage = {
                        let heap = self.gc_heap.borrow();
                        let Some(GcObject::Array { elem_storage, .. }) =
                            heap.get(id as usize).map(|rc| rc.as_ref())
                        else {
                            return Err(WasmExecError::Trap(
                                "Wasm trap: invalid array reference".into(),
                            ));
                        };
                        *elem_storage
                    };
                    let packed = self.pack_field_val(pack_val(elem_storage, val)?)?;
                    let heap = self.gc_heap.borrow();
                    let Some(GcObject::Array { elems, .. }) =
                        heap.get(id as usize).map(|rc| rc.as_ref())
                    else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid array reference".into()));
                    };
                    let mut elems = elems.borrow_mut();
                    let range = table_span(dst, len, elems.len())?;
                    elems[range].fill(packed);
                }
                Instr::ArrayCopy(_dst_t, _src_t) => {
                    let len = pop_index(&mut stack)?;
                    let src_idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(src_id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null src array".into()));
                    };
                    let dst_idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(dst_id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null dst array".into()));
                    };
                    bulk_cost(budget, len)?;
                    let heap = self.gc_heap.borrow();
                    let Some(src_rc) = heap.get(src_id as usize) else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid src array".into()));
                    };
                    let Some(dst_rc) = heap.get(dst_id as usize) else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid dst array".into()));
                    };
                    let GcObject::Array { elems: src_elems, .. } = src_rc.as_ref() else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid src array".into()));
                    };
                    let GcObject::Array { elems: dst_elems, .. } = dst_rc.as_ref() else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid dst array".into()));
                    };
                    if Rc::ptr_eq(src_rc, dst_rc) {
                        let mut elems = dst_elems.borrow_mut();
                        let src_range = table_span(src_idx, len, elems.len())?;
                        let _ = table_span(dst_idx, len, elems.len())?;
                        let snapshot = elems[src_range].to_vec();
                        elems[dst_idx..dst_idx + len].clone_from_slice(&snapshot);
                    } else {
                        let slice = {
                            let src = src_elems.borrow();
                            let range = table_span(src_idx, len, src.len())?;
                            src[range].to_vec()
                        };
                        let mut dst = dst_elems.borrow_mut();
                        let range = table_span(dst_idx, len, dst.len())?;
                        dst[range].clone_from_slice(&slice);
                    }
                }
                Instr::ArrayInitData(_tidx, didx) => {
                    let len = pop_index(&mut stack)?;
                    let src_off = pop_index(&mut stack)?;
                    let dst_idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    bulk_cost(budget, len)?;
                    let seg = if self.dropped_datas.borrow()[*didx as usize] {
                        &[][..]
                    } else {
                        &self.module.datas[*didx as usize].bytes[..]
                    };
                    let heap = self.gc_heap.borrow();
                    let Some(GcObject::Array {
                        elem_storage,
                        elems,
                        ..
                    }) = heap.get(id as usize).map(|rc| rc.as_ref())
                    else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid array reference".into()));
                    };
                    let mut elems = elems.borrow_mut();
                    let w = elem_storage.byte_width().ok_or("Invalid array.init_data element")?;
                    let total = len.checked_mul(w).ok_or("array.init_data overflow")?;
                    let end = src_off.checked_add(total).ok_or("array.init_data overflow")?;
                    let range = table_span(dst_idx, len, elems.len())?;
                    if end > seg.len() {
                        return Err(WasmExecError::Trap("Wasm trap: array.init_data out of bounds".into()));
                    }
                    for (i, slot) in elems[range].iter_mut().enumerate() {
                        let s = src_off + i * w;
                        *slot = GcFieldVal::Scalar(read_data_elem(*elem_storage, &seg[s..s + w])?);
                    }
                }
                Instr::ArrayInitElem(_tidx, eidx) => {
                    let len = pop_index(&mut stack)?;
                    let src_idx = pop_index(&mut stack)?;
                    let dst_idx = pop_index(&mut stack)?;
                    let WasmVal::GcRef(Some(id)) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null array reference".into()));
                    };
                    bulk_cost(budget, len)?;
                    let seg = if self.dropped_elements.borrow()[*eidx as usize] {
                        &[][..]
                    } else {
                        &self.evaluated_elements[*eidx as usize][..]
                    };
                    let src_range = table_span(src_idx, len, seg.len())?;
                    let mut packed = Vec::with_capacity(len);
                    for &v in &seg[src_range] {
                        packed.push(self.pack_field_val(v)?);
                    }
                    let heap = self.gc_heap.borrow();
                    let Some(GcObject::Array { elems, .. }) =
                        heap.get(id as usize).map(|rc| rc.as_ref())
                    else {
                        return Err(WasmExecError::Trap("Wasm trap: invalid array reference".into()));
                    };
                    let mut elems = elems.borrow_mut();
                    let dst_range = table_span(dst_idx, len, elems.len())?;
                    elems[dst_range].clone_from_slice(&packed);
                }
                Instr::RefTest {
                    heap_type,
                    nullable,
                } => {
                    let v = pop_val(&mut stack)?;
                    stack.push(WasmVal::I32(i32::from(
                        self.matches_heap_type(v, *heap_type, *nullable),
                    )));
                }
                Instr::RefCast {
                    heap_type,
                    nullable,
                } => {
                    let v = pop_val(&mut stack)?;
                    if !self.matches_heap_type(v, *heap_type, *nullable) {
                        return Err(WasmExecError::Trap(String::from("Wasm trap: cast failure")));
                    }
                    stack.push(v);
                }
                Instr::BrOnCast {
                    flags,
                    label_idx,
                    dst_ht,
                    ..
                } => {
                    let v = pop_val(&mut stack)?;
                    let dst_nullable = (flags & 2) != 0;
                    stack.push(v);
                    if self.matches_heap_type(v, *dst_ht, dst_nullable) {
                        pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), *label_idx as usize)?;
                    }
                }
                Instr::BrOnCastFail {
                    flags,
                    label_idx,
                    dst_ht,
                    ..
                } => {
                    let v = pop_val(&mut stack)?;
                    let dst_nullable = (flags & 2) != 0;
                    stack.push(v);
                    if !self.matches_heap_type(v, *dst_ht, dst_nullable) {
                        pc = branch_to(&mut stack, &mut labels, &mut handlers, calls.len(), *label_idx as usize)?;
                    }
                }
                Instr::AnyConvertExtern => {
                    let v = pop_val(&mut stack)?;
                    let out = match v {
                        WasmVal::Ref(None) | WasmVal::GcRef(None) => WasmVal::GcRef(None),
                        WasmVal::Ref(Some(ext)) => {
                            let id = self.alloc_gc(GcObject::ExternWrap {
                                owner_id: self.owner_id,
                                slot: Some(ext),
                            })?;
                            WasmVal::GcRef(Some(id))
                        }
                        WasmVal::GcRef(Some(id)) => {
                            if let Some(res) = self.unwrap_extern_of_any(id) {
                                res?
                            } else {
                                v
                            }
                        }
                        other => other,
                    };
                    stack.push(out);
                }
                Instr::ExternConvertAny => {
                    let v = pop_val(&mut stack)?;
                    let out = match v {
                        WasmVal::GcRef(None) | WasmVal::Ref(None) => WasmVal::Ref(None),
                        WasmVal::GcRef(Some(id)) => self.wrap_any_as_extern(id)?,
                        WasmVal::I31(x) => {
                            let wrap_id = self.alloc_gc(GcObject::ExternOfAny {
                                val: GcFieldVal::Scalar(WasmVal::I31(x)),
                            })?;
                            WasmVal::GcRef(Some(wrap_id))
                        }
                        other => other,
                    };
                    stack.push(out);
                }
                Instr::RefI31 => {
                    let v = pop_val(&mut stack)?;
                    stack.push(WasmVal::I31(v.as_i32()? & 0x7FFF_FFFF));
                }
                Instr::I31GetS => {
                    let WasmVal::I31(v) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null i31 reference".into()));
                    };
                    stack.push(WasmVal::I32((v << 1) >> 1));
                }
                Instr::I31GetU => {
                    let WasmVal::I31(v) = pop_val(&mut stack)? else {
                        return Err(WasmExecError::Trap("Wasm trap: null i31 reference".into()));
                    };
                    stack.push(WasmVal::I32(v & 0x7FFF_FFFF));
                }
            }
        }
    }

    #[inline]
    fn resolve_mem_addr(
        &self,
        stack: &mut Vec<WasmVal>,
        mem: &WasmMemory,
        offset: u64,
    ) -> Result<usize, String> {
        let base = if mem.memory64 {
            pop_val(stack)?.as_i64()? as u64
        } else {
            pop_val(stack)?.as_i32()? as u32 as u64
        };
        let addr = base
            .checked_add(offset)
            .ok_or("Wasm memory address overflow")?;
        usize::try_from(addr).map_err(|_| String::from("Wasm memory address overflow"))
    }

    #[inline]
    fn mem_read(
        &self,
        stack: &mut Vec<WasmVal>,
        ma: MemArg,
        len: usize,
    ) -> Result<[u8; 8], String> {
        let mem = self
            .memories
            .get(ma.mem_idx as usize)
            .ok_or("No Wasm memory defined")?;
        let addr = self.resolve_mem_addr(stack, mem, ma.offset)?;
        let mut out = [0u8; 8];
        mem.read_bytes(addr, &mut out[..len])?;
        Ok(out)
    }

    #[inline]
    fn mem_write(&self, stack: &mut Vec<WasmVal>, ma: MemArg, src: &[u8]) -> Result<(), String> {
        let mem = self
            .memories
            .get(ma.mem_idx as usize)
            .ok_or("No Wasm memory defined")?;
        let addr = self.resolve_mem_addr(stack, mem, ma.offset)?;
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
    handlers: &mut Vec<HandlerFrame>,
    call_depth: usize,
    depth: usize,
) -> Result<usize, String> {
    if depth >= labels.len() {
        return Err(String::from("Invalid WebAssembly branch depth"));
    }
    let target_label_idx = labels.len() - 1 - depth;
    let frame = labels[target_label_idx];
    if frame.is_loop {
        labels.truncate(target_label_idx + 1);
    } else {
        labels.truncate(target_label_idx);
    }
    trim_handlers(handlers, call_depth, labels.len());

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

fn pack_field_val_init(
    owner_id: u64,
    val: WasmVal,
    gc_heap: &[Rc<GcObject>],
) -> Result<GcFieldVal, String> {
    match val {
        WasmVal::GcRef(Some(cid)) => {
            let rc = gc_heap
                .get(cid as usize)
                .cloned()
                .ok_or("Invalid WebAssembly GC reference in const expr")?;
            Ok(GcFieldVal::Gc(rc))
        }
        WasmVal::Ref(Some(slot)) => Ok(GcFieldVal::Extern { owner_id, slot }),
        WasmVal::ExnRef(Some(_)) => {
            return Err("Cannot construct exception reference in const expr".into());
        }
        other => Ok(GcFieldVal::Scalar(other)),
    }
}

fn pack_field_val_init_opt(
    owner_id: u64,
    val: WasmVal,
    gc_heap: &[Rc<GcObject>],
) -> Result<Option<GcFieldVal>, String> {
    match val {
        WasmVal::GcRef(Some(_)) | WasmVal::Ref(Some(_)) | WasmVal::ExnRef(Some(_)) => {
            Ok(Some(pack_field_val_init(owner_id, val, gc_heap)?))
        }
        _ => Ok(None),
    }
}

fn intern_gc_init(
    rc: Rc<GcObject>,
    gc_heap: &mut Vec<Rc<GcObject>>,
    gc_intern: &mut HashMap<usize, u32>,
) -> Result<u32, String> {
    let ptr = Rc::as_ptr(&rc) as usize;
    if let Some(&existing) = gc_intern.get(&ptr) {
        return Ok(existing);
    }
    if gc_heap.len() >= MAX_GC_OBJECTS {
        return Err("Wasm GC heap limit exceeded".into());
    }
    let id = gc_heap.len() as u32;
    gc_heap.push(rc);
    gc_intern.insert(ptr, id);
    Ok(id)
}

fn push_gc_init(
    obj: GcObject,
    gc_heap: &mut Vec<Rc<GcObject>>,
    gc_intern: &mut HashMap<usize, u32>,
) -> Result<u32, String> {
    intern_gc_init(Rc::new(obj), gc_heap, gc_intern)
}

#[allow(clippy::too_many_arguments)]
fn eval_const_expr(
    module: &WasmModule,
    type_defs_rc: &Rc<[SubType]>,
    owner_id: u64,
    expr: &[Instr],
    globals: &[WasmGlobal],
    refs: &Option<HashMap<u32, u32>>,
    gc_heap: &mut Vec<Rc<GcObject>>,
    gc_intern: &mut HashMap<usize, u32>,
) -> Result<WasmVal, String> {
    let mut stack = Vec::new();
    for ins in expr {
        match ins {
            Instr::I32Const(v) => stack.push(WasmVal::I32(*v)),
            Instr::I64Const(v) => stack.push(WasmVal::I64(*v)),
            Instr::F32Const(v) => stack.push(WasmVal::F32(*v)),
            Instr::F64Const(v) => stack.push(WasmVal::F64(*v)),
            Instr::Simd(s) if matches!(**s, SimdOp::V128Const(_)) => {
                if let SimdOp::V128Const(b) = **s {
                    stack.push(WasmVal::V128(u128::from_le_bytes(b)));
                }
            }
            Instr::GlobalGet(idx) => {
                let g = globals
                    .get(*idx as usize)
                    .ok_or("Invalid global in const expr")?;
                let entry = g.gc_entry.borrow().clone();
                let val = if let Some(fv) = entry {
                    match fv {
                        GcFieldVal::Scalar(v) => v,
                        GcFieldVal::Gc(rc) => {
                            let id = intern_gc_init(rc, gc_heap, gc_intern)?;
                            WasmVal::GcRef(Some(id))
                        }
                        GcFieldVal::Extern { owner_id: oid, slot } => {
                            if oid == owner_id || refs.is_some() {
                                WasmVal::Ref(Some(slot))
                            } else {
                                return Err(String::from(
                                    "Foreign reference cannot be accessed in another standalone instance",
                                ));
                            }
                        }
                        GcFieldVal::LocalExn { owner_id: oid, id, .. } => {
                            if oid == owner_id {
                                WasmVal::ExnRef(Some(id))
                            } else {
                                return Err(String::from(
                                    "Foreign exception reference cannot be accessed in const expr",
                                ));
                            }
                        }
                    }
                } else {
                    *g.value.borrow()
                };
                stack.push(val);
            }
            Instr::I64Add => bin_i64(&mut stack, i64::wrapping_add)?,
            Instr::I64Sub => bin_i64(&mut stack, i64::wrapping_sub)?,
            Instr::I64Mul => bin_i64(&mut stack, i64::wrapping_mul)?,
            Instr::I32Add => bin_i32(&mut stack, i32::wrapping_add)?,
            Instr::I32Sub => bin_i32(&mut stack, i32::wrapping_sub)?,
            Instr::I32Mul => bin_i32(&mut stack, i32::wrapping_mul)?,
            Instr::RefNull(ht) => {
                stack.push(WasmVal::default_for(ValType::canonical_ref(*ht, true)));
            }
            Instr::RefFunc(idx) => stack.push(WasmVal::Ref(Some(address(refs, *idx)?))),
            Instr::RefI31 => {
                let v = pop_val(&mut stack)?.as_i32()?;
                stack.push(WasmVal::I31(v & 0x7FFF_FFFF));
            }
            Instr::StructNew(tidx) => {
                let def = module.struct_def(*tidx).ok_or("Invalid struct type in const expr")?;
                let base = stack.len().checked_sub(def.len()).ok_or("Stack underflow")?;
                let raw = stack.split_off(base);
                let mut fields = Vec::with_capacity(def.len());
                for (val, ft) in raw.into_iter().zip(def) {
                    fields.push(pack_field_val_init(
                        owner_id,
                        pack_val(ft.storage, val)?,
                        gc_heap,
                    )?);
                }
                let id = push_gc_init(
                    GcObject::Struct {
                        type_defs: Rc::clone(type_defs_rc),
                        type_idx: *tidx,
                        fields: RefCell::new(fields),
                    },
                    gc_heap,
                    gc_intern,
                )?;
                stack.push(WasmVal::GcRef(Some(id)));
            }
            Instr::StructNewDefault(tidx) => {
                let def = module.struct_def(*tidx).ok_or("Invalid struct type in const expr")?;
                let fields = def
                    .iter()
                    .map(|ft| GcFieldVal::Scalar(WasmVal::default_for_storage(ft.storage)))
                    .collect();
                let id = push_gc_init(
                    GcObject::Struct {
                        type_defs: Rc::clone(type_defs_rc),
                        type_idx: *tidx,
                        fields: RefCell::new(fields),
                    },
                    gc_heap,
                    gc_intern,
                )?;
                stack.push(WasmVal::GcRef(Some(id)));
            }
            Instr::ArrayNew(tidx) => {
                let len = pop_index(&mut stack)?;
                let init = pop_val(&mut stack)?;
                let ft = module.array_def(*tidx).ok_or("Invalid array type in const expr")?;
                if len > MAX_TABLE_SLOTS as usize {
                    return Err("Wasm GC limit exceeded".into());
                }
                let packed = pack_field_val_init(owner_id, pack_val(ft.storage, init)?, gc_heap)?;
                let id = push_gc_init(
                    GcObject::Array {
                        type_defs: Rc::clone(type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(vec![packed; len]),
                    },
                    gc_heap,
                    gc_intern,
                )?;
                stack.push(WasmVal::GcRef(Some(id)));
            }
            Instr::ArrayNewDefault(tidx) => {
                let len = pop_index(&mut stack)?;
                let ft = module.array_def(*tidx).ok_or("Invalid array type in const expr")?;
                if len > MAX_TABLE_SLOTS as usize {
                    return Err("Wasm GC limit exceeded".into());
                }
                let id = push_gc_init(
                    GcObject::Array {
                        type_defs: Rc::clone(type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(vec![
                            GcFieldVal::Scalar(WasmVal::default_for_storage(ft.storage));
                            len
                        ]),
                    },
                    gc_heap,
                    gc_intern,
                )?;
                stack.push(WasmVal::GcRef(Some(id)));
            }
            Instr::ArrayNewFixed(tidx, len) => {
                let ft = module.array_def(*tidx).ok_or("Invalid array type in const expr")?;
                let base = stack
                    .len()
                    .checked_sub(*len as usize)
                    .ok_or("Stack underflow")?;
                let raw = stack.split_off(base);
                let mut elems = Vec::with_capacity(raw.len());
                for v in raw {
                    elems.push(pack_field_val_init(owner_id, pack_val(ft.storage, v)?, gc_heap)?);
                }
                let id = push_gc_init(
                    GcObject::Array {
                        type_defs: Rc::clone(type_defs_rc),
                        type_idx: *tidx,
                        elem_storage: ft.storage,
                        elems: RefCell::new(elems),
                    },
                    gc_heap,
                    gc_intern,
                )?;
                stack.push(WasmVal::GcRef(Some(id)));
            }
            Instr::AnyConvertExtern => {
                let v = pop_val(&mut stack)?;
                let out = match v {
                    WasmVal::Ref(None) | WasmVal::GcRef(None) => WasmVal::GcRef(None),
                    WasmVal::Ref(Some(ext)) => {
                        let id = push_gc_init(
                            GcObject::ExternWrap {
                                owner_id,
                                slot: Some(ext),
                            },
                            gc_heap,
                            gc_intern,
                        )?;
                        WasmVal::GcRef(Some(id))
                    }
                    WasmVal::GcRef(Some(id)) => {
                        let fv = match gc_heap.get(id as usize).map(|rc| rc.as_ref()) {
                            Some(GcObject::ExternOfAny { val }) => Some(val.clone()),
                            _ => None,
                        };
                        if let Some(fv) = fv {
                            match fv {
                                GcFieldVal::Scalar(s) => s,
                                GcFieldVal::Gc(rc) => {
                                    let new_id = intern_gc_init(rc, gc_heap, gc_intern)?;
                                    WasmVal::GcRef(Some(new_id))
                                }
                                GcFieldVal::Extern { owner_id: oid, slot } => {
                                    if oid == owner_id || refs.is_some() {
                                        WasmVal::Ref(Some(slot))
                                    } else {
                                        return Err("Foreign externref in const expr".into());
                                    }
                                }
                                GcFieldVal::LocalExn { .. } => {
                                    return Err("Foreign exception reference in const expr".into());
                                }
                            }
                        } else {
                            v
                        }
                    }
                    other => other,
                };
                stack.push(out);
            }
            Instr::ExternConvertAny => {
                let v = pop_val(&mut stack)?;
                let out = match v {
                    WasmVal::GcRef(None) | WasmVal::Ref(None) => WasmVal::Ref(None),
                    WasmVal::GcRef(Some(id)) => {
                        let rc = gc_heap
                            .get(id as usize)
                            .cloned()
                            .ok_or("Invalid WebAssembly GC reference in const expr")?;
                        match rc.as_ref() {
                            GcObject::ExternWrap { owner_id: oid, slot }
                                if *oid == owner_id || refs.is_some() =>
                            {
                                WasmVal::Ref(*slot)
                            }
                            GcObject::ExternWrap { .. } => {
                                return Err("Foreign externref in const expr".into());
                            }
                            GcObject::ExternOfAny { .. } => v,
                            _ => {
                                let wrap_id = push_gc_init(
                                    GcObject::ExternOfAny {
                                        val: GcFieldVal::Gc(rc),
                                    },
                                    gc_heap,
                                    gc_intern,
                                )?;
                                WasmVal::GcRef(Some(wrap_id))
                            }
                        }
                    }
                    WasmVal::I31(x) => {
                        let wrap_id = push_gc_init(
                            GcObject::ExternOfAny {
                                val: GcFieldVal::Scalar(WasmVal::I31(x)),
                            },
                            gc_heap,
                            gc_intern,
                        )?;
                        WasmVal::GcRef(Some(wrap_id))
                    }
                    other => other,
                };
                stack.push(out);
            }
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
