//! JavaScript Runtime Value Model, Managed Object Heap, TypedArrays, Shared `ArrayBuffer`,
//! Lexical Environments (Closures), and Promise states.

use crate::ast::FunctionAst;
use ferrum_html::NodeId;
use ferrum_render::PaintStyle;
use ferrum_wasm::{WasmGlobal, WasmInstance, WasmMemory, WasmModule, WasmTable};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnvId(pub usize);

pub type NativeFn = fn(&mut crate::vm::JsRuntime, JsVal, &[JsVal]) -> Result<JsVal, JsVal>;

#[derive(Debug, Clone)]
pub enum JsVal {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(Rc<str>),
    Symbol(Rc<str>),
    Object(ObjId),
}

impl JsVal {
    pub fn str(s: impl AsRef<str>) -> Self {
        Self::Str(Rc::from(s.as_ref()))
    }

    pub fn symbol(s: impl AsRef<str>) -> Self {
        Self::Symbol(Rc::from(s.as_ref()))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Null)
    }

    pub fn to_bool(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Symbol(_) | Self::Object(_) => true,
        }
    }

    pub fn to_number(&self) -> f64 {
        match self {
            Self::Undefined => f64::NAN,
            Self::Null => 0.0,
            Self::Bool(b) => if *b { 1.0 } else { 0.0 },
            Self::Number(n) => *n,
            Self::Str(s) => {
                let t = s.trim();
                if t.is_empty() {
                    0.0
                } else if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    u64::from_str_radix(hex, 16)
                        .map(|v| v as f64)
                        .unwrap_or(f64::NAN)
                } else {
                    t.parse::<f64>().unwrap_or(f64::NAN)
                }
            }
            Self::Symbol(_) | Self::Object(_) => f64::NAN,
        }
    }

    pub fn to_i32(&self) -> i32 {
        let n = self.to_number();
        if !n.is_finite() || n == 0.0 {
            0
        } else {
            (n.trunc() as i64) as i32
        }
    }

    pub fn to_u32(&self) -> u32 {
        self.to_i32() as u32
    }

    pub fn typeof_str(&self, heap: &[JsObject]) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::Null => "object",
            Self::Bool(_) => "boolean",
            Self::Number(_) => "number",
            Self::Str(_) => "string",
            Self::Symbol(_) => "symbol",
            Self::Object(id) => {
                if matches!(heap[id.0].kind, ObjectKind::Function(_)) {
                    "function"
                } else {
                    "object"
                }
            }
        }
    }

    pub fn strict_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) | (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Number(a), Self::Number(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Symbol(a), Self::Symbol(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            _ => false,
        }
    }

    pub fn loose_eq(&self, other: &Self) -> bool {
        if self.strict_eq(other) {
            return true;
        }
        match (self, other) {
            (Self::Null, Self::Undefined) | (Self::Undefined, Self::Null) => true,
            (Self::Number(a), Self::Str(_)) => *a == other.to_number(),
            (Self::Str(_), Self::Number(b)) => self.to_number() == *b,
            (Self::Bool(_), _) => JsVal::Number(self.to_number()).loose_eq(other),
            (_, Self::Bool(_)) => self.loose_eq(&JsVal::Number(other.to_number())),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
}

impl TypedKind {
    pub fn bytes_per_element(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    pub fn read_elem(self, bytes: &[u8], byte_offset: usize, index: usize) -> f64 {
        let bpe = self.bytes_per_element();
        let off = byte_offset + index * bpe;
        if off + bpe > bytes.len() {
            return 0.0;
        }
        let s = &bytes[off..off + bpe];
        match self {
            Self::Int8 => (s[0] as i8) as f64,
            Self::Uint8 | Self::Uint8Clamped => s[0] as f64,
            Self::Int16 => i16::from_le_bytes([s[0], s[1]]) as f64,
            Self::Uint16 => u16::from_le_bytes([s[0], s[1]]) as f64,
            Self::Int32 => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
            Self::Uint32 => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
            Self::Float32 => f32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
            Self::Float64 => {
                f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
            }
        }
    }

    pub fn write_elem(self, bytes: &mut [u8], byte_offset: usize, index: usize, val: f64) {
        let bpe = self.bytes_per_element();
        let off = byte_offset + index * bpe;
        if off + bpe > bytes.len() {
            return;
        }
        let dst = &mut bytes[off..off + bpe];
        match self {
            Self::Int8 => dst[0] = (val as i64 as i8) as u8,
            Self::Uint8 => dst[0] = val as i64 as u8,
            Self::Uint8Clamped => {
                dst[0] = if val.is_nan() {
                    0
                } else {
                    val.round().clamp(0.0, 255.0) as u8
                };
            }
            Self::Int16 => dst.copy_from_slice(&(val as i64 as i16).to_le_bytes()),
            Self::Uint16 => dst.copy_from_slice(&(val as i64 as u16).to_le_bytes()),
            Self::Int32 => dst.copy_from_slice(&(val as i64 as i32).to_le_bytes()),
            Self::Uint32 => dst.copy_from_slice(&(val as i64 as u32).to_le_bytes()),
            Self::Float32 => dst.copy_from_slice(&(val as f32).to_le_bytes()),
            Self::Float64 => dst.copy_from_slice(&val.to_le_bytes()),
        }
    }
}

#[derive(Clone)]
pub enum JsFunction {
    User {
        ast: Rc<FunctionAst>,
        closure: EnvId,
        lexical_this: Option<JsVal>,
        super_ctor: Option<ObjId>,
    },
    Native {
        name: &'static str,
        func: NativeFn,
    },
    Bound {
        target: ObjId,
        bound_this: JsVal,
        bound_args: Vec<JsVal>,
    },
    WasmExport {
        instance: Rc<RefCell<WasmInstance>>,
        export_name: String,
    },
}

impl std::fmt::Debug for JsFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User { ast, .. } => write!(f, "[Function {:?}]", ast.name),
            Self::Native { name, .. } => write!(f, "[NativeFunction {name}]"),
            Self::Bound { .. } => write!(f, "[BoundFunction]"),
            Self::WasmExport { export_name, .. } => write!(f, "[WasmFunction {export_name}]"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PromiseState {
    Pending,
    Fulfilled(JsVal),
    Rejected(JsVal),
}

#[derive(Debug, Clone)]
pub struct PromiseReaction {
    pub on_fulfilled: Option<ObjId>,
    pub on_rejected: Option<ObjId>,
    pub child_promise: ObjId,
}

#[derive(Clone)]
pub enum ObjectKind {
    Ordinary,
    Array(Vec<JsVal>),
    Function(JsFunction),
    Regex {
        pattern: String,
        flags: String,
    },
    ArrayBuffer(Rc<RefCell<Vec<u8>>>),
    TypedArray {
        kind: TypedKind,
        buffer: Rc<RefCell<Vec<u8>>>,
        byte_offset: usize,
        length: usize,
    },
    DataView {
        buffer: Rc<RefCell<Vec<u8>>>,
        byte_offset: usize,
        byte_length: usize,
    },
    Promise {
        state: PromiseState,
        reactions: Vec<PromiseReaction>,
    },
    Map(Vec<(JsVal, JsVal)>),
    Set(Vec<JsVal>),
    Proxy {
        target: ObjId,
        handler: ObjId,
    },
    DomNode(NodeId),
    DomStyle(NodeId),
    DomClassList(NodeId),
    TreeWalker(usize),
    DomRange(usize),
    CssRuleList(NodeId),
    Canvas2D(NodeId),
    CanvasGradient(PaintStyle),
    WebGL(NodeId),
    WebGLResource {
        kind: &'static str,
        gl_id: u32,
    },
    WasmModule(Rc<WasmModule>),
    WasmInstance(Rc<RefCell<WasmInstance>>),
    WasmMemory(WasmMemory),
    WasmGlobal(WasmGlobal),
    WasmTable(WasmTable),
}

impl std::fmt::Debug for ObjectKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ObjectKind")
    }
}

#[derive(Debug, Clone)]
pub struct PropSlot {
    pub value: JsVal,
    pub getter: Option<ObjId>,
    pub setter: Option<ObjId>,
}

impl PropSlot {
    pub fn data(value: JsVal) -> Self {
        Self {
            value,
            getter: None,
            setter: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct JsObject {
    pub proto: Option<ObjId>,
    pub props: HashMap<String, PropSlot>,
    pub kind: ObjectKind,
    pub array_holes: Vec<usize>,
}

impl JsObject {
    pub fn new(proto: Option<ObjId>, kind: ObjectKind) -> Self {
        Self {
            proto,
            props: HashMap::new(),
            kind,
            array_holes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnvEntry {
    pub val: JsVal,
    pub is_const: bool,
    pub readonly_silent: bool,
}

#[derive(Debug, Clone)]
pub struct LexEnv {
    pub parent: Option<EnvId>,
    pub is_function_scope: bool,
    pub bindings: HashMap<String, EnvEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Log,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct ConsoleEntry {
    pub level: LogLevel,
    pub text: String,
}
