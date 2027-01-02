//! WebAssembly 1.0 + 2.0/3.0 extensions core value, type, memory, table,
//! tag, exception, GC, SIMD, and instruction definitions.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::shared::SharedBlock;

pub const WASM_PAGE_SIZE: usize = 65_536;
pub const MAX_MEMORY_PAGES: u32 = 4096;
pub const MAX_MEMORY64_PAGES: u64 = 1u64 << 48;
pub const MAX_TABLE_SLOTS: u32 = 1_048_576;
pub const MAX_GC_OBJECTS: usize = 1_048_576;
pub const MAX_EXN_OBJECTS: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapType {
    Func,
    NoFunc,
    Extern,
    NoExtern,
    Any,
    Eq,
    I31,
    Struct,
    Array,
    None,
    Exn,
    NoExn,
    TypeIdx(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    FuncRef,
    ExternRef,
    /// General reference type `(ref null ht)` (nullable = true) or `(ref ht)` (nullable = false).
    Ref(HeapType, bool),
}

impl ValType {
    #[inline]
    pub fn canonical_ref(ht: HeapType, nullable: bool) -> Self {
        match (ht, nullable) {
            (HeapType::Func, true) => Self::FuncRef,
            (HeapType::Extern, true) => Self::ExternRef,
            _ => Self::Ref(ht, nullable),
        }
    }

    #[inline]
    pub fn as_ref_type(self) -> Option<(HeapType, bool)> {
        match self {
            Self::FuncRef => Some((HeapType::Func, true)),
            Self::ExternRef => Some((HeapType::Extern, true)),
            Self::Ref(ht, nullable) => Some((ht, nullable)),
            _ => None,
        }
    }

    #[inline]
    pub fn is_ref(self) -> bool {
        self.as_ref_type().is_some()
    }

    #[inline]
    pub fn is_defaultable(self) -> bool {
        match self {
            Self::Ref(_, nullable) => nullable,
            _ => true,
        }
    }

    #[inline]
    pub fn is_subtype_of(self, expected: Self, type_defs: &[SubType]) -> bool {
        if self == expected {
            return true;
        }
        match (self.as_ref_type(), expected.as_ref_type()) {
            (Some((sub_ht, sub_null)), Some((sup_ht, sup_null))) => {
                (!sub_null || sup_null) && is_heap_subtype(sub_ht, sup_ht, type_defs)
            }
            _ => false,
        }
    }
}

pub fn is_heap_subtype(sub: HeapType, sup: HeapType, type_defs: &[SubType]) -> bool {
    if sub == sup {
        return true;
    }
    use HeapType::*;
    match (sub, sup) {
        (NoFunc, Func) | (NoExtern, Extern) | (NoExn, Exn) => true,
        (NoFunc, TypeIdx(t)) => matches!(
            type_defs.get(t as usize).map(|d| &d.composite),
            Some(CompositeType::Func(_))
        ),
        (None, Any | Eq | I31 | Struct | Array) => true,
        (None, TypeIdx(t)) => matches!(
            type_defs.get(t as usize).map(|d| &d.composite),
            Some(CompositeType::Struct(_) | CompositeType::Array(_))
        ),
        (I31 | Struct | Array, Eq | Any) => true,
        (Eq, Any) => true,
        (TypeIdx(t), Func) => matches!(
            type_defs.get(t as usize).map(|d| &d.composite),
            Some(CompositeType::Func(_))
        ),
        (TypeIdx(t), Struct | Eq | Any)
            if matches!(
                type_defs.get(t as usize).map(|d| &d.composite),
                Some(CompositeType::Struct(_))
            ) =>
        {
            true
        }
        (TypeIdx(t), Array | Eq | Any)
            if matches!(
                type_defs.get(t as usize).map(|d| &d.composite),
                Some(CompositeType::Array(_))
            ) =>
        {
            true
        }
        (TypeIdx(a), TypeIdx(b)) => {
            if a == b || canonical_type_eq(a, b, type_defs) {
                return true;
            }
            let mut stack = vec![a];
            let mut steps = 0usize;
            while let Some(cur) = stack.pop() {
                if steps >= 256 {
                    break;
                }
                steps += 1;
                let Some(def) = type_defs.get(cur as usize) else {
                    continue;
                };
                for &s in &def.supers {
                    if s == b || canonical_type_eq(s, b, type_defs) {
                        return true;
                    }
                    stack.push(s);
                }
            }
            false
        }
        _ => false,
    }
}

fn rec_group_bounds(type_defs: &[SubType], idx: u32) -> Option<(usize, usize)> {
    let target = type_defs.get(idx as usize)?.rec_group;
    let mut start = idx as usize;
    while start > 0 && type_defs[start - 1].rec_group == target {
        start -= 1;
    }
    let mut end = idx as usize + 1;
    while end < type_defs.len() && type_defs[end].rec_group == target {
        end += 1;
    }
    Some((start, end - start))
}

fn val_type_eq_in_rec(
    a: ValType,
    g1: (usize, usize),
    types_a: &[SubType],
    b: ValType,
    g2: (usize, usize),
    types_b: &[SubType],
    depth: usize,
) -> bool {
    match (a, b) {
        (ValType::Ref(h1, n1), ValType::Ref(h2, n2)) => {
            n1 == n2 && heap_type_eq_in_rec(h1, g1, types_a, h2, g2, types_b, depth)
        }
        _ => a == b,
    }
}

fn storage_type_eq_in_rec(
    a: StorageType,
    g1: (usize, usize),
    types_a: &[SubType],
    b: StorageType,
    g2: (usize, usize),
    types_b: &[SubType],
    depth: usize,
) -> bool {
    match (a, b) {
        (StorageType::Val(va), StorageType::Val(vb)) => {
            val_type_eq_in_rec(va, g1, types_a, vb, g2, types_b, depth)
        }
        _ => a == b,
    }
}

fn heap_type_eq_in_rec(
    a: HeapType,
    g1: (usize, usize),
    types_a: &[SubType],
    b: HeapType,
    g2: (usize, usize),
    types_b: &[SubType],
    depth: usize,
) -> bool {
    if depth > 64 {
        return false;
    }
    match (a, b) {
        (HeapType::TypeIdx(x), HeapType::TypeIdx(y)) => {
            let (xu, yu) = (x as usize, y as usize);
            let in1 = xu >= g1.0 && xu < g1.0 + g1.1;
            let in2 = yu >= g2.0 && yu < g2.0 + g2.1;
            if in1 || in2 {
                in1 && in2 && (xu - g1.0) == (yu - g2.0)
            } else {
                canonical_type_eq_across_depth(x, types_a, y, types_b, depth + 1)
            }
        }
        _ => a == b,
    }
}

fn canonical_type_eq_across_depth(
    a: u32,
    types_a: &[SubType],
    b: u32,
    types_b: &[SubType],
    depth: usize,
) -> bool {
    if a == b && std::ptr::eq(types_a, types_b) {
        return true;
    }
    if depth > 64 {
        return false;
    }
    let (Some(da), Some(db)) = (types_a.get(a as usize), types_b.get(b as usize)) else {
        return false;
    };
    if da.rec_index != db.rec_index {
        return false;
    }
    let (Some(g1), Some(g2)) = (rec_group_bounds(types_a, a), rec_group_bounds(types_b, b))
    else {
        return false;
    };
    if g1.1 != g2.1 {
        return false;
    }
    for k in 0..g1.1 {
        let (s1, s2) = (&types_a[g1.0 + k], &types_b[g2.0 + k]);
        if s1.is_final != s2.is_final || s1.supers.len() != s2.supers.len() {
            return false;
        }
        for (&sup1, &sup2) in s1.supers.iter().zip(&s2.supers) {
            if !heap_type_eq_in_rec(
                HeapType::TypeIdx(sup1),
                g1,
                types_a,
                HeapType::TypeIdx(sup2),
                g2,
                types_b,
                depth,
            ) {
                return false;
            }
        }
        let ok = match (&s1.composite, &s2.composite) {
            (CompositeType::Func(f1), CompositeType::Func(f2)) => {
                f1.params.len() == f2.params.len()
                    && f1.results.len() == f2.results.len()
                    && f1
                        .params
                        .iter()
                        .zip(&f2.params)
                        .all(|(&x, &y)| val_type_eq_in_rec(x, g1, types_a, y, g2, types_b, depth))
                    && f1
                        .results
                        .iter()
                        .zip(&f2.results)
                        .all(|(&x, &y)| val_type_eq_in_rec(x, g1, types_a, y, g2, types_b, depth))
            }
            (CompositeType::Struct(fs1), CompositeType::Struct(fs2)) => {
                fs1.len() == fs2.len()
                    && fs1.iter().zip(fs2).all(|(x, y)| {
                        x.mutable == y.mutable
                            && storage_type_eq_in_rec(
                                x.storage, g1, types_a, y.storage, g2, types_b, depth,
                            )
                    })
            }
            (CompositeType::Array(f1), CompositeType::Array(f2)) => {
                f1.mutable == f2.mutable
                    && storage_type_eq_in_rec(
                        f1.storage, g1, types_a, f2.storage, g2, types_b, depth,
                    )
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn val_type_eq_across(
    a: ValType,
    types_a: &[SubType],
    b: ValType,
    types_b: &[SubType],
    depth: usize,
) -> bool {
    match (a, b) {
        (ValType::Ref(h1, n1), ValType::Ref(h2, n2)) => {
            n1 == n2
                && match (h1, h2) {
                    (HeapType::TypeIdx(x), HeapType::TypeIdx(y)) => {
                        canonical_type_eq_across_depth(x, types_a, y, types_b, depth)
                    }
                    _ => h1 == h2,
                }
        }
        _ => a == b,
    }
}

pub fn canonical_type_eq(a: u32, b: u32, type_defs: &[SubType]) -> bool {
    canonical_type_eq_across_depth(a, type_defs, b, type_defs, 0)
}

/// Structural equality of two type indices drawn from potentially distinct modules.
pub fn canonical_type_eq_across(
    a: u32,
    types_a: &[SubType],
    b: u32,
    types_b: &[SubType],
) -> bool {
    canonical_type_eq_across_depth(a, types_a, b, types_b, 0)
}

/// Structural equality of two function signatures across distinct modules,
/// resolving concrete `TypeIdx` references against each module's `type_defs`.
pub fn func_type_eq_across(
    a: &FuncType,
    types_a: &[SubType],
    b: &FuncType,
    types_b: &[SubType],
) -> bool {
    a.params.len() == b.params.len()
        && a.results.len() == b.results.len()
        && a.params
            .iter()
            .zip(&b.params)
            .all(|(&x, &y)| val_type_eq_across(x, types_a, y, types_b, 0))
        && a.results
            .iter()
            .zip(&b.results)
            .all(|(&x, &y)| val_type_eq_across(x, types_a, y, types_b, 0))
}

/// Returns `true` if `src_tidx` in `src_defs` equals `target_tidx` in
/// `target_defs` or declares it (directly or transitively) as a supertype.
pub fn is_type_subtype_across(
    src_tidx: u32,
    src_defs: &[SubType],
    target_tidx: u32,
    target_defs: &[SubType],
) -> bool {
    let mut stack = vec![src_tidx];
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        if steps >= 256 {
            break;
        }
        steps += 1;
        if canonical_type_eq_across(cur, src_defs, target_tidx, target_defs) {
            return true;
        }
        if let Some(def) = src_defs.get(cur as usize) {
            stack.extend(def.supers.iter().copied());
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageType {
    Val(ValType),
    I8,
    I16,
}

impl StorageType {
    #[inline]
    pub fn val_type(self) -> ValType {
        match self {
            Self::Val(v) => v,
            Self::I8 | Self::I16 => ValType::I32,
        }
    }

    #[inline]
    pub fn is_defaultable(self) -> bool {
        match self {
            Self::Val(v) => v.is_defaultable(),
            Self::I8 | Self::I16 => true,
        }
    }

    #[inline]
    pub fn byte_width(self) -> Option<usize> {
        match self {
            Self::I8 => Some(1),
            Self::I16 => Some(2),
            Self::Val(ValType::I32 | ValType::F32) => Some(4),
            Self::Val(ValType::I64 | ValType::F64) => Some(8),
            Self::Val(ValType::V128) => Some(16),
            Self::Val(_) => None,
        }
    }

    #[inline]
    pub fn is_packed(self) -> bool {
        matches!(self, Self::I8 | Self::I16)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldType {
    pub storage: StorageType,
    pub mutable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompositeType {
    Func(FuncType),
    Struct(Vec<FieldType>),
    Array(FieldType),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubType {
    pub is_final: bool,
    pub supers: Vec<u32>,
    pub composite: CompositeType,
    pub rec_group: u32,
    pub rec_index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WasmVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    V128(u128),
    Ref(Option<u32>),
    I31(i32),
    GcRef(Option<u32>),
    ExnRef(Option<u32>),
}

impl WasmVal {
    pub fn default_for(ty: ValType) -> Self {
        match ty {
            ValType::I32 => Self::I32(0),
            ValType::I64 => Self::I64(0),
            ValType::F32 => Self::F32(0.0),
            ValType::F64 => Self::F64(0.0),
            ValType::V128 => Self::V128(0),
            ValType::FuncRef | ValType::ExternRef => Self::Ref(None),
            ValType::Ref(HeapType::Func | HeapType::NoFunc | HeapType::Extern | HeapType::NoExtern, _) => {
                Self::Ref(None)
            }
            ValType::Ref(HeapType::Exn | HeapType::NoExn, _) => Self::ExnRef(None),
            ValType::Ref(..) => Self::GcRef(None),
        }
    }

    pub fn default_for_storage(ty: StorageType) -> Self {
        match ty {
            StorageType::Val(v) => Self::default_for(v),
            StorageType::I8 | StorageType::I16 => Self::I32(0),
        }
    }

    #[inline]
    pub fn is_null_ref(self) -> bool {
        matches!(self, Self::Ref(None) | Self::GcRef(None) | Self::ExnRef(None))
    }

    #[inline]
    pub fn as_i32(self) -> Result<i32, String> {
        match self {
            Self::I32(v) => Ok(v),
            other => Err(format!("Expected i32 on Wasm stack, got {other:?}")),
        }
    }

    #[inline]
    pub fn as_i64(self) -> Result<i64, String> {
        match self {
            Self::I64(v) => Ok(v),
            other => Err(format!("Expected i64 on Wasm stack, got {other:?}")),
        }
    }

    #[inline]
    pub fn as_f32(self) -> Result<f32, String> {
        match self {
            Self::F32(v) => Ok(v),
            other => Err(format!("Expected f32 on Wasm stack, got {other:?}")),
        }
    }

    #[inline]
    pub fn as_f64(self) -> Result<f64, String> {
        match self {
            Self::F64(v) => Ok(v),
            other => Err(format!("Expected f64 on Wasm stack, got {other:?}")),
        }
    }

    #[inline]
    pub fn as_v128(self) -> Result<u128, String> {
        match self {
            Self::V128(v) => Ok(v),
            other => Err(format!("Expected v128 on Wasm stack, got {other:?}")),
        }
    }

    pub fn to_f64_lossy(self) -> f64 {
        match self {
            Self::I32(v) => v as f64,
            Self::I64(v) => v as f64,
            Self::F32(v) => v as f64,
            Self::F64(v) => v,
            Self::V128(_) => 0.0,
            Self::I31(v) => v as f64,
            Self::Ref(Some(idx)) | Self::GcRef(Some(idx)) | Self::ExnRef(Some(idx)) => idx as f64,
            Self::Ref(None) | Self::GcRef(None) | Self::ExnRef(None) => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

static NEXT_TAG_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct WasmTag {
    pub identity: u64,
    pub func_type: FuncType,
    /// Originating module's type definitions for canonical cross-module
    /// comparison of concrete GC reference parameters (`None` for JS-created tags).
    pub type_defs: Option<Rc<[SubType]>>,
}

impl WasmTag {
    pub const JS_EXCEPTION_IDENTITY: u64 = 0;

    pub fn new(func_type: FuncType) -> Self {
        let identity = NEXT_TAG_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            identity,
            func_type,
            type_defs: None,
        }
    }

    pub fn new_with_types(func_type: FuncType, type_defs: Rc<[SubType]>) -> Self {
        let identity = NEXT_TAG_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            identity,
            func_type,
            type_defs: Some(type_defs),
        }
    }

    pub fn js_sentinel() -> Self {
        Self {
            identity: Self::JS_EXCEPTION_IDENTITY,
            func_type: FuncType {
                params: Vec::new(),
                results: Vec::new(),
            },
            type_defs: None,
        }
    }

    /// Structural canonical match against `expected` in `expected_defs`.
    pub fn matches_sig_across(&self, expected: &FuncType, expected_defs: &[SubType]) -> bool {
        let src_defs = self.type_defs.as_deref().unwrap_or(&[]);
        func_type_eq_across(&self.func_type, src_defs, expected, expected_defs)
    }

    #[inline]
    pub fn is_js_exception(&self) -> bool {
        self.identity == Self::JS_EXCEPTION_IDENTITY
    }
}

#[derive(Debug, Clone)]
pub struct WasmException {
    pub tag: Rc<WasmTag>,
    pub payload: Vec<WasmVal>,
    /// Ownership-aware backing entries for GC objects, tagged extern/func refs,
    /// and instance-local `exnref` handles carried across instance boundaries.
    pub gc_payload: Vec<Option<GcFieldVal>>,
    /// Index into embedder JS exception slot list when wrapping a non-Wasm JS exception.
    pub js_handle: Option<u32>,
}

impl WasmException {
    /// Trace any embedder externref handles retained inside ownership-aware
    /// GC objects carried by this exception's payload.
    pub fn trace_extern_refs(&self, mark: impl FnMut(u32)) {
        self.trace_refs(mark, |_| {});
    }

    /// Trace both embedder externref slots and retained JS exception handles
    /// reachable from this exception (including nested `exnref`/GC cycles).
    pub fn trace_refs(&self, mut mark: impl FnMut(u32), mut mark_js_exn: impl FnMut(u32)) {
        if let Some(h) = self.js_handle {
            mark_js_exn(h);
        }
        let mut gc_work = Vec::new();
        let mut nested_exns = Vec::new();
        for v in &self.payload {
            if let WasmVal::Ref(Some(slot)) = *v {
                mark(slot);
            }
        }
        for entry in self.gc_payload.iter().flatten() {
            match entry {
                GcFieldVal::Extern { slot, .. } => mark(*slot),
                GcFieldVal::Gc(rc) => gc_work.push(Rc::clone(rc)),
                GcFieldVal::LocalExn { exn, .. } => nested_exns.push(Rc::clone(exn)),
                GcFieldVal::Scalar(_) => {}
            }
        }
        if !gc_work.is_empty() || !nested_exns.is_empty() {
            trace_graph_roots(gc_work, nested_exns, None, mark, mark_js_exn, |_| {});
        }
    }
}

#[derive(Debug, Clone)]
pub enum WasmExecError {
    Trap(String),
    Exception(Rc<WasmException>),
}

impl std::fmt::Display for WasmExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Trap(msg) => f.write_str(msg),
            Self::Exception(exn) => {
                if exn.tag.is_js_exception() {
                    write!(f, "uncaught JavaScript exception")
                } else {
                    write!(f, "uncaught WebAssembly.Exception")
                }
            }
        }
    }
}

impl From<String> for WasmExecError {
    fn from(msg: String) -> Self {
        Self::Trap(msg)
    }
}

impl From<&str> for WasmExecError {
    fn from(msg: &str) -> Self {
        Self::Trap(msg.to_owned())
    }
}

#[derive(Debug, Clone)]
pub enum GcFieldVal {
    Scalar(WasmVal),
    Gc(Rc<GcObject>),
    /// `WasmVal::Ref(Some(slot))` tagged with its owning `WasmInstance` id so
    /// foreign standalone instances never alias local reference slots.
    Extern {
        owner_id: u64,
        slot: u32,
    },
    /// Shared exception reference (`exnref`) retaining the underlying
    /// `Rc<WasmException>` so globals, tables, and GC fields preserve it across instances.
    LocalExn {
        owner_id: u64,
        id: u32,
        exn: Rc<WasmException>,
    },
}

#[derive(Debug, Clone)]
pub enum GcObject {
    Struct {
        type_defs: Rc<[SubType]>,
        type_idx: u32,
        fields: RefCell<Vec<GcFieldVal>>,
    },
    Array {
        type_defs: Rc<[SubType]>,
        type_idx: u32,
        elem_storage: StorageType,
        elems: RefCell<Vec<GcFieldVal>>,
    },
    ExternWrap {
        owner_id: u64,
        slot: Option<u32>,
    },
    /// Externalized view of a Wasm `anyref` (`struct`, `array`, or `i31`)
    /// created by `extern.convert_any`. Matches only `extern` and unwraps
    /// back to the exact original value on `any.convert_extern`.
    ExternOfAny {
        val: GcFieldVal,
    },
}

pub(crate) fn trace_gc_graph(
    work: Vec<Rc<GcObject>>,
    owner_filter: Option<u64>,
    mark: impl FnMut(u32),
    mark_js_exn: impl FnMut(u32),
) {
    trace_graph_roots(work, Vec::new(), owner_filter, mark, mark_js_exn, |_| {});
}

fn trace_graph_roots(
    mut work: Vec<Rc<GcObject>>,
    mut exn_work: Vec<Rc<WasmException>>,
    owner_filter: Option<u64>,
    mut mark: impl FnMut(u32),
    mut mark_js_exn: impl FnMut(u32),
    mut mark_gc: impl FnMut(usize),
) {
    let mut visited_gc = std::collections::HashSet::<usize>::new();
    let mut visited_exn = std::collections::HashSet::<usize>::new();
    let visit_field = |v: &GcFieldVal,
                       work: &mut Vec<Rc<GcObject>>,
                       exn_work: &mut Vec<Rc<WasmException>>,
                       mark: &mut dyn FnMut(u32)| {
        match v {
            GcFieldVal::Extern { owner_id, slot } => {
                if owner_filter.is_none_or(|o| *owner_id == o) {
                    mark(*slot);
                }
            }
            GcFieldVal::Gc(child) => work.push(Rc::clone(child)),
            GcFieldVal::LocalExn { exn, .. } => exn_work.push(Rc::clone(exn)),
            GcFieldVal::Scalar(_) => {}
        }
    };
    while !work.is_empty() || !exn_work.is_empty() {
        while let Some(obj) = work.pop() {
            let ptr = Rc::as_ptr(&obj) as usize;
            if !visited_gc.insert(ptr) {
                continue;
            }
            mark_gc(ptr);
            match obj.as_ref() {
                GcObject::ExternWrap {
                    owner_id,
                    slot: Some(slot),
                } => {
                    if owner_filter.is_none_or(|o| *owner_id == o) {
                        mark(*slot);
                    }
                }
                GcObject::ExternWrap { slot: None, .. } => {}
                GcObject::ExternOfAny { val } => {
                    visit_field(val, &mut work, &mut exn_work, &mut mark)
                }
                GcObject::Struct { fields, .. } => {
                    for v in fields.borrow().iter() {
                        visit_field(v, &mut work, &mut exn_work, &mut mark);
                    }
                }
                GcObject::Array { elems, .. } => {
                    for v in elems.borrow().iter() {
                        visit_field(v, &mut work, &mut exn_work, &mut mark);
                    }
                }
            }
        }
        while let Some(exn) = exn_work.pop() {
            let ptr = Rc::as_ptr(&exn) as usize;
            if !visited_exn.insert(ptr) {
                continue;
            }
            if let Some(h) = exn.js_handle {
                mark_js_exn(h);
            }
            for v in &exn.payload {
                if let WasmVal::Ref(Some(slot)) = *v {
                    mark(slot);
                }
            }
            for entry in exn.gc_payload.iter().flatten() {
                visit_field(entry, &mut work, &mut exn_work, &mut mark);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub min: u64,
    pub max: Option<u64>,
    pub shared: bool,
    pub memory64: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct TableType {
    pub elem_type: ValType,
    pub limits: Limits,
}

#[derive(Debug, Clone, Copy)]
pub struct GlobalType {
    pub val_type: ValType,
    pub mutable: bool,
}

#[derive(Debug, Clone)]
pub enum ImportKind {
    Func(u32),
    Table(TableType),
    Memory(Limits),
    Global(GlobalType),
    Tag(u32),
}

#[derive(Debug, Clone)]
pub struct ImportEntry {
    pub module: String,
    pub name: String,
    pub kind: ImportKind,
}

#[derive(Debug, Clone, Copy)]
pub enum ExportKind {
    Func(u32),
    Table(u32),
    Memory(u32),
    Global(u32),
    Tag(u32),
}

#[derive(Debug, Clone)]
pub struct ExportEntry {
    pub name: String,
    pub kind: ExportKind,
}

type MemoryStorage = Rc<RefCell<Vec<u8>>>;

#[derive(Debug, Clone)]
enum MemoryInner {
    Local(Rc<RefCell<(MemoryStorage, Rc<Cell<bool>>)>>),
    Shared(Arc<SharedBlock>),
}

#[derive(Debug, Clone)]
pub struct WasmMemory {
    inner: MemoryInner,
    pub max_pages: Option<u64>,
    pub memory64: bool,
}

impl WasmMemory {
    pub fn new(min_pages: u64, max_pages: Option<u64>) -> Result<Self, String> {
        Self::new_with_limits(Limits {
            min: min_pages,
            max: max_pages,
            shared: false,
            memory64: false,
        })
    }

    pub fn new_with_limits(lim: Limits) -> Result<Self, String> {
        let spec_max = if lim.memory64 {
            MAX_MEMORY64_PAGES
        } else {
            65_536
        };
        if lim.min > spec_max || lim.max.is_some_and(|max| max < lim.min || max > spec_max) {
            return Err(String::from("Invalid WebAssembly memory limits"));
        }
        if lim.shared {
            let max = lim
                .max
                .ok_or_else(|| String::from("Shared memory requires a maximum limit"))?;
            return Self::new_shared_with_addr(lim.min, max, lim.memory64);
        }
        if lim.min > MAX_MEMORY_PAGES as u64 {
            return Err(String::from(
                "WebAssembly memory exceeds 256 MiB sandbox limit",
            ));
        }
        let bytes = lim.min as usize * WASM_PAGE_SIZE;
        let mut data = Vec::new();
        data.try_reserve_exact(bytes)
            .map_err(|_| "Unable to reserve Wasm memory")?;
        data.resize(bytes, 0);
        let mut mem = Self::from_shared(Rc::new(RefCell::new(data)), lim.max);
        mem.memory64 = lim.memory64;
        Ok(mem)
    }

    pub fn new_shared(min_pages: u64, max_pages: u64) -> Result<Self, String> {
        Self::new_shared_with_addr(min_pages, max_pages, false)
    }

    pub fn new_shared_with_addr(
        min_pages: u64,
        max_pages: u64,
        memory64: bool,
    ) -> Result<Self, String> {
        let spec_max = if memory64 { MAX_MEMORY64_PAGES } else { 65_536 };
        if max_pages < min_pages || max_pages > spec_max {
            return Err(String::from("Invalid shared WebAssembly memory limits"));
        }
        if min_pages > MAX_MEMORY_PAGES as u64 {
            return Err(String::from(
                "WebAssembly memory exceeds 256 MiB sandbox limit",
            ));
        }
        let cap_pages = max_pages.min(MAX_MEMORY_PAGES as u64);
        let initial = min_pages as usize * WASM_PAGE_SIZE;
        let maximum = cap_pages as usize * WASM_PAGE_SIZE;
        let block = SharedBlock::allocate(initial, maximum)
            .ok_or_else(|| String::from("Unable to reserve shared Wasm memory"))?;
        Ok(Self {
            inner: MemoryInner::Shared(Arc::new(block)),
            max_pages: Some(max_pages),
            memory64,
        })
    }

    pub fn from_shared_block(block: Arc<SharedBlock>, max_pages: u64, memory64: bool) -> Self {
        Self {
            inner: MemoryInner::Shared(block),
            max_pages: Some(max_pages),
            memory64,
        }
    }

    pub fn from_shared(data: Rc<RefCell<Vec<u8>>>, max_pages: Option<u64>) -> Self {
        Self {
            inner: MemoryInner::Local(Rc::new(RefCell::new((data, Rc::new(Cell::new(false)))))),
            max_pages,
            memory64: false,
        }
    }

    #[inline]
    pub fn is_shared(&self) -> bool {
        matches!(self.inner, MemoryInner::Shared(_))
    }

    #[inline]
    pub fn shared_block(&self) -> Option<&Arc<SharedBlock>> {
        match &self.inner {
            MemoryInner::Shared(b) => Some(b),
            MemoryInner::Local(_) => None,
        }
    }

    pub fn local_data(&self) -> Option<MemoryStorage> {
        match &self.inner {
            MemoryInner::Local(s) => Some(s.borrow().0.clone()),
            MemoryInner::Shared(_) => None,
        }
    }

    pub fn data(&self) -> MemoryStorage {
        self.local_data().expect("expected non-shared WasmMemory")
    }

    /// This flag stays alive with a fixed-length ArrayBuffer. Every
    /// successful grow (even by zero pages) detaches that former buffer.
    pub fn detach_flag(&self) -> Rc<Cell<bool>> {
        match &self.inner {
            MemoryInner::Local(s) => s.borrow().1.clone(),
            MemoryInner::Shared(_) => Rc::new(Cell::new(false)),
        }
    }

    pub fn byte_len(&self) -> usize {
        match &self.inner {
            MemoryInner::Local(s) => s.borrow().0.borrow().len(),
            MemoryInner::Shared(b) => b.len(),
        }
    }

    pub fn pages(&self) -> u64 {
        (self.byte_len() / WASM_PAGE_SIZE) as u64
    }

    pub fn grow(&self, delta_pages: u64) -> i64 {
        match &self.inner {
            MemoryInner::Shared(block) => {
                let max = self.max_pages.unwrap_or(MAX_MEMORY_PAGES as u64);
                block.grow_pages(delta_pages, max)
            }
            MemoryInner::Local(storage) => {
                let cur = self.pages();
                let Some(new_pages) = cur.checked_add(delta_pages) else {
                    return -1;
                };
                if new_pages > MAX_MEMORY_PAGES as u64 {
                    return -1;
                }
                if let Some(max) = self.max_pages {
                    if new_pages > max {
                        return -1;
                    }
                }
                let bytes = new_pages as usize * WASM_PAGE_SIZE;
                let mut slot = storage.borrow_mut();
                let data = slot.0.clone();
                let Ok(mut buf) = data.try_borrow_mut() else {
                    return -1;
                };
                let additional = bytes.saturating_sub(buf.len());
                if buf.try_reserve_exact(additional).is_err() {
                    return -1;
                }
                buf.resize(bytes, 0);
                if Rc::strong_count(&slot.1) > 1 || Rc::strong_count(&data) > 2 {
                    let new_storage = std::mem::take(&mut *buf);
                    slot.1.set(true);
                    *slot = (
                        Rc::new(RefCell::new(new_storage)),
                        Rc::new(Cell::new(false)),
                    );
                }
                cur as i64
            }
        }
    }

    pub fn read_bytes(&self, addr: usize, dst: &mut [u8]) -> Result<(), String> {
        let end = addr
            .checked_add(dst.len())
            .ok_or("Wasm memory address overflow")?;
        match &self.inner {
            MemoryInner::Local(storage) => {
                let data = storage.borrow().0.clone();
                let buf = data.borrow();
                if end > buf.len() {
                    return Err(format!(
                        "Wasm trap: out of bounds memory load at {addr}..{end} (len {})",
                        buf.len()
                    ));
                }
                dst.copy_from_slice(&buf[addr..end]);
                Ok(())
            }
            MemoryInner::Shared(block) => {
                let len = block.len();
                if end > len {
                    return Err(format!(
                        "Wasm trap: out of bounds memory load at {addr}..{end} (len {len})"
                    ));
                }
                block.read(addr, dst);
                Ok(())
            }
        }
    }

    pub fn write_bytes(&self, addr: usize, src: &[u8]) -> Result<(), String> {
        let end = addr
            .checked_add(src.len())
            .ok_or("Wasm memory address overflow")?;
        match &self.inner {
            MemoryInner::Local(storage) => {
                let data = storage.borrow().0.clone();
                let mut buf = data.borrow_mut();
                if end > buf.len() {
                    return Err(format!(
                        "Wasm trap: out of bounds memory store at {addr}..{end} (len {})",
                        buf.len()
                    ));
                }
                buf[addr..end].copy_from_slice(src);
                Ok(())
            }
            MemoryInner::Shared(block) => {
                let len = block.len();
                if end > len {
                    return Err(format!(
                        "Wasm trap: out of bounds memory store at {addr}..{end} (len {len})"
                    ));
                }
                block.write(addr, src);
                Ok(())
            }
        }
    }

    pub fn copy_within(&self, src: usize, dst: usize, n: usize) -> Result<(), String> {
        let src_end = src
            .checked_add(n)
            .ok_or("Wasm trap: memory.copy overflow")?;
        let dst_end = dst
            .checked_add(n)
            .ok_or("Wasm trap: memory.copy overflow")?;
        match &self.inner {
            MemoryInner::Local(storage) => {
                let data = storage.borrow().0.clone();
                let mut buf = data.borrow_mut();
                if src_end > buf.len() || dst_end > buf.len() {
                    return Err(String::from("Wasm trap: memory.copy out of bounds"));
                }
                buf.copy_within(src..src_end, dst);
                Ok(())
            }
            MemoryInner::Shared(block) => {
                let len = block.len();
                if src_end > len || dst_end > len {
                    return Err(String::from("Wasm trap: memory.copy out of bounds"));
                }
                block.copy_within(src, dst, n);
                Ok(())
            }
        }
    }

    pub fn fill_bytes(&self, dst: usize, n: usize, val: u8) -> Result<(), String> {
        let dst_end = dst
            .checked_add(n)
            .ok_or("Wasm trap: memory.fill overflow")?;
        match &self.inner {
            MemoryInner::Local(storage) => {
                let data = storage.borrow().0.clone();
                let mut buf = data.borrow_mut();
                if dst_end > buf.len() {
                    return Err(String::from("Wasm trap: memory.fill out of bounds"));
                }
                buf[dst..dst_end].fill(val);
                Ok(())
            }
            MemoryInner::Shared(block) => {
                let len = block.len();
                if dst_end > len {
                    return Err(String::from("Wasm trap: memory.fill out of bounds"));
                }
                block.fill(dst, n, val);
                Ok(())
            }
        }
    }

    pub fn atomic_load(&self, addr: usize, width: usize) -> Result<u64, String> {
        if !addr.is_multiple_of(width) {
            return Err(String::from("Wasm trap: unaligned atomic"));
        }
        let end = addr
            .checked_add(width)
            .ok_or("Wasm memory address overflow")?;
        match &self.inner {
            MemoryInner::Shared(block) => {
                if end > block.len() {
                    return Err(String::from("Wasm trap: out of bounds atomic load"));
                }
                Ok(block.load(addr, width))
            }
            MemoryInner::Local(storage) => {
                let data = storage.borrow().0.clone();
                let buf = data.borrow();
                if end > buf.len() {
                    return Err(String::from("Wasm trap: out of bounds atomic load"));
                }
                let mut raw = [0u8; 8];
                raw[..width].copy_from_slice(&buf[addr..end]);
                Ok(u64::from_le_bytes(raw))
            }
        }
    }

    pub fn atomic_update(
        &self,
        addr: usize,
        width: usize,
        f: impl Fn(u64) -> u64,
    ) -> Result<u64, String> {
        if !addr.is_multiple_of(width) {
            return Err(String::from("Wasm trap: unaligned atomic"));
        }
        let end = addr
            .checked_add(width)
            .ok_or("Wasm memory address overflow")?;
        match &self.inner {
            MemoryInner::Shared(block) => {
                if end > block.len() {
                    return Err(String::from("Wasm trap: out of bounds atomic access"));
                }
                Ok(block.update(addr, width, f))
            }
            MemoryInner::Local(storage) => {
                let data = storage.borrow().0.clone();
                let mut buf = data.borrow_mut();
                if end > buf.len() {
                    return Err(String::from("Wasm trap: out of bounds atomic access"));
                }
                let mut raw = [0u8; 8];
                raw[..width].copy_from_slice(&buf[addr..end]);
                let old = u64::from_le_bytes(raw);
                let next = f(old).to_le_bytes();
                buf[addr..end].copy_from_slice(&next[..width]);
                Ok(old)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableRefKind {
    Ref,
    GcRef,
    I31,
    ExnRef,
}

impl TableRefKind {
    pub fn default_for(ty: ValType) -> Self {
        match ty {
            ValType::Ref(HeapType::Exn | HeapType::NoExn, _) => Self::ExnRef,
            ValType::Ref(HeapType::I31, _) => Self::I31,
            ValType::Ref(
                HeapType::Any
                | HeapType::Eq
                | HeapType::Struct
                | HeapType::Array
                | HeapType::None,
                _,
            ) => Self::GcRef,
            _ => Self::Ref,
        }
    }

    pub fn from_val(v: WasmVal) -> Result<(Option<u32>, Self), String> {
        match v {
            WasmVal::Ref(r) => Ok((r, Self::Ref)),
            WasmVal::GcRef(r) => Ok((r, Self::GcRef)),
            WasmVal::I31(x) => Ok((Some(x as u32), Self::I31)),
            WasmVal::ExnRef(r) => Ok((r, Self::ExnRef)),
            _ => Err("Expected reference".into()),
        }
    }

    pub fn into_val(self, payload: Option<u32>, elem_type: ValType) -> WasmVal {
        match (self, payload) {
            (_, None) => WasmVal::default_for(elem_type),
            (Self::Ref, r) => WasmVal::Ref(r),
            (Self::GcRef, r) => WasmVal::GcRef(r),
            (Self::I31, Some(x)) => WasmVal::I31(x as i32),
            (Self::ExnRef, r) => WasmVal::ExnRef(r),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WasmTableMeta {
    pub max: Option<u32>,
    /// Originating module's type definitions for canonical cross-module
    /// comparison of concrete reference element types (`None` for JS-created tables).
    pub type_defs: Option<Rc<[SubType]>>,
}

#[derive(Debug, Clone)]
pub struct WasmTable {
    pub elem_type: ValType,
    pub elements: Rc<RefCell<Vec<Option<u32>>>>,
    pub kinds: Rc<RefCell<Vec<TableRefKind>>>,
    /// Ownership-aware backing entries for GC objects, tagged extern/func refs,
    /// and instance-local `exnref` handles stored in shared tables.
    pub gc_entries: Rc<RefCell<Vec<Option<GcFieldVal>>>>,
    /// Shared metadata kept out-of-line so `size_of::<WasmTable>()` stays <= 40 bytes.
    pub meta: Rc<WasmTableMeta>,
}

impl WasmTable {
    pub fn new(tt: TableType) -> Result<Self, String> {
        Self::new_inner(tt, None)
    }

    pub fn new_with_types(tt: TableType, type_defs: Rc<[SubType]>) -> Result<Self, String> {
        Self::new_inner(tt, Some(type_defs))
    }

    fn new_inner(tt: TableType, type_defs: Option<Rc<[SubType]>>) -> Result<Self, String> {
        if tt.limits.min > MAX_TABLE_SLOTS as u64
            || tt.limits.max.is_some_and(|n| n < tt.limits.min || n > u32::MAX as u64)
        {
            return Err("Invalid table size or sandbox table limit exceeded".into());
        }
        if !tt.elem_type.is_ref() {
            return Err("Invalid table element type".into());
        }
        let mut elements = Vec::new();
        let mut kinds = Vec::new();
        let mut gc_entries = Vec::new();
        let n = tt.limits.min as usize;
        elements
            .try_reserve_exact(n)
            .map_err(|_| "Unable to reserve Wasm table")?;
        kinds
            .try_reserve_exact(n)
            .map_err(|_| "Unable to reserve Wasm table kinds")?;
        gc_entries
            .try_reserve_exact(n)
            .map_err(|_| "Unable to reserve Wasm table ownership entries")?;
        elements.resize(n, None);
        kinds.resize(n, TableRefKind::default_for(tt.elem_type));
        gc_entries.resize(n, None);
        Ok(Self {
            elem_type: tt.elem_type,
            elements: Rc::new(RefCell::new(elements)),
            kinds: Rc::new(RefCell::new(kinds)),
            gc_entries: Rc::new(RefCell::new(gc_entries)),
            meta: Rc::new(WasmTableMeta {
                max: tt.limits.max.map(|m| m as u32),
                type_defs,
            }),
        })
    }

    /// Cross-module table import element type check (invariant because tables are mutable).
    pub fn matches_elem_type_across(&self, expected: ValType, expected_defs: &[SubType]) -> bool {
        let src_defs = self.meta.type_defs.as_deref().unwrap_or(&[]);
        match (self.elem_type.as_ref_type(), expected.as_ref_type()) {
            (Some((h1, n1)), Some((h2, n2))) => {
                if n1 != n2 {
                    return false;
                }
                match (h1, h2) {
                    (HeapType::TypeIdx(a), HeapType::TypeIdx(b)) => {
                        canonical_type_eq_across(a, src_defs, b, expected_defs)
                    }
                    _ => h1 == h2,
                }
            }
            (None, None) => self.elem_type == expected,
            _ => false,
        }
    }

    pub fn get_val(&self, idx: usize) -> Option<WasmVal> {
        let elems = self.elements.borrow();
        let raw = *elems.get(idx)?;
        let kind = self
            .kinds
            .borrow()
            .get(idx)
            .copied()
            .unwrap_or_else(|| TableRefKind::default_for(self.elem_type));
        Some(kind.into_val(raw, self.elem_type))
    }

    pub fn get_field(&self, idx: usize) -> Option<(Option<u32>, TableRefKind, Option<GcFieldVal>)> {
        let elems = self.elements.borrow();
        let raw = *elems.get(idx)?;
        let kind = self
            .kinds
            .borrow()
            .get(idx)
            .copied()
            .unwrap_or_else(|| TableRefKind::default_for(self.elem_type));
        let entry = self.gc_entries.borrow().get(idx).cloned().flatten();
        Some((raw, kind, entry))
    }

    pub fn set_val(&self, idx: usize, val: WasmVal) -> Result<(), String> {
        self.set_field(idx, val, None)
    }

    pub fn set_field(
        &self,
        idx: usize,
        val: WasmVal,
        entry: Option<GcFieldVal>,
    ) -> Result<(), String> {
        let (raw, kind) = TableRefKind::from_val(val)?;
        let mut elems = self.elements.borrow_mut();
        let mut kinds = self.kinds.borrow_mut();
        let mut gc = self.gc_entries.borrow_mut();
        if idx >= elems.len() {
            return Err("Table set out of bounds".into());
        }
        elems[idx] = raw;
        if let Some(k) = kinds.get_mut(idx) {
            *k = kind;
        }
        if let Some(g) = gc.get_mut(idx) {
            *g = entry;
        }
        Ok(())
    }

    pub fn fill_val(&self, range: std::ops::Range<usize>, val: WasmVal) -> Result<(), String> {
        self.fill_field(range, val, None)
    }

    pub fn fill_field(
        &self,
        range: std::ops::Range<usize>,
        val: WasmVal,
        entry: Option<GcFieldVal>,
    ) -> Result<(), String> {
        let (raw, kind) = TableRefKind::from_val(val)?;
        let mut elems = self.elements.borrow_mut();
        let mut kinds = self.kinds.borrow_mut();
        let mut gc = self.gc_entries.borrow_mut();
        if range.end > elems.len() {
            return Err("Table access out of bounds".into());
        }
        elems[range.clone()].fill(raw);
        if range.end <= kinds.len() {
            kinds[range.clone()].fill(kind);
        }
        if range.end <= gc.len() {
            gc[range].fill(entry);
        }
        Ok(())
    }

    pub fn grow(&self, delta: u32, value: Option<u32>) -> Option<u32> {
        let kind = TableRefKind::default_for(self.elem_type);
        self.grow_raw(delta, value, kind, None)
    }

    pub fn grow_val(&self, delta: u32, value: WasmVal) -> Option<u32> {
        self.grow_field(delta, value, None)
    }

    pub fn grow_field(
        &self,
        delta: u32,
        value: WasmVal,
        entry: Option<GcFieldVal>,
    ) -> Option<u32> {
        let (raw, kind) = TableRefKind::from_val(value).ok()?;
        self.grow_raw(delta, raw, kind, entry)
    }

    fn grow_raw(
        &self,
        delta: u32,
        value: Option<u32>,
        kind: TableRefKind,
        entry: Option<GcFieldVal>,
    ) -> Option<u32> {
        let mut elems = self.elements.borrow_mut();
        let mut kinds = self.kinds.borrow_mut();
        let mut gc = self.gc_entries.borrow_mut();
        let old = elems.len() as u32;
        let n = old.checked_add(delta)?;
        if n > MAX_TABLE_SLOTS || self.meta.max.is_some_and(|max| n > max) {
            return None;
        }
        elems.try_reserve_exact(delta as usize).ok()?;
        kinds.try_reserve_exact(delta as usize).ok()?;
        gc.try_reserve_exact(delta as usize).ok()?;
        elems.resize(n as usize, value);
        kinds.resize(n as usize, kind);
        gc.resize(n as usize, entry);
        Some(old)
    }

    /// Trace any embedder externref handles retained inside ownership-aware
    /// GC objects stored in this table.
    pub fn trace_extern_refs(&self, mark: impl FnMut(u32)) {
        self.trace_refs(mark, |_| {});
    }

    pub fn trace_refs(&self, mark: impl FnMut(u32), mark_js_exn: impl FnMut(u32)) {
        self.trace_refs_with_gc(mark, mark_js_exn, |_| {});
    }

    pub fn trace_refs_with_gc(
        &self,
        mut mark: impl FnMut(u32),
        mark_js_exn: impl FnMut(u32),
        mark_gc: impl FnMut(usize),
    ) {
        let mut work = Vec::new();
        let mut exn_work = Vec::new();
        for entry in self.gc_entries.borrow().iter().flatten() {
            match entry {
                GcFieldVal::Extern { slot, .. } => mark(*slot),
                GcFieldVal::Gc(rc) => work.push(Rc::clone(rc)),
                GcFieldVal::LocalExn { exn, .. } => exn_work.push(Rc::clone(exn)),
                GcFieldVal::Scalar(_) => {}
            }
        }
        if !work.is_empty() || !exn_work.is_empty() {
            trace_graph_roots(work, exn_work, None, mark, mark_js_exn, mark_gc);
        }
    }
}

#[derive(Debug, Clone)]
pub struct WasmGlobal {
    pub ty: GlobalType,
    pub value: Rc<RefCell<WasmVal>>,
    /// Ownership-aware backing entry for GC objects, tagged extern/func refs,
    /// and shared `exnref` values.
    pub gc_entry: Rc<RefCell<Option<GcFieldVal>>>,
    /// Originating module's type definitions for canonical cross-module
    /// comparison of concrete reference types (`None` for JS-created globals).
    pub type_defs: Option<Box<Rc<[SubType]>>>,
}

impl WasmGlobal {
    pub fn new(ty: GlobalType, value: WasmVal) -> Self {
        Self::new_with_entry(ty, value, None)
    }

    pub fn new_with_entry(ty: GlobalType, value: WasmVal, entry: Option<GcFieldVal>) -> Self {
        Self {
            ty,
            value: Rc::new(RefCell::new(value)),
            gc_entry: Rc::new(RefCell::new(entry)),
            type_defs: None,
        }
    }

    pub fn new_with_types(
        ty: GlobalType,
        value: WasmVal,
        entry: Option<GcFieldVal>,
        type_defs: Rc<[SubType]>,
    ) -> Self {
        Self {
            ty,
            value: Rc::new(RefCell::new(value)),
            gc_entry: Rc::new(RefCell::new(entry)),
            type_defs: Some(Box::new(type_defs)),
        }
    }

    /// Cross-module global import type check: invariant for mutable globals,
    /// covariant (nullability + heap subtyping) for immutable globals.
    pub fn matches_type_across(&self, expected: GlobalType, expected_defs: &[SubType]) -> bool {
        if self.ty.mutable != expected.mutable {
            return false;
        }
        let src_defs = self
            .type_defs
            .as_deref()
            .map_or(&[][..], |rc| rc.as_ref());
        match (self.ty.val_type.as_ref_type(), expected.val_type.as_ref_type()) {
            (Some((h1, n1)), Some((h2, n2))) => {
                if expected.mutable {
                    if n1 != n2 {
                        return false;
                    }
                    match (h1, h2) {
                        (HeapType::TypeIdx(a), HeapType::TypeIdx(b)) => {
                            canonical_type_eq_across(a, src_defs, b, expected_defs)
                        }
                        _ => h1 == h2,
                    }
                } else {
                    if n1 && !n2 {
                        return false;
                    }
                    match (h1, h2) {
                        (HeapType::TypeIdx(a), HeapType::TypeIdx(b)) => {
                            is_type_subtype_across(a, src_defs, b, expected_defs)
                        }
                        (HeapType::TypeIdx(a), HeapType::Struct) => matches!(
                            src_defs.get(a as usize).map(|d| &d.composite),
                            Some(CompositeType::Struct(_))
                        ),
                        (HeapType::TypeIdx(a), HeapType::Array) => matches!(
                            src_defs.get(a as usize).map(|d| &d.composite),
                            Some(CompositeType::Array(_))
                        ),
                        (HeapType::TypeIdx(a), HeapType::Func) => matches!(
                            src_defs.get(a as usize).map(|d| &d.composite),
                            Some(CompositeType::Func(_))
                        ),
                        (HeapType::TypeIdx(a), HeapType::Eq | HeapType::Any) => matches!(
                            src_defs.get(a as usize).map(|d| &d.composite),
                            Some(CompositeType::Struct(_) | CompositeType::Array(_))
                        ),
                        (HeapType::None, HeapType::TypeIdx(b)) => matches!(
                            expected_defs.get(b as usize).map(|d| &d.composite),
                            Some(CompositeType::Struct(_) | CompositeType::Array(_))
                        ),
                        (HeapType::None, dst) => matches!(
                            dst,
                            HeapType::Any
                                | HeapType::Eq
                                | HeapType::I31
                                | HeapType::Struct
                                | HeapType::Array
                                | HeapType::None
                        ),
                        (HeapType::NoFunc, HeapType::TypeIdx(b)) => matches!(
                            expected_defs.get(b as usize).map(|d| &d.composite),
                            Some(CompositeType::Func(_))
                        ),
                        (HeapType::NoFunc, HeapType::Func | HeapType::NoFunc) => true,
                        (HeapType::NoExtern, HeapType::Extern | HeapType::NoExtern) => true,
                        (HeapType::NoExn, HeapType::Exn | HeapType::NoExn) => true,
                        (HeapType::I31 | HeapType::Struct | HeapType::Array, HeapType::Eq | HeapType::Any) => true,
                        (HeapType::Eq, HeapType::Any) => true,
                        _ => h1 == h2,
                    }
                }
            }
            (None, None) => self.ty.val_type == expected.val_type,
            _ => false,
        }
    }

    /// Trace any embedder externref handles retained inside an ownership-aware
    /// GC object stored in this global.
    pub fn trace_extern_refs(&self, mark: impl FnMut(u32)) {
        self.trace_refs(mark, |_| {});
    }

    pub fn trace_refs(&self, mark: impl FnMut(u32), mark_js_exn: impl FnMut(u32)) {
        self.trace_refs_with_gc(mark, mark_js_exn, |_| {});
    }

    pub fn trace_refs_with_gc(
        &self,
        mut mark: impl FnMut(u32),
        mark_js_exn: impl FnMut(u32),
        mark_gc: impl FnMut(usize),
    ) {
        let entry = self.gc_entry.borrow().clone();
        if let Some(fv) = entry {
            match fv {
                GcFieldVal::Extern { slot, .. } => mark(slot),
                GcFieldVal::Gc(rc) => {
                    trace_graph_roots(vec![rc], Vec::new(), None, mark, mark_js_exn, mark_gc)
                }
                GcFieldVal::LocalExn { exn, .. } => {
                    trace_graph_roots(Vec::new(), vec![exn], None, mark, mark_js_exn, mark_gc)
                }
                GcFieldVal::Scalar(_) => {}
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum BlockType {
    Empty,
    Value(ValType),
    Index(u32),
}

#[derive(Debug, Clone, Copy)]
pub struct BlockArity {
    pub ty: BlockType,
    pub params: u16,
    pub results: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemArg {
    pub mem_idx: u32,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatchClause {
    Catch { tag_idx: u32, label_idx: u32 },
    CatchRef { tag_idx: u32, label_idx: u32 },
    CatchAll { label_idx: u32 },
    CatchAllRef { label_idx: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyCatch {
    pub tag_idx: Option<u32>,
    pub handler_pc: usize,
}

/// Pre-decoded Wasm instruction with resolved branch jump targets.
#[derive(Debug, Clone)]
pub enum Instr {
    Unreachable,
    Nop,
    Block {
        arity: BlockArity,
        end_pc: usize,
    },
    Loop {
        arity: BlockArity,
        start_pc: usize,
        end_pc: usize,
    },
    If {
        arity: BlockArity,
        else_pc: Option<usize>,
        end_pc: usize,
    },
    Else {
        end_pc: usize,
    },
    Try {
        arity: BlockArity,
        catches: Vec<LegacyCatch>,
        delegate_depth: Option<u32>,
        end_pc: usize,
    },
    Catch {
        tag_idx: u32,
        end_pc: usize,
    },
    CatchAll {
        end_pc: usize,
    },
    Delegate {
        depth: u32,
        end_pc: usize,
    },
    TryTable {
        arity: BlockArity,
        clauses: Vec<CatchClause>,
        end_pc: usize,
    },
    End,
    Br(u32),
    BrIf(u32),
    BrTable(Vec<u32>, u32),
    Return,
    Throw(u32),
    Rethrow(u32),
    ThrowRef,
    Call(u32),
    CallIndirect {
        type_idx: u32,
        table_idx: u32,
    },
    ReturnCall(u32),
    ReturnCallIndirect {
        type_idx: u32,
        table_idx: u32,
    },
    CallRef(u32),
    ReturnCallRef(u32),

    Drop,
    Select(Option<ValType>),

    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),

    TableGet(u32),
    TableSet(u32),
    TableInit(u32, u32),
    ElemDrop(u32),
    TableCopy(u32, u32),
    TableGrow(u32),
    TableSize(u32),
    TableFill(u32),

    // Memory Loads & Stores (multi-memory + memory64)
    I32Load(MemArg),
    I64Load(MemArg),
    F32Load(MemArg),
    F64Load(MemArg),
    I32Load8S(MemArg),
    I32Load8U(MemArg),
    I32Load16S(MemArg),
    I32Load16U(MemArg),
    I64Load8S(MemArg),
    I64Load8U(MemArg),
    I64Load16S(MemArg),
    I64Load16U(MemArg),
    I64Load32S(MemArg),
    I64Load32U(MemArg),
    I32Store(MemArg),
    I64Store(MemArg),
    F32Store(MemArg),
    F64Store(MemArg),
    I32Store8(MemArg),
    I32Store16(MemArg),
    I64Store8(MemArg),
    I64Store16(MemArg),
    I64Store32(MemArg),
    MemorySize(u32),
    MemoryGrow(u32),
    MemoryCopy { dst_mem: u32, src_mem: u32 },
    MemoryFill(u32),
    MemoryInit { data_idx: u32, mem_idx: u32 },
    DataDrop(u32),

    I32Const(i32),
    I64Const(i64),
    F32Const(f32),
    F64Const(f64),

    // i32 comparisons & ALU
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,
    I32Extend8S,
    I32Extend16S,

    // i64 comparisons & ALU
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,

    // f32 comparisons & FPU
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32Nearest,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32Copysign,

    // f64 comparisons & FPU
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64Nearest,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64Copysign,

    // Numeric conversions & saturating truncations
    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,

    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,

    // Reference types & GC
    RefNull(HeapType),
    RefIsNull,
    RefFunc(u32),
    RefEq,
    RefAsNonNull,
    BrOnNull(u32),
    BrOnNonNull(u32),
    StructNew(u32),
    StructNewDefault(u32),
    StructGet(u32, u32),
    StructGetS(u32, u32),
    StructGetU(u32, u32),
    StructSet(u32, u32),
    ArrayNew(u32),
    ArrayNewDefault(u32),
    ArrayNewFixed(u32, u32),
    ArrayNewData(u32, u32),
    ArrayNewElem(u32, u32),
    ArrayGet(u32),
    ArrayGetS(u32),
    ArrayGetU(u32),
    ArraySet(u32),
    ArrayLen,
    ArrayFill(u32),
    ArrayCopy(u32, u32),
    ArrayInitData(u32, u32),
    ArrayInitElem(u32, u32),
    RefTest {
        heap_type: HeapType,
        nullable: bool,
    },
    RefCast {
        heap_type: HeapType,
        nullable: bool,
    },
    BrOnCast {
        flags: u8,
        label_idx: u32,
        src_ht: HeapType,
        dst_ht: HeapType,
    },
    BrOnCastFail {
        flags: u8,
        label_idx: u32,
        src_ht: HeapType,
        dst_ht: HeapType,
    },
    AnyConvertExtern,
    ExternConvertAny,
    RefI31,
    I31GetS,
    I31GetU,

    // WebAssembly SIMD (0xFD prefix)
    Simd(Box<SimdOp>),

    // WebAssembly Threads / Atomics (0xFE prefix)
    AtomicFence,
    MemoryAtomicNotify(MemArg),
    MemoryAtomicWait32(MemArg),
    MemoryAtomicWait64(MemArg),
    AtomicLoad {
        width: u8,
        i64: bool,
        memarg: MemArg,
    },
    AtomicStore {
        width: u8,
        i64: bool,
        memarg: MemArg,
    },
    AtomicRmw {
        op: AtomicRmwOp,
        width: u8,
        i64: bool,
        memarg: MemArg,
    },
    AtomicCmpxchg {
        width: u8,
        i64: bool,
        memarg: MemArg,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdOp {
    V128Load(MemArg),
    V128Load8x8S(MemArg),
    V128Load8x8U(MemArg),
    V128Load16x4S(MemArg),
    V128Load16x4U(MemArg),
    V128Load32x2S(MemArg),
    V128Load32x2U(MemArg),
    V128Load8Splat(MemArg),
    V128Load16Splat(MemArg),
    V128Load32Splat(MemArg),
    V128Load64Splat(MemArg),
    V128Load32Zero(MemArg),
    V128Load64Zero(MemArg),
    V128Store(MemArg),
    V128Load8Lane(MemArg, u8),
    V128Load16Lane(MemArg, u8),
    V128Load32Lane(MemArg, u8),
    V128Load64Lane(MemArg, u8),
    V128Store8Lane(MemArg, u8),
    V128Store16Lane(MemArg, u8),
    V128Store32Lane(MemArg, u8),
    V128Store64Lane(MemArg, u8),
    V128Const([u8; 16]),
    I8x16Shuffle([u8; 16]),
    I8x16Swizzle,
    I8x16Splat,
    I16x8Splat,
    I32x4Splat,
    I64x2Splat,
    F32x4Splat,
    F64x2Splat,
    I8x16ExtractLaneS(u8),
    I8x16ExtractLaneU(u8),
    I8x16ReplaceLane(u8),
    I16x8ExtractLaneS(u8),
    I16x8ExtractLaneU(u8),
    I16x8ReplaceLane(u8),
    I32x4ExtractLane(u8),
    I32x4ReplaceLane(u8),
    I64x2ExtractLane(u8),
    I64x2ReplaceLane(u8),
    F32x4ExtractLane(u8),
    F32x4ReplaceLane(u8),
    F64x2ExtractLane(u8),
    F64x2ReplaceLane(u8),
    // Comparisons
    I8x16Eq, I8x16Ne, I8x16LtS, I8x16LtU, I8x16GtS, I8x16GtU, I8x16LeS, I8x16LeU, I8x16GeS, I8x16GeU,
    I16x8Eq, I16x8Ne, I16x8LtS, I16x8LtU, I16x8GtS, I16x8GtU, I16x8LeS, I16x8LeU, I16x8GeS, I16x8GeU,
    I32x4Eq, I32x4Ne, I32x4LtS, I32x4LtU, I32x4GtS, I32x4GtU, I32x4LeS, I32x4LeU, I32x4GeS, I32x4GeU,
    I64x2Eq, I64x2Ne, I64x2LtS, I64x2GtS, I64x2LeS, I64x2GeS,
    F32x4Eq, F32x4Ne, F32x4Lt, F32x4Gt, F32x4Le, F32x4Ge,
    F64x2Eq, F64x2Ne, F64x2Lt, F64x2Gt, F64x2Le, F64x2Ge,
    // Bitwise & predicates
    V128Not, V128And, V128AndNot, V128Or, V128Xor, V128Bitselect, V128AnyTrue,
    // i8x16
    I8x16Abs, I8x16Neg, I8x16Popcnt, I8x16AllTrue, I8x16Bitmask,
    I8x16NarrowI16x8S, I8x16NarrowI16x8U,
    I8x16Shl, I8x16ShrS, I8x16ShrU,
    I8x16Add, I8x16AddSatS, I8x16AddSatU,
    I8x16Sub, I8x16SubSatS, I8x16SubSatU,
    I8x16MinS, I8x16MinU, I8x16MaxS, I8x16MaxU, I8x16AvgrU,
    // i16x8
    I16x8ExtaddPairwiseI8x16S, I16x8ExtaddPairwiseI8x16U,
    I16x8Abs, I16x8Neg, I16x8Q15mulrSatS, I16x8AllTrue, I16x8Bitmask,
    I16x8NarrowI32x4S, I16x8NarrowI32x4U,
    I16x8ExtendLowI8x16S, I16x8ExtendHighI8x16S, I16x8ExtendLowI8x16U, I16x8ExtendHighI8x16U,
    I16x8Shl, I16x8ShrS, I16x8ShrU,
    I16x8Add, I16x8AddSatS, I16x8AddSatU,
    I16x8Sub, I16x8SubSatS, I16x8SubSatU,
    I16x8Mul, I16x8MinS, I16x8MinU, I16x8MaxS, I16x8MaxU, I16x8AvgrU,
    I16x8ExtmulLowI8x16S, I16x8ExtmulHighI8x16S, I16x8ExtmulLowI8x16U, I16x8ExtmulHighI8x16U,
    // i32x4
    I32x4ExtaddPairwiseI16x8S, I32x4ExtaddPairwiseI16x8U,
    I32x4Abs, I32x4Neg, I32x4AllTrue, I32x4Bitmask,
    I32x4ExtendLowI16x8S, I32x4ExtendHighI16x8S, I32x4ExtendLowI16x8U, I32x4ExtendHighI16x8U,
    I32x4Shl, I32x4ShrS, I32x4ShrU,
    I32x4Add, I32x4Sub, I32x4Mul,
    I32x4MinS, I32x4MinU, I32x4MaxS, I32x4MaxU,
    I32x4DotI16x8S,
    I32x4ExtmulLowI16x8S, I32x4ExtmulHighI16x8S, I32x4ExtmulLowI16x8U, I32x4ExtmulHighI16x8U,
    // i64x2
    I64x2Abs, I64x2Neg, I64x2AllTrue, I64x2Bitmask,
    I64x2ExtendLowI32x4S, I64x2ExtendHighI32x4S, I64x2ExtendLowI32x4U, I64x2ExtendHighI32x4U,
    I64x2Shl, I64x2ShrS, I64x2ShrU,
    I64x2Add, I64x2Sub, I64x2Mul,
    I64x2ExtmulLowI32x4S, I64x2ExtmulHighI32x4S, I64x2ExtmulLowI32x4U, I64x2ExtmulHighI32x4U,
    // f32x4
    F32x4Ceil, F32x4Floor, F32x4Trunc, F32x4Nearest,
    F32x4Abs, F32x4Neg, F32x4Sqrt,
    F32x4Add, F32x4Sub, F32x4Mul, F32x4Div,
    F32x4Min, F32x4Max, F32x4Pmin, F32x4Pmax,
    // f64x2
    F64x2Ceil, F64x2Floor, F64x2Trunc, F64x2Nearest,
    F64x2Abs, F64x2Neg, F64x2Sqrt,
    F64x2Add, F64x2Sub, F64x2Mul, F64x2Div,
    F64x2Min, F64x2Max, F64x2Pmin, F64x2Pmax,
    // Conversions
    I32x4TruncSatF32x4S, I32x4TruncSatF32x4U,
    F32x4ConvertI32x4S, F32x4ConvertI32x4U,
    I32x4TruncSatF64x2SZero, I32x4TruncSatF64x2UZero,
    F64x2ConvertLowI32x4S, F64x2ConvertLowI32x4U,
    F32x4DemoteF64x2Zero, F64x2PromoteLowF32x4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicRmwOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Xchg,
}

#[derive(Debug, Clone)]
pub struct WasmCodeBody {
    pub locals: Vec<ValType>,
    pub code: Vec<Instr>,
}

#[derive(Debug, Clone)]
pub struct ElementSegment {
    pub elem_type: ValType,
    pub declarative: bool,
    pub active_table: Option<(u32, Vec<Instr>)>,
    pub func_indices: Vec<Option<u32>>,
    /// Full constant element expressions when using flags bit 2 (`elemexpr`).
    pub exprs: Option<Vec<Vec<Instr>>>,
}

#[derive(Debug, Clone)]
pub struct DataSegment {
    pub active_memory: Option<(u32, Vec<Instr>)>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct WasmModule {
    pub custom_sections: Vec<(String, Vec<u8>)>,
    pub data_count: Option<u32>,
    pub types: Vec<FuncType>,
    pub type_defs: Vec<SubType>,
    pub imports: Vec<ImportEntry>,
    pub func_types: Vec<u32>,
    pub tables: Vec<TableType>,
    pub memories: Vec<Limits>,
    pub tags: Vec<u32>,
    pub globals: Vec<(GlobalType, Vec<Instr>)>,
    pub exports: Vec<ExportEntry>,
    pub start: Option<u32>,
    pub elements: Vec<ElementSegment>,
    pub codes: Vec<WasmCodeBody>,
    pub datas: Vec<DataSegment>,
}

impl WasmModule {
    pub fn func_sig(&self, idx: u32) -> Option<&FuncType> {
        match &self.type_defs.get(idx as usize)?.composite {
            CompositeType::Func(f) => Some(f),
            _ => None,
        }
    }

    pub fn struct_def(&self, idx: u32) -> Option<&[FieldType]> {
        match &self.type_defs.get(idx as usize)?.composite {
            CompositeType::Struct(fields) => Some(fields.as_slice()),
            _ => None,
        }
    }

    pub fn array_def(&self, idx: u32) -> Option<FieldType> {
        match &self.type_defs.get(idx as usize)?.composite {
            CompositeType::Array(field) => Some(*field),
            _ => None,
        }
    }
}
