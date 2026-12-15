//! Destructuring assignment evaluates a simple destination reference
//! before reading the source property or advancing the iterator. Property
//! conversion and the actual write still occur after the default initializer.
use super::*;

pub(super) enum Destination<'a> {
    Pattern(&'a BindingPattern),
    Property(JsVal, &'a str),
    Computed(JsVal, JsVal),
    Special(classes::Access),
    Identifier(EnvId, &'a str),
}

impl JsRuntime {
    pub(super) fn destination<'a>(
        &mut self,
        env: EnvId,
        pat: &'a BindingPattern,
        kind: Option<VarKind>,
        this: &JsVal,
    ) -> Result<Destination<'a>, JsVal> {
        use Destination::*;
        match pat {
            BindingPattern::Target(expr) if classes::special(expr) => {
                self.access(expr, env, this).map(Special)
            }
            BindingPattern::Target(expr) => match &**expr {
                JsExpr::Member { object, prop, .. } => {
                    Ok(Property(self.eval_expr(object, env, this)?, prop))
                }
                JsExpr::Index { object, index, .. } => {
                    let receiver = self.eval_expr(object, env, this)?;
                    let key = self.eval_expr(index, env, this)?;
                    Ok(Computed(receiver, key))
                }
                _ => Err(self.throw_str("SyntaxError: invalid destructuring target")),
            },
            BindingPattern::Ident(name) if kind.is_none() => {
                let mut scope = env;
                loop {
                    if self.envs[scope.0].with_object
                        && let Some(obj) = self.with_binding(scope, name)?
                    {
                        return Ok(Property(JsVal::Object(obj), name));
                    }
                    if self.envs[scope.0].bindings.contains_key(name)
                        || self.modules.alias(scope, name)
                    {
                        break;
                    }
                    let Some(next) = self.envs[scope.0].parent else {
                        break;
                    };
                    scope = next;
                }
                Ok(Identifier(scope, name))
            }
            _ => Ok(Pattern(pat)),
        }
    }
    pub(super) fn put_destination(
        &mut self,
        env: EnvId,
        left: Destination<'_>,
        value: JsVal,
        kind: Option<VarKind>,
        this: &JsVal,
    ) -> Result<(), JsVal> {
        use Destination::*;
        let strict = self.envs[env.0].strict;
        match left {
            Pattern(pattern) => self.bind_pattern(env, pattern, value, kind, this),
            Identifier(scope, name) => self.assign_resolved(scope, name, value, strict),
            Property(receiver, key) => self.write_property(&receiver, key, value, true, strict),
            Computed(receiver, index) => {
                let key = self.reference_key(&receiver, index)?;
                self.write_property(&receiver, &key, value, true, strict)
            }
            Special(access) => self.write_access(&access, value),
        }
    }
}
