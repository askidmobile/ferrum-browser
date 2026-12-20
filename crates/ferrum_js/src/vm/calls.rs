//! Prepare call arguments before discarding a strict caller. Only calls
//! without further work in that caller are eligible for frame reuse.
use super::*;

pub(super) struct Call {
    pub function: ObjId,
    pub receiver: JsVal,
    pub args: Vec<JsVal>,
}

pub(super) enum Prepared {
    Value(JsVal),
    Invoke(Call),
}

impl Prepared {
    pub(super) fn run(self, rt: &mut JsRuntime) -> Result<JsVal, JsVal> {
        match self {
            Self::Value(v) => Ok(v),
            Self::Invoke(call) => {
                let result = rt.call_function(call.function, call.receiver, &call.args);
                rt.recycle_args(call.args);
                result
            }
        }
    }
}

impl JsRuntime {
    // The pair is evaluated once, before arguments. Evaluation of a
    // reference (including super, a private method, or a with binding)
    // determines both the callee and its receiver.
    pub(super) fn callee(
        &mut self,
        callee: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<Option<(JsVal, JsVal)>, JsVal> {
        Ok(Some(match callee {
            method if classes::special(method) => self.read_method(method, env, this_val)?,
            JsExpr::Member(m) => {
                let recv = self.eval_expr(&m.object, env, this_val)?;
                if m.optional && recv.is_nullish() {
                    return Ok(None);
                }
                self.set_frame_pos(m.pos);
                (self.get_member_ic(&recv, &m.prop, &m.ic)?, recv)
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                let recv = self.eval_expr(object, env, this_val)?;
                if *optional && recv.is_nullish() {
                    return Ok(None);
                }
                let key = self.eval_expr(index, env, this_val)?;
                self.set_frame_pos(*pos);
                (self.get_computed(&recv, key)?, recv)
            }
            JsExpr::OptionalChain(chain) => self
                .eval_chain(chain, env, this_val, false)?
                .unwrap_or((JsVal::Undefined, JsVal::Undefined)),
            JsExpr::Super => (self.super_base(this_val)?, this_val.clone()),
            JsExpr::Ident(name) => {
                self.set_frame_pos(name.pos);
                let mut base = None;
                let value = self.lookup_receiver_impl(env, name, &mut base, false, Some(callee as *const JsExpr as usize))?;
                (value, base.map_or(JsVal::Undefined, JsVal::Object))
            }
            other => (self.eval_expr(other, env, this_val)?, JsVal::Undefined),
        }))
    }

    pub(super) fn prepare_call(
        &mut self,
        callee: &JsExpr,
        args: &[ArrayElem],
        optional: bool,
        call_pos: u32,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<Prepared, JsVal> {
        let Some((target, receiver)) = self.callee(callee, env, this_val)? else {
            return Ok(Prepared::Value(JsVal::Undefined));
        };
        if optional && target.is_nullish() {
            return Ok(Prepared::Value(JsVal::Undefined));
        }
        let values = self.eval_arg_list(args, env, this_val)?;
        self.set_frame_pos(call_pos);
        let JsVal::Object(function) = target else {
            self.recycle_args(values);
            return Err(self.not_callable(callee));
        };
        if !self.is_callable(function) {
            self.recycle_args(values);
            return Err(self.not_callable(callee));
        }
        let result = if !optional
            && matches!(callee,JsExpr::Ident(s) if s=="eval")
            && self.heap[function.0].realm == self.realms.current
            && matches!(
                self.heap[function.0].kind,
                ObjectKind::Function(JsFunction::Native { name: "eval", .. })
            ) {
            self.perform_eval(Some((env, this_val)), &values)
        } else if matches!(callee, JsExpr::Super) {
            self.super_construct(this_val, function, &values)
        } else {
            return Ok(Prepared::Invoke(Call {
                function,
                receiver,
                args: values,
            }));
        };
        self.recycle_args(values);
        result.map(Prepared::Value)
    }

    pub(super) fn not_callable(&mut self, callee: &JsExpr) -> JsVal {
        let hint = match callee {
            JsExpr::Ident(n) => n.as_str().to_owned(),
            JsExpr::Member(m) => format!(".{}", m.prop),
            _ => String::from("<expr>"),
        };
        self.throw_str(format!("TypeError: {hint} is not a function"))
    }

    fn template_object(&mut self, parts: &std::sync::Arc<TemplateParts>) -> Result<ObjId, JsVal> {
        // Identity belongs to the parse site, not to the literal's text.
        // A weak AST key prevents address reuse until the next collection.
        let key = std::sync::Arc::as_ptr(parts) as usize;
        if let Some((_, id)) = self.template_objects.get(&key) {
            return Ok(*id);
        }
        let cooked = parts
            .cooked
            .iter()
            .map(|v| v.clone().map_or(JsVal::Undefined, JsVal::Str))
            .collect();
        let raw = parts.raw.iter().map(|v| JsVal::str(v.clone())).collect();
        let raw = self.alloc_array(raw);
        let cooked = self.alloc_array(cooked);
        self.lock_properties(&[JsVal::Object(raw)], true)?;
        self.set_hidden(cooked, "raw", JsVal::Object(raw));
        self.lock_properties(&[JsVal::Object(cooked)], true)?;
        self.template_objects
            .insert(key, (std::sync::Arc::downgrade(parts), cooked));
        Ok(cooked)
    }

    pub(super) fn prepare_tag(
        &mut self,
        tag: &JsExpr,
        parts: &std::sync::Arc<TemplateParts>,
        exprs: &[JsExpr],
        tag_pos: u32,
        env: EnvId,
        this: &JsVal,
    ) -> Result<Prepared, JsVal> {
        let Some((target, receiver)) = self.callee(tag, env, this)? else {
            return Ok(Prepared::Value(JsVal::Undefined));
        };
        let strings = self.template_object(parts)?;
        let mut args = Vec::with_capacity(exprs.len() + 1);
        args.push(JsVal::Object(strings));
        for expr in exprs {
            args.push(self.eval_expr(expr, env, this)?);
        }
        self.set_frame_pos(tag_pos);
        let JsVal::Object(function) = target else {
            return Err(self.not_callable(tag));
        };
        Ok(Prepared::Invoke(Call {
            function,
            receiver,
            args,
        }))
    }

    pub(super) fn return_expr(
        &mut self,
        mut expr: &JsExpr,
        env: EnvId,
        this: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        // Follow only the selected tail path. Non-tail calls (left
        // operands, conditions, earlier comma operands) run normally.
        loop {
            let prepared = match expr {
                JsExpr::Call(call) => {
                    self.check_budget()?;
                    self.prepare_call(&call.callee, &call.args, call.optional, call.pos, env, this)?
                }
                JsExpr::OptionalChain(chain) if matches!(&**chain, JsExpr::Call(_)) => {
                    self.check_budget()?;
                    let JsExpr::Call(call) = &**chain else {
                        unreachable!()
                    };
                    let Some((f, receiver)) = self.eval_chain(&call.callee, env, this, false)?
                    else {
                        return Ok(StmtFlow::Return(JsVal::Undefined));
                    };
                    if call.optional && f.is_nullish() {
                        return Ok(StmtFlow::Return(JsVal::Undefined));
                    }
                    let args = self.eval_arg_list(&call.args, env, this)?;
                    self.set_frame_pos(call.pos);
                    let JsVal::Object(function) = f else {
                        return Err(self.not_callable(&call.callee));
                    };
                    Prepared::Invoke(Call {
                        function,
                        receiver,
                        args,
                    })
                }
                JsExpr::TaggedTemplate(tt) => {
                    self.check_budget()?;
                    self.prepare_tag(&tt.tag, &tt.parts, &tt.exprs, tt.pos, env, this)?
                }
                JsExpr::Ternary(cond, yes, no) => {
                    self.check_budget()?;
                    expr = if self.eval_expr(cond, env, this)?.to_bool() {
                        yes
                    } else {
                        no
                    };
                    continue;
                }
                JsExpr::Sequence(list) if !list.is_empty() => {
                    // A 1-element Sequence wrapping a non-Sequence expression is
                    // a transparent parser parenthesization marker whose inner
                    // expression charges its own step; real comma sequences (and
                    // manually nested Sequence nodes) still charge a step here.
                    if list.len() > 1 || matches!(list[0], JsExpr::Sequence(_)) {
                        self.check_budget()?;
                    }
                    let (last, prior) = list.split_last().unwrap();
                    for v in prior {
                        self.eval_expr(v, env, this)?;
                    }
                    expr = last;
                    continue;
                }
                JsExpr::Binary(
                    op @ (JsBinOp::Or | JsBinOp::And | JsBinOp::Nullish),
                    left,
                    right,
                ) => {
                    self.check_budget()?;
                    let value = self.eval_expr(left, env, this)?;
                    let done = match op {
                        JsBinOp::Or => value.to_bool(),
                        JsBinOp::And => !value.to_bool(),
                        _ => !value.is_nullish(),
                    };
                    if done {
                        return Ok(StmtFlow::Return(value));
                    }
                    expr = right;
                    continue;
                }
                _ => return self.eval_expr(expr, env, this).map(StmtFlow::Return),
            };
            return Ok(match prepared {
                Prepared::Value(value) => StmtFlow::Return(value),
                Prepared::Invoke(call) => StmtFlow::Tail(call),
            });
        }
    }
}

impl JsRuntime {
    pub(super) fn install_forward(&mut self, owner: ObjId, mode: Forward) {
        let f = self.alloc_obj(
            Some(self.function_proto),
            ObjectKind::Function(JsFunction::Forward(mode)),
        );
        self.heap[f.0].native_length = match mode {
            Forward::Call => 1,
            Forward::Apply => 2,
            Forward::ReflectApply => 3,
        };
        self.set_hidden(owner, mode.name(), JsVal::Object(f));
    }

    // These built-ins perform PrepareForTailCall after checking the target
    // and evaluating the array-like argument list. Never read the list if
    // the target is already known not to be callable.
    pub(super) fn forward_call(
        &mut self,
        mode: Forward,
        this: JsVal,
        args: &[JsVal],
    ) -> Result<Call, JsVal> {
        let (target, args) = if mode == Forward::ReflectApply {
            (
                args.first().cloned().unwrap_or(JsVal::Undefined),
                args.get(1..).unwrap_or(&[]),
            )
        } else {
            (this, args)
        };
        let function = match target {
            JsVal::Object(id) if self.is_callable(id) => id,
            _ => return Err(self.throw_str("TypeError: target must be callable")),
        };
        let receiver = args.first().cloned().unwrap_or(JsVal::Undefined);
        let args = if mode == Forward::Call {
            let mut values = self.free_args.pop().unwrap_or_default();
            values.extend_from_slice(args.get(1..).unwrap_or(&[]));
            values
        } else {
            match args.get(1) {
                Some(v @ JsVal::Object(_)) => self.array_like(v)?,
                None | Some(JsVal::Null | JsVal::Undefined) if mode == Forward::Apply => Vec::new(),
                _ => {
                    return Err(
                        self.throw_str("TypeError: expected an array-like arguments object")
                    );
                }
            }
        };
        Ok(Call {
            function,
            receiver,
            args,
        })
    }
}
