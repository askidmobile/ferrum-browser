//! Numeric function bytecode: pure numeric user functions (including direct
//! self-recursion) compiled from `FunctionAst` into `BcInst` and executed on
//! the shared numeric VM with explicit call frames (`OP_CALL` / `OP_RET`).
//!
//! Only plain `f64` values, arithmetic, comparisons, local control flow and
//! calls of the function itself are accepted. Objects, strings, closures,
//! `this`, `arguments`, `eval` and `with` reject compilation and keep the
//! ordinary quick/AST path. Numeric functions have no observable effects, so
//! a deopt, budget exhaustion or stack overflow can abandon the numeric
//! activation safely (the caller re-runs the ordinary path on deopt).

use super::numeric_vm::*;
use super::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32};

/// Calls with numeric arguments before a candidate function is compiled.
const WARMUP_CALLS: u32 = 64;
/// Upper bound for the reusable register/frame buffer (`MAX_FRAMES` frames of
/// `REGISTERS` `f64`s). The effective limit also respects the runtime's
/// `js_call_depth_cap()`.
const MAX_FRAMES: usize = 1024;
const MAX_CODE: usize = 384;
const MAX_PARAMS: usize = 8;
const MAX_CONSTS: usize = 64;
const MAX_NODES: usize = 512;
/// Number of calls executed between interrupt/budget chunk boundaries.
const CALL_CHUNK: u64 = 4096;

/// Per-`FunctionAst` cache: warmup counter and immutable compiled plan.
pub(crate) struct Site {
    calls: AtomicU32,
    plan: OnceLock<Option<Arc<CompiledFn>>>,
}

impl Default for Site {
    fn default() -> Self {
        Self {
            calls: AtomicU32::new(0),
            plan: OnceLock::new(),
        }
    }
}

impl Clone for Site {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NumericFnSite")
    }
}

pub(crate) struct CompiledFn {
    code: Vec<BcInst>,
    consts: Vec<f64>,
    arity: usize,
    /// Source position per bytecode instruction (`NO_POS` when unknown).
    positions: Vec<u32>,
    self_name: Box<str>,
    source_start: u32,
    disabled: AtomicBool,
}

impl CompiledFn {
    #[inline]
    fn pos_at(&self, pc: u32) -> u32 {
        match self.positions.get(pc as usize) {
            Some(&pos) if pos != NO_POS => pos,
            _ => self.source_start,
        }
    }
}

