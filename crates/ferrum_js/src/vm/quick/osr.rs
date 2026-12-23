//! Hot-loop tiering (prototype C): an AST `for`/`while` loop that stays in
//! the interpreter compiles its condition/body/step continuation into the
//! existing quick bytecode tier after [`OSR_WARMUP`] iterations and switches
//! to the compiled program from the current loop state.
//!
//! The synthetic function has no parameters besides the completion-value
//! accumulator and runs with the loop's environment as its closure, so
//! outer bindings stay in the same environments as in the AST interpreter.
//! `var` declarations inside the region are rewritten to assignments (they
//! are already hoisted) and statements that could make the region
//! incompatible (lexical declarations, closures, labeled transfers out of
//! the region, `return`/`yield`/`await`, `with`, direct `eval`, `arguments`,
//! `finally`, function/class declarations, and everything the quick
//! compiler rejects) decline the translation and leave the loop in AST.
use super::*;
use std::sync::OnceLock;

/// Iterations spent in the AST before compiling the loop continuation.
const OSR_WARMUP: u32 = 200;
/// Hidden parameter carrying the loop's completion value (`last`) into the
/// compiled continuation. NUL cannot occur in a parsed identifier, so this
/// name can never shadow a binding from the source program.
const PARAM_LAST: &str = "\0osr_last";

#[derive(Debug)]
struct OsrProgram {
    program: Program,
    live: bool,
}

/// Stable identifier site embedded in OSR bytecode. Its address is the key
/// into the runtime identifier cache, so reads, assignments and updates stay
/// validated against the current environment and property descriptors while
/// avoiding a full lookup on every iteration.
#[derive(Debug)]
pub(crate) struct OsrName {
    name: JsString,
    site: IdentExpr,
}

impl OsrName {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: JsString::from(name),
            site: IdentExpr::new(name, 0),
        }
    }

    #[inline]
    pub(crate) fn key(&self) -> usize {
        self as *const Self as usize
    }

    #[inline]
    pub(crate) fn name_str(&self) -> &str {
        &self.name
    }

    #[inline]
    pub(super) fn read(&self, rt: &mut JsRuntime, env: EnvId) -> Result<JsVal, JsVal> {
        rt.lookup_ident_cached(self.key(), env, &self.site)
    }

    #[inline]
    pub(super) fn resolve(
        &self,
        rt: &mut JsRuntime,
        env: EnvId,
    ) -> Result<crate::vm::assignment::NameRef, JsVal> {
        rt.osr_name_ref(env, &self.name, self.key())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Shape<'a> {
    For(&'a ForStmt),
    While(&'a WhileStmt),
}

/// Checks the loop's OSR state and, once compiled, executes the remainder of
/// the loop in bytecode. Returns `Ok(true)` when the loop has completed (the
/// caller breaks out of the AST loop with `Normal(*last)`), `Ok(false)` to
/// continue in the AST interpreter, or the thrown value.
pub(crate) fn run_osr(
    hot: &LoopHot,
    shape: Shape<'_>,
    rt: &mut JsRuntime,
    env: EnvId,
    this_val: &JsVal,
    last: &mut JsVal,
    live: bool,
) -> Result<bool, JsVal> {
    if mode() == QuickMode::Off {
        return Ok(false);
    }
    if rt.envs[env.0].with_active {
        return Ok(false);
    }
    if let Some(code) = hot.osr_code.get() {
        let Some(osr) = code.downcast_ref::<OsrProgram>() else {
            return Ok(false);
        };
        if osr.live != live || has_dynamic_scope(rt, env) {
            return Ok(false);
        }
        return run_program(&osr.program, rt, env, this_val, last, live).map(|()| true);
    }
    if hot.osr_declined.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let hits = hot.osr_hits.fetch_add(1, Ordering::Relaxed).saturating_add(1);
    if hits < OSR_WARMUP {
        return Ok(false);
    }
    if has_dynamic_scope(rt, env) {
        return Ok(false);
    }
    let strict = rt.envs[env.0].strict;
    let ast = match build_loop(shape, strict, live) {
        Ok(ast) => ast,
        Err(()) => {
            hot.osr_declined.store(true, Ordering::Relaxed);
            return Ok(false);
        }
    };
    let program = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compile(&ast))) {
        Ok(Ok(program)) => program,
        _ => {
            hot.osr_declined.store(true, Ordering::Relaxed);
            return Ok(false);
        }
    };
    let boxed: Box<dyn std::any::Any + Send + Sync> = Box::new(OsrProgram { program, live });
    let _ = hot.osr_code.set(boxed);
    let Some(code) = hot.osr_code.get() else {
        return Ok(false);
    };
    let Some(osr) = code.downcast_ref::<OsrProgram>() else {
        return Ok(false);
    };
    if osr.live != live {
        return Ok(false);
    }
    run_program(&osr.program, rt, env, this_val, last, live).map(|()| true)
}

