//! Control flow for loops whose operand stack is empty at statement
//! boundaries. Every back edge traverses the body's normal Step instruction.
use super::*;

pub(super) struct Loop<'a> {
    label: Option<&'a str>,
    iterator: bool,
    /// Position of this loop's mark in the scope stack; everything above it
    /// is crossed by a break or continue out of the loop.
    scope_pos: usize,
    finally_depth: usize,
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

impl<'a> Builder<'a> {
    fn begin_loop(&mut self, label: &'a Option<String>, iterator: bool) {
        let scope_pos = self.scope_stack.len();
        let loop_index = self.loops.len();
        self.scope_stack.push(ScopeMark::Loop(loop_index));
        self.loops.push(Loop {
            label: label.as_deref(),
            iterator,
            scope_pos,
            finally_depth: self.finally_depth,
            breaks: Vec::new(),
            continues: Vec::new(),
        });
    }

    fn end_loop(&mut self, again: usize) {
        let end = self.ops.len();
        let scope = self.loops.pop().unwrap();
        // A transfer out of this loop already consumed its scope mark.
        if matches!(self.scope_stack.last(), Some(ScopeMark::Loop(_))) {
            self.scope_stack.pop();
        }
        for at in scope.breaks {
            self.ops[at] = Op::Jump(end);
        }
        for at in scope.continues {
            self.ops[at] = Op::Jump(again);
        }
    }

    pub(super) fn transfer(&mut self, label: &Option<String>, resume: bool) -> Build {
        let index = self
            .loops
            .iter()
            .rposition(|scope| label.is_none() || label.as_deref() == scope.label)
            .ok_or(Reject::Loop)?;
        // A break or continue crossing a try/finally boundary must run the
        // handler first; the unit compiler does not model that.
        if self.finally_depth > self.loops[index].finally_depth {
            return Err(Reject::Statement);
        }
        // Exit the crossed scopes inside out: try handlers pop and loop
        // iterators close in actual scope-exit order, so a throwing
        // `return()` of a crossed iterator reaches the handlers that still
        // wrap it, as in the interpreter. A continue leaves the target's own
        // mark in place: its iterator stays open for remaining iterations.
        let boundary = self.loops[index].scope_pos + usize::from(resume);
        let crossed = self.scope_stack[boundary..].to_vec();
        for mark in crossed.iter().rev() {
            match mark {
                ScopeMark::Try => self.push(Op::TryPop)?,
                ScopeMark::Loop(i) => {
                    if self.loops[*i].iterator {
                        self.push(Op::IterClose)?;
                    }
                }
            }
        }
        // The scope stack describes the static structure at this point:
        // alternative transfers from the same position need the same marks.
        let target = &mut self.loops[index];
        if resume {
            target.continues.push(self.ops.len());
        } else {
            target.breaks.push(self.ops.len());
        }
        self.push(Op::Jump(0))
    }

    pub(super) fn can_tail_call(&self) -> bool {
        // A tail call inside a try body would leave before the invocation
        // could throw, bypassing the catch handler entirely.
        self.strict && self.handler_depth == 0 && !self.loops.iter().any(|scope| scope.iterator)
    }

    pub(super) fn counted(
        &mut self,
        label: &'a Option<String>,
        init: Option<&'a JsStmt>,
        test: Option<&'a JsExpr>,
        step: Option<&'a JsExpr>,
        body: &'a JsStmt,
        depth: usize,
    ) -> Build {
        // Keep straight-line arithmetic loops on the numeric register VM
        // even when all warmup invocations used very short trip counts.
        if test.is_some_and(|e| arithmetic(e, depth)) && arithmetic_body(body, depth) {
            return Err(Reject::Loop);
        }
        // A closure table loop nested inside the body is handled by the
        // numeric VM as one nested plan; leave the whole function to the AST
        // interpreter so the outer loop can warm into that plan.
        if has_nested_index_call_for(body, depth) {
            return Err(Reject::Loop);
        }
        // Each visit to a block reuses its slots. A captured lexical
        // binding needs a separate environment per iteration instead.
        if for_parts_may_capture(test, step, body)
            || init.is_some_and(|s| for_parts_may_capture(None, None, s))
        {
            return Err(Reject::Closure);
        }
        let scope = self.names.len();
        if let Some(init) = init {
            self.enter_scope(std::slice::from_ref(init))?;
            self.stmt(init, depth)?;
        }
        let head = self.ops.len();
        if let Some(test) = test {
            self.expr(test, depth)?;
        }
        let branch = self.ops.len();
        if test.is_some() {
            self.push(Op::Branch(0))?;
        }
        self.begin_loop(label, false);
        self.stmt(body, depth)?;
        let again = self.ops.len();
        if let Some(step) = step {
            self.expr(step, depth)?;
            self.push(Op::Pop)?;
        }
        self.push(Op::Jump(head))?;
        if test.is_some() {
            self.ops[branch] = Op::Branch(self.ops.len());
        }
        self.end_loop(again);
        self.leave_scope(scope);
        Ok(())
    }

