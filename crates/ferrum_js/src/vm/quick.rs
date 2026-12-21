//! A small, non-blocking compilation tier for frequently invoked functions.
//! Only the immutable syntax tree crosses threads. Code contains no heap
//! handles, argument values, receivers, or references to a particular realm.
use super::*;
use std::sync::{
    OnceLock, Weak,
    atomic::{AtomicU8, AtomicUsize},
    mpsc,
};

#[cfg(test)]
mod tests;

const WARMUP: u8 = 6;
const MAX_OPS: usize = 64;
const MAX_NAMES: usize = 12;
const QUEUE: usize = 256;
// Bound the live instruction arrays across the renderer and its workers.
// No eviction of a program which may be on an active JS stack.
const MAX_CACHED_OPS: usize = 128 * 1024;
static CACHED_OPS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Default)]
pub(crate) struct Site {
    calls: AtomicU8,
    code: OnceLock<Box<Program>>,
}

// Cloning a function definition may be followed by rewriting the AST.
impl Clone for Site {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Site {
    #[inline]
    pub(super) fn get(ast: &Arc<FunctionAst>) -> Option<&Program> {
        let site = &ast.quick;
        if site.calls.load(Ordering::Relaxed) < WARMUP {
            if site.calls.fetch_add(1, Ordering::Relaxed) == WARMUP - 1 {
                schedule(ast);
            }
            return None;
        }
        site.code.get().map(Box::as_ref)
    }
}

#[cold]
fn schedule(ast: &Arc<FunctionAst>) {
    if !eligible(ast) {
        return;
    }
    // At most one compiler per process, including pages with many workers.
    // Saturation, cancellation and thread creation failure simply leave the
    // existing interpreter in charge. Never wait on the document thread.
    static SENDER: OnceLock<Option<mpsc::SyncSender<Weak<FunctionAst>>>> = OnceLock::new();
    if let Some(tx) = SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Weak<FunctionAst>>(QUEUE);
        std::thread::Builder::new()
            .name("ferrum-js-compile".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if let Some(ast) = job.upgrade()
                        && let Some(program) = compile(&ast)
                    {
                        let _ = ast.quick.code.set(Box::new(program));
                    }
                }
            })
            .ok()
            .map(|_| tx)
    }) {
        let _ = tx.try_send(Arc::downgrade(ast));
    }
}

fn eligible(ast: &FunctionAst) -> bool {
    ast.simple_params
        && ast.params.len() <= MAX_NAMES
        && !ast.is_generator
        && !ast.is_async
        && ast.constructor.is_none()
        && matches!(ast.body.last(), Some(JsStmt::Return(Some(_))))
        && ast.body.len() <= 8
        && ast.source.as_ref().is_some_and(|s| {
            !s.may_eval
                && !s.needs_arguments
                && !s.needs_target
                && s.end.saturating_sub(s.start) <= 1024
        })
}

#[derive(Debug)]
pub(super) struct Program {
    ops: Box<[Op]>,
    params: usize,
    locals: usize,
}

impl Drop for Program {
    fn drop(&mut self) {
        CACHED_OPS.fetch_sub(self.ops.len(), Ordering::Relaxed);
    }
}

#[derive(Debug)]
enum Op {
    Step,
    Load(u8, u32),
    Store(u8),
    SaveIndex(bool),
    Mark(u32),
    Logical(JsBinOp, usize),
    Object,
    Outer(JsString, u32),
    Callee(Option<u8>, JsString, u32),
    Method(JsString, u32, MemberIc),
    Call(usize, u32, JsString),
    This,
    Number(f64),
    Bool(bool),
    Str(JsString),
    Null,
    Undefined,
    Member(JsString, u32, MemberIc),
    Index(u32),
    TypeOf(u8),
    Unary(JsUnaryOp),
    Binary(JsBinOp),
    Branch(usize),
    Jump(usize),
}

struct Builder<'a> {
    names: Vec<&'a str>,
    ops: Vec<Op>,
    strict: bool,
}