fn has_dynamic_scope(rt: &JsRuntime, env: EnvId) -> bool {
    let mut current = Some(env);
    while let Some(id) = current {
        let scope = &rt.envs[id.0];
        if scope.with_active || scope.with_object {
            return true;
        }
        current = scope.parent;
    }
    false
}

fn run_program(
    program: &Program,
    rt: &mut JsRuntime,
    env: EnvId,
    this_val: &JsVal,
    last: &mut JsVal,
    live: bool,
) -> Result<(), JsVal> {
    let mut next = None;
    let value = if live {
        program.run(rt, env, this_val, std::slice::from_ref(last), false, &mut next)?
    } else {
        program.run(rt, env, this_val, &[], false, &mut next)?
    };
    debug_assert!(next.is_none());
    *last = value;
    Ok(())
}

#[derive(Clone)]
enum Frame {
    /// Statement-list completion accumulator: `Some(value)` when `h` is true.
    Seq { h: String, v: String },
    /// `If` branch or `try` boundary: a `Break`/`Continue` without a carried
    /// value carries `undefined` (`StmtFlow::statement`).
    Barrier,
    /// Enclosing loop boundary. Exiting a nested loop carries its `last`
    /// when the inner sequences had no value.
    Loop { last: String },
}

struct LoopInfo {
    label: Option<String>,
    last: String,
}

#[derive(Clone)]
struct Acc {
    h: String,
    v: String,
}

struct Builder {
    serial: u32,
    hidden: Vec<String>,
    frames: Vec<Frame>,
    loops: Vec<LoopInfo>,
}

pub(super) fn build_loop(shape: Shape<'_>, strict: bool, live: bool) -> Result<FunctionAst, ()> {
    // The AST object-literal path uses a cached shape layout that the quick
    // `Op::Object`/`Op::Define` sequence does not match; scanning a region
    // with object literals regressed the mixed page workload by 10%.
    if region_has_object_literal(shape) {
        return Err(());
    }
    if !live {
        return build_simple_loop(shape, strict);
    }
    let mut b = Builder {
        serial: 0,
        hidden: Vec::new(),
        frames: Vec::new(),
        loops: Vec::new(),
    };
    let root = match shape {
        Shape::For(f) => b.build_root_for(f)?,
        Shape::While(w) => b.build_root_while(w)?,
    };
    let mut body = root;
    body.push(JsStmt::Return(Some(ident(PARAM_LAST))));
    let mut full = Vec::with_capacity(body.len() + 1);
    if !b.hidden.is_empty() {
        let decls = b
            .hidden
            .iter()
            .map(|name| (BindingPattern::Ident(name.clone()), None))
            .collect();
        full.push(JsStmt::VarDecl {
            kind: VarKind::Var,
            decls,
        });
    }
    full.extend(body);
    Ok(synthetic_function(
        full,
        strict,
        vec![ParamSpec {
            pattern: BindingPattern::Ident(PARAM_LAST.to_string()),
            default: None,
            is_rest: false,
        }],
    ))
}

