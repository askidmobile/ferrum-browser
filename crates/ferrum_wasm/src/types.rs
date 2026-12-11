//! WebAssembly 1.0 + extensions core value, type, memory, table, and instruction definitions.

use std::cell::RefCell;
use std::rc::Rc;

pub const WASM_PAGE_SIZE: usize = 65_536;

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

#[derive(Debug, Clone)]
pub struct WasmMemory {
    pub data: Rc<RefCell<Vec<u8>>>,
    pub max_pages: Option<u32>,
}

impl WasmMemory {
    pub fn new(min_pages: u32, max_pages: Option<u32>) -> Result<Self, String> {
        if min_pages > 4096 {
            return Err(String::from("WebAssembly memory exceeds 256 MiB sandbox limit"));
        }
        Ok(Self {
            data: Rc::new(RefCell::new(vec![0u8; (min_pages as usize) * WASM_PAGE_SIZE])),
            max_pages,
        })
    }

    pub fn from_shared(data: Rc<RefCell<Vec<u8>>>, max_pages: Option<u32>) -> Self {
        Self { data, max_pages }
    }

    pub fn pages(&self) -> u32 {
        (self.data.borrow().len() / WASM_PAGE_SIZE) as u32
    }

    pub fn grow(&self, delta_pages: u32) -> i32 {
        let cur = self.pages();
        let Some(new_pages) = cur.checked_add(delta_pages) else {
            return -1;
        };
        if new_pages > 4096 {
            return -1;
        }
        if let Some(max) = self.max_pages {
            if new_pages > max {
                return -1;
            }
        }
        self.data
            .borrow_mut()
            .resize((new_pages as usize) * WASM_PAGE_SIZE, 0);
        cur as i32
    }
}

#[derive(Debug, Clone)]
pub struct WasmTable {
    pub elem_type: ValType,
    pub max: Option<u32>,
    pub elements: Rc<RefCell<Vec<Option<u32>>>>,
}

impl WasmTable {
    pub fn new(tt: TableType) -> Self {
        Self {
            elem_type: tt.elem_type,
            max: tt.limits.max,
            elements: Rc::new(RefCell::new(vec![None; tt.limits.min as usize])),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WasmGlobal {
    pub ty: GlobalType,
    pub value: Rc<RefCell<WasmVal>>,
}

#[derive(Debug, Clone, Copy)]
pub struct BlockArity {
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
    Select,

    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),

    TableGet(u32),
    TableSet(u32),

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

    RefNull,
    RefIsNull,
    RefFunc(u32),
}

#[derive(Debug, Clone)]
pub struct WasmCodeBody {
    pub locals: Vec<ValType>,
    pub code: Vec<Instr>,
}

#[derive(Debug, Clone)]
pub struct ElementSegment {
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
