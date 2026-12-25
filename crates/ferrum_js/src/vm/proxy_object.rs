//! Proxy internal methods that observe the target's shape. Query invariants
//! *after* calling each trap: the handler may have altered the object.
use super::descriptor::Descriptor;
use super::*;
use std::collections::HashSet;

type ResultOf<T> = Result<T, JsVal>;

fn key_value(k:&str)->JsVal{symbols::key(k)}
fn object_or_null(id: Option<ObjId>) -> JsVal {
    id.map_or(JsVal::Null, JsVal::Object)
}

impl JsRuntime {
    /// SetterThatIgnoresPrototypeProperties. Preserve existing descriptors,
    /// invoke an own setter when present, and honor proxy traps in order.
    pub(crate) fn set_own_or_create(
        &mut self,
        receiver: ObjId,
        home: ObjId,
        key: &str,
        value: JsVal,
    ) -> ResultOf<JsVal> {
        let accepted = if receiver == home {
            false
        } else if self.checked_slot(receiver, key)?.is_some() {
            self.set_through(receiver, key, value, &JsVal::Object(receiver))?
        } else {
            self.checked_define(receiver, key, &Descriptor::data(value, true))?
        };
        if !accepted {
            return Err(self.throw_str("TypeError: cannot assign property"));
        }
        Ok(JsVal::Undefined)
    }
    pub(crate) fn define_captured_stack(&mut self, id: ObjId, value: JsVal) -> ResultOf<()> {
        let desc = Descriptor {
            value: Some(value),
            writable: Some(true),
            enumerable: Some(false),
            configurable: Some(true),
            ..Descriptor::default()
        };
        if !self.checked_define(id, "stack", &desc)? {
            return Err(self.throw_str("TypeError: Cannot redefine property: stack"));
        }
        Ok(())
    }
    fn proxy_pair(&mut self, id: ObjId) -> ResultOf<Option<(ObjId, ObjId)>> {
        match self.heap[id.0].kind {
            ObjectKind::RevokedProxy { .. } => Err(self.revoked()),
            ObjectKind::Proxy { target, handler } => {
                self.check_budget()?;
                Ok(Some((target, handler)))
            }
            _ => Ok(None),
        }
    }
    fn proxy_error(&mut self) -> JsVal {
        self.throw_str("TypeError: invalid proxy trap result")
    }

