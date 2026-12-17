//! Static semantics shared by assignment, for-in/of, and update expressions.
use super::*;

impl Parser {
    pub(super) fn finish_cover(&self) -> Result<(), String> {
        if !self.private_refs.is_empty(){return Err("SyntaxError: undeclared private name".into())}
        if self.cover_inits == 0 {
            Ok(())
        } else {
            Err("SyntaxError: invalid shorthand initializer or duplicate __proto__ in object literal".into())
        }
    }

    // Parameter initializers have their own Yield/Await restrictions.
    // Nested function bodies are parsed with their own context.
    pub(super) fn parameters(
        &mut self,
        is_async: bool,
        is_generator: bool,
        arrow: bool,
    ) -> Result<Vec<ParamSpec>, String> {
        let context = (self.in_async, self.in_generator, self.no_suspend);
        (self.in_async, self.in_generator, self.no_suspend) = (is_async, is_generator, true);
        let outer = self.allow_target;
        self.allow_target |= !arrow;
        let result = self.parse_params();
        self.allow_target = outer;
        (self.in_async, self.in_generator, self.no_suspend) = context;
        result
    }

    pub(super) fn interpolation(&mut self, source: &str) -> Result<JsExpr, String> {
        let mut p = Parser {
            source: Arc::from(source),
            tokens: tokenize_expr(source)?,
            pos: 0,
            depth: self.depth,
            in_async: self.in_async,
            in_generator: self.in_generator,
            no_suspend: self.no_suspend,
            strict: self.strict,
            module_goal: self.module_goal,
            cover_inits: 0,
            allow_target: self.allow_target,
            home:self.home, private_refs:Vec::new(),allow_return:false,
            speculative:0,
            nodes: self.nodes,
            no_in: false,
        };
        let expr = p.parse_expr()?;
        p.expect(&JsTok::Eof)?;
        self.nodes = p.nodes;
        self.private_refs.append(&mut p.private_refs);
        p.finish_cover()?;
        Ok(expr)
    }