fn compile(ast: &FunctionAst) -> Option<Program> {
    if !eligible(ast) {
        return None;
    }
    let mut b = Builder {
        names: Vec::new(),
        ops: Vec::new(),
        strict: ast.strict,
    };
    for param in &ast.params {
        let BindingPattern::Ident(name) = &param.pattern else {
            return None;
        };
        b.names.push(name);
    }
    // No scope can escape. All supported local declarations are function-
    // scoped var bindings, initialized to undefined before the first read.
    let (JsStmt::Return(Some(result)), init) = ast.body.split_last()? else {
        return None;
    };
    for stmt in init {
        if matches!(
            stmt,
            JsStmt::Expr(JsExpr::Assign {
                op: JsAssignOp::Assign,
                ..
            })
        ) {
            continue;
        }
        let JsStmt::VarDecl {
            kind: VarKind::Var,
            decls,
        } = stmt
        else {
            return None;
        };
        if decls.len() > MAX_NAMES {
            return None;
        }
        for (pat, _) in decls {
            let BindingPattern::Ident(name) = pat else {
                return None;
            };
            if b.local(name).is_none() {
                if b.names.len() == MAX_NAMES {
                    return None;
                }
                b.names.push(name);
            }
        }
    }
    for stmt in init {
        b.push(Op::Step)?;
        if let JsStmt::Expr(JsExpr::Assign {
            pos, target, value, ..
        }) = stmt
        {
            // Plain assignment statement. Resolve the reference before the
            // RHS, but convert an indexed key only after evaluating the RHS.
            if matches!(&**value, JsExpr::Assign { .. }) {
                return None;
            }
            b.push(Op::Step)?;
            b.push(Op::Mark(*pos))?;
            match &**target {
                JsExpr::Ident(name) => {
                    b.push(Op::Mark(name.pos))?;
                    b.expr(value, 0)?;
                    b.push(Op::Store(b.local(name)?))?;
                }
                JsExpr::Index {
                    object,
                    index,
                    optional: false,
                    ..
                } if !classes::special(target) => {
                    b.expr(object, 0)?;
                    b.expr(index, 0)?;
                    b.expr(value, 0)?;
                    b.push(Op::SaveIndex(ast.strict))?;
                }
                _ => return None,
            }
            continue;
        }
        let JsStmt::VarDecl { decls, .. } = stmt else {
            return None;
        };
        for (pat, value) in decls {
            let BindingPattern::Ident(name) = pat else {
                return None;
            };
            if let Some(expr) = value {
                b.expr(expr, 0)?;
                b.push(Op::Store(b.local(name)?))?;
            }
        }
    }
    // The VM's existing single-expression shortcut charges the expression
    // directly, whereas a statement list first enters its return statement.
    if !init.is_empty() {
        b.push(Op::Step)?;
    }
    b.expr(result, 0)?;
    CACHED_OPS
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            let next = n + b.ops.len();
            (next <= MAX_CACHED_OPS).then_some(next)
        })
        .ok()?;
    Some(Program {
        ops: b.ops.into_boxed_slice(),
        params: ast.params.len(),
        locals: b.names.len(),
    })
}