fn region_has_object_literal(shape: Shape<'_>) -> bool {
    fn expr(e: &JsExpr, depth: usize) -> bool {
        if depth >= 128 {
            return true;
        }
        let d = depth + 1;
        match e {
            JsExpr::Object(_) | JsExpr::Function(_) | JsExpr::Class(_) => true,
            JsExpr::Ident(_)
            | JsExpr::Undefined
            | JsExpr::Null
            | JsExpr::Bool(_)
            | JsExpr::Number(_)
            | JsExpr::BigInt(_)
            | JsExpr::Str(_)
            | JsExpr::Regex(_)
            | JsExpr::This
            | JsExpr::NewTarget
            | JsExpr::Super => false,
            JsExpr::Member(m) => expr(&m.object, d),
            JsExpr::Index { object, index, .. } => expr(object, d) || expr(index, d),
            JsExpr::Call(c) => {
                expr(&c.callee, d)
                    || c.args.iter().any(|a| match a {
                        ArrayElem::Single(e) | ArrayElem::Spread(e) => expr(e, d),
                        ArrayElem::Hole => false,
                    })
            }
            JsExpr::New(n) => {
                expr(&n.callee, d)
                    || n.args.iter().any(|a| match a {
                        ArrayElem::Single(e) | ArrayElem::Spread(e) => expr(e, d),
                        ArrayElem::Hole => false,
                    })
            }
            JsExpr::Unary(_, e)
            | JsExpr::Delete(e)
            | JsExpr::OptionalChain(e)
            | JsExpr::Await(e)
            | JsExpr::Yield(e, _)
            | JsExpr::Update { target: e, .. } => expr(e, d),
            JsExpr::PrivateIn(b) => expr(&b.1, d),
            JsExpr::Binary(_, a, b) => expr(a, d) || expr(b, d),
            JsExpr::Ternary(a, b, c) => expr(a, d) || expr(b, d) || expr(c, d),
            JsExpr::Assign { target, value, .. } => expr(target, d) || expr(value, d),
            JsExpr::DestructureAssign { value, .. } => expr(value, d),
            JsExpr::Sequence(list) => list.iter().any(|e| expr(e, d)),
            JsExpr::Array(items) => items.iter().any(|a| match a {
                ArrayElem::Single(e) | ArrayElem::Spread(e) => expr(e, d),
                ArrayElem::Hole => false,
            }),
            JsExpr::Template(t) => t.exprs.iter().any(|e| expr(e, d)),
            JsExpr::TaggedTemplate(t) => {
                expr(&t.tag, d) || t.exprs.iter().any(|e| expr(e, d))
            }
        }
    }
    fn stmt(s: &JsStmt, depth: usize) -> bool {
        if depth >= 128 {
            return true;
        }
        let d = depth + 1;
        match s {
            JsStmt::Empty | JsStmt::Strict | JsStmt::Break(_) | JsStmt::Continue(_) => false,
            JsStmt::Block(list) => list.iter().any(|s| stmt(s, d)),
            JsStmt::Labeled(_, inner) => stmt(inner, d),
            JsStmt::Expr(e) | JsStmt::Throw(e) => expr(e, d),
            JsStmt::Return(e) => e.as_ref().is_some_and(|e| expr(e, d)),
            JsStmt::VarDecl { decls, .. } => {
                decls.iter().any(|(_, init)| init.as_ref().is_some_and(|e| expr(e, d)))
            }
            JsStmt::If(i) => {
                expr(&i.cond, d)
                    || stmt(&i.then_branch, d)
                    || i.else_branch.as_ref().is_some_and(|e| stmt(e, d))
            }
            JsStmt::While(w) => expr(&w.cond, d) || stmt(&w.body, d),
            JsStmt::DoWhile(w) => expr(&w.cond, d) || stmt(&w.body, d),
            JsStmt::For(f) => {
                f.init.as_ref().is_some_and(|i| stmt(i, d))
                    || f.cond.as_ref().is_some_and(|e| expr(e, d))
                    || f.step.as_ref().is_some_and(|e| expr(e, d))
                    || stmt(&f.body, d)
            }
            JsStmt::ForInOf(f) => expr(&f.iterable, d) || stmt(&f.body, d),
            JsStmt::Switch(sw) => {
                expr(&sw.discriminant, d)
                    || sw.cases.iter().any(|(e, body)| {
                        e.as_ref().is_some_and(|e| expr(e, d))
                            || body.iter().any(|s| stmt(s, d))
                    })
            }
            JsStmt::With(w) => expr(&w.0, d) || stmt(&w.1, d),
            JsStmt::Try(t) => {
                t.try_block.iter().any(|s| stmt(s, d))
                    || t.catch_block
                        .as_ref()
                        .is_some_and(|b| b.iter().any(|s| stmt(s, d)))
                    || t.finally_block
                        .as_ref()
                        .is_some_and(|b| b.iter().any(|s| stmt(s, d)))
            }
            JsStmt::FuncDecl(_) | JsStmt::ClassDecl(_) => true,
        }
    }
    match shape {
        Shape::For(f) => {
            f.init.as_ref().is_some_and(|i| stmt(i, 0))
                || f.cond.as_ref().is_some_and(|e| expr(e, 0))
                || f.step.as_ref().is_some_and(|e| expr(e, 0))
                || stmt(&f.body, 0)
        }
        Shape::While(w) => expr(&w.cond, 0) || stmt(&w.body, 0),
    }
}

