//! ProgressEvent has independent data slots. Scripts can observe the counters
//! without replacing the values dispatched by a request or FileReader.
use super::*;
#[derive(Default, Copy, Clone)]
pub(super) struct Counters {
    computable: bool,
    loaded: f64,
    total: f64,
}
fn number(rt: &mut JsRuntime, options: &JsVal, key: &str) -> Result<f64, JsVal> {
    let v = rt.get_prop(options, key)?;
    if matches!(v, JsVal::Undefined) {
        return Ok(0.);
    }
    let n = rt.number_checked(&v)?;
    if n.is_finite() {
        Ok(n)
    } else {
        Err(rt.throw_str("TypeError: expected a finite byte count"))
    }
}
fn construct(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(ev) = object(this).filter(|id| *id != rt.global_obj) else {
        return Err(rt.throw_str("TypeError: ProgressEvent requires new"));
    };
    let Some(ty) = args.first() else {
        return Err(rt.throw_str("TypeError: missing event type"));
    };
    let name = rt.checked_text(ty)?;
    let (mut bubbles, mut cancelable, mut composed) = (false, false, false);
    let mut counters = Counters::default();
    if let Some(options) = args.get(1).filter(|v| !v.is_nullish()) {
        if !matches!(options, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: expected ProgressEventInit"));
        }
        bubbles = rt.get_prop(options, "bubbles")?.to_bool();
        cancelable = rt.get_prop(options, "cancelable")?.to_bool();
        composed = rt.get_prop(options, "composed")?.to_bool();
        counters.computable = rt.get_prop(options, "lengthComputable")?.to_bool();
        counters.loaded = number(rt, options, "loaded")?;
        counters.total = number(rt, options, "total")?;
    }
    init(rt, ev, &name, bubbles, cancelable);
    crate::events::set_event_brand(rt, ev, "ProgressEvent");
    rt.set_prop_raw(ev, "type", JsVal::Str(name));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(composed));
    rt.events.counters.insert(ev, counters);
    Ok(JsVal::Object(ev))
}
fn check(rt: &mut JsRuntime, t: JsVal) -> Result<Counters, JsVal> {
    object(t)
        .and_then(|id| rt.events.counters.get(&id).copied())
        .ok_or_else(|| rt.throw_str("TypeError: expected a ProgressEvent"))
}
pub(crate) fn create(rt: &mut JsRuntime, ty: &str, loaded: usize, total: u64) -> ObjId {
    let ev = create_as(rt, "ProgressEvent", ty, true);
    rt.events.counters.insert(
        ev,
        Counters {
            computable: total != 0,
            loaded: loaded as f64,
            total: total as f64,
        },
    );
    ev
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, proto) = crate::channels::interface(rt, "ProgressEvent", construct, false);
    rt.native_getter(
        proto,
        "lengthComputable",
        "get lengthComputable",
        |rt, t, _| Ok(JsVal::Bool(check(rt, t)?.computable)),
    );
    rt.native_getter(proto, "loaded", "get loaded", |rt, t, _| {
        Ok(JsVal::Number(check(rt, t)?.loaded))
    });
    rt.native_getter(proto, "total", "get total", |rt, t, _| {
        Ok(JsVal::Number(check(rt, t)?.total))
    });
    crate::web_apis::idl::finish(rt, "ProgressEvent", Some("Event"), 1, "", "");
}
