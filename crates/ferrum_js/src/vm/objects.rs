//! JavaScript own property descriptors and integrity levels. All enumeration
//! APIs use one ordering, independent of HashMap iteration order.
use super::descriptor::Descriptor;
use super::*;

pub(super) fn same_value(x: &JsVal, y: &JsVal) -> bool {
    match (x, y) {
        (JsVal::Number(a), JsVal::Number(b)) => {
            a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan()
        }
        _ => x.strict_eq(y),
    }
}
fn prop_key(rt: &mut JsRuntime, value: Option<&JsVal>) -> Result<JsString, JsVal> {
    rt.property_key(value.cloned().unwrap_or(JsVal::Undefined))
}
fn value_of_key(k: String) -> JsVal {symbols::key(&k)}

fn ordered_names(o: &JsObject, enumerable: bool) -> Option<Vec<JsVal>> {
    let mut out = Vec::with_capacity(o.props.len().min(4096));
    let mut previous = 0;
    for (name, slot) in &o.props {
        if (enumerable && !slot.enumerable) || name.starts_with("@@") {
            continue;
        }
        if slot.order < previous || array::index(name).is_some() {
            return None;
        }
        previous = slot.order;
        out.push(if name.starts_with('\0') {
            symbols::key(name)
        } else {
            JsVal::Str(name.clone())
        });
    }
    Some(out)
}

fn require(rt: &mut JsRuntime, args: &[JsVal]) -> Result<ObjId, JsVal> {
    if let Some(&JsVal::Object(id)) = args.first() {
        Ok(id)
    } else {
        Err(rt.throw_str("TypeError: Expected an object"))
    }
}

