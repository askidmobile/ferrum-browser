//! Scalar replacement for a non-escaping closure created by a pure global
//! factory in a numeric loop. The captured cell lives in a plan register;
//! one real closure object is materialized when the plan stops.
use super::*;

const MAX_FACTORY_PARAMS: usize = 8;

struct Factory {
    params: Vec<String>,
    cell: String,
    init: JsExpr,
    inner: std::sync::Arc<crate::ast::FunctionAst>,
}

struct ClosureTarget {
    env: EnvId,
    global: bool,
    lexical: bool,
}

fn arithmetic(op: JsBinOp) -> bool {
    matches!(
        op,
        JsBinOp::Add
            | JsBinOp::Sub
            | JsBinOp::Mul
            | JsBinOp::Div
            | JsBinOp::Rem
            | JsBinOp::Pow
            | JsBinOp::Shl
            | JsBinOp::Shr
            | JsBinOp::UShr
            | JsBinOp::BitAnd
            | JsBinOp::BitOr
            | JsBinOp::BitXor
    )
}

fn unary(op: JsUnaryOp) -> bool {
    matches!(op, JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot)
}

fn valid_outer_expr(x: &JsExpr, params: &[String]) -> bool {
    match x {
        JsExpr::Number(_) => true,
        JsExpr::Ident(name) => params.iter().any(|p| p.as_str() == name.as_str()),
        JsExpr::Unary(op, v) if unary(*op) => valid_outer_expr(v, params),
        JsExpr::Binary(op, l, r) if arithmetic(*op) => {
            valid_outer_expr(l, params) && valid_outer_expr(r, params)
        }
        _ => false,
    }
}

fn valid_inner_expr(x: &JsExpr, cell: &str) -> bool {
    match x {
        JsExpr::Number(_) => true,
        JsExpr::Ident(name) => name.as_str() == cell,
        JsExpr::Unary(op, v) if unary(*op) => valid_inner_expr(v, cell),
        JsExpr::Binary(op, l, r) if arithmetic(*op) => {
            valid_inner_expr(l, cell) && valid_inner_expr(r, cell)
        }
        JsExpr::Assign {
            op, target, value, ..
        } => {
            let JsExpr::Ident(name) = &**target else {
                return false;
            };
            name.as_str() == cell
                && (matches!(op, JsAssignOp::Assign) || op.arithmetic().is_some())
                && valid_inner_expr(value, cell)
        }
        JsExpr::Update { target, .. } => {
            let JsExpr::Ident(name) = &**target else {
                return false;
            };
            name.as_str() == cell
        }
        JsExpr::Sequence(items) => {
            !items.is_empty() && items.iter().all(|item| valid_inner_expr(item, cell))
        }
        _ => false,
    }
}

fn valid_inner_body(ast: &crate::ast::FunctionAst, cell: &str) -> bool {
    if ast.constructor.is_some()
        || ast.name.is_some()
        || ast.is_arrow
        || ast.is_method
        || ast.is_async
        || ast.is_generator
        || !ast.simple_params
        || !ast.params.is_empty()
    {
        return false;
    }
    if ast
        .source
        .as_ref()
        .is_some_and(|s| s.needs_arguments || s.needs_target || s.may_eval)
    {
        return false;
    }
    let Some((last, rest)) = ast.body.split_last() else {
        return false;
    };
    if !rest.iter().all(|st| match st {
        JsStmt::Expr(e) => valid_inner_expr(e, cell),
        JsStmt::Empty | JsStmt::Strict => true,
        _ => false,
    }) {
        return false;
    }
    matches!(last, JsStmt::Return(Some(e)) if valid_inner_expr(e, cell))
}

fn analyze_factory(rt: &JsRuntime, fnid: ObjId) -> Option<Factory> {
    let obj = &rt.heap[fnid.0];
    let ObjectKind::Function(JsFunction::User { ast, extra, .. }) = &obj.kind else {
        return None;
    };
    if extra.is_some()
        || ast.constructor.is_some()
        || ast.is_arrow
        || ast.is_method
        || ast.is_async
        || ast.is_generator
        || !ast.simple_params
        || ast.params.len() > MAX_FACTORY_PARAMS
    {
        return None;
    }
    if ast
        .source
        .as_ref()
        .is_some_and(|s| s.needs_arguments || s.needs_target || s.may_eval)
    {
        return None;
    }
    let [JsStmt::VarDecl {
        kind: VarKind::Var | VarKind::Let,
        decls,
    }, JsStmt::Return(Some(ret))] = ast.body.as_slice()
    else {
        return None;
    };
    if decls.len() != 1 {
        return None;
    }
    let (BindingPattern::Ident(cell), Some(init)) = &decls[0] else {
        return None;
    };
    let JsExpr::Function(inner) = ret else {
        return None;
    };
    let mut params = Vec::with_capacity(ast.params.len());
    for param in &ast.params {
        if param.is_rest || param.default.is_some() {
            return None;
        }
        let BindingPattern::Ident(name) = &param.pattern else {
            return None;
        };
        if params.iter().any(|n: &String| n.as_str() == name.as_str()) {
            return None;
        }
        params.push(name.clone());
    }
    if params.iter().any(|n| n == cell) {
        return None;
    }
    if !valid_outer_expr(init, &params) || !valid_inner_body(inner, cell) {
        return None;
    }
    Some(Factory {
        params,
        cell: cell.clone(),
        init: init.clone(),
        inner: inner.clone(),
    })
}

