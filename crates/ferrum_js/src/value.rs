//! JavaScript Runtime Value Model, Managed Object Heap, TypedArrays, Shared `ArrayBuffer`,
//! Lexical Environments (Closures), and Promise states.

use crate::ast::FunctionAst;
use ferrum_html::NodeId;
use ferrum_render::PaintStyle;
use ferrum_wasm::{WasmGlobal, WasmMemory, WasmModule, WasmTable};
mod backing;
pub use backing::Storage;
pub(crate) use backing::SharedBlock;
mod bigint;
pub(crate) mod float16;
pub use bigint::BigInt;
pub(crate) mod fxhash;
pub(crate) use fxhash::{
    FxHashMap, FxHashSet, fx_hash_map, fx_hash_set, fx_hash_set_with_capacity, mix_address,
};
mod array;
pub use array::{ArrayIter, ArrayPayload};
mod slots;
pub use slots::Slots;
mod arena;
pub use arena::{CHUNK_SHIFT, CHUNK_SIZE, HeapArena, HeapArenaStats, HeapChunk};
pub(crate) const SMALL_OBJECT_LIMIT: usize = slots::SMALL;
mod string;
pub use string::JsString;
pub(crate) use string::MAX_CONCAT;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjId(pub usize, bool);

impl ObjId {
    pub const fn new(slot: usize) -> Self {
        Self(slot, false)
    }

    // Carry [[IsHTMLDDA]] with the reference. ToBoolean and loose equality
    // see only a value, without access to the heap or a particular realm.
    pub(crate) fn allocated(slot: usize, html_dda: bool) -> Self {
        Self(slot, html_dda)
    }