fn synthetic_function(
    body: Vec<JsStmt>,
    strict: bool,
    params: Vec<ParamSpec>,
) -> FunctionAst {
    let has_declarations = FunctionAst::compute_has_declarations(&body);
    let origin = ScriptOrigin::new(Arc::from(""), None);
    FunctionAst {
        constructor: None,
        implicit: false,
        strict,
        source: Some(FunctionSource {
            origin,
            needs_arguments: false,
            needs_target: false,
            may_eval: false,
            params_start: 0,
            start: 0,
            end: 0,
        }),
        name: None,
        params,
        body,
        is_arrow: false,
        is_method: false,
        is_async: false,
        is_generator: false,
        has_declarations,
        simple_params: true,
        fast_num: None,
        quick: Site::default(),
        hoist_plan: OnceLock::new(),
        coroutine_code: OnceLock::new(),
        v2: OnceLock::new(),
    }
}

/// Completion value is discarded by the enclosing sequence: compile the
/// loop without any completion-value tracking. Only the `var` declaration
/// rewrite and the refusal rules remain.
fn build_simple_loop(shape: Shape<'_>, strict: bool) -> Result<FunctionAst, ()> {
    let root = match shape {
        Shape::For(f) => {
            if let Some(init) = &f.init {
                match init {
                    JsStmt::VarDecl {
                        kind: VarKind::Var, ..
                    }
                    | JsStmt::Expr(_) => {}
                    _ => return Err(()),
                }
            }
            let body = simple_stmt(&f.body)?;
            JsStmt::For(Box::new(ForStmt {
                label: f.label.clone(),
                init: None,
                cond: f.cond.clone(),
                step: f.step.clone(),
                body,
                ic: LoopIc::new(),
            }))
        }
        Shape::While(w) => {
            let body = simple_stmt(&w.body)?;
            JsStmt::While(Box::new(WhileStmt {
                label: w.label.clone(),
                cond: w.cond.clone(),
                body,
                hot: LoopHot::new(),
            }))
        }
    };
    Ok(synthetic_function(vec![root], strict, Vec::new()))
}

fn simple_list(list: &[JsStmt]) -> Result<Vec<JsStmt>, ()> {
    let mut code = Vec::new();
    for stmt in list {
        code.extend(simple_to_list(stmt)?);
    }
    Ok(code)
}

fn simple_stmt(stmt: &JsStmt) -> Result<JsStmt, ()> {
    let mut code = simple_to_list(stmt)?;
    match code.len() {
        0 => Ok(JsStmt::Empty),
        1 => Ok(code.pop().unwrap()),
        _ => Ok(JsStmt::Block(code)),
    }
}

