//! ES6+ JavaScript Abstract Syntax Tree (AST) definitions.
//!
//! All AST types are `Send + Sync + 'static` so scripts can be lexed & parsed
//! on background worker threads and moved into `JsRuntime` in O(1), and use
//! iterative `Drop` so arbitrarily deep/chained trees never overflow the stack.

use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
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
    /// AST budget the owning parse ran with; modules and nested parses inherit it.
    scope_budget: AtomicUsize,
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
            scope_budget: AtomicUsize::new(crate::parser::MAX_AST_BYTES),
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
            scope_budget: AtomicUsize::new(crate::parser::MAX_AST_BYTES),
        })
    }

    /// Fresh origin with the same text/URL/pragma and parent chain but no
    /// runtime-bound `profile` or lazily computed line/offset caches.
    /// Parent origins are memoised through `ctx` so nested template slices of
    /// one clone keep sharing their root.
    fn cold_clone_origin_memo(&self, ctx: &mut ColdCloneCtx) -> Arc<Self> {
        let url = std::sync::OnceLock::new();
        if let Some(value) = self.url.get() {
            let _ = url.set(Arc::clone(value));
        }
        let pragma = std::sync::OnceLock::new();
        if let Some(value) = self.pragma.get() {
            let _ = pragma.set(Arc::clone(value));
        }
        let url_parent = self.url_parent.as_ref().map(|parent| ctx.origin(parent));
        Arc::new(Self {
            text: Arc::clone(&self.text),
            url,
            profile: std::sync::OnceLock::new(),
            pragma,
            url_parent,
            parent_byte_offset: self.parent_byte_offset,
            resolved_base: std::sync::OnceLock::new(),
            line_table: std::sync::OnceLock::new(),
            scope_budget: AtomicUsize::new(self.scope_budget.load(Ordering::Relaxed)),
        })
    }

    /// Records the AST budget this origin's script was parsed with.
    pub(crate) fn set_ast_budget(&self, budget: usize) {
        self.scope_budget.store(budget, Ordering::Relaxed);
    }

    /// Returns the AST budget nested parses (`eval`, `new Function`, modules)
    /// inherit while this origin is the active script context.
    pub fn ast_budget(&self) -> usize {
        self.scope_budget.load(Ordering::Relaxed)
    }

    /// Explicit URL stored in the origin (before the `sourceURL` pragma wins),
    /// exposed for the AST wire codec.
    pub(crate) fn wire_url(&self) -> Option<Arc<str>> {
        self.url.get().cloned()
    }

    /// Lexer-recorded `sourceURL` pragma value, exposed for the AST wire codec.
    pub(crate) fn wire_pragma(&self) -> Option<Arc<str>> {
        self.pragma.get().cloned()
    }

    /// Parent origin of a template-interpolation subslice, exposed for the
    /// AST wire codec.
    pub(crate) fn wire_url_parent(&self) -> Option<Arc<ScriptOrigin>> {
        self.url_parent.clone()
    }

    /// Byte offset of a template-interpolation subslice in its parent origin.
    pub(crate) fn wire_parent_byte_offset(&self) -> u32 {
        self.parent_byte_offset
    }

    /// AST budget recorded on this origin.
    pub(crate) fn wire_scope_budget(&self) -> usize {
        self.scope_budget.load(Ordering::Relaxed)
    }

    /// Rebuilds an origin from the exact cold fields serialized by the AST wire
    /// codec. Runtime profile and lazy line/offset caches start empty, as in a
    /// fresh parse or a cold clone.
    pub(crate) fn from_wire(
        text: Arc<str>,
        url: Option<Arc<str>>,
        pragma: Option<Arc<str>>,
        url_parent: Option<Arc<ScriptOrigin>>,
        parent_byte_offset: u32,
        scope_budget: usize,
    ) -> Arc<Self> {
        let url_lock = std::sync::OnceLock::new();
        if let Some(value) = url {
            let _ = url_lock.set(value);
        }
        let pragma_lock = std::sync::OnceLock::new();
        if let Some(value) = pragma {
            let _ = pragma_lock.set(value);
        }
        Arc::new(Self {
            text,
            url: url_lock,
            profile: std::sync::OnceLock::new(),
            pragma: pragma_lock,
            url_parent,
            parent_byte_offset,
            resolved_base: std::sync::OnceLock::new(),
            line_table: std::sync::OnceLock::new(),
            scope_budget: AtomicUsize::new(scope_budget),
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
// capturing runtime.
//
// `JsExpr`/`JsStmt` are cloned iteratively with an explicit work stack:
// the parser accepts arbitrarily long chained expressions (`a+b+c...`,
// assignments, ternaries, member/call/unary chains, `if/else if` chains)
// without growing its own recursion depth, so a recursive per-node clone
// would overflow the 4 MiB parser-worker stack on a valid script.
// Patterns, functions, classes and member payloads keep ordinary recursion:
// the parser bounds their nesting depth (`MAX_NESTING_DEPTH`).
//
// One `ColdCloneCtx` spans a whole `PreParsedScript::cold_clone()` so every
// function of one script shares one fresh `ScriptOrigin` (and its single lazy
// line table), mirroring parser-time origin sharing. Tagged-template parts get
// a fresh allocation per clone so runtime template-object identity stays tied
// to one parse site.

/// Fresh-origin memo shared by one cold clone.
pub(crate) struct ColdCloneCtx {
    origins: std::collections::HashMap<usize, Arc<ScriptOrigin>>,
}

impl ColdCloneCtx {
    pub(crate) fn new() -> Self {
        Self {
            origins: std::collections::HashMap::new(),
        }
    }

    /// Fresh origin for `origin`, shared by every function of one clone.
    pub(crate) fn origin(&mut self, origin: &Arc<ScriptOrigin>) -> Arc<ScriptOrigin> {
        let key = Arc::as_ptr(origin) as usize;
        if let Some(cloned) = self.origins.get(&key) {
            return Arc::clone(cloned);
        }
        let cloned = origin.cold_clone_origin_memo(self);
        self.origins.insert(key, Arc::clone(&cloned));
        cloned
    }

    pub(crate) fn cold_stmts(&mut self, stmts: &[JsStmt]) -> Vec<JsStmt> {
        let mut tasks = Vec::with_capacity(stmts.len());
        for stmt in stmts.iter().rev() {
            tasks.push(Task::Stmt(stmt));
        }
        self.run(tasks)
            .into_iter()
            .map(|out| match out {
                Out::Stmt(stmt) => stmt,
                _ => unreachable!("cold clone statement result"),
            })
            .collect()
    }

    fn cold_expr(&mut self, expr: &JsExpr) -> JsExpr {
        match self.run(vec![Task::Expr(expr)]).pop() {
            Some(Out::Expr(expr)) => expr,
            _ => unreachable!("cold clone expression result"),
        }
    }

    fn run<'a>(&mut self, mut tasks: Vec<Task<'a>>) -> Vec<Out> {
        let mut outs = Vec::with_capacity(tasks.len());
        while let Some(task) = tasks.pop() {
            self.step(task, &mut tasks, &mut outs);
        }
        outs
    }

    fn step<'a>(&mut self, task: Task<'a>, tasks: &mut Vec<Task<'a>>, outs: &mut Vec<Out>) {
        match task {
            Task::Expr(expr) => self.step_expr(expr, tasks, outs),
            Task::Stmt(stmt) => self.step_stmt(stmt, tasks, outs),
            Task::ExprOpt(opt) => match opt {
                Some(expr) => {
                    tasks.push(Task::Build(Build::ExprSome));
                    tasks.push(Task::Expr(expr));
                }
                None => outs.push(Out::ExprOpt(None)),
            },
            Task::StmtOpt(opt) => match opt {
                Some(stmt) => {
                    tasks.push(Task::Build(Build::StmtSome));
                    tasks.push(Task::Stmt(stmt));
                }
                None => outs.push(Out::StmtOpt(None)),
            },
            Task::PatOpt(opt) => {
                let cloned = opt.map(|pat| Box::new(self.cold_pattern(pat)));
                outs.push(Out::PatOpt(cloned));
            }
            Task::Pat(pat) => {
                let cloned = self.cold_pattern(pat);
                outs.push(Out::Pat(cloned));
            }
            Task::ArrayElem(elem) => match elem {
                ArrayElem::Single(expr) => {
                    tasks.push(Task::Build(Build::ElemSingle));
                    tasks.push(Task::Expr(expr));
                }
                ArrayElem::Spread(expr) => {
                    tasks.push(Task::Build(Build::ElemSpread));
                    tasks.push(Task::Expr(expr));
                }
                ArrayElem::Hole => outs.push(Out::ArrayElem(ArrayElem::Hole)),
            },
            Task::PropDef(prop) => match prop {
                PropDef::Prototype(expr) => {
                    tasks.push(Task::Build(Build::PropPrototype));
                    tasks.push(Task::Expr(expr));
                }
                PropDef::Spread(expr) => {
                    tasks.push(Task::Build(Build::PropSpread));
                    tasks.push(Task::Expr(expr));
                }
                PropDef::KeyVal { key, val, kind } => {
                    tasks.push(Task::Build(Build::PropKeyVal { kind: *kind }));
                    tasks.push(Task::Expr(val));
                    tasks.push(Task::PropKey(key));
                }
            },
            Task::PropKey(key) => match key {
                PropKey::Static(name) => outs.push(Out::PropKey(PropKey::Static(name.clone()))),
                PropKey::Computed(expr) => {
                    tasks.push(Task::Build(Build::PropKeyComputed));
                    tasks.push(Task::Expr(expr));
                }
            },
            Task::BlockOpt(opt) => match opt {
                Some(list) => {
                    tasks.push(Task::Build(Build::StmtListOpt(list.len())));
                    for stmt in list.iter().rev() {
                        tasks.push(Task::Stmt(stmt));
                    }
                }
                None => outs.push(Out::StmtListOpt(None)),
            },
            Task::Block(list) => {
                tasks.push(Task::Build(Build::StmtList(list.len())));
                for stmt in list.iter().rev() {
                    tasks.push(Task::Stmt(stmt));
                }
            }
            Task::DeclPair(pattern, init) => {
                tasks.push(Task::Build(Build::DeclPair {
                    pattern: self.cold_pattern(pattern),
                    has_init: init.is_some(),
                }));
                if let Some(expr) = init {
                    tasks.push(Task::Expr(expr));
                }
            }
            Task::SwitchCase(test, stmts) => {
                tasks.push(Task::Build(Build::SwitchCase {
                    has_test: test.is_some(),
                }));
                tasks.push(Task::Block(stmts));
                if let Some(test) = test {
                    tasks.push(Task::Expr(test));
                }
            }
            Task::Build(build) => Self::build(build, outs),
        }
    }

    fn step_expr<'a>(&mut self, expr: &'a JsExpr, tasks: &mut Vec<Task<'a>>, outs: &mut Vec<Out>) {
        match expr {
            JsExpr::Undefined => outs.push(Out::Expr(JsExpr::Undefined)),
            JsExpr::Null => outs.push(Out::Expr(JsExpr::Null)),
            JsExpr::Bool(value) => outs.push(Out::Expr(JsExpr::Bool(*value))),
            JsExpr::Number(value) => outs.push(Out::Expr(JsExpr::Number(*value))),
            JsExpr::BigInt(value) => outs.push(Out::Expr(JsExpr::BigInt(value.clone()))),
            JsExpr::Str(value) => outs.push(Out::Expr(JsExpr::Str(value.clone()))),
            JsExpr::Regex(pattern) => {
                outs.push(Out::Expr(JsExpr::Regex(Arc::clone(pattern))));
            }
            JsExpr::This => outs.push(Out::Expr(JsExpr::This)),
            JsExpr::NewTarget => outs.push(Out::Expr(JsExpr::NewTarget)),
            JsExpr::Super => outs.push(Out::Expr(JsExpr::Super)),
            JsExpr::Ident(ident) => outs.push(Out::Expr(JsExpr::Ident(IdentExpr::new(
                ident.name.clone(),
                ident.pos,
            )))),
            JsExpr::PrivateIn(pair) => {
                tasks.push(Task::Build(Build::PrivateIn(pair.0.clone())));
                tasks.push(Task::Expr(&pair.1));
            }
            JsExpr::Template(template) => {
                tasks.push(Task::Build(Build::Template {
                    parts: template.parts.clone(),
                    count: template.exprs.len(),
                }));
                for child in template.exprs.iter().rev() {
                    tasks.push(Task::Expr(child));
                }
            }
            JsExpr::TaggedTemplate(template) => {
                // Template identity in a runtime is keyed by the `TemplateParts`
                // allocation address (`JsRuntime::template_object`), and belongs
                // to the parse site. A cold clone is an independent parse site
                // for its runtime, so allocate fresh parts rather than share the
                // cached artifact's `Arc` (otherwise two separately loaded
                // copies of one script would observe a single template object).
                let parts = Arc::new(TemplateParts {
                    cooked: template.parts.cooked.clone(),
                    raw: template.parts.raw.clone(),
                });
                tasks.push(Task::Build(Build::TaggedTemplate {
                    parts,
                    pos: template.pos,
                    count: template.exprs.len(),
                }));
                for child in template.exprs.iter().rev() {
                    tasks.push(Task::Expr(child));
                }
                tasks.push(Task::Expr(&template.tag));
            }
            JsExpr::Array(elements) => {
                tasks.push(Task::Build(Build::Array(elements.len())));
                for elem in elements.iter().rev() {
                    tasks.push(Task::ArrayElem(elem));
                }
            }
            JsExpr::Object(props) => {
                tasks.push(Task::Build(Build::Object(props.len())));
                for prop in props.iter().rev() {
                    tasks.push(Task::PropDef(prop));
                }
            }
            JsExpr::Function(func) => {
                outs.push(Out::Expr(JsExpr::Function(Arc::new(self.cold_func(func)))));
            }
            JsExpr::Class(class) => {
                outs.push(Out::Expr(JsExpr::Class(Box::new(self.cold_class(class)))));
            }
            JsExpr::Member(member) => {
                tasks.push(Task::Build(Build::Member {
                    prop: member.prop.clone(),
                    optional: member.optional,
                    pos: member.pos,
                }));
                tasks.push(Task::Expr(&member.object));
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                tasks.push(Task::Build(Build::Index {
                    optional: *optional,
                    pos: *pos,
                }));
                tasks.push(Task::Expr(&**index));
                tasks.push(Task::Expr(&**object));
            }
            JsExpr::Call(call) => {
                tasks.push(Task::Build(Build::Call {
                    args_count: call.args.len(),
                    optional: call.optional,
                    pos: call.pos,
                }));
                for arg in call.args.iter().rev() {
                    tasks.push(Task::ArrayElem(arg));
                }
                tasks.push(Task::Expr(&call.callee));
            }
            JsExpr::New(new_expr) => {
                tasks.push(Task::Build(Build::New {
                    args_count: new_expr.args.len(),
                    pos: new_expr.pos,
                }));
                for arg in new_expr.args.iter().rev() {
                    tasks.push(Task::ArrayElem(arg));
                }
                tasks.push(Task::Expr(&new_expr.callee));
            }
            JsExpr::Unary(op, inner) => {
                tasks.push(Task::Build(Build::Unary(*op)));
                tasks.push(Task::Expr(&**inner));
            }
            JsExpr::Delete(inner) => {
                tasks.push(Task::Build(Build::Delete));
                tasks.push(Task::Expr(&**inner));
            }
            JsExpr::OptionalChain(inner) => {
                tasks.push(Task::Build(Build::OptionalChain));
                tasks.push(Task::Expr(&**inner));
            }
            JsExpr::Await(inner) => {
                tasks.push(Task::Build(Build::Await));
                tasks.push(Task::Expr(&**inner));
            }
            JsExpr::Yield(inner, delegate) => {
                tasks.push(Task::Build(Build::Yield(*delegate)));
                tasks.push(Task::Expr(&**inner));
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                tasks.push(Task::Build(Build::Update {
                    delta: *delta,
                    prefix: *prefix,
                }));
                tasks.push(Task::Expr(&**target));
            }
            JsExpr::Binary(op, left, right) => {
                tasks.push(Task::Build(Build::Binary(*op)));
                tasks.push(Task::Expr(&**right));
                tasks.push(Task::Expr(&**left));
            }
            JsExpr::Ternary(cond, then_expr, else_expr) => {
                tasks.push(Task::Build(Build::Ternary));
                tasks.push(Task::Expr(&**else_expr));
                tasks.push(Task::Expr(&**then_expr));
                tasks.push(Task::Expr(&**cond));
            }
            JsExpr::Assign {
                op,
                infer_name,
                pos,
                target,
                value,
            } => {
                tasks.push(Task::Build(Build::Assign {
                    op: *op,
                    infer_name: *infer_name,
                    pos: *pos,
                }));
                tasks.push(Task::Expr(&**value));
                tasks.push(Task::Expr(&**target));
            }
            JsExpr::DestructureAssign { pattern, value } => {
                tasks.push(Task::Build(Build::DestructureAssign));
                tasks.push(Task::Expr(&**value));
                tasks.push(Task::Pat(&**pattern));
            }
            JsExpr::Sequence(list) => {
                tasks.push(Task::Build(Build::Sequence(list.len())));
                for child in list.iter().rev() {
                    tasks.push(Task::Expr(child));
                }
            }
        }
    }

    fn step_stmt<'a>(&mut self, stmt: &'a JsStmt, tasks: &mut Vec<Task<'a>>, outs: &mut Vec<Out>) {
        match stmt {
            JsStmt::Empty => outs.push(Out::Stmt(JsStmt::Empty)),
            JsStmt::Strict => outs.push(Out::Stmt(JsStmt::Strict)),
            JsStmt::Break(label) => outs.push(Out::Stmt(JsStmt::Break(label.clone()))),
            JsStmt::Continue(label) => outs.push(Out::Stmt(JsStmt::Continue(label.clone()))),
            JsStmt::With(pair) => {
                tasks.push(Task::Build(Build::With));
                tasks.push(Task::Stmt(&pair.1));
                tasks.push(Task::Expr(&pair.0));
            }
            JsStmt::Block(list) => {
                tasks.push(Task::Build(Build::Block(list.len())));
                for child in list.iter().rev() {
                    tasks.push(Task::Stmt(child));
                }
            }
            JsStmt::Labeled(label, inner) => {
                tasks.push(Task::Build(Build::Labeled(label.clone())));
                tasks.push(Task::Stmt(&**inner));
            }
            JsStmt::VarDecl { kind, decls } => {
                tasks.push(Task::Build(Build::VarDecl {
                    kind: *kind,
                    count: decls.len(),
                }));
                for (pattern, init) in decls.iter().rev() {
                    tasks.push(Task::DeclPair(pattern, init.as_ref()));
                }
            }
            JsStmt::FuncDecl(func) => {
                outs.push(Out::Stmt(JsStmt::FuncDecl(Arc::new(self.cold_func(func)))));
            }
            JsStmt::ClassDecl(class) => {
                let expr = match &class.expr {
                    JsExpr::Class(class_expr) => {
                        JsExpr::Class(Box::new(self.cold_class(&**class_expr)))
                    }
                    other => self.cold_expr(other),
                };
                outs.push(Out::Stmt(JsStmt::ClassDecl(Box::new(ClassDeclStmt {
                    name: class.name.clone(),
                    expr,
                }))));
            }
            JsStmt::Expr(expr) => {
                tasks.push(Task::Build(Build::StmtExpr));
                tasks.push(Task::Expr(expr));
            }
            JsStmt::Throw(expr) => {
                tasks.push(Task::Build(Build::Throw));
                tasks.push(Task::Expr(expr));
            }
            JsStmt::Return(expr) => {
                tasks.push(Task::Build(Build::Return));
                tasks.push(Task::ExprOpt(expr.as_ref()));
            }
            JsStmt::If(if_stmt) => {
                tasks.push(Task::Build(Build::If));
                tasks.push(Task::StmtOpt(if_stmt.else_branch.as_ref()));
                tasks.push(Task::Stmt(&if_stmt.then_branch));
                tasks.push(Task::Expr(&if_stmt.cond));
            }
            JsStmt::While(while_stmt) => {
                tasks.push(Task::Build(Build::While {
                    label: while_stmt.label.clone(),
                }));
                tasks.push(Task::Stmt(&while_stmt.body));
                tasks.push(Task::Expr(&while_stmt.cond));
            }
            JsStmt::DoWhile(do_while) => {
                tasks.push(Task::Build(Build::DoWhile {
                    label: do_while.label.clone(),
                }));
                tasks.push(Task::Expr(&do_while.cond));
                tasks.push(Task::Stmt(&do_while.body));
            }
            JsStmt::For(for_stmt) => {
                tasks.push(Task::Build(Build::For {
                    label: for_stmt.label.clone(),
                }));
                tasks.push(Task::Stmt(&for_stmt.body));
                tasks.push(Task::ExprOpt(for_stmt.step.as_ref()));
                tasks.push(Task::ExprOpt(for_stmt.cond.as_ref()));
                tasks.push(Task::StmtOpt(for_stmt.init.as_ref()));
            }
            JsStmt::ForInOf(for_in_of) => {
                tasks.push(Task::Build(Build::ForInOf {
                    label: for_in_of.label.clone(),
                    is_of: for_in_of.is_of,
                    is_await: for_in_of.is_await,
                    var_kind: for_in_of.var_kind,
                }));
                tasks.push(Task::Stmt(&for_in_of.body));
                tasks.push(Task::Expr(&for_in_of.iterable));
                tasks.push(Task::Pat(&for_in_of.pattern));
            }
            JsStmt::Switch(switch) => {
                tasks.push(Task::Build(Build::Switch(switch.cases.len())));
                for (test, body) in switch.cases.iter().rev() {
                    tasks.push(Task::SwitchCase(test.as_ref(), body.as_slice()));
                }
                tasks.push(Task::Expr(&switch.discriminant));
            }
            JsStmt::Try(try_stmt) => {
                tasks.push(Task::Build(Build::Try));
                tasks.push(Task::BlockOpt(try_stmt.finally_block.as_deref()));
                tasks.push(Task::BlockOpt(try_stmt.catch_block.as_deref()));
                tasks.push(Task::PatOpt(try_stmt.catch_param.as_deref()));
                tasks.push(Task::Block(try_stmt.try_block.as_slice()));
            }
        }
    }

    fn build(build: Build, outs: &mut Vec<Out>) {
        match build {
            Build::PrivateIn(name) => {
                let expr = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::PrivateIn(Box::new((name, expr)))));
            }
            Build::Template { parts, count } => {
                let exprs = pop_exprs(outs, count).into_boxed_slice();
                outs.push(Out::Expr(JsExpr::Template(Box::new(TemplateExpr {
                    parts,
                    exprs,
                }))));
            }
            Build::TaggedTemplate { parts, pos, count } => {
                let exprs = pop_exprs(outs, count).into_boxed_slice();
                let tag = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::TaggedTemplate(Box::new(
                    TaggedTemplateExpr {
                        tag,
                        parts,
                        exprs,
                        pos,
                    },
                ))));
            }
            Build::Member { prop, optional, pos } => {
                let object = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Member(Box::new(MemberExpr {
                    object,
                    prop,
                    optional,
                    pos,
                    ic: MemberIc::new(),
                }))));
            }
            Build::Index { optional, pos } => {
                let index = pop_expr(outs);
                let object = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Index {
                    object: Box::new(object),
                    index: Box::new(index),
                    optional,
                    pos,
                }));
            }
            Build::Call {
                args_count,
                optional,
                pos,
            } => {
                let args = pop_array_elems(outs, args_count).into_boxed_slice();
                let callee = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Call(Box::new(CallExpr {
                    callee,
                    args,
                    optional,
                    pos,
                }))));
            }
            Build::New { args_count, pos } => {
                let args = pop_array_elems(outs, args_count).into_boxed_slice();
                let callee = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::New(Box::new(NewExpr {
                    callee,
                    args,
                    pos,
                }))));
            }
            Build::ElemSingle => {
                let expr = pop_expr(outs);
                outs.push(Out::ArrayElem(ArrayElem::Single(expr)));
            }
            Build::ElemSpread => {
                let expr = pop_expr(outs);
                outs.push(Out::ArrayElem(ArrayElem::Spread(expr)));
            }
            Build::Array(count) => {
                let elements = pop_array_elems(outs, count);
                outs.push(Out::Expr(JsExpr::Array(elements)));
            }
            Build::PropPrototype => {
                let expr = pop_expr(outs);
                outs.push(Out::PropDef(PropDef::Prototype(expr)));
            }
            Build::PropSpread => {
                let expr = pop_expr(outs);
                outs.push(Out::PropDef(PropDef::Spread(expr)));
            }
            Build::PropKeyComputed => {
                let expr = pop_expr(outs);
                outs.push(Out::PropKey(PropKey::Computed(expr)));
            }
            Build::PropKeyVal { kind } => {
                let val = pop_expr(outs);
                let key = pop_prop_key(outs);
                outs.push(Out::PropDef(PropDef::KeyVal { key, val, kind }));
            }
            Build::Object(count) => {
                let props = pop_prop_defs(outs, count);
                outs.push(Out::Expr(JsExpr::Object(props)));
            }
            Build::Unary(op) => {
                let inner = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Unary(op, Box::new(inner))));
            }
            Build::Delete => {
                let inner = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Delete(Box::new(inner))));
            }
            Build::OptionalChain => {
                let inner = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::OptionalChain(Box::new(inner))));
            }
            Build::Await => {
                let inner = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Await(Box::new(inner))));
            }
            Build::Yield(delegate) => {
                let inner = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Yield(Box::new(inner), delegate)));
            }
            Build::Update { delta, prefix } => {
                let target = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Update {
                    target: Box::new(target),
                    delta,
                    prefix,
                }));
            }
            Build::Binary(op) => {
                let right = pop_expr(outs);
                let left = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Binary(
                    op,
                    Box::new(left),
                    Box::new(right),
                )));
            }
            Build::Ternary => {
                let else_expr = pop_expr(outs);
                let then_expr = pop_expr(outs);
                let cond = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Ternary(
                    Box::new(cond),
                    Box::new(then_expr),
                    Box::new(else_expr),
                )));
            }
            Build::Assign {
                op,
                infer_name,
                pos,
            } => {
                let value = pop_expr(outs);
                let target = pop_expr(outs);
                outs.push(Out::Expr(JsExpr::Assign {
                    op,
                    infer_name,
                    pos,
                    target: Box::new(target),
                    value: Box::new(value),
                }));
            }
            Build::DestructureAssign => {
                let value = pop_expr(outs);
                let pattern = pop_pat(outs);
                outs.push(Out::Expr(JsExpr::DestructureAssign {
                    pattern: Box::new(pattern),
                    value: Box::new(value),
                }));
            }
            Build::Sequence(count) => {
                let list = pop_exprs(outs, count);
                outs.push(Out::Expr(JsExpr::Sequence(list)));
            }
            Build::ExprSome => {
                let expr = pop_expr(outs);
                outs.push(Out::ExprOpt(Some(expr)));
            }
            Build::StmtSome => {
                let stmt = pop_stmt(outs);
                outs.push(Out::StmtOpt(Some(stmt)));
            }
            Build::With => {
                let body = pop_stmt(outs);
                let expr = pop_expr(outs);
                outs.push(Out::Stmt(JsStmt::With(Box::new((expr, body)))));
            }
            Build::Block(count) => {
                let list = pop_stmts(outs, count);
                outs.push(Out::Stmt(JsStmt::Block(list)));
            }
            Build::StmtList(count) => {
                let list = pop_stmts(outs, count);
                outs.push(Out::StmtList(list));
            }
            Build::StmtListOpt(count) => {
                let list = pop_stmts(outs, count);
                outs.push(Out::StmtListOpt(Some(list)));
            }
            Build::Labeled(label) => {
                let inner = pop_stmt(outs);
                outs.push(Out::Stmt(JsStmt::Labeled(label, Box::new(inner))));
            }
            Build::VarDecl { kind, count } => {
                let decls = pop_decl_pairs(outs, count);
                outs.push(Out::Stmt(JsStmt::VarDecl { kind, decls }));
            }
            Build::DeclPair { pattern, has_init } => {
                if has_init {
                    let init = pop_expr(outs);
                    outs.push(Out::DeclPair(pattern, Some(init)));
                } else {
                    outs.push(Out::DeclPair(pattern, None));
                }
            }
            Build::If => {
                let else_branch = pop_stmt_opt(outs);
                let then_branch = pop_stmt(outs);
                let cond = pop_expr(outs);
                outs.push(Out::Stmt(JsStmt::If(Box::new(IfStmt {
                    cond,
                    then_branch,
                    else_branch,
                }))));
            }
            Build::While { label } => {
                let body = pop_stmt(outs);
                let cond = pop_expr(outs);
                outs.push(Out::Stmt(JsStmt::While(Box::new(WhileStmt {
                    label,
                    cond,
                    body,
                    hot: LoopHot::new(),
                }))));
            }
            Build::DoWhile { label } => {
                let cond = pop_expr(outs);
                let body = pop_stmt(outs);
                outs.push(Out::Stmt(JsStmt::DoWhile(Box::new(DoWhileStmt {
                    label,
                    body,
                    cond,
                }))));
            }
            Build::For { label } => {
                let body = pop_stmt(outs);
                let step = pop_expr_opt(outs);
                let cond = pop_expr_opt(outs);
                let init = pop_stmt_opt(outs);
                outs.push(Out::Stmt(JsStmt::For(Box::new(ForStmt {
                    label,
                    init,
                    cond,
                    step,
                    body,
                    ic: LoopIc::new(),
                }))));
            }
            Build::ForInOf {
                label,
                is_of,
                is_await,
                var_kind,
            } => {
                let body = pop_stmt(outs);
                let iterable = pop_expr(outs);
                let pattern = pop_pat(outs);
                outs.push(Out::Stmt(JsStmt::ForInOf(Box::new(ForInOfStmt {
                    label,
                    is_of,
                    is_await,
                    var_kind,
                    pattern,
                    iterable,
                    body,
                    ic: LoopIc::new(),
                }))));
            }
            Build::Switch(count) => {
                let cases = pop_cases(outs, count);
                let discriminant = pop_expr(outs);
                outs.push(Out::Stmt(JsStmt::Switch(Box::new(SwitchStmt {
                    discriminant,
                    cases,
                }))));
            }
            Build::SwitchCase { has_test } => {
                let stmts = pop_stmt_list(outs);
                let test = if has_test { Some(pop_expr(outs)) } else { None };
                outs.push(Out::Case(test, stmts));
            }
            Build::Return => {
                let expr = pop_expr_opt(outs);
                outs.push(Out::Stmt(JsStmt::Return(expr)));
            }
            Build::Throw => {
                let expr = pop_expr(outs);
                outs.push(Out::Stmt(JsStmt::Throw(expr)));
            }
            Build::StmtExpr => {
                let expr = pop_expr(outs);
                outs.push(Out::Stmt(JsStmt::Expr(expr)));
            }
            Build::Try => {
                let finally_block = pop_stmt_list_opt(outs);
                let catch_block = pop_stmt_list_opt(outs);
                let catch_param = pop_pat_opt(outs);
                let try_block = pop_stmt_list(outs);
                outs.push(Out::Stmt(JsStmt::Try(Box::new(TryStmt {
                    try_block,
                    catch_param,
                    catch_block,
                    finally_block,
                }))));
            }
        }
    }

    // --- Recursive helpers for parser-depth-bounded containers ---------------

    fn cold_pattern(&mut self, pattern: &BindingPattern) -> BindingPattern {
        match pattern {
            BindingPattern::Ident(name) => BindingPattern::Ident(name.clone()),
            BindingPattern::Target(expr) => BindingPattern::Target(Box::new(self.cold_expr(expr))),
            BindingPattern::Array(items, rest) => BindingPattern::Array(
                items
                    .iter()
                    .map(|slot| {
                        slot.as_ref().map(|(pat, default)| {
                            (
                                self.cold_pattern(pat),
                                default.as_ref().map(|expr| self.cold_expr(expr)),
                            )
                        })
                    })
                    .collect(),
                rest.as_ref().map(|rest| Box::new(self.cold_pattern(rest))),
            ),
            BindingPattern::Object(fields, rest) => BindingPattern::Object(
                fields
                    .iter()
                    .map(|(key, pat, default)| {
                        (
                            self.cold_prop_key(key),
                            self.cold_pattern(pat),
                            default.as_ref().map(|expr| self.cold_expr(expr)),
                        )
                    })
                    .collect(),
                rest.as_ref().map(|rest| Box::new(self.cold_pattern(rest))),
            ),
        }
    }

    fn cold_prop_key(&mut self, key: &PropKey) -> PropKey {
        match key {
            PropKey::Static(name) => PropKey::Static(name.clone()),
            PropKey::Computed(expr) => PropKey::Computed(self.cold_expr(expr)),
        }
    }

    fn cold_decorator(&mut self, decorator: &Decorator) -> Decorator {
        Decorator {
            expr: self.cold_expr(&decorator.expr),
            receiver: decorator.receiver.as_ref().map(|expr| self.cold_expr(expr)),
        }
    }

    fn cold_class_key(&mut self, key: &ClassKey) -> ClassKey {
        match key {
            ClassKey::Public(name) => ClassKey::Public(name.clone()),
            ClassKey::Computed(expr) => ClassKey::Computed(self.cold_expr(expr)),
            ClassKey::Private(name) => ClassKey::Private(name.clone()),
        }
    }

    fn cold_class_element(&mut self, element: &ClassElement) -> ClassElement {
        match element {
            ClassElement::Field {
                decorators,
                key,
                init,
                is_static,
                auto,
            } => ClassElement::Field {
                decorators: decorators
                    .iter()
                    .map(|decorator| self.cold_decorator(decorator))
                    .collect(),
                key: self.cold_class_key(key),
                init: init.as_ref().map(|expr| self.cold_expr(expr)),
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
                decorators: decorators
                    .iter()
                    .map(|decorator| self.cold_decorator(decorator))
                    .collect(),
                key: self.cold_class_key(key),
                func: Arc::new(self.cold_func(func)),
                is_static: *is_static,
                kind: *kind,
            },
            ClassElement::StaticBlock(body) => ClassElement::StaticBlock(self.cold_stmts(body)),
        }
    }

    fn cold_class(&mut self, class: &ClassExpr) -> ClassExpr {
        ClassExpr {
            decorators: class
                .decorators
                .iter()
                .map(|decorator| self.cold_decorator(decorator))
                .collect(),
            suspended_scope: None,
            source: class.source.as_ref().map(|source| self.cold_source(source)),
            name: class.name.clone(),
            super_class: class
                .super_class
                .as_ref()
                .map(|expr| Box::new(self.cold_expr(expr))),
            constructor: class
                .constructor
                .as_ref()
                .map(|func| Arc::new(self.cold_func(func))),
            elements: class
                .elements
                .iter()
                .map(|element| self.cold_class_element(element))
                .collect(),
            private_names: class.private_names.clone(),
        }
    }

    fn cold_source(&mut self, source: &FunctionSource) -> FunctionSource {
        FunctionSource {
            origin: self.origin(&source.origin),
            needs_arguments: source.needs_arguments,
            needs_target: source.needs_target,
            may_eval: source.may_eval,
            params_start: source.params_start,
            start: source.start,
            end: source.end,
        }
    }

    fn cold_param(&mut self, param: &ParamSpec) -> ParamSpec {
        ParamSpec {
            pattern: self.cold_pattern(&param.pattern),
            default: param
                .default
                .as_ref()
                .map(|expr| Box::new(self.cold_expr(expr))),
            is_rest: param.is_rest,
        }
    }

    fn cold_func(&mut self, func: &FunctionAst) -> FunctionAst {
        FunctionAst {
            constructor: func.constructor,
            implicit: func.implicit,
            strict: func.strict,
            source: func.source.as_ref().map(|source| self.cold_source(source)),
            name: func.name.clone(),
            params: func.params.iter().map(|param| self.cold_param(param)).collect(),
            body: self.cold_stmts(&func.body),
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
}

enum Task<'a> {
    Expr(&'a JsExpr),
    Stmt(&'a JsStmt),
    ExprOpt(Option<&'a JsExpr>),
    StmtOpt(Option<&'a JsStmt>),
    ArrayElem(&'a ArrayElem),
    PropDef(&'a PropDef),
    PropKey(&'a PropKey),
    PatOpt(Option<&'a BindingPattern>),
    Pat(&'a BindingPattern),
    BlockOpt(Option<&'a [JsStmt]>),
    Block(&'a [JsStmt]),
    DeclPair(&'a BindingPattern, Option<&'a JsExpr>),
    SwitchCase(Option<&'a JsExpr>, &'a [JsStmt]),
    Build(Build),
}

enum Build {
    PrivateIn(String),
    Template {
        parts: Box<[crate::value::JsString]>,
        count: usize,
    },
    TaggedTemplate {
        parts: Arc<TemplateParts>,
        pos: u32,
        count: usize,
    },
    Member {
        prop: String,
        optional: bool,
        pos: u32,
    },
    Index {
        optional: bool,
        pos: u32,
    },
    Call {
        args_count: usize,
        optional: bool,
        pos: u32,
    },
    New {
        args_count: usize,
        pos: u32,
    },
    ElemSingle,
    ElemSpread,
    Array(usize),
    PropPrototype,
    PropSpread,
    PropKeyComputed,
    PropKeyVal {
        kind: MethodKind,
    },
    Object(usize),
    Unary(JsUnaryOp),
    Delete,
    OptionalChain,
    Await,
    Yield(bool),
    Update {
        delta: f64,
        prefix: bool,
    },
    Binary(JsBinOp),
    Ternary,
    Assign {
        op: JsAssignOp,
        infer_name: bool,
        pos: u32,
    },
    DestructureAssign,
    Sequence(usize),
    ExprSome,
    StmtSome,
    With,
    Block(usize),
    StmtList(usize),
    StmtListOpt(usize),
    Labeled(String),
    VarDecl {
        kind: VarKind,
        count: usize,
    },
    DeclPair {
        pattern: BindingPattern,
        has_init: bool,
    },
    If,
    While {
        label: Option<String>,
    },
    DoWhile {
        label: Option<String>,
    },
    For {
        label: Option<String>,
    },
    ForInOf {
        label: Option<String>,
        is_of: bool,
        is_await: bool,
        var_kind: Option<VarKind>,
    },
    Switch(usize),
    SwitchCase {
        has_test: bool,
    },
    Return,
    Throw,
    StmtExpr,
    Try,
}

enum Out {
    Expr(JsExpr),
    Stmt(JsStmt),
    Pat(BindingPattern),
    ArrayElem(ArrayElem),
    PropDef(PropDef),
    PropKey(PropKey),
    ExprOpt(Option<JsExpr>),
    StmtOpt(Option<JsStmt>),
    PatOpt(Option<Box<BindingPattern>>),
    StmtList(Vec<JsStmt>),
    StmtListOpt(Option<Vec<JsStmt>>),
    DeclPair(BindingPattern, Option<JsExpr>),
    Case(Option<JsExpr>, Vec<JsStmt>),
}

fn pop_expr(outs: &mut Vec<Out>) -> JsExpr {
    match outs.pop() {
        Some(Out::Expr(expr)) => expr,
        _ => unreachable!("cold clone expression result"),
    }
}

fn pop_expr_opt(outs: &mut Vec<Out>) -> Option<JsExpr> {
    match outs.pop() {
        Some(Out::ExprOpt(expr)) => expr,
        _ => unreachable!("cold clone optional expression result"),
    }
}

fn pop_exprs(outs: &mut Vec<Out>, count: usize) -> Vec<JsExpr> {
    let start = outs.len() - count;
    outs.drain(start..)
        .map(|out| match out {
            Out::Expr(expr) => expr,
            _ => unreachable!("cold clone expression list result"),
        })
        .collect()
}

fn pop_stmt(outs: &mut Vec<Out>) -> JsStmt {
    match outs.pop() {
        Some(Out::Stmt(stmt)) => stmt,
        _ => unreachable!("cold clone statement result"),
    }
}

fn pop_stmt_opt(outs: &mut Vec<Out>) -> Option<JsStmt> {
    match outs.pop() {
        Some(Out::StmtOpt(stmt)) => stmt,
        _ => unreachable!("cold clone optional statement result"),
    }
}

fn pop_stmts(outs: &mut Vec<Out>, count: usize) -> Vec<JsStmt> {
    let start = outs.len() - count;
    outs.drain(start..)
        .map(|out| match out {
            Out::Stmt(stmt) => stmt,
            _ => unreachable!("cold clone statement list result"),
        })
        .collect()
}

fn pop_array_elems(outs: &mut Vec<Out>, count: usize) -> Vec<ArrayElem> {
    let start = outs.len() - count;
    outs.drain(start..)
        .map(|out| match out {
            Out::ArrayElem(elem) => elem,
            _ => unreachable!("cold clone array element result"),
        })
        .collect()
}

fn pop_prop_key(outs: &mut Vec<Out>) -> PropKey {
    match outs.pop() {
        Some(Out::PropKey(key)) => key,
        _ => unreachable!("cold clone property key result"),
    }
}

fn pop_prop_defs(outs: &mut Vec<Out>, count: usize) -> Vec<PropDef> {
    let start = outs.len() - count;
    outs.drain(start..)
        .map(|out| match out {
            Out::PropDef(def) => def,
            _ => unreachable!("cold clone property definition result"),
        })
        .collect()
}

fn pop_stmt_list(outs: &mut Vec<Out>) -> Vec<JsStmt> {
    match outs.pop() {
        Some(Out::StmtList(list)) => list,
        _ => unreachable!("cold clone statement list result"),
    }
}

fn pop_stmt_list_opt(outs: &mut Vec<Out>) -> Option<Vec<JsStmt>> {
    match outs.pop() {
        Some(Out::StmtListOpt(list)) => list,
        _ => unreachable!("cold clone optional statement list result"),
    }
}

fn pop_pat(outs: &mut Vec<Out>) -> BindingPattern {
    match outs.pop() {
        Some(Out::Pat(pattern)) => pattern,
        _ => unreachable!("cold clone pattern result"),
    }
}

fn pop_pat_opt(outs: &mut Vec<Out>) -> Option<Box<BindingPattern>> {
    match outs.pop() {
        Some(Out::PatOpt(pattern)) => pattern,
        _ => unreachable!("cold clone optional pattern result"),
    }
}

fn pop_decl_pairs(outs: &mut Vec<Out>, count: usize) -> Vec<(BindingPattern, Option<JsExpr>)> {
    let start = outs.len() - count;
    outs.drain(start..)
        .map(|out| match out {
            Out::DeclPair(pattern, init) => (pattern, init),
            _ => unreachable!("cold clone declaration result"),
        })
        .collect()
}

fn pop_cases(outs: &mut Vec<Out>, count: usize) -> Vec<(Option<JsExpr>, Vec<JsStmt>)> {
    let start = outs.len() - count;
    outs.drain(start..)
        .map(|out| match out {
            Out::Case(test, body) => (test, body),
            _ => unreachable!("cold clone switch case result"),
        })
        .collect()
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
