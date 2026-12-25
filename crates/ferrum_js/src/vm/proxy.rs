//! Essential methods of exotic Proxy objects. A proxy can occur anywhere
//! along a prototype chain. The receiver stays the original object.
use super::*;

type Value = Result<JsVal, JsVal>;
fn key_arg(key:&str)->JsVal{symbols::key(key)}

fn revoke(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    if let JsVal::Object(id) = receiver
        && matches!(rt.heap[id.0].kind, ObjectKind::Proxy { .. })
    {
        // Typeof and the IsCallable/IsConstructor tests remain meaningful
        // after revocation. Neither target nor handler is retained.
        let callable = rt.is_callable(id);
        let constructible = rt.is_constructor(id);
        rt.heap[id.0].kind = ObjectKind::RevokedProxy {
            callable,
            constructible,
        };
        rt.heap[id.0].set_proto(None);
    }
    Ok(JsVal::Undefined)
}

fn create(rt: &mut JsRuntime, args: &[JsVal]) -> Result<ObjId, JsVal> {
    let (Some(&JsVal::Object(target)), Some(&JsVal::Object(handler))) = (args.first(), args.get(1))
    else {
        return Err(rt.throw_str("TypeError: expected a proxy target and handler"));
    };
    Ok(rt.alloc_obj(
        rt.heap[target.0].proto(),
        ObjectKind::Proxy { target, handler },
    ))
}

fn object_key(rt: &mut JsRuntime, args: &[JsVal]) -> Result<(ObjId, String), JsVal> {
    let Some(&JsVal::Object(id)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a target object"));
    };
    let key = rt.property_key(args.get(1).cloned().unwrap_or(JsVal::Undefined))?;
    Ok((id, key.to_string()))
}

pub(super) fn install(rt: &mut JsRuntime, reflect: ObjId) {
    let ctor = rt.alloc_native_fn("Proxy", |rt, _, args| create(rt, args).map(JsVal::Object));
    rt.set_native_method(ctor, "revocable", |rt, _, args| {
        let pid = create(rt, args)?;
        // The bound receiver is internal, even for detached calls.
        let target = rt.alloc_native_fn("", revoke);
        rt.heap[target.0].constructible = false;
        let rev = rt.alloc_obj(
            Some(rt.function_proto),
            ObjectKind::Function(JsFunction::bound(target, JsVal::Object(pid), Vec::new())),
        );
        rt.name_function(rev, "", MethodKind::Method);
        let out = rt.alloc_plain_obj();
        rt.set_prop_raw(out, "proxy", JsVal::Object(pid));
        rt.set_prop_raw(out, "revoke", JsVal::Object(rev));
        Ok(JsVal::Object(out))
    });
    rt.set_global("Proxy", JsVal::Object(ctor));
    rt.set_native_method(reflect, "get", |rt, _, args| {
        let (id, key) = object_key(rt, args)?;
        rt.get_with_receiver(&JsVal::Object(id), &key, args.get(2).unwrap_or(&args[0]))
    });
    rt.set_native_method(reflect, "has", |rt, _, args| {
        let (id, key) = object_key(rt, args)?;
        rt.has_property(id, &key).map(JsVal::Bool)
    });
    rt.set_native_method(reflect, "set", |rt, _, args| {
        let (id, key) = object_key(rt, args)?;
        let value = args.get(2).cloned().unwrap_or(JsVal::Undefined);
        rt.set_through(id, &key, value, args.get(3).unwrap_or(&args[0]))
            .map(JsVal::Bool)
    });
}

impl JsRuntime {
    pub(super) fn revoked(&mut self) -> JsVal {
        self.throw_str("TypeError: proxy has been revoked")
    }
    pub(super) fn trap(&mut self, handler: ObjId, what: &str) -> Result<Option<ObjId>, JsVal> {
        if ferrum_platform::stack_is_low() {
            return Err(self.throw_str("RangeError: proxy chain too deep"));
        }
        match self.get_prop(&JsVal::Object(handler), what)? {
            JsVal::Null | JsVal::Undefined => Ok(None),
            JsVal::Object(id) if self.is_callable(id) => Ok(Some(id)),
            _ => Err(self.throw_str("TypeError: proxy trap is not a function")),
        }
    }

