use super::*;

impl JsRuntime {
    /// None means the chain short-circuited. An actual undefined property is
    /// still a value and a subsequent ordinary access on it must throw.
    ///
    /// Unwinds arbitrarily long left-leaning optional chains (`a?.b?.c()?.[d]...`)
    /// iteratively so 1,000+ chained operations use O(1) Rust stack.
    pub(super) fn eval_chain(
        &mut self,
        expr: &JsExpr,
        env: EnvId,
        this: &JsVal,
        delete: bool,
    ) -> Result<Option<(JsVal, JsVal)>, JsVal> {
        // Unwind left spine of Member / Index / Call nodes iteratively.
        let mut spine: Vec<&JsExpr> = Vec::new();
        let mut base = expr;
        loop {
            match base {
                JsExpr::Member(m) => {
                    if matches!(m.object, JsExpr::Super) {
                        break;
                    }
                    spine.push(base);
                    base = &m.object;
                }
                JsExpr::Index { object, .. } => {
                    if matches!(**object, JsExpr::Super) {
                        break;
                    }
                    spine.push(base);
                    base = object;
                }
                JsExpr::Call(call) => {
                    if matches!(call.callee, JsExpr::Super) {
                        break;
                    }
                    spine.push(base);
                    base = &call.callee;
                }
                _ => break,
            }
        }

        // Evaluate the leftmost base expression.
        self.check_budget()?;
        let (mut val, mut receiver) = match base {
            JsExpr::OptionalChain(inner) => {
                // Parentheses terminate nullish propagation, but the reference
                // itself still carries the receiver into an outer call.
                self.eval_chain(inner, env, this, false)?
                    .unwrap_or((JsVal::Undefined, JsVal::Undefined))
            }
            JsExpr::Call(call) if matches!(call.callee, JsExpr::Super) => {
                (self.eval_expr(base, env, this)?, JsVal::Undefined)
            }
            JsExpr::Ident(name) => {
                self.set_frame_pos(name.pos);
                let mut base_obj = None;
                let value = self.lookup_receiver(env, name, &mut base_obj, false)?;
                (value, base_obj.map_or(JsVal::Undefined, JsVal::Object))
            }
            JsExpr::Member(m) if matches!(m.object, JsExpr::Super) => {
                self.read_method(base, env, this)?
            }
            JsExpr::Index { object, .. } if matches!(**object, JsExpr::Super) => {
                self.read_method(base, env, this)?
            }
            _ => (self.eval_expr(base, env, this)?, JsVal::Undefined),
        };

        // Replay postfix steps from innermost to outermost.
        let total = spine.len();
        for (i, step) in spine.into_iter().rev().enumerate() {
            self.check_budget()?;
            let is_last = i + 1 == total;
            match step {
                JsExpr::Member(m) => {
                    if m.optional && val.is_nullish() {
                        return Ok(None);
                    }
                    self.set_frame_pos(m.pos);
                    if m.prop.starts_with('#') {
                        let next = self.private_get(env, &m.prop, &val)?;
                        receiver = val;
                        val = next;
                        continue;
                    }
                    if delete && is_last {
                        if let JsVal::Object(id) = val {
                            let del = self.delete_reference(env, id, &m.prop)?;
                            return Ok(Some((del, val)));
                        }
                    }
                    let next = self.get_member_ic(&val, &m.prop, &m.ic)?;
                    receiver = val;
                    val = next;
                }
                JsExpr::Index {
                    index,
                    optional,
                    pos,
                    ..
                } => {
                    if *optional && val.is_nullish() {
                        return Ok(None);
                    }
                    let idx_val = self.eval_expr(index, env, this)?;
                    self.set_frame_pos(*pos);
                    if val.is_nullish() && delete && is_last {
                        return Err(self.throw_str("TypeError: Cannot convert undefined or null to object"));
                    }
                    let key = self.reference_key(&val, idx_val, false)?;
                    if delete && is_last {
                        if let JsVal::Object(id) = val {
                            let del = self.delete_reference(env, id, &key)?;
                            return Ok(Some((del, val)));
                        }
                    }
                    let next = self.get_prop(&val, &key)?;
                    receiver = val;
                    val = next;
                }
                JsExpr::Call(call) => {
                    if call.optional && val.is_nullish() {
                        return Ok(None);
                    }
                    let arg_vals = self.eval_arg_list(&call.args, env, this)?;
                    self.set_frame_pos(call.pos);
                    let JsVal::Object(id) = val else {
                        self.recycle_args(arg_vals);
                        return Err(self.throw_str("TypeError: not a function"));
                    };
                    let result = self.call_function(id, receiver, &arg_vals);
                    self.recycle_args(arg_vals);
                    val = result?;
                    receiver = JsVal::Undefined;
                }
                _ => unreachable!(),
            }
        }

        Ok(Some((val, receiver)))
    }
}
