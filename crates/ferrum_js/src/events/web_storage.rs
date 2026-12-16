//! Private data for StorageEvent. The same read-only accessors serve
//! script-created events, legacy initialization and cross-document changes.
use super::*;

#[derive(Clone)]
pub(crate) struct Details {
    pub key: JsVal,
    pub old: JsVal,
    pub new: JsVal,
    pub area: JsVal,
    pub url: JsVal,
}
impl Default for Details {
    fn default() -> Self {
        Self {
            key: JsVal::Null,
            old: JsVal::Null,
            new: JsVal::Null,
            area: JsVal::Null,
            url: JsVal::str(""),
        }
    }
}

fn nullable(rt: &mut JsRuntime, value: &JsVal) -> ValueResult {
    if value.is_nullish() {
        Ok(JsVal::Null)
    } else {
        rt.checked_text(value).map(JsVal::Str)
    }
}
fn url(rt: &mut JsRuntime, value: &JsVal) -> ValueResult {
    if matches!(value, JsVal::Undefined) {
        Ok(JsVal::str(""))
    } else {
        rt.checked_text(value).map(JsVal::Str)
    }
}
fn area(rt: &mut JsRuntime, value: &JsVal) -> ValueResult {
    if value.is_nullish() {
        return Ok(JsVal::Null);
    }
    if let JsVal::Object(o) = value
        && matches!(rt.heap[o.0].kind, ObjectKind::Storage { .. })
    {
        return Ok(value.clone());
    }
    Err(rt.throw_str("TypeError: expected a Storage object"))
}

fn construct(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let (Some(ev), Some(ty)) = (object(this), args.first()) else {
        return Err(rt.throw_str("TypeError: StorageEvent requires an event type"));
    };
    let name = rt.checked_text(ty)?;
    let mut bubbles = false;
    let mut cancelable = false;
    let mut composed = false;
    let mut data = Details::default();
    if let Some(options) = args.get(1).filter(|v| !v.is_nullish()) {
        if !matches!(options, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: expected StorageEventInit"));
        }
        // Read inherited EventInit members first, then dictionary members
        // in lexicographic order. Conversions can invoke user code.
        bubbles = rt.get_prop(options, "bubbles")?.to_bool();
        cancelable = rt.get_prop(options, "cancelable")?.to_bool();
        composed = rt.get_prop(options, "composed")?.to_bool();
        let v = rt.get_prop(options, "key")?;
        data.key = nullable(rt, &v)?;
        let v = rt.get_prop(options, "newValue")?;
        data.new = nullable(rt, &v)?;
        let v = rt.get_prop(options, "oldValue")?;
        data.old = nullable(rt, &v)?;
        let v = rt.get_prop(options, "storageArea")?;
        data.area = area(rt, &v)?;
        let v = rt.get_prop(options, "url")?;
        data.url = url(rt, &v)?;
    }
    init(rt, ev, &name, bubbles, cancelable);
    crate::events::set_event_brand(rt, ev, "StorageEvent");
    rt.set_prop_raw(ev, "type", JsVal::Str(name));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(composed));
    rt.events.storage.insert(ev, data);
    Ok(JsVal::Object(ev))
}
fn legacy(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(ev) = object(this).filter(|id| rt.events.storage.contains_key(id)) else {
        return Err(rt.throw_str("TypeError: invalid StorageEvent receiver"));
    };
    let Some(ty) = args.first() else {
        return Err(rt.throw_str("TypeError: initStorageEvent requires an event type"));
    };
    let name = rt.checked_text(ty)?;
    let arg = |index: usize| args.get(index).unwrap_or(&JsVal::Undefined);
    let data = Details {
        key: nullable(rt, arg(3))?,
        old: nullable(rt, arg(4))?,
        new: nullable(rt, arg(5))?,
        url: url(rt, arg(6))?,
        area: area(rt, arg(7))?,
    };
    if !rt.events.dispatching.contains(&ev) {
        init(rt, ev, &name, arg(1).to_bool(), arg(2).to_bool());
        rt.set_prop_raw(ev, "type", JsVal::Str(name));
        rt.events.storage.insert(ev, data);
    }
    Ok(JsVal::Undefined)
}
fn fields(rt: &mut JsRuntime, this: JsVal) -> Result<&Details, JsVal> {
    let Some(id) = object(this).filter(|id| rt.events.storage.contains_key(id)) else {
        return Err(rt.throw_str("TypeError: invalid StorageEvent receiver"));
    };
    Ok(&rt.events.storage[&id])
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, p) = crate::channels::interface(rt, "StorageEvent", construct, false);
    rt.native_getter(p, "key", "get key", |rt, t, _| {
        Ok(fields(rt, t)?.key.clone())
    });
    rt.native_getter(p, "oldValue", "get oldValue", |rt, t, _| {
        Ok(fields(rt, t)?.old.clone())
    });
    rt.native_getter(p, "newValue", "get newValue", |rt, t, _| {
        Ok(fields(rt, t)?.new.clone())
    });
    rt.native_getter(p, "url", "get url", |rt, t, _| {
        Ok(fields(rt, t)?.url.clone())
    });
    rt.native_getter(p, "storageArea", "get storageArea", |rt, t, _| {
        Ok(fields(rt, t)?.area.clone())
    });
    rt.set_native_method(p, "initStorageEvent", legacy);
    crate::web_apis::idl::finish(rt, "StorageEvent", Some("Event"), 1, "initStorageEvent", "");
}