    pub(super) fn is_extensible(&mut self, id: ObjId) -> ResultOf<bool> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            return Ok(self.heap[id.0].extensible);
        };
        let Some(f) = self.trap(handler, "isExtensible")? else {
            return self.is_extensible(target);
        };
        let v = self
            .call_function(f, JsVal::Object(handler), &[JsVal::Object(target)])?
            .to_bool();
        if v != self.is_extensible(target)? {
            return Err(self.proxy_error());
        }
        Ok(v)
    }
    pub(super) fn prevent_extensions(&mut self, id: ObjId) -> ResultOf<bool> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            if matches!(self.heap[id.0].kind, ObjectKind::Storage { .. }) {return Ok(false)}
            if let ObjectKind::TypedArray { view, .. } = &self.heap[id.0].kind
                && (view.byte_length.is_none()
                    || !view.buffer.is_shared() && self.buffer_limits(&view.buffer).maximum.is_some())
            {
                return Ok(false);
            }
            self.heap[id.0].extensible = false;
            return Ok(true);
        };
        let Some(f) = self.trap(handler, "preventExtensions")? else {
            return self.prevent_extensions(target);
        };
        let v = self
            .call_function(f, JsVal::Object(handler), &[JsVal::Object(target)])?
            .to_bool();
        if v && self.is_extensible(target)? {
            return Err(self.proxy_error());
        }
        Ok(v)
    }
    pub(super) fn object_prototype(&mut self, id: ObjId) -> ResultOf<Option<ObjId>> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            return Ok(self.heap[id.0].proto());
        };
        let Some(f) = self.trap(handler, "getPrototypeOf")? else {
            return self.object_prototype(target);
        };
        let proto = match self.call_function(f, JsVal::Object(handler), &[JsVal::Object(target)])? {
            JsVal::Object(p) => Some(p),
            JsVal::Null => None,
            _ => return Err(self.proxy_error()),
        };
        if !self.is_extensible(target)? && proto != self.object_prototype(target)? {
            return Err(self.proxy_error());
        }
        Ok(proto)
    }
    pub(super) fn update_prototype(&mut self, id: ObjId, proto: Option<ObjId>) -> ResultOf<bool> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            return Ok(self.set_proto(id, proto));
        };
        let Some(f) = self.trap(handler, "setPrototypeOf")? else {
            return self.update_prototype(target, proto);
        };
        let v = self
            .call_function(
                f,
                JsVal::Object(handler),
                &[JsVal::Object(target), object_or_null(proto)],
            )?
            .to_bool();
        if v && !self.is_extensible(target)? && proto != self.object_prototype(target)? {
            return Err(self.proxy_error());
        }
        Ok(v)
    }
    pub(super) fn checked_delete(&mut self, id: ObjId, key: &str) -> ResultOf<bool> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            if crate::events::is_internal_event_field(self, id, key) {
                return Ok(true);
            }
            if matches!(self.heap[id.0].kind,ObjectKind::ModuleNamespace{deferred:Some(_)}){
                self.trigger_deferred(id,Some(key))?;
            }
            return Ok(self.delete_property(id, key));
        };
        let Some(f) = self.trap(handler, "deleteProperty")? else {
            return self.checked_delete(target, key);
        };
        let v = self
            .call_function(
                f,
                JsVal::Object(handler),
                &[JsVal::Object(target), key_value(key)],
            )?
            .to_bool();
        if v && let Some(desc) = self.checked_slot(target, key)?
            && (!desc.configurable || !self.is_extensible(target)?)
        {
            return Err(self.proxy_error());
        }
        Ok(v)
    }
    pub(crate) fn checked_slot(&mut self, id: ObjId, key: &str) -> ResultOf<Option<PropSlot>> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            if crate::events::is_internal_event_field(self, id, key) {
                return Ok(None);
            }
            if key == "prototype" {
                self.materialize_prototype(id);
            }
            if matches!(self.heap[id.0].kind,ObjectKind::ModuleNamespace{..})
                && let Some(value)=self.namespace_value(id,key){
                let mut slot=PropSlot::data(value?);
                slot.configurable=false;
                return Ok(Some(slot));
            }
            match &self.heap[id.0].kind {
                ObjectKind::NodeCollection(c) => {
                    if let Some(i) = array::index(key)
                        && let Some(nid) = c.node_at(&self.doc, i)
                    {
                        let _ = crate::web_apis::wrap_dom_node(self, nid);
                    }
                }
                ObjectKind::NamedNodeMap(n) => {
                    let n = *n;
                    if let Some(i) = array::index(key) {
                        let _ = crate::attributes::by_index(self, n, i);
                    }
                }
                _ => {}
            }
            return Ok(self.own_slot(id, key));
        };
        let Some(f) = self.trap(handler, "getOwnPropertyDescriptor")? else {
            return self.checked_slot(target, key);
        };
        let v = self.call_function(
            f,
            JsVal::Object(handler),
            &[JsVal::Object(target), key_value(key)],
        )?;
        if !matches!(v, JsVal::Undefined | JsVal::Object(_)) {
            return Err(self.proxy_error());
        }
        let old = self.checked_slot(target, key)?;
        let JsVal::Object(d) = v else {
            if let Some(desc) = old
                && (!desc.configurable || !self.is_extensible(target)?)
            {
                return Err(self.proxy_error());
            }
            return Ok(None);
        };
        let extensible = self.is_extensible(target)?;
        let reported = Descriptor::read(self, d)?
            .merge(None, true)
            .expect("complete descriptor");
        let complete = Descriptor::from_slot(&reported);
        if !complete.check_proxy(old.as_ref(), extensible) {
            return Err(self.proxy_error());
        }
        Ok(Some(reported))
    }
    pub(super) fn checked_define(
        &mut self,
        id: ObjId,
        key: &str,
        desc: &Descriptor,
    ) -> ResultOf<bool> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            return self.ordinary_define(id, key, desc);
        };
        let Some(f) = self.trap(handler, "defineProperty")? else {
            return self.checked_define(target, key, desc);
        };
        let own = desc.object(self);
        let ok = self
            .call_function(
                f,
                JsVal::Object(handler),
                &[JsVal::Object(target), key_value(key), own],
            )?
            .to_bool();
        if !ok {
            return Ok(false);
        }
        let old = self.checked_slot(target, key)?;
        if !desc.check_proxy(old.as_ref(), self.is_extensible(target)?) {
            return Err(self.proxy_error());
        }
        Ok(true)
    }
    fn proxy_keys(&mut self, id: ObjId) -> ResultOf<Vec<String>> {
        let Some((target, handler)) = self.proxy_pair(id)? else {
            if self.typed_info(id).is_some_and(|v| v.3 > 2_000_000) {
                return Err(self.throw_str("RangeError: too many indexed properties"));
            }
            return Ok(self.own_keys(&JsVal::Object(id), false, true));
        };
        let Some(f) = self.trap(handler, "ownKeys")? else {
            return self.proxy_keys(target);
        };
        let list = self.call_function(f, JsVal::Object(handler), &[JsVal::Object(target)])?;
        if !matches!(list, JsVal::Object(_)) {
            return Err(self.proxy_error());
        }
        let len = array::length(self, &list)?;
        let mut keys = Vec::with_capacity(len.min(4096));
        for i in 0..len {
            self.check_budget()?;
            let v = self.get_prop(&list, &i.to_string())?;
            match v {
                JsVal::Str(s) => keys.push(symbols::encode_name(s).to_string()),
                JsVal::Symbol(s) => keys.push(s.to_string()),
                _ => return Err(self.proxy_error()),
            }
        }
        let mut unique: HashSet<&str> = keys.iter().map(String::as_str).collect();
        if unique.len() != keys.len() {
            return Err(self.proxy_error());
        }
        let extensible = self.is_extensible(target)?;
        let target_keys = self.proxy_keys(target)?;
        let mut missing = false;
        for k in &target_keys {
            let fixed = self
                .checked_slot(target, k)?
                .is_some_and(|d| !d.configurable);
            if !unique.remove(k.as_str()) && (fixed || !extensible) {
                missing = true;
            }
        }
        if missing || (!extensible && !unique.is_empty()) {
            return Err(self.proxy_error());
        }
        Ok(keys)
    }

    pub(crate) fn checked_keys(
        &mut self,
        v: &JsVal,
        enumerable: bool,
        symbols: bool,
    ) -> ResultOf<Vec<String>> {
        let JsVal::Object(id) = *v else {
            return Ok(self.own_keys(v, enumerable, symbols));
        };
        if !matches!(
            self.heap[id.0].kind,
            ObjectKind::Proxy { .. } | ObjectKind::RevokedProxy { .. }
        ) {
            if self.typed_info(id).is_some_and(|typed| typed.3 > 2_000_000) {
                return Err(self.throw_str("RangeError: too many indexed properties"));
            }
            if matches!(self.heap[id.0].kind,ObjectKind::ModuleNamespace{deferred:Some(_)}){
                self.trigger_deferred(id,None)?;
            }
            let keys=self.own_keys(v,enumerable,symbols);
            if enumerable && matches!(self.heap[id.0].kind,ObjectKind::ModuleNamespace{..}){
                for key in &keys{self.checked_slot(id,key)?;}
            }
            return Ok(keys);
        }
        let mut out = Vec::new();
        for name in self.proxy_keys(id)? {
            if !symbols && name.starts_with("@@") {
                continue;
            }
            if !enumerable || self.checked_slot(id, &name)?.is_some_and(|d| d.enumerable) {
                out.push(name);
            }
        }
        Ok(out)
    }
}

