//! Compiler from `FunctionAst` to v2 register bytecode.
//!
//! The subset compiled in this PR is deliberately small; everything outside
//! it rejects the whole function (see [`Reject`]) so the AST interpreter
//! always runs it complete — never a partially compiled prefix. Supported:
//!
//! - simple identifier parameters, locals and `let`/`const`/`var` bindings
//!   with TDZ and const-write checks (no captures: nested functions and
//!   declarations are rejected, so nothing can capture a local);
//! - literals: numbers, strings, booleans, `null`, `undefined`, plain
//!   `key: value` object literals and single-element array literals;
//! - identifiers: locals in registers; outer and global names through the
//!   runtime bridge;
//! - unary/binary operations, assignments, compound assignments, `++`/`--`;
//! - `if`, `while`, `do..while`, classic `for`, `break`/`continue` with
//!   labels, blocks, `return`;
//! - calls: v2 → v2 and v2 → anything else through the bridge;
//! - property reads/writes through the bridge (no inline caches yet).
//!
//! Registers follow a stack discipline inside expressions: each operand
//! compiles into a fresh slot above its parent, and slot numbers never get
//! reused for two declarations, mirroring the quick tier's rule.

use super::bytecode::*;
use crate::ast::{
    ArrayElem, BindingPattern, CallExpr, ForStmt, FunctionAst, JsAssignOp, JsBinOp, JsExpr,
    JsStmt, JsUnaryOp, MemberIc, NO_POS, PropDef, PropKey, SwitchStmt, VarKind,
};
use crate::value::fxhash::{fx_hash_map, FxHashMap};
use crate::value::JsString;
use std::sync::Arc;

/// Compile a function body into v2 bytecode, or reject it with a reason.
pub fn compile(ast: &FunctionAst) -> Build<Arc<V2Function>> {
    if ast.is_generator || ast.is_async {
        return Err(Reject::Coroutine);
    }
    if ast.constructor.is_some() {
        return Err(Reject::Constructor);
    }
    if !ast.simple_params {
        return Err(Reject::Parameters);
    }
    let source = match &ast.source {
        Some(s) if s.end.saturating_sub(s.start) <= MAX_SOURCE => s,
        Some(_) => return Err(Reject::Limit),
        None => return Err(Reject::NoSource),
    };
    if ast.params.len() > MAX_PARAMS {
        return Err(Reject::Limit);
    }

    let mut b = Builder {
        names: Vec::new(),
        lexical: Vec::new(),
        next_reg: 0,
        regs_used: 0,
        temps_base: 0,
        code: Vec::new(),
        nums: Vec::new(),
        num_idx: fx_hash_map(),
        strs: Vec::new(),
        str_idx: fx_hash_map(),
        lit_idx: fx_hash_map(),
        src_map: Vec::new(),
        const_words: Vec::new(),
        loops: Vec::new(),
        ic_count: 0,
        exc_handlers: Vec::new(),
        strict: ast.strict,
    };
    for param in &ast.params {
        let BindingPattern::Ident(name) = &param.pattern else {
            return Err(Reject::Parameters);
        };
        if param.default.is_some() || param.is_rest {
            return Err(Reject::Parameters);
        }
        if name == "arguments" {
            return Err(Reject::DynamicScope);
        }
        b.declare(name, DeclKind::Var)?;
    }
    // Function-scoped `var`s are visible from the first statement on, so
    // their registers exist before any expression temp is handed out.
    for stmt in &ast.body {
        b.declare_vars(stmt, 0)?;
    }
    b.temps_base = b.next_reg;
    b.block_body(&ast.body)?;
    // Implicit `return undefined` for reachable fallthrough paths. Appended
    // unconditionally: branch/patch targets (`end`) point past the body, so
    // a trailing `Ret` alone does not prove the path is unreachable
    // (`if (x) return 1` falls through the false branch to the epilogue).
    {
        let r = b.temp()?;
        b.emit(NO_POS, Inst::new1(Op::LoadUndef, r));
        b.emit(NO_POS, Inst::new1(Op::Ret, r));
    }
    let num_registers = b.regs_used;
    let num_lexical = b.lexical.len() as u8;
    let member_ics = (0..b.ic_count).map(|_| MemberIc::new()).collect();
    Ok(Arc::new(V2Function {
        name: JsString::from(ast.name.as_deref().unwrap_or("")),
        code: b.code,
        nums: b.nums,
        strs: b.strs,
        member_ics,
        exc_handlers: b.exc_handlers,
        num_registers,
        num_params: ast.params.len() as u8,
        num_lexical,
        const_bits: b.const_words,
        src_map: b.src_map,
        source_len: source.end - source.start,
    }))
}

const MAX_PARAMS: usize = 250;
const MAX_DEPTH: usize = 64;
/// Margin of instructions a single compile step may emit before the
/// statement/expression entry checks fire again.
const INST_MARGIN: usize = 16;

#[derive(Clone, Copy, PartialEq)]
enum DeclKind {
    Var,
    Let,
    Const,
}

struct LoopCtx<'a> {
    /// Labels bound to this loop/switch, outermost first.
    labels: Vec<&'a str>,
    /// True for `switch` frames (targetable by `break`, skipped by `continue`).
    is_switch: bool,
    /// Fixed continue target (loop head or step); `None` while that spot is
    /// still unknown (for/do-while) — patched by `finish_loop` afterwards.
    continue_at: Option<u16>,
    /// Jump instructions waiting for the loop/switch exit.
    break_patches: Vec<usize>,
    /// Jump instructions waiting for the continue target.
    continue_patches: Vec<usize>,
}

struct Builder<'a> {
    /// Lexical name → register, innermost scope last (compile-time only).
    names: Vec<(&'a str, u8)>,
    /// Registers that carry a TDZ mark (each `let`/`const` declaration).
    lexical: Vec<u8>,
    next_reg: u8,
    /// High-water mark of register indices ever reserved; the final value
    /// becomes `num_registers` (the temp cursor gets reset per statement,
    /// so it alone is not an allocation count).
    regs_used: u8,
    /// First free temp register: everything below belongs to declarations.
    temps_base: u8,
    code: Vec<Inst>,
    nums: Vec<f64>,
    num_idx: FxHashMap<u64, u16>,
    strs: Vec<JsString>,
    str_idx: FxHashMap<Box<str>, u16>,
    /// Hash → slot candidates for string literals (exact-content dedup).
    lit_idx: FxHashMap<u64, Vec<u16>>,
    src_map: Vec<(u32, u32)>,
    const_words: Vec<u64>,
    loops: Vec<LoopCtx<'a>>,
    ic_count: u16,
    exc_handlers: Vec<ExcHandler>,
    strict: bool,
}

/// Sentinel in the call-op hint slot meaning `<expr>` (no simple name),
/// matching the AST path's message for unnamed callees.
const HINT_EXPR: u16 = u16::MAX;

impl<'a> Builder<'a> {
    // --- infrastructure ---------------------------------------------------

    fn temp(&mut self) -> Build<u8> {
        let r = self.next_reg;
        if r >= MAX_REGISTERS {
            return Err(Reject::Limit);
        }
        self.next_reg += 1;
        self.regs_used = self.regs_used.max(self.next_reg);
        Ok(r)
    }


    /// Account for a register written by an explicit destination (call
    /// callees, compound-assign reads): raises the temp cursor and the
    /// final `regs_used` high-water mark.
    fn use_reg(&mut self, r: u8) {
        self.next_reg = self.next_reg.max(r.saturating_add(1));
        self.regs_used = self.regs_used.max(r.saturating_add(1));
    }