impl JsRuntime {
    pub(crate) fn own_slot(&self, id: ObjId, k: &str) -> Option<PropSlot> {
        if self.realms.realm_for_global(id).is_some()
            && let Some(value) = self.viewport_value(id, k)
        {
            return Some(PropSlot::data(value));
        }
        let o = &self.heap[id.0];
        if let Some(slot) = self.function_descriptor(id, k) {
            return Some(slot);
        }
        if o.deferred_prototype && k == "prototype" {
            // Metadata queries only. Reads of the actual value materialize
            // the object in lookup_proto_prop, describe and defineProperty.
            return Some(PropSlot {
                enumerable: false,
                configurable: false,
                ..PropSlot::data(JsVal::Undefined)
            });
        }
        // Shaped stores resolve the key through the layout table; the stored
        // key is verified before the slot is trusted.
        let hit = {
            let shape = o.shape_id();
            if shape != 0 {
                match self.shape_slot(shape, k) {
                    Some(idx) => match o.props.small_at(idx as usize) {
                        Some((key, slot)) if &**key == k => Some(slot),
                        _ => o.props.get(k),
                    },
                    None => None,
                }
            } else {
                o.props.get(k)
            }
        };
        if let Some(slot) = hit {
            let mut slot=slot.clone();
            if matches!(o.kind,ObjectKind::Arguments{..})
                && let Some(v)=self.mapped_value(id,k) {
                slot.value=v;
            }
            return Some(slot);
        }
        match &o.kind {
            ObjectKind::Boxed(JsVal::Str(s)) => {
                let value = if k == "length" {
                    JsVal::Number(s.utf16_len() as f64)
                } else {
                    JsVal::Str(JsString::unit(s.units().nth(array::index(k)?)?))
                };
                let mut slot = PropSlot::data(value);
                slot.writable = false;
                slot.configurable = false;
                slot.enumerable = k != "length";
                Some(slot)
            }
            ObjectKind::Array(a) => {
                if k == "length" {
                    let mut slot = PropSlot::data(JsVal::Number(a.len().max(o.sparse_len() as usize) as f64));
                    slot.writable = !o.length_readonly;
                    slot.configurable = false;
                    slot.enumerable = false;
                    return Some(slot);
                }
                let i = array::index(k)?;
                let mut slot = PropSlot::data(a.get(i)?);
                if o.array_holes().binary_search(&i).is_ok() {
                    return None;
                }
                slot.writable = !o.frozen_elements;
                slot.configurable = !o.sealed_elements;
                Some(slot)
            }
            ObjectKind::Dataset(n) => crate::element_maps::data(self, *n, k).map(PropSlot::data),
            ObjectKind::DomClassList(n) | ObjectKind::DomForList(n) => {
                let attr = if matches!(&o.kind, ObjectKind::DomForList(_)) { "for" } else { "class" };
                let i = array::index(k)?;
                let items = crate::element_maps::list_tokens(self, *n, attr);
                let mut slot = PropSlot::data(JsVal::str(items.get(i)?));
                slot.writable = false;
                Some(slot)
            }
            ObjectKind::NodeCollection(c) => {
                let i = array::index(k)?;
                let nid = c.node_at(&self.doc, i)?;
                let mut slot = PropSlot::data(
                    self.dom_wrappers
                        .get(&nid)
                        .copied()
                        .map_or(JsVal::Undefined, JsVal::Object),
                );
                slot.writable = false;
                Some(slot)
            }
            ObjectKind::NamedNodeMap(n) => {
                let i = array::index(k)?;
                let el = self.doc.as_element(*n)?;
                if i >= el.attributes.len() {
                    return None;
                }
                let ns = el.attr_namespace(i).map(str::to_owned);
                let local = el.attr_local_name(i)?.to_owned();
                let mut slot = PropSlot::data(
                    self.attributes
                        .get(&(*n, ns, local))
                        .copied()
                        .map_or(JsVal::Undefined, JsVal::Object),
                );
                slot.writable = false;
                Some(slot)
            }
            ObjectKind::Storage { persistent } => self
                .named_storage_item(id, *persistent, k).map(PropSlot::data),
            ObjectKind::TypedArray { .. } => {
                let i = array::index(k)?;
                let (kind, b, off, len) = self.typed_info(id)?;
                (i < len).then(|| {
                    let mut slot=PropSlot::data(b.element(kind,off,i));
                    if self.immutable(&b){slot.writable=false;slot.configurable=false;}
                    slot
                })
            }
            _ => None,
        }
    }
    pub(super) fn own_keys(
        &self,
        val: &JsVal,
        enumerable_only: bool,
        symbols: bool,
    ) -> Vec<String> {
        if let JsVal::Str(s) = val {
            let mut keys: Vec<_> = (0..s.utf16_len()).map(|i| i.to_string()).collect();
            if !enumerable_only {
                keys.push("length".into())
            }
            return keys;
        }
        let JsVal::Object(mut id) = *val else {
            return Vec::new();
        };
        for _ in 0..64 {
            if let ObjectKind::Proxy { target, .. } = self.heap[id.0].kind {
                id = target
            } else {
                break;
            }
        }
        let event_instance = crate::events::is_event(self, id);
        let o = &self.heap[id.0];
        if matches!(o.kind,ObjectKind::ModuleNamespace{..}){
            let mut keys:Vec<_>=o.props.iter().filter(|(key,slot)|
                (!enumerable_only||slot.enumerable)&&(symbols||!key.starts_with("@@"))
            ).map(|(key,slot)|(slot.order,key.as_ref().to_owned())).collect();
            keys.sort_unstable_by_key(|k|k.0);
            return keys.into_iter().map(|(_,name)|name).collect();
        }
        let mut keys = Vec::new();
        let mut indices = Vec::new();
        let mut names = Vec::new();
        let mut syms = Vec::new();
        if self.realms.realm_for_global(id).is_some() {
            let count = crate::realms::window_frame_count(self, id);
            for i in 0..count {
                let s = i.to_string();
                if !o.props.contains_key(s.as_str()) {
                    keys.push(s);
                }
            }
        }
        if !enumerable_only {
            for key in ["length", "name"] {
                if let Some(order) = o.deferred_key(key) {
                    names.push((order, key));
                }
            }
            if o.deferred_prototype {
                names.push((2, "prototype"));
            }
        }
        let indexed = match &o.kind {
            ObjectKind::Storage { persistent } => {
                let mut keys = self.storage_keys(*persistent);
                keys.retain(|key| self.storage_visible(id,key));
                if symbols {
                    let mut sym:Vec<_>=o.props.iter().filter(|(k,d)|k.starts_with("@@")&&(!enumerable_only||d.enumerable))
                        .map(|(k,d)|(d.order,k.to_string())).collect();
                    sym.sort_by_key(|(n,_)|*n);
                    keys.extend(sym.into_iter().map(|(_,k)|k));
                }
                return keys
            }
            ObjectKind::Dataset(n) => return crate::element_maps::data_keys(self, *n),
            ObjectKind::DomClassList(n) => Some(crate::element_maps::list_tokens(self, *n, "class").len()),
            ObjectKind::DomForList(n) => Some(crate::element_maps::list_tokens(self, *n, "for").len()),
            ObjectKind::NodeCollection(c) => Some(c.len(&self.doc)),
            ObjectKind::NamedNodeMap(n) => {
                Some(self.doc.as_element(*n).map_or(0, |e| e.attributes.len()))
            }
            ObjectKind::Array(a) => Some(a.len()),
            ObjectKind::Boxed(JsVal::Str(s)) => Some(s.utf16_len()),
            ObjectKind::TypedArray { .. } => Some(self.typed_info(id).map_or(0, |t| t.3)),
            _ => None,
        };
        if let Some(len) = indexed {
            for i in 0..len {
                if o.array_holes().binary_search(&i).is_ok() {
                    continue;
                }
                let k = i.to_string();
                if enumerable_only && o.props.get(&k).is_some_and(|s| !s.enumerable) {
                    continue;
                }
                keys.push(k);
            }

        }
        for (k, s) in &o.props {
            if event_instance && crate::events::is_internal_event_field(self, id, k) {
                continue;
            }
            if enumerable_only && !s.enumerable {
                continue;
            }
            if let Some(i) = array::index(k) {
                if indexed.is_none_or(|n|i>=n) {
                    indices.push((i, k));
                }
            } else if k.starts_with("@@") {
                if symbols {
                    syms.push((s.order, k.as_ref()));
                }
            } else {
                names.push((s.order, k.as_ref()));
            }
        }
        indices.sort_unstable_by_key(|p| p.0);
        names.sort_unstable_by_key(|p| p.0);
        syms.sort_unstable_by_key(|p| p.0);
        keys.extend(indices.into_iter().map(|(_, k)| k.as_ref().to_owned()));
        if !enumerable_only && matches!(o.kind, ObjectKind::Array(_) | ObjectKind::Boxed(JsVal::Str(_))) {
            keys.push("length".into());
        }
        keys.extend(names.into_iter().chain(syms).map(|(_, k)| k.to_owned()));
        keys
    }

