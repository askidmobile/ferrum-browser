//! Compile a bounded, non-suspending function as a unit. All branches are
//! checked before publishing any code, even branches not taken during warmup.
//! Every statement leaves an empty operand stack and every expression one value.
use super::*;
mod loops;

type Build<T = ()> = Result<T, Reject>;

const MAX_DEPTH: usize = 24;

/// Force mode lifts the per-function operation budget. The publish-time
/// global cache bound stays the real ceiling: a larger unit could never be
/// cached, so declining it at `push` is only an earlier, cheaper failure.
const FORCE_MAX_OPS: usize = MAX_CACHED_OPS;

/// The per-function operation budget; `FERRUM_QUICK_MODE=force` lifts it.
pub(super) fn operation_limit() -> usize {
    match mode() {
        QuickMode::Force => FORCE_MAX_OPS,
        _ => MAX_OPS,
    }
}

/// One entered lexical scope on the exit-order stack: an exception handler
/// or a loop whose iterator closes on exit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScopeMark {
    Try,
    Loop(usize),
}

struct Builder<'a> {
    // The name stack models visibility during compilation only. Runtime slots
    // are never re-used for different declarations in the same function.
    names: Vec<(&'a str, u8)>,
    slots: usize,
    constants: Vec<(u8, JsString)>,
    loops: Vec<loops::Loop<'a>>,
    ops: Vec<Op>,
    strict: bool,
    /// Per-function operation budget; force mode lifts it.
    limit: usize,
    /// Entered scopes in entry order; abrupt exits walk it inside out.
    scope_stack: Vec<ScopeMark>,
    /// Exception table entries; `Op::TryPush` references them by index.
    handlers: Vec<Handler>,
    /// Handlers active at the current program point (for `TryPop` counts on
    /// abrupt completions).
    handler_depth: usize,
    /// Compiling inside a try that has `finally`: abrupt completions crossing
    /// its boundary would have to run the handler, which the unit compiler
    /// does not model, so such functions decline.
    finally_depth: usize,
    /// Synthetic OSR continuation: outer name sites carry a stable cache key
    /// for the runtime identifier cache instead of a plain string.
    osr_context: bool,
}

pub(super) fn eligible(ast: &FunctionAst) -> Build {
    if ast.is_generator || ast.is_async {
        return Err(Reject::Coroutine);
    }
    if ast.constructor.is_some() {
        return Err(Reject::Constructor);
    }
    if !ast.simple_params {
        return Err(Reject::Parameters);
    }
    if ast.params.len() > MAX_NAMES
        || ast.body.len() > operation_limit()
        || ast
            .source
            .as_ref()
            .is_none_or(|s| s.end.saturating_sub(s.start) > 8192)
    {
        return Err(Reject::Limit);
    }
    // The parser uses conservative substring tests for eval, arguments and
    // new.target. Check the actual syntax below so that e.g. event.target and
    // strings containing "eval" don't exclude an otherwise ordinary function.
    Ok(())
}

pub(super) fn compile(ast: &FunctionAst) -> Build<Program> {
    eligible(ast)?;
    let mut b = Builder {
        names: Vec::new(),
        slots: 0,
        constants: Vec::new(),
        loops: Vec::new(),
        ops: Vec::new(),
        strict: ast.strict,
        limit: operation_limit(),
        scope_stack: Vec::new(),
        handlers: Vec::new(),
        handler_depth: 0,
        finally_depth: 0,
        osr_context: ast.source.as_ref().is_some_and(|s| s.origin.text.is_empty()),
    };
    for param in &ast.params {
        let BindingPattern::Ident(name) = &param.pattern else {
            return Err(Reject::Parameters);
        };
        b.declare(name, VarKind::Var)?;
    }
    // Function-scoped variables are visible even before a nested declaration.
    let mut left = b.limit;
    for stmt in &ast.body {
        b.vars(stmt, 0, &mut left)?;
    }
    b.block(&ast.body, 0)?;
    if !matches!(
        b.ops.last(),
        Some(Op::Return | Op::ReturnUndefined | Op::Throw)
    ) {
        b.push(Op::ReturnUndefined)?;
    }
    debug_assert!(b.handlers.iter().all(|h| h.end != usize::MAX));
    let charge = CacheCharge::reserve(ast, &b.ops, &b.constants, &b.handlers)?;
    CACHED_OPS
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            let next = n + b.ops.len();
            (next <= MAX_CACHED_OPS).then_some(next)
        })
        .map_err(|_| Reject::Capacity)?;
    Ok(Program {
        tiny: ast.quick.tiny(ast),
        _charge: charge,
        ops: b.ops.into_boxed_slice(),
        params: ast.params.len(),
        locals: b.slots,
        constants: b.constants.into_boxed_slice(),
        handlers: b.handlers.into_boxed_slice(),
    })
}

