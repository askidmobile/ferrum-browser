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
    pub(crate) fn visit_vars<'a>(&'a self, f_visit: &mut impl FnMut(&'a str)) {
        use JsStmt::*;
        let mut stack = vec![self];
        while let Some(stmt) = stack.pop() {
            match stmt {
                VarDecl {
                    kind: VarKind::Var,
                    decls,
                } => {
                    for (p, _) in decls {
                        p.visit_names(f_visit)
                    }
                }
                Labeled(_, st) => {
                    stack.push(st);
                }
                With(w) => {
                    stack.push(&w.1);
                }
                While(w) => {
                    stack.push(&w.body);
                }
                DoWhile(d) => {
                    stack.push(&d.body);
                }
                If(if_stmt) => {
                    if let Some(other) = &if_stmt.else_branch {
                        stack.push(other);
                    }
                    stack.push(&if_stmt.then_branch);
                }
                Block(list) => {
                    for st in list.iter().rev() {
                        stack.push(st);
                    }
                }
                For(f) => {
                    stack.push(&f.body);
                    if let Some(st) = &f.init {
                        stack.push(st);
                    }
                }
                ForInOf(f) => {
                    if f.var_kind == Some(VarKind::Var) {
                        f.pattern.visit_names(f_visit)
                    }
                    stack.push(&f.body);
                }
                Switch(sw) => {
                    for (_, stmts) in sw.cases.iter().rev() {
                        for st in stmts.iter().rev() {
                            stack.push(st);
                        }
                    }
                }
                Try(tr) => {
                    if let Some(fb) = &tr.finally_block {
                        for st in fb.iter().rev() {
                            stack.push(st);
                        }
                    }
                    if let Some(cb) = &tr.catch_block {
                        for st in cb.iter().rev() {
                            stack.push(st);
                        }
                    }
                    for st in tr.try_block.iter().rev() {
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
        JsStmt::For(_) | JsStmt::ForInOf(_) | JsStmt::While(_) | JsStmt::DoWhile(_) => true,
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
                JsStmt::ClassDecl(c) => {
                    if lexical.iter().any(|(n, _)| *n == c.name.as_str()) {
                        valid = false;
                    } else {
                        lexical.push((c.name.as_str(), false));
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
            With(w) => self.stmt(&w.1)?,
            If(if_stmt) => {
                let mut cur_then = &if_stmt.then_branch;
                let mut cur_else = if_stmt.else_branch.as_ref();
                loop {
                    self.stmt(cur_then)?;
                    let Some(st) = cur_else else {
                        break;
                    };
                    if let If(if2) = st {
                        cur_then = &if2.then_branch;
                        cur_else = if2.else_branch.as_ref();
                        continue;
                    }
                    self.stmt(st)?;
                    break;
                }
            }
            For(f) => {
                if let Some(VarDecl {
                    kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                    decls,
                }) = f.init.as_ref()
                {
                    self.head(decls.iter().map(|(p, _)| p), &f.body)?;
                }
                if let Some(name) = &f.label {
                    self.enter(name, true)?
                }
                self.loops += 1;
                self.stmt(&f.body)?;
                self.loops -= 1;
                if f.label.is_some() {
                    self.labels.pop();
                }
            }
            ForInOf(f) => {
                if matches!(
                    f.var_kind,
                    Some(VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing)
                ) {
                    self.head(std::iter::once(&f.pattern), &f.body)?;
                }
                if let Some(name) = &f.label {
                    self.enter(name, true)?
                }
                self.loops += 1;
                self.stmt(&f.body)?;
                self.loops -= 1;
                if f.label.is_some() {
                    self.labels.pop();
                }
            }
            While(w) => {
                if let Some(name) = &w.label {
                    self.enter(name, true)?
                }
                self.loops += 1;
                self.stmt(&w.body)?;
                self.loops -= 1;
                if w.label.is_some() {
                    self.labels.pop();
                }
            }
            DoWhile(d) => {
                if let Some(name) = &d.label {
                    self.enter(name, true)?
                }
                self.loops += 1;
                self.stmt(&d.body)?;
                self.loops -= 1;
                if d.label.is_some() {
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
            Switch(sw) => {
                if sw.cases.iter().filter(|(v, _)| v.is_none()).count() > 1 {
                    return Err("SyntaxError: duplicate default clause".into());
                }
                let stmts = sw.cases.iter().flat_map(|(_, list)| list);
                self.scope(stmts.clone(), true, &[], None)?;
                self.switches += 1;
                for st in stmts {
                    self.stmt(st)?
                }
                self.switches -= 1;
            }
            Try(tr) => {
                self.block(&tr.try_block, None)?;
                if let Some(stmts) = &tr.catch_block {
                    self.block(stmts, tr.catch_param.as_deref())?
                }
                if let Some(stmts) = &tr.finally_block {
                    self.block(stmts, None)?
                }
            }
            _ => {}
        }
        Ok(())
    }
}
impl Parser<'_> {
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
