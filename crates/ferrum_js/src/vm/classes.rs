//! ECMA-262 class evaluation. Use internal tables keyed by object identity
//! for private elements, never string properties on the receiver. Keys are
//! minted for each evaluation of a class, including repeated factory calls.
use super::*;
use std::collections::HashMap;

pub(super) const HOME: &str = "\0home";
pub(super) const NEW_TARGET: &str = "\0new.target";
pub(super) const DERIVED: &str = "\0derived";
const FIELD_CONTEXT: &str = "\0initializer";
type Brand = u64;

#[derive(Clone)]
enum Private {
    Field(JsVal),
    Method(ObjId),
    Accessor {
        get: Option<ObjId>,
        set: Option<ObjId>,
    },
}
impl Private {
    fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        match self {
            Self::Method(id) | Self::Field(JsVal::Object(id)) => mark(*id),
            Self::Accessor { get, set } => {
                for id in get.iter().chain(set) {
                    mark(*id)
                }
            }
            _ => {}
        }
    }
}
enum Initializer {
    Field {
        key: String,
        brand: Option<Brand>,
        expr: Option<JsExpr>,
    },
    Block(Vec<JsStmt>),
}
#[derive(Default)]
struct Elements {
    methods: Vec<(Brand, Private)>,
    fields: Vec<Initializer>,
}
impl Elements {
    fn method(&mut self, brand: Brand, kind: MethodKind, id: ObjId) {
        if kind == MethodKind::Method {
            self.methods.push((brand, Private::Method(id)));
            return;
        }
        if let Some((_, Private::Accessor { get, set })) =
            self.methods.iter_mut().find(|(b, _)| *b == brand)
        {
            if kind == MethodKind::Getter {
                *get = Some(id)
            } else {
                *set = Some(id)
            }
        } else {
            self.methods.push((
                brand,
                Private::Accessor {
                    get: (kind == MethodKind::Getter).then_some(id),
                    set: (kind == MethodKind::Setter).then_some(id),
                },
            ));
        }
    }
}
#[derive(Default)]
pub(super) struct State {
    last: Brand,
    instances: HashMap<ObjId, Rc<Elements>>,
    slots: HashMap<ObjId, HashMap<Brand, Private>>,
}
impl State {
    pub(super) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.instances.keys().chain(self.slots.keys()).copied()
    }
    pub(super) fn trace(&self, owner: ObjId, mut mark: impl FnMut(ObjId)) {
        if let Some(plan) = self.instances.get(&owner) {
            for (_, method) in &plan.methods {
                method.trace(&mut mark)
            }
        }
        if let Some(slots) = self.slots.get(&owner) {
            for value in slots.values() {
                value.trace(&mut mark)
            }
        }
    }
    pub(super) fn sweep(&mut self, marked: &[bool]) {
        self.instances.retain(|o, _| marked[o.0]);
        self.slots.retain(|o, _| marked[o.0]);
    }
}

pub(super) fn special(expr: &JsExpr) -> bool {
    match expr {
        JsExpr::Member(m) => m.prop.starts_with('#') || matches!(m.object, JsExpr::Super),
        JsExpr::Index { object, .. } => matches!(**object, JsExpr::Super),
        _ => false,
    }
}
pub(super) enum Access {
    Private {
        brand: Brand,
        receiver: JsVal,
    },
    Super {
        base: Option<ObjId>,
        key: JsVal,
        converted: std::cell::OnceCell<JsString>,
        receiver: JsVal,
        strict: bool,
    },
}
impl Access {
    pub(super) fn receiver(&self) -> JsVal {
        match self {
            Self::Super { receiver, .. } | Self::Private { receiver, .. } => receiver.clone(),
        }
    }
}

impl JsRuntime {
    fn private_brand(&mut self, mut env: EnvId, name: &str) -> Result<Brand, JsVal> {
        while env != self.global_env {
            if let Some(EnvEntry {
                val: JsVal::Number(n),
                ..
            }) = self.envs[env.0].bindings.get(name)
            {
                return Ok(*n as Brand);
            }
            let Some(next) = self.envs[env.0].parent else {
                break;
            };
            env = next;
        }
        Err(self.throw_str("SyntaxError: unknown private name"))
    }