fn simple_to_list(stmt: &JsStmt) -> Result<Vec<JsStmt>, ()> {
    match stmt {
        JsStmt::Empty | JsStmt::Strict => Ok(Vec::new()),
        JsStmt::Expr(e) => Ok(vec![JsStmt::Expr(e.clone())]),
        JsStmt::VarDecl { kind, decls } => {
            if *kind != VarKind::Var {
                return Err(());
            }
            let mut code = Vec::new();
            for (pattern, init) in decls {
                let BindingPattern::Ident(name) = pattern else {
                    return Err(());
                };
                if let Some(expr) = init {
                    code.push(JsStmt::Expr(JsExpr::Assign {
                        op: JsAssignOp::Assign,
                        infer_name: false,
                        pos: 0,
                        target: Box::new(ident(name)),
                        value: Box::new(expr.clone()),
                    }));
                }
            }
            Ok(code)
        }
        JsStmt::Block(list) => Ok(vec![JsStmt::Block(simple_list(list)?)]),
        JsStmt::If(i) => Ok(vec![JsStmt::If(Box::new(IfStmt {
            cond: i.cond.clone(),
            then_branch: simple_stmt(&i.then_branch)?,
            else_branch: match &i.else_branch {
                Some(eb) => Some(simple_stmt(eb)?),
                None => None,
            },
        }))]),
        JsStmt::For(f) => {
            let init = match &f.init {
                None => None,
                Some(init) => match init {
                    JsStmt::VarDecl {
                        kind: VarKind::Var, ..
                    }
                    | JsStmt::Expr(_) => Some(simple_stmt(init)?),
                    _ => return Err(()),
                },
            };
            Ok(vec![JsStmt::For(Box::new(ForStmt {
                label: f.label.clone(),
                init,
                cond: f.cond.clone(),
                step: f.step.clone(),
                body: simple_stmt(&f.body)?,
                ic: LoopIc::new(),
            }))])
        }
        JsStmt::While(w) => Ok(vec![JsStmt::While(Box::new(WhileStmt {
            label: w.label.clone(),
            cond: w.cond.clone(),
            body: simple_stmt(&w.body)?,
            hot: LoopHot::new(),
        }))]),
        JsStmt::DoWhile(d) => Ok(vec![JsStmt::DoWhile(Box::new(DoWhileStmt {
            label: d.label.clone(),
            body: simple_stmt(&d.body)?,
            cond: d.cond.clone(),
        }))]),
        JsStmt::Break(label) => Ok(vec![JsStmt::Break(label.clone())]),
        JsStmt::Continue(label) => Ok(vec![JsStmt::Continue(label.clone())]),
        JsStmt::Throw(e) => Ok(vec![JsStmt::Throw(e.clone())]),
        JsStmt::Try(t) => {
            if let Some(pattern) = &t.catch_param
                && !matches!(&**pattern, BindingPattern::Ident(_))
            {
                return Err(());
            }
            Ok(vec![JsStmt::Try(Box::new(TryStmt {
                try_block: simple_list(&t.try_block)?,
                catch_param: t.catch_param.clone(),
                catch_block: match &t.catch_block {
                    Some(cb) => Some(simple_list(cb)?),
                    None => None,
                },
                finally_block: match &t.finally_block {
                    Some(fb) => Some(simple_list(fb)?),
                    None => None,
                },
            }))])
        }
        _ => Err(()),
    }
}

fn ident(name: &str) -> JsExpr {
    JsExpr::Ident(IdentExpr::new(name, 0))
}

fn assign(target: &str, value: JsExpr) -> JsStmt {
    JsStmt::Expr(JsExpr::Assign {
        op: JsAssignOp::Assign,
        infer_name: false,
        pos: 0,
        target: Box::new(ident(target)),
        value: Box::new(value),
    })
}

fn set_flag(name: &str, value: bool) -> JsStmt {
    assign(name, JsExpr::Bool(value))
}

fn if_stmt(cond: JsExpr, then: Vec<JsStmt>, els: Option<Vec<JsStmt>>) -> JsStmt {
    JsStmt::If(Box::new(IfStmt {
        cond,
        then_branch: JsStmt::Block(then),
        else_branch: els.map(JsStmt::Block),
    }))
}

fn ternary_value(h: &str, v: &str) -> JsExpr {
    JsExpr::Ternary(
        Box::new(ident(h)),
        Box::new(ident(v)),
        Box::new(JsExpr::Undefined),
    )
}

impl Builder {
    fn fresh(&mut self, tag: &str) -> String {
        let name = format!("\0osr{}{}", self.serial, tag);
        self.serial += 1;
        self.hidden.push(name.clone());
        name
    }

    fn new_acc(&mut self) -> Acc {
        Acc {
            h: self.fresh("h"),
            v: self.fresh("v"),
        }
    }