#[cfg(any(test, feature = "conformance"))]
std::thread_local! {
    /// `(entries, activations, fallbacks)` for numeric function execution on
    /// the current thread. Activations include the root activation and every
    /// executed `OP_CALL`.
    static STATS: std::cell::Cell<(u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
}

#[cfg(test)]
std::thread_local! {
    static TEST_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn set_test_disabled(on: bool) -> bool {
    TEST_DISABLED.with(|cell| cell.replace(on))
}

#[inline(always)]
fn test_disabled() -> bool {
    #[cfg(test)]
    {
        TEST_DISABLED.with(|cell| cell.get())
    }
    #[cfg(not(test))]
    {
        false
    }
}

struct Scratch {
    regs: Vec<f64>,
    frames: Vec<VmCallFrame>,
}

std::thread_local! {
    /// Reusable frame/register storage. Numeric functions never call back into
    /// JS, so one buffer per thread is sufficient; `take` also keeps the path
    /// panic-safe if a test or future caller re-enters.
    static SCRATCH: RefCell<Option<Scratch>> = const { RefCell::new(None) };
}

fn take_scratch() -> Scratch {
    SCRATCH.with(|cell| cell.borrow_mut().take()).unwrap_or_else(|| Scratch {
        regs: vec![0.0; MAX_FRAMES * REGISTERS],
        frames: vec![
            VmCallFrame {
                return_pc: 0,
                dst: 0,
                callee: 0,
                _pad: 0,
            };
            MAX_FRAMES
        ],
    })
}

fn put_scratch(scratch: Scratch) {
    SCRATCH.with(|cell| {
        *cell.borrow_mut() = Some(scratch);
    });
}

/// True when `name` resolves to the global data binding still holding
/// `fn_obj`, with no `with`/`eval`/module alias in the environment chain.
fn self_binding_ok(rt: &JsRuntime, closure: EnvId, name: &str, fn_obj: ObjId) -> bool {
    let mut scope = Some(closure);
    while let Some(id) = scope {
        let env = &rt.envs[id.0];
        if env.with_object || env.with_active || env.may_eval || rt.modules.alias(id, name) {
            return false;
        }
        if let Some(binding) = env.bindings.get(name) {
            if binding.uninitialized || binding.lexical || id != rt.global_env {
                return false;
            }
            if !matches!(binding.val, JsVal::Object(obj) if obj == fn_obj) {
                return false;
            }
            return global_prop_is(rt, name, fn_obj);
        }
        scope = env.parent;
    }
    global_prop_is(rt, name, fn_obj)
}

fn global_prop_is(rt: &JsRuntime, name: &str, fn_obj: ObjId) -> bool {
    let Some(prop) = rt.heap[rt.global_obj.0].props.get(name) else {
        return false;
    };
    if prop.accessor {
        return false;
    }
    matches!(prop.value, JsVal::Object(obj) if obj == fn_obj)
}

/// Hook called from `call_function_inner` before the quick path. Returns
/// `None` when the ordinary path must handle the call.
#[inline]
pub(crate) fn try_call(
    rt: &mut JsRuntime,
    fn_obj: ObjId,
    args: &[JsVal],
) -> Option<Result<JsVal, JsVal>> {
    if test_disabled() {
        return None;
    }
    // Most calls carry objects, strings or callbacks. Reject them before
    // touching heap metadata or source flags; pure numeric plans need every
    // argument to be a Number.
    if args.len() > MAX_PARAMS
        || args.iter().any(|arg| !matches!(arg, JsVal::Number(_)))
    {
        return None;
    }
    // Cheap eligibility gate: anything non-numeric or exotic keeps the old path.
    let (cached, closure, arity) = {
        let ObjectKind::Function(JsFunction::User { ast, closure, extra }) =
            &rt.heap[fn_obj.0].kind
        else {
            return None;
        };
        if extra.is_some()
            || ast.constructor.is_some()
            || ast.is_async
            || ast.is_generator
            || ast.is_arrow
            || !ast.simple_params
        {
            return None;
        }
        if ast
            .source
            .as_ref()
            .is_none_or(|source| source.needs_arguments || source.needs_target || source.may_eval)
        {
            return None;
        }
        let cached = match ast.numeric_fn.plan.get() {
            None => None,
            Some(None) => return None,
            Some(Some(plan)) => {
                if plan.disabled.load(Ordering::Relaxed) {
                    return None;
                }
                Some(Arc::clone(plan))
            }
        };
        let arity = cached.as_ref().map_or(ast.params.len(), |plan| plan.arity);
        (cached, *closure, arity)
    };
    if args.len() != arity || args.len() > MAX_PARAMS {
        return None;
    }
    let mut vals = [0.0f64; MAX_PARAMS];
    for (i, arg) in args.iter().enumerate() {
        match *arg {
            JsVal::Number(n) => vals[i] = n,
            _ => return None,
        }
    }
    if let Some(plan) = cached {
        if !self_binding_ok(rt, closure, &plan.self_name, fn_obj) {
            return None;
        }
        return run_plan(rt, fn_obj, &plan, &vals[..args.len()]);
    }
    // Warmup: compile once after enough numeric calls. The compiling call
    // itself keeps the ordinary path; later calls reuse the cached plan.
    let calls = {
        let ObjectKind::Function(JsFunction::User { ast, .. }) = &rt.heap[fn_obj.0].kind else {
            return None;
        };
        ast.numeric_fn
            .calls
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    };
    if calls < WARMUP_CALLS {
        return None;
    }
    let ast_arc = match &rt.heap[fn_obj.0].kind {
        ObjectKind::Function(JsFunction::User { ast, .. }) => Arc::clone(ast),
        _ => return None,
    };
    let compiled = compile(rt, closure, &ast_arc, fn_obj).map(Arc::new);
    let _ = ast_arc.numeric_fn.plan.get_or_init(|| compiled);
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Normal,
    Terminated,
}

#[derive(Clone)]
enum NOp {
    Bin { opc: u8, dst: u8, a: u8, b: u8 },
    Un { opc: u8, dst: u8, a: u8 },
    Move { dst: u8, a: u8 },
    Jump { target: usize },
    JumpIfFalse { reg: u8, target: usize },
    Call { dst: u8, base: u8, argc: u8 },
    Ret { reg: u8 },
}

struct Emitted {
    op: NOp,
    pos: u32,
}

struct Local {
    name: String,
    reg: u8,
    writable: bool,
    initialized: bool,
}

struct Compiler<'a> {
    self_name: &'a str,
    arity: usize,
    code: Vec<Emitted>,
    consts: Vec<f64>,
    const_regs: Vec<(u64, u8)>,
    next_reg: usize,
    locals: Vec<Local>,
    nodes: usize,
}

fn numeric_binary_opcode(op: JsBinOp) -> Option<u8> {
    use JsBinOp::*;
    Some(match op {
        Add => OP_ADD,
        Sub => OP_SUB,
        Mul => OP_MUL,
        Div => OP_DIV,
        Rem => OP_REM,
        Pow => OP_POW,
        BitAnd => OP_BIT_AND,
        BitOr => OP_BIT_OR,
        BitXor => OP_BIT_XOR,
        Shl => OP_SHL,
        Shr => OP_SHR,
        UShr => OP_USHR,
        _ => return None,
    })
}

fn comparison_opcode(op: JsBinOp) -> Option<u8> {
    use JsBinOp::*;
    Some(match op {
        Lt => OP_LT,
        Le => OP_LE,
        Gt => OP_GT,
        Ge => OP_GE,
        Eq | StrictEq => OP_EQ,
        Ne | StrictNe => OP_NE,
        _ => return None,
    })
}

fn is_one_literal(e: &JsExpr) -> bool {
    matches!(e, JsExpr::Number(v) if v.to_bits() == 1.0f64.to_bits())
}

fn expr_pos(e: &JsExpr) -> u32 {
    match e {
        JsExpr::Call(call) => call.pos,
        JsExpr::Ident(name) => name.pos,
        _ => NO_POS,
    }
}

impl Compiler<'_> {
    fn tick(&mut self, depth: usize) -> Option<()> {
        if depth > 24 {
            return None;
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES || self.code.len() >= MAX_CODE {
            return None;
        }
        Some(())
    }

    fn emit(&mut self, op: NOp, pos: u32) -> Option<usize> {
        if self.code.len() >= MAX_CODE {
            return None;
        }
        let at = self.code.len();
        self.code.push(Emitted { op, pos });
        Some(at)
    }

    fn alloc_reg(&mut self) -> Option<u8> {
        if self.next_reg >= REGISTERS {
            return None;
        }
        let reg = self.next_reg as u8;
        self.next_reg += 1;
        Some(reg)
    }

    fn const_reg(&mut self, value: f64) -> Option<u8> {
        let bits = value.to_bits();
        if let Some(&(_, reg)) = self.const_regs.iter().find(|&&(b, _)| b == bits) {
            return Some(reg);
        }
        if self.consts.len() >= MAX_CONSTS {
            return None;
        }
        self.consts.push(value);
        let reg = self.alloc_reg()?;
        self.const_regs.push((bits, reg));
        Some(reg)
    }

    fn local_index(&self, name: &str) -> Option<usize> {
        self.locals.iter().position(|local| local.name == name)
    }

    fn read_local(&self, name: &str) -> Option<u8> {
        let index = self.local_index(name)?;
        let local = &self.locals[index];
        local.initialized.then_some(local.reg)
    }

    fn emit_jump_if_false(&mut self, reg: u8, pos: u32) -> Option<usize> {
        self.emit(NOp::JumpIfFalse { reg, target: 0 }, pos)
    }

    fn emit_jump(&mut self, pos: u32) -> Option<usize> {
        self.emit(NOp::Jump { target: 0 }, pos)
    }

    fn patch_jump(&mut self, at: usize, target: usize) -> Option<()> {
        let emitted = self.code.get_mut(at)?;
        match &mut emitted.op {
            NOp::Jump { target: slot } | NOp::JumpIfFalse { target: slot, .. } => {
                *slot = target;
                Some(())
            }
            _ => None,
        }
    }

    fn set_init(&mut self, flags: &[bool]) {
        for (local, flag) in self.locals.iter_mut().zip(flags) {
            local.initialized = *flag;
        }
    }

    fn init_flags(&self) -> Vec<bool> {
        self.locals.iter().map(|local| local.initialized).collect()
    }

    fn stmts(&mut self, list: &[JsStmt], depth: usize) -> Option<Flow> {
        if depth > 24 {
            return None;
        }
        for stmt in list {
            if self.stmt(stmt, depth + 1)? == Flow::Terminated {
                return Some(Flow::Terminated);
            }
        }
        Some(Flow::Normal)
    }

    fn stmt(&mut self, stmt: &JsStmt, depth: usize) -> Option<Flow> {
        self.tick(depth)?;
        match stmt {
            JsStmt::Empty | JsStmt::Strict => Some(Flow::Normal),
            JsStmt::Block(list) => self.stmts(list, depth + 1),
            JsStmt::Expr(expr) => {
                self.discard(expr, depth + 1)?;
                Some(Flow::Normal)
            }
            JsStmt::VarDecl { kind, decls } => {
                match kind {
                    VarKind::Var | VarKind::Let | VarKind::Const => {}
                    _ => return None,
                }
                for (pattern, init) in decls {
                    let BindingPattern::Ident(name) = pattern else {
                        return None;
                    };
                    let index = self.local_index(name)?;
                    if let Some(init) = init {
                        let value = self.num(init, depth + 1)?;
                        let reg = self.locals[index].reg;
                        self.emit(NOp::Move { dst: reg, a: value }, expr_pos(init))?;
                        self.locals[index].initialized = true;
                    } else if matches!(kind, VarKind::Const) {
                        return None;
                    }
                }
                Some(Flow::Normal)
            }
            JsStmt::Return(Some(expr)) => {
                self.return_expr(expr, depth + 1)?;
                Some(Flow::Terminated)
            }
            JsStmt::Return(None) => None,
            JsStmt::If(if_stmt) => self.if_stmt(if_stmt, depth + 1),
            _ => None,
        }
    }

    fn if_stmt(&mut self, if_stmt: &IfStmt, depth: usize) -> Option<Flow> {
        let cond = self.test(&if_stmt.cond, depth + 1)?;
        let jfalse = self.emit_jump_if_false(cond, expr_pos(&if_stmt.cond))?;
        let pre = self.init_flags();
        let then_flow = self.stmt(&if_stmt.then_branch, depth + 1)?;
        let then_init = self.init_flags();
        let jend = if then_flow == Flow::Normal {
            Some(self.emit_jump(NO_POS)?)
        } else {
            None
        };
        self.patch_jump(jfalse, self.code.len())?;
        self.set_init(&pre);
        let else_flow = if let Some(else_branch) = &if_stmt.else_branch {
            self.stmt(else_branch, depth + 1)?
        } else {
            Flow::Normal
        };
        let else_init = self.init_flags();
        if let Some(jend) = jend {
            self.patch_jump(jend, self.code.len())?;
        }
        match (then_flow, else_flow) {
            (Flow::Terminated, Flow::Terminated) => Some(Flow::Terminated),
            (Flow::Terminated, Flow::Normal) => {
                self.set_init(&else_init);
                Some(Flow::Normal)
            }
            (Flow::Normal, Flow::Terminated) => {
                self.set_init(&then_init);
                Some(Flow::Normal)
            }
            (Flow::Normal, Flow::Normal) => {
                for (i, local) in self.locals.iter_mut().enumerate() {
                    local.initialized = then_init[i] && else_init[i];
                }
                Some(Flow::Normal)
            }
        }
    }

    fn return_expr(&mut self, expr: &JsExpr, depth: usize) -> Option<()> {
        self.tick(depth)?;
        if let JsExpr::Ternary(cond, left, right) = expr {
            let cond_reg = self.test(cond, depth + 1)?;
            let jfalse = self.emit_jump_if_false(cond_reg, expr_pos(cond))?;
            // Both branches return: no join jump is needed.
            self.return_expr(left, depth + 1)?;
            self.patch_jump(jfalse, self.code.len())?;
            self.return_expr(right, depth + 1)?;
            return Some(());
        }
        let value = self.num(expr, depth + 1)?;
        self.emit(NOp::Ret { reg: value }, expr_pos(expr))?;
        Some(())
    }

    fn discard(&mut self, expr: &JsExpr, depth: usize) -> Option<()> {
        self.tick(depth)?;
        match expr {
            JsExpr::Assign {
                op,
                target,
                value,
                ..
            } => {
                let dst = self.alloc_reg()?;
                self.assign_into(op, target, value, dst, depth + 1)
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                let dst = self.alloc_reg()?;
                self.update_into(target, *delta, *prefix, dst, depth + 1)
            }
            JsExpr::Call(call) => {
                let dst = self.alloc_reg()?;
                self.call_into(call, dst, depth + 1)
            }
            JsExpr::Sequence(items) => {
                for item in items {
                    self.discard(item, depth + 1)?;
                }
                Some(())
            }
            JsExpr::Number(_)
            | JsExpr::Ident(_)
            | JsExpr::Unary(..)
            | JsExpr::Binary(..)
            | JsExpr::Ternary(..) => {
                // Pure numeric expression: compile it to validate semantics.
                self.num(expr, depth + 1)?;
                Some(())
            }
            _ => None,
        }
    }

    fn test(&mut self, expr: &JsExpr, depth: usize) -> Option<u8> {
        self.tick(depth)?;
        match expr {
            JsExpr::Bool(value) => self.const_reg(if *value { 1.0 } else { 0.0 }),
            JsExpr::Unary(JsUnaryOp::Not, operand) => {
                let value = self.test(operand, depth + 1)?;
                let dst = self.alloc_reg()?;
                self.emit(
                    NOp::Un {
                        opc: OP_NOT,
                        dst,
                        a: value,
                    },
                    NO_POS,
                )?;
                Some(dst)
            }
            JsExpr::Binary(op, left, right) if comparison_opcode(*op).is_some() => {
                let opc = comparison_opcode(*op)?;
                let a = self.num(left, depth + 1)?;
                let b = self.num(right, depth + 1)?;
                let dst = self.alloc_reg()?;
                self.emit(
                    NOp::Bin {
                        opc,
                        dst,
                        a,
                        b,
                    },
                    NO_POS,
                )?;
                Some(dst)
            }
            JsExpr::Binary(JsBinOp::And, left, right) => {
                let a = self.test(left, depth + 1)?;
                let dst = self.alloc_reg()?;
                self.emit(NOp::Move { dst, a }, NO_POS)?;
                let jend = self.emit_jump_if_false(a, NO_POS)?;
                let b = self.test(right, depth + 1)?;
                self.emit(NOp::Move { dst, a: b }, NO_POS)?;
                self.patch_jump(jend, self.code.len())?;
                Some(dst)
            }
            JsExpr::Binary(JsBinOp::Or, left, right) => {
                let a = self.test(left, depth + 1)?;
                let dst = self.alloc_reg()?;
                self.emit(NOp::Move { dst, a }, NO_POS)?;
                let inverted = self.alloc_reg()?;
                self.emit(
                    NOp::Un {
                        opc: OP_NOT,
                        dst: inverted,
                        a,
                    },
                    NO_POS,
                )?;
                let jend = self.emit_jump_if_false(inverted, NO_POS)?;
                let b = self.test(right, depth + 1)?;
                self.emit(NOp::Move { dst, a: b }, NO_POS)?;
                self.patch_jump(jend, self.code.len())?;
                Some(dst)
            }
            _ => self.num(expr, depth + 1),
        }
    }

    fn num(&mut self, expr: &JsExpr, depth: usize) -> Option<u8> {
        self.tick(depth)?;
        match expr {
            JsExpr::Number(value) => self.const_reg(*value),
            JsExpr::Ident(name) => self.read_local(name),
            JsExpr::Unary(op @ (JsUnaryOp::Minus | JsUnaryOp::BitNot), operand) => {
                let value = self.num(operand, depth + 1)?;
                let dst = self.alloc_reg()?;
                let opc = match op {
                    JsUnaryOp::Minus => OP_NEG,
                    JsUnaryOp::BitNot => OP_BIT_NOT,
                    _ => unreachable!(),
                };
                self.emit(
                    NOp::Un {
                        opc,
                        dst,
                        a: value,
                    },
                    NO_POS,
                )?;
                Some(dst)
            }
            JsExpr::Unary(JsUnaryOp::Plus, operand) => self.num(operand, depth + 1),
            JsExpr::Binary(op, left, right) if numeric_binary_opcode(*op).is_some() => {
                let dst = self.alloc_reg()?;
                self.num_binary_into(*op, left, right, dst, depth + 1)?;
                Some(dst)
            }
            JsExpr::Ternary(cond, left, right) => {
                let cond_reg = self.test(cond, depth + 1)?;
                let dst = self.alloc_reg()?;
                let jfalse = self.emit_jump_if_false(cond_reg, expr_pos(cond))?;
                self.num_into(left, dst, depth + 1)?;
                let jend = self.emit_jump(NO_POS)?;
                self.patch_jump(jfalse, self.code.len())?;
                self.num_into(right, dst, depth + 1)?;
                self.patch_jump(jend, self.code.len())?;
                Some(dst)
            }
            JsExpr::Call(call) => {
                let dst = self.alloc_reg()?;
                self.call_into(call, dst, depth + 1)?;
                Some(dst)
            }
            JsExpr::Assign {
                op,
                target,
                value,
                ..
            } => {
                let dst = self.alloc_reg()?;
                self.assign_into(op, target, value, dst, depth + 1)?;
                Some(dst)
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                let dst = self.alloc_reg()?;
                self.update_into(target, *delta, *prefix, dst, depth + 1)?;
                Some(dst)
            }
            JsExpr::Sequence(items) => {
                let (last, init) = items.split_last()?;
                for item in init {
                    self.discard(item, depth + 1)?;
                }
                self.num(last, depth + 1)
            }
            _ => None,
        }
    }

    fn num_into(&mut self, expr: &JsExpr, dst: u8, depth: usize) -> Option<()> {
        self.tick(depth)?;
        match expr {
            JsExpr::Number(value) => {
                let constant = self.const_reg(*value)?;
                if constant != dst {
                    self.emit(NOp::Move { dst, a: constant }, NO_POS)?;
                }
                Some(())
            }
            JsExpr::Ident(name) => {
                let reg = self.read_local(name)?;
                if reg != dst {
                    self.emit(NOp::Move { dst, a: reg }, NO_POS)?;
                }
                Some(())
            }
            JsExpr::Unary(op @ (JsUnaryOp::Minus | JsUnaryOp::BitNot), operand) => {
                let value = self.num(operand, depth + 1)?;
                let opc = match op {
                    JsUnaryOp::Minus => OP_NEG,
                    JsUnaryOp::BitNot => OP_BIT_NOT,
                    _ => unreachable!(),
                };
                self.emit(
                    NOp::Un {
                        opc,
                        dst,
                        a: value,
                    },
                    NO_POS,
                )?;
                Some(())
            }
            JsExpr::Unary(JsUnaryOp::Plus, operand) => self.num_into(operand, dst, depth + 1),
            JsExpr::Binary(op, left, right) if numeric_binary_opcode(*op).is_some() => {
                self.num_binary_into(*op, left, right, dst, depth + 1)
            }
            JsExpr::Ternary(cond, left, right) => {
                let cond_reg = self.test(cond, depth + 1)?;
                let jfalse = self.emit_jump_if_false(cond_reg, expr_pos(cond))?;
                self.num_into(left, dst, depth + 1)?;
                let jend = self.emit_jump(NO_POS)?;
                self.patch_jump(jfalse, self.code.len())?;
                self.num_into(right, dst, depth + 1)?;
                self.patch_jump(jend, self.code.len())?;
                Some(())
            }
            JsExpr::Call(call) => self.call_into(call, dst, depth + 1),
            JsExpr::Assign {
                op,
                target,
                value,
                ..
            } => self.assign_into(op, target, value, dst, depth + 1),
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => self.update_into(target, *delta, *prefix, dst, depth + 1),
            JsExpr::Sequence(items) => {
                let (last, init) = items.split_last()?;
                for item in init {
                    self.discard(item, depth + 1)?;
                }
                self.num_into(last, dst, depth + 1)
            }
            _ => None,
        }
    }

    fn num_binary_into(
        &mut self,
        op: JsBinOp,
        left: &JsExpr,
        right: &JsExpr,
        dst: u8,
        depth: usize,
    ) -> Option<()> {
        // `x - 1` / `x + 1` use the existing INC/DEC opcodes; IEEE results are
        // identical and no constant register is needed.
        match op {
            JsBinOp::Sub if is_one_literal(right) => {
                let value = self.num(left, depth + 1)?;
                self.emit(
                    NOp::Un {
                        opc: OP_DEC,
                        dst,
                        a: value,
                    },
                    NO_POS,
                )?;
                return Some(());
            }
            JsBinOp::Add if is_one_literal(right) => {
                let value = self.num(left, depth + 1)?;
                self.emit(
                    NOp::Un {
                        opc: OP_INC,
                        dst,
                        a: value,
                    },
                    NO_POS,
                )?;
                return Some(());
            }
            JsBinOp::Add if is_one_literal(left) => {
                let value = self.num(right, depth + 1)?;
                self.emit(
                    NOp::Un {
                        opc: OP_INC,
                        dst,
                        a: value,
                    },
                    NO_POS,
                )?;
                return Some(());
            }
            _ => {}
        }
        let opc = numeric_binary_opcode(op)?;
        let a = self.num(left, depth + 1)?;
        let b = self.num(right, depth + 1)?;
        self.emit(
            NOp::Bin {
                opc,
                dst,
                a,
                b,
            },
            expr_pos(left),
        )?;
        Some(())
    }

    fn assign_into(
        &mut self,
        op: &JsAssignOp,
        target: &JsExpr,
        value: &JsExpr,
        dst: u8,
        depth: usize,
    ) -> Option<()> {
        let JsExpr::Ident(name) = target else {
            return None;
        };
        let index = self.local_index(name)?;
        if !self.locals[index].writable {
            return None;
        }
        let reg = self.locals[index].reg;
        match op {
            JsAssignOp::Assign => {
                let rhs = self.num(value, depth + 1)?;
                self.emit(NOp::Move { dst: reg, a: rhs }, NO_POS)?;
                self.locals[index].initialized = true;
                if dst != reg {
                    self.emit(NOp::Move { dst, a: reg }, NO_POS)?;
                }
                Some(())
            }
            op => {
                let binop = op.arithmetic()?;
                let opc = numeric_binary_opcode(binop)?;
                let current = self.read_local(name)?;
                let rhs = self.num(value, depth + 1)?;
                self.emit(
                    NOp::Bin {
                        opc,
                        dst,
                        a: current,
                        b: rhs,
                    },
                    NO_POS,
                )?;
                if dst != reg {
                    self.emit(NOp::Move { dst: reg, a: dst }, NO_POS)?;
                }
                self.locals[index].initialized = true;
                Some(())
            }
        }
    }

    fn update_into(
        &mut self,
        target: &JsExpr,
        delta: f64,
        prefix: bool,
        dst: u8,
        depth: usize,
    ) -> Option<()> {
        self.tick(depth)?;
        let JsExpr::Ident(name) = target else {
            return None;
        };
        let index = self.local_index(name)?;
        if !self.locals[index].writable {
            return None;
        }
        let current = self.read_local(name)?;
        let reg = self.locals[index].reg;
        let opc = if delta.to_bits() == 1.0f64.to_bits() {
            OP_INC
        } else if delta.to_bits() == (-1.0f64).to_bits() {
            OP_DEC
        } else {
            return None;
        };
        if prefix {
            if dst == reg {
                self.emit(
                    NOp::Un {
                        opc,
                        dst: reg,
                        a: current,
                    },
                    NO_POS,
                )?;
            } else {
                self.emit(
                    NOp::Un {
                        opc,
                        dst,
                        a: current,
                    },
                    NO_POS,
                )?;
                self.emit(NOp::Move { dst: reg, a: dst }, NO_POS)?;
            }
        } else {
            if dst == reg {
                return None;
            }
            self.emit(NOp::Move { dst, a: current }, NO_POS)?;
            self.emit(
                NOp::Un {
                    opc,
                    dst: reg,
                    a: current,
                },
                NO_POS,
            )?;
        }
        self.locals[index].initialized = true;
        Some(())
    }

    fn call_into(&mut self, call: &CallExpr, dst: u8, depth: usize) -> Option<()> {
        if call.optional {
            return None;
        }
        let JsExpr::Ident(name) = &call.callee else {
            return None;
        };
        if name.as_str() != self.self_name {
            return None;
        }
        let argc = call.args.len();
        if argc != self.arity || argc > MAX_PARAMS {
            return None;
        }
        if !call
            .args
            .iter()
            .all(|arg| matches!(arg, ArrayElem::Single(_)))
        {
            return None;
        }
        // Reserve a contiguous argument block; `num_into` writes each value
        // directly into its slot.
        let base = self.next_reg;
        if base + argc > REGISTERS {
            return None;
        }
        self.next_reg += argc;
        for (i, arg) in call.args.iter().enumerate() {
            let ArrayElem::Single(expr) = arg else {
                return None;
            };
            self.num_into(expr, (base + i) as u8, depth + 1)?;
        }
        self.emit(
            NOp::Call {
                dst,
                base: base as u8,
                argc: argc as u8,
            },
            call.pos,
        )?;
        Some(())
    }

    fn lower(&self) -> Option<(Vec<BcInst>, Vec<u32>)> {
        let prologue = self.const_regs.len();
        if self.code.len() + prologue > MAX_CODE {
            return None;
        }
        let mut code = Vec::with_capacity(self.code.len() + prologue);
        let mut positions = Vec::with_capacity(self.code.len() + prologue);
        for &(bits, reg) in &self.const_regs {
            let index = self.consts.iter().position(|v| v.to_bits() == bits)? as i32;
            code.push(BcInst::new(OP_LOAD_CONST, reg, 0, 0, index));
            positions.push(NO_POS);
        }
        for emitted in &self.code {
            let inst = match emitted.op {
                NOp::Bin { opc, dst, a, b } => BcInst::new(opc, dst, a, b, 0),
                NOp::Un { opc, dst, a } => BcInst::new(opc, dst, a, 0, 0),
                NOp::Move { dst, a } => BcInst::new(OP_MOVE, dst, a, 0, 0),
                NOp::Jump { target } => {
                    let pc = prologue.checked_add(target)?;
                    if pc >= self.code.len() + prologue {
                        return None;
                    }
                    BcInst::new(OP_JUMP, 0, 0, 0, pc as i32)
                }
                NOp::JumpIfFalse { reg, target } => {
                    let pc = prologue.checked_add(target)?;
                    if pc >= self.code.len() + prologue {
                        return None;
                    }
                    BcInst::new(OP_JUMP_IF_FALSE, 0, reg, 0, pc as i32)
                }
                NOp::Call { dst, base, argc } => BcInst::new(OP_CALL, dst, base, argc, 0),
                NOp::Ret { reg } => BcInst::new(OP_RET, 0, reg, 0, 0),
            };
            code.push(inst);
            positions.push(emitted.pos);
        }
        Some((code, positions))
    }
}

fn collect_decls(list: &[JsStmt], out: &mut Vec<(String, bool)>) -> Option<()> {
    for stmt in list {
        match stmt {
            JsStmt::Empty | JsStmt::Strict | JsStmt::Expr(_) | JsStmt::Return(_) => {}
            JsStmt::VarDecl { kind, decls } => {
                let writable = match kind {
                    VarKind::Var | VarKind::Let => true,
                    VarKind::Const => false,
                    _ => return None,
                };
                for (pattern, _) in decls {
                    let BindingPattern::Ident(name) = pattern else {
                        return None;
                    };
                    if out.iter().any(|(existing, _)| existing == name) {
                        return None;
                    }
                    out.push((name.clone(), writable));
                }
            }
            JsStmt::Block(list) => collect_decls(list, out)?,
            JsStmt::If(if_stmt) => {
                collect_decls(std::slice::from_ref(&if_stmt.then_branch), out)?;
                if let Some(else_branch) = &if_stmt.else_branch {
                    collect_decls(std::slice::from_ref(else_branch), out)?;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

fn compile(
    rt: &JsRuntime,
    closure: EnvId,
    ast: &FunctionAst,
    fn_obj: ObjId,
) -> Option<CompiledFn> {
    if ast.constructor.is_some()
        || ast.is_async
        || ast.is_generator
        || ast.is_arrow
        || !ast.simple_params
    {
        return None;
    }
    let self_name = ast.name.as_deref().filter(|name| !name.is_empty())?;
    let source = ast.source.as_ref()?;
    if source.needs_arguments || source.needs_target || source.may_eval {
        return None;
    }
    let arity = ast.params.len();
    if arity > MAX_PARAMS {
        return None;
    }
    if !self_binding_ok(rt, closure, self_name, fn_obj) {
        return None;
    }
    let mut seen: Vec<String> = Vec::new();
    for param in &ast.params {
        if param.is_rest || param.default.is_some() {
            return None;
        }
        let BindingPattern::Ident(name) = &param.pattern else {
            return None;
        };
        if name == self_name || seen.iter().any(|existing| existing == name) {
            return None;
        }
        seen.push(name.clone());
    }
    let mut decls = Vec::new();
    collect_decls(&ast.body, &mut decls)?;
    for (name, _) in &decls {
        if name == self_name || seen.iter().any(|existing| existing == name) {
            return None;
        }
        seen.push(name.clone());
    }
    if arity + decls.len() + 1 >= REGISTERS {
        return None;
    }
    let mut locals = Vec::with_capacity(arity + decls.len());
    for (index, param) in ast.params.iter().enumerate() {
        let BindingPattern::Ident(name) = &param.pattern else {
            return None;
        };
        locals.push(Local {
            name: name.clone(),
            reg: index as u8,
            writable: true,
            initialized: true,
        });
    }
    for (offset, (name, writable)) in decls.into_iter().enumerate() {
        locals.push(Local {
            name,
            reg: (arity + offset) as u8,
            writable,
            initialized: false,
        });
    }
    let mut compiler = Compiler {
        self_name,
        arity,
        code: Vec::new(),
        consts: Vec::new(),
        const_regs: Vec::new(),
        next_reg: arity + locals.len(),
        locals,
        nodes: 0,
    };
    if compiler.stmts(&ast.body, 0)? != Flow::Terminated {
        return None;
    }
    let (code, positions) = compiler.lower()?;
    // R-1 targets call frames: only functions that actually contain a
    // self-recursive `OP_CALL` switch tier. Straight-line numeric helpers stay
    // on the existing quick/fastnum tiers, preserving their step accounting.
    if !code.iter().any(|inst| inst.op == OP_CALL) {
        return None;
    }
    Some(CompiledFn {
        code,
        consts: compiler.consts,
        arity,
        positions,
        self_name: self_name.into(),
        source_start: source.start,
        disabled: AtomicBool::new(false),
    })
}

fn throw_with_trace(
    rt: &mut JsRuntime,
    fn_obj: ObjId,
    plan: &CompiledFn,
    frames: &[VmCallFrame],
    depth: usize,
    resume_pc: u32,
    message: &str,
) -> JsVal {
    let saved = rt.active_calls.len();
    let root_pc = if depth == 0 {
        resume_pc
    } else {
        frames
            .first()
            .map_or(resume_pc, |frame| frame.return_pc.saturating_sub(1))
    };
    if let Some(frame) = rt.active_calls.last_mut()
        && frame.fn_obj == Some(fn_obj)
        && frame.positioned
    {
        frame.pos = plan.pos_at(root_pc);
    }
    // Synthesize the numeric recursion frames lazily only when an error is
    // actually created; the hot path never pushes to `active_calls`.
    for level in 1..=depth {
        let pc = if level < depth {
            frames
                .get(level)
                .map_or(resume_pc, |frame| frame.return_pc.saturating_sub(1))
        } else {
            resume_pc
        };
        rt.active_calls.push(CallFrame {
            fn_obj: Some(fn_obj),
            label: None,
            origin: None,
            pos: plan.pos_at(pc),
            is_constructor: false,
            positioned: true,
        });
    }
    let error = rt.throw_str(message);
    rt.active_calls.truncate(saved);
    error
}

fn run_plan(
    rt: &mut JsRuntime,
    fn_obj: ObjId,
    plan: &Arc<CompiledFn>,
    vals: &[f64],
) -> Option<Result<JsVal, JsVal>> {
    let call_cost = plan.code.len() as u64;
    if call_cost == 0 || rt.step_budget < call_cost as usize {
        // Not enough budget for one activation: let the ordinary interpreter
        // report the budget error with its own trace.
        return None;
    }
    let remaining = ferrum_platform::js_call_depth_cap().saturating_sub(rt.call_depth);
    let frame_limit = remaining.min(MAX_FRAMES);
    rt.step_budget -= call_cost as usize;
    let chunk_steps = CALL_CHUNK.saturating_mul(call_cost);
    let mut scratch = take_scratch();
    for (index, &value) in vals.iter().enumerate() {
        scratch.regs[index] = value;
    }
    let mut ctx = VmExecCtx {
        code: plan.code.as_ptr(),
        regs: scratch.regs.as_mut_ptr(),
        seqs: std::ptr::null(),
        consts: if plan.consts.is_empty() {
            std::ptr::null()
        } else {
            plan.consts.as_ptr()
        },
        stores: std::ptr::null(),
        store_count: 0,
        exit_status: EXIT_DEOPT,
        budget_iters: 0,
        iters_done: 0,
        completion_val: 0.0,
        completion_reg: -1,
        _pad: 0,
        helpers: &numeric_vm::JS_VM_HELPERS,
        frames: scratch.frames.as_mut_ptr(),
        frame_limit: frame_limit as u32,
        frame_depth: 0,
        resume_pc: 0,
        call_cost: call_cost as u32,
        budget_left: 0,
    };
    let mut activations = 1u64;
    let mut fallbacks = 0u64;
    let outcome = 'run: loop {
        if crate::interrupt::requested() || rt.workers.closing() {
            rt.step_budget = 0;
            let error = throw_with_trace(
                rt,
                fn_obj,
                plan,
                &scratch.frames,
                ctx.frame_depth as usize,
                ctx.resume_pc,
                "AbortError: Script interrupted",
            );
            break 'run Some(Err(error));
        }
        if rt.step_budget == 0 {
            let error = throw_with_trace(
                rt,
                fn_obj,
                plan,
                &scratch.frames,
                ctx.frame_depth as usize,
                ctx.resume_pc,
                "RangeError: Script execution budget exceeded",
            );
            break 'run Some(Err(error));
        }
        let chunk = (rt.step_budget as u64).min(chunk_steps).max(1);
        ctx.budget_iters = chunk;
        ctx.budget_left = 0;
        ctx.exit_status = EXIT_DEOPT;
        // SAFETY: `plan.code` was produced by this module's compiler (register
        // indices < 128, valid jump targets/constants, `OP_CALL` callee id 0);
        // `scratch` keeps registers and frames alive for the whole call.
        unsafe { numeric_vm::exec_bytecode(&mut ctx) };
        let consumed = ctx.budget_iters.saturating_sub(ctx.budget_left);
        rt.step_budget = rt.step_budget.saturating_sub(consumed as usize);
        activations = activations.saturating_add(consumed / call_cost);
        crate::profiler::sample(rt);
        match ctx.exit_status {
            EXIT_RETURN => break 'run Some(Ok(JsVal::Number(ctx.completion_val))),
            EXIT_BUDGET => {
                if crate::interrupt::requested() || rt.workers.closing() {
                    rt.step_budget = 0;
                    let error = throw_with_trace(
                        rt,
                        fn_obj,
                        plan,
                        &scratch.frames,
                        ctx.frame_depth as usize,
                        ctx.resume_pc,
                        "AbortError: Script interrupted",
                    );
                    break 'run Some(Err(error));
                }
                if rt.step_budget >= call_cost as usize {
                    // Chunk boundary (interrupt latency bound) or enough budget
                    // left for another activation: resume from `ctx.resume_pc`.
                    continue;
                }
                rt.step_budget = 0;
                let error = throw_with_trace(
                    rt,
                    fn_obj,
                    plan,
                    &scratch.frames,
                    ctx.frame_depth as usize,
                    ctx.resume_pc,
                    "RangeError: Script execution budget exceeded",
                );
                break 'run Some(Err(error));
            }
            EXIT_STACK_OVERFLOW => {
                let error = throw_with_trace(
                    rt,
                    fn_obj,
                    plan,
                    &scratch.frames,
                    ctx.frame_depth as usize,
                    ctx.resume_pc,
                    "RangeError: Maximum call stack size exceeded",
                );
                break 'run Some(Err(error));
            }
            _ => {
                // Pure numeric code has no effects: discard this activation and
                // let the ordinary path run the original call. Disable the plan
                // so later calls do not pay the deopt again.
                plan.disabled.store(true, Ordering::Relaxed);
                fallbacks += 1;
                break 'run None;
            }
        }
    };
    put_scratch(scratch);
    #[cfg(any(test, feature = "conformance"))]
    STATS.with(|cell| {
        let (entries, acts, fails) = cell.get();
        cell.set((entries + 1, acts + activations, fails + fallbacks));
    });
    #[cfg(not(any(test, feature = "conformance")))]
    let _ = fallbacks;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_script;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    struct Flags {
        portable: bool,
        disabled: bool,
    }

    impl Flags {
        fn set(portable: bool, disabled: bool) -> Self {
            Self {
                portable: numeric_vm::set_force_portable(portable),
                disabled: set_test_disabled(disabled),
            }
        }
    }

    impl Drop for Flags {
        fn drop(&mut self) {
            numeric_vm::set_force_portable(self.portable);
            set_test_disabled(self.disabled);
        }
    }

    fn test_rt() -> JsRuntime {
        JsRuntime::new(
            parse_html("<!doctype html>"),
            Url::parse("https://rec.example/").unwrap(),
            HttpClient::new(),
        )
    }

    fn reset_stats() {
        STATS.with(|cell| cell.set((0, 0, 0)));
    }

    fn stats() -> (u64, u64, u64) {
        STATS.with(|cell| cell.get())
    }

    fn run_script(source: &str, portable: bool, disabled: bool) -> (String, (u64, u64, u64)) {
        let _flags = Flags::set(portable, disabled);
        reset_stats();
        let mut rt = test_rt();
        let out = match rt.eval_script(source) {
            Ok(value) => rt.val_to_string(&value),
            Err(error) => format!("ERR:{error}"),
        };
        (out, stats())
    }

    #[test]
    fn recursive_fib_matches_baseline_native_and_portable() {
        let source = r#"
            function fib(n){return n<2?n:fib(n-1)+fib(n-2)}
            var s=0;
            for(var i=0;i<25;i++) s+=fib(10);
            [fib(0),fib(1),fib(2),fib(10),fib(20),s].join('|')
        "#;
        let (base, base_stats) = run_script(source, false, true);
        assert_eq!(base_stats, (0, 0, 0), "disabled hook must stay off the numeric path");
        assert_eq!(base, "0|1|1|55|6765|1375");
        let (native, native_stats) = run_script(source, false, false);
        let (portable, portable_stats) = run_script(source, true, false);
        assert_eq!(native, base, "native result differs from AST/quick baseline");
        assert_eq!(portable, base, "portable result differs from AST/quick baseline");
        assert_eq!(native_stats, portable_stats, "native/portable counters differ");
        assert!(
            native_stats.0 > 0 && native_stats.1 > 1000,
            "numeric function path did not execute: {native_stats:?}"
        );
    }

    #[test]
    fn edge_arguments_string_arg_and_minus_zero_match_ast_semantics() {
        let source = r#"
            function fib(n){return n<2?n:fib(n-1)+fib(n-2)}
            var s=0;
            for(var i=0;i<120;i++) s+=fib(6);
            [fib(0),fib(1),fib(-1),fib(-3.5),fib(2.5),fib(1.5),fib(0.5),fib("3"),Object.is(fib(-0),-0),s].join('|')
        "#;
        let (base, base_stats) = run_script(source, false, true);
        assert_eq!(base_stats, (0, 0, 0));
        let (native, native_stats) = run_script(source, false, false);
        let (portable, portable_stats) = run_script(source, true, false);
        assert_eq!(native, base);
        assert_eq!(portable, base);
        assert_eq!(native_stats, portable_stats);
        assert!(native_stats.0 > 0 && native_stats.1 > 1000, "{native_stats:?}");
    }

    #[test]
    fn deep_recursion_overflows_with_range_error_and_numeric_stack_frames() {
        let source = r#"
            function down(n){return n>0?down(n-1):0}
            var warm=0;
            for(var i=0;i<8;i++) warm+=down(10);
            var out;
            try { down(5000); out='no-throw'; }
            catch(e) { out=e.name+'|'+e.message+'|'+(e.stack||''); }
            out
        "#;
        let (base, base_stats) = run_script(source, false, true);
        assert_eq!(base_stats, (0, 0, 0));
        assert!(
            base.contains("RangeError|Maximum call stack size exceeded"),
            "baseline did not throw RangeError: {base}"
        );
        let (native, native_stats) = run_script(source, false, false);
        let (portable, portable_stats) = run_script(source, true, false);
        assert_eq!(native_stats, portable_stats, "native/portable counters differ");
        assert!(native_stats.0 > 0 && native_stats.1 > 1000, "{native_stats:?}");
        assert_eq!(native, portable, "native/portable overflow result differs");
        for (label, out) in [("native", &native), ("portable", &portable)] {
            assert!(
                out.contains("RangeError|Maximum call stack size exceeded"),
                "{label}: missing RangeError: {out}"
            );
            assert!(
                out.matches("at down (https://rec.example/:").count() >= 20,
                "{label}: numeric recursion frames missing from stack: {out}"
            );
        }
    }

    #[test]
    fn global_reassignment_guard_falls_back_and_restores_plan() {
        let _flags = Flags::set(false, false);
        reset_stats();
        let mut rt = test_rt();
        rt.eval_script("function fib(n){return n<2?n:fib(n-1)+fib(n-2)}")
            .unwrap();
        for _ in 0..10 {
            let value = rt.eval_script("fib(10)").unwrap();
            assert_eq!(rt.val_to_string(&value), "55");
        }
        let (entries, _, _) = stats();
        assert!(entries > 0, "plan should be active after warmup: {:?}", stats());
        rt.eval_script("var orig=fib; fib=function(n){return n*2}")
            .unwrap();
        let before = stats();
        let value = rt.eval_script("fib(10)").unwrap();
        assert_eq!(rt.val_to_string(&value), "20");
        let value = rt.eval_script("orig(4)").unwrap();
        assert_eq!(rt.val_to_string(&value), "10");
        let after = stats();
        assert_eq!(
            after.0, before.0,
            "old numeric plan must not run while global fib points elsewhere"
        );
        rt.eval_script("fib=orig").unwrap();
        let value = rt.eval_script("fib(10)").unwrap();
        assert_eq!(rt.val_to_string(&value), "55");
        assert!(stats().0 > after.0, "restored global binding should reuse the plan");
    }

    #[test]
    fn non_numeric_and_local_recursive_functions_reject_compilation() {
        let source = r#"
            function texty(n){ if(n<=0) return ''; return n+texty(n-1); }
            function withThis(n){ return this.x + (n>0? n:0); }
            function captures(n){ return n + captured; }
            function usesArgs(n){ return arguments.length + (n|0); }
            function outer(){ function inner(n){return n<2?1:inner(n-1)} return inner(20); }
            var captured=7;
            var box={x:5, withThis:withThis};
            var s=0;
            for(var i=0;i<80;i++){
                s += texty(3).length;
                s += box.withThis(i&3);
                s += captures(i&3);
                s += usesArgs(i&3);
                s += outer();
            }
            s+'|'+texty(4)
        "#;
        let (base, base_stats) = run_script(source, false, true);
        assert_eq!(base_stats, (0, 0, 0));
        let (native, native_stats) = run_script(source, false, false);
        let (portable, portable_stats) = run_script(source, true, false);
        assert!(native_stats.0 == 0 && native_stats.1 == 0, "{native_stats:?}");
        assert_eq!(native_stats, portable_stats);
        assert_eq!(native, base);
        assert_eq!(portable, base);
    }

    #[test]
    fn numeric_plan_mixes_with_ordinary_callers() {
        let source = r#"
            function fib(n){return n<2?n:fib(n-1)+fib(n-2)}
            function wrap(k){ var t=0; for(var i=0;i<6;i++) t+=fib(i+k); return {v:t}; }
            var total=0;
            for(var j=0;j<40;j++) total += wrap(j&3).v + fib(j&7);
            total+'|'+fib(15)
        "#;
        let (base, _) = run_script(source, false, true);
        let (native, native_stats) = run_script(source, false, false);
        let (portable, portable_stats) = run_script(source, true, false);
        assert_eq!(native, base);
        assert_eq!(portable, base);
        assert_eq!(native_stats, portable_stats);
        assert!(native_stats.0 > 0 && native_stats.1 > 1000, "{native_stats:?}");
    }

    #[test]
    fn budget_exhaustion_inside_numeric_call_throws_range_error() {
        for portable in [false, true] {
            let _flags = Flags::set(portable, false);
            reset_stats();
            let mut rt = test_rt();
            rt.eval_script("function fib(n){return n<2?n:fib(n-1)+fib(n-2)}")
                .unwrap();
            for _ in 0..12 {
                let program = parse_script("fib(10)").unwrap();
                rt.eval_parsed(&program, 30_000_000).unwrap();
            }
            let before = stats();
            assert!(before.0 > 0, "portable={portable}: plan not active");
            let program = parse_script("fib(30)").unwrap();
            let error = rt
                .eval_parsed(&program, 50_000)
                .expect_err("fib(30) must exhaust the budget");
            let message = rt.val_to_string(&error);
            assert!(
                message.contains("RangeError: Script execution budget exceeded"),
                "portable={portable}: {message}"
            );
            assert_eq!(rt.step_budget, 0, "portable={portable}: step_budget");
            let after = stats();
            assert!(
                after.0 > before.0 && after.1 > before.1,
                "portable={portable}: numeric path did not run: {before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn numeric_locals_bitwise_if_and_deopt_fallback_match_baseline() {
        let source = r#"
            function mix(n,k){
                if(!(n>0)) return k;
                var a=(n&7)+k;
                var b=a*a;
                b+=n-1;
                if(b>100){ b-=50; }
                return b + mix(n-1,k&3);
            }
            var s=0;
            for(var i=0;i<80;i++) s+=mix(i%9,i&3);
            var edge=[mix(2.5,1),mix(1,NaN),mix(1,9223372036854775808),mix(1,Infinity)];
            [s,mix(10,3)].concat(edge).join('|')+'|'+(edge.map(function(x){return x===x}).join(','))
        "#;
        let (base, base_stats) = run_script(source, false, true);
        assert_eq!(base_stats, (0, 0, 0));
        let (native, native_stats) = run_script(source, false, false);
        let (portable, portable_stats) = run_script(source, true, false);
        assert_eq!(native, base);
        assert_eq!(portable, base);
        assert_eq!(native_stats, portable_stats);
        assert!(native_stats.0 > 0 && native_stats.1 > 200, "{native_stats:?}");
        assert!(native_stats.2 > 0, "bitwise non-int32 edge should disable the plan: {native_stats:?}");
    }

    #[test]
    fn interrupt_stops_long_numeric_recursion() {
        let _flags = Flags::set(false, false);
        reset_stats();
        let mut rt = test_rt();
        rt.eval_script("function fib(n){return n<2?n:fib(n-1)+fib(n-2)}")
            .unwrap();
        for _ in 0..12 {
            let program = parse_script("fib(10)").unwrap();
            rt.eval_parsed(&program, 30_000_000).unwrap();
        }
        let before = stats();
        assert!(before.0 > 0, "plan not active");
        let interrupt = crate::Interrupt::default();
        let signal = interrupt.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(15));
            signal.cancel();
        });
        let program = parse_script("fib(36)").unwrap();
        let version = interrupt.version();
        let result = interrupt.run(version, || rt.eval_parsed(&program, 1_000_000_000));
        let _ = canceller.join();
        let error = result.expect_err("long recursion must be interrupted");
        let message = rt.val_to_string(&error);
        assert!(
            message.contains("AbortError: Script interrupted"),
            "{message}"
        );
        assert_eq!(rt.step_budget, 0);
        let after = stats();
        assert!(after.0 > before.0 && after.1 > before.1, "{before:?} -> {after:?}");
    }

    #[test]
    fn non_numeric_and_extra_arguments_bypass_warmup_and_compilation() {
        use crate::value::{JsFunction, JsVal, ObjectKind};

        let _flags = Flags::set(false, false);
        reset_stats();
        let mut rt = test_rt();
        rt.eval_script("function count(n){return n>0?count(n-1)+1:0}")
            .expect("definition must evaluate");
        let value = rt.eval_script("count").expect("count lookup");
        let JsVal::Object(id) = value else {
            panic!("count must be a function object");
        };
        let warm_calls = |rt: &JsRuntime| -> u32 {
            match &rt.heap[id.0].kind {
                ObjectKind::Function(JsFunction::User { ast, .. }) => {
                    ast.numeric_fn
                        .calls
                        .load(std::sync::atomic::Ordering::Relaxed)
                }
                _ => panic!("expected a user function"),
            }
        };
        let compiled = |rt: &JsRuntime| -> bool {
            match &rt.heap[id.0].kind {
                ObjectKind::Function(JsFunction::User { ast, .. }) => {
                    matches!(ast.numeric_fn.plan.get(), Some(Some(_)))
                }
                _ => panic!("expected a user function"),
            }
        };
        let eval = |rt: &mut JsRuntime, source: &str| -> String {
            let value = rt
                .eval_script(source)
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            rt.val_to_string(&value)
        };

        // Below the warmup threshold numeric calls increment the counter.
        for _ in 0..(WARMUP_CALLS - 1) {
            assert_eq!(eval(&mut rt, "count(0)"), "0");
        }
        assert_eq!(warm_calls(&rt), WARMUP_CALLS - 1);
        assert!(!compiled(&rt));
        assert_eq!(stats(), (0, 0, 0));

        // Non-numeric arguments and wrong arity take the general path without
        // touching the warmup counter or compiling a plan.
        assert_eq!(eval(&mut rt, "count('x')"), "0");
        assert_eq!(eval(&mut rt, "count({})"), "0");
        assert_eq!(eval(&mut rt, "count(false)"), "0");
        assert_eq!(eval(&mut rt, "count()"), "0");
        assert_eq!(eval(&mut rt, "count(0, 2)"), "0");
        assert_eq!(eval(&mut rt, "count(0, 1, 2, 3, 4, 5, 6, 7, 8)"), "0");
        assert_eq!(eval(&mut rt, "count('x', 2)"), "0");
        assert_eq!(warm_calls(&rt), WARMUP_CALLS - 1);
        assert!(!compiled(&rt));
        assert_eq!(stats(), (0, 0, 0));

        // One non-recursive numeric call finishes warmup; the following call
        // with a cached plan executes on the numeric VM.
        assert_eq!(eval(&mut rt, "count(0)"), "0");
        assert_eq!(warm_calls(&rt), WARMUP_CALLS);
        assert!(compiled(&rt));
        assert_eq!(stats(), (0, 0, 0), "the compiling call stays off the plan");
        assert_eq!(eval(&mut rt, "count(3)"), "3");
        assert!(stats().0 > 0, "plan must execute after compilation");

        // Once active, non-numeric and wrong-arity calls still fall back
        // without changing plan counters or stats.
        let before_stats = stats();
        let before_calls = warm_calls(&rt);
        assert_eq!(eval(&mut rt, "count('x')"), "0");
        assert_eq!(eval(&mut rt, "count(0, 10)"), "0");
        assert_eq!(stats(), before_stats);
        assert_eq!(warm_calls(&rt), before_calls);
    }
}
