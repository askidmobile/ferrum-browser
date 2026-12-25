//! Evaluation and application are separate. Expressions run once in source
//! order, but a stack of decorators is applied from the inside out.
use super::*;

type ResultVal = Result<JsVal, JsVal>;
type Decorators = Vec<(JsVal, JsVal)>;

#[derive(Default)]
pub(super) struct FieldCallbacks {
    pub init: Vec<ObjId>,
    pub after: Vec<ObjId>,
}

#[derive(Clone, Copy)]
enum Value {
    Class(ObjId),
    Method(MethodKind, ObjId),
    Accessor(ObjId, ObjId),
    Field,
}

struct Definition {
    value: Value,
    key: String,
    brand: Option<Brand>,
    is_static: bool,
    decorators: Decorators,
    field_index: Option<usize>,
}

fn function(rt: &mut JsRuntime, value: JsVal) -> Result<ObjId, JsVal> {
    match value {
        JsVal::Object(id) if rt.is_callable(id) => Ok(id),
        _ => Err(rt.throw_str("TypeError: expected a callable decorator or replacement")),
    }
}

// Bound data is internal and traced. Calling these functions with a different
// 'this' cannot change the private brand or reopen a finished initializer list.
fn closure(rt: &mut JsRuntime, f: NativeFn, data: JsVal, length: u8) -> JsVal {
    let target = rt.alloc_native_fn("", f);
    rt.heap[target.0].constructible = false;
    let id = rt.alloc_obj(
        Some(rt.function_proto),
        ObjectKind::Function(JsFunction::bound(target, data, Vec::new())),
    );
    rt.heap[id.0].native_length = length;
    rt.name_function(id, "", MethodKind::Method);
    JsVal::Object(id)
}

fn add_initializer(rt: &mut JsRuntime, cell: JsVal, args: &[JsVal]) -> ResultVal {
    let JsVal::Object(id) = cell else {
        unreachable!()
    };
    if !matches!(rt.heap[id.0].kind, ObjectKind::Array(_)) {
        return Err(rt.throw_str("TypeError: decorator already finished"));
    }
    let f = function(rt, args.first().cloned().unwrap_or(JsVal::Undefined))?;
    let ObjectKind::Array(entries) = &mut rt.heap[id.0].kind else {
        unreachable!()
    };
    if entries.len() >= array::MAX_ELEMENTS {
        return Err(rt.throw_str("RangeError: too many decorator initializers"));
    }
    entries.push_value(JsVal::Object(f));
    Ok(JsVal::Undefined)
}

fn access_target(rt: &mut JsRuntime, args: &[JsVal]) -> Result<ObjId, JsVal> {
    match args.first() {
        Some(JsVal::Object(id)) => Ok(*id),
        _ => Err(rt.throw_str("TypeError: decorator access requires an object")),
    }
}

fn has(rt: &mut JsRuntime, key: JsVal, args: &[JsVal]) -> ResultVal {
    let id = access_target(rt, args)?;
    Ok(JsVal::Bool(match key {
        JsVal::Number(brand) => rt
            .classes
            .slots
            .get(&id)
            .is_some_and(|slots| slots.contains_key(&(brand as Brand))),
        JsVal::Str(key) => rt.has_property(id, &key)?,
        _ => unreachable!(),
    }))
}

fn get(rt: &mut JsRuntime, key: JsVal, args: &[JsVal]) -> ResultVal {
    let receiver = JsVal::Object(access_target(rt, args)?);
    match key {
        JsVal::Number(brand) => rt.read_access(&Access::Private {
            brand: brand as Brand,
            receiver,
        }),
        JsVal::Str(key) => rt.get_prop(&receiver, &key),
        _ => unreachable!(),
    }
}

fn set(rt: &mut JsRuntime, key: JsVal, args: &[JsVal]) -> ResultVal {
    let id = access_target(rt, args)?;
    let receiver = JsVal::Object(id);
    let value = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    match key {
        JsVal::Number(brand) => rt.write_access(
            &Access::Private {
                brand: brand as Brand,
                receiver,
            },
            value,
        )?,
        JsVal::Str(key) => {
            if !rt.set_through(id, &key, value, &receiver)? {
                return Err(rt.throw_str("TypeError: cannot set decorated property"));
            }
        }
        _ => unreachable!(),
    }
    Ok(JsVal::Undefined)
}