    pub(super) fn do_while(&mut self, d: &'a DoWhileStmt, depth: usize) -> Build {
        if for_parts_may_capture(Some(&d.cond), None, &d.body) {
            return Err(Reject::Closure);
        }
        self.begin_loop(&d.label, false);
        let head = self.ops.len();
        self.stmt(&d.body, depth)?;
        let again = self.ops.len();
        self.expr(&d.cond, depth)?;
        self.push(Op::Branch(self.ops.len() + 2))?;
        self.push(Op::Jump(head))?;
        self.end_loop(again);
        Ok(())
    }

    pub(super) fn for_of(&mut self, f: &'a ForInOfStmt, depth: usize) -> Build {
        if for_parts_may_capture(Some(&f.iterable), None, &f.body) {
            return Err(Reject::Closure);
        }
        let BindingPattern::Ident(name) = &f.pattern else {
            return Err(Reject::Binding);
        };
        let scope = self.names.len();
        let slot = match f.var_kind {
            Some(kind @ (VarKind::Let | VarKind::Const)) => {
                let slot = self.declare(name, kind)?;
                // The RHS of for (let x of x) sees the head's TDZ.
                self.push(Op::Enter(1u64 << slot))?;
                slot
            }
            Some(VarKind::Var) | None => self.local(name).ok_or(Reject::Binding)?,
            _ => return Err(Reject::Binding),
        };
        self.expr(&f.iterable, depth)?;
        self.push(Op::IterOpen)?;
        let head = self.ops.len();
        self.push(Op::IterNext(0))?;
        if f.var_kind.is_some() {
            self.push(Op::Store(slot))?;
        } else {
            self.push(Op::Set(slot))?;
            self.push(Op::Pop)?;
        }
        self.begin_loop(&f.label, true);
        self.stmt(&f.body, depth)?;
        self.push(Op::Jump(head))?;
        self.ops[head] = Op::IterNext(self.ops.len());
        self.end_loop(head);
        self.leave_scope(scope);
        Ok(())
    }
}

// Deliberately conservative. A numeric recurrence benefits from the
// guarded native tier. A branch, method call, or local lexical declaration
// needs ordinary control flow instead.
fn arithmetic_body(s: &JsStmt, depth: usize) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    match s {
        JsStmt::Empty => true,
        JsStmt::Block(list) => list.iter().all(|s| arithmetic_body(s, depth + 1)),
        JsStmt::VarDecl {
            kind: VarKind::Var,
            decls,
        } => decls
            .iter()
            .all(|(_, value)| value.as_ref().is_none_or(|e| arithmetic(e, depth + 1))),
        JsStmt::Expr(e) => arithmetic(e, depth + 1),
        _ => false,
    }
}

fn has_nested_index_call_for(s: &JsStmt, depth: usize) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    match s {
        JsStmt::Block(list) => list.iter().any(|s| has_nested_index_call_for(s, depth + 1)),
        JsStmt::If(i) => {
            has_nested_index_call_for(&i.then_branch, depth + 1)
                || i.else_branch
                    .as_ref()
                    .is_some_and(|e| has_nested_index_call_for(e, depth + 1))
        }
        JsStmt::For(f) => {
            contains_index_call_stmt(&f.body, depth + 1)
                || has_nested_index_call_for(&f.body, depth + 1)
        }
        JsStmt::Try(t) => {
            t.try_block.iter().any(|s| has_nested_index_call_for(s, depth + 1))
                || t.catch_block
                    .as_ref()
                    .is_some_and(|l| l.iter().any(|s| has_nested_index_call_for(s, depth + 1)))
                || t.finally_block
                    .as_ref()
                    .is_some_and(|l| l.iter().any(|s| has_nested_index_call_for(s, depth + 1)))
        }
        _ => false,
    }
}