    // Object.keys and Object.getOwnPropertyNames need a fresh array, but the
    // immutable JS strings in a property table can be shared with that array.
    // The general enumerator still handles indices, exotic objects, proxies
    // and tables whose storage order changed after a deletion.
    pub(super) fn string_key_values(
        &mut self,
        value: &JsVal,
        enumerable: bool,
    ) -> Result<Vec<JsVal>, JsVal> {
        if let JsVal::Object(id) = value {
            let o = &self.heap[id.0];
            if let ObjectKind::Array(items) = &o.kind
                && o.props.is_empty()
                && !o.has_holes()
            {
                let mut out = Vec::with_capacity(items.len() + usize::from(!enumerable));
                out.extend((0..items.len()).map(|i| JsVal::Str(JsString::index(i as u32))));
                if !enumerable {
                    out.push(JsVal::str("length"));
                }
                return Ok(out);
            }
            if matches!(o.kind, ObjectKind::Ordinary)
                && self.realms.realm_for_global(*id).is_none()
                && !crate::events::is_event(self, *id)
                && let Some(keys) = ordered_names(o, enumerable)
            {
                return Ok(keys);
            }
        }
        Ok(self
            .checked_keys(value, enumerable, false)?
            .into_iter()
            .map(value_of_key)
            .collect())
    }

    pub fn enumerable_keys(&self, val: &JsVal) -> Vec<String> {
        self.own_keys(val, true, false)
    }
    pub(super) fn set_proto(&mut self, id: ObjId, p: Option<ObjId>) -> bool {
        if self.heap[id.0].proto() == p {
            return true;
        }
        if id == self.object_proto || !self.heap[id.0].extensible {
            return false;
        }
        self.dom_version = self.dom_version.wrapping_add(1);
        let mut cur = p;
        for _ in 0..256 {
            let Some(oid) = cur else {
                self.heap[id.0].set_proto(p);
                return true;
            };
            if oid == id {
                return false;
            }
            if matches!(
                self.heap[oid.0].kind,
                ObjectKind::Proxy { .. } | ObjectKind::RevokedProxy { .. }
            ) {
                self.heap[id.0].set_proto(p);
                return true;
            }
            cur = self.heap[oid.0].proto();
        }
        false
    }
    pub(super) fn can_set(&self, id: ObjId, key: &str) -> bool {
        let o = &self.heap[id.0];
        if let ObjectKind::Array(a) = &o.kind
            && let Some(i) = array::index(key)
            && i >= a.len().max(o.sparse_len() as usize)
            && o.length_readonly
        {
            return false;
        }
        let mut cur = Some(id);
        for _ in 0..64 {
            let Some(oid) = cur else { break };
            if matches!(
                self.heap[oid.0].kind,
                ObjectKind::Proxy { .. } | ObjectKind::RevokedProxy { .. }
            ) {
                return true;
            }
            if matches!(self.heap[oid.0].kind, ObjectKind::TypedArray { .. })
                && binary::numeric_key(key)
            {
                return true;
            }
            if let Some(slot) = self.own_slot(oid, key) {
                if slot.accessor {
                    return slot.setter().is_some();
                }
                return slot.writable && (oid == id || o.extensible);
            }
            cur = self.heap[oid.0].proto();
        }
        o.extensible
    }