    /// Private names route through the runtime's private-element machinery,
    /// which the plain property bridge does not implement yet.
    fn reject_private(prop: &str) -> Build<()> {
        if prop.starts_with('#') {
            return Err(Reject::DynamicScope);
        }
        Ok(())
    }
    fn emit(&mut self, pos: u32, inst: Inst) {
        if pos != NO_POS {
            self.src_map.push((self.code.len() as u32, pos));
        }
        self.code.push(inst);
    }

    fn here(&self) -> u16 {
        self.code.len() as u16
    }

    fn near_inst_limit(&self) -> bool {
        self.code.len() + INST_MARGIN >= MAX_INSTS
    }

    fn patch_jump(&mut self, at: usize, op: Op, target: u16) {
        self.code[at] = Inst::jump(op, target);
    }

    fn patch_branch(&mut self, at: usize, op: Op, cond: u8, target: u16) {
        self.code[at] = Inst::branch(op, cond, target);
    }

    fn alloc_ic_u16(&mut self) -> u16 {
        if self.ic_count < u16::MAX {
            let id = self.ic_count;
            self.ic_count += 1;
            id
        } else {
            HINT_EXPR
        }
    }

    fn alloc_ic_u8(&mut self) -> u8 {
        if (self.ic_count as usize) < u8::MAX as usize {
            let id = self.ic_count as u8;
            self.ic_count += 1;
            id
        } else {
            u8::MAX
        }
    }

    fn str_idx(&mut self, s: &str) -> Build<u16> {
        if let Some(&i) = self.str_idx.get(s) {
            return Ok(i);
        }
        if self.strs.len() >= MAX_CONSTS {
            return Err(Reject::Limit);
        }
        let i = self.strs.len() as u16;
        self.strs.push(JsString::from(s));
        self.str_idx.insert(Box::from(s), i);
        Ok(i)
    }

    /// String-literal pool entry from a `JsString`: stores the ORIGINAL
    /// value (including ill-formed `Wide` storage with lone surrogates) and
    /// dedupes by exact content hash, so `"\uD800"` never degrades to its
    /// lossy UTF-8 view the way a `&str` key would.
    fn str_idx_js(&mut self, s: &JsString) -> Build<u16> {
        let hash = crate::v2::value::js_string_hash(s);
        if let Some(candidates) = self.lit_idx.get(&hash) {
            for &i in candidates {
                if &self.strs[i as usize] == s {
                    return Ok(i);
                }
            }
        }
        if self.strs.len() >= MAX_CONSTS {
            return Err(Reject::Limit);
        }
        let i = self.strs.len() as u16;
        self.strs.push(s.clone());
        self.lit_idx.entry(hash).or_default().push(i);
        Ok(i)
    }

    fn num_idx(&mut self, n: f64) -> Build<u16> {
        let bits = n.to_bits();
        if let Some(&i) = self.num_idx.get(&bits) {
            return Ok(i);
        }
        if self.nums.len() >= MAX_CONSTS {
            return Err(Reject::Limit);
        }
        let i = self.nums.len() as u16;
        self.nums.push(n);
        self.num_idx.insert(bits, i);
        Ok(i)
    }

    fn mark_const(&mut self, reg: u8) {
        let i = reg as usize;
        if self.const_words.len() <= i >> 6 {
            self.const_words.resize((i >> 6) + 1, 0);
        }
        self.const_words[i >> 6] |= 1 << (i & 63);
    }

    // --- declarations -----------------------------------------------------

    fn local(&self, name: &str) -> Option<u8> {
        self.names
            .iter()
            .rev()
            .find(|(n, _)| *n == name)
            .map(|&(_, r)| r)
    }

    fn declare(&mut self, name: &'a str, kind: DeclKind) -> Build<u8> {
        if kind != DeclKind::Var {
            // Lexical registers must never come from the recycled temp
            // range: loop conditions re-evaluate every iteration and their
            // temporaries occupy (and overwrite) recycled slots, so a
            // lexical binding placed there would take a TDZ mark and then
            // be written by condition operands (`continue` skips its
            // initialization, leaving the mark set). Fresh registers above
            // the high-water mark stay out of every re-evaluated path.
            self.next_reg = self.next_reg.max(self.regs_used);
            self.temps_base = self.temps_base.max(self.next_reg);
        }
        let reg = self.temp()?;
        self.names.push((name, reg));
        // Declarations made mid-body (nested `let`/`const`) must lift the
        // temp base: a `reset_temps` to a stale base would hand the new
        // declaration's register out as a temp and corrupt it.
        self.temps_base = self.next_reg;
        match kind {
            DeclKind::Var => {}
            DeclKind::Let => {
                self.lexical.push(reg);
                self.emit(NO_POS, Inst::new1(Op::TdzMark, reg));
            }
            DeclKind::Const => {
                self.lexical.push(reg);
                self.mark_const(reg);
                self.emit(NO_POS, Inst::new1(Op::TdzMark, reg));
            }
        }
        Ok(reg)
    }