    pub(crate) fn is_html_dda(self) -> bool {
        self.1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnvId(pub usize);

/// One-word prototype reference: `0` is `null`/absent, otherwise the slot
/// index and the [[IsHTMLDDA]] bit are packed together. Keeping it in a `u64`
/// halves the slot field compared with `Option<ObjId>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ProtoRef(u64);

impl ProtoRef {
    #[inline]
    fn pack(proto: Option<ObjId>) -> Self {
        match proto {
            None => Self(0),
            Some(id) => Self((((id.0 as u64) + 1) << 1) | u64::from(id.1)),
        }
    }

    #[inline]
    fn unpack(self) -> Option<ObjId> {
        if self.0 == 0 {
            return None;
        }
        let slot = ((self.0 >> 1) - 1) as usize;
        Some(ObjId::allocated(slot, self.0 & 1 != 0))
    }
}

pub type NativeFn = fn(&mut crate::vm::JsRuntime, JsVal, &[JsVal]) -> Result<JsVal, JsVal>;

#[derive(Debug, Clone)]
pub enum JsVal {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(BigInt),
    Str(JsString),
    Symbol(Rc<str>),
    Object(ObjId),
}

pub(crate) fn js_space(c:char)->bool {
    c=='\u{feff}' || (c!='\u{85}' && c.is_whitespace())
}

fn string_number(text:&str)->f64{
    let t=text.trim_matches(js_space);
    match t{
        ""=>return 0.0,
        "Infinity"|"+Infinity"=>return f64::INFINITY,
        "-Infinity"=>return f64::NEG_INFINITY,
        _=>{}
    }
    let radix=match t.as_bytes(){
        [b'0',b'x'|b'X',..]=>16,
        [b'0',b'o'|b'O',..]=>8,
        [b'0',b'b'|b'B',..]=>2,
        _=>0
    };
    if radix!=0{
        let digits=&t[2..];
        if digits.is_empty() || !digits.bytes().all(|b|(b as char).is_digit(radix)){
            return f64::NAN
        }
        let significant=digits.trim_start_matches('0');
        if significant.is_empty(){return 0.0}
        if significant.len()>1024{return f64::INFINITY}
        if let Ok(n)=u64::from_str_radix(significant,radix){return n as f64}
        return BigInt::parse(t).map_or(f64::NAN,|n|n.number());
    }
    if !t.bytes().all(|b|matches!(b,b'0'..=b'9'|b'.'|b'e'|b'E'|b'+'|b'-')){
        return f64::NAN
    }
    t.parse().unwrap_or(f64::NAN)
}

impl JsVal {
    pub fn str(s: impl AsRef<str>) -> Self {
        Self::Str(JsString::from(s.as_ref()))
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
            Self::BigInt(n) => !n.zero(),
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Object(id) => !id.is_html_dda(),
            Self::Symbol(_) => true,
        }
    }

    pub fn to_number(&self) -> f64 {
        match self {
            Self::Undefined => f64::NAN,
            Self::Null => 0.0,
            Self::Bool(b) => if *b { 1.0 } else { 0.0 },
            Self::Number(n) => *n,
            Self::Str(s) => string_number(s),
            Self::BigInt(_) | Self::Symbol(_) | Self::Object(_) => f64::NAN,
        }
    }

    pub fn to_i32(&self) -> i32 {
        let n = self.to_number();
        if !n.is_finite() || n == 0.0 {
            0
        } else {
            integer_bits(n) as i32
        }
    }

    pub fn to_u32(&self) -> u32 {
        self.to_i32() as u32
    }

    pub fn typeof_str(&self, heap: &HeapArena) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::Object(id) if id.is_html_dda() => "undefined",
            Self::Null => "object",
            Self::Bool(_) => "boolean",
            Self::Number(_) => "number",
            Self::BigInt(_) => "bigint",
            Self::Str(_) => "string",
            Self::Symbol(_) => "symbol",
            Self::Object(id) => {
                let mut at=*id;
                for _ in 0..128 {
                    match heap[at.0].kind{
                        ObjectKind::Function(_)|ObjectKind::RevokedProxy{callable:true,..}=>return "function",
                        ObjectKind::Proxy{target,..}=>at=target,
                        _=>break,
                    }
                }
                "object"
            }
        }
    }

    pub fn strict_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) | (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::BigInt(a), Self::BigInt(b)) => a == b,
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
            (Self::Null | Self::Undefined, Self::Object(id))
            | (Self::Object(id), Self::Null | Self::Undefined) => id.is_html_dda(),
            (Self::BigInt(n),Self::Number(a)) | (Self::Number(a),Self::BigInt(n)) =>
                n.compare_number(*a)==Some(std::cmp::Ordering::Equal),
            (Self::BigInt(n),Self::Str(a)) | (Self::Str(a),Self::BigInt(n)) =>
                BigInt::parse(a).as_ref()==Ok(n),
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
    Float16,
    BigInt64,
    BigUint64,
}

/// ECMAScript integer conversions truncate then wrap modulo 2^32.
/// Rust's saturating float casts give a different result for large numbers.
#[inline]
pub(crate) fn integer_bits(n: f64) -> u32 {
    // Avoid a floating-point remainder for the common integer and byte
    // conversion ranges. Truncation here is exact even for negative inputs.
    if (-4294967296.0..4294967296.0).contains(&n) {
        n as i64 as u32
    } else if n.is_finite() {
        (n.trunc() % 4294967296.0) as i64 as u32
    } else {
        0
    }
}