    pub fn define_own_property_from_desc(
        &mut self,
        id: ObjId,
        key: &str,
        desc: ObjId,
    ) -> Result<(), JsVal> {
        if self.define_property(id, key, desc)? {
            Ok(())
        } else {
            Err(self.throw_str(format!("TypeError: Cannot define property {key}")))
        }
    }
    fn define_property(&mut self, id: ObjId, k: &str, desc: ObjId) -> Result<bool, JsVal> {
        let descriptor = Descriptor::read(self, desc)?;
        self.checked_define(id, k, &descriptor)
    }
    pub(crate) fn ordinary_define_from_desc(
        &mut self,
        target: ObjId,
        k: &str,
        desc: ObjId,
    ) -> Result<bool, JsVal> {
        let descriptor = Descriptor::read(self, desc)?;
        self.ordinary_define(target, k, &descriptor)
    }
    pub(crate) fn own_property_descriptor_obj(&mut self, target: ObjId, k: &str) -> Option<JsVal> {
        let slot = self.own_slot(target, k)?;
        Some(Descriptor::from_slot(&slot).object(self))
    }
    pub(super) fn ordinary_define(
        &mut self,
        id: ObjId,
        k: &str,
        d: &Descriptor,
    ) -> Result<bool, JsVal> {
        if self.heap[id.0].dom_proto {
            self.dom_version = self.dom_version.wrapping_add(1);
        }
        if let ObjectKind::Storage { persistent } = self.heap[id.0].kind
            && !k.starts_with("@@")
        {
            if d.accessor() || (d.value.is_none() && d.writable.is_none()) {
                return Ok(false);
            }
            self.write_storage_item(id, persistent, k, d.value.as_ref().unwrap_or(&JsVal::Undefined))?;
            return Ok(true);
        }
        if matches!(self.heap[id.0].kind, ObjectKind::TypedArray { .. }) && binary::numeric_key(k) {
            if let ObjectKind::TypedArray{view,..}=&self.heap[id.0].kind && self.immutable(&view.buffer) {
                let Some(old)=self.own_slot(id,k) else{return Ok(false)};
                return Ok(d.merge(Some(&old),false).is_some())
            }
            if d.accessor()
                || d.enumerable == Some(false)
                || d.configurable == Some(false)
                || d.writable == Some(false)
                || !array::index(k).is_some_and(|i| self.typed_info(id).is_some_and(|v| i < v.3))
            {
                return Ok(false);
            }
            if let Some(value) = &d.value {
                self.set_prop(&JsVal::Object(id), k, value.clone())?;
            }
            return Ok(true);
        }
        if k == "prototype" {
            self.materialize_prototype(id);
        }
        if k=="length" && matches!(self.heap[id.0].kind,ObjectKind::Array(_)){
            return array::define_length(self,id,d)
        }
        let prior = if crate::events::is_internal_event_field(self, id, k) {
            None
        } else {
            self.own_slot(id, k)
        };
        let obj = &self.heap[id.0];
        if matches!(obj.kind,ObjectKind::ModuleNamespace{..}) && !k.starts_with("@@"){
            let Some(current)=self.namespace_value(id,k) else{return Ok(false)};
            let value=current?;
            return Ok(d.configurable!=Some(true)&&d.enumerable!=Some(false)&&!d.accessor()
                &&d.writable!=Some(false)&&d.value.as_ref().is_none_or(|v|same_value(v,&value)));
        }
        let Some(slot) = d.merge(prior.as_ref(), obj.extensible) else {
            return Ok(false);
        };
        if let ObjectKind::Array(a) = &obj.kind {
            if let Some(i) = array::index(k) {
                if i >= a.len().max(obj.sparse_len() as usize) && obj.length_readonly {
                    return Ok(false);
                }
                array::set_index(self, id, k, &slot.value)?;
            }
        }
        if matches!(self.heap[id.0].kind,ObjectKind::Arguments{..}) {
            self.update_mapping(id,k,d.value.as_ref(),d.accessor() || d.writable==Some(false));
        }
        if let Some(target_env) = self.realms.global_env_for_obj(id)
            && self.envs[target_env.0].bindings.get(k).is_some_and(|b| !b.lexical)
        {
            // The object environment reads the new descriptor directly.
            // Never discard an independent global let/const binding.
            self.envs[target_env.0].bindings.remove(k);
        }
        self.heap[id.0].put(k, slot);
        crate::events::note_defined_property(self, k);
        if crate::events::is_event(self, id) {
            crate::events::expose_event_field(self, id, k);
        }
        Ok(true)
    }
    fn describe(&mut self, v: &JsVal, k: &str) -> Result<JsVal, JsVal> {
        if let JsVal::Object(o) = v
            && crate::events::is_internal_event_field(self, *o, k)
        {
            return Ok(JsVal::Undefined);
        }
        let slot = match v {
            JsVal::Object(o) => self.checked_slot(*o, k)?,
            JsVal::Str(s) => {
                if k == "length" {
                    Some(PropSlot {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                        ..PropSlot::data(JsVal::Number(s.utf16_len() as f64))
                    })
                } else {
                    array::index(k)
                        .and_then(|i| s.units().nth(i))
                        .map(|c| PropSlot {
                            writable: false,
                            configurable: false,
                            ..PropSlot::data(JsVal::Str(JsString::unit(c)))
                        })
                }
            }
            _ => None,
        };
        Ok(slot.map_or(JsVal::Undefined, |d| Descriptor::from_slot(&d).object(self)))
    }
    fn checked_integrity(&mut self, v: &JsVal, freeze: bool) -> Result<bool, JsVal> {
        if let JsVal::Object(id) = v
            && matches!(
                self.heap[id.0].kind,
                ObjectKind::Proxy { .. } | ObjectKind::RevokedProxy { .. }
            )
        {
            if self.is_extensible(*id)? {
                return Ok(false);
            }
            for key in self.checked_keys(v, false, true)? {
                if self
                    .checked_slot(*id, &key)?
                    .is_some_and(|d| d.configurable || freeze && !d.accessor && d.writable)
                {
                    return Ok(false);
                }
            }
            Ok(true)
        } else {
            Ok(self.integrity(v, freeze))
        }
    }
    fn integrity(&self, v: &JsVal, freeze: bool) -> bool {
        let JsVal::Object(id) = v else { return true };
        let obj = &self.heap[id.0];
        if obj.extensible || obj.deferred_keys != 0 || freeze && obj.deferred_prototype {
            return false;
        }
        if let ObjectKind::Array(a) = &obj.kind {
            if freeze && !obj.length_readonly {
                return false;
            }
            if (!obj.sealed_elements || freeze && !obj.frozen_elements)
                && a.len() > obj.array_holes().len()
            {
                let fixed = obj
                    .props
                    .keys()
                    .filter(|s| array::index(s).is_some())
                    .count();
                if fixed < a.len() - obj.array_holes().len() {
                    return false;
                }
            }
        }
        if self.typed_info(*id).is_some_and(|v| v.3 > 0 && !self.immutable(&v.1)) {
            return false;
        }
        let event = crate::events::is_event(self, *id);
        obj.props
            .iter()
            .filter(|(k, _)| {
                !event || !crate::events::is_internal_event_field(self, *id, k)
            })
            .all(|(_, slot)| {
                !slot.configurable && (!freeze || slot.accessor || !slot.writable)
            })
    }
    pub(crate) fn lock_properties(&mut self, args: &[JsVal], freeze: bool) -> Result<JsVal, JsVal> {
        let value = args.first().cloned().unwrap_or(JsVal::Undefined);
        if let JsVal::Object(o) = value {
            if matches!(
                self.heap[o.0].kind,
                ObjectKind::Proxy { .. } | ObjectKind::RevokedProxy { .. } | ObjectKind::Arguments { .. } | ObjectKind::ModuleNamespace { .. } | ObjectKind::Storage { .. }
            ) {
                if !self.prevent_extensions(o)? {
                    return Err(self.throw_str("TypeError: cannot prevent extensions"));
                }
                for k in self.checked_keys(&value, false, true)? {
                    let mut desc = Descriptor {
                        configurable: Some(false),
                        ..Descriptor::default()
                    };
                    if freeze {
                        let Some(old) = self.checked_slot(o, &k)? else {
                            continue;
                        };
                        if !old.accessor {
                            desc.writable = Some(false);
                        }
                    }
                    if !self.checked_define(o, &k, &desc)? {
                        return Err(self.throw_str("TypeError: cannot lock property"));
                    }
                }
                return Ok(value);
            }
            for key in ["length", "name"] {
                if let Some(slot) = self.function_descriptor(o, key) {
                    self.heap[o.0].put(key, slot);
                }
            }
            if freeze {
                self.materialize_prototype(o);
            }
            if !self.prevent_extensions(o)? {
                return Err(self.throw_str("TypeError: cannot prevent extensions"));
            }
            let elements = self.typed_info(o).is_some_and(|v| v.3 > 0 && !self.immutable(&v.1));
            let obj = &mut self.heap[o.0];
            if elements {
                return Err(self.throw_str(if freeze {
                    "TypeError: Cannot freeze array buffer views with elements"
                } else {
                    "TypeError: Cannot seal array buffer views with elements"
                }));
            }
            obj.sealed_elements = true;
            obj.frozen_elements |= freeze;
            obj.length_readonly |= freeze;
            obj.props.for_each_mut(|slot| {
                slot.configurable = false;
                if freeze && !slot.accessor {
                    slot.writable = false;
                }
            });
        }
        Ok(value)
    }
}

