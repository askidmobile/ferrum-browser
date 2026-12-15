//! Lexical operations shared by ordinary scripts and suspended functions.
use super::*;

const WITH: &str = "\0with";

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
                JsStmt::ClassDecl{name,..}=>check(name,true,false),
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
                JsStmt::ClassDecl { name, .. } => self.uninitialized(env, name),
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
        if let Some(name) = &ast.name {
            let mut owner = env;
            while !self.envs[owner.0].is_function_scope {
                let Some(parent) = self.envs[owner.0].parent else {
                    return;
                };
                owner = parent;
            }
            if self.envs[owner.0]
                .bindings
                .get(name)
                .is_some_and(|b| b.is_const)
            {
                return;
            }
            let value = self.envs[env.0]
                .bindings
                .get(name)
                .map(|b| b.val.clone())
                .unwrap_or_else(|| self.instantiate_user_fn(ast.clone(), env, None, None));
            self.define_var(owner, name, value, VarKind::Var);
        }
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
            let stmts = crate::parser::parse_eval(code, inherited, context).map_err(|e| {
                self.throw_str(if e.starts_with("SyntaxError:") {
                    e
                } else {
                    format!("SyntaxError: {e}")
                })
            })?;
            let strict = matches!(stmts.first(), Some(JsStmt::Strict));
            if !strict {
                self.eval_declarations(parent, &stmts)?;
            }
            let env = self.alloc_env(Some(parent), strict);
            self.envs[env.0].strict = strict;
            self.hoist_declarations(&stmts, env);
            let this = caller.map_or(JsVal::Object(self.global_obj), |c| c.1.clone());
            self.call_depth += 1;
            let result = self.exec_stmt_list(&stmts, env, this);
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