    fn push_loop(&mut self, label: Option<String>, last: &str) {
        self.loops.push(LoopInfo {
            label,
            last: last.to_string(),
        });
        self.frames.push(Frame::Loop {
            last: last.to_string(),
        });
    }

    fn pop_loop(&mut self) {
        self.frames.pop();
        self.loops.pop();
    }

    fn build_root_for(&mut self, f: &ForStmt) -> Result<Vec<JsStmt>, ()> {
        if let Some(init) = &f.init {
            match init {
                JsStmt::VarDecl {
                    kind: VarKind::Var, ..
                }
                | JsStmt::Expr(_) => {}
                _ => return Err(()),
            }
        }
        self.push_loop(f.label.clone(), PARAM_LAST);
        let body = self.transform_loop_body(&f.body, PARAM_LAST);
        self.pop_loop();
        let body = body?;
        Ok(vec![JsStmt::For(Box::new(ForStmt {
            label: f.label.clone(),
            init: None,
            cond: f.cond.clone(),
            step: f.step.clone(),
            body,
            ic: LoopIc::new(),
        }))])
    }

    fn build_root_while(&mut self, w: &WhileStmt) -> Result<Vec<JsStmt>, ()> {
        self.push_loop(w.label.clone(), PARAM_LAST);
        let body = self.transform_loop_body(&w.body, PARAM_LAST);
        self.pop_loop();
        let body = body?;
        Ok(vec![JsStmt::While(Box::new(WhileStmt {
            label: w.label.clone(),
            cond: w.cond.clone(),
            body,
            hot: LoopHot::new(),
        }))])
    }

    /// Wraps a loop body so each iteration delivers its completion value to
    /// `last` unless the body completed empty.
    fn transform_loop_body(&mut self, body: &JsStmt, last: &str) -> Result<JsStmt, ()> {
        let acc = self.new_acc();
        let mut list = vec![set_flag(&acc.h, false)];
        let converted = self.transform_stmt(body, &acc)?;
        list.extend(converted);
        list.push(if_stmt(
            ident(&acc.h),
            vec![assign(last, ident(&acc.v))],
            None,
        ));
        Ok(JsStmt::Block(list))
    }

    fn transform_list(&mut self, list: &[JsStmt], out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let mut code = Vec::new();
        for stmt in list {
            let converted = self.transform_stmt(stmt, out)?;
            code.extend(converted);
        }
        Ok(code)
    }

    fn transform_block(&mut self, list: &[JsStmt], out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let inner = self.new_acc();
        let mut code = vec![set_flag(&inner.h, false)];
        self.frames.push(Frame::Seq {
            h: inner.h.clone(),
            v: inner.v.clone(),
        });
        let converted = self.transform_list(list, &inner);
        self.frames.pop();
        code.extend(converted?);
        // A block completing with a value sets the enclosing accumulator;
        // an empty completion leaves it unchanged.
        code.push(if_stmt(
            ident(&inner.h),
            vec![
                assign(&out.v, ident(&inner.v)),
                set_flag(&out.h, true),
            ],
            None,
        ));
        Ok(code)
    }

    fn transform_var_decl(
        &mut self,
        kind: VarKind,
        decls: &[(BindingPattern, Option<JsExpr>)],
    ) -> Result<Vec<JsStmt>, ()> {
        if kind != VarKind::Var {
            return Err(());
        }
        let mut code = Vec::new();
        for (pattern, init) in decls {
            let BindingPattern::Ident(name) = pattern else {
                return Err(());
            };
            if let Some(expr) = init {
                // `var` bindings are hoisted already; the initializer is an
                // assignment to the outer binding and has empty completion.
                code.push(JsStmt::Expr(JsExpr::Assign {
                    op: JsAssignOp::Assign,
                    infer_name: false,
                    pos: 0,
                    target: Box::new(ident(name)),
                    value: Box::new(expr.clone()),
                }));
            }
        }
        Ok(code)
    }

    fn transform_branch(&mut self, stmt: &JsStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let br = self.new_acc();
        let mut code = vec![set_flag(&br.h, false)];
        self.frames.push(Frame::Barrier);
        let converted = self.transform_stmt(stmt, &br);
        self.frames.pop();
        code.extend(converted?);
        // Branch statements pass through `StmtFlow::statement`: an empty
        // completion becomes `undefined`.
        code.push(assign(&out.v, ternary_value(&br.h, &br.v)));
        code.push(set_flag(&out.h, true));
        Ok(code)
    }