impl JsRuntime {
    pub(crate) fn has_instance(&mut self, ctor: ObjId, v: &JsVal) -> Result<bool, JsVal> {
        if !self.is_callable(ctor) {
            return Ok(false);
        }
        if let ObjectKind::Function(JsFunction::Bound(b)) = &self.heap[ctor.0].kind {
            let target = b.target;
            return self.instance_of(v, &JsVal::Object(target));
        }
        let JsVal::Object(mut obj) = *v else {
            return Ok(false);
        };
        let JsVal::Object(proto) = self.get_prop(&JsVal::Object(ctor), "prototype")? else {
            return Err(self.throw_str("TypeError: invalid constructor prototype"));
        };
        for _ in 0..1024 {
            let Some(p) = self.object_prototype(obj)? else {
                return Ok(false);
            };
            if p == proto {
                return Ok(true);
            }
            obj = p;
        }
        Err(self.throw_str("RangeError: prototype chain too deep"))
    }

    pub(super) fn instance_of(&mut self, item: &JsVal, value: &JsVal) -> Result<bool, JsVal> {
        let JsVal::Object(id) = *value else {
            return Err(self.throw_str("TypeError: invalid instanceof target"));
        };
        let method = self.get_prop(value, "@@hasInstance")?;
        if !method.is_nullish() {
            if let JsVal::Object(f) = method
                && self.is_callable(f)
            {
                return Ok(self
                    .call_function(f, value.clone(), std::slice::from_ref(item))?
                    .to_bool());
            }
            return Err(self.throw_str("TypeError: Symbol.hasInstance is not callable"));
        }
        if !self.is_callable(id) {
            return Err(self.throw_str("TypeError: instanceof target is not callable"));
        }
        self.has_instance(id, item)
    }

    pub(super) fn install_has_instance(&mut self, proto: ObjId) {
        let f = self.alloc_native_fn("[Symbol.hasInstance]", |rt, this, args| {
            let JsVal::Object(id) = this else {
                return Ok(JsVal::Bool(false));
            };
            rt.has_instance(id, args.first().unwrap_or(&JsVal::Undefined))
                .map(JsVal::Bool)
        });
        self.heap[f.0].constructible = false;
        self.heap[f.0].native_length = 1;
        self.heap[proto.0].put(
            "@@hasInstance",
            PropSlot {
                writable: false,
                configurable: false,
                enumerable: false,
                ..PropSlot::data(JsVal::Object(f))
            },
        );
    }
}