    pub(super) fn eval_context(&self, mut env: EnvId) -> crate::parser::EvalContext {
        use crate::parser::{EvalContext, Home};
        let mut context = EvalContext::default();
        // A direct eval can see enclosing private environments even across
        // ordinary functions. super and new.target have a function boundary.
        while env != self.global_env {
            let bindings = &self.envs[env.0].bindings;
            if !context.allow_target && bindings.contains_key(NEW_TARGET) {
                context.allow_target = true;
                if bindings.contains_key(FIELD_CONTEXT) {
                    context.home = Home::Initializer;
                } else if bindings.contains_key(HOME) {
                    context.home = if bindings.contains_key(DERIVED) {
                        Home::Derived
                    } else {
                        Home::Method
                    };
                }
            }
            for (name, _) in bindings.iter() {
                if name.starts_with('#') {
                    context.private.push(name.to_string());
                }
            }
            let Some(next) = self.envs[env.0].parent else {
                break;
            };
            env = next;
        }
        context
    }
    pub(super) fn private_in(
        &mut self,
        env: EnvId,
        name: &str,
        obj: JsVal,
    ) -> Result<JsVal, JsVal> {
        let JsVal::Object(id) = obj else {
            return Err(self.throw_str("TypeError: object required after in"));
        };
        let brand = self.private_brand(env, name)?;
        Ok(JsVal::Bool(
            self.classes
                .slots
                .get(&id)
                .is_some_and(|slots| slots.contains_key(&brand)),
        ))
    }