impl TypedKind {
    #[inline]
    pub fn bytes_per_element(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    pub(crate) fn is_big(self)->bool {
        matches!(self, Self::BigInt64|Self::BigUint64)
    }

    #[inline]
    pub(crate) fn decode(self, bytes:&[u8],off:usize,i:usize)->JsVal {
        if !self.is_big() {
            return JsVal::Number(self.read_elem(bytes,off,i));
        }
        let at=off+i*8;
        let Some(raw)=bytes.get(at..at+8) else {return JsVal::Undefined;};
        let value=u64::from_le_bytes(raw.try_into().unwrap());
        JsVal::BigInt(if self==Self::BigInt64 {BigInt::signed(value as i64)}else{BigInt::unsigned(value)})
    }

    pub(crate) fn element_text(self, bytes:&[u8],off:usize,i:usize)->String{
        if self.is_big(){
            let at=off+i*8;
            let value=u64::from_le_bytes(bytes[at..at+8].try_into().unwrap());
            if self==Self::BigInt64{(value as i64).to_string()}else{value.to_string()}
        }else{
            crate::vm::format_js_number(self.read_elem(bytes,off,i))
        }
    }

    #[inline]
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
            Self::BigInt64|Self::BigUint64=> f64::NAN,
            Self::Float16=>float16::number(u16::from_le_bytes([s[0],s[1]])),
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
            Self::Int8 => dst[0] = integer_bits(val) as u8,
            Self::Uint8 => dst[0] = integer_bits(val) as u8,
            Self::Uint8Clamped => {
                dst[0] = if val.is_nan() {
                    0
                } else {
                    val.round_ties_even().clamp(0.0, 255.0) as u8
                };
            }
            Self::BigInt64|Self::BigUint64=> {},
            Self::Float16=>dst.copy_from_slice(&float16::bits(val).to_le_bytes()),
            Self::Int16 => dst.copy_from_slice(&(integer_bits(val) as i16).to_le_bytes()),
            Self::Uint16 => dst.copy_from_slice(&(integer_bits(val) as u16).to_le_bytes()),
            Self::Int32 => dst.copy_from_slice(&(integer_bits(val) as i32).to_le_bytes()),
            Self::Uint32 => dst.copy_from_slice(&integer_bits(val).to_le_bytes()),
            Self::Float32 => dst.copy_from_slice(&(val as f32).to_le_bytes()),
            Self::Float64 => dst.copy_from_slice(&val.to_le_bytes()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forward {
    Call,
    Apply,
    ReflectApply,
}

impl Forward {
    pub(crate) fn name(self) -> &'static str {
        if self == Self::Call { "call" } else { "apply" }
    }
}

#[derive(Clone)]
pub struct UserFnExtra {
    pub lexical_this: Option<JsVal>,
    pub home: Option<ObjId>,
}

#[derive(Clone)]
pub struct BoundFunction {
    pub target: ObjId,
    pub bound_this: JsVal,
    pub bound_args: Vec<JsVal>,
}

#[derive(Clone)]
pub struct WasmExportFn {
    pub instance: ObjId,
    pub index: u32,
    pub export_name: String,
}

#[derive(Clone)]
pub enum JsFunction {
    Forward(Forward),
    User {
        ast: std::sync::Arc<FunctionAst>,
        closure: EnvId,
        extra: Option<Box<UserFnExtra>>,
    },
    Native {
        name: &'static str,
        func: NativeFn,
    },
    Bound(Box<BoundFunction>),
    WasmExport(Box<WasmExportFn>),
}

impl JsFunction {
    #[inline]
    pub fn user(
        ast: std::sync::Arc<FunctionAst>,
        closure: EnvId,
        lexical_this: Option<JsVal>,
        home: Option<ObjId>,
    ) -> Self {
        let extra = if lexical_this.is_some() || home.is_some() {
            Some(Box::new(UserFnExtra { lexical_this, home }))
        } else {
            None
        };
        Self::User {
            ast,
            closure,
            extra,
        }
    }

    #[inline]
    pub fn bound(target: ObjId, bound_this: JsVal, bound_args: Vec<JsVal>) -> Self {
        Self::Bound(Box::new(BoundFunction {
            target,
            bound_this,
            bound_args,
        }))
    }

    #[inline]
    pub fn wasm_export(instance: ObjId, index: u32, export_name: String) -> Self {
        Self::WasmExport(Box::new(WasmExportFn {
            instance,
            index,
            export_name,
        }))
    }
}

impl std::fmt::Debug for JsFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User { ast, .. } => write!(f, "[Function {:?}]", ast.name),
            Self::Forward(mode) => write!(f, "[NativeFunction {}]", mode.name()),
            Self::Native { name, .. } => write!(f, "[NativeFunction {name}]"),
            Self::Bound(_) => write!(f, "[BoundFunction]"),
            Self::WasmExport(w) => write!(f, "[WasmFunction {}]", w.export_name),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PromiseState {
    Pending,
    Fulfilled(JsVal),
    Rejected(JsVal),
}

#[derive(Debug, Clone, Copy)]
pub enum ReactionTarget {
    Promise(ObjId),
    Callbacks(ObjId, ObjId),
    Stream(ObjId,crate::streams::Step),
    ViewTransition(ObjId),
    Ignore,
}
impl ReactionTarget {
    pub(crate) fn roots(self) -> impl Iterator<Item=ObjId> {
        match self {
            Self::Promise(id) | Self::Stream(id,_) | Self::ViewTransition(id) => [Some(id),None],
            Self::Callbacks(resolve,reject) => [Some(resolve),Some(reject)],
            Self::Ignore => [None,None],
        }.into_iter().flatten()
    }
}
#[derive(Debug, Clone)]
pub struct PromiseReaction {
    pub on_fulfilled: Option<ObjId>,
    pub on_rejected: Option<ObjId>,
    pub target: ReactionTarget,
}

#[derive(Clone)]
pub struct BufferViewInner {
    pub(crate) buffer: Storage,
    pub(crate) byte_offset: usize,
    pub(crate) byte_length: Option<usize>,
}

#[derive(Clone)]
pub struct BufferView(Box<BufferViewInner>);

impl std::ops::Deref for BufferView {
    type Target = BufferViewInner;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for BufferView {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl BufferView {
    #[inline]
    pub(crate) fn new(buffer: Storage, byte_offset: usize, byte_length: Option<usize>) -> Self {
        Self(Box::new(BufferViewInner {
            buffer,
            byte_offset,
            byte_length,
        }))
    }
    pub(crate) fn fixed(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        Self::new(bytes.into(), 0, Some(len))
    }
}

#[derive(Clone)]
pub struct PromiseData {
    pub state: PromiseState,
    pub reactions: Vec<PromiseReaction>,
}

#[derive(Clone)]
pub struct ErrorData {
    pub label: &'static str,
    pub(crate) trace: Rc<crate::errors::Trace>,
    pub dom: Option<Rc<DomError>>,
}

#[derive(Clone)]
pub struct DerivedThisData {
    pub owner: ObjId,
    pub target: ObjId,
    pub receiver: Option<ObjId>,
    pub instance: Option<ObjId>,
}

#[derive(Clone)]
pub struct RegExpIteratorData {
    pub matcher: Option<ObjId>,
    pub input: JsString,
    pub global: bool,
    pub unicode: bool,
}

#[derive(Clone)]
pub struct DomError{
    pub(crate) name:String,
    pub(crate) message:String,
    pub(crate) code:u16,
    pub(crate) limits:Option<(Option<f64>,Option<f64>)>,
}
impl DomError{
    pub(crate) fn text(&self)->String{
        if self.message.is_empty(){self.name.clone()}else if self.name.is_empty(){self.message.clone()}
        else{format!("{}: {}",self.name,self.message)}
    }
}
ferrum_platform::wire_fields!(DomError {name,message,code,limits});

#[derive(Clone)]
pub enum ObjectKind {
    Ordinary,
    RawJson(JsString),
    Indexed,
    Stream,
    ModuleNamespace { deferred: Option<usize> },
    DerivedThis(Box<DerivedThisData>),
    ClassScope(EnvId),
    Boxed(JsVal),
    Intl(Rc<crate::intl::Instance>),
    Arguments { owner: Option<EnvId>, names: Box<[Option<JsString>]> },
    Iterator(Box<crate::vm::IteratorState>),
    Resources(Box<crate::vm::ResourceState>),
    StringIterator { text: JsString, cursor: usize },
    ArrayIterator { source: Option<ObjId>, index: usize, mode: u8 },
    Date(f64),
    Temporal(Rc<crate::temporal::Value>),
    Error(Box<ErrorData>),
    Body(Box<crate::body::Body>),
    Blob(std::rc::Rc<crate::blob::Blob>),
    WebUrl(Box<crate::url_api::WebUrl>),
    Pairs(Box<crate::pairs::Pairs>),
    PairIter { source: ObjId, index: usize, mode: u8 },
    Geometry(Box<crate::geometry::Geometry>),
    DomQuad,
    Storage { persistent: bool },
    Generator(Box<crate::vm::GeneratorState>),
    Array(ArrayPayload),
    Function(JsFunction),
    Regex{rx:std::sync::Arc<crate::regexp::Pattern>},
    RegExpIterator(Box<RegExpIteratorData>),
    TextDecoder(Box<ferrum_net::charset::TextDecoder>),
    TextEncoder,
    IdleDeadline(f64),
    Animation(Box<crate::animations::Playback>),
    Effect(Box<crate::animations::Effect>),
    DocumentTimeline,
    MessageChannel,
    FileReader { serial: u64, state: u8 },
    MessagePort(crate::channels::PortState),
    Broadcast(std::sync::Arc<crate::channels::Subscription>),
    ArrayBuffer(Storage),
    TypedArray {kind: TypedKind, view: BufferView},
    DataView {view: BufferView},
    Promise(Box<PromiseData>),
    Map(Box<crate::vm::keyed::Table>),
    Set(Box<crate::vm::keyed::Table>),
    WeakRef(JsVal),
    Registry(Box<crate::vm::weak::Registry>),
    WeakMap(Box<crate::vm::keyed::Table>),
    WeakSet(Box<crate::vm::keyed::Table>),
    KeyIter { source: Option<ObjId>, cursor: u64, mode: u8 },
    RevokedProxy{callable:bool,constructible:bool},
    Proxy {
        target: ObjId,
        handler: ObjId,
    },
    DomNode(NodeId),
    DomStyle(NodeId),
    ResolvedStyle(NodeId,i8),
    StyleValue(Box<crate::typed_om::StyleValue>),
    TransformValue(Vec<ObjId>),
    StyleMap { node: NodeId, computed: bool },
    DomClassList(NodeId),
    DomForList(NodeId),
    Dataset(NodeId),
    TreeWalker(usize),
    DomRange(usize),
    Selection(usize),
    NodeCollection(Rc<crate::collections::Collection>),
    NamedNodeMap(NodeId),
    ValidityState(NodeId),
    MutationObserver(ObjId),
    PerformanceEntry(&'static str),
    PerformanceObserver(Box<crate::performance::Listener>),
    Profiler(Rc<crate::profiler::Session>),
    PerformanceList(Vec<crate::performance::Entry>),
    LayoutObserver(Box<crate::observers::Observer>),
    IntersectionObserverEntry(Box<crate::observers::IntersectionEntryData>),
    Attribute(Box<AttrData>),
    CssRuleList(NodeId),
    CssStyleSheet(NodeId),
    ImageData,
    FileList(usize),
    Canvas2D(NodeId),
    CanvasGradient(Box<PaintStyle>),
    WebGL(NodeId),
    WebGLResource {
        kind: &'static str,
        gl_id: u32,
    },
    WasmModule(Rc<WasmModule>),
    WasmInstance(Rc<crate::vm::wasm::Instance>),
    WasmExtern(JsVal),
    WasmMemory(WasmMemory),
    WasmGlobal(WasmGlobal),
    WasmTable(WasmTable),
    Crypto(Option<ObjId>),
    SubtleCrypto,
    CryptoKey {
        data: std::sync::Arc<crate::webcrypto::CryptoKeyData>,
        algorithm: ObjId,
        usages: ObjId,
    },
}

impl std::fmt::Debug for ObjectKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ObjectKind")
    }
}

#[derive(Debug, Clone)]
pub struct AttrData {
    pub owner_element: Option<NodeId>,
    pub owner_doc: NodeId,
    pub namespace_uri: Option<String>,
    pub name: String,
    pub value: String,
}

impl AttrData {
    #[inline]
    pub fn prefix(&self) -> Option<&str> {
        if self.namespace_uri.is_some() {
            self.name.split_once(':').map(|(p, _)| p)
        } else {
            None
        }
    }

    #[inline]
    pub fn local_name(&self) -> &str {
        if self.namespace_uri.is_some() {
            self.name.split_once(':').map_or(&self.name, |(_, l)| l)
        } else {
            &self.name
        }
    }
}

#[derive(Debug, Clone)]
pub struct PropSlot {
    pub value: JsVal,
    pub(crate) functions: Option<Rc<AccessorPair>>,
    pub order: u32,
    pub accessor: bool,
    pub enumerable: bool,
    pub configurable: bool,
    pub writable: bool,
}

/// Accessors are uncommon compared with ordinary data properties. Share
/// immutable pairs between descriptor copies until a definition changes.
#[derive(Debug, Clone, Default)]
pub(crate) struct AccessorPair {
    get: Option<ObjId>,
    set: Option<ObjId>,
}

impl PropSlot {
    pub fn getter(&self) -> Option<ObjId> {
        self.functions.as_ref().and_then(|pair| pair.get)
    }

    pub fn setter(&self) -> Option<ObjId> {
        self.functions.as_ref().and_then(|pair| pair.set)
    }

    pub(crate) fn set_getter(&mut self, id: Option<ObjId>) {
        Rc::make_mut(self.functions.get_or_insert_with(Default::default)).get = id;
    }

    pub(crate) fn set_setter(&mut self, id: Option<ObjId>) {
        Rc::make_mut(self.functions.get_or_insert_with(Default::default)).set = id;
    }

    pub fn data(value: JsVal) -> Self {
        Self {
            value,
            functions: None,
            accessor: false,
            enumerable: true,
            configurable: true,
            writable: true,
            order: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SparseArray {
    pub holes: Vec<usize>,
    // Logical length beyond the materialized dense prefix (zero otherwise).
    pub len: u32,
}

#[derive(Debug, Clone)]
pub struct JsObject {
    proto_ref: ProtoRef,
    pub props: Slots<PropSlot, JsString>,
    pub kind: ObjectKind,
    pub(crate) sparse: Option<Box<SparseArray>>,
    next_order: u32,
    pub extensible: bool,
    pub sealed_elements: bool,
    pub frozen_elements: bool,
    pub length_readonly: bool,
    pub(crate) deferred_prototype: bool,
    pub(crate) deferred_keys: u8,
    pub(crate) constructible: bool,
    pub(crate) native_length: u8,
    pub(crate) alive: bool,
    pub(crate) dom_proto: bool,
    /// ECMAScript Realm that allocated this object (0 is the main window).
    /// Functions run in this realm; platform objects use it as their
    /// relevant realm.
    pub(crate) realm: u16,
}

const _: () = assert!(std::mem::size_of::<PropSlot>() <= 40);
const _: () = assert!(std::mem::size_of::<ObjectKind>() <= 48);
const _: () = assert!(std::mem::size_of::<JsObject>() <= 96);
const _: () = assert!(std::mem::size_of::<ProtoRef>() == 8);

impl JsObject {
    #[inline]
    pub fn proto(&self) -> Option<ObjId> {
        self.proto_ref.unpack()
    }

    #[inline]
    pub fn set_proto(&mut self, proto: Option<ObjId>) {
        self.proto_ref = ProtoRef::pack(proto);
    }

    #[inline]
    pub fn array_payload(&self) -> Option<&ArrayPayload> {
        match &self.kind {
            ObjectKind::Array(payload) => Some(payload),
            _ => None,
        }
    }

    #[inline]
    pub fn array_payload_mut(&mut self) -> Option<&mut ArrayPayload> {
        match &mut self.kind {
            ObjectKind::Array(payload) => Some(payload),
            _ => None,
        }
    }

    #[inline]
    pub fn array_holes(&self) -> &[usize] {
        self.sparse.as_deref().map_or(&[], |s| s.holes.as_slice())
    }

    #[inline]
    pub fn has_holes(&self) -> bool {
        self.sparse.as_deref().is_some_and(|s| !s.holes.is_empty())
    }

    #[inline]
    pub(crate) fn sparse_len(&self) -> u32 {
        self.sparse.as_deref().map_or(0, |s| s.len)
    }

    #[inline]
    pub fn array_holes_mut(&mut self) -> &mut Vec<usize> {
        &mut self
            .sparse
            .get_or_insert_with(|| Box::new(SparseArray::default()))
            .holes
    }

    #[inline]
    pub fn set_array_holes(&mut self, holes: Vec<usize>) {
        if holes.is_empty() {
            if let Some(s) = self.sparse.as_deref_mut() {
                s.holes.clear();
                if s.len == 0 {
                    self.sparse = None;
                }
            }
        } else {
            self.sparse
                .get_or_insert_with(|| Box::new(SparseArray::default()))
                .holes = holes;
        }
    }

    #[inline]
    pub(crate) fn set_sparse_len(&mut self, len: u32) {
        if len == 0 {
            if let Some(s) = self.sparse.as_deref_mut() {
                s.len = 0;
                if s.holes.is_empty() {
                    self.sparse = None;
                }
            }
        } else {
            self.sparse
                .get_or_insert_with(|| Box::new(SparseArray::default()))
                .len = len;
        }
    }

    #[inline]
    pub(crate) fn shape_id(&self) -> u32 {
        if matches!(self.kind, ObjectKind::Ordinary) {
            self.props.shape()
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn invalidate_shape(&mut self) {
        self.props.set_shape(0);
    }

    /// Append a brand-new own data property with a known shape transition
    /// (used by fast object-literal construction and ordinary property writes).
    #[inline]
    pub(crate) fn put_unique_data_shaped(&mut self, name: &str, value: JsVal, next_shape: u32) {
        self.put_unique_key_shaped(JsString::from(name), value, next_shape);
    }

    #[inline]
    pub(crate) fn put_unique_key_shaped(&mut self, key: JsString, value: JsVal, next_shape: u32) {
        let mut slot = PropSlot::data(value);
        slot.order = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        self.props.insert_unique_shaped(key, slot, next_shape);
    }
    // All ordinary constructors have an own, non-enumerable "prototype".
    // Most functions are only called, so delay the otherwise unobservable
    // allocation of the prototype object and the reference back to its owner.
    pub(crate) fn reserve_prototype(&mut self) {
        debug_assert_eq!(self.next_order, 2);
        self.deferred_prototype = true;
        self.next_order = 3;
    }

    /// Replacing a key preserves its position. A deleted key that is added
    /// again gets a new position, even if the hash table reuses its bucket.
    pub fn put(&mut self, name: &str, mut slot: PropSlot) {
        if self.deferred_prototype && name == "prototype" {
            self.deferred_prototype = false;
            slot.order = 2;
            self.props.insert(JsString::from(name), slot);
        } else if let Some(index) = self.deferred_key(name) {
            self.deferred_keys &= !(1 << index);
            slot.order = index;
            self.props.insert(JsString::from(name), slot);
        } else if let Some(previous) = self.props.get_mut(name) {
            slot.order = previous.order;
            *previous = slot;
        } else {
            slot.order = self.next_order;
            self.next_order = self.next_order.saturating_add(1);
            self.props.insert_unique(JsString::from(name), slot);
        }
    }

    pub fn accessor(&mut self, name: &str, func: ObjId, getter: bool, enumerable: bool) {
        let mut slot = self.props.get(name).filter(|s| s.accessor)
            .cloned().unwrap_or_else(|| PropSlot::data(JsVal::Undefined));
        slot.accessor = true;
        slot.enumerable = enumerable;
        slot.writable = false;
        if getter {
            slot.set_getter(Some(func));
        } else {
            slot.set_setter(Some(func));
        }
        self.invalidate_shape();
        self.put(name, slot);
        self.invalidate_shape();
    }

    pub(crate) fn deferred_key(&self, key:&str) -> Option<u32> {
        if self.deferred_keys == 0 { return None; }
        match key {
            "length" if self.deferred_keys & 1 != 0 => Some(0),
            "name" if self.deferred_keys & 2 != 0 => Some(1),
            _=>None,
        }
    }

    pub fn recycle(&mut self, retain_small_props: bool) {
        self.props.reset_for_pool(retain_small_props, 8);
        self.proto_ref = ProtoRef::default();
        self.kind = ObjectKind::Ordinary;
        self.sparse = None;
        self.extensible = true;
        self.sealed_elements = false;
        self.frozen_elements = false;
        self.length_readonly = false;
        self.deferred_prototype = false;
        self.deferred_keys = 0;
        self.constructible = false;
        self.native_length = 0;
        self.alive = false;
        self.dom_proto = false;
        self.realm = 0;
        self.next_order = 0;
    }

    pub fn reuse(&mut self, proto: Option<ObjId>, kind: ObjectKind) {
        let ordinary = matches!(kind, ObjectKind::Ordinary);
        let function = matches!(kind, ObjectKind::Function(_));
        let constructible = match &kind {
            ObjectKind::Function(JsFunction::User { ast, .. }) => {
                !ast.is_arrow && !ast.is_method && !ast.is_async && !ast.is_generator
            }
            ObjectKind::Function(JsFunction::Native { name, .. }) => !name.is_empty(),
            _ => false,
        };
        self.proto_ref = ProtoRef::pack(proto);
        self.props.clear();
        if ordinary {
            self.props.set_shape(1);
        }
        self.kind = kind;
        self.sparse = None;
        self.extensible = true;
        self.sealed_elements = false;
        self.frozen_elements = false;
        self.length_readonly = false;
        self.deferred_prototype = false;
        self.deferred_keys = if function { 3 } else { 0 };
        self.constructible = constructible;
        self.native_length = 0;
        self.alive = true;
        self.dom_proto = false;
        self.realm = 0;
        self.next_order = if function { 2 } else { 0 };
    }

    pub fn new(proto: Option<ObjId>, kind: ObjectKind) -> Self {
        let ordinary = matches!(kind, ObjectKind::Ordinary);
        let function = matches!(kind, ObjectKind::Function(_));
        let constructible = match &kind {
            ObjectKind::Function(JsFunction::User { ast, .. }) => !ast.is_arrow && !ast.is_method && !ast.is_async && !ast.is_generator,
            ObjectKind::Function(JsFunction::Native { name, .. }) => !name.is_empty(),
            _=>false,
        };
        let mut props = Slots::default();
        if ordinary {
            props.set_shape(1);
        }
        Self {
            proto_ref: ProtoRef::pack(proto),
            props,
            kind,
            sparse: None,
            next_order: if function {2} else {0},
            extensible: true,
            sealed_elements: false,
            frozen_elements: false,
            length_readonly: false,
            deferred_prototype: false,
            deferred_keys: if function {3} else {0},
            constructible,
            native_length: 0,
            alive: true,
            dom_proto: false,
            realm: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnvEntry {
    pub val: JsVal,
    pub is_const: bool,
    pub readonly_silent: bool,
    pub(crate) uninitialized:bool,
    pub(crate) lexical:bool,
    pub(crate) deletable:bool,
}

#[derive(Debug, Clone)]
pub struct LexEnv {
    pub parent: Option<EnvId>,
    pub is_function_scope: bool,
    pub(crate) strict: bool,
    pub(crate) with_object: bool,
    // True when this env or any ancestor is a `with` scope; cached identifier
    // lookups are bypassed there because the with object can shadow globals.
    pub(crate) with_active: bool,
    // Sloppy direct eval may introduce a nearer var binding during the RHS
    // of an assignment. The left-hand reference must already be resolved.
    pub(crate) may_eval: bool,
    pub(crate) parameters: bool,
    pub(crate) catch_parameter: bool,
    pub(crate) resources: Option<ObjId>,
    pub(crate) tail_calls: bool,
    pub(crate) generation: u32,
    pub(crate) live: bool,
    pub bindings: Slots<EnvEntry,JsString>,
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

ferrum_platform::wire_enum!(LogLevel {0=>Log,1=>Info,2=>Warn,3=>Error});
ferrum_platform::wire_fields!(ConsoleEntry {level,text});
