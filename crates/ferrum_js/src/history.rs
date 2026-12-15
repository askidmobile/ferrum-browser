//! Session history bindings. URL and state are updated synchronously for JS.
//! Changes are then consumed by the host tab, which owns the joint stack.
use crate::{
    JsRuntime, JsVal, ObjId, events, structured::Snapshot, value::ObjectKind,
    web_apis::throw_dom_exception,
};
use ferrum_net::Url;
use std::rc::Rc;

pub const MAX_ENTRIES: usize = 100;
const MAX_STATE: usize = 1024 * 1024;
pub struct Change {
    pub url: Url,
    pub state: Rc<Snapshot>,
    pub replace: bool,
}
#[derive(Default)]
pub(crate) struct Session {
    pub(crate) object: Option<ObjId>,
    length: usize,
    cursor: usize,
    pending: Vec<Change>,
    delta: Option<i32>,
}
impl JsRuntime {
    pub fn take_history_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.history.pending)
    }
    pub fn take_history_delta(&mut self) -> Option<i32> {
        self.history.delta.take()
    }
    pub fn manual_scroll_restoration(&self) -> bool {
        self.history
            .object
            .and_then(|o| self.heap[o.0].props.get("scrollRestoration"))
            .is_some_and(|s| matches!(&s.value,JsVal::Str(v) if &**v=="manual"))
    }
    pub fn init_history(&mut self, length: usize, cursor: usize, state: Option<&Snapshot>) {
        self.history.length = length.max(1);
        self.history.cursor = cursor.min(self.history.length - 1);
        if let Some(o) = self.history.object {
            let v = state.map_or(JsVal::Null, |state| state.restore(self));
            self.set_hidden(o, "state", v);
            self.set_hidden(o, "length", JsVal::Number(self.history.length as f64));
        }
    }
    pub fn traverse_history(
        &mut self,
        url: Url,
        length: usize,
        cursor: usize,
        state: Option<&Snapshot>,
        pop: bool,
    ) {
        let old = self.base_url.clone();
        let new_url = url.to_string();
        let changed = old.fragment != url.fragment;
        self.update_document_url(url);
        self.init_history(length, cursor, state);
        if pop {
            let ev = events::create(self, "popstate", true);
            let state = self
                .history
                .object
                .and_then(|o| self.heap[o.0].props.get("state"))
                .map(|s| s.value.clone())
                .unwrap_or(JsVal::Null);
            self.set_prop_raw(ev, "state", state);
            events::dispatch_dom(self, None, ev);
        }
        if changed {
            let ev = events::create(self, "hashchange", true);
            self.set_prop_raw(ev, "oldURL", JsVal::str(old.to_string()));
            self.set_prop_raw(ev, "newURL", JsVal::str(new_url));
            events::dispatch_dom(self, None, ev);
        }
    }
    fn update_document_url(&mut self, url: Url) {
        if self.document_base_url == self.base_url {
            self.document_base_url = url.clone()
        }
        self.base_url = url;
    }
}
fn allowed(old: &Url, new: &Url) -> bool {
    if old.scheme != new.scheme
        || old.host != new.host
        || old.effective_port() != new.effective_port()
    {
        return false;
    }
    if matches!(old.scheme.as_str(), "https" | "http") {
        return true;
    }
    old.path == new.path
        && old.opaque == new.opaque
        && (old.scheme == "file" || old.query == new.query)
}
fn change(rt: &mut JsRuntime, args: &[JsVal], replace: bool) -> Result<JsVal, JsVal> {
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: History state and title are required"));
    }
    let mut url = rt.base_url.clone();
    if let Some(v) = args.get(2).filter(|v| !v.is_nullish()) {
        let raw = rt.val_to_string(v);
        if !raw.is_empty() {
            url = rt
                .document_base_url
                .join(&raw)
                .ok()
                .filter(|u| allowed(&rt.base_url, u))
                .ok_or_else(|| throw_dom_exception(rt, 18, "SecurityError"))?;
        }
    }
    let snapshot = Rc::new(Snapshot::capture(rt, &args[0], MAX_STATE)?);
    if rt.history.pending.len() >= MAX_ENTRIES
        || rt
            .history
            .pending
            .iter()
            .map(|c| c.state.size)
            .sum::<usize>()
            + snapshot.size
            > 16 * MAX_STATE
    {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let cursor = if replace {
        rt.history.cursor
    } else {
        (rt.history.cursor + 1).min(MAX_ENTRIES - 1)
    };
    let len = if replace {
        rt.history.length
    } else {
        cursor + 1
    };
    rt.update_document_url(url.clone());
    rt.init_history(len, cursor, Some(&snapshot));
    rt.history.pending.push(Change {
        url,
        state: snapshot,
        replace,
    });
    Ok(JsVal::Undefined)
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let proto = rt.alloc_plain_obj();
    let c = rt.alloc_native_fn("History", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(c, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(c));
    rt.set_global("History", JsVal::Object(c));
    let o = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.heap[o.0].invalidate_shape();
    rt.history.object = Some(o);
    rt.set_hidden(o, "scrollRestoration", JsVal::str("auto"));
    rt.set_native_method(proto, "pushState", |rt, _, args| change(rt, args, false));
    rt.set_native_method(proto, "replaceState", |rt, _, args| change(rt, args, true));
    rt.set_native_method(proto, "back", |rt, _, _| {
        rt.history.delta = Some(-1);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "forward", |rt, _, _| {
        rt.history.delta = Some(1);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "go", |rt, _, args| {
        rt.history.delta = Some(args.first().map_or(0, JsVal::to_i32));
        Ok(JsVal::Undefined)
    });
    rt.set_global("history", JsVal::Object(o));
    rt.init_history(1, 0, None);
}
