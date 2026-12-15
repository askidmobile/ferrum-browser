//! Property descriptor conversion and compatibility checks. Missing fields
//! are distinct from fields explicitly set to undefined. Neither proxy
//! delegation nor defineProperties may call the descriptor getters twice.
use super::*;

#[derive(Clone, Default)]
pub(super) struct Descriptor {
    pub value: Option<JsVal>,
    pub writable: Option<bool>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
    pub get: Option<Option<ObjId>>,
    pub set: Option<Option<ObjId>>,
}

impl Descriptor {
    pub fn data(value: JsVal, new: bool) -> Self {
        Self {
            value: Some(value),
            writable: new.then_some(true),
            enumerable: new.then_some(true),
            configurable: new.then_some(true),
            ..Self::default()
        }
    }
    pub fn accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }
    fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }

    pub fn read(rt: &mut JsRuntime, id: ObjId) -> Result<Self, JsVal> {
        fn field(rt: &mut JsRuntime, id: ObjId, key: &str) -> Result<Option<JsVal>, JsVal> {
            if !rt.has_property(id, key)? {
                return Ok(None);
            }
            rt.get_prop(&JsVal::Object(id), key).map(Some)
        }
        fn method(
            rt: &mut JsRuntime,
            id: ObjId,
            key: &str,
        ) -> Result<Option<Option<ObjId>>, JsVal> {
            match field(rt, id, key)? {
                None => Ok(None),
                Some(JsVal::Undefined) => Ok(Some(None)),
                Some(JsVal::Object(f)) if rt.is_callable(f) => Ok(Some(Some(f))),
                _ => Err(rt.throw_str("TypeError: invalid getter or setter")),
            }
        }
        let desc = Self {
            enumerable: field(rt, id, "enumerable")?.map(|v| v.to_bool()),
            configurable: field(rt, id, "configurable")?.map(|v| v.to_bool()),
            value: field(rt, id, "value")?,
            writable: field(rt, id, "writable")?.map(|v| v.to_bool()),
            get: method(rt, id, "get")?,
            set: method(rt, id, "set")?,
        };
        if desc.accessor() && desc.is_data() {
            return Err(rt.throw_str("TypeError: cannot mix accessors and data properties"));
        }
        Ok(desc)
    }
    pub fn from_slot(slot: &PropSlot) -> Self {
        let mut d = Self {
            enumerable: Some(slot.enumerable),
            configurable: Some(slot.configurable),
            ..Self::default()
        };
        if slot.accessor {
            d.get = Some(slot.getter());
            d.set = Some(slot.setter());
        } else {
            d.value = Some(slot.value.clone());
            d.writable = Some(slot.writable);
        }
        d
    }
    pub fn object(&self, rt: &mut JsRuntime) -> JsVal {
        let id = rt.alloc_plain_obj();
        if let Some(v) = &self.value {
            rt.set_prop_raw(id, "value", v.clone());
        }
        if let Some(w) = self.writable {
            rt.set_prop_raw(id, "writable", JsVal::Bool(w));
        }
        if let Some(g) = self.get {
            rt.set_prop_raw(id, "get", g.map_or(JsVal::Undefined, JsVal::Object));
        }
        if let Some(s) = self.set {
            rt.set_prop_raw(id, "set", s.map_or(JsVal::Undefined, JsVal::Object));
        }
        if let Some(b) = self.enumerable {
            rt.set_prop_raw(id, "enumerable", JsVal::Bool(b));
        }
        if let Some(b) = self.configurable {
            rt.set_prop_raw(id, "configurable", JsVal::Bool(b));
        }
        JsVal::Object(id)
    }

    /// ValidateAndApplyPropertyDescriptor, with application left to the
    /// caller so the same logic can check a proxy's reported descriptor.
    pub fn merge(&self, prior: Option<&PropSlot>, extensible: bool) -> Option<PropSlot> {
        if prior.is_none() && !extensible {
            return None;
        }
        let mut slot = prior.cloned().unwrap_or_else(|| PropSlot {
            enumerable: false,
            writable: false,
            configurable: false,
            ..PropSlot::data(JsVal::Undefined)
        });
        if (self.accessor() && !slot.accessor) || (self.is_data() && slot.accessor) {
            slot.accessor = self.accessor();
            slot.functions = None;
            slot.value = JsVal::Undefined;
            slot.writable = false;
        }
        if let Some(v) = &self.value {
            slot.value = v.clone();
        }
        if let Some(b) = self.writable {
            slot.writable = b;
        }
        if let Some(b) = self.enumerable {
            slot.enumerable = b;
        }
        if let Some(b) = self.configurable {
            slot.configurable = b;
        }
        if let Some(f) = self.get {
            slot.set_getter(f);
        }
        if let Some(f) = self.set {
            slot.set_setter(f);
        }
        if let Some(old) = prior
            && !old.configurable
        {
            if slot.configurable
                || old.enumerable != slot.enumerable
                || old.accessor != slot.accessor
            {
                return None;
            }
            if old.accessor {
                if old.getter() != slot.getter() || old.setter() != slot.setter() {
                    return None;
                }
            } else if !old.writable
                && (slot.writable || !objects::same_value(&slot.value, &old.value))
            {
                return None;
            }
        }
        Some(slot)
    }

    pub fn check_proxy(&self, prior: Option<&PropSlot>, extensible: bool) -> bool {
        self.merge(prior, extensible).is_some()
            && !(self.configurable == Some(false) && prior.is_none_or(|s| s.configurable))
            && !(self.writable == Some(false)
                && prior.is_some_and(|s| !s.configurable && !s.accessor && s.writable))
    }
}