impl Definition {
    fn context(&self, rt: &mut JsRuntime, cell: ObjId) -> JsVal {
        let ctx = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
        let kind = match self.value {
            Value::Class(_) => "class",
            Value::Field => "field",
            Value::Accessor(..) => "accessor",
            Value::Method(MethodKind::Method, _) => "method",
            Value::Method(MethodKind::Getter, _) => "getter",
            Value::Method(MethodKind::Setter, _) => "setter",
        };
        rt.set_prop_raw(ctx, "kind", JsVal::str(kind));
        if !matches!(self.value, Value::Class(_)) {
            let access = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
            let key = self
                .brand
                .map_or_else(|| JsVal::str(&self.key), |b| JsVal::Number(b as f64));
            if !matches!(self.value, Value::Method(MethodKind::Setter, _)) {
                let read = closure(rt, get, key.clone(), 1);
                rt.set_prop_raw(access, "get", read);
            }
            if matches!(
                self.value,
                Value::Field | Value::Accessor(..) | Value::Method(MethodKind::Setter, _)
            ) {
                let write = closure(rt, set, key.clone(), 2);
                rt.set_prop_raw(access, "set", write);
            }
            let test = closure(rt, has, key, 1);
            rt.set_prop_raw(access, "has", test);
            rt.set_prop_raw(ctx, "access", JsVal::Object(access));
            rt.set_prop_raw(ctx, "static", JsVal::Bool(self.is_static));
            rt.set_prop_raw(ctx, "private", JsVal::Bool(self.brand.is_some()));
        }
        rt.set_prop_raw(ctx, "name", symbols::key(&self.key));
        let add = closure(rt, add_initializer, JsVal::Object(cell), 1);
        rt.set_prop_raw(ctx, "addInitializer", add);
        JsVal::Object(ctx)
    }

    fn apply(&mut self, rt: &mut JsRuntime) -> Result<FieldCallbacks, JsVal> {
        let mut callbacks = FieldCallbacks::default();
        while let Some((f, receiver)) = self.decorators.pop() {
            rt.check_budget()?;
            let f = function(rt, f)?;
            let value = match self.value {
                Value::Class(id) | Value::Method(_, id) => JsVal::Object(id),
                Value::Field => JsVal::Undefined,
                Value::Accessor(get, set) => {
                    let pair = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
                    rt.set_prop_raw(pair, "get", JsVal::Object(get));
                    rt.set_prop_raw(pair, "set", JsVal::Object(set));
                    JsVal::Object(pair)
                }
            };
            let cell = rt.alloc_array(Vec::new());
            let context = self.context(rt, cell);
            let result = rt.call_function(f, receiver, &[value, context]);
            // Close the capability on both normal and abrupt completion,
            // before any getters on a returned accessor object run.
            let ObjectKind::Array(added) =
                std::mem::replace(&mut rt.heap[cell.0].kind, ObjectKind::Ordinary)
            else {
                unreachable!()
            };
            for v in added.iter() {
                let JsVal::Object(id) = v else { unreachable!() };
                callbacks.after.push(id);
            }
            let result = result?;
            if matches!(result, JsVal::Undefined) {
                continue;
            }
            match &mut self.value {
                Value::Class(id) | Value::Method(_, id) => *id = function(rt, result)?,
                Value::Field => callbacks.init.push(function(rt, result)?),
                Value::Accessor(get, set) => {
                    if !matches!(result, JsVal::Object(_)) {
                        return Err(
                            rt.throw_str("TypeError: accessor decorator must return an object")
                        );
                    }
                    for (key, slot) in [("get", get), ("set", set)] {
                        let v = rt.get_prop(&result, key)?;
                        if !matches!(v, JsVal::Undefined) {
                            *slot = function(rt, v)?;
                        }
                    }
                    let init = rt.get_prop(&result, "init")?;
                    if !matches!(init, JsVal::Undefined) {
                        callbacks.init.push(function(rt, init)?);
                    }
                }
            }
        }
        Ok(callbacks)
    }

    fn install_method(
        &self,
        rt: &mut JsRuntime,
        home: ObjId,
        plan: &mut Elements,
        kind: MethodKind,
        id: ObjId,
    ) -> Result<(), JsVal> {
        if let Some(brand) = self.brand {
            plan.method(brand, kind, id);
        } else {
            if rt
                .own_slot(home, &self.key)
                .is_some_and(|old| !old.configurable)
            {
                return Err(rt.throw_str("TypeError: cannot redefine class property"));
            }
            if kind == MethodKind::Method {
                rt.set_hidden(home, &self.key, JsVal::Object(id));
            } else {
                rt.heap[home.0].accessor(&self.key, id, kind == MethodKind::Getter, false);
            }
        }
        Ok(())
    }

    fn define(
        &mut self,
        rt: &mut JsRuntime,
        home: ObjId,
        plan: &mut Elements,
    ) -> Result<(), JsVal> {
        if !self.decorators.is_empty() {
            let hooks = self.apply(rt)?;
            if let Some(index) = self.field_index {
                let Initializer::Field { callbacks, .. } = &mut plan.fields[index] else {
                    unreachable!()
                };
                *callbacks = Some(Box::new(hooks));
            } else {
                plan.before_fields.extend(hooks.after);
            }
        }
        match self.value {
            Value::Method(kind, id) => self.install_method(rt, home, plan, kind, id),
            Value::Accessor(get, set) => {
                self.install_method(rt, home, plan, MethodKind::Getter, get)?;
                self.install_method(rt, home, plan, MethodKind::Setter, set)
            }
            Value::Field => Ok(()),
            Value::Class(_) => unreachable!(),
        }
    }
}