    pub(super) fn proxy_get(
        &mut self,
        target: ObjId,
        handler: ObjId,
        key: &str,
        receiver: &JsVal,
    ) -> Value {
        let Some(get) = self.trap(handler, "get")? else {
            return self.get_with_receiver(&JsVal::Object(target), key, receiver);
        };
        let result = self.call_function(
            get,
            JsVal::Object(handler),
            &[JsVal::Object(target), key_arg(key), receiver.clone()],
        )?;
        if let Some(slot) = self.checked_slot(target, key)?
            && !slot.configurable
            && if slot.accessor {
                slot.getter().is_none() && !matches!(result, JsVal::Undefined)
            } else {
                !slot.writable && !objects::same_value(&slot.value, &result)
            }
        {
            return Err(self.throw_str("TypeError: invalid proxy get result"));
        }
        Ok(result)
    }

    pub(crate) fn has_property(&mut self, mut id: ObjId, key: &str) -> Result<bool, JsVal> {
        for _ in 0..256 {
            match &self.heap[id.0].kind {
                &ObjectKind::Proxy { target, handler } => {
                    if let Some(has) = self.trap(handler, "has")? {
                        let result = self
                            .call_function(
                                has,
                                JsVal::Object(handler),
                                &[JsVal::Object(target), key_arg(key)],
                            )?
                            .to_bool();
                        if !result
                            && let Some(slot) = self.checked_slot(target, key)?
                            && (!slot.configurable || !self.is_extensible(target)?)
                        {
                            return Err(self.throw_str("TypeError: invalid proxy has result"));
                        }
                        return Ok(result);
                    }
                    id = target;
                    continue;
                }
                ObjectKind::RevokedProxy { .. } => return Err(self.revoked()),
                ObjectKind::TypedArray { .. } if binary::numeric_key(key) => {
                    return Ok(self.own_slot(id, key).is_some());
                }
                ObjectKind::ModuleNamespace{deferred:Some(_)}=>self.trigger_deferred(id,Some(key))?,
                ObjectKind::NodeCollection(c) if c.has(&self.doc, key) => return Ok(true),
                ObjectKind::DomStyle(_) | ObjectKind::ResolvedStyle(..)
                    if key == "cssText" || crate::web_apis::is_css_property_name(key) =>
                {
                    return Ok(true);
                }
                ObjectKind::DomNode(nid) if crate::web_apis::has_dom_node_prop(self, *nid, key) => {
                    return Ok(true);
                }
                _ => {}
            }
            if self.own_slot(id, key).is_some() {
                return Ok(true);
            }
            if self.realms.realm_for_global(id).is_some()
                && ((array::index(key)
                    .is_some_and(|idx| idx < crate::realms::window_frame_count(self, id)))
                    || (!key.is_empty()
                        && !key.starts_with("@@")
                        && crate::realms::window_has_named_frame(self, id, key)))
            {
                return Ok(true);
            }
            let Some(next) = self.heap[id.0].proto() else {
                return Ok(false);
            };
            id = next;
        }
        Err(self.throw_str("RangeError: prototype chain too deep"))
    }

    pub(super) fn assign_through(
        &mut self,
        target: ObjId,
        key: &str,
        val: JsVal,
        receiver: &JsVal,
        strict: bool,
    ) -> Result<(), JsVal> {
        if !self.set_through(target, key, val, receiver)? && strict {
            return Err(self.throw_str("TypeError: property assignment rejected"));
        }
        Ok(())
    }