    pub(super) fn let_before_block(&self) -> bool {
        if self.strict
            || self.peek_at(1) != &JsTok::LBrace
            || !self.tokens[self.pos + 1].had_newline_before
        {
            return false;
        }
        let mut depth = 0;
        for (i, t) in self.tokens[self.pos + 1..].iter().enumerate() {
            match t.tok {
                JsTok::LBrace => depth += 1,
                JsTok::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        return self.peek_at(i + 2) != &JsTok::Eq;
                    }
                }
                _ => {}
            }
        }
        false
    }
    pub(super) fn use_strict(&self, mut pos: usize) -> bool {
        while let Some(t) = self.tokens.get(pos) {
            if !matches!(t.tok, JsTok::Str(_)) {
                break;
            }
            let Some(next) = self.tokens.get(pos + 1) else {
                break;
            };
            if !matches!(next.tok, JsTok::Semi | JsTok::RBrace | JsTok::Eof)
                && (!next.had_newline_before
                    || matches!(
                        next.tok,
                        JsTok::LParen
                            | JsTok::LBracket
                            | JsTok::Dot
                            | JsTok::QuestionDot
                            | JsTok::Plus
                            | JsTok::Minus
                            | JsTok::Slash
                            | JsTok::Star
                            | JsTok::Template(_)
                    ))
            {
                break;
            }
            if matches!(
                &self.source[t.start as usize..t.end as usize],
                "\"use strict\"" | "'use strict'"
            ) {
                return true;
            }
            pos += 1 + usize::from(next.tok == JsTok::Semi);
        }
        false
    }
    pub(super) fn function_body(
        &mut self,
        params: &[ParamSpec],
        simple_duplicates: bool,
        is_async: bool,
        is_generator: bool,
        arrow: bool,
    ) -> Result<Vec<JsStmt>, String> {
        let outer = self.strict;
        let directive = self.use_strict(self.pos + 1);
        let simple = params.iter().all(|p| {
            !p.is_rest && p.default.is_none() && matches!(p.pattern, BindingPattern::Ident(_))
        });
        if directive && !simple {
            return Err("SyntaxError: strict mode directive with non-simple parameters".into());
        }
        self.strict |= directive;
        let target = self.allow_target;
        self.allow_target |= !arrow;
        let old_async = std::mem::replace(&mut self.in_async, is_async);
        let old_generator = std::mem::replace(&mut self.in_generator, is_generator);
        let old_forbidden = std::mem::replace(&mut self.no_suspend, false);
        let allow_return=std::mem::replace(&mut self.allow_return,true);
        let body = self
            .validate_params(params, simple_duplicates && simple)
            .and_then(|()| self.parse_block())
            .and_then(|stmts| {
                self.validate_scope(&stmts,params,false)?;
                Ok(stmts)
            });
        self.allow_return=allow_return;
        self.no_suspend = old_forbidden;
        self.strict = outer;
        self.allow_target = target;
        self.in_async = old_async;
        self.in_generator = old_generator;
        body
    }
    pub(super) fn validate_params(
        &self,
        params: &[ParamSpec],
        allow_repeats: bool,
    ) -> Result<(), String> {
        if (!self.strict && !self.in_async && !self.in_generator && allow_repeats)
            || params.is_empty()
        {
            return Ok(());
        }
        let mut seen = std::collections::HashSet::with_capacity(params.len());
        for p in params {
            self.check_names(&p.pattern, &mut seen)?;
        }
        Ok(())
    }
    fn check_names<'a>(
        &self,
        p: &'a BindingPattern,
        seen: &mut std::collections::HashSet<&'a str>,
    ) -> Result<(), String> {
        match p {
            BindingPattern::Ident(n) => {
                if self.bad_name(n) {
                    return Err("SyntaxError: restricted strict parameter".into());
                }
                if !seen.insert(n) {
                    return Err("SyntaxError: duplicate parameter name".into());
                }
            }
            BindingPattern::Object(props, rest) => {
                for (_, p, _) in props {
                    self.check_names(p, seen)?;
                }
                if let Some(r) = rest {
                    self.check_names(r, seen)?;
                }
            }
            BindingPattern::Array(elems, rest) => {
                for (p, _) in elems.iter().flatten() {
                    self.check_names(p, seen)?;
                }
                if let Some(r) = rest {
                    self.check_names(r, seen)?;
                }
            }
            BindingPattern::Target(_) => return Err("SyntaxError: invalid binding".into()),
        }
        Ok(())
    }
    pub(super) fn bad_name(&self, n: &str) -> bool {
        self.strict
            && matches!(
                n,
                "yield"
                    | "eval"
                    | "arguments"
                    | "implements"
                    | "interface"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
                    | "let"
            )
            || (self.module_goal || self.in_async) && n == "await"
            || self.in_generator && n == "yield"
            || Self::reserved_word(n)
    }
    fn check_pattern(&self, p: &BindingPattern) -> Result<(), String> {
        match p {
            BindingPattern::Ident(name) if self.bad_name(name) => {
                return Err("SyntaxError: restricted assignment".into());
            }
            BindingPattern::Target(expr) => self.check_target(expr)?,
            BindingPattern::Object(fields, rest) => {
                for (_, p, _) in fields {
                    self.check_pattern(p)?;
                }
                if let Some(r) = rest {
                    self.check_pattern(r)?;
                }
            }
            BindingPattern::Array(items, rest) => {
                for (p, _) in items.iter().flatten() {
                    self.check_pattern(p)?;
                }
                if let Some(r) = rest {
                    self.check_pattern(r)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn assignment_pattern(
        &self,
        expr: &JsExpr,
        start: usize,
    ) -> Result<BindingPattern, String> {
        if self.tokens[start].tok == JsTok::LParen
            && matches!(expr, JsExpr::Object(_) | JsExpr::Array(_))
        {
            return Err("SyntaxError: parenthesized destructuring pattern".into());
        }
        let pat = pattern(expr).ok_or("SyntaxError: invalid assignment pattern")?;
        if matches!(
            pat,
            BindingPattern::Array(_, Some(_)) | BindingPattern::Object(_, Some(_))
        ) && self.pos >= 2
            && self.tokens[self.pos - 2].tok == JsTok::Comma
        {
            return Err("SyntaxError: rest must be last".into());
        }
        self.check_pattern(&pat)?;
        Ok(pat)
    }

    pub(super) fn check_target(&self, expr: &JsExpr) -> Result<(), String> {
        match expr {
            JsExpr::Ident(n) if !self.bad_name(n) => Ok(()),
            JsExpr::Member {
                object,
                prop,
                optional: false,
                ..
            } if !matches!(&**object,JsExpr::Ident(n) if n=="import" && prop=="meta") => Ok(()),
            JsExpr::Index {
                optional: false, ..
            } => Ok(()),
            // Annex B permits a call to be evaluated for its side effects,
            // then fail with ReferenceError, only in non-strict scripts.
            JsExpr::Call {
                callee,
                optional: false,
                ..
            } if !self.strict
                && !matches!(&**callee,JsExpr::Ident(n) if n=="import")
                && !matches!(&**callee,JsExpr::Member{object,..} if matches!(&**object,JsExpr::Ident(n) if n=="import")) =>
            {
                Ok(())
            }
            _ => Err("SyntaxError: invalid assignment target".into()),
        }
    }
    pub(super) fn delete_expression(&self, expr: JsExpr) -> Result<JsExpr, String> {
        let mut end = &expr;
        while let JsExpr::OptionalChain(target) = end {
            end = target
        }
        if matches!(end,JsExpr::Member{prop,..} if prop.starts_with('#')) {
            return Err("SyntaxError: cannot delete a private field".into());
        }
        if self.strict && matches!(end, JsExpr::Ident(_)) {
            return Err("SyntaxError: cannot delete an unqualified name in strict mode".into());
        }
        Ok(JsExpr::Delete(Box::new(expr)))
    }
    pub(super) fn import_expression(&mut self) -> Result<JsExpr, String> {
        let token = &self.tokens[self.pos];
        if &self.source[token.start as usize..token.end as usize] != "import" {
            return Err("SyntaxError: escaped import keyword".into());
        }
        self.bump();
        let mut import = JsExpr::Ident("import".into());
        if self.eat(&JsTok::Dot) {
            let name = self.expect_ident()?;
            let token = &self.tokens[self.pos - 1];
            if self.source[token.start as usize..token.end as usize] != name {
                return Err("SyntaxError: invalid import phase".into());
            }
            let meta = name == "meta" && self.module_goal;
            if !meta && !matches!(name.as_str(), "source" | "defer") {
                return Err("SyntaxError: expected import() or module import.meta".into());
            }
            import = JsExpr::Member {
                object: Box::new(import),
                prop: name,
                optional: false,
                ic: MemberIc::new(),
            };
            if meta {
                return Ok(import);
            }
        }
        self.expect(&JsTok::LParen)?;
        let specifier = self.with_in(true, Self::parse_assign_expr)?;
        let mut args = vec![ArrayElem::Single(specifier)];
        if self.eat(&JsTok::Comma) && self.peek() != &JsTok::RParen {
            args.push(ArrayElem::Single(self.with_in(true, Self::parse_assign_expr)?));
            self.eat(&JsTok::Comma);
        }
        self.expect(&JsTok::RParen)?;
        Ok(JsExpr::Call {
            callee: Box::new(import),
            args,
            optional: false,
        })
    }
}
fn simple(expr: &JsExpr) -> Option<BindingPattern> {
    match expr {
        JsExpr::Ident(name) => Some(BindingPattern::Ident(name.clone())),
        JsExpr::Member {
            optional: false, ..
        }
        | JsExpr::Index {
            optional: false, ..
        } => Some(BindingPattern::Target(Box::new(expr.clone()))),
        _ => None,
    }
}
fn element(expr: &JsExpr) -> Option<(BindingPattern, Option<JsExpr>)> {
    match expr {
        JsExpr::Assign {
            op: JsAssignOp::Assign,
            infer_name: _,
            target,
            value,
        } => Some((pattern(target)?, Some((**value).clone()))),
        JsExpr::DestructureAssign { pattern, value } => {
            Some(((**pattern).clone(), Some((**value).clone())))
        }
        _ => Some((pattern(expr)?, None)),
    }
}
fn pattern(expr: &JsExpr) -> Option<BindingPattern> {
    match expr {
        JsExpr::Array(items) => {
            let mut elems = Vec::new();
            let mut rest = None;
            for (i, item) in items.iter().enumerate() {
                match item {
                    ArrayElem::Hole => elems.push(None),
                    ArrayElem::Single(v) => elems.push(Some(element(v)?)),
                    ArrayElem::Spread(v) if i + 1 == items.len() => {
                        rest = Some(Box::new(pattern(v)?))
                    }
                    _ => return None,
                }
            }
            Some(BindingPattern::Array(elems, rest))
        }
        JsExpr::Object(props) => {
            let mut fields = Vec::new();
            let mut rest = None;
            for (i, p) in props.iter().enumerate() {
                match p {
                    PropDef::Spread(v) if i + 1 == props.len() => rest = Some(Box::new(simple(v)?)),
                    PropDef::KeyVal {
                        key,
                        val,
                        kind: MethodKind::Method,
                    } => {
                        let (p, d) = element(val)?;
                        fields.push((key.clone(), p, d));
                    }
                    PropDef::Prototype(v) => {
                        let (p, d) = element(v)?;
                        fields.push((PropKey::Static("__proto__".into()), p, d));
                    }
                    _ => return None,
                }
            }
            Some(BindingPattern::Object(fields, rest))
        }
        _ => simple(expr),
    }
}
