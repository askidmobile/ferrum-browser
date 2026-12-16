//! Destructuring assignment evaluates a simple destination reference
//! before reading the source property or advancing the iterator. Property
//! conversion and the actual write still occur after the default initializer.
use super::*;

pub(super) enum Destination<'a> {
    Pattern(&'a BindingPattern),
    Property(JsVal, &'a str),
    Computed(JsVal, JsVal),
    Special(classes::Access),
    Identifier(&'a str, IdentAssign),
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
                Ok(Identifier(name, self.resolve_ident_assign(env, name, None)?))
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
            Identifier(name, target) => {
                self.write_ident_assign(env, name, target, value, strict, None)
            }
            Property(receiver, key) => self.write_property(&receiver, key, value, true, strict),
            Computed(receiver, index) => {
                let key = self.reference_key(&receiver, index, true)?;
                self.write_property(&receiver, &key, value, true, strict)
            }
            Special(access) => self.write_access(&access, value),
        }
    }
}
