//! Lexical operations shared by ordinary scripts and suspended functions.
use super::*;
use std::sync::Arc;

const WITH: &str = "\0with";

/// A statement-list lexical scope used while checking Annex B.3.3 eligibility.
/// Names are stored with multiplicity so duplicate block functions conflict.
fn lexical_names(list: &[JsStmt], include_functions: bool) -> Vec<JsString> {
    let mut names = Vec::new();
    for stmt in list {
        match stmt {
            JsStmt::VarDecl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                decls,
            } => {
                for (pat, _) in decls {
                    pat.visit_names(&mut |n| names.push(JsString::from(n)));
                }
            }
            JsStmt::ClassDecl(c) => {
                if !c.name.is_empty() {
                    names.push(JsString::from(c.name.as_str()));
                }
            }
            JsStmt::FuncDecl(ast) if include_functions => {
                if let Some(name) = &ast.name {
                    names.push(JsString::from(name.as_str()));
                }
            }
            _ => {}
        }
    }
    names
}

enum AnnexTask<'a> {
    Stmt(&'a JsStmt, bool),
    EnterScope(Vec<JsString>),
    ExitScope,
}

fn schedule_list<'a>(
    stack: &mut Vec<AnnexTask<'a>>,
    list: &'a [JsStmt],
    extra: Option<Vec<JsString>>,
) {
    let scope = lexical_names(list, true);
    if extra.is_some() {
        stack.push(AnnexTask::ExitScope);
    }
    stack.push(AnnexTask::ExitScope);
    for stmt in list.iter().rev() {
        stack.push(AnnexTask::Stmt(stmt, true));
    }
    stack.push(AnnexTask::EnterScope(scope));
    if let Some(extra) = extra {
        stack.push(AnnexTask::EnterScope(extra));
    }
}

