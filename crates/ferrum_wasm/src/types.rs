//! WebAssembly 1.0 + extensions core value, type, memory, table, and instruction definitions.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use crate::shared::SharedBlock;

pub const WASM_PAGE_SIZE: usize = 65_536;
pub const MAX_MEMORY_PAGES: u32 = 4096;
pub const MAX_TABLE_SLOTS: u32 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    FuncRef,
    ExternRef,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WasmVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    Ref(Option<u32>),
}

impl WasmVal {
    pub fn default_for(ty: ValType) -> Self {
        match ty {
            ValType::I32 => Self::I32(0),
            ValType::I64 => Self::I64(0),
            ValType::F32 => Self::F32(0.0),
            ValType::F64 => Self::F64(0.0),
            ValType::FuncRef | ValType::ExternRef => Self::Ref(None),
        }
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

    pub fn to_f64_lossy(self) -> f64 {
        match self {
            Self::I32(v) => v as f64,
            Self::I64(v) => v as f64,
            Self::F32(v) => v as f64,
            Self::F64(v) => v,
            Self::Ref(Some(idx)) => idx as f64,
            Self::Ref(None) => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
    pub shared: bool,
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
    pub max_pages: Option<u32>,
}

impl WasmMemory {
    pub fn new(min_pages: u32, max_pages: Option<u32>) -> Result<Self, String> {
        if max_pages.is_some_and(|max| max < min_pages || max > 65_536) {
            return Err(String::from("Invalid WebAssembly memory limits"));
        }
        if min_pages > MAX_MEMORY_PAGES {
            return Err(String::from(
                "WebAssembly memory exceeds 256 MiB sandbox limit",
            ));
        }
        let bytes = min_pages as usize * WASM_PAGE_SIZE;
        let mut data = Vec::new();
        data.try_reserve_exact(bytes)
            .map_err(|_| "Unable to reserve Wasm memory")?;
        data.resize(bytes, 0);
        Ok(Self::from_shared(Rc::new(RefCell::new(data)), max_pages))
    }

    pub fn new_shared(min_pages: u32, max_pages: u32) -> Result<Self, String> {
        if max_pages < min_pages || max_pages > 65_536 {
            return Err(String::from("Invalid shared WebAssembly memory limits"));
        }
        if min_pages > MAX_MEMORY_PAGES {
            return Err(String::from(
                "WebAssembly memory exceeds 256 MiB sandbox limit",
            ));
        }
        let cap_pages = max_pages.min(MAX_MEMORY_PAGES);
        let initial = min_pages as usize * WASM_PAGE_SIZE;
        let maximum = cap_pages as usize * WASM_PAGE_SIZE;
        let block = SharedBlock::allocate(initial, maximum)
            .ok_or_else(|| String::from("Unable to reserve shared Wasm memory"))?;
        Ok(Self {
            inner: MemoryInner::Shared(Arc::new(block)),
            max_pages: Some(max_pages),
        })
    }

    pub fn from_shared_block(block: Arc<SharedBlock>, max_pages: u32) -> Self {
        Self {
            inner: MemoryInner::Shared(block),
            max_pages: Some(max_pages),
        }
    }

    pub fn from_shared(data: Rc<RefCell<Vec<u8>>>, max_pages: Option<u32>) -> Self {
        Self {
            inner: MemoryInner::Local(Rc::new(RefCell::new((data, Rc::new(Cell::new(false)))))),
            max_pages,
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

    pub fn pages(&self) -> u32 {
        (self.byte_len() / WASM_PAGE_SIZE) as u32
    }

    pub fn grow(&self, delta_pages: u32) -> i32 {
        match &self.inner {
            MemoryInner::Shared(block) => {
                let max = self.max_pages.unwrap_or(MAX_MEMORY_PAGES);
                block.grow_pages(delta_pages, max)
            }
            MemoryInner::Local(storage) => {
                let cur = self.pages();
                let Some(new_pages) = cur.checked_add(delta_pages) else {
                    return -1;
                };
                if new_pages > MAX_MEMORY_PAGES {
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
                cur as i32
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

#[derive(Debug, Clone)]
pub struct WasmTable {
    pub elem_type: ValType,
    pub max: Option<u32>,
    pub elements: Rc<RefCell<Vec<Option<u32>>>>,
}

impl WasmTable {
    pub fn new(tt: TableType) -> Result<Self, String> {
        if tt.limits.min > MAX_TABLE_SLOTS || tt.limits.max.is_some_and(|n| n < tt.limits.min) {
            return Err("Invalid table size or sandbox table limit exceeded".into());
        }
        if !matches!(tt.elem_type, ValType::FuncRef | ValType::ExternRef) {
            return Err("Invalid table element type".into());
        }
        let mut elements = Vec::new();
        let n = tt.limits.min as usize;
        elements
            .try_reserve_exact(n)
            .map_err(|_| "Unable to reserve Wasm table")?;
        elements.resize(n, None);
        Ok(Self {
            elem_type: tt.elem_type,
            max: tt.limits.max,
            elements: Rc::new(RefCell::new(elements)),
        })
    }

    pub fn grow(&self, delta: u32, value: Option<u32>) -> Option<u32> {
        let mut elems = self.elements.borrow_mut();
        let old = elems.len() as u32;
        let n = old.checked_add(delta)?;
        if n > MAX_TABLE_SLOTS || self.max.is_some_and(|max| n > max) {
            return None;
        }
        elems.try_reserve_exact(delta as usize).ok()?;
        elems.resize(n as usize, value);
        Some(old)
    }
}

#[derive(Debug, Clone)]
pub struct WasmGlobal {
    pub ty: GlobalType,
    pub value: Rc<RefCell<WasmVal>>,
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
    End,
    Br(u32),
    BrIf(u32),
    BrTable(Vec<u32>, u32),
    Return,
    Call(u32),
    CallIndirect {
        type_idx: u32,
        table_idx: u32,
    },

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

    // Memory Loads & Stores (offset)
    I32Load(u32),
    I64Load(u32),
    F32Load(u32),
    F64Load(u32),
    I32Load8S(u32),
    I32Load8U(u32),
    I32Load16S(u32),
    I32Load16U(u32),
    I64Load8S(u32),
    I64Load8U(u32),
    I64Load16S(u32),
    I64Load16U(u32),
    I64Load32S(u32),
    I64Load32U(u32),
    I32Store(u32),
    I64Store(u32),
    F32Store(u32),
    F64Store(u32),
    I32Store8(u32),
    I32Store16(u32),
    I64Store8(u32),
    I64Store16(u32),
    I64Store32(u32),
    MemorySize,
    MemoryGrow,
    MemoryCopy,
    MemoryFill,
    MemoryInit(u32),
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

    RefNull(ValType),
    RefIsNull,
    RefFunc(u32),

    // WebAssembly Threads / Atomics (0xFE prefix)
    AtomicFence,
    MemoryAtomicNotify(u32),
    MemoryAtomicWait32(u32),
    MemoryAtomicWait64(u32),
    AtomicLoad { width: u8, i64: bool, offset: u32 },
    AtomicStore { width: u8, i64: bool, offset: u32 },
    AtomicRmw { op: AtomicRmwOp, width: u8, i64: bool, offset: u32 },
    AtomicCmpxchg { width: u8, i64: bool, offset: u32 },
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
    pub imports: Vec<ImportEntry>,
    pub func_types: Vec<u32>,
    pub tables: Vec<TableType>,
    pub memories: Vec<Limits>,
    pub globals: Vec<(GlobalType, Vec<Instr>)>,
    pub exports: Vec<ExportEntry>,
    pub start: Option<u32>,
    pub elements: Vec<ElementSegment>,
    pub codes: Vec<WasmCodeBody>,
    pub datas: Vec<DataSegment>,
}
