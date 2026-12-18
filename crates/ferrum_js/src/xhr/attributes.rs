//! XMLHttpRequest and XMLHttpRequestUpload both implement the event target
//! interface. Upload listeners are inspected before send() starts network I/O.
use super::*;
use crate::channels::interface;
use crate::web_apis::{idl, throw_dom_exception};

pub(super) fn set_body(
    rt: &mut JsRuntime,
    req: &mut HttpRequest,
    body: &JsVal,
) -> Result<(), JsVal> {
    let string = match body {
        JsVal::Object(o) => match &rt.heap[o.0].kind {
            ObjectKind::ArrayBuffer(buf) if buf.is_shared() => {
                return Err(rt.throw_str("TypeError: shared request body"));
            }
            ObjectKind::TypedArray { view, .. } | ObjectKind::DataView { view }
                if view.buffer.is_shared() =>
            {
                return Err(rt.throw_str("TypeError: shared request view"));
            }
            ObjectKind::ArrayBuffer(_)
            | ObjectKind::TypedArray { .. }
            | ObjectKind::DataView { .. } => false,
            ObjectKind::Pairs(p) => matches!(p.kind, crate::pairs::Kind::Query(_)),
            _ => crate::blob::read(rt, body).is_none(),
        },
        _ => !body.is_nullish(),
    };
    requests::set_body(rt, req, body)?;
    if string
        && let Some((_, value)) = req
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        // The body is serialized as UTF-8. Preserve an author-supplied type
        // unless its explicit charset would contradict those bytes.
        let mut params: Vec<_> = value.split(';').map(str::to_owned).collect();
        for p in params.iter_mut().skip(1) {
            if let Some((k, v)) = p.split_once('=')
                && k.trim().eq_ignore_ascii_case("charset")
                && !v.trim().trim_matches('"').eq_ignore_ascii_case("utf-8")
            {
                *p = format!("{k}=UTF-8");
            }
        }
        *value = params.join(";");
    }
    Ok(())
}

fn construct(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(o) = this else {
        return Err(rt.throw_str("TypeError: XMLHttpRequest requires new"));
    };
    if o == rt.global_obj || rt.realms.realm_for_global(o).is_some() {
        return Err(rt.throw_str("TypeError: XMLHttpRequest requires new"));
    }
    let upload = rt.alloc_obj(
        Some(rt.dom_interfaces["XMLHttpRequestUpload"]),
        ObjectKind::Ordinary,
    );
    rt.requests.xhr.insert(
        o,
        State {
            upload: Some(upload),
            ..Default::default()
        },
    );
    rt.requests.targets.entry(o).or_default();
    rt.requests.targets.entry(upload).or_default();
    Ok(JsVal::Object(o))
}
fn illegal(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}

fn timeout(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let o = receiver(rt, t)?;
    let ms = integer_bits(rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?);
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    if x.synchronous && !rt.workers.dedicated() {
        return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
    }
    x.timeout = ms;
    let id = x.id;
    rt.requests.set_timeout(id, ms);
    Ok(JsVal::Undefined)
}

fn credentials(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let o = receiver(rt, t)?;
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    if x.sending || x.ready > 1 {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    x.with_credentials = args.first().is_some_and(JsVal::to_bool);
    Ok(JsVal::Undefined)
}

fn setter(rt: &mut JsRuntime, proto: ObjId, key: &str, name: &'static str, func: NativeFn) {
    let f = rt.alloc_native_fn(name, func);
    rt.heap[f.0].constructible = false;
    rt.heap[proto.0].accessor(key, f, false, false);
}

fn target(rt: &mut JsRuntime, t: JsVal, name: &str) -> Result<ObjId, JsVal> {
    if name == "onreadystatechange" {
        return receiver(rt, t);
    }
    if let JsVal::Object(o) = t
        && rt.requests.targets.contains_key(&o)
    {
        return Ok(o);
    }
    Err(rt.throw_str("TypeError: incompatible XMLHttpRequestEventTarget receiver"))
}
fn callback(rt: &mut JsRuntime, o: ObjId, name: &'static str, v: &JsVal) {
    let f = if let JsVal::Object(f) = v
        && rt.is_callable(*f)
    {
        Some(*f)
    } else {
        None
    };
    let handlers = rt.requests.targets.get_mut(&o).unwrap();
    if let Some(f) = f {
        handlers.insert(name, f);
    } else {
        handlers.remove(name);
    }
    events::assignment(rt, o, name, v);
}

pub(super) fn install(rt: &mut JsRuntime) -> (ObjId, ObjId) {
    let (_, base) = interface(rt, "XMLHttpRequestEventTarget", illegal, true);
    let _ = interface(rt, "XMLHttpRequestUpload", illegal, true);
    let (ctor, proto) = interface(rt, "XMLHttpRequest", construct, true);
    macro_rules! handlers {
        ($on:expr,$($name:literal),*)=>{$({
            rt.native_getter($on,$name,concat!("get ",$name),|rt,t,_|{
                let o=target(rt,t,$name)?;
                Ok(rt.requests.targets[&o].get($name).copied().map(JsVal::Object).unwrap_or(JsVal::Null))
            });
            setter(rt,$on,$name,concat!("set ",$name),|rt,t,args|{
                let o=target(rt,t,$name)?;
                callback(rt,o,$name,args.first().unwrap_or(&JsVal::Undefined));
                Ok(JsVal::Undefined)
            });
        })*}
    }
    handlers!(
        base,
        "onloadstart",
        "onprogress",
        "onabort",
        "onerror",
        "onload",
        "ontimeout",
        "onloadend"
    );
    handlers!(proto, "onreadystatechange");
    idl::finish(
        rt,
        "XMLHttpRequestEventTarget",
        Some("EventTarget"),
        0,
        "",
        "",
    );
    idl::finish(
        rt,
        "XMLHttpRequestUpload",
        Some("XMLHttpRequestEventTarget"),
        0,
        "",
        "",
    );
    rt.native_getter(proto, "timeout", "get timeout", |rt, t, _| {
        let o = receiver(rt, t)?;
        Ok(JsVal::Number(rt.requests.xhr[&o].timeout as f64))
    });
    setter(rt, proto, "timeout", "set timeout", timeout);
    rt.native_getter(
        proto,
        "withCredentials",
        "get withCredentials",
        |rt, t, _| {
            let o = receiver(rt, t)?;
            Ok(JsVal::Bool(rt.requests.xhr[&o].with_credentials))
        },
    );
    setter(
        rt,
        proto,
        "withCredentials",
        "set withCredentials",
        credentials,
    );
    rt.native_getter(proto, "upload", "get upload", |rt, t, _| {
        let o = receiver(rt, t)?;
        Ok(JsVal::Object(rt.requests.xhr[&o].upload.unwrap()))
    });
    (ctor, proto)
}