    fn private_add(&mut self, receiver: ObjId, brand: Brand, value: Private) -> Result<(), JsVal> {
        if matches!(self.heap[receiver.0].kind,ObjectKind::ModuleNamespace{..}){
            return Err(self.throw_str("TypeError: private field on module namespace"))
        }
        if !self.heap[receiver.0].extensible {
            return Err(self.throw_str("TypeError: cannot add private element to non-extensible object"))
        }
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.classes.slots.entry(receiver).or_default().entry(brand)
        {
            entry.insert(value);
            Ok(())
        } else {
            Err(self.throw_str("TypeError: duplicate private element on object"))
        }
    }
    pub(super) fn private_get(
        &mut self,
        env: EnvId,
        name: &str,
        receiver: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let brand = self.private_brand(env, name)?;
        self.read_access(&Access::Private {
            brand,
            receiver: receiver.clone(),
        })
    }
    pub(super) fn access(
        &mut self,
        expr: &JsExpr,
        env: EnvId,
        this: &JsVal,
    ) -> Result<Access, JsVal> {
        if let JsExpr::Member(m) = expr
            && m.prop.starts_with('#')
        {
            let receiver = self.eval_expr(&m.object, env, this)?;
            let brand = self.private_brand(env, &m.prop)?;
            return Ok(Access::Private { brand, receiver });
        }
        let receiver = self.resolve_this(this)?;
        let computed = if let JsExpr::Index { index, .. } = expr {
            Some(self.eval_expr(index, env, this)?)
        } else {
            None
        };
        let JsVal::Object(home) = self.lookup_ident(env, HOME)? else {
            return Err(self.throw_str("ReferenceError: super outside a method"));
        };
        let base = self.heap[home.0].proto;
        let key = match computed {
            Some(v) => v,
            None => {
                let JsExpr::Member(m) = expr else {
                    unreachable!()
                };
                JsVal::str(m.prop.as_str())
            }
        };
        Ok(Access::Super {
            base,
            key,
            converted:std::cell::OnceCell::new(),
            receiver,
            strict: self.envs[env.0].strict,
        })
    }
    pub(super) fn read_access(&mut self, access: &Access) -> Result<JsVal, JsVal> {
        match access {
            Access::Private { brand, receiver } => {
                let slot = if let JsVal::Object(id) = receiver {
                    self.classes
                        .slots
                        .get(id)
                        .and_then(|m| m.get(brand))
                        .cloned()
                } else {
                    None
                };
                match slot {
                    Some(Private::Field(v)) => Ok(v),
                    Some(Private::Method(id)) => Ok(JsVal::Object(id)),
                    Some(Private::Accessor { get: Some(id), .. }) => {
                        self.call_function(id, receiver.clone(), &[])
                    }
                    _ => Err(self.throw_str("TypeError: object has no readable private element")),
                }
            }
            Access::Super {
                base: Some(id),
                key,converted,
                receiver,
                ..
            } => {
                // Forming a reference evaluates the expression, but
                // conversion belongs to GetValue or PutValue, never delete.
                let k=self.property_key(key.clone())?;
                let _=converted.set(k.clone());
                self.get_with_receiver(&JsVal::Object(*id), &k, receiver)
            },
            _ => Err(self.throw_str("TypeError: super base is null")),
        }
    }
    pub(super) fn write_access(&mut self, access: &Access, val: JsVal) -> Result<(), JsVal> {
        match access {
            Access::Private { brand, receiver } => {
                let slot = if let JsVal::Object(id) = receiver {
                    self.classes
                        .slots
                        .get_mut(id)
                        .and_then(|m| m.get_mut(brand))
                } else {
                    None
                };
                match slot {
                    Some(Private::Field(v)) => {
                        *v = val;
                        Ok(())
                    }
                    Some(Private::Accessor { set: Some(f), .. }) => {
                        let f = *f;
                        self.call_function(f, receiver.clone(), &[val]).map(drop)
                    }
                    _ => Err(self.throw_str("TypeError: object has no writable private element")),
                }
            }
            Access::Super {
                base: Some(id),
                key,converted,
                receiver,
                strict,
            } => {
                let k=match converted.get() {
                    Some(k)=>k.clone(),
                    None=>self.property_key(key.clone())?,
                };
                if !self.set_through(*id, &k, val, receiver)? && *strict {
                    return Err(self.throw_str("TypeError: cannot assign through super"));
                }
                Ok(())
            }
            _ => Err(self.throw_str("TypeError: super base is null")),
        }
    }
    pub(super) fn read_method(
        &mut self,
        expr: &JsExpr,
        env: EnvId,
        this: &JsVal,
    ) -> Result<(JsVal, JsVal), JsVal> {
        let access = self.access(expr, env, this)?;
        Ok((self.read_access(&access)?, access.receiver()))
    }
    pub(super) fn super_base(&mut self, binding: &JsVal) -> Result<JsVal, JsVal> {
        if let JsVal::Object(id) = binding
            && let ObjectKind::DerivedThis(d) = &self.heap[id.0].kind
        {
            return Ok(self.heap[d.owner.0].proto.map_or(JsVal::Null, JsVal::Object));
        }
        Err(self.throw_str("ReferenceError: super outside derived constructor"))
    }

    fn initializer_scope(&mut self, parent: EnvId, home: ObjId) -> EnvId {
        let scope = self.alloc_env(Some(parent), true);
        self.envs[scope.0].strict = true;
        self.define_var(scope, HOME, JsVal::Object(home), VarKind::Const);
        self.define_var(scope, FIELD_CONTEXT, JsVal::Bool(true), VarKind::Const);
        self.define_var(scope, NEW_TARGET, JsVal::Undefined, VarKind::Const);
        scope
    }

    fn define_field(&mut self, id: ObjId, key: &str, value: JsVal) -> Result<(), JsVal> {
        // DefineField creates an own data property and does not call an
        // inherited setter. Keep exotic definitions observable.
        if matches!(
            self.heap[id.0].kind,
            ObjectKind::Array(_)
                | ObjectKind::ModuleNamespace{..}
                | ObjectKind::TypedArray { .. }
                | ObjectKind::Proxy { .. }
                | ObjectKind::RevokedProxy { .. }
        ) {
            let desc = self.alloc_obj(None, ObjectKind::Ordinary);
            self.set_prop_raw(desc, "value", value);
            for k in ["writable", "enumerable", "configurable"] {
                self.set_prop_raw(desc, k, JsVal::Bool(true));
            }
            return self.define_own_property_from_desc(id, key, desc);
        }
        let existing = self.own_slot(id, key);
        if existing.as_ref().is_some_and(|s| !s.configurable)
            || existing.is_none() && !self.heap[id.0].extensible
        {
            return Err(self.throw_str("TypeError: cannot initialize class field"));
        }
        self.heap[id.0].put(key, PropSlot::data(value));
        Ok(())
    }

