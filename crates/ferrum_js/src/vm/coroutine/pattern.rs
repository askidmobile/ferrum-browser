//! Lower binding operations which can pause without walking ahead of the
//! current field. Each open inner iterator owns a cleanup frame, so a
//! return/throw into a suspended default closes from the inside out.
use super::*;

pub(super) enum Pattern {
    Init(BindingPattern, Option<VarKind>, JsExpr),
    Default(String, Option<String>, JsExpr),
    Open(JsExpr),
    Take(Option<String>),
    Rest(String),
    Close,
    Check(JsExpr),
    Key(String, JsExpr),
    Copy(String, JsExpr, Vec<JsExpr>),
}
pub(super) fn suspends_pattern(pat: &BindingPattern) -> bool {
    match pat {
        BindingPattern::Ident(_) => false,
        BindingPattern::Target(e) => suspends(e),
        BindingPattern::Array(elems, rest) => {
            elems
                .iter()
                .flatten()
                .any(|(p, d)| suspends_pattern(p) || d.as_ref().is_some_and(suspends))
                || rest.as_deref().is_some_and(suspends_pattern)
        }
        BindingPattern::Object(fields, rest) => {
            fields.iter().any(|(k, p, d)| {
                matches!(k,PropKey::Computed(e) if suspends(e))
                    || suspends_pattern(p)
                    || d.as_ref().is_some_and(suspends)
            }) || rest.as_deref().is_some_and(suspends_pattern)
        }
    }
}
impl Compiler {
    fn pattern_op(&mut self, op: Pattern) {
        self.emit(Op::Pattern(Box::new(op)));
    }
    // For a non-pattern assignment target evaluate the property reference
    // before IteratorStepValue (or GetV), even when the target suspends.
    fn reference_pattern(&mut self, p: BindingPattern) -> BindingPattern {
        match p {
            BindingPattern::Target(e) => BindingPattern::Target(Box::new(self.reference(*e).0)),
            other => other,
        }
    }
    fn field(
        &mut self,
        pat: BindingPattern,
        kind: Option<VarKind>,
        key: String,
        default: Option<JsExpr>,
    ) {
        if let Some(default) = default {
            let skip = self.emit(Op::Branch(Test::Defined, JsExpr::Ident(key.clone()), 0));
            let expr = self.expr(default);
            let name = match &pat {
                BindingPattern::Ident(name) => Some(name.clone()),
                _ => None,
            };
            self.pattern_op(Pattern::Default(key.clone(), name, expr));
            self.patch(skip);
        }
        self.pattern(pat, kind, JsExpr::Ident(key))
    }
    pub(super) fn pattern(&mut self, pat: BindingPattern, kind: Option<VarKind>, value: JsExpr) {
        if ferrum_platform::stack_is_low() {
            self.too_deep = true;
            return;
        }
        match pat {
            BindingPattern::Array(elems, rest) => {
                self.pattern_op(Pattern::Open(value));
                for slot in elems {
                    if let Some((pat, default)) = slot {
                        let pat = self.reference_pattern(pat);
                        let key = self.temp();
                        self.pattern_op(Pattern::Take(Some(key.clone())));
                        self.field(pat, kind, key, default);
                    } else {
                        self.pattern_op(Pattern::Take(None));
                    }
                }
                if let Some(p) = rest {
                    let pat = self.reference_pattern(*p);
                    let key = self.temp();
                    self.pattern_op(Pattern::Rest(key.clone()));
                    self.pattern(pat, kind, JsExpr::Ident(key))
                }
                self.pattern_op(Pattern::Close);
            }
            BindingPattern::Object(fields, rest) => {
                self.pattern_op(Pattern::Check(value.clone()));
                let mut used = Vec::new();
                for (key, pat, default) in fields {
                    let index = match key {
                        PropKey::Static(name) => JsExpr::Str(name.into()),
                        PropKey::Computed(e) => {
                            let key = self.temp();
                            let expr = self.expr(e);
                            self.pattern_op(Pattern::Key(key.clone(), expr));
                            JsExpr::Ident(key)
                        }
                    };
                    if rest.is_some() {
                        used.push(index.clone());
                    }
                    let pat = self.reference_pattern(pat);
                    let key = self.temp();
                    self.emit(Op::Store(
                        key.clone(),
                        JsExpr::Index {
                            object: Box::new(value.clone()),
                            index: Box::new(index),
                            optional: false,
                        },
                    ));
                    self.field(pat, kind, key, default);
                }
                if let Some(p) = rest {
                    let pat = self.reference_pattern(*p);
                    let k = self.temp();
                    self.pattern_op(Pattern::Copy(k.clone(), value, used));
                    self.pattern(pat, kind, JsExpr::Ident(k));
                }
            }
            other => {
                let pat = self.reference_pattern(other);
                self.pattern_op(Pattern::Init(pat, kind, value))
            }
        }
    }
}
impl Pattern {
    pub(super) fn apply(
        &self,
        rt: &mut JsRuntime,
        frames: &mut Vec<Frame>,
        root: EnvId,
        env: EnvId,
        this: &JsVal,
    ) -> Result<(), JsVal> {
        let (key, val) = match self {
            Self::Init(pat, kind, e) => {
                let val = rt.eval_expr(e, env, this)?;
                return rt.bind_pattern(env, pat, val, *kind, this);
            }
            Self::Default(key, name, e) => {
                let v = match name {
                    Some(name) => rt.named_init(e, name, env, this)?,
                    None => rt.eval_expr(e, env, this)?,
                };
                (key, v)
            }
            Self::Open(e) => {
                let val = rt.eval_expr(e, env, this)?;
                let record = iteration::Record::get(rt, &val)?;
                frames.push(Frame {
                    env,
                    handler: Handler::Pattern,
                    items: Some(Items::Sync(record)),
                    in_body: true,
                    saved: None,
                });
                return Ok(());
            }
            Self::Take(key) => {
                let Some(Items::Sync(record)) = frames.last_mut().and_then(|f| f.items.as_mut())
                else {
                    unreachable!()
                };
                let v = record.step(rt, key.is_some())?.unwrap_or(JsVal::Undefined);
                let Some(key) = key else { return Ok(()) };
                (key, v)
            }
            Self::Rest(key) => {
                let Some(Items::Sync(record)) = frames.last_mut().and_then(|f| f.items.as_mut())
                else {
                    unreachable!()
                };
                let v = record.rest(rt)?;
                (key, JsVal::Object(rt.alloc_array(v)))
            }
            Self::Close => {
                let Some(Items::Sync(mut record)) = frames.pop().and_then(|f| f.items) else {
                    unreachable!()
                };
                return record.finish(rt, Ok(()));
            }
            Self::Check(e) => {
                if rt.eval_expr(e, env, this)?.is_nullish() {
                    return Err(rt.throw_str("TypeError: cannot destructure null or undefined"));
                }
                return Ok(());
            }
            Self::Key(k, e) => {
                let v = rt.eval_expr(e, env, this)?;
                (k, symbols::key(rt.property_key(v)?.as_ref()))
            }
            Self::Copy(k, e, keys) => {
                let source = rt.eval_expr(e, env, this)?;
                let mut skip = std::collections::HashSet::new();
                for e in keys {
                    let v = rt.eval_expr(e, env, this)?;
                    skip.insert(rt.property_key(v)?.as_ref().to_owned());
                }
                let target = rt.alloc_plain_obj();
                for prop in rt.checked_keys(&source, true, true)? {
                    if !skip.contains(&prop) {
                        let v = rt.get_prop(&source, &prop)?;
                        rt.set_prop_raw(target, &prop, v);
                    }
                }
                (k, JsVal::Object(target))
            }
        };
        rt.define_var(root, key, val, VarKind::Let);
        Ok(())
    }
}
