//! Text clipboard operations are delegated to the browser. Only a trusted
//! copy, cut or paste shortcut may substitute the native editing action.
use super::{idl, throw_dom_exception};
use crate::value::{JsVal, ObjId, ObjectKind, PromiseState};
use crate::vm::JsRuntime;
use ferrum_platform::ipc::Service;

const MAX_TEXT: usize = 4 * 1024 * 1024;

pub(crate) struct Shortcut {
    event: ObjId,
    write: bool,
    request: Option<(ObjId, Option<String>)>,
}

impl Shortcut {
    pub(crate) fn promise(&self) -> Option<ObjId> {
        self.request.as_ref().map(|r| r.0)
    }

    /// Whether the active trusted shortcut authorizes a clipboard
    /// direction right now, without consuming or altering the grant.
    pub(crate) fn authorizes(rt: &JsRuntime, write: bool) -> bool {
        rt.realms.current == 0
            && rt.realms.caller == 0
            && !rt.frames.opaque
            && rt.http_client.renderer.is_some()
            && crate::webcrypto::is_secure_context(rt)
            && rt.events.clipboard.as_ref().is_some_and(|s| {
                s.write == write && s.request.is_none() && rt.events.sole_dispatch(s.event)
            })
    }
}

pub(super) fn begin(rt: &mut JsRuntime, event: ObjId, key: &str) {
    if rt.realms.current != 0
        || rt.frames.opaque
        || rt.events.clipboard.is_some()
        || rt.http_client.renderer.is_none()
        || !crate::webcrypto::is_secure_context(rt)
    {
        return;
    }
    let write = match key {
        "c" | "C" | "x" | "X" => true,
        "v" | "V" => false,
        _ => return,
    };
    rt.events.clipboard = Some(Shortcut {
        event,
        write,
        request: None,
    });
}

// Keep the one-shot browser grant for default copy/cut/paste if the page
// did not cancel keydown. Never consult JS-writable event properties for
// the document, direction, or identity of the authorized event.
pub(crate) fn finish(rt: &mut JsRuntime, event: ObjId, prevented: bool) {
    let Some(shortcut) = rt.events.clipboard.take_if(|s| s.event == event) else {
        return;
    };
    let Some((promise, text)) = shortcut.request else {
        return;
    };
    let result = rt
        .http_client
        .renderer
        .as_ref()
        .filter(|_| prevented)
        .and_then(|renderer| {
            renderer
                .peer
                .request::<Option<String>>(Service::Clipboard, &(renderer.document, text))
                .ok()
                .flatten()
        });
    if let Some(s) = result.filter(|s| s.len() <= MAX_TEXT) {
        let value = if shortcut.write {
            JsVal::Undefined
        } else {
            JsVal::str(s)
        };
        rt.settle_promise(promise, value, false);
    } else {
        let err = throw_dom_exception(rt, 0, "NotAllowedError");
        rt.settle_promise(promise, err, true);
    }
}

fn request(rt: &mut JsRuntime, this: JsVal, data: Option<&JsVal>) -> Result<ObjId, JsVal> {
    if !matches!(this, JsVal::Object(id) if rt.dom_interfaces.get("@nav.clipboard") == Some(&id)) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    let text = data.map(|v| rt.checked_text(v)).transpose()?;
    if rt.realms.current != 0
        || rt.realms.caller != 0
        || text
            .as_ref()
            .is_some_and(|s| s.len() > MAX_TEXT || s.contains('\0'))
        || !rt.events.clipboard.as_ref().is_some_and(|s| {
            s.write == text.is_some() && s.request.is_none() && rt.events.sole_dispatch(s.event)
        })
    {
        return Err(throw_dom_exception(rt, 0, "NotAllowedError"));
    }
    let promise = rt.create_promise(PromiseState::Pending);
    rt.events.clipboard.as_mut().unwrap().request = Some((promise, text.map(|s| s.to_string())));
    Ok(promise)
}

fn promise(rt: &mut JsRuntime, result: Result<ObjId, JsVal>) -> JsVal {
    JsVal::Object(result.unwrap_or_else(|err| rt.create_promise(PromiseState::Rejected(err))))
}

pub(super) fn install(rt: &mut JsRuntime) {
    let (_, proto) = crate::channels::interface(
        rt,
        "Clipboard",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        true,
    );
    let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert("@nav.clipboard", obj);
    rt.set_native_method(proto, "readText", |rt, this, _| {
        let result = request(rt, this, None);
        Ok(promise(rt, result))
    });
    rt.set_native_method(proto, "writeText", |rt, this, args| {
        let result = match args.first() {
            Some(v) => request(rt, this, Some(v)),
            None => Err(rt.throw_str("TypeError: writeText requires text")),
        };
        Ok(promise(rt, result))
    });
    idl::finish(rt, "Clipboard", Some("EventTarget"), 0, "writeText", "");
}
