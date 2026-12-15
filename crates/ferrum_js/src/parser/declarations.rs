//! Scope-level early errors. An enclosing block sees nested var names,
//! but a function starts a new variable environment and label set. Switch
//! clauses share a single lexical environment.
use super::*;

type Check = Result<(), String>;
const CONFLICT: &str = "SyntaxError: conflicting declarations";
impl BindingPattern {
    pub(crate) fn visit_names<'a>(&'a self, f: &mut impl FnMut(&'a str)) {
        match self {
            Self::Ident(n) => f(n),
            Self::Target(_) => {}
            Self::Object(fields, rest) => {
                for (_, p, _) in fields {
                    p.visit_names(f)
                }
                if let Some(p) = rest {
                    p.visit_names(f)
                }
            }
            Self::Array(elems, rest) => {
                for (p, _) in elems.iter().flatten() {
                    p.visit_names(f)
                }
                if let Some(p) = rest {
                    p.visit_names(f)
                }
            }
        }
    }
}

impl JsStmt {
    pub(crate) fn visit_vars<'a>(&'a self, f: &mut impl FnMut(&'a str)) {
        use JsStmt::*;
        let mut stack = vec![self];
        while let Some(stmt) = stack.pop() {
            match stmt {
                VarDecl {
                    kind: VarKind::Var,
                    decls,
                } => {
                    for (p, _) in decls {
                        p.visit_names(f)
                    }
                }
                Labeled(_, st)
                | With(_, st)
                | While { body: st, .. }
                | DoWhile { body: st, .. } => {
                    stack.push(st);
                }
                If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    if let Some(other) = else_branch {
                        stack.push(other);
                    }
                    stack.push(then_branch);
                }
                Block(list) => {
                    for st in list.iter().rev() {
                        stack.push(st);
                    }
                }
                For { init, body, .. } => {
                    stack.push(body);
                    if let Some(st) = init {
                        stack.push(st);
                    }
                }
                ForInOf {
                    var_kind,
                    pattern,
                    body,
                    ..
                } => {
                    if *var_kind == Some(VarKind::Var) {
                        pattern.visit_names(f)
                    }
                    stack.push(body);
                }
                Switch { cases, .. } => {
                    for (_, stmts) in cases.iter().rev() {
                        for st in stmts.iter().rev() {
                            stack.push(st);
                        }
                    }
                }
                Try {
                    try_block,
                    catch_block,
                    finally_block,
                    ..
                } => {
                    if let Some(fb) = finally_block {
                        for st in fb.iter().rev() {
                            stack.push(st);
                        }
                    }
                    if let Some(cb) = catch_block {
                        for st in cb.iter().rev() {
                            stack.push(st);
                        }
                    }
                    for st in try_block.iter().rev() {
                        stack.push(st);
                    }
                }
                _ => {}
            }
        }
    }
}
#[derive(Default)]
struct Control<'a> {
    labels: Vec<(&'a str, bool)>,
    loops: usize,
    switches: usize,
    strict: bool,
}
fn iterations(st: &JsStmt) -> bool {
    match st {
        JsStmt::For { .. }
        | JsStmt::ForInOf { .. }
        | JsStmt::While { .. }
        | JsStmt::DoWhile { .. } => true,
        JsStmt::Labeled(_, sub) => iterations(sub),
        _ => false,
    }
}
impl<'a> Control<'a> {
    fn enter(&mut self, name: &'a str, can_continue: bool) -> Check {
        if self.labels.iter().any(|(n, _)| *n == name) {
            return Err("SyntaxError: duplicate label".into());
        }
        self.labels.push((name, can_continue));
        Ok(())
    }