    /// OrdinarySet with a receiver. A missing proxy trap delegates to
    /// the target without changing the receiver seen by accessors.
    pub(super) fn set_through(
        &mut self,
        mut id: ObjId,
        key: &str,
        value: JsVal,
        receiver: &JsVal,
    ) -> Result<bool, JsVal> {
        for _ in 0..256 {
            match self.heap[id.0].kind {
                ObjectKind::ModuleNamespace{..}=>return Ok(false),
                ObjectKind::Storage { persistent } if !key.starts_with("@@")
                    && matches!(receiver,JsVal::Object(dst) if *dst==id) => {
                    self.write_storage_item(id, persistent, key, &value)?;
                    return Ok(true);
                }
                ObjectKind::TypedArray { ref view,.. } if binary::numeric_key(key) => {
                    if self.immutable(&view.buffer){return Ok(false)}
                    if matches!(receiver,JsVal::Object(dst) if *dst==id) {
                        self.set_prop(receiver, key, value)?;
                        return Ok(true);
                    }
                    if self.own_slot(id, key).is_none() {
                        return Ok(true);
                    }
                }
                ObjectKind::RevokedProxy { .. } => return Err(self.revoked()),
                ObjectKind::Proxy { target, handler } => {
                    let Some(set) = self.trap(handler, "set")? else {
                        id = target;
                        continue;
                    };
                    let ok = self
                        .call_function(
                            set,
                            JsVal::Object(handler),
                            &[
                                JsVal::Object(target),
                                key_arg(key),
                                value.clone(),
                                receiver.clone(),
                            ],
                        )?
                        .to_bool();
                    if ok
                        && let Some(slot) = self.checked_slot(target, key)?
                        && !slot.configurable
                        && if slot.accessor {
                            slot.setter().is_none()
                        } else {
                            !slot.writable && !objects::same_value(&slot.value, &value)
                        }
                    {
                        return Err(self.throw_str("TypeError: invalid proxy set result"));
                    }
                    return Ok(ok);
                }
                _ => {}
            }
            if let Some(slot) = self.own_slot(id, key) {
                if slot.accessor {
                    let Some(setter) = slot.setter() else {
                        return Ok(false);
                    };
                    self.call_function(setter, receiver.clone(), &[value])?;
                    return Ok(true);
                }
                if !slot.writable {
                    return Ok(false);
                }
            } else if let Some(next) = self.heap[id.0].proto() {
                id = next;
                continue;
            }
            let JsVal::Object(dst) = *receiver else {
                return Ok(false);
            };
            // OrdinarySetWithOwnDescriptor queries the receiver and
            // defines only the value when an existing property is present.
            match self.heap[dst.0].kind {
                ObjectKind::RevokedProxy { .. } => return Err(self.revoked()),
                ObjectKind::Proxy { .. } | ObjectKind::ModuleNamespace{..} => {
                    let old = self.checked_slot(dst, key)?;
                    if old.as_ref().is_some_and(|p| p.accessor || !p.writable) {
                        return Ok(false);
                    }
                    let desc = descriptor::Descriptor::data(value, old.is_none());
                    return self.checked_define(dst, key, &desc);
                }
                _ => {
                    if let Some(slot) = self.own_slot(dst, key) {
                        if !slot.writable || slot.accessor {
                            return Ok(false);
                        }
                    } else if !self.heap[dst.0].extensible
                        || matches!(self.heap[dst.0].kind, ObjectKind::TypedArray { .. })
                            && binary::numeric_key(key)
                    {
                        return Ok(false);
                    }
                    if key=="length" && matches!(self.heap[dst.0].kind,ObjectKind::Array(_)){
                        return array::assign_length(self,dst,&value)
                    }
                    if matches!(self.heap[dst.0].kind, ObjectKind::Array(_))
                        && array::set_index(self, dst, key, &value)?
                    {
                        if let Some(slot) = self.heap[dst.0].props.get_mut(key) {
                            slot.value = value
                        }
                    } else if matches!(
                        self.heap[dst.0].kind,
                        ObjectKind::TypedArray { .. }
                            | ObjectKind::Storage { .. }
                            | ObjectKind::DomNode(_)
                            | ObjectKind::DomStyle(_)
                            | ObjectKind::Dataset(_)
                            | ObjectKind::WebUrl(_)
                    ) || dst == self.global_obj
                    {
                        // The prototype chain has already been resolved. Do not
                        // re-enter a forwarding proxy through the receiver.
                        self.write_property(&JsVal::Object(dst), key, value, false, false)?;
                    } else {
                        self.write_data(dst, key, value, false);
                    }
                    return Ok(true);
                }
            }
        }
        Err(self.throw_str("RangeError: prototype chain too deep"))
    }
    pub(super) fn proxy_construct(
        &mut self,
        base: ObjId,
        handler: ObjId,
        args: &[JsVal],
        target: ObjId,
    ) -> Value {
        let Some(trap) = self.trap(handler, "construct")? else {
            return self.construct_with_target(base, args, target);
        };
        let arguments = self.alloc_array(args.to_vec());
        let out = self.call_function(
            trap,
            JsVal::Object(handler),
            &[
                JsVal::Object(base),
                JsVal::Object(arguments),
                JsVal::Object(target),
            ],
        )?;
        if !matches!(out, JsVal::Object(_)) {
            return Err(self.throw_str("TypeError: construct trap must return an object"));
        }
        Ok(out)
    }
}