fn has(
    rt: &mut JsRuntime,
    this: &JsVal,
    arg: Option<&JsVal>,
    enumerable: bool,
) -> Result<JsVal, JsVal> {
    let key = prop_key(rt, arg)?;
    if this.is_nullish() {
        return Err(rt.throw_str("TypeError: Cannot convert null or undefined to object"));
    }
    let result = match this {
        JsVal::Object(id)
            if crate::events::is_internal_event_field(rt, *id, &key) =>
        {
            false
        }
        JsVal::Object(id) => rt
            .checked_slot(*id, &key)?
            .is_some_and(|slot| !enumerable || slot.enumerable),
        JsVal::Str(s) => {
            (!enumerable && &*key == "length")
                || array::index(&key).is_some_and(|i| s.units().nth(i).is_some())
        }
        _ => false,
    };
    Ok(JsVal::Bool(result))
}
fn describe(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = args.first().unwrap_or(&JsVal::Undefined);
    if value.is_nullish() {
        return Err(rt.throw_str("TypeError: Missing descriptor target"));
    }
    let key = prop_key(rt, args.get(1))?;
    rt.describe(value, &key)
}
fn new_prototype(rt: &mut JsRuntime, arg: Option<&JsVal>) -> Result<Option<ObjId>, JsVal> {
    match arg {
        Some(JsVal::Object(id)) => Ok(Some(*id)),
        Some(JsVal::Null) => Ok(None),
        _ => Err(rt.throw_str("TypeError: Object prototype must be an object or null")),
    }
}
fn set_properties(rt: &mut JsRuntime, id: ObjId, props: &JsVal) -> Result<(), JsVal> {
    let mut entries = Vec::new();
    if props.is_nullish() {
        return Err(rt.throw_str("TypeError: property descriptors missing"));
    }
    for key in rt.checked_keys(props, false, true)? {
        if matches!(props, JsVal::Str(_)) && key == "length" {
            continue;
        }
        if let JsVal::Object(o) = props
            && !rt.checked_slot(*o, &key)?.is_some_and(|d| d.enumerable)
        {
            continue;
        }
        let JsVal::Object(desc) = rt.get_prop(props, &key)? else {
            return Err(rt.throw_str("TypeError: Expected a descriptor"));
        };
        entries.push((key, Descriptor::read(rt, desc)?));
    }
    for (k, desc) in entries {
        if !rt.checked_define(id, &k, &desc)? {
            return Err(rt.throw_str("TypeError: cannot define property"));
        }
    }
    Ok(())
}

