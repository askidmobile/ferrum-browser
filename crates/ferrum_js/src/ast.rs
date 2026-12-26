//! ES6+ JavaScript Abstract Syntax Tree (AST) definitions.
//!
//! All AST types are `Send + Sync + 'static` so scripts can be lexed & parsed
//! on background worker threads and moved into `JsRuntime` in O(1), and use
//! iterative `Drop` so arbitrarily deep/chained trees never overflow the stack.

use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Lock-free monomorphic inline cache slot embedded in `JsExpr::Member`.
/// Packed layout: `(shape_id: u32) << 32 | (runtime_id: u16) << 16 | (slot_idx: u16)`.
/// `0` means uncached / miss. Safe to read/write across cloned/shared ASTs.
/// The fourth word mirrors the first as an alternate field entry so two
/// stable shapes can alternate at one site without evicting each other.
pub struct MemberIc(AtomicU64, AtomicU64, AtomicU32, AtomicU64);

impl MemberIc {
    #[inline]
    pub const fn new() -> Self {
        Self(
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU32::new(0),
            AtomicU64::new(0),
        )
    }

    #[inline]
    pub fn load(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn store(&self, shape_id: u32, runtime_id: u16, slot_idx: u16) {
        let packed =
            ((shape_id as u64) << 32) | ((runtime_id as u64) << 16) | (slot_idx as u64);
        self.0.store(packed, Ordering::Relaxed);
    }

    #[inline]
    pub fn load_alt(&self) -> u64 {
        self.3.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn store_alt(&self, shape_id: u32, runtime_id: u16, slot_idx: u16) {
        let packed =
            ((shape_id as u64) << 32) | ((runtime_id as u64) << 16) | (slot_idx as u64);
        self.3.store(packed, Ordering::Relaxed);
    }

    #[inline]
    pub fn load_proto(&self) -> u64 {
        self.1.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn store_proto(&self, tag: u8, runtime_id: u16, slot_idx: u16) {
        let packed = ((tag as u64) << 32) | ((runtime_id as u64) << 16) | (slot_idx as u64);
        self.1.store(packed, Ordering::Relaxed);
    }
}

impl MemberIc {
    /// DOM getter/data cache stored in the first word. High tag bits never
    /// collide with shape ids (bounded by `shape_transitions` 65536).
    #[inline]
    pub fn load_dom(&self) -> Option<(u16, u8, u32)> {
        let packed = self.load();
        let tag = ((packed >> 48) & 0xFF) as u8;
        if tag != 0xFE && tag != 0xFD {
            return None;
        }
        Some(((packed >> 32) as u16, tag, packed as u32))
    }
    #[inline]
    pub fn store_dom(&self, runtime_id: u16, tag: u8, obj_index: u32) {
        let packed = ((tag as u64) << 48) | ((runtime_id as u64) << 32) | obj_index as u64;
        self.0.store(packed, Ordering::Relaxed);
    }
    /// Version word shared with the prototype cache; a DOM cache hit only
    /// uses it for the owning runtime's DOM prototype revision.
    #[inline]
    pub fn load_version(&self) -> u64 {
        self.1.load(Ordering::Relaxed)
    }
    #[inline]
    pub fn store_version(&self, version: u64) {
        self.1.store(version, Ordering::Relaxed);
    }
    /// Receiver prototype `ObjId` paired with a DOM inline cache entry so
    /// cross-realm and subclass DOM wrappers never alias cached methods/getters.
    #[inline]
    pub fn load_dom_proto(&self) -> u32 {
        self.2.load(Ordering::Relaxed)
    }
    #[inline]
    pub fn store_dom_proto(&self, proto: u32) {
        self.2.store(proto, Ordering::Relaxed);
    }
}

/// Lock-free inline cache for an own data property of the realm global
/// object resolved after the lexical chain missed. Packed layout:
/// `(runtime_id: u16) << 48 | (realm: u16) << 32 | (slot_index + 1: u16)`.
/// `0` means uncached. The slot key and descriptor are verified on every
/// use, so a delete/redefine or realm switch simply misses.
#[derive(Debug, Default)]
pub(crate) struct GlobalIc(AtomicU64);

impl GlobalIc {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    #[inline]
    pub(crate) fn load(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn store(&self, runtime_id: u16, realm: u16, slot_idx: u16) {
        let packed = ((runtime_id as u64) << 48)
            | ((realm as u64) << 32)
            | ((slot_idx as u64) + 1);
        self.0.store(packed, Ordering::Relaxed);
    }
}

impl Default for MemberIc {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for MemberIc {
    #[inline]
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MemberIc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MemberIc({:#x})", self.load())
    }
}

/// Per-loop inline cache for the generic interpreter tier. Compiled lazily
/// when a loop becomes hot and guarded on every use by binding identity and
/// value-kind checks; an incompatible loop simply falls back to AST evaluation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LoopBinding {
    pub hops: u8,
    pub idx: u16,
    pub global: bool,
}

#[derive(Debug)]
pub(crate) enum LoopRhs {
    Const(f64),
    Binding(LoopBinding, Box<str>),
    Length(LoopBinding, Box<str>),
}

#[derive(Debug)]
pub(crate) struct LoopStep {
    pub target: LoopBinding,
    pub name: Box<str>,
    pub delta: f64,
    /// Cached global-object property slot for a global var step target.
    pub prop_idx: u16,
}

#[derive(Debug)]
pub(crate) struct LoopHeader {
    pub runtime_id: u16,
    pub lhs: LoopBinding,
    pub lhs_name: Box<str>,
    pub op: JsBinOp,
    pub rhs: LoopRhs,
    pub step: Option<LoopStep>,
}

/// Per-site numeric loop data. Cloned ASTs start cold. A proven
/// numerical recurrence stays on the register VM when its surrounding
/// function subsequently becomes eligible for generic bytecode.
pub struct LoopHot {
    runtime_id: AtomicU16,
    pub(crate) template: std::sync::OnceLock<Box<crate::vm::numeric_loop::Template>>,
    pub(crate) accelerated: std::sync::atomic::AtomicBool,
}

impl LoopHot {
    #[inline]
    pub const fn new() -> Self {
        Self {
            runtime_id: AtomicU16::new(0),
            template: std::sync::OnceLock::new(),
            accelerated: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn is_hot(&self, runtime_id: u16) -> bool {
        self.runtime_id.load(Ordering::Relaxed) == runtime_id
    }

    #[inline]
    pub fn mark_hot(&self, runtime_id: u16) {
        self.runtime_id.store(runtime_id, Ordering::Relaxed);
    }
}

impl Default for LoopHot {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for LoopHot {
    #[inline]
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LoopHot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LoopHot({})", self.runtime_id.load(Ordering::Relaxed))
    }
}

pub struct LoopIc {
    pub(crate) header: std::sync::OnceLock<Box<LoopHeader>>,
    pub(crate) capture: std::sync::OnceLock<bool>,
    pub(crate) hot: LoopHot,
}

impl LoopIc {
    #[inline]
    pub const fn new() -> Self {
        Self {
            header: std::sync::OnceLock::new(),
            capture: std::sync::OnceLock::new(),
            hot: LoopHot::new(),
        }
    }
}

impl Default for LoopIc {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for LoopIc {
    #[inline]
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LoopIc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LoopIc")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
    Using,
    AwaitUsing,
}
impl VarKind {
    pub(crate) fn resource(self) -> bool {
        matches!(self, Self::Using | Self::AwaitUsing)
    }
}

#[derive(Debug, Clone)]
pub enum BindingPattern {
    Ident(String),
    Target(Box<JsExpr>),
    Array(Vec<Option<(BindingPattern, Option<JsExpr>)>>, Option<Box<BindingPattern>>),
    Object(Vec<(PropKey, BindingPattern, Option<JsExpr>)>, Option<Box<BindingPattern>>),
}

#[derive(Debug, Clone)]
pub struct ParamSpec {
    pub pattern: BindingPattern,
    pub default: Option<Box<JsExpr>>,
    pub is_rest: bool,
}

#[derive(Debug, Clone)]
pub enum ClassKey {
    Public(String),
    Computed(JsExpr),
    Private(String),
}

#[derive(Debug, Clone)]
pub struct Decorator {
    pub expr: JsExpr,
    /// A resumable expression may have already saved the reference base.
    pub receiver: Option<JsExpr>,
}

#[derive(Debug, Clone)]
pub enum ClassElement {
    Field {
        decorators: Vec<Decorator>,
        key: ClassKey,
        init: Option<JsExpr>,
        is_static: bool,
        auto: bool,
    },
    Method {
        decorators: Vec<Decorator>,
        key: ClassKey,
        func: Arc<FunctionAst>,
        is_static: bool,
        kind: MethodKind,
    },
    StaticBlock(Vec<JsStmt>),
}

/// Sentinel byte offset meaning an AST node is compiler-synthesized (no source location).
pub const NO_POS: u32 = u32::MAX;

/// Shared script/module/eval source metadata across a parsed program and all nested closures.
/// Keeps a single `Arc<str>` for source text, lazy URL binding (`OnceLock`) so background
/// pre-parsed scripts inherit the document/script URL on handoff in O(1), and a lazy line-start
/// table computed only when an `Error` stack trace actually queries `:line:column`.
///
/// A `//# sourceURL=` pragma is recorded by the lexer from real comments only and bound via
/// [`ScriptOrigin::set_pragma_url`] once parsing completes; it takes priority over the
/// explicit/default URL.
struct LineTable {
    all_ascii: bool,
    starts: Box<[u32]>,
    utf16_ckpts: Box<[(u32, u32)]>,
}

pub struct ScriptOrigin {
    pub text: Arc<str>,
    pub url: std::sync::OnceLock<Arc<str>>,
    /// Set only on evaluation of a readable script. The debugger's sourceURL
    /// pragma must never determine profiler visibility or resource identity.
    pub(crate) profile: std::sync::OnceLock<crate::profiler::Source>,
    pragma: std::sync::OnceLock<Arc<str>>,
    pub url_parent: Option<Arc<ScriptOrigin>>,
    parent_byte_offset: u32,
    resolved_base: std::sync::OnceLock<(u32, u32)>,
    line_table: std::sync::OnceLock<LineTable>,
}

impl ScriptOrigin {
    pub fn new(text: Arc<str>, explicit_url: Option<&str>) -> Arc<Self> {
        let url_lock = std::sync::OnceLock::new();
        if let Some(u) = explicit_url.filter(|s| !s.is_empty()) {
            let _ = url_lock.set(Arc::from(u));
        }
        Arc::new(Self {
            text,
            url: url_lock,
            profile: std::sync::OnceLock::new(),
            pragma: std::sync::OnceLock::new(),
            url_parent: None,
            parent_byte_offset: 0,
            resolved_base: std::sync::OnceLock::new(),
            line_table: std::sync::OnceLock::new(),
        })
    }

    pub fn new_subslice(
        text: Arc<str>,
        parent: Arc<ScriptOrigin>,
        parent_byte_offset: u32,
    ) -> Arc<Self> {
        Arc::new(Self {
            text,
            url: std::sync::OnceLock::new(),
            profile: std::sync::OnceLock::new(),
            pragma: std::sync::OnceLock::new(),
            url_parent: Some(parent),
            parent_byte_offset,
            resolved_base: std::sync::OnceLock::new(),
            line_table: std::sync::OnceLock::new(),
        })
    }

    /// Fresh origin with the same text/URL/pragma and parent chain but no
    /// runtime-bound `profile` or lazily computed line/offset caches.
    pub(crate) fn cold_clone_origin(&self) -> Arc<Self> {
        let url = std::sync::OnceLock::new();
        if let Some(value) = self.url.get() {
            let _ = url.set(Arc::clone(value));
        }
        let pragma = std::sync::OnceLock::new();
        if let Some(value) = self.pragma.get() {
            let _ = pragma.set(Arc::clone(value));
        }
        let url_parent = self.url_parent.as_ref().map(|parent| parent.cold_clone_origin());
        Arc::new(Self {
            text: Arc::clone(&self.text),
            url,
            profile: std::sync::OnceLock::new(),
            pragma,
            url_parent,
            parent_byte_offset: self.parent_byte_offset,
            resolved_base: std::sync::OnceLock::new(),
            line_table: std::sync::OnceLock::new(),
        })
    }

    /// Binds a lexer-recorded `sourceURL` pragma (bounded, control characters removed).
    pub fn set_pragma_url(&self, raw: &str) {
        if self.url_parent.is_some() {
            return;
        }
        let url: String = raw.chars().filter(|c| !c.is_control()).take(512).collect();
        if !url.is_empty() {
            let _ = self.pragma.set(Arc::from(url));
        }
    }

    #[inline]
    pub fn set_default_url(&self, default_url: &str) {
        if !default_url.is_empty() && self.url.get().is_none() && self.url_parent.is_none() {
            let _ = self.url.set(Arc::from(default_url));
        }
    }

    #[inline]
    pub fn resolved_url(&self) -> Option<&str> {
        if let Some(u) = self.pragma.get().or_else(|| self.url.get()) {
            return Some(u.as_ref());
        }
        self.url_parent.as_deref().and_then(Self::resolved_url)
    }

    /// Computes 1-based `(line, utf16_column)` for a UTF-8 byte offset in `self.text`,
    /// recognizing all ECMAScript `LineTerminator`s (`\n`, `\r`, `\r\n`, `U+2028`, `U+2029`)
    /// and lazily resolving parent template-interpolation offsets only when queried.
    pub fn line_col(&self, byte_pos: u32) -> (u32, u32) {
        let text = &*self.text;
        let mut pos = if byte_pos == NO_POS {
            0
        } else {
            (byte_pos as usize).min(text.len())
        };
        while pos > 0 && !text.is_char_boundary(pos) {
            pos -= 1;
        }
        let table = self.line_table.get_or_init(|| {
            let bytes = text.as_bytes();
            let mut starts = Vec::with_capacity(64);
            starts.push(0u32);
            let mut utf16_ckpts = Vec::new();
            let mut all_ascii = true;
            let mut line_non_ascii = false;
            let mut line_utf16 = 0u32;
            let mut last_ckpt = 0usize;
            for (idx, ch) in text.char_indices() {
                if ch == '\r' && bytes.get(idx + 1) == Some(&b'\n') {
                    continue;
                }
                if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    let next = idx + ch.len_utf8();
                    starts.push(next as u32);
                    line_non_ascii = false;
                    line_utf16 = 0;
                    last_ckpt = next;
                    continue;
                }
                if !ch.is_ascii() {
                    all_ascii = false;
                    line_non_ascii = true;
                }
                line_utf16 += ch.len_utf16() as u32;
                let after = idx + ch.len_utf8();
                if line_non_ascii && after - last_ckpt >= 4096 {
                    utf16_ckpts.push((after as u32, line_utf16));
                    last_ckpt = after;
                }
            }
            LineTable {
                all_ascii,
                starts: starts.into_boxed_slice(),
                utf16_ckpts: utf16_ckpts.into_boxed_slice(),
            }
        });
        let line_idx = table
            .starts
            .partition_point(|&s| (s as usize) <= pos)
            .saturating_sub(1);
        let line_start = table.starts[line_idx] as usize;
        let raw_col = if table.all_ascii {
            (pos - line_start) as u32 + 1
        } else {
            let ckpt_idx = table
                .utf16_ckpts
                .partition_point(|&(b, _)| (b as usize) <= pos);
            let (scan_from, base_utf16) = ckpt_idx
                .checked_sub(1)
                .map(|i| table.utf16_ckpts[i])
                .filter(|&(b, _)| (b as usize) >= line_start)
                .map_or((line_start, 0u32), |(b, u)| (b as usize, u));
            let tail = &text[scan_from..pos];
            let tail_utf16 = if tail.is_ascii() {
                tail.len() as u32
            } else {
                crate::value::JsString::utf16_len_str(tail) as u32
            };
            base_utf16 + tail_utf16 + 1
        };
        let (line_offset, col_offset) = *self.resolved_base.get_or_init(|| {
            if let Some(parent) = &self.url_parent {
                let (pl, pc) = parent.line_col(self.parent_byte_offset);
                (pl.saturating_sub(1), pc.saturating_sub(1))
            } else {
                (0, 0)
            }
        });
        let line = (line_idx as u32 + 1).saturating_add(line_offset);
        let col = if line_idx == 0 {
            raw_col.saturating_add(col_offset)
        } else {
            raw_col
        };
        (line, col)
    }
}

impl std::fmt::Debug for ScriptOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScriptOrigin({:?})", self.resolved_url())
    }
}

/// Functions share the original source, even across nested declarations.
/// Keeping spans avoids copying whole subtrees of source for every closure.
#[derive(Clone)]
pub struct FunctionSource {
    pub origin: Arc<ScriptOrigin>,
    /// Conservative lexical test performed once at parse time.
    pub needs_arguments: bool,
    pub needs_target: bool,
    pub may_eval: bool,
    pub params_start: u32,
    pub start: u32,
    pub end: u32,
}
impl FunctionSource {
    pub fn as_str(&self) -> &str {
        &self.origin.text[self.start as usize..self.end as usize]
    }
}
impl std::fmt::Debug for FunctionSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassConstructor {
    Base,
    Derived,
}
#[derive(Debug, Clone)]
pub struct CallHoistPlan {
    pub(crate) disjoint_params: bool,
    pub lexicals: Vec<crate::value::JsString>,
    pub vars: Vec<crate::value::JsString>,
    pub funcs: Vec<(crate::value::JsString, Arc<FunctionAst>)>,
}

#[derive(Debug, Clone)]
pub struct FunctionAst {
    pub constructor: Option<ClassConstructor>,
    pub implicit: bool,
    pub strict: bool,
    pub source: Option<FunctionSource>,
    pub name: Option<String>,
    pub params: Vec<ParamSpec>,
    pub body: Vec<JsStmt>,
    pub is_arrow: bool,
    pub is_method: bool,
    pub is_async: bool,
    pub is_generator: bool,
    /// Precomputed parse-time flag: `true` if `body` contains any var/let/const/function/class
    /// declaration that requires hoisting or lexical pre-declaration on call entry.
    pub has_declarations: bool,
    /// Precomputed parse-time flag: `true` if every parameter is a plain `Ident` without
    /// default values or rest syntax (enables zero-overhead parameter binding).
    pub simple_params: bool,
    /// Parsed pure numeric expression body for allocation-free helper calls.
    pub fast_num: Option<crate::fastnum::NumCode>,
    pub(crate) quick: crate::vm::quick::Site,
    /// Cached declaration-instantiation plan for ES6 `let`/`const`/`class`/`var`/function bodies.
    pub hoist_plan: std::sync::OnceLock<Option<CallHoistPlan>>,
    /// Cached lowered coroutine bytecode for `async` and generator functions.
    pub(crate) coroutine_code:
        std::sync::OnceLock<Result<crate::vm::coroutine::CompiledCoroutine, ()>>,
    /// Cached v2 register bytecode (plan §2.3): `Err` holds the rejection
    /// reason byte. Compiled only when the engine runs with v2 enabled.
    pub(crate) v2:
        std::sync::OnceLock<Result<std::sync::Arc<crate::v2::bytecode::V2Function>, u8>>,
    /// Cached numeric-function plan (OP_CALL/OP_RET VM) and warmup counter.
    pub(crate) numeric_fn: crate::vm::numeric_fn::Site,
}

impl FunctionAst {
    pub(crate) fn compute_simple_params(params: &[ParamSpec]) -> bool {
        let mut names: Vec<&str> = Vec::with_capacity(params.len());
        for p in params {
            if p.is_rest || p.default.is_some() {
                return false;
            }
            let BindingPattern::Ident(name) = &p.pattern else {
                return false;
            };
            // Duplicate sloppy-mode parameters map to the last occurrence;
            // let the general binder handle that uncommon case.
            if names.contains(&name.as_str()) {
                return false;
            }
            names.push(name.as_str());
        }
        true
    }

    /// Iterative check whether any statement in `body` requires declaration hoisting or
    /// lexical pre-declaration at function-body entry.
    pub(crate) fn compute_has_declarations(body: &[JsStmt]) -> bool {
        let mut stack: Vec<&JsStmt> = Vec::new();
        for st in body {
            match st {
                JsStmt::VarDecl { .. } | JsStmt::FuncDecl(_) | JsStmt::ClassDecl(_) => {
                    return true;
                }
                JsStmt::Block(_)
                | JsStmt::Labeled(_, _)
                | JsStmt::With(_)
                | JsStmt::If(_)
                | JsStmt::While(_)
                | JsStmt::DoWhile(_)
                | JsStmt::For(_)
                | JsStmt::ForInOf(_)
                | JsStmt::Switch(_)
                | JsStmt::Try(_) => stack.push(st),
                _ => {}
            }
        }
        while let Some(st) = stack.pop() {
            match st {
                JsStmt::VarDecl {
                    kind: VarKind::Var, ..
                }
                | JsStmt::FuncDecl(_) => return true,
                JsStmt::Block(list) => stack.extend(list.iter()),
                JsStmt::Labeled(_, inner) => stack.push(inner),
                JsStmt::With(w) => stack.push(&w.1),
                JsStmt::While(w) => stack.push(&w.body),
                JsStmt::DoWhile(d) => stack.push(&d.body),
                JsStmt::If(if_stmt) => {
                    stack.push(&if_stmt.then_branch);
                    if let Some(eb) = &if_stmt.else_branch {
                        stack.push(eb);
                    }
                }
                JsStmt::For(f) => {
                    if let Some(i) = &f.init {
                        stack.push(i);
                    }
                    stack.push(&f.body);
                }
                JsStmt::ForInOf(f) => {
                    if f.var_kind == Some(VarKind::Var) {
                        return true;
                    }
                    stack.push(&f.body);
                }
                JsStmt::Switch(sw) => {
                    for (_, stmts) in &sw.cases {
                        stack.extend(stmts.iter());
                    }
                }
                JsStmt::Try(tr) => {
                    stack.extend(tr.try_block.iter());
                    if let Some(cb) = &tr.catch_block {
                        stack.extend(cb.iter());
                    }
                    if let Some(fb) = &tr.finally_block {
                        stack.extend(fb.iter());
                    }
                }
                _ => {}
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Getter,
    Setter,
}

#[derive(Debug, Clone)]
pub enum PropDef {
    Prototype(JsExpr),
    KeyVal {
        key: PropKey,
        val: JsExpr,
        kind: MethodKind,
    },
    Spread(JsExpr),
}

#[derive(Debug, Clone)]
pub enum PropKey {
    Static(String),
    Computed(JsExpr),
}

#[derive(Debug, Clone)]
pub enum ArrayElem {
    Single(JsExpr),
    Spread(JsExpr),
    Hole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsUnaryOp {
    Plus,
    Minus,
    Not,
    BitNot,
    Typeof,
    Void,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Instanceof,
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsAssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    And,
    Or,
    Nullish,
}

impl JsAssignOp {
    pub(crate) fn arithmetic(self) -> Option<JsBinOp> {
        Some(match self {
            JsAssignOp::Add => JsBinOp::Add,
            JsAssignOp::Sub => JsBinOp::Sub,
            JsAssignOp::Mul => JsBinOp::Mul,
            JsAssignOp::Div => JsBinOp::Div,
            JsAssignOp::Rem => JsBinOp::Rem,
            JsAssignOp::Pow => JsBinOp::Pow,
            JsAssignOp::BitAnd => JsBinOp::BitAnd,
            JsAssignOp::BitOr => JsBinOp::BitOr,
            JsAssignOp::BitXor => JsBinOp::BitXor,
            JsAssignOp::Shl => JsBinOp::Shl,
            JsAssignOp::Shr => JsBinOp::Shr,
            JsAssignOp::UShr => JsBinOp::UShr,
            _ => return None,
        })
    }
}

// Class bodies and tagged templates occur rarely. Keep their variable
// data out of the enum: every identifier, operand and argument otherwise
// reserves space for the largest declaration in the grammar.
#[derive(Debug, Clone)]
pub struct ClassExpr {
    pub decorators: Vec<Decorator>,
    /// Coroutine temporary holding this evaluation's lexical environment.
    pub(crate) suspended_scope: Option<String>,
    pub source: Option<FunctionSource>,
    pub name: Option<String>,
    pub super_class: Option<Box<JsExpr>>,
    pub constructor: Option<Arc<FunctionAst>>,
    pub elements: Vec<ClassElement>,
    pub private_names: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TemplateParts {
    pub cooked: Vec<Option<crate::value::JsString>>,
    pub raw: Vec<String>,
}

/// Compact identifier reference carrying its UTF-8 byte offset (`pos`) in 24 bytes
/// (identical inline footprint to `String`, preserving `size_of::<JsExpr>() <= 32`).
pub struct IdentExpr {
    pub name: Box<str>,
    pub pos: u32,
    // A hint into the innermost binding vector, never a captured value.
    // Readers validate the current slot and key before consuming it.
    pub(crate) slot: AtomicU32,
}

impl Clone for IdentExpr {
    fn clone(&self) -> Self {
        Self::new(self.name.clone(), self.pos)
    }
}

impl IdentExpr {
    #[inline]
    pub fn new(name: impl Into<Box<str>>, pos: u32) -> Self {
        Self {
            name: name.into(),
            pos,
            slot: AtomicU32::new(u32::MAX),
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

impl std::ops::Deref for IdentExpr {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        &self.name
    }
}

impl AsRef<str> for IdentExpr {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.name
    }
}

impl std::borrow::Borrow<str> for IdentExpr {
    #[inline]
    fn borrow(&self) -> &str {
        &self.name
    }
}

impl PartialEq for IdentExpr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl Eq for IdentExpr {}

impl PartialEq<str> for IdentExpr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        &*self.name == other
    }
}

impl PartialEq<&str> for IdentExpr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        &*self.name == *other
    }
}

impl PartialEq<String> for IdentExpr {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        &*self.name == other.as_str()
    }
}

impl PartialEq<IdentExpr> for str {
    #[inline]
    fn eq(&self, other: &IdentExpr) -> bool {
        self == &*other.name
    }
}

impl PartialEq<IdentExpr> for &str {
    #[inline]
    fn eq(&self, other: &IdentExpr) -> bool {
        *self == &*other.name
    }
}

impl From<String> for IdentExpr {
    #[inline]
    fn from(s: String) -> Self {
        Self::new(s, NO_POS)
    }
}

impl From<&str> for IdentExpr {
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s, NO_POS)
    }
}

impl std::fmt::Display for IdentExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

impl std::fmt::Debug for IdentExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}@{}", self.name, self.pos)
    }
}

#[derive(Debug, Clone)]
pub struct MemberExpr {
    pub object: JsExpr,
    pub prop: String,
    pub optional: bool,
    pub pos: u32,
    pub ic: MemberIc,
}

#[derive(Debug, Clone)]
pub struct CallExpr {
    pub callee: JsExpr,
    pub args: Box<[ArrayElem]>,
    pub optional: bool,
    pub pos: u32,
}

#[derive(Debug, Clone)]
pub struct NewExpr {
    pub callee: JsExpr,
    pub args: Box<[ArrayElem]>,
    pub pos: u32,
}

#[derive(Debug, Clone)]
pub struct TemplateExpr {
    pub parts: Box<[crate::value::JsString]>,
    pub exprs: Box<[JsExpr]>,
}

#[derive(Debug, Clone)]
pub struct TaggedTemplateExpr {
    pub tag: JsExpr,
    pub parts: Arc<TemplateParts>,
    pub exprs: Box<[JsExpr]>,
    pub pos: u32,
}

#[derive(Debug, Clone)]
pub enum JsExpr {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(crate::value::BigInt),
    Str(crate::value::JsString),
    Regex(Arc<crate::regexp::Pattern>),
    This,
    NewTarget,
    Super,
    PrivateIn(Box<(String, JsExpr)>),
    Ident(IdentExpr),
    Template(Box<TemplateExpr>),
    TaggedTemplate(Box<TaggedTemplateExpr>),
    Array(Vec<ArrayElem>),
    Object(Vec<PropDef>),
    Function(Arc<FunctionAst>),
    Class(Box<ClassExpr>),
    Member(Box<MemberExpr>),
    Index {
        object: Box<JsExpr>,
        index: Box<JsExpr>,
        optional: bool,
        pos: u32,
    },
    Call(Box<CallExpr>),
    New(Box<NewExpr>),
    Unary(JsUnaryOp, Box<JsExpr>),
    Delete(Box<JsExpr>),
    OptionalChain(Box<JsExpr>),
    Await(Box<JsExpr>),
    Yield(Box<JsExpr>, bool),
    Update {
        target: Box<JsExpr>,
        delta: f64,
        prefix: bool,
    },
    Binary(JsBinOp, Box<JsExpr>, Box<JsExpr>),
    Ternary(Box<JsExpr>, Box<JsExpr>, Box<JsExpr>),
    Assign {
        op: JsAssignOp,
        infer_name: bool,
        pos: u32,
        target: Box<JsExpr>,
        value: Box<JsExpr>,
    },
    DestructureAssign {
        pattern: Box<BindingPattern>,
        value: Box<JsExpr>,
    },
    Sequence(Vec<JsExpr>),
}

const _: () = assert!(std::mem::size_of::<JsExpr>() <= 32);

// Boxed payloads for larger `JsStmt` variants so every statement slot in a
// `Vec<JsStmt>` stays compact instead of reserving space for `For`/`ForInOf`.
#[derive(Debug, Clone)]
pub struct ClassDeclStmt {
    pub name: String,
    pub expr: JsExpr,
}

#[derive(Debug, Clone)]
pub struct IfStmt {
    pub cond: JsExpr,
    pub then_branch: JsStmt,
    pub else_branch: Option<JsStmt>,
}

#[derive(Debug, Clone)]
pub struct WhileStmt {
    pub label: Option<String>,
    pub cond: JsExpr,
    pub body: JsStmt,
    pub hot: LoopHot,
}

#[derive(Debug, Clone)]
pub struct DoWhileStmt {
    pub label: Option<String>,
    pub body: JsStmt,
    pub cond: JsExpr,
}

#[derive(Debug, Clone)]
pub struct ForStmt {
    pub label: Option<String>,
    pub init: Option<JsStmt>,
    pub cond: Option<JsExpr>,
    pub step: Option<JsExpr>,
    pub body: JsStmt,
    pub ic: LoopIc,
}

#[derive(Debug, Clone)]
pub struct ForInOfStmt {
    pub label: Option<String>,
    pub is_of: bool,
    pub is_await: bool,
    pub var_kind: Option<VarKind>,
    pub pattern: BindingPattern,
    pub iterable: JsExpr,
    pub body: JsStmt,
    pub ic: LoopIc,
}

#[derive(Debug, Clone)]
pub struct SwitchStmt {
    pub discriminant: JsExpr,
    pub cases: Vec<(Option<JsExpr>, Vec<JsStmt>)>,
}

#[derive(Debug, Clone)]
pub struct TryStmt {
    pub try_block: Vec<JsStmt>,
    pub catch_param: Option<Box<BindingPattern>>,
    pub catch_block: Option<Vec<JsStmt>>,
    pub finally_block: Option<Vec<JsStmt>>,
}

#[derive(Debug, Clone)]
pub enum JsStmt {
    Empty,
    Strict,
    With(Box<(JsExpr, JsStmt)>),
    Block(Vec<JsStmt>),
    Labeled(String, Box<JsStmt>),
    VarDecl {
        kind: VarKind,
        decls: Vec<(BindingPattern, Option<JsExpr>)>,
    },
    FuncDecl(Arc<FunctionAst>),
    ClassDecl(Box<ClassDeclStmt>),
    Expr(JsExpr),
    If(Box<IfStmt>),
    While(Box<WhileStmt>),
    DoWhile(Box<DoWhileStmt>),
    For(Box<ForStmt>),
    ForInOf(Box<ForInOfStmt>),
    Switch(Box<SwitchStmt>),
    Return(Option<JsExpr>),
    Break(Option<String>),
    Continue(Option<String>),
    Throw(JsExpr),
    Try(Box<TryStmt>),
}

const _: () = assert!(std::mem::size_of::<JsStmt>() <= 40);

/// Conservative lexical check: whether evaluating these loop parts can create
/// a closure (or a direct eval) that observes per-iteration `let` bindings.
/// When false, a loop can safely reuse one lexical environment across
/// iterations because fresh-binding identity is unobservable.
pub(crate) fn for_parts_may_capture<'a>(
    cond: Option<&'a JsExpr>,
    step: Option<&'a JsExpr>,
    body: &'a JsStmt,
) -> bool {
    enum Work<'a> {
        Stmt(&'a JsStmt),
        Expr(&'a JsExpr),
        Pat(&'a BindingPattern),
    }
    let mut work = Vec::new();
    work.push(Work::Stmt(body));
    if let Some(c) = cond {
        work.push(Work::Expr(c));
    }
    if let Some(s) = step {
        work.push(Work::Expr(s));
    }
    let push_prop_key = |key: &'a PropKey, work: &mut Vec<Work<'a>>| {
        if let PropKey::Computed(e) = key {
            work.push(Work::Expr(e));
        }
    };
    while let Some(item) = work.pop() {
        match item {
            Work::Stmt(st) => match st {
                JsStmt::With(_) | JsStmt::FuncDecl(_) | JsStmt::ClassDecl(_) => return true,
                JsStmt::Empty | JsStmt::Strict | JsStmt::Break(_) | JsStmt::Continue(_) => {}
                JsStmt::Block(list) => {
                    for st in list {
                        work.push(Work::Stmt(st));
                    }
                }
                JsStmt::Labeled(_, inner) => work.push(Work::Stmt(inner)),
                JsStmt::VarDecl { decls, .. } => {
                    for (pat, init) in decls {
                        work.push(Work::Pat(pat));
                        if let Some(e) = init {
                            work.push(Work::Expr(e));
                        }
                    }
                }
                JsStmt::Expr(e) | JsStmt::Throw(e) => work.push(Work::Expr(e)),
                JsStmt::Return(e) => {
                    if let Some(e) = e {
                        work.push(Work::Expr(e));
                    }
                }
                JsStmt::If(if_stmt) => {
                    work.push(Work::Expr(&if_stmt.cond));
                    work.push(Work::Stmt(&if_stmt.then_branch));
                    if let Some(e) = &if_stmt.else_branch {
                        work.push(Work::Stmt(e));
                    }
                }
                JsStmt::While(w) => {
                    work.push(Work::Expr(&w.cond));
                    work.push(Work::Stmt(&w.body));
                }
                JsStmt::DoWhile(d) => {
                    work.push(Work::Expr(&d.cond));
                    work.push(Work::Stmt(&d.body));
                }
                JsStmt::For(f) => {
                    if let Some(i) = &f.init {
                        work.push(Work::Stmt(i));
                    }
                    if let Some(c) = &f.cond {
                        work.push(Work::Expr(c));
                    }
                    if let Some(s) = &f.step {
                        work.push(Work::Expr(s));
                    }
                    work.push(Work::Stmt(&f.body));
                }
                JsStmt::ForInOf(f) => {
                    work.push(Work::Pat(&f.pattern));
                    work.push(Work::Expr(&f.iterable));
                    work.push(Work::Stmt(&f.body));
                }
                JsStmt::Switch(sw) => {
                    work.push(Work::Expr(&sw.discriminant));
                    for (test, list) in &sw.cases {
                        if let Some(t) = test {
                            work.push(Work::Expr(t));
                        }
                        for st in list {
                            work.push(Work::Stmt(st));
                        }
                    }
                }
                JsStmt::Try(tr) => {
                    for st in &tr.try_block {
                        work.push(Work::Stmt(st));
                    }
                    if let Some(p) = &tr.catch_param {
                        work.push(Work::Pat(p));
                    }
                    if let Some(list) = &tr.catch_block {
                        for st in list {
                            work.push(Work::Stmt(st));
                        }
                    }
                    if let Some(list) = &tr.finally_block {
                        for st in list {
                            work.push(Work::Stmt(st));
                        }
                    }
                }
            },
            Work::Expr(e) => match e {
                JsExpr::Function(_) | JsExpr::Class(_) => return true,
                JsExpr::Call(call) => {
                    if matches!(call.callee, JsExpr::Ident(ref n) if n == "eval") {
                        return true;
                    }
                    work.push(Work::Expr(&call.callee));
                    for a in &call.args {
                        match a {
                            ArrayElem::Single(x) | ArrayElem::Spread(x) => work.push(Work::Expr(x)),
                            ArrayElem::Hole => {}
                        }
                    }
                }
                JsExpr::TaggedTemplate(tt) => {
                    if matches!(tt.tag, JsExpr::Ident(ref n) if n == "eval") {
                        return true;
                    }
                    work.push(Work::Expr(&tt.tag));
                    for x in &tt.exprs {
                        work.push(Work::Expr(x));
                    }
                }
                JsExpr::Undefined
                | JsExpr::Null
                | JsExpr::Bool(_)
                | JsExpr::Number(_)
                | JsExpr::BigInt(_)
                | JsExpr::Str(_)
                | JsExpr::Regex(_)
                | JsExpr::This
                | JsExpr::NewTarget
                | JsExpr::Super
                | JsExpr::Ident(_) => {}
                JsExpr::PrivateIn(p) => work.push(Work::Expr(&p.1)),
                JsExpr::Unary(_, inner)
                | JsExpr::Delete(inner)
                | JsExpr::OptionalChain(inner)
                | JsExpr::Await(inner)
                | JsExpr::Yield(inner, _)
                | JsExpr::Update { target: inner, .. } => work.push(Work::Expr(inner)),
                JsExpr::Template(tpl) => {
                    for x in &tpl.exprs {
                        work.push(Work::Expr(x));
                    }
                }
                JsExpr::Array(elems) => {
                    for a in elems {
                        match a {
                            ArrayElem::Single(x) | ArrayElem::Spread(x) => work.push(Work::Expr(x)),
                            ArrayElem::Hole => {}
                        }
                    }
                }
                JsExpr::Object(props) => {
                    for p in props {
                        match p {
                            PropDef::Prototype(e) | PropDef::Spread(e) => work.push(Work::Expr(e)),
                            PropDef::KeyVal { key, val, .. } => {
                                push_prop_key(key, &mut work);
                                work.push(Work::Expr(val));
                            }
                        }
                    }
                }
                JsExpr::Member(m) => work.push(Work::Expr(&m.object)),
                JsExpr::Index { object, index, .. } => {
                    work.push(Work::Expr(object));
                    work.push(Work::Expr(index));
                }
                JsExpr::New(n) => {
                    work.push(Work::Expr(&n.callee));
                    for a in &n.args {
                        match a {
                            ArrayElem::Single(x) | ArrayElem::Spread(x) => work.push(Work::Expr(x)),
                            ArrayElem::Hole => {}
                        }
                    }
                }
                JsExpr::Binary(_, l, r) => {
                    work.push(Work::Expr(l));
                    work.push(Work::Expr(r));
                }
                JsExpr::Ternary(c, t, f) => {
                    work.push(Work::Expr(c));
                    work.push(Work::Expr(t));
                    work.push(Work::Expr(f));
                }
                JsExpr::Assign { target, value, .. } => {
                    work.push(Work::Expr(target));
                    work.push(Work::Expr(value));
                }
                JsExpr::DestructureAssign { pattern, value } => {
                    work.push(Work::Pat(pattern));
                    work.push(Work::Expr(value));
                }
                JsExpr::Sequence(list) => {
                    for x in list {
                        work.push(Work::Expr(x));
                    }
                }
            },
            Work::Pat(p) => match p {
                BindingPattern::Ident(_) => {}
                BindingPattern::Target(e) => work.push(Work::Expr(e)),
                BindingPattern::Array(elems, rest) => {
                    for item in elems {
                        if let Some((pat, def)) = item {
                            work.push(Work::Pat(pat));
                            if let Some(e) = def {
                                work.push(Work::Expr(e));
                            }
                        }
                    }
                    if let Some(r) = rest {
                        work.push(Work::Pat(r));
                    }
                }
                BindingPattern::Object(fields, rest) => {
                    for (key, pat, def) in fields {
                        push_prop_key(key, &mut work);
                        work.push(Work::Pat(pat));
                        if let Some(e) = def {
                            work.push(Work::Expr(e));
                        }
                    }
                    if let Some(r) = rest {
                        work.push(Work::Pat(r));
                    }
                }
            },
        }
    }
    false
}

// --- Cold (runtime-independent) AST clone -----------------------------------
//
// `#[derive(Clone)]` on the AST is a *runtime* clone: it resets embedded
// per-site caches (`MemberIc`, `LoopIc`/`LoopHot`, `IdentExpr::slot`,
// quick/v2/numeric sites), but keeps `Arc<FunctionAst>` pointers shared. A
// shared processed-resource cache hands the same source to several runtimes,
// so it must not let two runtimes write through one AST's caches: numeric
// loop templates embed `ObjId`/`EnvId`/shape indices valid only in the
// capturing runtime. These helpers deep-copy function bodies as well and
// start every cache cold.

pub(crate) trait ColdClone: Sized {
    fn cold_clone(&self) -> Self;
}

impl<T: ColdClone> ColdClone for Vec<T> {
    fn cold_clone(&self) -> Self {
        self.iter().map(ColdClone::cold_clone).collect()
    }
}

impl<T: ColdClone> ColdClone for Box<T> {
    fn cold_clone(&self) -> Self {
        Box::new((**self).cold_clone())
    }
}

impl<T: ColdClone> ColdClone for Box<[T]> {
    fn cold_clone(&self) -> Self {
        self.iter()
            .map(ColdClone::cold_clone)
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }
}

impl<T: ColdClone> ColdClone for Option<T> {
    fn cold_clone(&self) -> Self {
        self.as_ref().map(ColdClone::cold_clone)
    }
}

impl ColdClone for Arc<FunctionAst> {
    fn cold_clone(&self) -> Self {
        Arc::new(func_cold_clone(self))
    }
}

impl ColdClone for FunctionSource {
    fn cold_clone(&self) -> Self {
        FunctionSource {
            // Source text and coordinates never hold runtime state. A fresh
            // cache-free origin keeps `profile`/lazy URL and line caches from
            // being pinned to the first runtime that evaluated the script.
            origin: self.origin.cold_clone_origin(),
            needs_arguments: self.needs_arguments,
            needs_target: self.needs_target,
            may_eval: self.may_eval,
            params_start: self.params_start,
            start: self.start,
            end: self.end,
        }
    }
}

impl ColdClone for ParamSpec {
    fn cold_clone(&self) -> Self {
        ParamSpec {
            pattern: self.pattern.cold_clone(),
            default: self.default.cold_clone(),
            is_rest: self.is_rest,
        }
    }
}

impl ColdClone for BindingPattern {
    fn cold_clone(&self) -> Self {
        match self {
            BindingPattern::Ident(name) => BindingPattern::Ident(name.clone()),
            BindingPattern::Target(expr) => BindingPattern::Target(expr.cold_clone()),
            BindingPattern::Array(items, rest) => BindingPattern::Array(
                items
                    .iter()
                    .map(|slot| {
                        slot.as_ref().map(|(pattern, default)| {
                            (pattern.cold_clone(), default.cold_clone())
                        })
                    })
                    .collect(),
                rest.cold_clone(),
            ),
            BindingPattern::Object(fields, rest) => BindingPattern::Object(
                fields
                    .iter()
                    .map(|(key, pattern, default)| {
                        (key.cold_clone(), pattern.cold_clone(), default.cold_clone())
                    })
                    .collect(),
                rest.cold_clone(),
            ),
        }
    }
}

impl ColdClone for PropKey {
    fn cold_clone(&self) -> Self {
        match self {
            PropKey::Static(name) => PropKey::Static(name.clone()),
            PropKey::Computed(expr) => PropKey::Computed(expr.cold_clone()),
        }
    }
}

impl ColdClone for ArrayElem {
    fn cold_clone(&self) -> Self {
        match self {
            ArrayElem::Single(expr) => ArrayElem::Single(expr.cold_clone()),
            ArrayElem::Spread(expr) => ArrayElem::Spread(expr.cold_clone()),
            ArrayElem::Hole => ArrayElem::Hole,
        }
    }
}

impl ColdClone for PropDef {
    fn cold_clone(&self) -> Self {
        match self {
            PropDef::Prototype(expr) => PropDef::Prototype(expr.cold_clone()),
            PropDef::KeyVal { key, val, kind } => PropDef::KeyVal {
                key: key.cold_clone(),
                val: val.cold_clone(),
                kind: *kind,
            },
            PropDef::Spread(expr) => PropDef::Spread(expr.cold_clone()),
        }
    }
}

impl ColdClone for Decorator {
    fn cold_clone(&self) -> Self {
        Decorator {
            expr: self.expr.cold_clone(),
            receiver: self.receiver.cold_clone(),
        }
    }
}

impl ColdClone for ClassKey {
    fn cold_clone(&self) -> Self {
        match self {
            ClassKey::Public(name) => ClassKey::Public(name.clone()),
            ClassKey::Computed(expr) => ClassKey::Computed(expr.cold_clone()),
            ClassKey::Private(name) => ClassKey::Private(name.clone()),
        }
    }
}

impl ColdClone for ClassElement {
    fn cold_clone(&self) -> Self {
        match self {
            ClassElement::Field {
                decorators,
                key,
                init,
                is_static,
                auto,
            } => ClassElement::Field {
                decorators: decorators.cold_clone(),
                key: key.cold_clone(),
                init: init.cold_clone(),
                is_static: *is_static,
                auto: *auto,
            },
            ClassElement::Method {
                decorators,
                key,
                func,
                is_static,
                kind,
            } => ClassElement::Method {
                decorators: decorators.cold_clone(),
                key: key.cold_clone(),
                func: func.cold_clone(),
                is_static: *is_static,
                kind: *kind,
            },
            ClassElement::StaticBlock(body) => ClassElement::StaticBlock(body.cold_clone()),
        }
    }
}

impl ColdClone for ClassExpr {
    fn cold_clone(&self) -> Self {
        ClassExpr {
            decorators: self.decorators.cold_clone(),
            suspended_scope: None,
            source: self.source.cold_clone(),
            name: self.name.clone(),
            super_class: self.super_class.cold_clone(),
            constructor: self.constructor.cold_clone(),
            elements: self.elements.cold_clone(),
            private_names: self.private_names.clone(),
        }
    }
}

impl ColdClone for MemberExpr {
    fn cold_clone(&self) -> Self {
        MemberExpr {
            object: self.object.cold_clone(),
            prop: self.prop.clone(),
            optional: self.optional,
            pos: self.pos,
            ic: MemberIc::new(),
        }
    }
}

impl ColdClone for CallExpr {
    fn cold_clone(&self) -> Self {
        CallExpr {
            callee: self.callee.cold_clone(),
            args: self.args.cold_clone(),
            optional: self.optional,
            pos: self.pos,
        }
    }
}

impl ColdClone for NewExpr {
    fn cold_clone(&self) -> Self {
        NewExpr {
            callee: self.callee.cold_clone(),
            args: self.args.cold_clone(),
            pos: self.pos,
        }
    }
}

impl ColdClone for TemplateExpr {
    fn cold_clone(&self) -> Self {
        TemplateExpr {
            parts: self.parts.clone(),
            exprs: self.exprs.cold_clone(),
        }
    }
}

impl ColdClone for TaggedTemplateExpr {
    fn cold_clone(&self) -> Self {
        TaggedTemplateExpr {
            tag: self.tag.cold_clone(),
            parts: Arc::clone(&self.parts),
            exprs: self.exprs.cold_clone(),
            pos: self.pos,
        }
    }
}

impl ColdClone for JsExpr {
    fn cold_clone(&self) -> Self {
        match self {
            JsExpr::Undefined => JsExpr::Undefined,
            JsExpr::Null => JsExpr::Null,
            JsExpr::Bool(value) => JsExpr::Bool(*value),
            JsExpr::Number(value) => JsExpr::Number(*value),
            JsExpr::BigInt(value) => JsExpr::BigInt(value.clone()),
            JsExpr::Str(value) => JsExpr::Str(value.clone()),
            JsExpr::Regex(pattern) => JsExpr::Regex(Arc::clone(pattern)),
            JsExpr::This => JsExpr::This,
            JsExpr::NewTarget => JsExpr::NewTarget,
            JsExpr::Super => JsExpr::Super,
            JsExpr::PrivateIn(pair) => {
                JsExpr::PrivateIn(Box::new((pair.0.clone(), pair.1.cold_clone())))
            }
            JsExpr::Ident(ident) => JsExpr::Ident(IdentExpr::new(ident.name.clone(), ident.pos)),
            JsExpr::Template(template) => JsExpr::Template(template.cold_clone()),
            JsExpr::TaggedTemplate(template) => JsExpr::TaggedTemplate(template.cold_clone()),
            JsExpr::Array(elements) => JsExpr::Array(elements.cold_clone()),
            JsExpr::Object(props) => JsExpr::Object(props.cold_clone()),
            JsExpr::Function(func) => JsExpr::Function(func.cold_clone()),
            JsExpr::Class(class) => JsExpr::Class(class.cold_clone()),
            JsExpr::Member(member) => JsExpr::Member(member.cold_clone()),
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => JsExpr::Index {
                object: object.cold_clone(),
                index: index.cold_clone(),
                optional: *optional,
                pos: *pos,
            },
            JsExpr::Call(call) => JsExpr::Call(call.cold_clone()),
            JsExpr::New(new_expr) => JsExpr::New(new_expr.cold_clone()),
            JsExpr::Unary(op, inner) => JsExpr::Unary(*op, inner.cold_clone()),
            JsExpr::Delete(inner) => JsExpr::Delete(inner.cold_clone()),
            JsExpr::OptionalChain(inner) => JsExpr::OptionalChain(inner.cold_clone()),
            JsExpr::Await(inner) => JsExpr::Await(inner.cold_clone()),
            JsExpr::Yield(inner, delegate) => JsExpr::Yield(inner.cold_clone(), *delegate),
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => JsExpr::Update {
                target: target.cold_clone(),
                delta: *delta,
                prefix: *prefix,
            },
            JsExpr::Binary(op, left, right) => {
                JsExpr::Binary(*op, left.cold_clone(), right.cold_clone())
            }
            JsExpr::Ternary(cond, then_expr, else_expr) => JsExpr::Ternary(
                cond.cold_clone(),
                then_expr.cold_clone(),
                else_expr.cold_clone(),
            ),
            JsExpr::Assign {
                op,
                infer_name,
                pos,
                target,
                value,
            } => JsExpr::Assign {
                op: *op,
                infer_name: *infer_name,
                pos: *pos,
                target: target.cold_clone(),
                value: value.cold_clone(),
            },
            JsExpr::DestructureAssign { pattern, value } => JsExpr::DestructureAssign {
                pattern: pattern.cold_clone(),
                value: value.cold_clone(),
            },
            JsExpr::Sequence(list) => JsExpr::Sequence(list.cold_clone()),
        }
    }
}

impl ColdClone for JsStmt {
    fn cold_clone(&self) -> Self {
        match self {
            JsStmt::Empty => JsStmt::Empty,
            JsStmt::Strict => JsStmt::Strict,
            JsStmt::With(pair) => {
                JsStmt::With(Box::new((pair.0.cold_clone(), pair.1.cold_clone())))
            }
            JsStmt::Block(list) => JsStmt::Block(list.cold_clone()),
            JsStmt::Labeled(label, inner) => {
                JsStmt::Labeled(label.clone(), Box::new((**inner).cold_clone()))
            }
            JsStmt::VarDecl { kind, decls } => JsStmt::VarDecl {
                kind: *kind,
                decls: decls
                    .iter()
                    .map(|(pattern, init)| (pattern.cold_clone(), init.cold_clone()))
                    .collect(),
            },
            JsStmt::FuncDecl(func) => JsStmt::FuncDecl(func.cold_clone()),
            JsStmt::ClassDecl(class) => JsStmt::ClassDecl(Box::new(ClassDeclStmt {
                name: class.name.clone(),
                expr: class.expr.cold_clone(),
            })),
            JsStmt::Expr(expr) => JsStmt::Expr(expr.cold_clone()),
            JsStmt::If(if_stmt) => JsStmt::If(Box::new(IfStmt {
                cond: if_stmt.cond.cold_clone(),
                then_branch: if_stmt.then_branch.cold_clone(),
                else_branch: if_stmt.else_branch.cold_clone(),
            })),
            JsStmt::While(while_stmt) => JsStmt::While(Box::new(WhileStmt {
                label: while_stmt.label.clone(),
                cond: while_stmt.cond.cold_clone(),
                body: while_stmt.body.cold_clone(),
                hot: LoopHot::new(),
            })),
            JsStmt::DoWhile(do_while) => JsStmt::DoWhile(Box::new(DoWhileStmt {
                label: do_while.label.clone(),
                body: do_while.body.cold_clone(),
                cond: do_while.cond.cold_clone(),
            })),
            JsStmt::For(for_stmt) => JsStmt::For(Box::new(ForStmt {
                label: for_stmt.label.clone(),
                init: for_stmt.init.cold_clone(),
                cond: for_stmt.cond.cold_clone(),
                step: for_stmt.step.cold_clone(),
                body: for_stmt.body.cold_clone(),
                ic: LoopIc::new(),
            })),
            JsStmt::ForInOf(for_in_of) => JsStmt::ForInOf(Box::new(ForInOfStmt {
                label: for_in_of.label.clone(),
                is_of: for_in_of.is_of,
                is_await: for_in_of.is_await,
                var_kind: for_in_of.var_kind,
                pattern: for_in_of.pattern.cold_clone(),
                iterable: for_in_of.iterable.cold_clone(),
                body: for_in_of.body.cold_clone(),
                ic: LoopIc::new(),
            })),
            JsStmt::Switch(switch) => JsStmt::Switch(Box::new(SwitchStmt {
                discriminant: switch.discriminant.cold_clone(),
                cases: switch
                    .cases
                    .iter()
                    .map(|(test, body)| (test.cold_clone(), body.cold_clone()))
                    .collect(),
            })),
            JsStmt::Return(expr) => JsStmt::Return(expr.cold_clone()),
            JsStmt::Break(label) => JsStmt::Break(label.clone()),
            JsStmt::Continue(label) => JsStmt::Continue(label.clone()),
            JsStmt::Throw(expr) => JsStmt::Throw(expr.cold_clone()),
            JsStmt::Try(try_stmt) => JsStmt::Try(Box::new(TryStmt {
                try_block: try_stmt.try_block.cold_clone(),
                catch_param: try_stmt.catch_param.cold_clone(),
                catch_block: try_stmt.catch_block.cold_clone(),
                finally_block: try_stmt.finally_block.cold_clone(),
            })),
        }
    }
}

fn func_cold_clone(func: &FunctionAst) -> FunctionAst {
    FunctionAst {
        constructor: func.constructor,
        implicit: func.implicit,
        strict: func.strict,
        source: func.source.cold_clone(),
        name: func.name.clone(),
        params: func.params.cold_clone(),
        body: func.body.cold_clone(),
        is_arrow: func.is_arrow,
        is_method: func.is_method,
        is_async: func.is_async,
        is_generator: func.is_generator,
        has_declarations: func.has_declarations,
        simple_params: func.simple_params,
        fast_num: func.fast_num.clone(),
        quick: Default::default(),
        hoist_plan: std::sync::OnceLock::new(),
        coroutine_code: std::sync::OnceLock::new(),
        v2: std::sync::OnceLock::new(),
        numeric_fn: Default::default(),
    }
}

// --- Iterative Drop to prevent stack overflows on 10,000+ chained AST nodes ---

enum DropNode {
    Expr(JsExpr),
    Stmt(JsStmt),
    Pat(BindingPattern),
}

impl JsExpr {
    #[inline]
    fn is_leaf(&self) -> bool {
        matches!(
            self,
            JsExpr::Undefined
                | JsExpr::Null
                | JsExpr::Bool(_)
                | JsExpr::Number(_)
                | JsExpr::BigInt(_)
                | JsExpr::Str(_)
                | JsExpr::Regex(_)
                | JsExpr::This
                | JsExpr::NewTarget
                | JsExpr::Super
                | JsExpr::Ident(_)
        )
    }
}

impl JsStmt {
    #[inline]
    fn is_leaf(&self) -> bool {
        matches!(
            self,
            JsStmt::Empty | JsStmt::Strict | JsStmt::Break(_) | JsStmt::Continue(_)
        )
    }
}

fn take_expr(e: &mut JsExpr) -> JsExpr {
    std::mem::replace(e, JsExpr::Undefined)
}

fn take_stmt(s: &mut JsStmt) -> JsStmt {
    std::mem::replace(s, JsStmt::Empty)
}

fn take_pat(p: &mut BindingPattern) -> BindingPattern {
    std::mem::replace(p, BindingPattern::Ident(String::new()))
}

fn push_expr(stack: &mut Vec<DropNode>, e: JsExpr) {
    if !e.is_leaf() {
        stack.push(DropNode::Expr(e));
    }
}

fn push_stmt(stack: &mut Vec<DropNode>, s: JsStmt) {
    if !s.is_leaf() {
        stack.push(DropNode::Stmt(s));
    }
}

fn push_pat(stack: &mut Vec<DropNode>, p: BindingPattern) {
    if !matches!(p, BindingPattern::Ident(_)) {
        stack.push(DropNode::Pat(p));
    }
}

fn drain_func_arc(stack: &mut Vec<DropNode>, func: &mut Arc<FunctionAst>) {
    if let Some(f) = Arc::get_mut(func) {
        for p in std::mem::take(&mut f.params) {
            push_pat(stack, p.pattern);
            if let Some(mut def) = p.default {
                push_expr(stack, take_expr(&mut def));
            }
        }
        for s in std::mem::take(&mut f.body) {
            push_stmt(stack, s);
        }
    }
}

fn push_array_elems(stack: &mut Vec<DropNode>, elems: Vec<ArrayElem>) {
    for el in elems {
        match el {
            ArrayElem::Single(e) | ArrayElem::Spread(e) => push_expr(stack, e),
            ArrayElem::Hole => {}
        }
    }
}

fn drain_decorators(decorators: &mut Vec<Decorator>, stack: &mut Vec<DropNode>) {
    for decorator in std::mem::take(decorators) {
        push_expr(stack, decorator.expr);
        if let Some(receiver) = decorator.receiver {
            push_expr(stack, receiver);
        }
    }
}

fn drain_expr_fields(expr: &mut JsExpr, stack: &mut Vec<DropNode>) {
    match expr {
        JsExpr::Binary(_, l, r) => {
            if !l.is_leaf() {
                push_expr(stack, take_expr(l));
            }
            if !r.is_leaf() {
                push_expr(stack, take_expr(r));
            }
        }
        JsExpr::Ternary(c, t, f) => {
            if !c.is_leaf() {
                push_expr(stack, take_expr(c));
            }
            if !t.is_leaf() {
                push_expr(stack, take_expr(t));
            }
            if !f.is_leaf() {
                push_expr(stack, take_expr(f));
            }
        }
        JsExpr::Member(m) => {
            if !m.object.is_leaf() {
                push_expr(stack, take_expr(&mut m.object));
            }
        }
        JsExpr::PrivateIn(p) => {
            if !p.1.is_leaf() {
                push_expr(stack, take_expr(&mut p.1));
            }
        }
        JsExpr::Unary(_, object)
        | JsExpr::Delete(object)
        | JsExpr::OptionalChain(object)
        | JsExpr::Await(object)
        | JsExpr::Yield(object, _)
        | JsExpr::Update { target: object, .. } => {
            if !object.is_leaf() {
                push_expr(stack, take_expr(object));
            }
        }
        JsExpr::Index { object, index, .. } => {
            if !object.is_leaf() {
                push_expr(stack, take_expr(object));
            }
            if !index.is_leaf() {
                push_expr(stack, take_expr(index));
            }
        }
        JsExpr::Assign { target, value, .. } => {
            if !target.is_leaf() {
                push_expr(stack, take_expr(target));
            }
            if !value.is_leaf() {
                push_expr(stack, take_expr(value));
            }
        }
        JsExpr::DestructureAssign { pattern, value } => {
            if !matches!(&**pattern, BindingPattern::Ident(_)) {
                push_pat(stack, take_pat(pattern));
            }
            if !value.is_leaf() {
                push_expr(stack, take_expr(value));
            }
        }
        JsExpr::Call(c) => {
            if !c.callee.is_leaf() {
                push_expr(stack, take_expr(&mut c.callee));
            }
            push_array_elems(stack, std::mem::take(&mut c.args).into_vec());
        }
        JsExpr::New(n) => {
            if !n.callee.is_leaf() {
                push_expr(stack, take_expr(&mut n.callee));
            }
            push_array_elems(stack, std::mem::take(&mut n.args).into_vec());
        }
        JsExpr::Sequence(list) => {
            for e in std::mem::take(list) {
                push_expr(stack, e);
            }
        }
        JsExpr::Array(elems) => push_array_elems(stack, std::mem::take(elems)),
        JsExpr::Object(props) => {
            for p in std::mem::take(props) {
                match p {
                    PropDef::Prototype(e) | PropDef::Spread(e) => push_expr(stack, e),
                    PropDef::KeyVal { key, val, .. } => {
                        if let PropKey::Computed(ke) = key {
                            push_expr(stack, ke);
                        }
                        push_expr(stack, val);
                    }
                }
            }
        }
        JsExpr::Template(tpl) => {
            for e in tpl.exprs.iter_mut() {
                if !e.is_leaf() {
                    push_expr(stack, take_expr(e));
                }
            }
        }
        JsExpr::TaggedTemplate(tt) => {
            if !tt.tag.is_leaf() {
                push_expr(stack, take_expr(&mut tt.tag));
            }
            for e in tt.exprs.iter_mut() {
                if !e.is_leaf() {
                    push_expr(stack, take_expr(e));
                }
            }
        }
        JsExpr::Function(f) => drain_func_arc(stack, f),
        JsExpr::Class(cls) => {
            drain_decorators(&mut cls.decorators, stack);
            if let Some(mut sc) = cls.super_class.take() {
                push_expr(stack, take_expr(&mut sc));
            }
            if let Some(mut ctor) = cls.constructor.take() {
                drain_func_arc(stack, &mut ctor);
            }
            for el in std::mem::take(&mut cls.elements) {
                match el {
                    ClassElement::Field { key, init, mut decorators, .. } => {
                        drain_decorators(&mut decorators, stack);
                        if let ClassKey::Computed(ke) = key {
                            push_expr(stack, ke);
                        }
                        if let Some(ie) = init {
                            push_expr(stack, ie);
                        }
                    }
                    ClassElement::Method { key, mut func, mut decorators, .. } => {
                        drain_decorators(&mut decorators, stack);
                        if let ClassKey::Computed(ke) = key {
                            push_expr(stack, ke);
                        }
                        drain_func_arc(stack, &mut func);
                    }
                    ClassElement::StaticBlock(stmts) => {
                        for s in stmts {
                            push_stmt(stack, s);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn drain_stmt_fields(stmt: &mut JsStmt, stack: &mut Vec<DropNode>) {
    match stmt {
        JsStmt::With(w) => {
            if !w.0.is_leaf() {
                push_expr(stack, take_expr(&mut w.0));
            }
            if !w.1.is_leaf() {
                push_stmt(stack, take_stmt(&mut w.1));
            }
        }
        JsStmt::Block(list) => {
            for s in std::mem::take(list) {
                push_stmt(stack, s);
            }
        }
        JsStmt::Labeled(_, body) => {
            if !body.is_leaf() {
                push_stmt(stack, take_stmt(body));
            }
        }
        JsStmt::VarDecl { decls, .. } => {
            for (pat, init) in std::mem::take(decls) {
                push_pat(stack, pat);
                if let Some(e) = init {
                    push_expr(stack, e);
                }
            }
        }
        JsStmt::FuncDecl(f) => drain_func_arc(stack, f),
        JsStmt::ClassDecl(c) => {
            if !c.expr.is_leaf() {
                push_expr(stack, take_expr(&mut c.expr));
            }
        }
        JsStmt::Expr(expr) | JsStmt::Throw(expr) => {
            if !expr.is_leaf() {
                push_expr(stack, take_expr(expr));
            }
        }
        JsStmt::Return(Some(expr)) => {
            if !expr.is_leaf() {
                push_expr(stack, take_expr(expr));
            }
        }
        JsStmt::If(if_stmt) => {
            if !if_stmt.cond.is_leaf() {
                push_expr(stack, take_expr(&mut if_stmt.cond));
            }
            if !if_stmt.then_branch.is_leaf() {
                push_stmt(stack, take_stmt(&mut if_stmt.then_branch));
            }
            if let Some(eb) = if_stmt.else_branch.as_mut()
                && !eb.is_leaf()
            {
                push_stmt(stack, take_stmt(eb));
            }
        }
        JsStmt::While(w) => {
            if !w.cond.is_leaf() {
                push_expr(stack, take_expr(&mut w.cond));
            }
            if !w.body.is_leaf() {
                push_stmt(stack, take_stmt(&mut w.body));
            }
        }
        JsStmt::DoWhile(d) => {
            if !d.cond.is_leaf() {
                push_expr(stack, take_expr(&mut d.cond));
            }
            if !d.body.is_leaf() {
                push_stmt(stack, take_stmt(&mut d.body));
            }
        }
        JsStmt::For(f) => {
            if let Some(i) = f.init.as_mut()
                && !i.is_leaf()
            {
                push_stmt(stack, take_stmt(i));
            }
            if let Some(c) = f.cond.as_mut()
                && !c.is_leaf()
            {
                push_expr(stack, take_expr(c));
            }
            if let Some(s) = f.step.as_mut()
                && !s.is_leaf()
            {
                push_expr(stack, take_expr(s));
            }
            if !f.body.is_leaf() {
                push_stmt(stack, take_stmt(&mut f.body));
            }
        }
        JsStmt::ForInOf(f) => {
            if !matches!(f.pattern, BindingPattern::Ident(_)) {
                push_pat(stack, take_pat(&mut f.pattern));
            }
            if !f.iterable.is_leaf() {
                push_expr(stack, take_expr(&mut f.iterable));
            }
            if !f.body.is_leaf() {
                push_stmt(stack, take_stmt(&mut f.body));
            }
        }
        JsStmt::Switch(sw) => {
            if !sw.discriminant.is_leaf() {
                push_expr(stack, take_expr(&mut sw.discriminant));
            }
            for (test, stmts) in std::mem::take(&mut sw.cases) {
                if let Some(t) = test {
                    push_expr(stack, t);
                }
                for s in stmts {
                    push_stmt(stack, s);
                }
            }
        }
        JsStmt::Try(tr) => {
            for s in std::mem::take(&mut tr.try_block) {
                push_stmt(stack, s);
            }
            if let Some(p) = tr.catch_param.as_deref_mut()
                && !matches!(p, BindingPattern::Ident(_))
            {
                push_pat(stack, take_pat(p));
            }
            if let Some(cb) = tr.catch_block.take() {
                for s in cb {
                    push_stmt(stack, s);
                }
            }
            if let Some(fb) = tr.finally_block.take() {
                for s in fb {
                    push_stmt(stack, s);
                }
            }
        }
        _ => {}
    }
}

fn drain_drop_worklist(mut stack: Vec<DropNode>) {
    while let Some(mut node) = stack.pop() {
        match &mut node {
            DropNode::Expr(expr) => drain_expr_fields(expr, &mut stack),
            DropNode::Stmt(stmt) => drain_stmt_fields(stmt, &mut stack),
            DropNode::Pat(pat) => match pat {
                BindingPattern::Ident(_) => {}
                BindingPattern::Target(e) => {
                    if !e.is_leaf() {
                        push_expr(&mut stack, take_expr(e));
                    }
                }
                BindingPattern::Array(elems, rest) => {
                    for (p, def) in std::mem::take(elems).into_iter().flatten() {
                        push_pat(&mut stack, p);
                        if let Some(d) = def {
                            push_expr(&mut stack, d);
                        }
                    }
                    if let Some(r) = rest.as_deref_mut()
                        && !matches!(r, BindingPattern::Ident(_))
                    {
                        push_pat(&mut stack, take_pat(r));
                    }
                }
                BindingPattern::Object(fields, rest) => {
                    for (k, p, def) in std::mem::take(fields) {
                        if let PropKey::Computed(ke) = k {
                            push_expr(&mut stack, ke);
                        }
                        push_pat(&mut stack, p);
                        if let Some(d) = def {
                            push_expr(&mut stack, d);
                        }
                    }
                    if let Some(r) = rest.as_deref_mut()
                        && !matches!(r, BindingPattern::Ident(_))
                    {
                        push_pat(&mut stack, take_pat(r));
                    }
                }
            },
        }
    }
}

impl Drop for JsExpr {
    fn drop(&mut self) {
        if self.is_leaf() {
            return;
        }
        let mut stack = Vec::new();
        drain_expr_fields(self, &mut stack);
        if !stack.is_empty() {
            drain_drop_worklist(stack);
        }
    }
}

impl Drop for JsStmt {
    fn drop(&mut self) {
        if self.is_leaf() {
            return;
        }
        let mut stack = Vec::new();
        drain_stmt_fields(self, &mut stack);
        if !stack.is_empty() {
            drain_drop_worklist(stack);
        }
    }
}

const _: () = {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    let _ = assert_send_sync::<JsStmt>;
    let _ = assert_send_sync::<JsExpr>;
    let _ = assert_send_sync::<FunctionAst>;
};