impl JsRuntime {
    pub(super) fn evaluate_decorators(
        &mut self,
        list: &[Decorator],
        env: EnvId,
        this: &JsVal,
    ) -> Result<Decorators, JsVal> {
        let mut values = Vec::with_capacity(list.len());
        for d in list {
            let pair = if let Some(receiver) = &d.receiver {
                (
                    self.eval_expr(&d.expr, env, this)?,
                    self.eval_expr(receiver, env, this)?,
                )
            } else {
                self.callee(&d.expr, env, this)?
                    .unwrap_or((JsVal::Undefined, JsVal::Undefined))
            };
            values.push(pair);
        }
        Ok(values)
    }

    pub(super) fn run_extra_initializers(
        &mut self,
        functions: &[ObjId],
        receiver: &JsVal,
    ) -> Result<(), JsVal> {
        for &id in functions {
            self.check_budget()?;
            self.call_function(id, receiver.clone(), &[])?;
        }
        Ok(())
    }

    pub(super) fn decorate_class(
        &mut self,
        ctor: ObjId,
        key: &str,
        decorators: Decorators,
    ) -> Result<(ObjId, Vec<ObjId>), JsVal> {
        if decorators.is_empty() {
            return Ok((ctor, Vec::new()));
        }
        let mut definition = Definition {
            value: Value::Class(ctor),
            key: key.to_owned(),
            brand: None,
            is_static: false,
            decorators,
            field_index: None,
        };
        let hooks = definition.apply(self)?;
        let Value::Class(result) = definition.value else {
            unreachable!()
        };
        Ok((result, hooks.after))
    }

    pub(super) fn class_elements(
        &mut self,
        class: &ClassExpr,
        scope: EnvId,
        this: &JsVal,
        ctor: ObjId,
        proto: ObjId,
    ) -> Result<(Elements, Elements), JsVal> {
        let mut instance = Elements::default();
        let mut statics = Elements::default();
        let mut pending = Vec::new();
        for element in &class.elements {
            self.check_budget()?;
            let (decorators, key, is_static) = match element {
                ClassElement::StaticBlock(body) => {
                    statics.fields.push(Initializer::Block(body.clone()));
                    continue;
                }
                ClassElement::Field {
                    decorators,
                    key,
                    is_static,
                    ..
                }
                | ClassElement::Method {
                    decorators,
                    key,
                    is_static,
                    ..
                } => (decorators, key, *is_static),
            };
            let decorators = self.evaluate_decorators(decorators, scope, this)?;
            let (key, brand) = self.class_key(key, scope, this)?;
            let (home, plan) = if is_static {
                (ctor, &mut statics)
            } else {
                (proto, &mut instance)
            };
            let (value, field_index) = match element {
                ClassElement::Field { auto, init, .. } => {
                    let index = plan.fields.len();
                    let (storage, value) = if *auto {
                        let (storage, get, set) = self.auto_accessor(scope, home, &key);
                        (Some(storage), Value::Accessor(get, set))
                    } else {
                        (brand, Value::Field)
                    };
                    plan.fields.push(Initializer::Field {
                        key: key.clone(),
                        brand: storage,
                        expr: init.clone(),
                        callbacks: None,
                    });
                    if !auto && decorators.is_empty() {
                        continue;
                    }
                    (value, Some(index))
                }
                ClassElement::Method { func, kind, .. } => {
                    let JsVal::Object(id) =
                        self.instantiate_user_fn(func.clone(), scope, None, Some(home))
                    else {
                        unreachable!()
                    };
                    if func.name.is_none() || *kind != MethodKind::Method {
                        self.name_function(id, &key, *kind);
                    }
                    (Value::Method(*kind, id), None)
                }
                ClassElement::StaticBlock(_) => unreachable!(),
            };
            let mut def = Definition {
                value,
                key,
                brand,
                is_static,
                decorators,
                field_index,
            };
            // Keep ordinary classes on the immediate definition path.
            if pending.is_empty() && def.decorators.is_empty() {
                def.define(self, home, plan)?;
            } else {
                pending.push(def);
            }
        }
        // Methods (including auto-accessors) precede plain fields. Each
        // phase processes static elements before instance elements.
        for fields in [false, true] {
            for is_static in [true, false] {
                let (home, plan) = if is_static {
                    (ctor, &mut statics)
                } else {
                    (proto, &mut instance)
                };
                for def in &mut pending {
                    if def.is_static == is_static && matches!(def.value, Value::Field) == fields {
                        def.define(self, home, plan)?;
                    }
                }
            }
        }
        Ok((instance, statics))
    }
}
