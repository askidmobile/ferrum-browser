//! Text clipboard operations are delegated to the browser. Only a trusted
//! copy, cut or paste shortcut may substitute the native editing action.
//!
//! Scope: the page-visible clipboard API (`navigator.clipboard`,
//! `execCommand('copy'|'cut'|'paste')`) is granted only to the top-level
//! document of a renderer. Iframes — both host-managed child `Tab`s and
//! in-heap child realms — never receive a trusted shortcut grant here
//! (`allow_clipboard` is false outside the top document, host-managed child
//! runtimes carry `frames.parent_frame_node` and `begin`/`authorizes`/`request`
//! refuse embedded runtimes and `realms.current != 0`), so their calls fail
//! closed with `NotAllowedError`.
//! Permissions-Policy `clipboard-read` / `clipboard-write` therefore only
//! narrow what the top document may do; inheritance through `<iframe allow>`
//! exists as defense in depth (a denial propagates, it is never a promise of
//! delegation to the child). Native browser Ctrl+C/X/V editing is a
//! browser-level action and is deliberately not gated by this policy.
use super::{idl, throw_dom_exception};
use crate::value::{JsVal, ObjId, ObjectKind, PromiseState};
use crate::vm::JsRuntime;
use ferrum_platform::ipc::Service;

const MAX_TEXT: usize = 4 * 1024 * 1024;

pub(crate) struct Shortcut {
    event: ObjId,
    write: bool,
    request: Option<(ObjId, Option<String>)>,
    /// Set after a synchronous `execCommand` clipboard command used this
    /// grant: one trusted keydown authorizes one clipboard operation.
    used: bool,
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
            && rt.frames.parent_frame_node.is_none()
            && rt.http_client.renderer.is_some()
            && crate::webcrypto::is_secure_context(rt)
            && rt.clipboard_allowed(write)
            && rt.events.clipboard.as_ref().is_some_and(|s| {
                !s.used
                    && s.write == write
                    && rt.events.sole_dispatch(s.event)
            })
    }

    /// Marks the grant as spent after a synchronous `execCommand` operation.
    /// Only a shortcut for the same direction is spent: a `copy` command must
    /// not steal the grant of an in-flight Ctrl+V (and vice versa). A pending
    /// `navigator.clipboard` promise shares this one-shot grant and is rejected
    /// instead of performing a second IPC operation at `finish`.
    pub(crate) fn consume(rt: &mut JsRuntime, write: bool) {
        let pending = {
            let Some(shortcut) = rt.events.clipboard.as_mut() else {
                return;
            };
            if shortcut.write != write {
                return;
            }
            shortcut.used = true;
            shortcut.request.take()
        };
        if let Some((promise, _)) = pending {
            let err = throw_dom_exception(rt, 0, "NotAllowedError");
            rt.settle_promise(promise, err, true);
        }
    }
}

impl JsRuntime {
    /// Intersects the embedder's Permissions-Policy decisions
    /// (`clipboard-read` / `clipboard-write`) with this runtime's gates.
    pub fn restrict_clipboard(&mut self, read_allowed: bool, write_allowed: bool) {
        self.clipboard_read_allowed &= read_allowed;
        self.clipboard_write_allowed &= write_allowed;
    }

    pub(crate) fn clipboard_allowed(&self, write: bool) -> bool {
        if write {
            self.clipboard_write_allowed
        } else {
            self.clipboard_read_allowed
        }
    }
}

pub(super) fn begin(rt: &mut JsRuntime, event: ObjId, key: &str) {
    if rt.realms.current != 0
        || rt.frames.opaque
        || rt.frames.parent_frame_node.is_some()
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
    if !rt.clipboard_allowed(write) {
        return;
    }
    rt.events.clipboard = Some(Shortcut {
        event,
        write,
        request: None,
        used: false,
    });
}

// Keep the one-shot browser grant for default copy/cut/paste if the page
// did not cancel keydown. Never consult JS-writable event properties for
// the document, direction, or identity of the authorized event.
pub(crate) fn finish(rt: &mut JsRuntime, event: ObjId, prevented: bool) {
    let Some(shortcut) = rt.events.clipboard.take_if(|s| s.event == event) else {
        return;
    };
    // If the one-shot grant was already spent by `execCommand`, any pending
    // request must be rejected instead of issuing a second IPC write/read.
    if shortcut.used {
        if let Some((promise, _)) = shortcut.request {
            let err = throw_dom_exception(rt, 0, "NotAllowedError");
            rt.settle_promise(promise, err, true);
        }
        return;
    }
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
        || rt.frames.parent_frame_node.is_some()
        || text
            .as_ref()
            .is_some_and(|s| s.len() > MAX_TEXT || s.contains('\0'))
        || !rt.clipboard_allowed(text.is_some())
        || !rt.events.clipboard.as_ref().is_some_and(|s| {
            !s.used
                && s.write == text.is_some()
                && s.request.is_none()
                && rt.events.sole_dispatch(s.event)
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