impl<'a> Compiler<'_, 'a> {
    pub(super) fn prepare_closures(&mut self, body: &'a JsStmt) -> Option<()> {
        let JsStmt::Block(list) = body else {
            return Some(());
        };
        for st in list {
            let JsStmt::VarDecl { kind, decls } = st else {
                continue;
            };
            for (pat, init) in decls {
                let (BindingPattern::Ident(name), Some(init)) = (pat, init) else {
                    continue;
                };
                let JsExpr::Call(call) = init else {
                    continue;
                };
                if call.optional {
                    continue;
                }
                let JsExpr::Ident(callee) = &call.callee else {
                    continue;
                };
                let Some(fnid) = self.resolve_closure_factory(callee.as_str()) else {
                    continue;
                };
                let Some(factory) = analyze_factory(&*self.rt, fnid) else {
                    continue;
                };
                if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                    return None;
                }
                if !call.args.iter().all(|a| matches!(a, ArrayElem::Single(_)))
                    || factory.params.len() != call.args.len()
                {
                    return None;
                }
                let target = self.closure_target(name.as_str(), *kind)?;
                let state_entry = self.reg(0.0)?;
                let params = factory
                    .params
                    .into_iter()
                    .map(String::into_boxed_str)
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                self.plan.closures.push(VirtualClosure {
                    name: name.as_str(),
                    decl: st,
                    factory: callee.as_str().into(),
                    cell: factory.cell.into_boxed_str(),
                    params,
                    init: factory.init,
                    inner: factory.inner,
                    env: target.env,
                    global: target.global,
                    lexical: target.lexical,
                    state_entry,
                    current: state_entry,
                    declared: false,
                });
            }
        }
        Some(())
    }

    fn resolve_closure_factory(&self, name: &str) -> Option<ObjId> {
        let rt = &*self.rt;
        if rt.realms.has_children()
            || !matches!(rt.heap[rt.global_obj.0].kind, ObjectKind::Ordinary)
        {
            return None;
        }
        let mut scope = Some(self.env);
        let mut bound = None;
        while let Some(id) = scope {
            let env = &rt.envs[id.0];
            if env.with_object
                || env.with_active
                || env.may_eval
                || rt.modules.alias(id, name)
            {
                return None;
            }
            if let Some(entry) = env.bindings.get(name) {
                if id != rt.global_env || entry.lexical || entry.uninitialized {
                    return None;
                }
                let JsVal::Object(fnid) = entry.val else {
                    return None;
                };
                bound = Some(fnid);
                break;
            }
            scope = env.parent;
        }
        let slot = rt.heap[rt.global_obj.0].props.get(name)?;
        if slot.accessor {
            return None;
        }
        let JsVal::Object(prop_fn) = slot.value else {
            return None;
        };
        match bound {
            Some(fnid) if fnid == prop_fn => Some(fnid),
            Some(_) => None,
            None => Some(prop_fn),
        }
    }

    fn closure_target(&self, name: &str, kind: VarKind) -> Option<ClosureTarget> {
        if self.catch_params.iter().any(|(n, _)| n == name) {
            return None;
        }
        let rt = &*self.rt;
        let mut scope = Some(self.env);
        while let Some(id) = scope {
            let env = &rt.envs[id.0];
            if env.with_object
                || env.with_active
                || env.may_eval
                || rt.modules.alias(id, name)
            {
                return None;
            }
            scope = env.parent;
        }
        match kind {
            VarKind::Let | VarKind::Const => Some(ClosureTarget {
                env: self.env,
                global: false,
                lexical: true,
            }),
            VarKind::Var => {
                let mut scope = Some(self.env);
                let mut found = None;
                while let Some(id) = scope {
                    let env = &rt.envs[id.0];
                    if let Some(entry) = env.bindings.get(name) {
                        found = Some((id, entry));
                        break;
                    }
                    scope = env.parent;
                }
                let (env, entry) = found?;
                if entry.uninitialized
                    || entry.lexical
                    || entry.is_const
                    || entry.readonly_silent
                {
                    return None;
                }
                if env == rt.global_env {
                    if !matches!(rt.heap[rt.global_obj.0].kind, ObjectKind::Ordinary)
                        || rt.realms.has_children()
                        || name.starts_with("on")
                        || matches!(
                            name,
                            "location"
                                | "name"
                                | "status"
                                | "window"
                                | "document"
                                | "undefined"
                                | "import"
                                | "innerWidth"
                                | "innerHeight"
                                | "outerWidth"
                                | "outerHeight"
                                | "screenX"
                                | "screenLeft"
                                | "screenY"
                                | "screenTop"
                        )
                    {
                        return None;
                    }
                    let slot = rt.heap[rt.global_obj.0].props.get(name)?;
                    if slot.accessor || !slot.writable {
                        return None;
                    }
                    Some(ClosureTarget {
                        env,
                        global: true,
                        lexical: false,
                    })
                } else {
                    Some(ClosureTarget {
                        env,
                        global: false,
                        lexical: false,
                    })
                }
            }
            _ => None,
        }
    }

    pub(super) fn declare_virtual_closure(
        &mut self,
        vi: usize,
        stmt: &JsStmt,
        init: Option<&'a JsExpr>,
        d: usize,
    ) -> Option<()> {
        if self.plan.closures[vi].declared
            || !std::ptr::eq(self.plan.closures[vi].decl, stmt)
        {
            return None;
        }
        let Some(JsExpr::Call(call)) = init else {
            return None;
        };
        if call.optional {
            return None;
        }
        let JsExpr::Ident(callee) = &call.callee else {
            return None;
        };
        if callee.as_str() != &*self.plan.closures[vi].factory {
            return None;
        }
        let count = self.plan.closures[vi].params.len();
        if call.args.len() != count {
            return None;
        }
        let mut args = Vec::with_capacity(count);
        for arg in call.args.iter() {
            let ArrayElem::Single(expr) = arg else {
                return None;
            };
            args.push(self.number(expr, d + 1)?);
        }
        let init_expr = self.plan.closures[vi].init.clone();
        let params: Vec<(Box<str>, Reg)> = self.plan.closures[vi]
            .params
            .iter()
            .cloned()
            .zip(args)
            .collect();
        let current = self.outer_num(&init_expr, &params, d + 1)?;
        let closure = &mut self.plan.closures[vi];
        closure.current = current;
        closure.declared = true;
        Some(())
    }

    fn outer_num(
        &mut self,
        x: &JsExpr,
        params: &[(Box<str>, Reg)],
        d: usize,
    ) -> Option<Reg> {
        self.enter(d)?;
        match x {
            JsExpr::Number(n) => self.const_reg(*n),
            JsExpr::Ident(name) => params
                .iter()
                .find(|(n, _)| &**n == name.as_str())
                .map(|(_, reg)| *reg),
            JsExpr::Unary(op, value) if unary(*op) => {
                let n = self.outer_num(value, params, d + 1)?;
                if *op == JsUnaryOp::Plus {
                    Some(n)
                } else {
                    self.unary(*op, n)
                }
            }
            JsExpr::Binary(op, l, r) if arithmetic(*op) => {
                let a = self.outer_num(l, params, d + 1)?;
                let b = self.outer_num(r, params, d + 1)?;
                self.binary(*op, a, b)
            }
            _ => None,
        }
    }

    pub(super) fn virtual_call(&mut self, vi: usize, d: usize) -> Option<Reg> {
        let closure = &self.plan.closures[vi];
        if !closure.declared {
            return None;
        }
        let inner = closure.inner.clone();
        let cell = closure.cell.clone();
        let mut current = closure.current;
        let mut result = None;
        for st in &inner.body {
            match st {
                JsStmt::Expr(expr) => {
                    self.inner_num(expr, &cell, &mut current, d + 1)?;
                }
                JsStmt::Return(Some(expr)) => {
                    result = Some(self.inner_num(expr, &cell, &mut current, d + 1)?);
                    break;
                }
                JsStmt::Empty | JsStmt::Strict => {}
                _ => return None,
            }
        }
        let result = result?;
        self.plan.closures[vi].current = current;
        Some(result)
    }

    fn inner_num(
        &mut self,
        x: &JsExpr,
        cell: &str,
        current: &mut Reg,
        d: usize,
    ) -> Option<Reg> {
        self.enter(d)?;
        match x {
            JsExpr::Number(n) => self.const_reg(*n),
            JsExpr::Ident(name) => (name.as_str() == cell).then_some(*current),
            JsExpr::Unary(op, value) if unary(*op) => {
                let n = self.inner_num(value, cell, current, d + 1)?;
                if *op == JsUnaryOp::Plus {
                    Some(n)
                } else {
                    self.unary(*op, n)
                }
            }
            JsExpr::Binary(op, l, r) if arithmetic(*op) => {
                let a = self.inner_num(l, cell, current, d + 1)?;
                let b = self.inner_num(r, cell, current, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Assign {
                op, target, value, ..
            } => {
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                if name.as_str() != cell {
                    return None;
                }
                let op = match op {
                    JsAssignOp::Assign => None,
                    op => Some(op.arithmetic()?),
                };
                let original = *current;
                let val = self.inner_num(value, cell, current, d + 1)?;
                let val = if let Some(op) = op {
                    self.binary(op, original, val)?
                } else {
                    val
                };
                *current = val;
                Some(val)
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                if name.as_str() != cell {
                    return None;
                }
                let original = *current;
                let by = self.const_reg(*delta)?;
                let next = self.binary(JsBinOp::Add, original, by)?;
                *current = next;
                Some(if *prefix { next } else { original })
            }
            JsExpr::Sequence(items) => {
                let mut last = None;
                for item in items {
                    last = Some(self.inner_num(item, cell, current, d + 1)?);
                }
                last
            }
            _ => None,
        }
    }
}