impl<'a> Builder<'a> {
    fn local(&self, key: &str) -> Option<u8> {
        self.names
            .iter()
            .rev()
            .find(|(name, _)| *name == key)
            .map(|&(_, slot)| slot)
    }

    fn declare(&mut self, name: &'a str, kind: VarKind) -> Build<u8> {
        if name == "arguments" {
            return Err(Reject::DynamicScope);
        }
        if self.slots == MAX_NAMES {
            return Err(Reject::Limit);
        }
        let slot = self.slots as u8;
        self.slots += 1;
        self.names.push((name, slot));
        if kind == VarKind::Const {
            self.constants.push((slot, JsString::from(name)));
        }
        Ok(slot)
    }

    /// A slot for internal data (the pending finally error) with no name, so
    /// identifier resolution never finds it.
    fn declare_hidden(&mut self) -> Build<u8> {
        if self.slots == MAX_NAMES {
            return Err(Reject::Limit);
        }
        let slot = self.slots as u8;
        self.slots += 1;
        Ok(slot)
    }

    /// Opens an exception handler: pushes the runtime tracking op and starts
    /// the protected range right after it.
    fn open_handler(&mut self, slot: Option<u8>, err_slot: Option<u8>) -> Build<usize> {
        let idx = self.handlers.len();
        self.handlers.push(Handler {
            start: 0,
            end: usize::MAX,
            target: 0,
            slot,
            err_slot,
        });
        self.push(Op::TryPush(idx))?;
        self.handlers[idx].start = self.ops.len();
        self.scope_stack.push(ScopeMark::Try);
        self.handler_depth += 1;
        Ok(idx)
    }

    fn push(&mut self, op: Op) -> Build {
        if self.ops.len() >= self.limit {
            return Err(Reject::Limit);
        }
        self.ops.push(op);
        Ok(())
    }

