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
    pub state: Option<Rc<Snapshot>>,
    pub replace: bool,
    pub fragment_scroll: Option<String>,
}

/// Deferred `popstate`/`hashchange` delivery for a prepared history traversal.
#[derive(Clone)]
pub struct PendingTraversal {
    pop: bool,
    old_url: String,
    new_url: String,
    hash_changed: bool,
    pop_state: JsVal,
}
#[derive(Default)]
pub(crate) struct Session {
    pub(crate) object: Option<ObjId>,
    length: usize,
    cursor: usize,
    pending: Vec<Change>,
    delta: Option<i32>,
    pending_fragment_scroll: Option<String>,
    /// In-heap session entries for child realms (`realm != 0`).
    /// Never merged into the top-level tab history stack.
    child_entries: Vec<(String, Option<Rc<Snapshot>>)>,
}
impl Session {
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
            || self.delta.is_some()
            || self.pending_fragment_scroll.is_some()
    }

    fn pending_state_bytes(&self) -> usize {
        self.pending
            .iter()
            .filter_map(|c| c.state.as_ref().map(|s| s.size))
            .sum()
    }

    /// Coalesces unapplied `replace` operations onto the previous pending change
    /// so queue bounding can never drop a `push` that later replacements depend on.
    fn push_change(&mut self, change: Change) {
        if change.replace
            && let Some(last) = self.pending.last_mut()
        {
            last.url = change.url;
            last.state = change.state;
            last.fragment_scroll = change.fragment_scroll.or(last.fragment_scroll.take());
            return;
        }
        self.pending.push(change);
        while self.pending.len() > MAX_ENTRIES {
            self.pending.remove(0);
        }
    }
}
impl JsRuntime {
    pub fn take_history_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.history.pending)
    }
    pub fn take_history_delta(&mut self) -> Option<i32> {
        self.history.delta.take()
    }
    pub fn take_pending_fragment_scroll(&mut self) -> Option<String> {
        self.history.pending_fragment_scroll.take()
    }
    pub fn apply_same_document_fragment(&mut self, target: Url, replace: bool) {
        self.with_realm(0, |rt| {
            rt.pending_navigation = None;
            rt.pending_navigation_referrer_policy = None;
            rt.pending_navigation_creator_base = None;
            rt.pending_navigation_creator_origin = None;
            rt.pending_navigation_explicit_blank = false;
            rt.replace_navigation = false;
            let frag_scroll = target.fragment.clone().unwrap_or_default();
            if target == rt.base_url {
                if target.fragment.is_some() {
                    rt.pending_scroll = None;
                    rt.history.pending_fragment_scroll = Some(frag_scroll);
                }
                return;
            }
            let old_url = rt.base_url.to_string();
            let new_url = target.to_string();
            let hash_changed = rt.base_url.fragment != target.fragment;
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
            rt.update_document_url(target.clone());
            rt.init_history(len, cursor, None);
            rt.pending_scroll = None;
            rt.history.push_change(Change {
                url: target,
                state: None,
                replace,
                fragment_scroll: Some(frag_scroll),
            });
            if hash_changed {
                rt.realms.queue_hashchange(0, old_url, new_url);
            }
        });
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
    /// Updates session-history position/length for a restored page-cache realm
    /// without recreating the existing `history.state` object.
    pub fn sync_history_position(&mut self, length: usize, cursor: usize) {
        self.history.length = length.max(1);
        self.history.cursor = cursor.min(self.history.length - 1);
        if let Some(o) = self.history.object {
            self.set_hidden(o, "length", JsVal::Number(self.history.length as f64));
        }
    }
    pub(crate) fn record_child_fragment(&mut self, old_url: &str, new_url: &str, replace: bool) {
        if self.realms.current == 0 {
            return;
        }
        if self.history.child_entries.is_empty() {
            self.history.child_entries.push((old_url.to_owned(), None));
        }
        let cursor = if replace {
            self.history
                .cursor
                .min(self.history.child_entries.len().saturating_sub(1))
        } else {
            self.history.child_entries.truncate(self.history.cursor + 1);
            if self.history.child_entries.len() >= MAX_ENTRIES {
                self.history.child_entries.remove(0);
            }
            self.history.child_entries.push((new_url.to_owned(), None));
            self.history.child_entries.len() - 1
        };
        if replace {
            self.history.child_entries[cursor] = (new_url.to_owned(), None);
        }
        let len = self.history.child_entries.len();
        self.init_history(len, cursor, None);
    }
    pub(crate) fn traverse_child_history(&mut self, delta: i32) {
        if self.realms.current == 0 || self.history.child_entries.is_empty() {
            return;
        }
        let target = self.history.cursor as isize + delta as isize;
        if target < 0 || (target as usize) >= self.history.child_entries.len() {
            return;
        }
        let target = target as usize;
        let old_url = self
            .realms
            .current_doc_url()
            .unwrap_or("about:blank")
            .to_owned();
        let (new_url, snapshot) = self.history.child_entries[target].clone();
        let old_frag = old_url.split_once('#').map(|(_, f)| f);
        let new_frag = new_url.split_once('#').map(|(_, f)| f);
        let hash_changed = old_frag != new_frag;
        let realm = self.realms.current;
        crate::realms::set_child_doc_url(self, realm, new_url.clone());
        if hash_changed {
            crate::realms::scroll_child_realm_to_fragment(self, realm, new_frag.unwrap_or(""));
        }
        let len = self.history.child_entries.len();
        self.init_history(len, target, snapshot.as_deref());
        let ev = events::create(self, "popstate", true);
        let state = self
            .history
            .object
            .and_then(|o| self.heap[o.0].props.get("state"))
            .map(|s| s.value.clone())
            .unwrap_or(JsVal::Null);
        self.set_prop_raw(ev, "state", state);
        events::dispatch_dom(self, None, ev);
        if hash_changed {
            let ev = events::create(self, "hashchange", true);
            self.set_prop_raw(ev, "oldURL", JsVal::str(old_url));
            self.set_prop_raw(ev, "newURL", JsVal::str(new_url));
            events::dispatch_dom(self, None, ev);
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
        let pending = self.prepare_history_traversal(url, length, cursor, state, pop);
        self.dispatch_traversal_events(&pending);
    }

    /// Applies URL/cursor/state for a history traversal without dispatching
    /// `popstate`/`hashchange`. Used by the back/forward page cache to publish
    /// the restored URL and state before `pageshow(persisted=true)` while the
    /// traversal events still arrive after `pageshow`, matching the browser
    /// lifecycle order.
    pub fn prepare_history_traversal(
        &mut self,
        url: Url,
        length: usize,
        cursor: usize,
        state: Option<&Snapshot>,
        pop: bool,
    ) -> PendingTraversal {
        let old_url = self.base_url.to_string();
        let new_url = url.to_string();
        let hash_changed = self.base_url.fragment != url.fragment;
        self.update_document_url(url);
        self.init_history(length, cursor, state);
        // Capture the state value produced by `init_history` now so a later
        // `pageshow` handler cannot change what the queued popstate carries.
        let pop_state = if pop {
            self.history
                .object
                .and_then(|o| self.heap[o.0].props.get("state"))
                .map(|s| s.value.clone())
                .unwrap_or(JsVal::Null)
        } else {
            JsVal::Undefined
        };
        PendingTraversal {
            pop,
            old_url,
            new_url,
            hash_changed,
            pop_state,
        }
    }

    /// Dispatches the `popstate`/`hashchange` events captured by
    /// [`Self::prepare_history_traversal`] after a restored page has received
    /// its `pageshow`.
    pub fn dispatch_traversal_events(&mut self, pending: &PendingTraversal) {
        if pending.pop {
            let ev = events::create(self, "popstate", true);
            self.set_prop_raw(ev, "state", pending.pop_state.clone());
            events::dispatch_dom(self, None, ev);
        }
        if pending.hash_changed {
            let ev = events::create(self, "hashchange", true);
            self.set_prop_raw(ev, "oldURL", JsVal::str(pending.old_url.as_str()));
            self.set_prop_raw(ev, "newURL", JsVal::str(pending.new_url.as_str()));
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
fn child_change(rt: &mut JsRuntime, args: &[JsVal], replace: bool) -> Result<JsVal, JsVal> {
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: History state and title are required"));
    }
    let realm = rt.realms.current;
    let current_str = rt
        .realms
        .current_doc_url()
        .unwrap_or("about:blank")
        .to_owned();
    let current_url =
        Url::parse(&current_str).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
    let mut new_url_str = current_str.clone();
    if let Some(v) = args.get(2).filter(|v| !v.is_nullish()) {
        let raw = rt.val_to_string(v);
        if !raw.is_empty() {
            let resolved = if let Some(frag) = raw.strip_prefix('#') {
                let mut u = current_url.clone();
                u.fragment = Some(frag.to_owned());
                Some(u)
            } else {
                Url::parse_web(&raw, Some(&current_url))
                    .ok()
                    .or_else(|| rt.document_base_url.join(&raw).ok())
            };
            let resolved = resolved
                .filter(|u| allowed(&current_url, u))
                .ok_or_else(|| throw_dom_exception(rt, 18, "SecurityError"))?;
            new_url_str = resolved.to_string();
        }
    }
    let snapshot = Rc::new(Snapshot::capture(rt, &args[0], MAX_STATE)?);
    if rt.history.child_entries.is_empty() {
        rt.history.child_entries.push((current_str, None));
    }
    let total_bytes: usize = rt
        .history
        .child_entries
        .iter()
        .filter_map(|(_, s)| s.as_ref().map(|s| s.size))
        .sum();
    if (!replace && rt.history.cursor + 1 >= MAX_ENTRIES) || total_bytes + snapshot.size > 16 * MAX_STATE {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let cursor = if replace {
        rt.history.cursor.min(rt.history.child_entries.len().saturating_sub(1))
    } else {
        rt.history.child_entries.truncate(rt.history.cursor + 1);
        rt.history.child_entries.push((new_url_str.clone(), Some(snapshot.clone())));
        rt.history.child_entries.len() - 1
    };
    if replace {
        rt.history.child_entries[cursor] = (new_url_str.clone(), Some(snapshot.clone()));
    }
    let len = rt.history.child_entries.len();
    crate::realms::set_child_doc_url(rt, realm, new_url_str);
    rt.init_history(len, cursor, Some(&snapshot));
    Ok(JsVal::Undefined)
}
fn change(rt: &mut JsRuntime, args: &[JsVal], replace: bool) -> Result<JsVal, JsVal> {
    if rt.realms.current != 0 {
        return child_change(rt, args, replace);
    }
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
    let replaced_bytes = if replace {
        rt.history
            .pending
            .last()
            .and_then(|c| c.state.as_ref().map(|s| s.size))
            .unwrap_or(0)
    } else {
        0
    };
    let next_bytes = rt
        .history
        .pending_state_bytes()
        .saturating_sub(replaced_bytes)
        .saturating_add(snapshot.size);
    let next_len = if replace && !rt.history.pending.is_empty() {
        rt.history.pending.len()
    } else {
        rt.history.pending.len() + 1
    };
    if next_len > MAX_ENTRIES || next_bytes > 16 * MAX_STATE {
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
    rt.history.push_change(Change {
        url,
        state: Some(snapshot),
        replace,
        fragment_scroll: None,
    });
    Ok(JsVal::Undefined)
}
fn queue_delta(rt: &mut JsRuntime, delta: i32) {
    if rt.realms.current != 0 {
        if delta != 0 {
            rt.realms.queue_history_delta(rt.realms.current, delta);
        } else {
            let _ = crate::realms::reload_location(rt, rt.realms.current);
        }
    } else {
        rt.history.delta = Some(delta);
    }
}
fn history_realm(rt: &JsRuntime, this: &JsVal) -> u16 {
    if let JsVal::Object(id) = this {
        let r = rt.heap[id.0].realm;
        if rt.realms.meta(r).is_some() {
            return r;
        }
    }
    rt.realms.current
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
    rt.set_native_method(proto, "pushState", |rt, this, args| {
        let r = history_realm(rt, &this);
        rt.with_realm(r, |rt| change(rt, args, false))
    });
    rt.set_native_method(proto, "replaceState", |rt, this, args| {
        let r = history_realm(rt, &this);
        rt.with_realm(r, |rt| change(rt, args, true))
    });
    rt.set_native_method(proto, "back", |rt, this, _| {
        let r = history_realm(rt, &this);
        rt.with_realm(r, |rt| queue_delta(rt, -1));
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "forward", |rt, this, _| {
        let r = history_realm(rt, &this);
        rt.with_realm(r, |rt| queue_delta(rt, 1));
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "go", |rt, this, args| {
        let r = history_realm(rt, &this);
        let d = args.first().map_or(0, JsVal::to_i32);
        rt.with_realm(r, |rt| queue_delta(rt, d));
        Ok(JsVal::Undefined)
    });
    rt.set_global("history", JsVal::Object(o));
    if rt.realms.current != 0 {
        let initial_url = rt
            .realms
            .current_doc_url()
            .unwrap_or("about:blank")
            .to_owned();
        rt.history.child_entries = vec![(initial_url, None)];
    }
    rt.init_history(1, 0, None);
}