impl Builder<'_> {
    fn local(&self, key: &str) -> Option<u8> {
        self.names.iter().position(|s| *s == key).map(|i| i as u8)
    }

    fn push(&mut self, op: Op) -> Option<()> {
        if self.ops.len() >= MAX_OPS {
            return None;
        }
        self.ops.push(op);
        Some(())
    }

    fn expr(&mut self, e: &JsExpr, depth: usize) -> Option<()> {
        if depth >= 12 {
            return None;
        }
        let depth = depth + 1;
        let op = match e {
            JsExpr::Ident(name) => match self.local(name) {
                Some(i) => Op::Load(i, name.pos),
                None => Op::Outer(JsString::from(name.as_str()), name.pos),
            },
            JsExpr::This => Op::This,
            JsExpr::Number(n) => Op::Number(*n),
            JsExpr::Bool(v) => Op::Bool(*v),
            JsExpr::Str(v) => Op::Str(v.clone()),
            JsExpr::Undefined => Op::Undefined,
            JsExpr::Null => Op::Null,
            JsExpr::Object(props) if props.is_empty() => Op::Object,
            // Keep strict tail calls in the ordinary frame-reuse machinery.
            JsExpr::Call(call) if !self.strict && !call.optional && call.args.len() <= 8 => {
                self.push(Op::Step)?;
                let hint = match &call.callee {
                    JsExpr::Ident(name) if name != "eval" => {
                        let key = JsString::from(name.as_str());
                        self.push(Op::Callee(self.local(name), key.clone(), name.pos))?;
                        key
                    }
                    JsExpr::Member(m) if !m.optional && !classes::special(&call.callee) => {
                        self.expr(&m.object, depth)?;
                        self.push(Op::Method(
                            JsString::from(m.prop.as_str()),
                            m.pos,
                            MemberIc::new(),
                        ))?;
                        JsString::from(format!(".{}", m.prop))
                    }
                    _ => return None,
                };
                for arg in &call.args {
                    let ArrayElem::Single(e) = arg else {
                        return None;
                    };
                    self.expr(e, depth)?;
                }
                Op::Call(call.args.len(), call.pos, hint)
            }
            JsExpr::Member(m) if !m.optional && !classes::special(e) => {
                self.push(Op::Step)?;
                self.expr(&m.object, depth)?;
                Op::Member(JsString::from(m.prop.as_str()), m.pos, MemberIc::new())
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
            JsExpr::Unary(JsUnaryOp::Typeof, inner) if matches!(&**inner, JsExpr::Ident(_)) => {
                let JsExpr::Ident(name) = &**inner else {
                    return None;
                };
                Op::TypeOf(self.local(name)?)
            }
            JsExpr::Unary(op, inner) if !matches!(&**inner, JsExpr::Unary(..)) => {
                self.push(Op::Step)?;
                self.expr(inner, depth)?;
                Op::Unary(*op)
            }
            JsExpr::Binary(op @ (JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish), l, r)
                if !self.strict
                    && !matches!(&**l, JsExpr::Binary(..))
                    && !matches!(&**r, JsExpr::Binary(next, ..) if op == next) =>
            {
                self.push(Op::Step)?;
                self.expr(l, depth)?;
                let branch = self.ops.len();
                self.push(Op::Logical(*op, 0))?;
                self.push(Op::Step)?;
                self.expr(r, depth)?;
                self.ops[branch] = Op::Logical(*op, self.ops.len());
                return Some(());
            }
            JsExpr::Binary(op, l, r)
                if !matches!(
                    op,
                    JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish | JsBinOp::Pow
                ) =>
            {
                self.push(Op::Step)?;
                self.binary_left(l, depth)?;
                self.expr(r, depth)?;
                Op::Binary(*op)
            }
            JsExpr::Ternary(cond, yes, no) => {
                self.push(Op::Step)?;
                self.expr(cond, depth)?;
                let test = self.ops.len();
                self.push(Op::Branch(0))?;
                self.expr(yes, depth)?;
                let jump = self.ops.len();
                self.push(Op::Jump(0))?;
                self.ops[test] = Op::Branch(self.ops.len());
                self.expr(no, depth)?;
                self.ops[jump] = Op::Jump(self.ops.len());
                return Some(());
            }
            _ => return None,
        };
        self.push(op)
    }

    // Match eval_binary_chain's budget checks along a left spine. The
    // accumulator is evaluated before each right operand is charged.
    fn binary_left(&mut self, left: &JsExpr, depth: usize) -> Option<()> {
        if !matches!(left, JsExpr::Binary(..)) {
            return self.expr(left, depth);
        }
        self.spine(left, depth)?;
        self.push(Op::Step)
    }

    fn spine(&mut self, e: &JsExpr, depth: usize) -> Option<()> {
        if depth >= 12 {
            return None;
        }
        let JsExpr::Binary(op, l, r) = e else {
            return self.expr(e, depth);
        };
        if matches!(
            op,
            JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish | JsBinOp::Pow
        ) {
            return None;
        }
        self.spine(l, depth + 1)?;
        self.push(Op::Step)?;
        self.expr(r, depth + 1)?;
        self.push(Op::Binary(*op))
    }
}