    fn transform_if(&mut self, i: &IfStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let then_code = self.transform_branch(&i.then_branch, out)?;
        let else_code = match &i.else_branch {
            Some(eb) => self.transform_branch(eb, out)?,
            None => vec![
                assign(&out.v, JsExpr::Undefined),
                set_flag(&out.h, true),
            ],
        };
        Ok(vec![JsStmt::If(Box::new(IfStmt {
            cond: i.cond.clone(),
            then_branch: JsStmt::Block(then_code),
            else_branch: Some(JsStmt::Block(else_code)),
        }))])
    }

    fn transform_for(&mut self, f: &ForStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let last = self.fresh("l");
        let mut code = Vec::new();
        if let Some(init) = &f.init {
            match init {
                JsStmt::VarDecl {
                    kind: VarKind::Var,
                    decls,
                } => {
                    code.extend(self.transform_var_decl(VarKind::Var, decls)?);
                }
                JsStmt::Expr(_) => {
                    let acc = self.new_acc();
                    code.push(set_flag(&acc.h, false));
                    code.extend(self.transform_stmt(init, &acc)?);
                }
                _ => return Err(()),
            }
        }
        code.push(assign(&last, JsExpr::Undefined));
        self.push_loop(f.label.clone(), &last);
        let body = self.transform_loop_body(&f.body, &last);
        self.pop_loop();
        let body = body?;
        code.push(JsStmt::For(Box::new(ForStmt {
            label: f.label.clone(),
            init: None,
            cond: f.cond.clone(),
            step: f.step.clone(),
            body,
            ic: LoopIc::new(),
        })));
        code.push(assign(&out.v, ident(&last)));
        code.push(set_flag(&out.h, true));
        Ok(code)
    }

    fn transform_while(&mut self, w: &WhileStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let last = self.fresh("l");
        let mut code = vec![assign(&last, JsExpr::Undefined)];
        self.push_loop(w.label.clone(), &last);
        let body = self.transform_loop_body(&w.body, &last);
        self.pop_loop();
        let body = body?;
        code.push(JsStmt::While(Box::new(WhileStmt {
            label: w.label.clone(),
            cond: w.cond.clone(),
            body,
            hot: LoopHot::new(),
        })));
        code.push(assign(&out.v, ident(&last)));
        code.push(set_flag(&out.h, true));
        Ok(code)
    }

    fn transform_do_while(&mut self, d: &DoWhileStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        let last = self.fresh("l");
        let mut code = vec![assign(&last, JsExpr::Undefined)];
        self.push_loop(d.label.clone(), &last);
        let body = self.transform_loop_body(&d.body, &last);
        self.pop_loop();
        let body = body?;
        code.push(JsStmt::DoWhile(Box::new(DoWhileStmt {
            label: d.label.clone(),
            body,
            cond: d.cond.clone(),
        })));
        code.push(assign(&out.v, ident(&last)));
        code.push(set_flag(&out.h, true));
        Ok(code)
    }

    fn transform_transfer(
        &mut self,
        label: &Option<String>,
        resume: bool,
    ) -> Result<Vec<JsStmt>, ()> {
        let Some(index) = self
            .loops
            .iter()
            .rposition(|scope| label.is_none() || label.as_ref() == scope.label.as_ref())
        else {
            return Err(());
        };
        let target = self.loops[index].last.clone();
        // Collect active completion accumulators until the nearest boundary
        // (`If`/`try` statement barrier or the target/enclosing loop).
        let mut seqs: Vec<(String, String)> = Vec::new();
        let mut fallback: Option<JsExpr> = None;
        for frame in self.frames.iter().rev() {
            match frame {
                Frame::Seq { h, v } => seqs.push((h.clone(), v.clone())),
                Frame::Barrier => {
                    fallback = Some(JsExpr::Undefined);
                    break;
                }
                Frame::Loop { last } => {
                    if *last != target {
                        fallback = Some(ident(last));
                    }
                    break;
                }
            }
        }
        let mut code = Vec::new();
        if let Some(value) = fallback {
            code.push(assign(&target, value));
        }
        // Outermost first so the innermost non-empty accumulator wins.
        for (h, v) in seqs.iter().rev() {
            code.push(if_stmt(
                ident(h),
                vec![assign(&target, ident(v))],
                None,
            ));
        }
        let label = label.clone();
        code.push(if resume {
            JsStmt::Continue(label)
        } else {
            JsStmt::Break(label)
        });
        Ok(code)
    }

