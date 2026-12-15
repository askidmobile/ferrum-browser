//! Compact compiled form for pure numeric/bitwise single-expression
//! functions (`function f(x,y){return (x+y)>>>0}`). These helpers are common
//! in crypto/anti-bot JavaScript and avoid allocating an environment and
//! walking the full AST interpreter on every call.
use crate::ast::{ArrayElem, BindingPattern, JsBinOp, JsExpr, JsStmt, JsUnaryOp, ParamSpec};

#[derive(Debug, Clone)]
pub(crate) enum NumOp {
    Const(f64),
    Param(u16),
    Bin(JsBinOp),
    Unary(JsUnaryOp),
    Call(u16),
}

#[derive(Debug, Clone, Default)]
pub struct NumCode {
    pub(crate) ops: Vec<NumOp>,
    pub(crate) arity: usize,
    pub(crate) callees: Vec<NumCode>,
}

const MAX_OPS: usize = 160;
const MAX_DEPTH: usize = 40;
const MAX_CALLEES: usize = 8;

pub(crate) fn compile(params: &[ParamSpec], body: &[JsStmt]) -> Option<NumCode> {
    compile_inner(params, body, &mut |_| None)
}

pub(crate) fn compile_resolved<F>(
    params: &[ParamSpec],
    body: &[JsStmt],
    resolve: &mut F,
) -> Option<NumCode>
where
    F: FnMut(&str) -> Option<NumCode>,
{
    compile_inner(params, body, resolve)
}

fn compile_inner<F>(
    params: &[ParamSpec],
    body: &[JsStmt],
    resolve: &mut F,
) -> Option<NumCode>
where
    F: FnMut(&str) -> Option<NumCode>,
{
    if body.len() != 1 {
        return None;
    }
    let JsStmt::Return(Some(expr)) = &body[0] else {
        return None;
    };
    let mut names: Vec<&str> = Vec::with_capacity(params.len());
    for p in params {
        if p.is_rest || p.default.is_some() {
            return None;
        }
        let BindingPattern::Ident(name) = &p.pattern else {
            return None;
        };
        names.push(name.as_str());
    }
    let mut ops = Vec::new();
    let mut callees = Vec::new();
    compile_expr(
        expr,
        &names,
        &mut ops,
        &mut callees,
        resolve,
        0,
    )?;
    Some(NumCode {
        ops,
        arity: params.len(),
        callees,
    })
}

fn compile_expr<F>(
    expr: &JsExpr,
    params: &[&str],
    out: &mut Vec<NumOp>,
    callees: &mut Vec<NumCode>,
    resolve: &mut F,
    depth: usize,
) -> Option<()>
where
    F: FnMut(&str) -> Option<NumCode>,
{
    if depth > MAX_DEPTH || out.len() >= MAX_OPS {
        return None;
    }
    match expr {
        JsExpr::Number(n) if n.is_finite() => out.push(NumOp::Const(*n)),
        JsExpr::Ident(name) => {
            // Duplicate parameter names bind the last occurrence.
            let idx = params.iter().rposition(|p| *p == name.as_str())?;
            out.push(NumOp::Param(u16::try_from(idx).ok()?));
        }
        JsExpr::Unary(op, inner) => {
            if !matches!(op, JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot) {
                return None;
            }
            compile_expr(inner, params, out, callees, resolve, depth + 1)?;
            out.push(NumOp::Unary(*op));
        }
        JsExpr::Binary(op, l, r) => {
            use JsBinOp::*;
            if !matches!(
                op,
                Add | Sub
                    | Mul
                    | Div
                    | Rem
                    | BitAnd
                    | BitOr
                    | BitXor
                    | Shl
                    | Shr
                    | UShr
            ) {
                return None;
            }
            compile_expr(l, params, out, callees, resolve, depth + 1)?;
            compile_expr(r, params, out, callees, resolve, depth + 1)?;
            out.push(NumOp::Bin(*op));
        }
        JsExpr::Call {
            callee,
            args,
            optional: false,
        } => {
            if callees.len() >= MAX_CALLEES || args.len() > 8 {
                return None;
            }
            let JsExpr::Ident(name) = &**callee else {
                return None;
            };
            if !args.iter().all(|a| matches!(a, ArrayElem::Single(_))) {
                return None;
            }
            let code = resolve(name.as_str())?;
            if args.len() != code.arity {
                return None;
            }
            for a in args {
                let ArrayElem::Single(e) = a else {
                    return None;
                };
                compile_expr(e, params, out, callees, resolve, depth + 1)?;
            }
            let idx = callees.len();
            callees.push(code);
            out.push(NumOp::Call(u16::try_from(idx).ok()?));
        }
        _ => return None,
    }
    Some(())
}

#[inline]
fn eval_ops(code: &NumCode, arg: impl Fn(usize) -> Option<f64>) -> Option<f64> {
    let mut stack = [0f64; 64];
    let mut sp = 0usize;
    for op in &code.ops {
        match op {
            NumOp::Const(v) => {
                if sp >= stack.len() {
                    return None;
                }
                stack[sp] = *v;
                sp += 1;
            }
            NumOp::Param(i) => {
                if sp >= stack.len() {
                    return None;
                }
                stack[sp] = arg(*i as usize)?;
                sp += 1;
            }
            NumOp::Unary(op) => {
                if sp == 0 {
                    return None;
                }
                let a = stack[sp - 1];
                stack[sp - 1] = match op {
                    JsUnaryOp::Plus => a,
                    JsUnaryOp::Minus => -a,
                    JsUnaryOp::BitNot => (!crate::value::JsVal::Number(a).to_i32()) as f64,
                    _ => return None,
                };
            }
            NumOp::Bin(op) => {
                if sp < 2 {
                    return None;
                }
                let b = stack[sp - 1];
                let a = stack[sp - 2];
                sp -= 1;
                stack[sp - 1] = crate::vm::bigints::numeric(*op, a, b);
            }
            NumOp::Call(idx) => {
                let callee = code.callees.get(*idx as usize)?;
                let n = callee.arity;
                if n > 8 || sp < n {
                    return None;
                }
                let start = sp - n;
                let mut args = [0f64; 8];
                args[..n].copy_from_slice(&stack[start..sp]);
                let value = eval_numbers(callee, &args[..n])?;
                sp = start;
                if sp >= stack.len() {
                    return None;
                }
                stack[sp] = value;
                sp += 1;
            }
        }
    }
    (sp == 1).then_some(stack[0])
}

pub(crate) fn eval_args(code: &NumCode, args: &[crate::value::JsVal]) -> Option<f64> {
    if args.len() < code.arity {
        return None;
    }
    eval_ops(code, |i| match args.get(i) {
        Some(crate::value::JsVal::Number(n)) => Some(*n),
        _ => None,
    })
}

pub(crate) fn eval_numbers(code: &NumCode, args: &[f64]) -> Option<f64> {
    if args.len() < code.arity {
        return None;
    }
    eval_ops(code, |i| args.get(i).copied())
}