    /// Pre-declare function-scoped `var` bindings (recursively), so a var
    /// declared in a nested block resolves to its register everywhere.
    fn declare_vars(&mut self, stmt: &'a JsStmt, depth: usize) -> Build<()> {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        match stmt {
            JsStmt::VarDecl {
                kind: VarKind::Var,
                decls,
            } => {
                for (pat, _) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return Err(Reject::Pattern);
                    };
                    if name == "arguments" {
                        return Err(Reject::DynamicScope);
                    }
                    if self.local(name).is_none() {
                        self.declare(name, DeclKind::Var)?;
                    }
                }
            }
            JsStmt::Block(body) => {
                for s in body {
                    self.declare_vars(s, depth + 1)?;
                }
            }
            JsStmt::Labeled(_, body) => self.declare_vars(body, depth + 1)?,
            JsStmt::If(i) => {
                self.declare_vars(&i.then_branch, depth + 1)?;
                if let Some(e) = &i.else_branch {
                    self.declare_vars(e, depth + 1)?;
                }
            }
            JsStmt::While(w) => self.declare_vars(&w.body, depth + 1)?,
            JsStmt::DoWhile(d) => self.declare_vars(&d.body, depth + 1)?,
            JsStmt::For(f) => {
                if let Some(init) = &f.init {
                    self.declare_vars(init, depth + 1)?;
                }
                self.declare_vars(&f.body, depth + 1)?;
            }
            JsStmt::Try(t) => {
                for s in &t.try_block {
                    self.declare_vars(s, depth + 1)?;
                }
                if let Some(c) = &t.catch_block {
                    for s in c {
                        self.declare_vars(s, depth + 1)?;
                    }
                }
                if let Some(f) = &t.finally_block {
                    for s in f {
                        self.declare_vars(s, depth + 1)?;
                    }
                }
            }
            JsStmt::Switch(sw) => {
                for (_, body) in &sw.cases {
                    for s in body {
                        self.declare_vars(s, depth + 1)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Declare the `let`/`const` bindings of one block (direct children only)
    /// and emit their TDZ marks at block entry.
    fn enter_scope(&mut self, list: &'a [JsStmt]) -> Build<usize> {
        let mark = self.names.len();
        for stmt in list {
            if let JsStmt::VarDecl {
                kind: kind @ (VarKind::Let | VarKind::Const),
                decls,
            } = stmt
            {
                for (pat, _) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return Err(Reject::Pattern);
                    };
                    let kind = if *kind == VarKind::Const {
                        DeclKind::Const
                    } else {
                        DeclKind::Let
                    };
                    self.declare(name, kind)?;
                }
            }
        }
        Ok(mark)
    }

    // --- statements -------------------------------------------------------

    /// The function body: declarations live on the function scope itself.
    fn block_body(&mut self, list: &'a [JsStmt]) -> Build<()> {
        let mark = self.enter_scope(list)?;
        for stmt in list {
            self.stmt(stmt, 0)?;
        }
        self.names.truncate(mark);
        Ok(())
    }

    fn block(&mut self, list: &'a [JsStmt], depth: usize) -> Build<()> {
        let mark = self.enter_scope(list)?;
        for stmt in list {
            self.stmt(stmt, depth + 1)?;
        }
        self.names.truncate(mark);
        Ok(())
    }

    fn stmt(&mut self, stmt: &'a JsStmt, depth: usize) -> Build<()> {
        if depth >= MAX_DEPTH || self.near_inst_limit() {
            return Err(Reject::Limit);
        }
        self.emit(NO_POS, Inst::new1(Op::Check, 0));
        match stmt {
            JsStmt::Empty | JsStmt::Strict => {}
            JsStmt::Block(list) => self.block(list, depth)?,
            JsStmt::Expr(e) => {
                self.expr(e)?;
            }
            JsStmt::VarDecl { kind, decls } if !kind.resource() => {
                for (pat, init) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return Err(Reject::Pattern);
                    };
                    let reg = self.local(name).ok_or(Reject::Pattern)?;
                    let is_const = *kind == VarKind::Const;
                    let is_lexical = *kind == VarKind::Let || is_const;
                    match init {
                        Some(value) => {
                            let slot = self.expr(value)?;
                            if is_lexical {
                                self.emit(NO_POS, Inst::new1(Op::TdzClear, reg));
                            }
                            self.emit(NO_POS, Inst::new2(Op::Move, reg, slot));
                        }
                        None => {
                            if is_const {
                                return Err(Reject::Pattern);
                            }
                            // `var x;` keeps whatever the function-scoped
                            // register holds; `let x;` initializes to
                            // undefined right here.
                            if is_lexical {
                                let slot = self.temp()?;
                                self.emit(NO_POS, Inst::new1(Op::LoadUndef, slot));
                                self.emit(NO_POS, Inst::new1(Op::TdzClear, reg));
                                self.emit(NO_POS, Inst::new2(Op::Move, reg, slot));
                            }
                        }
                    }
                }
            }
            JsStmt::If(i) => {
                let cond = self.expr(&i.cond)?;
                let branch = self.code.len();
                self.emit(NO_POS, Inst::branch(Op::JmpIfFalse, cond, 0));
                self.stmt(&i.then_branch, depth + 1)?;
                if let Some(else_branch) = &i.else_branch {
                    let jump = self.code.len();
                    self.emit(NO_POS, Inst::jump(Op::Jmp, 0));
                    let else_at = self.here();
                    self.patch_branch(branch, Op::JmpIfFalse, cond, else_at);
                    self.stmt(else_branch, depth + 1)?;
                    let end = self.here();
                    self.patch_jump(jump, Op::Jmp, end);
                } else {
                    let end = self.here();
                    self.patch_branch(branch, Op::JmpIfFalse, cond, end);
                }
            }
            JsStmt::While(w) => {
                let start = self.here();
                let cond = self.expr(&w.cond)?;
                let branch = self.code.len();
                self.emit(NO_POS, Inst::branch(Op::JmpIfFalse, cond, 0));
                let exit = self.loop_body(w.label.as_deref(), &w.body, depth, Some(start))?;
                self.emit(NO_POS, Inst::jump(Op::JmpBack, start));
                let end = self.here();
                self.patch_branch(branch, Op::JmpIfFalse, cond, end);
                self.finish_loop(exit, None, end);
            }
            JsStmt::DoWhile(d) => {
                let start = self.here();
                let exit = self.loop_body(d.label.as_deref(), &d.body, depth, None)?;
                let cond_at = self.here();
                let cond = self.expr(&d.cond)?;
                self.emit(NO_POS, Inst::branch(Op::JmpBackIf, cond, start));
                let end = self.here();
                self.finish_loop(exit, Some(cond_at), end);
            }
            JsStmt::For(f) => self.for_stmt(f, depth, None)?,
            JsStmt::Break(label) => self.transfer(label.as_deref(), false)?,
            JsStmt::Continue(label) => self.transfer(label.as_deref(), true)?,
            JsStmt::Return(Some(e)) => {
                // Strict tail calls must not grow the stack: the AST tier
                // routes them through the invocation trampoline, and the v2
                // frame stack has no tail-call handling yet (next PR), so a
                // call-shaped strict return declines compilation instead of
                // trading observable RangeError behavior for recursion.
                if self.strict && tail_call_shape(e) {
                    return Err(Reject::Call);
                }
                let slot = self.expr(e)?;
                self.emit(NO_POS, Inst::new1(Op::Ret, slot));
            }
            JsStmt::Return(None) => {
                let slot = self.temp()?;
                self.emit(NO_POS, Inst::new1(Op::LoadUndef, slot));
                self.emit(NO_POS, Inst::new1(Op::Ret, slot));
            }
            JsStmt::Labeled(label, inner) => {
                // Only loops carry labels in this PR; `label: {}` rejects.
                match inner.as_ref() {
                    JsStmt::While(w) => {
                        let start = self.here();
                        let cond = self.expr(&w.cond)?;
                        let branch = self.code.len();
                        self.emit(NO_POS, Inst::branch(Op::JmpIfFalse, cond, 0));
                        let exit = self.loop_body_labels(
                            &[label.as_str()],
                            &w.body,
                            depth,
                            Some(start),
                        )?;
                        self.emit(NO_POS, Inst::jump(Op::JmpBack, start));
                        let end = self.here();
                        self.patch_branch(branch, Op::JmpIfFalse, cond, end);
                        self.finish_loop(exit, None, end);
                    }
                    JsStmt::DoWhile(d) => {
                        let start = self.here();
                        let exit = self.loop_body_labels(
                            &[label.as_str()],
                            &d.body,
                            depth,
                            None,
                        )?;
                        let cond_at = self.here();
                        let cond = self.expr(&d.cond)?;
                        self.emit(NO_POS, Inst::branch(Op::JmpBackIf, cond, start));
                        let end = self.here();
                        self.finish_loop(exit, Some(cond_at), end);
                    }
                    JsStmt::For(f) => self.for_stmt(f, depth, Some(label.as_str()))?,
                    JsStmt::Switch(sw) => self.switch_stmt(sw, depth, Some(label.as_str()))?,
                    _ => return Err(Reject::Statement),
                }
            }
            JsStmt::Throw(e) => {
                let slot = self.expr(e)?;
                self.emit(NO_POS, Inst::new1(Op::Throw, slot));
            }
            JsStmt::Try(t) => {
                if t.finally_block.is_some() {
                    return Err(Reject::Try);
                }
                let Some(cb) = &t.catch_block else {
                    return Err(Reject::Try);
                };
                let catch_name = match &t.catch_param {
                    None => None,
                    Some(pat) => match pat.as_ref() {
                        BindingPattern::Ident(name) => {
                            if has_var_named(cb, name) {
                                return Err(Reject::Try);
                            }
                            Some(name.as_str())
                        }
                        _ => return Err(Reject::Pattern),
                    },
                };
                let try_start = self.here();
                self.block(&t.try_block, depth)?;
                let try_end = self.here();
                let after_jmp = self.code.len();
                self.emit(NO_POS, Inst::jump(Op::Jmp, 0));
                let catch_target = self.here();
                let mark = self.names.len();
                let (catch_reg, clear_tdz) = match catch_name {
                    Some(name) => {
                        self.next_reg = self.next_reg.max(self.regs_used);
                        self.temps_base = self.temps_base.max(self.next_reg);
                        let reg = self.temp()?;
                        self.temps_base = self.next_reg;
                        self.names.push((name, reg));
                        self.lexical.push(reg);
                        (reg, true)
                    }
                    None => (u8::MAX, false),
                };
                self.block(cb, depth)?;
                self.names.truncate(mark);
                let end = self.here();
                self.patch_jump(after_jmp, Op::Jmp, end);
                self.exc_handlers.push(ExcHandler {
                    start: try_start,
                    end: try_end,
                    target: catch_target,
                    catch_reg,
                    clear_tdz,
                });
            }
            JsStmt::Switch(sw) => self.switch_stmt(sw, depth, None)?,
            JsStmt::ForInOf(_) => return Err(Reject::ForInOf),
            JsStmt::With(_) => return Err(Reject::DynamicScope),
            JsStmt::FuncDecl(_) | JsStmt::ClassDecl(_) => return Err(Reject::Closure),
            _ => return Err(Reject::Statement),
        }
        self.reset_temps();
        Ok(())
    }

    /// Classic `for`, optionally carrying an extra label from a `Labeled`
    /// wrapper (the statement's own label is picked up as well).
    fn for_stmt(&mut self, f: &'a ForStmt, depth: usize, extra: Option<&'a str>) -> Build<()> {
        let scope = self.names.len();
        match &f.init {
            Some(JsStmt::VarDecl { kind, decls }) if !kind.resource() => {
                // Loop-scoped `let`/`const` (per-iteration copies are
                // unobservable here because closures reject compilation).
                // Two passes: every binding is declared (and TDZ-marked)
                // BEFORE any initializer runs, so `for (let a=b, b=2;;)`
                // resolves `b` to the new TDZ binding, not to an outer one.
                let mut pending: Vec<(u8, Option<&'a JsExpr>, bool)> = Vec::new();
                for (pat, init) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return Err(Reject::Pattern);
                    };
                    let kind = match kind {
                        VarKind::Const => DeclKind::Const,
                        VarKind::Var => DeclKind::Var,
                        _ => DeclKind::Let,
                    };
                    let reg = match self.local(name) {
                        Some(r) if kind == DeclKind::Var => r,
                        _ => self.declare(name, kind)?,
                    };
                    pending.push((reg, init.as_ref(), kind != DeclKind::Var));
                }
                for (reg, init, lexical) in pending {
                    match init {
                        Some(value) => {
                            let slot = self.expr(value)?;
                            if lexical {
                                self.emit(NO_POS, Inst::new1(Op::TdzClear, reg));
                            }
                            self.emit(NO_POS, Inst::new2(Op::Move, reg, slot));
                        }
                        None if lexical => {
                            // `for (let i;;)` — the binding initializes to
                            // undefined right at the loop head.
                            let slot = self.temp()?;
                            self.emit(NO_POS, Inst::new1(Op::LoadUndef, slot));
                            self.emit(NO_POS, Inst::new1(Op::TdzClear, reg));
                            self.emit(NO_POS, Inst::new2(Op::Move, reg, slot));
                        }
                        None => {}
                    }
                }
            }
            Some(init) => self.stmt(init, depth + 1)?,
            None => {}
        }
        let start = self.here();
        let branch = match &f.cond {
            Some(cond) => {
                let r = self.expr(cond)?;
                let at = self.code.len();
                self.emit(NO_POS, Inst::branch(Op::JmpIfFalse, r, 0));
                Some(at)
            }
            None => None,
        };
        let mut labels: Vec<&'a str> = Vec::new();
        if let Some(l) = f.label.as_deref() {
            labels.push(l);
        }
        if let Some(l) = extra {
            labels.push(l);
        }
        // `continue` in a `for` must reach the step: defer the target to
        // `finish_loop` (the head would skip the increment and loop forever).
        let body = self.loop_body_labels(&labels, &f.body, depth, None)?;
        // Continue jumps land on the step; without a step, on the head.
        let cont_at = self.here();
        if let Some(step) = &f.step {
            self.expr(step)?;
        }
        self.emit(NO_POS, Inst::jump(Op::JmpBack, start));
        let end = self.here();
        if let Some(at) = branch {
            let cond_reg = self.code[at].a();
            self.patch_branch(at, Op::JmpIfFalse, cond_reg, end);
        }
        self.finish_loop(body, Some(cont_at), end);
        self.names.truncate(scope);
        Ok(())
    }

    /// Compile a loop body, pushing a loop context for break/continue.
    /// `head` is the fixed continue target when the loop has no step.
    fn loop_body(
        &mut self,
        label: Option<&'a str>,
        body: &'a JsStmt,
        depth: usize,
        head: Option<u16>,
    ) -> Build<LoopCtx<'a>> {
        let labels: Vec<&'a str> = label.into_iter().collect();
        self.loop_body_labels(&labels, body, depth, head)
    }

    fn switch_stmt(&mut self, sw: &'a SwitchStmt, depth: usize, label: Option<&'a str>) -> Build<()> {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        // Discriminant evaluates in the outer lexical environment before the
        // switch block's shared lexical scope is created (ECMA-262 §14.12.4).
        self.next_reg = self.next_reg.max(self.regs_used);
        self.temps_base = self.temps_base.max(self.next_reg);
        let disc = self.temp()?;
        self.expr_at(&sw.discriminant, disc)?;
        self.temps_base = disc + 1;
        self.next_reg = disc + 1;

        let mark = self.names.len();
        for (_, body) in &sw.cases {
            for stmt in body {
                if let JsStmt::VarDecl {
                    kind: kind @ (VarKind::Let | VarKind::Const),
                    decls,
                } = stmt
                {
                    for (pat, _) in decls {
                        let BindingPattern::Ident(name) = pat else {
                            return Err(Reject::Pattern);
                        };
                        let kind = if *kind == VarKind::Const {
                            DeclKind::Const
                        } else {
                            DeclKind::Let
                        };
                        self.declare(name, kind)?;
                    }
                }
            }
        }

        let mut case_patches: Vec<(usize, u8, usize)> = Vec::new();
        let mut default_idx: Option<usize> = None;
        for (i, (test_opt, _)) in sw.cases.iter().enumerate() {
            if let Some(test) = test_opt {
                let t = self.expr(test)?;
                let cmp = self.temp()?;
                self.emit(NO_POS, Inst::new3(Op::Seq, cmp, disc, t));
                let patch = self.code.len();
                self.emit(NO_POS, Inst::branch(Op::JmpIfTrue, cmp, 0));
                case_patches.push((i, cmp, patch));
                self.reset_temps();
            } else {
                default_idx = Some(i);
            }
        }
        let default_patch = self.code.len();
        self.emit(NO_POS, Inst::jump(Op::Jmp, 0));

        let labels: Vec<&'a str> = label.into_iter().collect();
        self.loops.push(LoopCtx {
            labels,
            is_switch: true,
            continue_at: None,
            break_patches: Vec::new(),
            continue_patches: Vec::new(),
        });
        let mut case_targets = vec![0u16; sw.cases.len()];
        for (i, (_, body)) in sw.cases.iter().enumerate() {
            case_targets[i] = self.here();
            for stmt in body {
                self.stmt(stmt, depth + 1)?;
            }
        }
        let ctx = self.loops.pop().expect("switch context");
        let end = self.here();

        for (i, cmp, patch) in case_patches {
            self.patch_branch(patch, Op::JmpIfTrue, cmp, case_targets[i]);
        }
        let def_target = default_idx.map_or(end, |i| case_targets[i]);
        self.patch_jump(default_patch, Op::Jmp, def_target);
        for at in ctx.break_patches {
            self.patch_jump(at, Op::Jmp, end);
        }
        self.names.truncate(mark);
        Ok(())
    }

    fn loop_body_labels(
        &mut self,
        labels: &[&'a str],
        body: &'a JsStmt,
        depth: usize,
        head: Option<u16>,
    ) -> Build<LoopCtx<'a>> {
        self.loops.push(LoopCtx {
            labels: labels.to_vec(),
            is_switch: false,
            continue_at: head,
            break_patches: Vec::new(),
            continue_patches: Vec::new(),
        });
        self.stmt(body, depth + 1)?;
        Ok(self.loops.pop().expect("loop context"))
    }

    /// Patch break/continue sites once the exit (and continue) targets exist.
    fn finish_loop(&mut self, mut ctx: LoopCtx<'a>, cont_at: Option<u16>, end: u16) {
        let cont = cont_at.or(ctx.continue_at).expect("continue target exists");
        for at in ctx.continue_patches.drain(..) {
            self.patch_jump(at, Op::JmpBack, cont);
        }
        for at in ctx.break_patches.drain(..) {
            self.patch_jump(at, Op::Jmp, end);
        }
    }

    fn transfer(&mut self, label: Option<&str>, is_continue: bool) -> Build<()> {
        // An explicit label searches outward; plain break binds to the
        // innermost loop or switch, plain continue skips switches.
        let mut found = None;
        for (i, ctx) in self.loops.iter().enumerate().rev() {
            let hit = match label {
                Some(name) => ctx.labels.iter().any(|l| *l == name),
                None => !is_continue || !ctx.is_switch,
            };
            if hit {
                found = Some(i);
                break;
            }
        }
        let Some(i) = found else {
            return Err(Reject::Statement);
        };
        if is_continue && self.loops[i].is_switch {
            return Err(Reject::Statement);
        }
        if is_continue {
            let known = self.loops[i].continue_at;
            match known {
                Some(at) => self.emit(NO_POS, Inst::jump(Op::JmpBack, at)),
                None => {
                    let at = self.code.len();
                    self.emit(NO_POS, Inst::jump(Op::JmpBack, 0));
                    self.loops[i].continue_patches.push(at);
                }
            }
        } else {
            let at = self.code.len();
            self.emit(NO_POS, Inst::jump(Op::Jmp, 0));
            self.loops[i].break_patches.push(at);
        }
        Ok(())
    }

    fn reset_temps(&mut self) {
        self.next_reg = self.temps_base;
    }

    // --- expressions ------------------------------------------------------

    /// Compile `e`, returning the register that holds its value.
    fn expr(&mut self, e: &'a JsExpr) -> Build<u8> {
        let slot = self.next_reg;
        self.expr_at(e, slot)?;
        Ok(slot)
    }

    /// Compile `e` with its value landing exactly in `slot`; operand temps
    /// allocate above it. Used to lay out consecutive call/array arguments.
    fn expr_at(&mut self, e: &'a JsExpr, slot: u8) -> Build<()> {
        if slot >= MAX_REGISTERS {
            return Err(Reject::Limit);
        }
        self.next_reg = self.next_reg.max(slot + 1);
        self.regs_used = self.regs_used.max(self.next_reg);
        self.expr_into(e, slot, 0)
    }

    fn expr_into(&mut self, e: &'a JsExpr, slot: u8, depth: usize) -> Build<()> {
        if depth >= MAX_DEPTH || self.near_inst_limit() {
            return Err(Reject::Limit);
        }
        match e {
            JsExpr::Number(n) => {
                // Whole numbers inside the smi range encode inline.
                if crate::v2::value::f64_is_smi(*n) {
                    self.emit(NO_POS, Inst::new_imm(Op::LoadSmi, slot, *n as i32));
                } else {
                    let i = self.num_idx(*n)?;
                    self.emit(NO_POS, Inst::new_w(Op::LoadNum, slot, i));
                }
            }
            JsExpr::Str(s) => {
                let i = self.str_idx_js(s)?;
                self.emit(NO_POS, Inst::new_w(Op::LoadStr, slot, i));
            }
            JsExpr::Bool(b) => {
                self.emit(NO_POS, Inst::new2(Op::LoadBool, slot, if *b { 1 } else { 0 }));
            }
            JsExpr::Null => self.emit(NO_POS, Inst::new1(Op::LoadNull, slot)),
            JsExpr::Undefined => self.emit(NO_POS, Inst::new1(Op::LoadUndef, slot)),
            JsExpr::This => self.emit(NO_POS, Inst::new1(Op::This, slot)),
            JsExpr::Ident(name) => {
                if matches!(name.as_str(), "eval" | "arguments") {
                    return Err(Reject::DynamicScope);
                }
                match self.local(name) {
                    Some(reg) => {
                        // A fresh slot copy so operators never write a local
                        // through an in-place destination; Move performs the
                        // TDZ read check.
                        self.emit(name.pos, Inst::new2(Op::Move, slot, reg));
                    }
                    None => {
                        // Outer or global name through the runtime bridge.
                        let i = self.str_idx(name)?;
                        self.emit(name.pos, Inst::new_w(Op::NameGet, slot, i));
                    }
                }
            }
            JsExpr::Unary(op, inner) => {
                // `typeof x` must not resolve x (undeclared names report
                // "undefined" instead of throwing); the runtime has no
                // non-throwing name probe yet, so unknown names fall back
                // to the AST path (locals and TDZ names keep v2 semantics).
                if *op == JsUnaryOp::Typeof
                    && let JsExpr::Ident(name) = &**inner
                    && self.local(name).is_none()
                {
                    return Err(Reject::Expression);
                }
                let v = self.expr(inner)?;
                self.emit(NO_POS, Inst::new3(Op::Un, slot, v, *op as u8));
                self.next_reg = slot + 1;
            }
            JsExpr::Binary(op, l, r) => {
                let short_op = match op {
                    JsBinOp::And => Some(Op::JmpIfFalse),
                    JsBinOp::Or => Some(Op::JmpIfTrue),
                    JsBinOp::Nullish => Some(Op::JmpIfNotNullish),
                    _ => None,
                };
                if let Some(jmp) = short_op {
                    self.expr_at(l, slot)?;
                    let branch = self.code.len();
                    self.emit(NO_POS, Inst::branch(jmp, slot, 0));
                    self.next_reg = slot + 1;
                    self.expr_at(r, slot)?;
                    let end = self.here();
                    self.patch_branch(branch, jmp, slot, end);
                    self.next_reg = slot + 1;
                    return Ok(());
                }
                let la = self.expr(l)?;
                let lb = self.expr(r)?;
                self.emit(NO_POS, arith_inst(*op, slot, la, lb));
                self.next_reg = la + 1;
            }
            JsExpr::Assign {
                op,
                pos,
                target,
                value,
                ..
            } => self.assign(*op, *pos, target, value, slot)?,
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => self.update(target, *delta, *prefix, slot)?,
            JsExpr::Sequence(list) => {
                let (last, rest) = list.split_last().ok_or(Reject::Expression)?;
                for e in rest {
                    self.expr(e)?;
                }
                self.expr_at(last, slot)?;
            }
            JsExpr::Call(call) => self.call(call, slot)?,
            JsExpr::Member(m) => {
                Self::reject_private(&m.prop)?;
                if m.optional {
                    return Err(Reject::Expression);
                }
                let obj = self.expr(&m.object)?;
                let key = self.str_idx(&m.prop)?;
                let ic = self.alloc_ic_u16();
                self.emit(m.pos, Inst::new_w(Op::GetProp, slot, key).with_b(obj).with_x(ic));
                self.next_reg = slot + 1;
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                if *optional {
                    return Err(Reject::Expression);
                }
                let obj = self.expr(object)?;
                let idx = self.expr(index)?;
                self.emit(*pos, Inst::new3(Op::GetElem, slot, obj, idx));
                self.next_reg = slot + 1;
            }
            JsExpr::Object(props) => {
                self.emit(NO_POS, Inst::new1(Op::NewObj, slot));
                for prop in props {
                    let PropDef::KeyVal {
                        key: PropKey::Static(key),
                        val,
                        kind: crate::ast::MethodKind::Method,
                    } = prop
                    else {
                        return Err(Reject::Expression);
                    };
                    if key.starts_with("@@") || key.starts_with('\u{0}') || key == "__proto__" {
                        return Err(Reject::Expression);
                    }
                    let v = self.expr(val)?;
                    let key_idx = self.str_idx(key)?;
                    self.emit(NO_POS, Inst::new_w(Op::Define, slot, key_idx).with_b(v));
                }
                self.next_reg = slot + 1;
            }
            JsExpr::Array(items) => {
                if items.len() > 250
                    || slot as usize + 1 + items.len() > MAX_REGISTERS as usize
                {
                    return Err(Reject::Limit);
                }
                for (i, item) in items.iter().enumerate() {
                    let ArrayElem::Single(e) = item else {
                        return Err(Reject::Expression);
                    };
                    self.expr_at(e, slot + 1 + i as u8)?;
                }
                self.emit(NO_POS, Inst::new3(Op::NewArr, slot, slot + 1, items.len() as u8));
                self.next_reg = slot + 1;
            }
            JsExpr::Ternary(cond, then_e, else_e) => {
                self.expr_at(cond, slot)?;
                let branch = self.code.len();
                self.emit(NO_POS, Inst::branch(Op::JmpIfFalse, slot, 0));
                self.next_reg = slot + 1;
                self.expr_at(then_e, slot)?;
                let jump = self.code.len();
                self.emit(NO_POS, Inst::jump(Op::Jmp, 0));
                let else_at = self.here();
                self.patch_branch(branch, Op::JmpIfFalse, slot, else_at);
                self.next_reg = slot + 1;
                self.expr_at(else_e, slot)?;
                let end = self.here();
                self.patch_jump(jump, Op::Jmp, end);
                self.next_reg = slot + 1;
            }
            JsExpr::BigInt(_) | JsExpr::Regex(_) | JsExpr::Template(_) => {
                return Err(Reject::Expression)
            }
            JsExpr::TaggedTemplate(_) => return Err(Reject::Call),
            JsExpr::OptionalChain(_) => return Err(Reject::Expression),
            JsExpr::Function(_) | JsExpr::Class(_) => return Err(Reject::Closure),
            JsExpr::New(_) => return Err(Reject::Constructor),
            JsExpr::NewTarget | JsExpr::Super => return Err(Reject::DynamicScope),
            JsExpr::Await(_) | JsExpr::Yield(..) => return Err(Reject::Coroutine),
            JsExpr::Delete(_) | JsExpr::PrivateIn(_) => return Err(Reject::Statement),
            JsExpr::DestructureAssign { .. } => return Err(Reject::Pattern),
        }
        Ok(())
    }

    fn assign(
        &mut self,
        op: JsAssignOp,
        pos: u32,
        target: &'a JsExpr,
        value: &'a JsExpr,
        slot: u8,
    ) -> Build<()> {
        // Member/index compound forms reserve up to slot+3.
        if slot as usize + 4 >= MAX_REGISTERS as usize {
            return Err(Reject::Limit);
        }
        match target {
            JsExpr::Ident(name) => {
                if matches!(name.as_str(), "eval" | "arguments") {
                    return Err(Reject::DynamicScope);
                }
                let reg = self.local(name);
                let Some(reg) = reg else {
                    // Outer/global name through the bridge.
                    let i = self.str_idx(name)?;
                    if op == JsAssignOp::Assign {
                        // Resolve the reference BEFORE the RHS: an
                        // unresolvable strict assignment must throw only
                        // after the value has been evaluated
                        // (`eval_assign_expr` keeps a NameRef for it too).
                        self.emit(name.pos, Inst::new_w(Op::NameRef, slot, i));
                        let v = self.expr(value)?;
                        self.emit(
                            name.pos,
                            Inst::new_w(Op::NameSetPop, slot, i)
                                .with_b(v)
                                .with_strict(self.strict),
                        );
                        self.next_reg = slot + 1;
                        return Ok(());
                    }
                    if let Some(jmp) = logical_jmp(op) {
                        self.emit(name.pos, Inst::new_w(Op::NameGet, slot, i));
                        let branch = self.code.len();
                        self.emit(NO_POS, Inst::branch(jmp, slot, 0));
                        self.next_reg = slot + 1;
                        self.expr_at(value, slot)?;
                        self.emit(
                            name.pos,
                            Inst::new_w(Op::NameSet, slot, i)
                                .with_b(slot)
                                .with_strict(self.strict),
                        );
                        let end = self.here();
                        self.patch_branch(branch, jmp, slot, end);
                        self.next_reg = slot + 1;
                        return Ok(());
                    }
                    let bin = op.arithmetic().ok_or(Reject::Logical)?;
                    self.emit(name.pos, Inst::new_w(Op::NameGet, slot, i));
                    self.expr_at(value, slot + 1)?;
                    self.emit(NO_POS, arith_inst(bin, slot, slot, slot + 1));
                    self.emit(name.pos, Inst::new_w(Op::NameSet, slot, i).with_b(slot).with_strict(self.strict));
                    self.next_reg = slot + 1;
                    return Ok(());
                };
                if op == JsAssignOp::Assign {
                    // Compile the RHS straight into `slot`: the assignment
                    // expression's value is the stored value.
                    self.expr_at(value, slot)?;
                    self.store_local(reg, slot, name)?;
                    return Ok(());
                }
                if let Some(jmp) = logical_jmp(op) {
                    self.emit(name.pos, Inst::new2(Op::Move, slot, reg));
                    let branch = self.code.len();
                    self.emit(NO_POS, Inst::branch(jmp, slot, 0));
                    self.next_reg = slot + 1;
                    self.expr_at(value, slot)?;
                    self.store_local(reg, slot, name)?;
                    let end = self.here();
                    self.patch_branch(branch, jmp, slot, end);
                    self.next_reg = slot + 1;
                    return Ok(());
                }
                // `x op= v`: read (Move performs the TDZ check), combine,
                // store.
                let bin = op.arithmetic().ok_or(Reject::Logical)?;
                self.emit(name.pos, Inst::new2(Op::Move, slot, reg));
                self.expr_at(value, slot + 1)?;
                self.emit(NO_POS, arith_inst(bin, slot, slot, slot + 1));
                self.store_local(reg, slot, name)?;
                self.next_reg = slot + 1;
            }
            JsExpr::Member(m) => {
                if m.optional {
                    return Err(Reject::Expression);
                }
                Self::reject_private(&m.prop)?;
                let obj = self.expr(&m.object)?;
                let key = self.str_idx(&m.prop)?;
                if op == JsAssignOp::Assign {
                    let v = self.expr(value)?;
                    let ic = self.alloc_ic_u8();
                    self.emit(
                        pos,
                        Inst::new_w(Op::SetProp, slot, key)
                            .with_b(obj)
                            .with_c(v)
                            .with_f(ic)
                            .with_strict(self.strict),
                    );
                    self.next_reg = slot + 1;
                    return Ok(());
                }
                if let Some(jmp) = logical_jmp(op) {
                    let old = self.next_reg;
                    let get_ic = self.alloc_ic_u16();
                    self.emit(m.pos, Inst::new_w(Op::GetProp, old, key).with_b(obj).with_x(get_ic));
                    self.use_reg(old);
                    let branch = self.code.len();
                    self.emit(NO_POS, Inst::branch(jmp, old, 0));
                    self.expr_at(value, old)?;
                    let set_ic = self.alloc_ic_u8();
                    self.emit(
                        pos,
                        Inst::new_w(Op::SetProp, slot, key)
                            .with_b(obj)
                            .with_c(old)
                            .with_f(set_ic)
                            .with_strict(self.strict),
                    );
                    let done = self.code.len();
                    self.emit(NO_POS, Inst::jump(Op::Jmp, 0));
                    let short_at = self.here();
                    self.patch_branch(branch, jmp, old, short_at);
                    self.emit(NO_POS, Inst::new2(Op::Move, slot, old));
                    let end = self.here();
                    self.patch_jump(done, Op::Jmp, end);
                    self.next_reg = slot + 1;
                    return Ok(());
                }
                let bin = op.arithmetic().ok_or(Reject::Logical)?;
                // Allocate the saved value and RHS from the real cursor: the
                // receiver sits wherever `expr` placed it (not necessarily
                // `slot + 1`), and fixed offsets would clobber it.
                let old = self.next_reg;
                let get_ic = self.alloc_ic_u16();
                self.emit(m.pos, Inst::new_w(Op::GetProp, old, key).with_b(obj).with_x(get_ic));
                self.use_reg(old);
                let rhs = self.next_reg;
                self.expr_at(value, rhs)?;
                self.emit(NO_POS, arith_inst(bin, old, old, rhs));
                let set_ic = self.alloc_ic_u8();
                self.emit(
                    pos,
                    Inst::new_w(Op::SetProp, slot, key)
                        .with_b(obj)
                        .with_c(old)
                        .with_f(set_ic)
                        .with_strict(self.strict),
                );
                self.next_reg = slot + 1;
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                if *optional {
                    return Err(Reject::Expression);
                }
                let obj = self.expr(object)?;
                let idx = self.expr(index)?;
                if op == JsAssignOp::Assign {
                    let v = self.expr(value)?;
                    self.emit(*pos, Inst::new4(Op::SetElem, slot, obj, idx, v).with_strict(self.strict));
                    self.next_reg = slot + 1;
                    return Ok(());
                }
                if let Some(jmp) = logical_jmp(op) {
                    let old = self.next_reg;
                    self.emit(*pos, Inst::new3(Op::GetElem, old, obj, idx));
                    self.use_reg(old);
                    let branch = self.code.len();
                    self.emit(NO_POS, Inst::branch(jmp, old, 0));
                    self.expr_at(value, old)?;
                    self.emit(*pos, Inst::new4(Op::SetElem, slot, obj, idx, old).with_strict(self.strict));
                    let done = self.code.len();
                    self.emit(NO_POS, Inst::jump(Op::Jmp, 0));
                    let short_at = self.here();
                    self.patch_branch(branch, jmp, old, short_at);
                    self.emit(NO_POS, Inst::new2(Op::Move, slot, old));
                    let end = self.here();
                    self.patch_jump(done, Op::Jmp, end);
                    self.next_reg = slot + 1;
                    return Ok(());
                }
                let bin = op.arithmetic().ok_or(Reject::Logical)?;
                // Same cursor rule as the member form: `old` and the RHS
                // allocate above the actual object/index registers so
                // GetElem cannot clobber the key before SetElem reads it.
                let old = self.next_reg;
                self.emit(*pos, Inst::new3(Op::GetElem, old, obj, idx));
                self.use_reg(old);
                let rhs = self.next_reg;
                self.expr_at(value, rhs)?;
                self.emit(NO_POS, arith_inst(bin, old, old, rhs));
                self.emit(*pos, Inst::new4(Op::SetElem, slot, obj, idx, old).with_strict(self.strict));
                self.next_reg = slot + 1;
            }
            _ => return Err(Reject::Pattern),
        }
        Ok(())
    }

    fn store_local(&mut self, reg: u8, value: u8, name: &str) -> Build<()> {
        // Check TDZ and const before committing the write so a rejected
        // assignment caught by `try`/`catch` leaves the original binding intact.
        // `CheckConst` checks TDZ first so ReferenceError still beats TypeError.
        if self.is_const_reg(reg) {
            let i = self.str_idx(name)?;
            self.emit(NO_POS, Inst::new_w(Op::CheckConst, reg, i));
        }
        self.emit(NO_POS, Inst::new2(Op::Move, reg, value));
        Ok(())
    }

    fn is_const_reg(&self, reg: u8) -> bool {
        let i = reg as usize;
        self.const_words
            .get(i >> 6)
            .is_some_and(|w| w >> (i & 63) & 1 != 0)
    }

    #[allow(dead_code)]
    fn is_lexical_reg(&self, reg: u8) -> bool {
        self.lexical.contains(&reg)
    }

    fn update(
        &mut self,
        target: &'a JsExpr,
        delta: f64,
        prefix: bool,
        slot: u8,
    ) -> Build<()> {
        // `delta` comes from the parser as exactly +1.0 or -1.0.
        let flags = (prefix as u8) | ((delta < 0.0) as u8) << 1 | (self.strict as u8) << 2;
        match target {
            JsExpr::Ident(name) => {
                if matches!(name.as_str(), "eval" | "arguments") {
                    return Err(Reject::DynamicScope);
                }
                match self.local(name) {
                    Some(reg) => {
                        // Const enforcement happens inside `UpdLocal` AFTER
                        // the numeric conversion (`increment`), so observable
                        // `valueOf` side effects run before the TypeError —
                        // matching `eval_update_expr`. The name travels in
                        // `w` for the error message.
                        let i = self.str_idx(name)?;
                        self.emit(name.pos, Inst::new3_w(Op::UpdLocal, slot, reg, flags, i));
                    }
                    None => {
                        let i = self.str_idx(name)?;
                        self.emit(name.pos, Inst::new3_w(Op::UpdName, slot, 0, flags, i));
                    }
                }
            }
            JsExpr::Member(m) => {
                if m.optional {
                    return Err(Reject::Expression);
                }
                Self::reject_private(&m.prop)?;
                let obj = self.expr(&m.object)?;
                let key = self.str_idx(&m.prop)?;
                let ic = self.alloc_ic_u16();
                self.emit(m.pos, Inst::new3_w(Op::UpdProp, slot, obj, flags, key).with_x(ic));
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                if *optional {
                    return Err(Reject::Expression);
                }
                let obj = self.expr(object)?;
                let idx = self.expr(index)?;
                self.emit(*pos, Inst::new4(Op::UpdElem, slot, obj, idx, flags));
            }
            _ => return Err(Reject::Pattern),
        }
        Ok(())
    }

    /// `f(args)` / `obj.m(args)` / `obj[k](args)`. Layout: `slot` holds the
    /// result; receiver/callee and arguments occupy consecutive slots above.
    fn call(&mut self, call: &'a CallExpr, slot: u8) -> Build<()> {
        if call.optional {
            return Err(Reject::Call);
        }
        if call.args.len() > 250 || slot as usize + 3 >= MAX_REGISTERS as usize {
            return Err(Reject::Limit);
        }
        for arg in &call.args {
            let ArrayElem::Single(_) = arg else {
                return Err(Reject::Call);
            };
        }
        let (callee, this, base) = match &call.callee {
            JsExpr::Member(m) => {
                if m.optional {
                    return Err(Reject::Call);
                }
                Self::reject_private(&m.prop)?;
                let obj = self.expr(&m.object)?;
                let key = self.str_idx(&m.prop)?;
                // Allocate from the real cursor: the receiver may sit above
                // `slot + 1` when earlier sibling expressions raised it, so
                // a hardcoded `slot + 2` could clobber it.
                let callee = self.next_reg;
                if callee >= MAX_REGISTERS {
                    return Err(Reject::Limit);
                }
                let ic = self.alloc_ic_u16();
                self.emit(m.pos, Inst::new_w(Op::GetProp, callee, key).with_b(obj).with_x(ic));
                self.use_reg(callee);
                let base = self.next_reg;
                (callee, obj, base)
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                if *optional {
                    return Err(Reject::Call);
                }
                let obj = self.expr(object)?;
                let idx = self.expr(index)?;
                let callee = self.next_reg;
                if callee >= MAX_REGISTERS {
                    return Err(Reject::Limit);
                }
                self.emit(*pos, Inst::new3(Op::GetElem, callee, obj, idx));
                self.use_reg(callee);
                let base = self.next_reg;
                (callee, obj, base)
            }
            _ => {
                let callee = self.expr(&call.callee)?;
                let this = self.temp()?;
                self.emit(NO_POS, Inst::new1(Op::LoadUndef, this));
                (callee, this, this + 1)
            }
        };
        if base as usize + call.args.len() > MAX_REGISTERS as usize {
            return Err(Reject::Limit);
        }
        for (i, arg) in call.args.iter().enumerate() {
            let ArrayElem::Single(e) = arg else {
                unreachable!("checked above")
            };
            self.expr_at(e, base + i as u8)?;
        }
        let hint = self.call_hint(&call.callee)?;
        self.emit(
            call.pos,
            Inst::new4(Op::Call, slot, callee, this, call.args.len() as u8)
                .with_base(base)
                .with_x(hint),
        );
        self.next_reg = slot + 1;
        Ok(())
    }

    /// The name the runtime uses in "is not a function" errors, matching the
    /// AST path (`eval_postfix_chain`): bare identifier, member property,
    /// or `<expr>` for everything else.
    fn call_hint(&mut self, callee: &JsExpr) -> Build<u16> {
        match callee {
            JsExpr::Ident(n) if !matches!(n.as_str(), "eval" | "arguments") => {
                self.str_idx(n.as_str())
            }
            JsExpr::Member(m) => self.str_idx(&m.prop),
            _ => Ok(HINT_EXPR),
        }
    }
}