fn contains_index_call_stmt(s: &JsStmt, depth: usize) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    match s {
        JsStmt::Block(list) => list.iter().any(|s| contains_index_call_stmt(s, depth + 1)),
        JsStmt::Expr(e) | JsStmt::Throw(e) | JsStmt::Return(Some(e)) => contains_index_call_expr(e, depth + 1),
        JsStmt::If(i) => {
            contains_index_call_expr(&i.cond, depth + 1)
                || contains_index_call_stmt(&i.then_branch, depth + 1)
                || i.else_branch
                    .as_ref()
                    .is_some_and(|e| contains_index_call_stmt(e, depth + 1))
        }
        JsStmt::VarDecl { decls, .. } => decls.iter().any(|(_, v)| {
            v.as_ref().is_some_and(|e| contains_index_call_expr(e, depth + 1))
        }),
        JsStmt::For(f) => {
            f.init.as_ref().is_some_and(|s| contains_index_call_stmt(s, depth + 1))
                || f.cond.as_ref().is_some_and(|e| contains_index_call_expr(e, depth + 1))
                || f.step.as_ref().is_some_and(|e| contains_index_call_expr(e, depth + 1))
                || contains_index_call_stmt(&f.body, depth + 1)
        }
        _ => false,
    }
}

fn contains_index_call_expr(e: &JsExpr, depth: usize) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    match e {
        JsExpr::Call(c) => {
            matches!(c.callee, JsExpr::Index { .. })
                || contains_index_call_expr(&c.callee, depth + 1)
                || c.args.iter().any(|a| match a {
                    ArrayElem::Single(e) | ArrayElem::Spread(e) => contains_index_call_expr(e, depth + 1),
                    ArrayElem::Hole => false,
                })
        }
        JsExpr::Binary(_, l, r) => {
            contains_index_call_expr(l, depth + 1) || contains_index_call_expr(r, depth + 1)
        }
        JsExpr::Unary(_, v) | JsExpr::Update { target: v, .. } => {
            contains_index_call_expr(v, depth + 1)
        }
        JsExpr::Assign { target, value, .. } => {
            contains_index_call_expr(target, depth + 1)
                || contains_index_call_expr(value, depth + 1)
        }
        JsExpr::Member(m) => contains_index_call_expr(&m.object, depth + 1),
        JsExpr::Index { object, index, .. } => {
            contains_index_call_expr(object, depth + 1)
                || contains_index_call_expr(index, depth + 1)
        }
        JsExpr::Ternary(c, a, b) => {
            contains_index_call_expr(c, depth + 1)
                || contains_index_call_expr(a, depth + 1)
                || contains_index_call_expr(b, depth + 1)
        }
        JsExpr::Sequence(items) => items.iter().any(|e| contains_index_call_expr(e, depth + 1)),
        _ => false,
    }
}

fn arithmetic(e: &JsExpr, depth: usize) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    let plain = |e: &JsExpr| arithmetic(e, depth + 1);
    match e {
        JsExpr::Number(_) | JsExpr::Ident(_) | JsExpr::This => true,
        JsExpr::Assign { target, value, .. } => plain(target) && plain(value),
        JsExpr::Update { target, .. } | JsExpr::Unary(_, target) => plain(target),
        JsExpr::Binary(_, a, b)
        | JsExpr::Index {
            object: a,
            index: b,
            ..
        } => plain(a) && plain(b),
        JsExpr::Member(m) => m.prop == "length" || matches!(m.object, JsExpr::This),
        JsExpr::Call(c) => matches!(&c.callee, JsExpr::Member(m)
            if matches!(m.prop.as_str(), "charAt" | "charCodeAt" | "fromCharCode")),
        JsExpr::Sequence(exprs) => exprs.iter().all(plain),
        _ => false,
    }
}
