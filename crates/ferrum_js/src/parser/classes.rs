//! Class bodies are strict. Private references may precede a declaration
//! and may resolve in an enclosing class (including in a direct eval).
use super::*;
use std::collections::HashMap;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Home {
    #[default]
    None,
    Method,
    Derived,
    Initializer,
}

#[derive(Default)]
pub(crate) struct EvalContext {
    pub allow_target: bool,
    pub home: Home,
    pub private: Vec<String>,
}

impl Parser<'_> {
    pub(super) fn member_name(&mut self, object: &JsExpr) -> Result<String, String> {
        let tok = self.bump();
        if tok.is_private() {
            if matches!(object, JsExpr::Super) {
                return Err("SyntaxError: expected a property identifier".into());
            }
            let name = tok.into_private_string(self.source).unwrap()?;
            self.charge_ast(name.len() + 24)?;
            self.private_refs.push(name.clone());
            Ok(name)
        } else if let Some(res) = tok.into_ident_string(self.source) {
            let name = res?;
            self.charge_ast(name.len() + 24)?;
            Ok(name)
        } else {
            Err("SyntaxError: expected a property identifier".into())
        }
    }

    pub(super) fn private_in(&mut self, min_prec: u8) -> Result<JsExpr, String> {
        // The RHS of PrivateIdentifier in ShiftExpression binds more
        // tightly than a second relational operator.
        let tok = self.bump();
        let Some(res) = tok.into_private_string(self.source) else {
            unreachable!()
        };
        let name = res?;
        self.charge_ast(name.len() + 24)?;
        if self.no_in || min_prec > 8 || !self.eat_kw(Keyword::In) {
            return Err("SyntaxError: private name outside a member or 'in' expression".into());
        }
        self.private_refs.push(name.clone());
        Ok(JsExpr::PrivateIn(Box::new((
            name,
            self.parse_binary_expr(9)?,
        ))))
    }

    pub(super) fn parse_class(
        &mut self,
        require_name: bool,
    ) -> Result<(Option<String>, JsExpr), String> {
        let outer = std::mem::replace(&mut self.strict, true);
        let class = self.parse_class_inner(require_name);
        self.strict = outer;
        class
    }

    pub(super) fn plain_keyword(&self, kw: Keyword) -> bool {
        self.is_kw(kw)
    }

    fn modifier(&self, kw: Keyword) -> bool {
        self.plain_keyword(kw)
            && !(matches!(kw, Keyword::Get | Keyword::Set) && self.peek_at(1) == &LexTok::Star)
            && !matches!(
                self.peek_at(1),
                LexTok::LParen | LexTok::Eq | LexTok::Semi | LexTok::RBrace
            )
    }
    fn class_key(&mut self) -> Result<ClassKey, String> {
        if self.eat(&LexTok::LBracket) {
            let expr = self.with_in(true, Self::parse_assign_expr)?;
            self.expect(&LexTok::RBracket)?;
            Ok(ClassKey::Computed(expr))
        } else if self.stream.current().is_private() {
            let k = self.bump().into_private_string(self.source).unwrap()?;
            self.charge_ast(k.len() + 24)?;
            if k == "#constructor" {
                return Err("SyntaxError: invalid private name".into());
            }
            Ok(ClassKey::Private(k))
        } else {
            Ok(ClassKey::Public(self.parse_prop_ident_name()?))
        }
    }

    fn initializer<T>(
        &mut self,
        block: bool,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let old = (
            self.home,
            self.in_async,
            self.in_generator,
            self.no_suspend,
            self.allow_target,
            self.allow_return,
            self.no_in,
        );
        (
            self.home,
            self.in_async,
            self.in_generator,
            self.no_suspend,
            self.allow_target,
            self.allow_return,
            self.no_in,
        ) = (Home::Initializer, block, false, true, true, false, false);
        let result = f(self);
        (
            self.home,
            self.in_async,
            self.in_generator,
            self.no_suspend,
            self.allow_target,
            self.allow_return,
            self.no_in,
        ) = old;
        result
    }

    fn parse_class_inner(
        &mut self,
        require_name: bool,
    ) -> Result<(Option<String>, JsExpr), String> {
        let class_start = self.current_start();
        self.bump();
        let name = if !self.is_kw(Keyword::Extends) && self.stream.current().is_ident_like() {
            let name = self.expect_ident()?;
            if Self::reserved_word(&name)
                || matches!(
                name.as_str(),
                "eval"
                    | "arguments"
                    | "let"
                    | "yield"
                    | "static"
                    | "implements"
                    | "interface"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
            ) || (self.in_async || self.module_goal) && name == "await"
            {
                return Err("SyntaxError: invalid class binding".into());
            }
            Some(name)
        } else if require_name {
            return Err("SyntaxError: class declaration requires a name".into());
        } else {
            None
        };
        let super_class = if self.eat_kw(Keyword::Extends) {
            Some(Box::new(self.parse_left_hand_side_expr()?))
        } else {
            None
        };
        self.expect(&LexTok::LBrace)?;
        let first_use = self.private_refs.len();
        let mut private = HashMap::<String, (bool, u8)>::new();
        let mut constructor = None;
        let mut elements = Vec::new();
        while !self.eat(&LexTok::RBrace) {
            if self.eat(&LexTok::Semi) {
                continue;
            }
            let is_static = self.modifier(Keyword::Static);
            if is_static {
                self.bump();
                if self.peek() == &LexTok::LBrace {
                    let body = self.initializer(true, Self::parse_block)?;
                    self.validate_scope(&body, &[], false)?;
                    self.push_ast(&mut elements, ClassElement::StaticBlock(body))?;
                    continue;
                }
            }
            let start = self.current_start();
            let auto = self.modifier(Keyword::Accessor) && !self.had_newline_at(1);
            if auto {
                self.bump();
            }
            let is_async =
                !auto && self.modifier(Keyword::Async) && !self.had_newline_at(1);
            if is_async {
                self.bump();
            }
            let kind = if !auto && !is_async && self.modifier(Keyword::Get) {
                self.bump();
                MethodKind::Getter
            } else if !auto && !is_async && self.modifier(Keyword::Set) {
                self.bump();
                MethodKind::Setter
            } else {
                MethodKind::Method
            };
            let is_generator = kind == MethodKind::Method && self.eat(&LexTok::Star);
            let key = self.class_key()?;
            let method = self.peek() == &LexTok::LParen;
            if method && auto {
                return Err("SyntaxError: invalid auto-accessor".into());
            }
            let mut ctor = false;
            if let ClassKey::Public(k) = &key {
                if !method && k == "constructor" || is_static && k == "prototype" {
                    return Err("SyntaxError: invalid class element name".into());
                }
                ctor = !is_static && k == "constructor";
                if ctor
                    && (constructor.is_some()
                        || is_generator
                        || is_async
                        || kind != MethodKind::Method)
                {
                    return Err("SyntaxError: invalid or duplicate constructor".into());
                }
            }
            if let ClassKey::Private(k) = &key {
                // A matched accessor pair shares one name.
                let mask = match kind {
                    MethodKind::Getter => 1,
                    MethodKind::Setter => 2,
                    MethodKind::Method => 3,
                };
                let (was_static, used) = private.entry(k.clone()).or_insert((is_static, 0));
                if *was_static != is_static || *used & mask != 0 {
                    return Err("SyntaxError: duplicate private name".into());
                }
                *used |= mask;
            }
            if !method {
                if is_generator || is_async || kind != MethodKind::Method {
                    return Err("SyntaxError: expected a method".into());
                }
                let init = if self.eat(&LexTok::Eq) {
                    Some(self.initializer(false, Self::parse_assign_expr)?)
                } else {
                    None
                };
                self.consume_semicolon_asi()?;
                self.push_ast(
                    &mut elements,
                    ClassElement::Field {
                        auto,
                        key,
                        init,
                        is_static,
                    },
                )?;
                continue;
            }
            let old = self.home;
            self.home = if ctor && super_class.is_some() {
                Home::Derived
            } else {
                Home::Method
            };
            let params_start = self.current_start();
            let params = self.parameters(is_async, is_generator, false)?;
            Self::accessor_params(kind, &params)?;
            let body = self.function_body(&params, false, is_async, is_generator, false)?;
            self.home = old;
            let fn_name = match &key {
                ClassKey::Public(k) | ClassKey::Private(k) => Some(k.clone()),
                ClassKey::Computed(_) => None,
            };
            let has_declarations = FunctionAst::compute_has_declarations(&body);
            let simple_params = FunctionAst::compute_simple_params(&params);
            let fast_num = crate::fastnum::compile(&params, &body);
            self.charge_ast(std::mem::size_of::<FunctionAst>())?;
            let func = Arc::new(FunctionAst {
                implicit: false,
                constructor: ctor.then_some(if super_class.is_some() {
                    ClassConstructor::Derived
                } else {
                    ClassConstructor::Base
                }),
                strict: true,
                source: self.function_source(start, params_start),
                name: fn_name,
                params,
                body,
                is_arrow: false,
                is_method: !ctor,
                is_async,
                is_generator,
                has_declarations,
                simple_params,
                fast_num,
                hoist_plan: std::sync::OnceLock::new(),
                coroutine_code: std::sync::OnceLock::new(),
            });
            if ctor {
                constructor = Some(func);
            } else {
                self.push_ast(
                    &mut elements,
                    ClassElement::Method {
                        key,
                        func,
                        is_static,
                        kind,
                    },
                )?;
            }
        }
        let used = self.private_refs.split_off(first_use);
        self.private_refs
            .extend(used.into_iter().filter(|n| !private.contains_key(n)));
        let mut source = self.function_source(class_start, class_start);
        if let Some(span) = &mut source {
            let ctor = constructor.as_ref().and_then(|c| c.source.as_ref());
            span.needs_arguments = ctor.is_some_and(|s| s.needs_arguments);
            span.needs_target = ctor.is_some_and(|s| s.needs_target);
        }
        if let Some(ctor) = &mut constructor {
            Arc::make_mut(ctor).source = source.clone();
        }
        Ok((
            name.clone(),
            JsExpr::Class(Box::new(ClassExpr {
                source,
                name,
                super_class,
                constructor,
                elements,
                private_names: private.into_keys().collect(),
            })),
        ))
    }
    pub(super) fn accessor_params(kind: MethodKind, params: &[ParamSpec]) -> Result<(), String> {
        if kind == MethodKind::Getter && !params.is_empty()
            || kind == MethodKind::Setter && (params.len() != 1 || params[0].is_rest)
        {
            return Err("SyntaxError: wrong number of accessor parameters".into());
        }
        Ok(())
    }
}