    fn vars(&mut self, stmt: &'a JsStmt, depth: usize, left: &mut usize) -> Build {
        if *left == 0 || depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        *left -= 1;
        match stmt {
            JsStmt::Block(body) => {
                for s in body {
                    self.vars(s, depth + 1, left)?;
                }
            }
            JsStmt::If(i) => {
                self.vars(&i.then_branch, depth + 1, left)?;
                if let Some(e) = &i.else_branch {
                    self.vars(e, depth + 1, left)?;
                }
            }
            JsStmt::VarDecl {
                kind: VarKind::Var,
                decls,
            } => {
                if decls.len() > MAX_NAMES {
                    return Err(Reject::Limit);
                }
                for (p, _) in decls {
                    let BindingPattern::Ident(n) = p else {
                        return Err(Reject::Binding);
                    };
                    if self.local(n).is_none() {
                        self.declare(n, VarKind::Var)?;
                    }
                }
            }
            JsStmt::With(_) => return Err(Reject::DynamicScope),
            JsStmt::FuncDecl(_) | JsStmt::ClassDecl(_) => return Err(Reject::Closure),
            JsStmt::For(f) if f.ic.hot.accelerated.load(Ordering::Relaxed) => {
                return Err(Reject::Loop);
            }
            JsStmt::While(w) if w.hot.accelerated.load(Ordering::Relaxed) => {
                return Err(Reject::Loop);
            }
            JsStmt::For(f) => {
                if let Some(init) = &f.init {
                    self.vars(init, depth + 1, left)?;
                }
                self.vars(&f.body, depth + 1, left)?;
            }
            JsStmt::While(w) => self.vars(&w.body, depth + 1, left)?,
            JsStmt::DoWhile(d) => self.vars(&d.body, depth + 1, left)?,
            JsStmt::ForInOf(f) if f.is_of && !f.is_await => {
                if f.var_kind == Some(VarKind::Var) {
                    let BindingPattern::Ident(name) = &f.pattern else {
                        return Err(Reject::Binding);
                    };
                    if self.local(name).is_none() {
                        self.declare(name, VarKind::Var)?;
                    }
                }
                self.vars(&f.body, depth + 1, left)?;
            }
            JsStmt::ForInOf(_) => return Err(Reject::Loop),
            // `var` declarations inside try bodies are function-scoped like
            // any other hoisted declaration.
            JsStmt::Try(t) => {
                for s in &t.try_block {
                    self.vars(s, depth + 1, left)?;
                }
                if let Some(c) = &t.catch_block {
                    for s in c {
                        self.vars(s, depth + 1, left)?;
                    }
                }
                if let Some(f) = &t.finally_block {
                    for s in f {
                        self.vars(s, depth + 1, left)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn enter_scope(&mut self, list: &'a [JsStmt]) -> Build<usize> {
        let mark = self.names.len();
        let mut tdz = 0u64;
        for stmt in list {
            if let JsStmt::VarDecl {
                kind: kind @ (VarKind::Let | VarKind::Const),
                decls,
            } = stmt
            {
                for (p, _) in decls {
                    let BindingPattern::Ident(name) = p else {
                        return Err(Reject::Binding);
                    };
                    let slot = self.declare(name, *kind)?;
                    tdz |= 1u64 << slot;
                }
            }
        }
        if tdz != 0 {
            self.push(Op::Enter(tdz))?;
        }
        Ok(mark)
    }

    fn leave_scope(&mut self, mark: usize) {
        self.names.truncate(mark);
    }

    fn block(&mut self, list: &'a [JsStmt], depth: usize) -> Build {
        let mark = self.enter_scope(list)?;
        for s in list {
            self.stmt(s, depth)?;
        }
        self.leave_scope(mark);
        Ok(())
    }

    fn stmt(&mut self, stmt: &'a JsStmt, depth: usize) -> Build {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        self.push(Op::Step)?;
        let depth = depth + 1;
        match stmt {
            JsStmt::Strict | JsStmt::Empty => {}
            JsStmt::Block(list) => self.block(list, depth)?,
            JsStmt::For(f) => {
                self.counted(
                    &f.label,
                    f.init.as_ref(),
                    f.cond.as_ref(),
                    f.step.as_ref(),
                    &f.body,
                    depth,
                )?;
            }
            JsStmt::While(w) => {
                self.counted(&w.label, None, Some(&w.cond), None, &w.body, depth)?
            }
            JsStmt::DoWhile(d) => self.do_while(d, depth)?,
            JsStmt::ForInOf(f) if f.is_of && !f.is_await => self.for_of(f, depth)?,
            JsStmt::Break(label) => self.transfer(label, false)?,
            JsStmt::Continue(label) => self.transfer(label, true)?,
            JsStmt::VarDecl { kind, decls } if !kind.resource() => {
                for (pat, init) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return Err(Reject::Binding);
                    };
                    if let Some(value) = init {
                        self.expr(value, depth)?;
                    } else if *kind == VarKind::Var {
                        continue;
                    } else {
                        self.push(Op::EmptyValue)?;
                    }
                    self.push(Op::Store(self.local(name).ok_or(Reject::Binding)?))?;
                }
            }
            JsStmt::If(i) => {
                self.expr(&i.cond, depth)?;
                let branch = self.ops.len();
                self.push(Op::Branch(0))?;
                self.stmt(&i.then_branch, depth)?;
                if let Some(else_branch) = &i.else_branch {
                    let jump = self.ops.len();
                    self.push(Op::Jump(0))?;
                    self.ops[branch] = Op::Branch(self.ops.len());
                    self.stmt(else_branch, depth)?;
                    self.ops[jump] = Op::Jump(self.ops.len());
                } else {
                    self.ops[branch] = Op::Branch(self.ops.len());
                }
            }
            JsStmt::Expr(e) => {
                self.expr(e, depth)?;
                self.push(Op::Pop)?;
            }
            JsStmt::Return(Some(expr)) => {
                // A return crossing a try/finally boundary must run the
                // handler first; the unit compiler does not model that.
                if self.finally_depth > 0 {
                    return Err(Reject::Statement);
                }
                if let Some(plan) = Returned::plan(expr, &self.names) {
                    self.push(Op::Closure(plan))?;
                } else {
                    self.value(expr, depth, self.can_tail_call())?;
                }
                self.push(Op::Return)?;
            }
            JsStmt::Return(None) => {
                if self.finally_depth > 0 {
                    return Err(Reject::Statement);
                }
                self.push(Op::ReturnUndefined)?
            }
            JsStmt::Throw(e) => {
                self.expr(e, depth)?;
                self.push(Op::Throw)?;
            }
            JsStmt::Try(t) => self.try_stmt(t, depth)?,
            _ => return Err(Reject::Statement),
        }
        Ok(())
    }

    fn expr(&mut self, e: &'a JsExpr, depth: usize) -> Build {
        self.value(e, depth, false)
    }

    fn value(&mut self, e: &'a JsExpr, depth: usize, tail: bool) -> Build {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        let depth = depth + 1;
        let op = match e {
            JsExpr::Ident(name) if name == "arguments" => return Err(Reject::DynamicScope),
            JsExpr::Ident(name) => match self.local(name) {
                Some(i) => Op::Load(i, name.pos),
                None if self.osr_context => {
                    Op::OsrOuter(Arc::new(osr::OsrName::new(name.as_str())), name.pos)
                }
                None => Op::Outer(Outer::new(name), name.pos),
            },
            JsExpr::This => Op::This,
            JsExpr::Number(n) => Op::Number(*n),
            JsExpr::Bool(v) => Op::Bool(*v),
            JsExpr::Str(v) => Op::Str(v.clone()),
            JsExpr::Undefined => Op::Undefined,
            JsExpr::Null => Op::Null,
            JsExpr::Array(items) if items.len() <= MAX_NAMES => {
                self.push(Op::Step)?;
                for item in items {
                    let ArrayElem::Single(expr) = item else {
                        return Err(Reject::Expression);
                    };
                    self.expr(expr, depth)?;
                }
                Op::Array(items.len())
            }
            JsExpr::Object(props) if props.len() <= MAX_NAMES => {
                self.push(Op::Object)?;
                for prop in props {
                    let PropDef::KeyVal {
                        key: PropKey::Static(key),
                        val,
                        kind: MethodKind::Method,
                    } = prop
                    else {
                        return Err(Reject::Expression);
                    };
                    if key.starts_with("@@") || key.starts_with('\0') || key == "__proto__" {
                        return Err(Reject::Expression);
                    }
                    self.expr(val, depth)?;
                    self.push(Op::Define(JsString::from(key.as_str())))?;
                }
                return Ok(());
            }
            JsExpr::Call(call) if !call.optional && call.args.len() <= 8 => {
                self.push(Op::Step)?;
                let hint = match &call.callee {
                    JsExpr::Ident(name) => {
                        if matches!(name.as_str(), "eval" | "arguments") {
                            return Err(Reject::DynamicScope);
                        }
                        let key = JsString::from(name.as_str());
                        match self.local(name) {
                            Some(slot) => {
                                self.push(Op::Callee(Some(slot), Outer::new(name), name.pos))?
                            }
                            None if self.osr_context => self.push(Op::OsrCallee(
                                Arc::new(osr::OsrName::new(name.as_str())),
                                name.pos,
                            ))?,
                            None => {
                                self.push(Op::Callee(None, Outer::new(name), name.pos))?
                            }
                        }
                        key
                    }
                    JsExpr::Member(m) if !m.optional && !classes::special(&call.callee) => {
                        self.expr(&m.object, depth)?;
                        self.push(Op::Method(Field::new(&m.prop), m.pos))?;
                        JsString::from(format!(".{}", m.prop))
                    }
                    // A computed callee (`work[i]()`): the object stays on the
                    // stack as the receiver, exactly like `Op::Method`.
                    JsExpr::Index {
                        object,
                        index,
                        optional: false,
                        ..
                    } if !classes::special(&call.callee) => {
                        self.expr(object, depth)?;
                        self.expr(index, depth)?;
                        self.push(Op::MethodDynamic(call.pos))?;
                        JsString::from("<expr>")
                    }
                    JsExpr::Sequence(list) if list.len() >= 2 => {
                        self.push(Op::EmptyValue)?;
                        self.expr(&call.callee, depth)?;
                        JsString::from("<expr>")
                    }
                    _ => return Err(Reject::Call),
                };
                for arg in &call.args {
                    let ArrayElem::Single(e) = arg else {
                        return Err(Reject::Call);
                    };
                    self.expr(e, depth)?;
                }
                Op::Call(call.args.len(), call.pos, hint, tail)
            }
            JsExpr::Member(m) if !m.optional && !classes::special(e) => {
                if let JsExpr::Ident(name) = &m.object
                    && name != "arguments"
                    && let Some(slot) = self.local(name)
                {
                    return self.push(Op::LocalMember(Field::new(&m.prop), slot, name.pos, m.pos));
                }
                self.push(Op::Step)?;
                self.expr(&m.object, depth)?;
                Op::Member(Field::new(&m.prop), m.pos)
            }
            JsExpr::Index {
                object,
                index,
                pos,
                optional: false,
            } if !classes::special(e) => {
                self.push(Op::Step)?;
                self.expr(object, depth)?;
                self.expr(index, depth)?;
                Op::Index(*pos)
            }
            JsExpr::Unary(op, inner) => return self.unary(*op, inner, depth),
            JsExpr::Binary(op @ (JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish), l, r) if tail => {
                self.push(Op::Step)?;
                self.expr(l, depth)?;
                return self.short_circuit(*op, r, depth, true);
            }
            JsExpr::Binary(_, left, _) if matches!(&**left, JsExpr::Binary(..)) => {
                self.push(Op::Step)?;
                return self.spine(e, depth);
            }
            JsExpr::Binary(op @ (JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish), l, r) => {
                self.push(Op::Step)?;
                self.expr(l, depth)?;
                return self.short_circuit(*op, r, depth, false);
            }
            JsExpr::Binary(op, l, r) => {
                if *op == JsBinOp::Pow && matches!(&**r, JsExpr::Binary(JsBinOp::Pow, ..)) {
                    return Err(Reject::Expression);
                }
                self.push(Op::Step)?;
                self.expr(l, depth)?;
                return self.binary_rhs(*op, r, depth);
            }
            JsExpr::Ternary(cond, yes, no) => {
                self.push(Op::Step)?;
                self.expr(cond, depth)?;
                let test = self.ops.len();
                self.push(Op::Branch(0))?;
                self.value(yes, depth, tail)?;
                let jump = self.ops.len();
                self.push(Op::Jump(0))?;
                self.ops[test] = Op::Branch(self.ops.len());
                self.value(no, depth, tail)?;
                self.ops[jump] = Op::Jump(self.ops.len());
                return Ok(());
            }
            JsExpr::Sequence(list) if !list.is_empty() => {
                let (last, rest) = list.split_last().unwrap();
                if !rest.is_empty() || matches!(last, JsExpr::Sequence(_)) {
                    self.push(Op::Step)?;
                }
                for e in rest {
                    self.expr(e, depth)?;
                    self.push(Op::Pop)?;
                }
                return self.value(last, depth, tail);
            }
            JsExpr::Assign {
                op,
                pos,
                target,
                value,
                ..
            } => {
                self.push(Op::Step)?;
                self.push(Op::Mark(*pos))?;
                return self.assignment(*op, target, value, depth);
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                self.push(Op::Step)?;
                match &**target {
                    JsExpr::Ident(name) if name != "arguments" => {
                        self.push(Op::Mark(name.pos))?;
                        match self.local(name) {
                            Some(i) => Op::Update(i, *delta, *prefix),
                            None if self.osr_context => Op::OsrUpdate(
                                Arc::new(osr::OsrName::new(name.as_str())),
                                *delta,
                                *prefix,
                                self.strict,
                            ),
                            None => Op::UpdateOuter(
                                JsString::from(name.as_str()),
                                *delta,
                                *prefix,
                                self.strict,
                            ),
                        }
                    }
                    JsExpr::Member(m) if !m.optional && !classes::special(target) => {
                        self.expr(&m.object, depth)?;
                        Op::UpdateMember(Field::new(&m.prop), *delta, *prefix, self.strict)
                    }
                    _ => return Err(Reject::Binding),
                }
            }
            JsExpr::Function(_) | JsExpr::Class(_) => return Err(Reject::Closure),
            JsExpr::NewTarget | JsExpr::Super => return Err(Reject::DynamicScope),
            JsExpr::Call(_) => return Err(Reject::Call),
            _ => return Err(Reject::Expression),
        };
        self.push(op)
    }

    /// `try/catch/finally` with an identifier (or absent) binding. The try
    /// body and the catch body carry separate handlers, so a throw from the
    /// catch body still runs `finally` before propagating. The finally body
    /// is emitted twice: on the normal path, and on the rethrow path entered
    /// through the exception table.
    fn try_stmt(&mut self, t: &'a TryStmt, depth: usize) -> Build {
        let has_finally = t.finally_block.is_some();
        let err_slot = if has_finally {
            Some(self.declare_hidden()?)
        } else {
            None
        };
        let fin = if has_finally {
            Some(self.open_handler(None, err_slot)?)
        } else {
            None
        };
        if has_finally {
            self.finally_depth += 1;
        }
        // A catch binding lives only in its block: the slot is reserved
        // without a name (so it cannot shadow outer scopes inside the try
        // body), its TDZ bit is part of the handler snapshot, and the entry
        // `Op::Store` clears it. The name is published only while the catch
        // body compiles.
        let mut catch_scope_mark = usize::MAX;
        let mut catch_slot = None;
        let mut catch_name: Option<(&'a str, u8)> = None;
        let mut after_catch = None;
        let cat = if t.catch_block.is_some() {
            match &t.catch_param {
                Some(pat) => match &**pat {
                    BindingPattern::Ident(name) => {
                        let slot = self.declare_hidden()?;
                        self.push(Op::Enter(1u64 << slot))?;
                        catch_slot = Some(slot);
                        catch_name = Some((name, slot));
                        Some(self.open_handler(Some(slot), None)?)
                    }
                    _ => return Err(Reject::Binding),
                },
                None => Some(self.open_handler(None, None)?),
            }
        } else {
            None
        };

        let start = self.ops.len();
        for h in [cat, fin].into_iter().flatten() {
            self.handlers[h].start = start;
        }
        self.block(&t.try_block, depth)?;
        let body_end = self.ops.len();
        // Normal completion of the body pops every handler entered for this
        // try: the catch body runs unprotected through its own path, and the
        // finally normal copy runs after both pops.
        if cat.is_some() {
            self.push(Op::TryPop)?;
            self.scope_stack.pop();
            if fin.is_some() {
                self.push(Op::TryPop)?;
                self.scope_stack.pop();
                self.handler_depth -= 1;
            }
            self.handler_depth -= 1;
        } else if let Some(h) = fin {
            self.handlers[h].end = body_end;
            self.push(Op::TryPop)?;
            self.scope_stack.pop();
            self.handler_depth -= 1;
        }
        if cat.is_some() {
            self.handlers[cat.unwrap()].end = body_end;
        } else if let Some(h) = fin {
            self.handlers[h].end = body_end;
        }
        // Normal completion skips the catch body and the finally rethrow
        // copy.
        let skip = self.ops.len();
        self.push(Op::Jump(0))?;
        let target = self.ops.len();
        if let Some(h) = cat {
            self.handlers[h].target = target;
        }
        if let Some(slot) = catch_slot {
            self.push(Op::Store(slot))?;
        }
        if let Some(cb) = &t.catch_block {
            if let Some((name, slot)) = &catch_name {
                catch_scope_mark = self.names.len();
                self.names.push((name, *slot));
            }
            self.block(cb.as_slice(), depth)?;
            if catch_scope_mark != usize::MAX {
                self.names.truncate(catch_scope_mark);
            }
        }
        if cat.is_some() {
            if let Some(h) = fin {
                // The finally handler keeps covering the catch body through
                // its table range. Two exits lead here: the body's normal
                // path already popped both handlers before the skip jump;
                // the unwind path enters through the catch with the finally
                // entry still tracked, so this pop belongs to it alone.
                self.handlers[h].end = self.ops.len();
                self.push(Op::TryPop)?;
                after_catch = Some(self.ops.len());
                self.push(Op::Jump(0))?;
            }
        }
        if let Some(h) = fin {
            // Both finally entries grant the bounded recovery budget, like
            // the interpreter's entry into its finally block.
            self.push(Op::GrantGrace)?;
            self.handlers[h].target = self.ops.len();
            self.block(&t.finally_block.as_deref().unwrap(), depth)?;
            self.push(Op::ThrowSlot(err_slot.unwrap()))?;
            let normal = self.ops.len();
            self.ops[skip] = Op::Jump(normal);
            if let Some(idx) = after_catch {
                self.ops[idx] = Op::Jump(normal);
            }
            self.block(&t.finally_block.as_deref().unwrap(), depth)?;
            self.finally_depth -= 1;
        } else {
            self.ops[skip] = Op::Jump(self.ops.len());
        }
        Ok(())
    }

    // Only fuse a known right operand of this exact expression. Peeking
    // at the previous emitted op would be incorrect at a branch join.
    fn binary_rhs(&mut self, op: JsBinOp, rhs: &'a JsExpr, depth: usize) -> Build {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        if let JsExpr::Ident(name) = rhs
            && let Some(slot) = self.local(name)
        {
            return self.push(Op::BinaryLocal(op, slot, name.pos));
        }
        if let JsExpr::Number(n) = rhs {
            return self.push(Op::BinaryNumber(op, *n));
        }
        self.expr(rhs, depth)?;
        self.push(Op::Binary(op))
    }

    fn assignment(
        &mut self,
        op: JsAssignOp,
        target: &'a JsExpr,
        value: &'a JsExpr,
        depth: usize,
    ) -> Build {
        // A chained plain assignment uses the interpreter's dedicated
        // reference stack, including named evaluation.
        if op == JsAssignOp::Assign
            && matches!(
                value,
                JsExpr::Assign {
                    op: JsAssignOp::Assign,
                    ..
                }
            )
        {
            return Err(Reject::Binding);
        }
        if let JsExpr::Member(m) = target
            && !m.optional
            && !classes::special(target)
        {
            self.expr(&m.object, depth)?;
            if op != JsAssignOp::Assign {
                let binary = op.arithmetic().ok_or(Reject::Binding)?;
                self.push(Op::ReadMember(Field::new(&m.prop)))?;
                self.expr(value, depth)?;
                self.push(Op::Binary(binary))?;
            } else {
                self.expr(value, depth)?;
            }
            return self.push(Op::SaveMember(Field::new(&m.prop), self.strict));
        }
        if let JsExpr::Index {
            object,
            index,
            optional: false,
            ..
        } = target
            && !classes::special(target)
            && op == JsAssignOp::Assign
        {
            self.expr(object, depth)?;
            self.expr(index, depth)?;
            self.expr(value, depth)?;
            return self.push(Op::SaveIndex(self.strict));
        }
        let JsExpr::Ident(name) = target else {
            return Err(Reject::Binding);
        };
        self.push(Op::Mark(name.pos))?;
        let Some(i) = self.local(name) else {
            if name == "arguments" {
                return Err(Reject::DynamicScope);
            }
            let key = JsString::from(name.as_str());
            let site = self
                .osr_context
                .then(|| Arc::new(osr::OsrName::new(name.as_str())));
            self.push(match &site {
                Some(site) => Op::OsrResolve(
                    site.clone(),
                    self.strict,
                    op != JsAssignOp::Assign,
                ),
                None => Op::Resolve(
                    key.clone(),
                    self.strict,
                    op != JsAssignOp::Assign,
                ),
            })?;
            self.expr(value, depth)?;
            if op != JsAssignOp::Assign {
                self.push(Op::Binary(op.arithmetic().ok_or(Reject::Binding)?))?;
            }
            return self.push(match site {
                Some(site) => Op::OsrWriteOuter(site, self.strict),
                None => Op::WriteOuter(key, self.strict),
            });
        };
        if op == JsAssignOp::Assign {
            if matches!(
                value,
                JsExpr::Assign {
                    op: JsAssignOp::Assign,
                    ..
                }
            ) {
                // eval_assign_expr has a separate, iterative reference stack.
                return Err(Reject::Binding);
            }
            self.expr(value, depth)?;
            return self.push(Op::Set(i));
        }
        self.push(Op::Read(i))?;
        if let Some(binary) = op.arithmetic() {
            self.expr(value, depth)?;
            self.push(Op::Binary(binary))?;
            self.push(Op::Set(i))
        } else {
            let logic = match op {
                JsAssignOp::Or => JsBinOp::Or,
                JsAssignOp::And => JsBinOp::And,
                JsAssignOp::Nullish => JsBinOp::Nullish,
                _ => return Err(Reject::Binding),
            };
            let at = self.ops.len();
            self.push(Op::Logical(logic, 0))?;
            self.expr(value, depth)?;
            self.push(Op::Set(i))?;
            self.ops[at] = Op::Logical(logic, self.ops.len());
            Ok(())
        }
    }

    fn unary(&mut self, first: JsUnaryOp, mut inner: &'a JsExpr, depth: usize) -> Build {
        // The interpreter charges a chain on unwind, except for typeof
        // applied to an identifier which short-circuits the chain walk.
        let mut ops = vec![first];
        while let JsExpr::Unary(op, e) = inner {
            if depth + ops.len() >= MAX_DEPTH {
                return Err(Reject::Limit);
            }
            ops.push(*op);
            inner = e;
        }
        if ops.last() == Some(&JsUnaryOp::Typeof)
            && let JsExpr::Ident(name) = inner
        {
            self.push(Op::TypeOf(self.local(name).ok_or(Reject::Binding)?))?;
            ops.pop();
            for op in ops.into_iter().rev() {
                self.push(Op::Unary(op))?;
            }
        } else {
            self.push(Op::Step)?;
            self.expr(inner, depth + ops.len() - 1)?;
            let chain = ops.len() > 1;
            for op in ops.into_iter().rev() {
                if chain {
                    self.push(Op::Step)?;
                }
                self.push(Op::Unary(op))?;
            }
        }
        Ok(())
    }

    // Direct return expressions in strict code use return_expr, which
    // propagates a tail position without the logical-chain step.
    fn short_circuit(&mut self, op: JsBinOp, rhs: &'a JsExpr, depth: usize, tail: bool) -> Build {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        let branch = self.ops.len();
        self.push(Op::Logical(op, 0))?;
        if tail {
            self.value(rhs, depth, true)?;
        } else {
            self.push(Op::Step)?;
            if let JsExpr::Binary(next, l, r) = rhs
                && *next == op
            {
                self.expr(l, depth + 1)?;
                self.short_circuit(op, r, depth + 1, false)?;
            } else {
                self.expr(rhs, depth)?;
            }
        }
        self.ops[branch] = Op::Logical(op, self.ops.len());
        Ok(())
    }

    // Match eval_binary_chain: charge each left-spine operator after
    // evaluating its accumulated left value, before the right operand.
    fn spine(&mut self, e: &'a JsExpr, depth: usize) -> Build {
        if depth >= MAX_DEPTH {
            return Err(Reject::Limit);
        }
        let JsExpr::Binary(op, l, r) = e else {
            return self.expr(e, depth);
        };
        if *op == JsBinOp::Pow {
            return Err(Reject::Expression);
        }
        self.spine(l, depth + 1)?;
        self.push(Op::Step)?;
        if matches!(op, JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish) {
            let branch = self.ops.len();
            self.push(Op::Logical(*op, 0))?;
            self.expr(r, depth + 1)?;
            self.ops[branch] = Op::Logical(*op, self.ops.len());
            Ok(())
        } else {
            self.binary_rhs(*op, r, depth + 1)
        }
    }
}
