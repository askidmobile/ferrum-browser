//! Assignment captures its destination before the right side runs. In a
//! dynamic scope, a getter or direct eval can change subsequent lookups.
use super::*;

pub(super) enum Destination<'a> {
    Pattern(&'a BindingPattern),
    Property(JsVal, &'a str),
    Computed(JsVal, JsVal),
    Special(classes::Access),
    Identifier(NameRef, &'a str),
}

// Keep the reference selected before the RHS, including imports, with objects
// and unresolved names. Only cache sites outside dynamically extended scopes.
pub(crate) struct NameRef {
    env: EnvId,
    target: IdentAssign,
    key: Option<usize>,
}

impl JsRuntime {
    /// Cached resolution for a stable OSR bytecode site: the key is the
    /// address of the site stored in the compiled `Program`, so the existing
    /// per-runtime identifier cache validates binding and property.
    pub(crate) fn osr_name_ref(
        &mut self,
        env: EnvId,
        name: &str,
        key: usize,
    ) -> Result<NameRef, JsVal> {
        Ok(NameRef {
            env,
            target: self.resolve_ident_assign(env, name, Some(key))?,
            key: Some(key),
        })
    }

    pub(crate) fn osr_assign_cached(
        &mut self,
        env: EnvId,
        name: &str,
        value: JsVal,
        strict: bool,
        key: usize,
    ) -> Result<(), JsVal> {
        self.assign_resolved_cached(env, name, value, strict, Some(key))
    }
}

impl NameRef {
    /// Write through the resolved base. Ordinary global bindings take the
    /// cached slot path; everything else keeps the generic write.
    pub(crate) fn write_fast(
        self,
        rt: &mut JsRuntime,
        name: &str,
        value: JsVal,
        strict: bool,
        key: usize,
    ) -> Result<(), JsVal> {
        let global_binding = matches!(
            &self.target,
            IdentAssign::Binding { env, .. } if *env == rt.global_env
        );
        if global_binding {
            rt.osr_assign_cached(self.env, name, value, strict, key)
        } else {
            self.write(rt, name, value, strict)
        }
    }

    pub(super) fn local(&self) -> Option<EnvId> {
        match self.target {
            IdentAssign::Binding { env, .. } => Some(env),
            _ => None,
        }
    }

    pub(crate) fn read(&self, rt: &mut JsRuntime, name: &str, strict: bool) -> Result<JsVal, JsVal> {
        match self.target {
            IdentAssign::With(id) => {
                if rt.has_property(id, name)? {
                    rt.get_prop(&JsVal::Object(id), name)
                } else if strict {
                    Err(rt.throw_str("ReferenceError: missing with binding"))
                } else {
                    Ok(JsVal::Undefined)
                }
            }
            IdentAssign::Binding { env, .. } | IdentAssign::Import(env) => {
                rt.lookup_ident(env, name)
            }
            IdentAssign::Global | IdentAssign::Unresolvable => rt.lookup_ident(rt.global_env, name),
        }
    }

    pub(crate) fn write(
        self,
        rt: &mut JsRuntime,
        name: &str,
        value: JsVal,
        strict: bool,
    ) -> Result<(), JsVal> {
        rt.write_ident_assign(self.env, name, self.target, value, strict, self.key)
    }
}

impl JsRuntime {
    pub(super) fn name_ref(
        &mut self, env: EnvId, name: &str, site: &JsExpr,
    ) -> Result<NameRef, JsVal> {
        let scope = &self.envs[env.0];
        let key = (!scope.with_active && !scope.may_eval).then_some(site as *const JsExpr as usize);
        Ok(NameRef { env, target: self.resolve_ident_assign(env, name, key)?, key })
    }

    pub(crate) fn resolve_name_ref(
        &mut self, env: EnvId, name: &str,
    ) -> Result<NameRef, JsVal> {
        Ok(NameRef { env, target: self.resolve_ident_assign(env, name, None)?, key: None })
    }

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
                JsExpr::Member(m) => {
                    Ok(Property(self.eval_expr(&m.object, env, this)?, &m.prop))
                }
                JsExpr::Index { object, index, .. } => {
                    let receiver = self.eval_expr(object, env, this)?;
                    let key = self.eval_expr(index, env, this)?;
                    Ok(Computed(receiver, key))
                }
                JsExpr::Call(_) => {
                    self.eval_expr(expr, env, this)?;
                    Err(self.throw_str("ReferenceError: invalid assignment left-hand side"))
                }
                _ => Err(self.throw_str("SyntaxError: invalid destructuring target")),
            },
            BindingPattern::Ident(name) if kind.is_none() => {
                Ok(Identifier(self.resolve_name_ref(env, name)?, name))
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
            Identifier(binding, name) => binding.write(self, name, value, strict),
            Property(receiver, key) => self.write_property(&receiver, key, value, true, strict),
            Computed(receiver, index) => {
                let key = self.reference_key(&receiver, index, true)?;
                self.write_property(&receiver, &key, value, true, strict)
            }
            Special(access) => self.write_access(&access, value),
        }
    }
}
