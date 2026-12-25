//! PromiseRejectionEvent (Window and Worker): exposes the standard event
//! interface so feature detection sees it and constructor consumers receive
//! the required `promise` and `reason` fields.
use super::*;

fn construct(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(ev) = object(this).filter(|&o| o != rt.global_obj) else {
        return Err(rt.throw_str("TypeError: Illegal constructor"));
    };
    if args.len() < 2 {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'PromiseRejectionEvent': 2 arguments required",
        ));
    }
    let name = rt.checked_text(&args[0])?;
    let Some(options @ JsVal::Object(_)) = args.get(1) else {
        return Err(rt.throw_str("TypeError: expected PromiseRejectionEventInit"));
    };
    // Read EventInit members first, then the dictionary members in
    // lexicographic order, matching WebIDL conversion order.
    let bubbles = rt.get_prop(options, "bubbles")?.to_bool();
    let cancelable = rt.get_prop(options, "cancelable")?.to_bool();
    let composed = rt.get_prop(options, "composed")?.to_bool();
    let promise = rt.get_prop(options, "promise")?;
    if matches!(promise, JsVal::Undefined) {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'PromiseRejectionEvent': required member promise is undefined",
        ));
    }
    let reason = rt.get_prop(options, "reason")?;
    init(rt, ev, &name, bubbles, cancelable);
    set_event_brand(rt, ev, "PromiseRejectionEvent");
    set_event_field(rt, ev, "composed", JsVal::Bool(composed));
    set_event_field(rt, ev, "promise", promise);
    set_event_field(rt, ev, "reason", reason);
    Ok(JsVal::Object(ev))
}

fn field(rt: &mut JsRuntime, this: JsVal, key: &str) -> ValueResult {
    let id = require_event_brand(rt, this, "PromiseRejectionEvent")?;
    Ok(own(rt, id, key))
}

pub(super) fn install(rt: &mut JsRuntime) {
    let (_, proto) = crate::channels::interface(rt, "PromiseRejectionEvent", construct, false);
    rt.native_getter(proto, "promise", "get promise", |rt, this, _| {
        field(rt, this, "promise")
    });
    rt.native_getter(proto, "reason", "get reason", |rt, this, _| {
        field(rt, this, "reason")
    });
    crate::web_apis::idl::finish(rt, "PromiseRejectionEvent", Some("Event"), 2, "", "");
}