/// Short-circuit branch opcode for logical compound assignment operators.
fn logical_jmp(op: JsAssignOp) -> Option<Op> {
    match op {
        JsAssignOp::And => Some(Op::JmpIfFalse),
        JsAssignOp::Or => Some(Op::JmpIfTrue),
        JsAssignOp::Nullish => Some(Op::JmpIfNotNullish),
        _ => None,
    }
}

/// Checks whether `stmts` contains a `var` declaration binding `name`
/// (used to keep Annex B catch-param/var shadowing on the AST path).
fn has_var_named(stmts: &[JsStmt], name: &str) -> bool {
    let mut stack: Vec<&JsStmt> = stmts.iter().collect();
    while let Some(stmt) = stack.pop() {
        match stmt {
            JsStmt::VarDecl {
                kind: VarKind::Var,
                decls,
            } => {
                for (pat, _) in decls {
                    if matches!(pat, BindingPattern::Ident(n) if n == name) {
                        return true;
                    }
                }
            }
            JsStmt::Block(body) => stack.extend(body.iter()),
            JsStmt::Labeled(_, inner) => stack.push(inner),
            JsStmt::If(i) => {
                stack.push(&i.then_branch);
                if let Some(e) = &i.else_branch {
                    stack.push(e);
                }
            }
            JsStmt::While(w) => stack.push(&w.body),
            JsStmt::DoWhile(d) => stack.push(&d.body),
            JsStmt::For(f) => {
                if let Some(init) = &f.init {
                    stack.push(init);
                }
                stack.push(&f.body);
            }
            JsStmt::Switch(sw) => {
                for (_, body) in &sw.cases {
                    stack.extend(body.iter());
                }
            }
            JsStmt::Try(t) => {
                stack.extend(t.try_block.iter());
                if let Some(cb) = &t.catch_block {
                    stack.extend(cb.iter());
                }
                if let Some(fb) = &t.finally_block {
                    stack.extend(fb.iter());
                }
            }
            _ => {}
        }
    }
    false
}