fn receiver(rt: &mut JsRuntime, value: JsVal) -> Result<ObjId, JsVal> {
    if value.is_nullish() {
        return Err(rt.throw_str("TypeError: object receiver required"));
    }
    let JsVal::Object(id) = primitives::object(rt, JsVal::Undefined, &[value])? else {
        unreachable!()
    };
    Ok(id)
}
fn lookup_accessor(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    getter: bool,
) -> Result<JsVal, JsVal> {
    let mut id = receiver(rt, this)?;
    let key = prop_key(rt, args.first())?;
    for _ in 0..256 {
        if let Some(slot) = rt.checked_slot(id, &key)? {
            let fun = if getter { slot.getter() } else { slot.setter() };
            return Ok(fun.map_or(JsVal::Undefined, JsVal::Object));
        }
        let Some(next) = rt.object_prototype(id)? else {
            return Ok(JsVal::Undefined);
        };
        id = next;
    }
    Err(rt.throw_str("RangeError: prototype chain too deep"))
}
fn define_accessor(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    getter: bool,
) -> Result<JsVal, JsVal> {
    let id = receiver(rt, this)?;
    let Some(JsVal::Object(func)) = args.get(1) else {
        return Err(rt.throw_str("TypeError: expected accessor function"));
    };
    if !rt.is_callable(*func) {
        return Err(rt.throw_str("TypeError: invalid accessor function"));
    }
    let key = prop_key(rt, args.first())?;
    let desc = Descriptor {
        enumerable: Some(true),
        configurable: Some(true),
        get: getter.then_some(Some(*func)),
        set: (!getter).then_some(Some(*func)),
        ..Default::default()
    };
    if !rt.checked_define(id, &key, &desc)? {
        return Err(rt.throw_str("TypeError: cannot define accessor"));
    }
    Ok(JsVal::Undefined)
}
fn legacy(rt: &mut JsRuntime, proto: ObjId) {
    rt.set_native_method(proto, "__lookupGetter__", |rt, this, args| {
        lookup_accessor(rt, this, args, true)
    });
    rt.set_native_method(proto, "__lookupSetter__", |rt, this, args| {
        lookup_accessor(rt, this, args, false)
    });
    rt.set_native_method(proto, "__defineGetter__", |rt, this, args| {
        define_accessor(rt, this, args, true)
    });
    rt.set_native_method(proto, "__defineSetter__", |rt, this, args| {
        define_accessor(rt, this, args, false)
    });
    let get = rt.alloc_native_fn("get __proto__", |rt, this, _| {
        let id = receiver(rt, this)?;
        Ok(rt.object_prototype(id)?.map_or(JsVal::Null, JsVal::Object))
    });
    let set = rt.alloc_native_fn("set __proto__", |rt, this, args| {
        if this.is_nullish() {
            return Err(rt.throw_str("TypeError: invalid prototype receiver"));
        }
        let JsVal::Object(id) = this else {
            return Ok(JsVal::Undefined);
        };
        let p = match args.first() {
            Some(JsVal::Object(p)) => Some(*p),
            Some(JsVal::Null) => None,
            _ => return Ok(JsVal::Undefined),
        };
        if !rt.update_prototype(id, p)? {
            return Err(rt.throw_str("TypeError: cannot set prototype"));
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[get.0].constructible = false;
    rt.heap[set.0].constructible = false;
    rt.heap[set.0].native_length = 1;
    rt.heap[proto.0].accessor("__proto__", get, true, false);
    rt.heap[proto.0].accessor("__proto__", set, false, false);
}

pub(super) fn install(rt: &mut JsRuntime, c: ObjId) {
    let proto = rt.object_proto;
    legacy(rt, proto);
    rt.set_native_method(proto, "hasOwnProperty", |rt, this, args| {
        has(rt, &this, args.first(), false)
    });
    rt.set_native_method(proto, "propertyIsEnumerable", |rt, this, args| {
        has(rt, &this, args.first(), true)
    });
    rt.set_native_method(c, "hasOwn", |rt, _, args| {
        if args.first().is_none_or(JsVal::is_nullish) {
            return Err(rt.throw_str("TypeError: Cannot convert null or undefined to object"));
        }
        has(
            rt,
            args.first().unwrap_or(&JsVal::Undefined),
            args.get(1),
            false,
        )
    });
    rt.set_native_method(c, "getOwnPropertyDescriptors", |rt, _, args| {
        let v = args.first().unwrap_or(&JsVal::Undefined);
        if v.is_nullish() {
            return Err(rt.throw_str("TypeError: Missing target"));
        }
        let out = rt.alloc_plain_obj();
        for key in rt.checked_keys(v, false, true)? {
            let d = rt.describe(v, &key)?;
            if !matches!(d, JsVal::Undefined) {
                rt.set_prop_raw(out, &key, d);
            }
        }
        Ok(JsVal::Object(out))
    });
    rt.set_native_method(c, "getOwnPropertyNames", |rt, _, args| {
        let v = args.first().unwrap_or(&JsVal::Undefined);
        if v.is_nullish() {
            return Err(rt.throw_str("TypeError: Missing target"));
        }
        let keys = rt.string_key_values(v, false)?;
        Ok(JsVal::Object(rt.alloc_array(keys)))
    });
    rt.set_native_method(c, "getOwnPropertySymbols", |rt, _, args| {
        let v = args.first().unwrap_or(&JsVal::Undefined);
        if v.is_nullish() {
            return Err(rt.throw_str("TypeError: Missing target"));
        }
        let keys = rt
            .checked_keys(v, false, true)?
            .into_iter()
            .filter(|k| k.starts_with("@@"))
            .map(JsVal::symbol)
            .collect();
        Ok(JsVal::Object(rt.alloc_array(keys)))
    });
    rt.set_native_method(c, "getOwnPropertyDescriptor", describe);
    rt.set_native_method(c, "create", |rt, _, args| {
        let p = new_prototype(rt, args.first())?;
        let id = rt.alloc_obj(p, ObjectKind::Ordinary);
        if let Some(props) = args.get(1)
            && !matches!(props, JsVal::Undefined)
        {
            set_properties(rt, id, props)?;
        }
        Ok(JsVal::Object(id))
    });
    rt.set_native_method(c, "defineProperty", |rt, _, args| {
        let id = require(rt, args)?;
        let key = prop_key(rt, args.get(1))?;
        let Some(&JsVal::Object(desc)) = args.get(2) else {
            return Err(rt.throw_str("TypeError: Expected a descriptor"));
        };
        rt.define_own_property_from_desc(id, &key, desc)?;
        Ok(JsVal::Object(id))
    });
    rt.set_native_method(c, "defineProperties", |rt, _, args| {
        let id = require(rt, args)?;
        let v = args.get(1).unwrap_or(&JsVal::Undefined);
        if v.is_nullish() {
            return Err(rt.throw_str("TypeError: Expected property descriptors"));
        }
        set_properties(rt, id, v)?;
        Ok(JsVal::Object(id))
    });
    rt.set_native_method(c, "setPrototypeOf", |rt, _, args| {
        let v = args.first().cloned().unwrap_or(JsVal::Undefined);
        let p = new_prototype(rt, args.get(1))?;
        if v.is_nullish() {
            return Err(rt.throw_str("TypeError: Invalid prototype target"));
        }
        if let JsVal::Object(id) = v
            && !rt.update_prototype(id, p)?
        {
            return Err(rt.throw_str("TypeError: Cannot set prototype"));
        }
        Ok(v)
    });
    rt.set_native_method(c, "freeze", |rt, _, args| rt.lock_properties(args, true));
    rt.set_native_method(c, "seal", |rt, _, args| rt.lock_properties(args, false));
    rt.set_native_method(c, "preventExtensions", |rt, _, args| {
        if let Some(JsVal::Object(o)) = args.first()
            && !rt.prevent_extensions(*o)?
        {
            return Err(rt.throw_str("TypeError: cannot prevent extensions"));
        }
        Ok(args.first().cloned().unwrap_or(JsVal::Undefined))
    });
    rt.set_native_method(c, "isFrozen", |rt, _, args| {
        rt.checked_integrity(args.first().unwrap_or(&JsVal::Undefined), true)
            .map(JsVal::Bool)
    });
    rt.set_native_method(c, "isSealed", |rt, _, args| {
        rt.checked_integrity(args.first().unwrap_or(&JsVal::Undefined), false)
            .map(JsVal::Bool)
    });
    rt.set_native_method(c, "isExtensible", |rt, _, args| {
        Ok(JsVal::Bool(if let Some(JsVal::Object(id)) = args.first() {
            rt.is_extensible(*id)?
        } else {
            false
        }))
    });
    rt.set_native_method(c, "is", |_, _, args| {
        Ok(JsVal::Bool(same_value(
            args.first().unwrap_or(&JsVal::Undefined),
            args.get(1).unwrap_or(&JsVal::Undefined),
        )))
    });
    rt.set_native_method(c, "fromEntries", from_entries);
    rt.set_native_method(c, "groupBy", group_by);
}
pub(super) fn reflect(rt: &mut JsRuntime, r: ObjId) {
    rt.set_native_method(r, "getOwnPropertyDescriptor", |rt, this, args| {
        require(rt, args)?;
        describe(rt, this, args)
    });
    rt.set_native_method(r, "defineProperty", |rt, _, args| {
        let id = require(rt, args)?;
        let key = prop_key(rt, args.get(1))?;
        let Some(&JsVal::Object(d)) = args.get(2) else {
            return Err(rt.throw_str("TypeError: Expected a descriptor"));
        };
        Ok(JsVal::Bool(rt.define_property(id, &key, d)?))
    });
    rt.set_native_method(r, "ownKeys", |rt, _, args| {
        let id = require(rt, args)?;
        let keys = rt
            .checked_keys(&JsVal::Object(id), false, true)?
            .into_iter()
            .map(value_of_key)
            .collect();
        Ok(JsVal::Object(rt.alloc_array(keys)))
    });
    rt.set_native_method(r, "deleteProperty", |rt, _, args| {
        let o = require(rt, args)?;
        let k = prop_key(rt, args.get(1))?;
        rt.checked_delete(o, &k).map(JsVal::Bool)
    });
    rt.set_native_method(r, "isExtensible", |rt, _, args| {
        let id = require(rt, args)?;
        rt.is_extensible(id).map(JsVal::Bool)
    });
    rt.set_native_method(r, "preventExtensions", |rt, _, args| {
        let id = require(rt, args)?;
        rt.prevent_extensions(id).map(JsVal::Bool)
    });
    rt.set_native_method(r, "getPrototypeOf", |rt, _, args| {
        let id = require(rt, args)?;
        Ok(rt
            .object_prototype(id)?
            .map(JsVal::Object)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(r, "setPrototypeOf", |rt, _, args| {
        let id = require(rt, args)?;
        let p = new_prototype(rt, args.get(1))?;
        rt.update_prototype(id, p).map(JsVal::Bool)
    });
}

fn group_by(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let source = args.first().unwrap_or(&JsVal::Undefined);
    if source.is_nullish() {
        return Err(rt.throw_str("TypeError: object required"));
    }
    let Some(&JsVal::Object(callback)) = args
        .get(1)
        .filter(|v| matches!(v,JsVal::Object(o) if rt.is_callable(*o)))
    else {
        return Err(rt.throw_str("TypeError: groupBy expects a callback"));
    };
    let out = rt.alloc_obj(None, ObjectKind::Ordinary);
    iteration::each(rt, source, |rt, v, i| {
        let key = rt.call_function(
            callback,
            JsVal::Undefined,
            &[v.clone(), JsVal::Number(i as f64)],
        )?;
        let k = rt.property_key(key)?;
        let bucket = if let Some(JsVal::Object(a)) = rt.heap[out.0].props.get(&k).map(|d| &d.value)
        {
            *a
        } else {
            let a = rt.alloc_array(Vec::new());
            rt.set_prop_raw(out, &k, JsVal::Object(a));
            a
        };
        let ObjectKind::Array(values) = &mut rt.heap[bucket.0].kind else {
            unreachable!()
        };
        values.push_value(v);
        Ok(())
    })?;
    Ok(JsVal::Object(out))
}
fn from_entries(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let out = rt.alloc_plain_obj();
    iteration::each(
        rt,
        args.first().unwrap_or(&JsVal::Undefined),
        |rt, pair, _| {
            if !matches!(pair, JsVal::Object(_)) {
                return Err(rt.throw_str("TypeError: expected a key-value pair"));
            }
            let name = rt.get_prop(&pair, "0")?;
            let v = rt.get_prop(&pair, "1")?;
            let k = rt.property_key(name)?;
            rt.set_prop_raw(out, &k, v);
            Ok(())
        },
    )?;
    Ok(JsVal::Object(out))
}