    fn transform_try(&mut self, t: &TryStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        if t.finally_block.is_some() {
            return Err(());
        }
        if let Some(pattern) = &t.catch_param
            && !matches!(&**pattern, BindingPattern::Ident(_))
        {
            return Err(());
        }
        if let Some(catch_block) = &t.catch_block {
            let res = self.fresh("r");
            let try_acc = self.new_acc();
            let catch_acc = self.new_acc();
            let mut try_code = vec![set_flag(&try_acc.h, false)];
            self.frames.push(Frame::Barrier);
            self.frames.push(Frame::Seq {
                h: try_acc.h.clone(),
                v: try_acc.v.clone(),
            });
            let try_body = self.transform_list(&t.try_block, &try_acc);
            self.frames.pop();
            self.frames.pop();
            try_code.extend(try_body?);
            try_code.push(assign(&res, ternary_value(&try_acc.h, &try_acc.v)));

            let mut catch_code = vec![set_flag(&catch_acc.h, false)];
            self.frames.push(Frame::Barrier);
            self.frames.push(Frame::Seq {
                h: catch_acc.h.clone(),
                v: catch_acc.v.clone(),
            });
            let catch_body = self.transform_list(catch_block, &catch_acc);
            self.frames.pop();
            self.frames.pop();
            catch_code.extend(catch_body?);
            catch_code.push(assign(&res, ternary_value(&catch_acc.h, &catch_acc.v)));

            return Ok(vec![
                assign(&res, JsExpr::Undefined),
                JsStmt::Try(Box::new(TryStmt {
                    try_block: try_code,
                    catch_param: t.catch_param.clone(),
                    catch_block: Some(catch_code),
                    finally_block: None,
                })),
                assign(&out.v, ident(&res)),
                set_flag(&out.h, true),
            ]);
        }
        // `try { ... }` without a catch cannot occur without `finally`, which
        // was rejected above; preserve the statement-boundary semantics.
        let acc = self.new_acc();
        let mut code = vec![set_flag(&acc.h, false)];
        self.frames.push(Frame::Barrier);
        self.frames.push(Frame::Seq {
            h: acc.h.clone(),
            v: acc.v.clone(),
        });
        let body = self.transform_list(&t.try_block, &acc);
        self.frames.pop();
        self.frames.pop();
        code.extend(body?);
        code.push(assign(&out.v, ternary_value(&acc.h, &acc.v)));
        code.push(set_flag(&out.h, true));
        Ok(code)
    }

    fn transform_stmt(&mut self, stmt: &JsStmt, out: &Acc) -> Result<Vec<JsStmt>, ()> {
        match stmt {
            JsStmt::Empty | JsStmt::Strict => Ok(Vec::new()),
            JsStmt::Block(list) => self.transform_block(list, out),
            JsStmt::Expr(e) => Ok(vec![
                assign(&out.v, e.clone()),
                set_flag(&out.h, true),
            ]),
            JsStmt::VarDecl { kind, decls } => self.transform_var_decl(*kind, decls),
            JsStmt::If(i) => self.transform_if(i, out),
            JsStmt::For(f) => self.transform_for(f, out),
            JsStmt::While(w) => self.transform_while(w, out),
            JsStmt::DoWhile(d) => self.transform_do_while(d, out),
            JsStmt::Break(label) => self.transform_transfer(label, false),
            JsStmt::Continue(label) => self.transform_transfer(label, true),
            JsStmt::Throw(e) => Ok(vec![JsStmt::Throw(e.clone())]),
            JsStmt::Try(t) => self.transform_try(t, out),
            _ => Err(()),
        }
    }
}