impl Program {
    #[inline(never)]
    pub(super) fn run(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        args: &[JsVal],
    ) -> Result<JsVal, JsVal> {
        // Match the normal call's GC boundary. Getters and coercions can
        // reenter the VM, so each invocation owns its scratch storage.
        let mut frame = rt
            .free_args
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(self.locals + 4));
        frame.extend_from_slice(&args[..args.len().min(self.params)]);
        frame.resize(self.locals, JsVal::Undefined);
        let result = self.execute(rt, closure, this, &mut frame);
        rt.recycle_args(frame);
        result
    }

    fn execute(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        frame: &mut Vec<JsVal>,
    ) -> Result<JsVal, JsVal> {
        let mut pc = 0;
        while let Some(op) = self.ops.get(pc) {
            pc += 1;
            let value = match op {
                Op::Step => {
                    rt.check_budget()?;
                    continue;
                }
                Op::Store(i) => {
                    frame[*i as usize] = frame.pop().unwrap();
                    continue;
                }
                Op::Mark(pos) => {
                    rt.set_frame_pos(*pos);
                    continue;
                }
                Op::SaveIndex(strict) => {
                    let rhs = frame.pop().unwrap();
                    let key = frame.pop().unwrap();
                    let obj = frame.pop().unwrap();
                    let key = rt.reference_key(&obj, key, true)?;
                    rt.write_property(&obj, &key, rhs, true, *strict)?;
                    continue;
                }
                Op::Logical(op, end) => {
                    let left = frame.last().unwrap();
                    let done = match op {
                        JsBinOp::And => !left.to_bool(),
                        JsBinOp::Or => left.to_bool(),
                        _ => !left.is_nullish(),
                    };
                    if done {
                        pc = *end;
                    } else {
                        frame.pop();
                    }
                    continue;
                }
                Op::Branch(target) => {
                    if !frame.pop().unwrap().to_bool() {
                        pc = *target;
                    }
                    continue;
                }
                Op::Jump(target) => {
                    pc = *target;
                    continue;
                }
                Op::Callee(slot, name, pos) => {
                    rt.set_frame_pos(*pos);
                    frame.push(JsVal::Undefined);
                    match slot {
                        Some(i) => frame[*i as usize].clone(),
                        None => rt.lookup_ident(closure, name)?,
                    }
                }
                Op::Method(name, pos, ic) => {
                    let obj = frame.last().unwrap();
                    rt.set_frame_pos(*pos);
                    if obj.is_nullish() {
                        return Err(rt.nullish_property_error(
                            obj,
                            &JsVal::Str(name.clone()),
                            false,
                        ));
                    }
                    rt.get_member_ic(obj, name, ic)?
                }
                Op::Call(count, pos, hint) => {
                    let start = frame.len() - count;
                    let JsVal::Object(id) = frame[start - 1] else {
                        rt.set_frame_pos(*pos);
                        return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
                    };
                    if !rt.is_callable(id) {
                        rt.set_frame_pos(*pos);
                        return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
                    }
                    let receiver = std::mem::replace(&mut frame[start - 2], JsVal::Undefined);
                    let result = rt.invoke_simple(id, receiver, &frame[start..], *pos)?;
                    frame.truncate(start - 2);
                    result
                }
                Op::Member(name, pos, ic) => {
                    let obj = frame.pop().unwrap();
                    rt.set_frame_pos(*pos);
                    rt.get_member_ic(&obj, name, ic)?
                }
                Op::Index(pos) => {
                    let key = frame.pop().unwrap();
                    let obj = frame.pop().unwrap();
                    rt.set_frame_pos(*pos);
                    rt.get_computed(&obj, key)?
                }
                Op::Unary(op) => {
                    let v = frame.pop().unwrap();
                    match op {
                        JsUnaryOp::Not => JsVal::Bool(!v.to_bool()),
                        JsUnaryOp::Typeof => JsVal::str(v.typeof_str(&rt.heap)),
                        JsUnaryOp::Void => JsVal::Undefined,
                        _ => rt.numeric_unary(*op, &v)?,
                    }
                }
                Op::Binary(op) => {
                    let r = frame.pop().unwrap();
                    let l = frame.pop().unwrap();
                    rt.eval_bin_op(*op, l, r)?
                }
                _ => {
                    rt.check_budget()?;
                    match op {
                        Op::Load(i, pos) => {
                            rt.set_frame_pos(*pos);
                            frame[*i as usize].clone()
                        }
                        Op::Outer(name, pos) => {
                            rt.set_frame_pos(*pos);
                            rt.lookup_ident(closure, name)?
                        }
                        Op::TypeOf(i) => JsVal::str(frame[*i as usize].typeof_str(&rt.heap)),
                        Op::This => rt.resolve_this(this)?,
                        Op::Number(n) => JsVal::Number(*n),
                        Op::Bool(b) => JsVal::Bool(*b),
                        Op::Str(s) => JsVal::Str(s.clone()),
                        Op::Null => JsVal::Null,
                        Op::Object => JsVal::Object(rt.alloc_plain_obj()),
                        Op::Undefined => JsVal::Undefined,
                        _ => unreachable!(),
                    }
                }
            };
            frame.push(value);
        }
        debug_assert_eq!(frame.len(), self.locals + 1);
        Ok(frame.pop().unwrap())
    }
}