/// True when the expression sits in a strict tail position as a call
/// (parenthesized sequences, conditional branches, and logical right operands
/// included), matching `vm::calls::return_expr`. The AST/quick tiers route
/// these through the tail trampoline; v2 declines until it grows one.
fn tail_call_shape(e: &JsExpr) -> bool {
    match e {
        JsExpr::Call(_) | JsExpr::TaggedTemplate(_) => true,
        JsExpr::OptionalChain(chain) => matches!(&**chain, JsExpr::Call(_)),
        JsExpr::Ternary(_, yes, no) => tail_call_shape(yes) || tail_call_shape(no),
        JsExpr::Binary(JsBinOp::Or | JsBinOp::And | JsBinOp::Nullish, _, right) => {
            tail_call_shape(right)
        }
        JsExpr::Sequence(list) => list.last().is_some_and(tail_call_shape),
        _ => false,
    }
}

/// Arithmetic/comparison instruction for a `JsBinOp`, with the numeric fast
/// paths for the hot five and everything else on the generic bridge op.
fn arith_inst(op: JsBinOp, dst: u8, a: u8, b: u8) -> Inst {    match op {
        JsBinOp::Add => Inst::new3(Op::Add, dst, a, b),
        JsBinOp::Sub => Inst::new3(Op::Sub, dst, a, b),
        JsBinOp::Mul => Inst::new3(Op::Mul, dst, a, b),
        JsBinOp::Div => Inst::new3(Op::Div, dst, a, b),
        JsBinOp::Rem => Inst::new3(Op::Rem, dst, a, b),
        JsBinOp::Lt => Inst::new3(Op::Lt, dst, a, b),
        JsBinOp::Le => Inst::new3(Op::Le, dst, a, b),
        JsBinOp::Gt => Inst::new3(Op::Gt, dst, a, b),
        JsBinOp::Ge => Inst::new3(Op::Ge, dst, a, b),
        JsBinOp::StrictEq => Inst::new3(Op::Seq, dst, a, b),
        JsBinOp::StrictNe => Inst::new3(Op::Sne, dst, a, b),
        op => Inst::bin(dst, a, b, op as u8),
    }
}

// `JsUnaryOp` re-export keeps the import list honest for `Un` op encoding.
const _: () = {
    // The runtime reads the operator discriminant; sizes must agree.
    assert!(std::mem::size_of::<JsUnaryOp>() == 1);
};