    fn scope(
        &self,
        stmts: impl Iterator<Item = &'a JsStmt> + Clone,
        block: bool,
        params: &[ParamSpec],
        catch: Option<&'a BindingPattern>,
    ) -> Check {
        // Most scopes declare only a handful of names. A linear Vec avoids
        // allocating a HashMap/HashSet for every block and function body.
        let mut lexical: Vec<(&'a str, bool)> = Vec::new();
        let mut valid = true;
        for stmt in stmts.clone() {
            match stmt {
                JsStmt::VarDecl {
                    kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                    decls,
                } => {
                    for (p, _) in decls {
                        p.visit_names(&mut |name| {
                            if name == "let" || lexical.iter().any(|(n, _)| *n == name) {
                                valid = false;
                            } else {
                                lexical.push((name, false));
                            }
                        })
                    }
                }
                JsStmt::ClassDecl { name, .. } => {
                    if lexical.iter().any(|(n, _)| *n == name.as_str()) {
                        valid = false;
                    } else {
                        lexical.push((name.as_str(), false));
                    }
                }
                JsStmt::FuncDecl(f) if block => {
                    if let Some(name) = &f.name {
                        let legacy = !self.strict && !f.is_generator && !f.is_async;
                        if let Some((_, old)) = lexical.iter_mut().find(|(n, _)| *n == name.as_str()) {
                            valid &= *old && legacy;
                            *old = legacy;
                        } else {
                            lexical.push((name.as_str(), legacy));
                        }
                    }
                }
                _ => {}
            }
        }
        if !valid {
            return Err(CONFLICT.into());
        }
        if !lexical.is_empty() {
            for p in params {
                p.pattern.visit_names(&mut |n| {
                    valid &= !lexical.iter().any(|(name, _)| *name == n)
                })
            }
        }
        if let Some(p) = catch {
            let mut seen: Vec<&'a str> = Vec::new();
            p.visit_names(&mut |n| {
                valid &= !seen.contains(&n) && !lexical.iter().any(|(name, _)| *name == n);
                seen.push(n);
            });
            // Annex B permits var with an identifier catch parameter.
            if !matches!(p, BindingPattern::Ident(_)) {
                lexical.extend(seen.into_iter().map(|k| (k, false)));
            }
        }
        if !lexical.is_empty() {
            for st in stmts {
                if !block
                    && let JsStmt::FuncDecl(f) = st
                    && let Some(n) = &f.name
                {
                    valid &= !lexical.iter().any(|(name, _)| *name == n.as_str());
                }
                st.visit_vars(&mut |n| valid &= !lexical.iter().any(|(name, _)| *name == n));
            }
        }
        if valid { Ok(()) } else { Err(CONFLICT.into()) }
    }
    fn head(&self, patterns: impl Iterator<Item = &'a BindingPattern>, body: &JsStmt) -> Check {
        let mut names: Vec<&'a str> = Vec::new();
        let mut valid = true;
        for p in patterns {
            p.visit_names(&mut |name| {
                if name == "let" || names.contains(&name) {
                    valid = false;
                } else {
                    names.push(name);
                }
            });
        }
        body.visit_vars(&mut |name| valid &= !names.contains(&name));
        if valid { Ok(()) } else { Err(CONFLICT.into()) }
    }
    fn block(&mut self, stmts: &'a [JsStmt], catch: Option<&'a BindingPattern>) -> Check {
        self.scope(stmts.iter(), true, &[], catch)?;
        for st in stmts {
            self.stmt(st)?
        }
        Ok(())
    }
    fn stmt(&mut self, stmt: &'a JsStmt) -> Check {
        use JsStmt::*;
        if ferrum_platform::stack_is_low() {
            return Err("SyntaxError: maximum statement depth limit".into());
        }
        match stmt {
            Block(list) => self.block(list, None)?,
            Labeled(name, body) => {
                self.enter(name, iterations(body))?;
                self.stmt(body)?;
                self.labels.pop();
            }
            With(_, body) => self.stmt(body)?,
            If {
                then_branch,
                else_branch,
                ..
            } => {
                let mut cur_then = then_branch.as_ref();
                let mut cur_else = else_branch.as_deref();
                loop {
                    self.stmt(cur_then)?;
                    let Some(st) = cur_else else {
                        break;
                    };
                    if let If {
                        then_branch: t2,
                        else_branch: e2,
                        ..
                    } = st
                    {
                        cur_then = t2.as_ref();
                        cur_else = e2.as_deref();
                        continue;
                    }
                    self.stmt(st)?;
                    break;
                }
            }
            For { label, body, .. }
            | ForInOf { label, body, .. }
            | While { label, body, .. }
            | DoWhile { label, body, .. } => {
                if let ForInOf {
                    var_kind: Some(VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing),
                    pattern,
                    ..
                } = stmt
                {
                    self.head(std::iter::once(pattern.as_ref()), body)?;
                }
                if let For {
                    init: Some(init), ..
                } = stmt
                    && let VarDecl {
                        kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                        decls,
                    } = init.as_ref()
                {
                    self.head(decls.iter().map(|(p, _)| p), body)?;
                }
                if let Some(name) = label {
                    self.enter(name, true)?
                }
                self.loops += 1;
                self.stmt(body)?;
                self.loops -= 1;
                if label.is_some() {
                    self.labels.pop();
                }
            }
            Break(label) | Continue(label) => {
                let next = matches!(stmt, Continue(_));
                let valid = match label {
                    Some(name) => self
                        .labels
                        .iter()
                        .any(|(n, can)| *n == name && (!next || *can)),
                    None => self.loops > 0 || (!next && self.switches > 0),
                };
                if !valid {
                    return Err("SyntaxError: invalid jump target".into());
                }
            }
            Switch { cases, .. } => {
                if cases.iter().filter(|(v, _)| v.is_none()).count() > 1 {
                    return Err("SyntaxError: duplicate default clause".into());
                }
                let stmts = cases.iter().flat_map(|(_, list)| list);
                self.scope(stmts.clone(), true, &[], None)?;
                self.switches += 1;
                for st in stmts {
                    self.stmt(st)?
                }
                self.switches -= 1;
            }
            Try {
                try_block,
                catch_param,
                catch_block,
                finally_block,
            } => {
                self.block(try_block, None)?;
                if let Some(stmts) = catch_block {
                    self.block(stmts, catch_param.as_deref())?
                }
                if let Some(stmts) = finally_block {
                    self.block(stmts, None)?
                }
            }
            _ => {}
        }
        Ok(())
    }
}
impl Parser {
    pub(super) fn validate_scope(
        &self,
        list: &[JsStmt],
        params: &[ParamSpec],
        module: bool,
    ) -> Check {
        let mut state = Control {
            strict: self.strict,
            ..Default::default()
        };
        state.scope(list.iter(), module, params, None)?;
        for st in list {
            state.stmt(st)?
        }
        Ok(())
    }
}