/// Finds FunctionDeclarations directly contained in a Block, CaseClause or
/// DefaultClause and decides whether replacing each with `var F;` would add
/// an early error to the body. Optionally excludes function parameters.
fn scan_annex_b(
    body: &[JsStmt],
    strict: bool,
    function: Option<&FunctionAst>,
) -> Vec<(Arc<FunctionAst>, bool)> {
    let mut result = Vec::new();
    if strict {
        return result;
    }
    let mut skip_names: Vec<String> = Vec::new();
    if let Some(ast) = function {
        for param in &ast.params {
            param.pattern.visit_names(&mut |n| skip_names.push(n.to_owned()));
        }
        if !ast.is_arrow {
            skip_names.push(String::from("arguments"));
        }
    }
    let mut scopes: Vec<Vec<JsString>> = Vec::new();
    let mut stack: Vec<AnnexTask> = Vec::new();
    scopes.push(lexical_names(body, false));
    for stmt in body.iter().rev() {
        stack.push(AnnexTask::Stmt(stmt, false));
    }
    while let Some(task) = stack.pop() {
        match task {
            AnnexTask::EnterScope(scope) => scopes.push(scope),
            AnnexTask::ExitScope => {
                scopes.pop();
            }
            AnnexTask::Stmt(stmt, candidate) => match stmt {
                JsStmt::FuncDecl(ast) if candidate => {
                    let Some(name) = &ast.name else { continue };
                    let skip = skip_names.iter().any(|n| n == name);
                    let mut conflict = false;
                    if let Some((last, rest)) = scopes.split_last() {
                        let same = last
                            .iter()
                            .filter(|n| n.as_ref() == name.as_str())
                            .count();
                        conflict = same > 1
                            || rest
                                .iter()
                                .any(|scope| scope.iter().any(|n| n.as_ref() == name.as_str()));
                    }
                    let eligible = !ast.is_generator
                        && !ast.is_async
                        && !skip
                        && !conflict;
                    result.push((Arc::clone(ast), eligible));
                }
                JsStmt::Block(list) => schedule_list(&mut stack, list, None),
                JsStmt::If(if_stmt) => {
                    if let Some(eb) = &if_stmt.else_branch {
                        stack.push(AnnexTask::Stmt(eb, false));
                    }
                    stack.push(AnnexTask::Stmt(&if_stmt.then_branch, false));
                }
                JsStmt::While(w) => {
                    stack.push(AnnexTask::Stmt(&w.body, false));
                }
                JsStmt::DoWhile(d) => {
                    stack.push(AnnexTask::Stmt(&d.body, false));
                }
                JsStmt::For(f) => {
                    let mut scope = Vec::new();
                    if let Some(JsStmt::VarDecl { kind, decls }) = &f.init
                        && *kind != VarKind::Var
                    {
                        for (pat, _) in decls {
                            pat.visit_names(&mut |n| scope.push(JsString::from(n)));
                        }
                    }
                    if scope.is_empty() {
                        stack.push(AnnexTask::Stmt(&f.body, false));
                    } else {
                        stack.push(AnnexTask::ExitScope);
                        stack.push(AnnexTask::Stmt(&f.body, false));
                        stack.push(AnnexTask::EnterScope(scope));
                    }
                }
                JsStmt::ForInOf(f) => {
                    let mut scope = Vec::new();
                    if matches!(
                        f.var_kind,
                        Some(VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing)
                    ) {
                        f.pattern.visit_names(&mut |n| scope.push(JsString::from(n)));
                    }
                    if scope.is_empty() {
                        stack.push(AnnexTask::Stmt(&f.body, false));
                    } else {
                        stack.push(AnnexTask::ExitScope);
                        stack.push(AnnexTask::Stmt(&f.body, false));
                        stack.push(AnnexTask::EnterScope(scope));
                    }
                }
                JsStmt::Switch(sw) => {
                    let mut scope = Vec::new();
                    for (_, list) in &sw.cases {
                        for stmt in list {
                            match stmt {
                                JsStmt::VarDecl {
                                    kind:
                                        VarKind::Let
                                        | VarKind::Const
                                        | VarKind::Using
                                        | VarKind::AwaitUsing,
                                    decls,
                                } => {
                                    for (pat, _) in decls {
                                        pat.visit_names(&mut |n| scope.push(JsString::from(n)));
                                    }
                                }
                                JsStmt::ClassDecl(c) => {
                                    if !c.name.is_empty() {
                                        scope.push(JsString::from(c.name.as_str()));
                                    }
                                }
                                JsStmt::FuncDecl(ast) => {
                                    if let Some(name) = &ast.name {
                                        scope.push(JsString::from(name.as_str()));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    stack.push(AnnexTask::ExitScope);
                    for (_, list) in sw.cases.iter().rev() {
                        for stmt in list.iter().rev() {
                            stack.push(AnnexTask::Stmt(stmt, true));
                        }
                    }
                    stack.push(AnnexTask::EnterScope(scope));
                }
                JsStmt::Try(tr) => {
                    if let Some(fb) = &tr.finally_block {
                        schedule_list(&mut stack, fb, None);
                    }
                    if let Some(cb) = &tr.catch_block {
                        let extra = tr.catch_param.as_deref().and_then(|pat| {
                            if matches!(pat, BindingPattern::Ident(_)) {
                                None
                            } else {
                                let mut names = Vec::new();
                                pat.visit_names(&mut |n| names.push(JsString::from(n)));
                                Some(names)
                            }
                        });
                        schedule_list(&mut stack, cb, extra);
                    }
                    schedule_list(&mut stack, &tr.try_block, None);
                }
                JsStmt::Labeled(_, inner) => {
                    stack.push(AnnexTask::Stmt(inner, false));
                }
                JsStmt::With(w) => {
                    stack.push(AnnexTask::Stmt(&w.1, false));
                }
                _ => {}
            },
        }
    }
    result
}

impl JsRuntime {
    fn uninitialized(&mut self, env: EnvId, name: &str) {
        self.envs[env.0].bindings.insert(
            JsString::from(name),
            EnvEntry {
                val: JsVal::Undefined,
                is_const: false,
                readonly_silent: false,
                uninitialized: true,
                lexical: true,
                deletable: false,
            },
        );
    }
    pub(super) fn predeclare(&mut self, pat: &BindingPattern, env: EnvId) {
        pat.visit_names(&mut |name| self.uninitialized(env, name))
    }
    /// Check all top-level collisions before installing any binding. A new
    /// classic script in this realm shares both halves of the global environment.
    pub(super) fn check_global_declarations(&mut self, stmts:&[JsStmt])->Result<(),JsVal>{
        let env=&self.envs[self.global_env.0];
        let global=&self.heap[self.global_obj.0];
        let mut conflict=false;
        let mut forbidden=false;
        for st in stmts {
            let mut check=|name:&str,lexical:bool,function:bool|{
                let property=global.props.get(name);
                conflict |= env.bindings.get(name).is_some_and(|entry|entry.lexical);
                if lexical {
                    conflict |= property.is_some_and(|p|!p.configurable);
                } else {
                    forbidden |= match property {
                        Some(p)=>function && !p.configurable && (p.accessor||!p.writable||!p.enumerable),
                        None=>!global.extensible,
                    };
                }
            };
            match st {
                JsStmt::VarDecl{kind,decls} if *kind!=VarKind::Var=>{
                    for (p,_) in decls {p.visit_names(&mut |n|check(n,true,false))}
                }
                JsStmt::ClassDecl(c)=>check(&c.name,true,false),
                JsStmt::FuncDecl(f)=>if let Some(n)=&f.name{check(n,false,true)},
                _=>st.visit_vars(&mut |n|check(n,false,false)),
            }
        }
        if conflict{return Err(self.throw_str("SyntaxError: conflicting global declaration"))}
        if forbidden{return Err(self.throw_str("TypeError: global property cannot be declared"))}
        Ok(())
    }
    pub(super) fn lexical_declarations(&mut self, list: &[JsStmt], env: EnvId) {
        for stmt in list {
            match stmt {
                JsStmt::VarDecl {
                    kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                    decls,
                } => {
                    for (pat, _) in decls {
                        self.predeclare(pat, env)
                    }
                }
                JsStmt::ClassDecl(c) => self.uninitialized(env, &c.name),
                _ => {}
            }
        }
    }
    pub(super) fn block_declarations(&mut self, list: &[JsStmt], env: EnvId) {
        self.lexical_declarations(list, env);
        for stmt in list {
            if let JsStmt::FuncDecl(ast) = stmt {
                self.block_function(ast, env);
            }
        }
    }
    pub(super) fn block_function(&mut self, ast: &std::sync::Arc<FunctionAst>, env: EnvId) {
        if let Some(name) = &ast.name {
            let function = self.instantiate_user_fn(ast.clone(), env, None, None);
            self.define_var(env, name, function, VarKind::Let);
        }
    }

    /// Records Annex B.3.3 eligibility for every block-level function in a
    /// body and returns the scanned declarations.
    pub(super) fn mark_annex_b_functions(
        &mut self,
        body: &[JsStmt],
        strict: bool,
        function: Option<&FunctionAst>,
    ) -> Vec<(Arc<FunctionAst>, bool)> {
        let found = scan_annex_b(body, strict, function);
        if !found.is_empty() {
            if self.annex_b_functions.len() > 4096 {
                self.annex_b_functions
                    .retain(|_, (weak, _)| weak.strong_count() > 0);
            }
            for (ast, eligible) in &found {
                let ptr = Arc::as_ptr(ast) as usize;
                self.annex_b_functions
                    .insert(ptr, (Arc::downgrade(ast), *eligible));
            }
        }
        found
    }

    pub(super) fn annex_b_is_eligible(&self, ast: &Arc<FunctionAst>) -> bool {
        let ptr = Arc::as_ptr(ast) as usize;
        self.annex_b_functions.get(&ptr).is_some_and(|(weak, ok)| {
            *ok && weak
                .upgrade()
                .is_some_and(|live| Arc::as_ptr(&live) as usize == ptr)
        })
    }

    /// Declares the var-scoped binding for an Annex B block function while a
    /// script or function body is being instantiated.
    pub(super) fn hoist_annex_b_binding(&mut self, env: EnvId, name: &str) {
        if env == self.global_env {
            if self.envs[self.global_env.0]
                .bindings
                .get(name)
                .is_some_and(|b| b.lexical)
            {
                return;
            }
            if self.own_slot(self.global_obj, name).is_some() {
                return;
            }
            if self.can_declare_global_var(name) {
                let _ = self.create_global_var_binding(name, false);
            }
        } else {
            let bindings = &mut self.envs[env.0].bindings;
            if !bindings.contains_key(name) {
                bindings.insert(
                    JsString::from(name),
                    EnvEntry {
                        val: JsVal::Undefined,
                        is_const: false,
                        readonly_silent: false,
                        uninitialized: false,
                        lexical: false,
                        deletable: false,
                    },
                );
            }
        }
    }

    pub(super) fn publish_block_function(&mut self, ast: &std::sync::Arc<FunctionAst>, env: EnvId) {
        // The web legacy binding is assigned at execution of the declaration.
        // The lexical function itself is created on entry to the block.
        if self.envs[env.0].strict
            || self.envs[env.0].is_function_scope
            || ast.is_generator
            || ast.is_async
        {
            return;
        }
        if !self.annex_b_is_eligible(ast) {
            return;
        }
        let Some(name) = &ast.name else { return };
        let mut owner = env;
        while !self.envs[owner.0].is_function_scope {
            let Some(parent) = self.envs[owner.0].parent else {
                return;
            };
            owner = parent;
        }
        let value = self.envs[env.0]
            .bindings
            .get(name.as_str())
            .map(|b| b.val.clone())
            .unwrap_or_else(|| self.instantiate_user_fn(ast.clone(), env, None, None));
        if owner == self.global_env {
            if self.envs[self.global_env.0]
                .bindings
                .get(name.as_str())
                .is_some_and(|b| b.lexical)
            {
                return;
            }
            let _ = self.write_property(
                &JsVal::Object(self.global_obj),
                name,
                value,
                true,
                false,
            );
            return;
        }
        if let Some(entry) = self.envs[owner.0].bindings.get_mut(name.as_str()) {
            if entry.lexical || entry.is_const || entry.uninitialized {
                return;
            }
            entry.val = value;
        } else {
            self.envs[owner.0].bindings.insert(
                JsString::from(name.as_str()),
                EnvEntry {
                    val: value,
                    is_const: false,
                    readonly_silent: false,
                    uninitialized: false,
                    lexical: false,
                    deletable: false,
                },
            );
        }
    }

    fn can_declare_global_var(&self, name: &str) -> bool {
        self.own_slot(self.global_obj, name).is_some()
            || self.heap[self.global_obj.0].extensible
    }

    fn can_declare_global_function(&self, name: &str) -> bool {
        match self.own_slot(self.global_obj, name) {
            None => self.heap[self.global_obj.0].extensible,
            Some(slot) => {
                slot.configurable || (!slot.accessor && slot.writable && slot.enumerable)
            }
        }
    }

    fn create_global_var_binding(&mut self, name: &str, deletable: bool) -> Result<(), JsVal> {
        if self.own_slot(self.global_obj, name).is_some() {
            return Ok(());
        }
        let desc = super::descriptor::Descriptor {
            value: Some(JsVal::Undefined),
            writable: Some(true),
            enumerable: Some(true),
            configurable: Some(deletable),
            ..Default::default()
        };
        if self.checked_define(self.global_obj, name, &desc)? {
            Ok(())
        } else {
            Err(self.throw_str("TypeError: global property cannot be declared"))
        }
    }

    pub(super) fn create_global_function_binding(
        &mut self,
        name: &str,
        value: JsVal,
        deletable: bool,
    ) -> Result<(), JsVal> {
        let existing = self.own_slot(self.global_obj, name);
        let desc = match existing {
            Some(ref slot) if !slot.configurable => super::descriptor::Descriptor {
                value: Some(value),
                ..Default::default()
            },
            _ => super::descriptor::Descriptor {
                value: Some(value),
                writable: Some(true),
                enumerable: Some(true),
                configurable: Some(deletable),
                ..Default::default()
            },
        };
        if self.checked_define(self.global_obj, name, &desc)? {
            Ok(())
        } else {
            Err(self.throw_str(format!(
                "TypeError: global function '{name}' cannot be defined"
            )))
        }
    }

    fn set_local_binding_value(
        &mut self,
        env: EnvId,
        name: &str,
        value: JsVal,
        create_deletable: bool,
    ) -> Result<(), JsVal> {
        if self.envs[env.0]
            .bindings
            .get(name)
            .is_some_and(|entry| entry.is_const)
        {
            return Err(self.throw_str(format!("TypeError: Assignment to constant '{name}'")));
        }
        if let Some(entry) = self.envs[env.0].bindings.get_mut(name) {
            entry.val = value;
            entry.uninitialized = false;
            return Ok(());
        }
        self.envs[env.0].bindings.insert(
            JsString::from(name),
            EnvEntry {
                val: value,
                is_const: false,
                readonly_silent: false,
                uninitialized: false,
                lexical: false,
                deletable: create_deletable,
            },
        );
        Ok(())
    }

    pub(super) fn with_env(&mut self, parent: EnvId, value: JsVal) -> Result<EnvId, JsVal> {
        if value.is_nullish() {
            return Err(self.throw_str("TypeError: invalid with object"));
        }
        let object = primitives::object(self, JsVal::Undefined, &[value])?;
        let env = self.alloc_env(Some(parent), false);
        self.envs[env.0].with_object = true;
        self.envs[env.0].with_active = true;
        self.define_var(env, WITH, object, VarKind::Const);
        Ok(env)
    }
    pub(super) fn with_binding(&mut self, env: EnvId, name: &str) -> Result<Option<ObjId>, JsVal> {
        if name.starts_with('\0') {
            return Ok(None);
        }
        let JsVal::Object(id) = self.envs[env.0].bindings[WITH].val else {
            return Ok(None);
        };
        if !self.has_property(id, name)? {
            return Ok(None);
        }
        let hidden = self.get_prop(&JsVal::Object(id), "@@unscopables")?;
        if matches!(hidden, JsVal::Object(_)) && self.get_prop(&hidden, name)?.to_bool() {
            return Ok(None);
        }
        Ok(Some(id))
    }

    pub(super) fn delete_identifier(&mut self, env: EnvId, name: &str) -> Result<JsVal, JsVal> {
        let mut current = Some(env);
        while let Some(id) = current {
            if self.envs[id.0].with_object
                && let Some(obj) = self.with_binding(id, name)?
            {
                return self.delete_reference(env, obj, name);
            }
            if let Some(entry) = self.envs[id.0].bindings.get(name) {
                // Built-ins and sloppy implicit globals are object properties.
                // A global lexical declaration remains a separate binding.
                if id == self.global_env && !entry.lexical {
                    return self.delete_reference(env, self.global_obj, name);
                }
                if entry.deletable {
                    self.envs[id.0].bindings.remove(name);
                    return Ok(JsVal::Bool(true));
                }
                return Ok(JsVal::Bool(false));
            }
            if self.modules.alias(id, name) {
                return Ok(JsVal::Bool(false));
            }
            current = self.envs[id.0].parent;
        }
        self.delete_reference(env, self.global_obj, name)
    }
    pub(super) fn delete_reference(
        &mut self,
        env: EnvId,
        id: ObjId,
        key: &str,
    ) -> Result<JsVal, JsVal> {
        let deleted = self.checked_delete(id, key)?;
        if !deleted && self.envs[env.0].strict {
            return Err(self.throw_str("TypeError: property cannot be deleted"));
        }
        Ok(JsVal::Bool(deleted))
    }

    fn eval_declarations(&mut self, parent: EnvId, body: &[JsStmt]) -> Result<(), JsVal> {
        // A sloppy direct eval may add var bindings, but may not hoist one
        // across a lexical binding or a parameter still being initialized.
        let mut current = Some(parent);
        while let Some(id) = current {
            let env = &self.envs[id.0];
            if !env.with_object && !env.catch_parameter {
                let mut conflict = false;
                let mut visit = |name: &str| {
                    if let Some(entry) = env.bindings.get(name) {
                        conflict |= env.parameters || entry.lexical || !env.is_function_scope;
                    }
                };
                for st in body {
                    if let JsStmt::FuncDecl(f) = st
                        && let Some(name) = &f.name
                    {
                        visit(name);
                    }
                    st.visit_vars(&mut visit);
                }
                if conflict {
                    return Err(self.throw_str(
                        "SyntaxError: eval declaration conflicts with a lexical binding",
                    ));
                }
            }
            if env.is_function_scope {
                break;
            }
            current = env.parent;
        }
        Ok(())
    }

    fn eval_instantiate(
        &mut self,
        body: &[JsStmt],
        eval_env: EnvId,
        var_env: EnvId,
        strict: bool,
        annex: &[(Arc<FunctionAst>, bool)],
    ) -> Result<(), JsVal> {
        self.lexical_declarations(body, eval_env);

        // Top-level function declarations, last declaration winning.
        let mut functions: Vec<(Arc<FunctionAst>, JsString)> = Vec::new();
        let mut function_names: Vec<JsString> = Vec::new();
        let mut seen_funcs = std::collections::HashSet::new();
        for stmt in body.iter().rev() {
            if let JsStmt::FuncDecl(ast) = stmt
                && let Some(name) = &ast.name
                && seen_funcs.insert(name.clone())
            {
                function_names.push(JsString::from(name.as_str()));
                functions.push((Arc::clone(ast), JsString::from(name.as_str())));
            }
        }

        if var_env == self.global_env {
            for (_, name) in &functions {
                if !self.can_declare_global_function(name.as_ref()) {
                    return Err(self.throw_str(format!(
                        "TypeError: global function '{}' cannot be defined",
                        name.as_ref()
                    )));
                }
            }
        }

        let mut raw_vars: Vec<String> = Vec::new();
        for stmt in body {
            stmt.visit_vars(&mut |name| raw_vars.push(name.to_owned()));
        }
        let mut declared_vars: Vec<JsString> = Vec::new();
        for raw in raw_vars {
            if function_names.iter().any(|n| n.as_ref() == raw.as_str()) {
                continue;
            }
            if declared_vars.iter().any(|n| n.as_ref() == raw.as_str()) {
                continue;
            }
            if var_env == self.global_env && !self.can_declare_global_var(&raw) {
                return Err(self.throw_str(format!(
                    "TypeError: global property '{raw}' cannot be declared"
                )));
            }
            declared_vars.push(JsString::from(raw));
        }

        for (ast, name) in &functions {
            let function = self.instantiate_user_fn(Arc::clone(ast), eval_env, None, None);
            if var_env == self.global_env {
                self.create_global_function_binding(name.as_ref(), function, true)?;
            } else {
                self.set_local_binding_value(var_env, name.as_ref(), function, true)?;
            }
        }

        for name in &declared_vars {
            if var_env == self.global_env {
                self.create_global_var_binding(name.as_ref(), true)?;
            } else if !self.envs[var_env.0].bindings.contains_key(name.as_ref()) {
                self.envs[var_env.0].bindings.insert(
                    JsString::from(name.as_ref()),
                    EnvEntry {
                        val: JsVal::Undefined,
                        is_const: false,
                        readonly_silent: false,
                        uninitialized: false,
                        lexical: false,
                        deletable: true,
                    },
                );
            }
        }

        if !strict {
            let mut declared: Vec<JsString> = function_names.clone();
            declared.extend(declared_vars.iter().cloned());
            for (ast, eligible) in annex {
                if !*eligible {
                    continue;
                }
                let Some(name) = &ast.name else { continue };
                if declared.iter().any(|n| n.as_ref() == name.as_str()) {
                    continue;
                }
                if var_env == self.global_env {
                    if self.envs[self.global_env.0]
                        .bindings
                        .get(name.as_str())
                        .is_some_and(|b| b.lexical)
                    {
                        continue;
                    }
                    if !self.can_declare_global_var(name) {
                        return Err(self.throw_str(format!(
                            "TypeError: global property '{name}' cannot be declared"
                        )));
                    }
                    self.create_global_var_binding(name, true)?;
                } else if !self.envs[var_env.0].bindings.contains_key(name.as_str()) {
                    self.envs[var_env.0].bindings.insert(
                        JsString::from(name.as_str()),
                        EnvEntry {
                            val: JsVal::Undefined,
                            is_const: false,
                            readonly_silent: false,
                            uninitialized: false,
                            lexical: false,
                            deletable: true,
                        },
                    );
                }
                declared.push(JsString::from(name.as_str()));
            }
        }
        Ok(())
    }

    pub(super) fn perform_eval(
        &mut self,
        caller: Option<(EnvId, &JsVal)>,
        args: &[JsVal],
    ) -> Result<JsVal, JsVal> {
        let Some(value) = args.first() else {
            return Ok(JsVal::Undefined);
        };
        let branded = self.trusted.get(value, crate::trusted::Type::Script);
        let code = match (value, branded.as_ref()) {
            (_, Some(code)) | (JsVal::Str(code), None) => code,
            _ => return Ok(value.clone()),
        };
        // Both the compiled eval AST and its lexical declarations are
        // transient: cached identifier slots from this call must not leak
        // into later lookups (and pointer keys are reused after the drop).
        self.ident_cache.clear();
        let outcome = (|| -> Result<JsVal, JsVal> {
            crate::trusted::compile(self, code, "eval", branded.is_some())?;
            if self.call_depth >= 512 || ferrum_platform::stack_is_low() {
                return Err(self.throw_str("RangeError: eval nesting limit"));
            }
            let parent = caller.map_or(self.global_env, |p| p.0);
            let inherited = caller.is_some() && self.envs[parent.0].strict;
            let context = self.eval_context(parent);
            let caller_origin = self.current_eval_origin_url();
            let (stmts, eval_origin) = crate::parser::parse_eval_with_origin(
                code,
                inherited,
                context,
                Some(caller_origin.as_str()),
            )
            .map_err(|e| {
                self.throw_str(crate::parser::format_compile_error(&e).into_owned())
            })?;
            let strict = matches!(stmts.first(), Some(JsStmt::Strict));
            if !strict {
                self.eval_declarations(parent, &stmts)?;
            }
            let env = self.alloc_env(Some(parent), strict);
            self.envs[env.0].strict = strict;
            self.envs[env.0].may_eval = !strict;
            // Strict eval uses its own environment as the variable environment;
            // sloppy eval hoists into the running variable environment.
            let var_env = if strict {
                env
            } else {
                let mut current = parent;
                while !self.envs[current.0].is_function_scope {
                    let Some(next) = self.envs[current.0].parent else {
                        break;
                    };
                    current = next;
                }
                current
            };
            let annex = self.mark_annex_b_functions(&stmts, strict, None);
            self.eval_instantiate(&stmts, env, var_env, strict, &annex)?;
            let this = caller.map_or(JsVal::Object(self.global_obj), |c| c.1.clone());
            self.call_depth += 1;
            self.active_calls.push(CallFrame {
                fn_obj: None,
                label: Some("eval"),
                origin: Some(eval_origin),
                pos: 0,
                is_constructor: false,
                positioned: true,
            });
            let previous_live = std::mem::replace(&mut self.completion_live, true);
            let result = self.exec_stmt_list(&stmts, env, this);
            self.completion_live = previous_live;
            self.active_calls.pop();
            self.call_depth -= 1;
            Ok(match result? {
                StmtFlow::Normal(v) | StmtFlow::Return(v) => v,
                _ => JsVal::Undefined,
            })
        })();
        self.ident_cache.clear();
        outcome
    }
}