    fn initialize_elements(
        &mut self,
        plan: &Elements,
        scope: EnvId,
        home: ObjId,
        id: ObjId,
    ) -> Result<(), JsVal> {
        for (name, v) in &plan.methods {
            self.private_add(id, *name, v.clone())?;
        }
        let instance = JsVal::Object(id);
        for item in &plan.fields {
            self.check_budget()?;
            match item {
                Initializer::Field { key, brand, expr } => {
                    let value = if let Some(init) = expr {
                        let local = self.initializer_scope(scope, home);
                        self.named_init(init, key, local, &instance)?
                    } else {
                        JsVal::Undefined
                    };
                    if let Some(b) = brand {
                        self.private_add(id, *b, Private::Field(value))?;
                    } else {
                        self.define_field(id, key, value)?;
                    }
                }
                Initializer::Block(body) => {
                    let local = self.initializer_scope(scope, home);
                    self.hoist_declarations(body, local);
                    self.exec_stmt_list(body, local, instance.clone())?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn initialize_instance(
        &mut self,
        owner: ObjId,
        instance: &JsVal,
    ) -> Result<(), JsVal> {
        let Some(plan) = self.classes.instances.get(&owner).cloned() else {
            return Ok(());
        };
        let JsVal::Object(id) = instance else {
            return Err(self.throw_str("TypeError: missing instance"));
        };
        if let ObjectKind::Function(JsFunction::User {
            closure,
            extra: Some(extra),
            ..
        }) = &self.heap[owner.0].kind
            && let Some(home) = extra.home
        {
            let scope = *closure;
            self.initialize_elements(&plan, scope, home, *id)?;
        }
        Ok(())
    }

    // Auto-accessors use regular non-enumerable accessors and a second
    // unspellable private name for the storage. The backing field retains
    // its place in the initialization order even for a computed key.
    fn auto_accessor(
        &mut self,
        plan: &mut Elements,
        scope: EnvId,
        home: ObjId,
        key: &str,
        public_name: Option<Brand>,
    ) -> Result<Brand, JsVal> {
        self.classes.last += 1;
        let storage = self.classes.last;
        let internal = format!("#\0{storage}");
        self.define_var(
            scope,
            &internal,
            JsVal::Number(storage as f64),
            VarKind::Const,
        );
        if public_name.is_none() && self.own_slot(home, key).is_some_and(|v| !v.configurable) {
            return Err(self.throw_str("TypeError: cannot define class accessor"));
        }
        for kind in [MethodKind::Getter, MethodKind::Setter] {
            let getter = kind == MethodKind::Getter;
            let access = JsExpr::Member(Box::new(MemberExpr {
                object: JsExpr::This,
                prop: internal.clone(),
                optional: false,
                pos: NO_POS,
                ic: MemberIc::new(),
            }));
            let mut params = Vec::new();
            let statement = if getter {
                JsStmt::Return(Some(access))
            } else {
                params.push(ParamSpec {
                    pattern: BindingPattern::Ident("v".into()),
                    default: None,
                    is_rest: false,
                });
                JsStmt::Expr(JsExpr::Assign {
                    target: Box::new(access),
                    value: Box::new(JsExpr::Ident("v".into())),
                    op: JsAssignOp::Assign,
                    infer_name: false,
                    pos: NO_POS,
                })
            };
            let simple_params = FunctionAst::compute_simple_params(&params);
            let ast = std::sync::Arc::new(FunctionAst {
                source: None,
                constructor: None,
                implicit: false,
                strict: true,
                name: None,
                params,
                body: vec![statement],
                is_arrow: false,
                is_method: true,
                is_async: false,
                is_generator: false,
                has_declarations: false,
                simple_params,
                fast_num: None,
                hoist_plan: std::sync::OnceLock::new(),
                coroutine_code: std::sync::OnceLock::new(),
            });
            let JsVal::Object(f) = self.instantiate_user_fn(ast, scope, None, Some(home)) else {
                unreachable!()
            };
            self.name_function(f, key, kind);
            if let Some(id) = public_name {
                plan.method(id, kind, f);
            } else {
                self.heap[home.0].accessor(key, f, getter, false);
            }
        }
        Ok(storage)
    }

    fn class_key(
        &mut self,
        key: &ClassKey,
        scope: EnvId,
        outer_this: &JsVal,
    ) -> Result<(String, Option<Brand>), JsVal> {
        Ok(match key {
            ClassKey::Computed(expr) => {
                let k = self.eval_expr(expr, scope, outer_this)?;
                (self.property_key(k)?.to_string(), None)
            }
            ClassKey::Public(name) => (symbols::escape(name).into_owned(), None),
            ClassKey::Private(name) => (name.clone(), Some(self.private_brand(scope, name)?)),
        })
    }

    pub(super) fn eval_class_expr(
        &mut self,
        class: &ClassExpr,
        inferred: Option<&str>,
        env: EnvId,
        outer_this: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let name = class.name.as_deref();
        let scope = self.alloc_env(Some(env), false);
        self.envs[scope.0].strict = true;
        if let Some(n) = name {
            self.define_var(scope, n, JsVal::Undefined, VarKind::Const);
            self.envs[scope.0]
                .bindings
                .get_mut(n)
                .unwrap()
                .uninitialized = true;
        }
        let (parent, base) = if let Some(expr) = &class.super_class {
            let super_class = self.eval_expr(expr, scope, outer_this)?;
            if let JsVal::Object(id) = super_class
                && self.is_constructor(id)
            {
                let base = match self.get_prop(&super_class, "prototype")? {
                    JsVal::Object(proto) => Some(proto),
                    JsVal::Null => None,
                    _ => return Err(self.throw_str("TypeError: invalid superclass prototype")),
                };
                (id, base)
            } else if matches!(super_class, JsVal::Null) {
                (self.function_proto, None)
            } else {
                return Err(self.throw_str("TypeError: invalid superclass"));
            }
        } else {
            (self.function_proto, Some(self.object_proto))
        };

        for key in &class.private_names {
            self.classes.last += 1;
            self.define_var(
                scope,
                key,
                JsVal::Number(self.classes.last as f64),
                VarKind::Const,
            );
        }
        let proto = self.alloc_obj(base, ObjectKind::Ordinary);
        let ast = class.constructor.clone().unwrap_or_else(|| {
            std::sync::Arc::new(FunctionAst {
                constructor: Some(if class.super_class.is_some() {
                    ClassConstructor::Derived
                } else {
                    ClassConstructor::Base
                }),
                implicit: true,
                strict: true,
                source: class.source.clone(),
                name: name.map(str::to_owned),
                params: Vec::new(),
                body: Vec::new(),
                is_arrow: false,
                is_method: false,
                is_async: false,
                is_generator: false,
                has_declarations: false,
                simple_params: true,
                fast_num: None,
                hoist_plan: std::sync::OnceLock::new(),
                coroutine_code: std::sync::OnceLock::new(),
            })
        });
        let ctor_val = self.instantiate_user_fn(ast, scope, None, Some(proto));
        let JsVal::Object(ctor) = ctor_val else {
            unreachable!()
        };
        self.name_function(ctor, name.or(inferred).unwrap_or(""), MethodKind::Method);
        self.heap[ctor.0].proto = Some(parent);
        self.heap[ctor.0].put(
            "prototype",
            PropSlot {
                configurable: false,
                enumerable: false,
                writable: false,
                ..PropSlot::data(JsVal::Object(proto))
            },
        );
        self.set_hidden(proto, "constructor", ctor_val.clone());
        let mut instance = Elements::default();
        let mut statics = Elements::default();
        // Property keys are evaluated once, in source order, using the
        // surrounding this. Initializers run only after every method exists.
        for element in &class.elements {
            self.check_budget()?;
            match element {
                ClassElement::StaticBlock(body) => {
                    statics.fields.push(Initializer::Block(body.clone()))
                }
                ClassElement::Field {
                    auto,
                    key,
                    init,
                    is_static,
                } => {
                    let (key, brand) = self.class_key(key, scope, outer_this)?;
                    let plan = if *is_static {
                        &mut statics
                    } else {
                        &mut instance
                    };
                    let brand = if *auto {
                        Some(self.auto_accessor(
                            plan,
                            scope,
                            if *is_static { ctor } else { proto },
                            &key,
                            brand,
                        )?)
                    } else {
                        brand
                    };
                    plan.fields.push(Initializer::Field {
                        key,
                        brand,
                        expr: init.clone(),
                    });
                }
                ClassElement::Method {
                    key,
                    func,
                    is_static,
                    kind,
                } => {
                    let (key, brand) = self.class_key(key, scope, outer_this)?;
                    let home = if *is_static { ctor } else { proto };
                    let method = self.instantiate_user_fn(func.clone(), scope, None, Some(home));
                    let JsVal::Object(id) = method else {
                        unreachable!()
                    };
                    if func.name.is_none() || *kind != MethodKind::Method {
                        self.name_function(id, &key, *kind);
                    }
                    if let Some(b) = brand {
                        let plan = if *is_static {
                            &mut statics
                        } else {
                            &mut instance
                        };
                        plan.method(b, *kind, id);
                    } else {
                        if self
                            .own_slot(home, &key)
                            .is_some_and(|old| !old.configurable)
                        {
                            return Err(self.throw_str("TypeError: cannot redefine class property"));
                        }
                        match kind {
                            MethodKind::Method => self.set_hidden(home, &key, method),
                            _ => self.heap[home.0].accessor(
                                &key,
                                id,
                                *kind == MethodKind::Getter,
                                false,
                            ),
                        }
                    }
                }
            }
        }
        if let Some(n) = name {
            self.define_var(scope, n, ctor_val.clone(), VarKind::Const);
        }
        if !instance.fields.is_empty() || !instance.methods.is_empty() {
            self.classes.instances.insert(ctor, Rc::new(instance));
        }
        self.initialize_elements(&statics, scope, ctor, ctor)?;
        Ok(ctor_val)
    }

    pub(super) fn resolve_this(&mut self, value: &JsVal) -> Result<JsVal, JsVal> {
        if let JsVal::Object(id) = value
            && let ObjectKind::DerivedThis(d) = &self.heap[id.0].kind
        {
            return d.instance.map(JsVal::Object).ok_or_else(|| {
                self.throw_str("ReferenceError: must call super() before accessing this")
            });
        }
        Ok(value.clone())
    }

    pub(super) fn super_construct(
        &mut self,
        binding: &JsVal,
        base: ObjId,
        args: &[JsVal],
    ) -> Result<JsVal, JsVal> {
        let JsVal::Object(id) = binding else {
            return Err(self.throw_str("ReferenceError: super outside derived constructor"));
        };
        let ObjectKind::DerivedThis(d) = &self.heap[id.0].kind else {
            return Err(self.throw_str("ReferenceError: super outside derived constructor"));
        };
        let (owner, target, receiver) = (d.owner, d.target, d.receiver);
        if !self.is_constructor(base) {
            return Err(self.throw_str("TypeError: parent is not a constructor"));
        }
        let instance = if let Some(wrapper) = receiver {
            // Custom element reactions already own the unique DOM wrapper.
            // Pass that receiver through the constructor chain to HTMLElement.
            let result = self.invoke(base, JsVal::Object(wrapper), args, Some(target))?;
            if let JsVal::Object(returned) = result {
                returned
            } else {
                wrapper
            }
        } else {
            let JsVal::Object(inst) = self.construct_with_target(base, args, target)? else {
                return Err(self.throw_str("TypeError: parent constructor returned a primitive"));
            };
            inst
        };
        if let ObjectKind::DerivedThis(d) = &mut self.heap[id.0].kind {
            if d.instance.is_some() {
                return Err(self.throw_str("ReferenceError: super() already called"));
            }
            d.instance = Some(instance);
        }
        let value = JsVal::Object(instance);
        self.initialize_instance(owner, &value)?;
        Ok(value)
    }
}
