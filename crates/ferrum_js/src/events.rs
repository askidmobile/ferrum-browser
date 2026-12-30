//! DOM event targets. The dispatch path is fixed before invoking JavaScript.
//! Listener lists are snapshotted separately for each target and phase.
use crate::{
    ConsoleEntry, JsRuntime, JsVal, LogLevel, ObjId,
    value::ObjectKind,
    web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::NodeId;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;

pub(crate) mod web_storage;
mod progress;
mod promise_rejection;

#[derive(Clone, Copy)]
pub struct Listener {
    order: u64,
    pub(crate) callback: ObjId,
    capture: bool,
    once: bool,
    passive: bool,
    pub(crate) signal: Option<ObjId>,
}

#[derive(Default)]
pub(crate) struct PointerCapture {
    pub(crate) active_pointers: HashMap<i32, bool>,
    pub(crate) capture: HashMap<i32, NodeId>,
    pub(crate) pending: HashMap<i32, NodeId>,
}

/// WHATWG HTML §8.1.7.1 keeps one compiled handler function per element and
/// attribute in an internal slot. This key mirrors that slot: the node, the
/// generation of its attributes, the owning realm identity and the lexical
/// scope chain objects (document, optional form, element). Any attribute
/// write bumps `attribute_generation`; navigation swaps in a fresh runtime.
/// The entry stores the handler source and a hit only counts when it still
/// matches, so the name hash never has to be collision-free.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct AttrHandlerKey {
    attr_hash: u64,
    pub(crate) node: NodeId,
    owner_doc: NodeId,
    attr_generation: u64,
    pub(crate) realm: u16,
    pub(crate) realm_generation: u64,
    scopes: [usize; 3],
    scope_count: u8,
}

/// A compiled inline handler plus the source it was built from (verified on
/// every cache hit).
pub(crate) struct AttrHandlerEntry {
    code: String,
    pub(crate) f: ObjId,
}

/// Upper bound for compiled inline handlers kept per runtime.
const MAX_ATTR_HANDLERS: usize = 256;

#[derive(Default)]
pub(crate) struct State {
    order: u64,
    other: HashMap<ObjId, HashMap<String, Vec<Listener>>>,
    handlers: HashMap<ObjId, HashMap<String, u64>>,
    dispatching: HashSet<ObjId>,
    pub(crate) clipboard: Option<crate::web_apis::clipboard::Shortcut>,
    /// Re-entrancy guard for synchronous `execCommand` clipboard commands:
    /// a `copy`/`cut`/`paste` handler must not start another operation on the
    /// same one-shot grant.
    pub(crate) clipboard_command: bool,
    failed: HashSet<ObjId>,
    paths: HashMap<ObjId, Vec<ObjId>>,
    passive: HashSet<ObjId>,
    events: HashSet<ObjId>,
    fields: HashMap<ObjId, HashSet<String>>,
    exposed: HashMap<ObjId, HashSet<String>>,
    brands: HashMap<ObjId, &'static str>,
    /// Internal brand slots for non-event Web IDL objects (DataTransfer,
    /// DataTransferItem, DataTransferItemList). Never user properties.
    pub(crate) webidl: HashMap<ObjId, &'static str>,
    pub(crate) storage: HashMap<ObjId, web_storage::Details>,
    counters: HashMap<ObjId, progress::Counters>,
    signals: HashMap<ObjId, Signal>,
    pub(crate) pointer_capture: PointerCapture,
    wheel_registered: bool,
    wheel_defined_prop: bool,
    wheel_attr_gen: Option<u64>,
    has_wheel_attr: bool,
    anim_registered: bool,
    anim_defined_prop: bool,
    anim_attr_gen: Option<u64>,
    has_anim_attr: bool,
    pub(crate) pending_scroll: Vec<(u16, Option<NodeId>)>,
    /// Queued `select` events for text controls (`input`, `textarea`).
    /// Each selection change queues its own event task; entries hold the
    /// realm that was active when the change happened.
    pub(crate) pending_select: Vec<(u16, NodeId)>,
    /// Pending asynchronous `toggle`/`close` events (`details`, `dialog`).
    /// `(realm, node, kind, old_state, new_state)` where kind is `event_type`.
    pub(crate) pending_toggle: Vec<(u16, NodeId, &'static str, &'static str, &'static str)>,
    /// Dialogs currently dispatching a close `beforetoggle`, guarding re-entrant closes.
    pub(crate) closing_dialogs: HashSet<NodeId>,
    /// Dialogs currently dispatching a cancel request through `requestClose()`
    /// or Escape, guarding recursive cancellation.
    pub(crate) canceling_dialogs: HashSet<NodeId>,
    /// Dialogs whose cancel request was re-entered; the outer request aborts
    /// after the cancel event (Chrome 159).
    pub(crate) cancel_reentered_dialogs: HashSet<NodeId>,
    /// Conservative superset of `NodeId`s present in `JsRuntime::node_listeners`
    /// so event dispatch and wheel checks skip non-listened ancestors with zero `String` allocations.
    pub(crate) listened_nodes: HashSet<NodeId>,
    /// Compiled inline `on*` handlers keyed by `AttrHandlerKey` (see above).
    pub(crate) attr_handlers:
        crate::value::fxhash::FxHashMap<AttrHandlerKey, AttrHandlerEntry>,
}
#[derive(Default)]
struct Signal {
    deadline: Option<f64>,
    sources: Vec<ObjId>,
    aborted: bool,
}

impl State {
    pub(crate) fn rebuild_listened_nodes(
        &mut self,
        node_listeners: &crate::value::fxhash::FxHashMap<(NodeId, String), Vec<Listener>>,
    ) {
        self.listened_nodes.clear();
        for &(nid, _) in node_listeners.keys() {
            self.listened_nodes.insert(nid);
        }
    }
    pub(crate) fn has_signals(&self) -> bool {
        !self.signals.is_empty()
    }
    pub(crate) fn is_event_or_signal(&self, id: ObjId) -> bool {
        self.events.contains(&id) || self.signals.contains_key(&id)
    }
    fn next(&mut self) -> u64 {
        self.order = self.order.wrapping_add(1);
        self.order
    }
    pub(crate) fn sole_dispatch(&self, event: ObjId) -> bool {
        self.dispatching.len() == 1 && self.dispatching.contains(&event)
    }
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.dispatching
            .iter()
            .copied()
            .chain(self.clipboard.as_ref().and_then(|s| s.promise()))
            .chain(self.signals.iter().filter_map(|(&id, s)| {
                (s.deadline.is_some()
                    && (self.other.contains_key(&id) || self.handlers.contains_key(&id)))
                .then_some(id)
            }))
    }
    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.other
            .keys()
            .chain(self.signals.keys())
            .chain(self.storage.keys())
            .copied()
    }
    pub(crate) fn edges(&self, o: ObjId) -> impl Iterator<Item = ObjId> + '_ {
        self.other
            .get(&o)
            .into_iter()
            .flat_map(|m| m.values())
            .flatten()
            .flat_map(|l| std::iter::once(l.callback).chain(l.signal))
            .chain(self.storage.get(&o).and_then(|d| object(d.area.clone())))
            .chain(
                self.signals
                    .get(&o)
                    .into_iter()
                    .flat_map(|s| s.sources.iter().copied()),
            )
    }
    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        self.other.retain(|o, _| marked[o.0]);
        self.handlers.retain(|o, _| marked[o.0]);
        self.signals.retain(|o, _| marked[o.0]);
        self.events.retain(|o| marked[o.0]);
        self.fields.retain(|o, _| marked[o.0]);
        self.exposed.retain(|o, _| marked[o.0]);
        self.brands.retain(|o, _| marked[o.0]);
        self.webidl.retain(|o, _| marked[o.0]);
        self.counters.retain(|o,_|marked[o.0]);
        self.storage.retain(|o, _| marked[o.0]);
    }
    pub(crate) fn observes(&self, id: ObjId, name: &str) -> bool {
        self.other
            .get(&id)
            .and_then(|m| m.get(name))
            .is_some_and(|v| !v.is_empty())
    }
    pub(crate) fn observes_any(&self, id: ObjId) -> bool {
        self.handlers.get(&id).is_some_and(|h| !h.is_empty())
            || self
                .other
                .get(&id)
                .is_some_and(|by_type| by_type.values().any(|v| !v.is_empty()))
    }
    pub(crate) fn observes_messages(&self, id: ObjId) -> bool {
        ["message", "messageerror"].iter().any(|&ty| {
            self.handlers.get(&id).is_some_and(|h| h.contains_key(ty))
                || self
                    .other
                    .get(&id)
                    .and_then(|h| h.get(ty))
                    .is_some_and(|v| !v.is_empty())
        })
    }
    pub(crate) fn busy(&self) -> bool {
        !self.pending_scroll.is_empty()
            || !self.pending_select.is_empty()
            || !self.pending_toggle.is_empty()
            || self.signals.values().any(|s| s.deadline.is_some())
    }
}

type ValueResult = Result<JsVal, JsVal>;
fn own(rt: &JsRuntime, id: ObjId, key: &str) -> JsVal {
    rt.heap[id.0]
        .props
        .get(key)
        .map(|s| s.value.clone())
        .unwrap_or(JsVal::Undefined)
}
fn object(v: JsVal) -> Option<ObjId> {
    if let JsVal::Object(id) = v {
        Some(id)
    } else {
        None
    }
}
fn kind(rt: &JsRuntime, id: ObjId) -> Option<NodeId> {
    unwrap_dom_node(rt, &JsVal::Object(id))
}
fn event_type(rt: &JsRuntime, id: ObjId) -> String {
    if let JsVal::Str(s) = own(rt, id, "type") {
        s.to_string()
    } else {
        String::new()
    }
}

fn list<'a>(rt: &'a mut JsRuntime, id: ObjId, name: &str) -> &'a mut Vec<Listener> {
    if id == rt.realms.main_global_obj() {
        return rt.win_listeners.entry(name.to_owned()).or_default();
    }
    match kind(rt, id) {
        Some(n) if n == rt.doc.root() => rt.doc_listeners.entry(name.to_owned()).or_default(),
        Some(n) => {
            rt.events.listened_nodes.insert(n);
            rt.node_listeners.entry((n, name.to_owned())).or_default()
        }
        None => rt
            .events
            .other
            .entry(id)
            .or_default()
            .entry(name.to_owned())
            .or_default(),
    }
}
fn get_list<'a>(rt: &'a JsRuntime, id: ObjId, name: &str) -> Option<&'a Vec<Listener>> {
    if id == rt.realms.main_global_obj() {
        return rt.win_listeners.get(name);
    }
    match kind(rt, id) {
        Some(n) if n == rt.doc.root() => rt.doc_listeners.get(name),
        Some(n) => {
            if !rt.events.listened_nodes.contains(&n) {
                return None;
            }
            rt.node_listeners.get(&(n, name.to_string()))
        }
        None => rt.events.other.get(&id)?.get(name),
    }
}

pub(crate) fn assignment(rt: &mut JsRuntime, id: ObjId, key: &str, val: &JsVal) -> bool {
    if rt.events.events.contains(&id) {
        match key {
            "cancelBubble" => {
                if val.to_bool() {
                    stop(rt, id, false);
                }
                return true;
            }
            "returnValue" => {
                if !val.to_bool() {
                    cancel(rt, id);
                }
                return true;
            }
            "isTrusted" | "defaultPrevented" | "currentTarget" | "target" | "eventPhase"
            | "type" | "bubbles" | "cancelable" | "composed" => return true,
            _ => {}
        }
    }
    if matches!(key, "aborted" | "reason") && rt.events.signals.contains_key(&id) {
        return true;
    }
    if let Some(name) = key.strip_prefix("on")
        && !name.is_empty()
    {
        if let JsVal::Object(cb) = val
            && rt.is_callable(*cb)
        {
            if matches!(name, "wheel" | "mousewheel") {
                rt.events.wheel_registered = true;
            }
            if is_animation_event_name(name) {
                rt.events.anim_registered = true;
            }
            let order = rt.events.next();
            rt.events
                .handlers
                .entry(id)
                .or_default()
                .entry(name.into())
                .or_insert(order);
        } else if let Some(handlers) = rt.events.handlers.get_mut(&id) {
            handlers.remove(name);
        }
    }
    false
}
fn capture(rt: &mut JsRuntime, opt: Option<&JsVal>) -> Result<bool, JsVal> {
    match opt {
        Some(v @ JsVal::Object(_)) => Ok(rt.get_prop(v, "capture")?.to_bool()),
        Some(v) => Ok(v.to_bool()),
        None => Ok(false),
    }
}
pub(crate) fn add(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(&JsVal::Object(callback)) = args.get(1) else {
        return Ok(JsVal::Undefined);
    };
    let target = object(this).unwrap_or(rt.global_obj);
    let name = args
        .first()
        .map(|v| rt.val_to_string(v))
        .unwrap_or_default();
    let capture = capture(rt, args.get(2))?;
    let mut passive = matches!(
        name.as_str(),
        "touchstart" | "touchmove" | "wheel" | "mousewheel"
    ) && (target == rt.global_obj
        || rt.realms.realm_for_global(target).is_some()
        || kind(rt, target).is_some_and(|n| {
            let owner = rt.doc.nodes.get(n.0).map_or(rt.doc.root(), |node| node.owner_doc);
            if n == owner {
                return true;
            }
            let doc_el = rt.doc.child_ids(owner).find(|&c| rt.doc.as_element(c).is_some());
            if doc_el == Some(n) {
                return true;
            }
            doc_el.is_some_and(|html| {
                rt.doc.nodes[n.0].parent == Some(html)
                    && rt.doc.as_element(n).is_some_and(|e| e.tag_name == "body")
            })
        }));
    let mut once = false;
    let mut signal = None;
    if let Some(v @ JsVal::Object(_)) = args.get(2) {
        once = rt.get_prop(v, "once")?.to_bool();
        let p = rt.get_prop(v, "passive")?;
        if !matches!(p, JsVal::Undefined) {
            passive = p.to_bool();
        }
        let s = rt.get_prop(v, "signal")?;
        if !s.is_nullish() {
            let Some(id) = object(s).filter(|o| rt.events.signals.contains_key(o)) else {
                return Err(rt.throw_str("TypeError: expected AbortSignal"));
            };
            if rt.events.signals[&id].aborted {
                return Ok(JsVal::Undefined);
            }
            signal = Some(id);
        }
    }
    let order = rt.events.next();
    if matches!(name.as_str(), "wheel" | "mousewheel") {
        rt.events.wheel_registered = true;
    }
    if is_animation_event_name(name.as_str()) {
        rt.events.anim_registered = true;
    }
    let existing = list(rt, target, &name);
    if !existing
        .iter()
        .any(|l| l.callback == callback && l.capture == capture)
    {
        existing.push(Listener {
            order,
            callback,
            capture,
            once,
            passive,
            signal,
        });
    }
    Ok(JsVal::Undefined)
}
pub(crate) fn remove(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    if let Some(&JsVal::Object(cb)) = args.get(1) {
        let target = object(this).unwrap_or(rt.global_obj);
        let name = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        let capture = capture(rt, args.get(2))?;
        if get_list(rt, target, &name).is_some() {
            list(rt, target, &name).retain(|l| l.callback != cb || l.capture != capture);
        }
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn methods(rt: &mut JsRuntime, proto: ObjId) {
    rt.set_native_method(proto, "addEventListener", add);
    rt.set_native_method(proto, "removeEventListener", remove);
    rt.set_native_method(proto, "dispatchEvent", dispatch_from_script);
}
pub(crate) fn is_event(rt: &JsRuntime, id: ObjId) -> bool {
    rt.events.events.contains(&id)
}

/// WHATWG HTML §7.5.1 `document.open()`: erase all event listeners and
/// event-handler registrations on the reopened document, its descendants,
/// and its associated Window so previous document callbacks do not fire
/// against the replacement tree.
pub(crate) fn clear_reopened_document_listeners(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    realm: Option<crate::realms::RealmId>,
) {
    let mut sub_nodes: HashSet<NodeId> = HashSet::new();
    sub_nodes.insert(doc_nid);
    for nid in rt.doc.descendant_ids(doc_nid) {
        sub_nodes.insert(nid);
    }
    if doc_nid == rt.doc.root() {
        // Root document and Window listeners are stored per type, not in
        // `node_listeners`; document.open() also removes them (Chrome 159).
        rt.doc_listeners.clear();
        rt.win_listeners.clear();
    }
    rt.node_listeners.retain(|(nid, _), _| !sub_nodes.contains(nid));
    rt.events.rebuild_listened_nodes(&rt.node_listeners);

    let mut targets: Vec<ObjId> = Vec::new();
    if let Some(doc_obj) = rt.realms.doc_obj_for_root(doc_nid)
        && doc_obj.0 != 0
    {
        targets.push(doc_obj);
    }
    if let Some(&doc_wrap) = rt.dom_wrappers.get(&doc_nid)
        && !targets.contains(&doc_wrap)
    {
        targets.push(doc_wrap);
    }
    if let Some(r) = realm
        && let Some(meta) = rt.realms.meta(r)
        && meta.global_obj.0 != 0
        && !targets.contains(&meta.global_obj)
    {
        targets.push(meta.global_obj);
    }
    for nid in &sub_nodes {
        if let Some(&w) = rt.dom_wrappers.get(nid)
            && !targets.contains(&w)
        {
            targets.push(w);
        }
    }
    for obj in targets {
        rt.events.other.remove(&obj);
        let removed_handlers = rt.events.handlers.remove(&obj);
        let mut keys_to_clear: Vec<String> = Vec::new();
        if let Some(handlers) = removed_handlers {
            for name in handlers.into_keys() {
                keys_to_clear.push(format!("on{name}"));
            }
        }
        if let Some(heap_obj) = rt.heap.get(obj.0) {
            for k in heap_obj.props.keys() {
                let name: &str = k;
                if crate::trusted::handler(name)
                    && !keys_to_clear.iter().any(|existing| existing == name)
                {
                    keys_to_clear.push(name.to_owned());
                }
            }
        }
        if let Some(heap_obj) = rt.heap.get_mut(obj.0) {
            for k in keys_to_clear {
                heap_obj.props.remove(k.as_str());
            }
        }
    }
}

impl JsRuntime {
    /// Fast check for whether any `wheel` or `mousewheel` listener (capture or bubble,
    /// on window/document/any element) or `onwheel`/`onmousewheel` property/attribute
    /// handler is currently registered in this runtime.
    pub fn has_wheel_listener(&mut self) -> bool {
        if !self.scripting_enabled {
            return false;
        }
        if self.events.wheel_defined_prop {
            return true;
        }
        if self.events.wheel_registered {
            let active = ["wheel", "mousewheel"].iter().any(|&ty| {
                self.win_listeners.get(ty).is_some_and(|v| !v.is_empty())
                    || self.doc_listeners.get(ty).is_some_and(|v| !v.is_empty())
            }) || self.node_listeners.iter().any(|((_, ty), v)| {
                matches!(ty.as_str(), "wheel" | "mousewheel") && !v.is_empty()
            }) || self.events.other.values().any(|m| {
                ["wheel", "mousewheel"]
                    .iter()
                    .any(|&ty| m.get(ty).is_some_and(|v| !v.is_empty()))
            }) || self
                .events
                .handlers
                .values()
                .any(|m| m.contains_key("wheel") || m.contains_key("mousewheel"));
            if active {
                return true;
            }
            self.events.wheel_registered = false;
        }
        self.has_wheel_attribute()
    }

    fn has_wheel_attribute(&mut self) -> bool {
        let generation = self.doc.visual_generation;
        if self.events.wheel_attr_gen != Some(generation) {
            self.events.has_wheel_attr = self.doc.nodes.iter().any(|node| {
                matches!(&node.kind, ferrum_html::NodeKind::Element(el)
                    if el.get_attr("onwheel").is_some() || el.get_attr("onmousewheel").is_some())
            });
            self.events.wheel_attr_gen = Some(generation);
        }
        self.events.has_wheel_attr
    }

    /// Conservative document-wide test for the last committed wheel policy.
    /// A preview never consumes an event or replaces the live hit test.
    pub fn wheel_may_cancel(&mut self) -> bool {
        if !self.has_wheel_listener() { return false; }
        let blocking = |list: &Vec<Listener>| list.iter().any(|listener| !listener.passive);
        self.events.wheel_defined_prop || self.has_wheel_attribute()
            || ["wheel", "mousewheel"].iter().any(|&ty| {
                self.win_listeners.get(ty).is_some_and(blocking)
                    || self.doc_listeners.get(ty).is_some_and(blocking)
                    || self.events.handlers.values().any(|m| m.contains_key(ty))
                    || self.events.other.values().any(|m| m.get(ty).is_some_and(blocking))
            })
            || self.node_listeners.iter().any(|((_, ty), v)| {
                matches!(ty.as_str(), "wheel" | "mousewheel") && blocking(v)
            })
    }

    /// Returns `true` when any non-passive `wheel` or `mousewheel` listener (or
    /// `onwheel`/`onmousewheel` property/attribute handler, which is non-passive per
    /// DOM/UI Events spec) exists along the hit event propagation path of `target`.
    /// When `false`, `preventDefault()` is guaranteed to be a no-op so native
    /// scrolling can execute immediately without blocking on JavaScript.
    pub fn has_non_passive_wheel_listener(&mut self, target: Option<NodeId>) -> bool {
        if !self.scripting_enabled || !self.has_wheel_listener() {
            return false;
        }
        if self.events.wheel_defined_prop {
            return true;
        }
        let check_list = |listeners: Option<&Vec<Listener>>| {
            listeners.is_some_and(|v| v.iter().any(|l| !l.passive))
        };
        let check_obj = |rt: &JsRuntime, obj: ObjId| -> bool {
            if rt
                .events
                .handlers
                .get(&obj)
                .is_some_and(|m| m.contains_key("wheel") || m.contains_key("mousewheel"))
            {
                return true;
            }
            if rt.events.other.get(&obj).is_some_and(|m| {
                check_list(m.get("wheel")) || check_list(m.get("mousewheel"))
            }) {
                return true;
            }
            if let Some(ho) = rt.heap.get(obj.0) {
                for key in ["onwheel", "onmousewheel"] {
                    if let Some(slot) = ho.props.get(key)
                        && let JsVal::Object(f) = slot.value
                        && rt.is_callable(f)
                    {
                        return true;
                    }
                }
            }
            false
        };

        let mut win_obj = self.global_obj;
        if let Some(start) = target {
            // Child-realm nodes can relay wheel events to their parent frame;
            // treat child-realm hits conservatively so parent preventDefault works.
            if self
                .doc
                .nodes
                .get(start.0)
                .is_some_and(|n| n.owner_doc != self.doc.root())
            {
                return true;
            }
            let mut last_doc = None;
            let mut check_node = |node: NodeId| -> bool {
                last_doc = Some(node);
                if let Some(el) = self.doc.as_element(node)
                    && (el.get_attr("onwheel").is_some()
                        || el.get_attr("onmousewheel").is_some())
                {
                    return true;
                }
                if node == self.doc.root() {
                    if check_list(self.doc_listeners.get("wheel"))
                        || check_list(self.doc_listeners.get("mousewheel"))
                    {
                        return true;
                    }
                } else if self.events.listened_nodes.contains(&node)
                    && (check_list(self.node_listeners.get(&(node, "wheel".to_owned())))
                        || check_list(self.node_listeners.get(&(node, "mousewheel".to_owned()))))
                {
                    return true;
                }
                if let Some(&obj) = self.dom_wrappers.get(&node)
                    && check_obj(self, obj)
                {
                    return true;
                }
                false
            };
            if check_node(start) {
                return true;
            }
            for anc in self.doc.event_path(start, true) {
                if check_node(anc) {
                    return true;
                }
            }
            if let Some(doc_node) = last_doc
                && let Some(w) = self.realms.window_for_doc(doc_node)
            {
                win_obj = w;
            }
        }

        if win_obj == self.realms.main_global_obj()
            && (check_list(self.win_listeners.get("wheel"))
                || check_list(self.win_listeners.get("mousewheel")))
        {
            return true;
        }
        check_obj(self, win_obj)
    }

    /// Queues a deduplicated `scroll` event for `target` (`None` = document/window)
    /// to be coalesced and fired once per frame tick per HTML/CSSOM View spec,
    /// while immediately marking observers scroll-dirty.
    pub fn queue_scroll_event(&mut self, target: Option<NodeId>) {
        self.view_changed();
        if !self.scripting_enabled {
            return;
        }
        let entry = (self.realms.current, target);
        if !self.events.pending_scroll.contains(&entry) {
            self.events.pending_scroll.push(entry);
        }
    }

    pub fn has_pending_scroll_events(&self) -> bool {
        !self.events.pending_scroll.is_empty()
    }

    /// Queues a `select` event task for a text control after its selection
    /// changed. Chrome 159 delivers it as a separate task: after promise jobs
    /// of the current checkpoint and before later timers.
    pub fn queue_select_event(&mut self, node: NodeId) {
        if !self.scripting_enabled {
            return;
        }
        // The event fires in the target control's realm even when the caller
        // is currently in a parent realm (e.g. mirrored pointer selection).
        let realm = crate::realms::active_realm_for_node(self, node)
            .unwrap_or(self.realms.current);
        self.events.pending_select.push((realm, node));
    }

    pub fn has_pending_select_events(&self) -> bool {
        !self.events.pending_select.is_empty()
    }

    /// Dispatches all queued `select` events once per task turn.
    pub fn flush_select_events(&mut self) -> bool {
        if !self.scripting_enabled {
            self.events.pending_select.clear();
            return false;
        }
        if self.events.pending_select.is_empty() || self.agent_checkpoint_pending() {
            return false;
        }
        let queued = std::mem::take(&mut self.events.pending_select);
        let mut ran = false;
        for (i, (realm, target)) in queued.iter().copied().enumerate() {
            if self.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || (ran && crate::interrupt::yield_requested())
            {
                // Keep the undispatched original events ahead of events queued
                // by listeners of earlier iterations (Chrome 159 FIFO order).
                let mut pending = queued[i..].to_vec();
                pending.extend(std::mem::take(&mut self.events.pending_select));
                self.events.pending_select = pending;
                break;
            }
            if !self.is_live_context_realm(realm) {
                continue;
            }
            self.with_realm(realm, |rt| {
                let _ = crate::web_apis::dispatch_dom_event(
                    rt,
                    Some(target),
                    crate::web_apis::DomEventInit {
                        event_type: String::from("select"),
                        bubbles: true,
                        cancelable: false,
                        ..Default::default()
                    },
                );
            });
            ran = true;
        }
        ran
    }

    /// Queues an asynchronous `toggle`/`beforetoggle`/`close` event for `node`.
    /// Repeated `toggle` changes in the same task coalesce into one event whose
    /// `oldState` is the state before the first change and `newState` the
    /// current state (Chrome 159: `open=true; open=false` → `closed>closed`).
    pub fn queue_toggle_event(
        &mut self,
        node: NodeId,
        kind: &'static str,
        old_state: &'static str,
        new_state: &'static str,
    ) {
        if !self.scripting_enabled {
            return;
        }
        if kind == "toggle"
            && let Some(position) = self
                .events
                .pending_toggle
                .iter()
                .position(|(_, target, k, ..)| *target == node && *k == kind)
        {
            // The spec removes the existing toggle task and queues a
            // replacement at the end of the queue, preserving oldState.
            let (realm, _, _, old_state, _) = self.events.pending_toggle.remove(position);
            self.events
                .pending_toggle
                .push((realm, node, kind, old_state, new_state));
            return;
        }
        self.events
            .pending_toggle
            .push((self.realms.current, node, kind, old_state, new_state));
    }

    pub fn has_pending_toggle_events(&self) -> bool {
        !self.events.pending_toggle.is_empty()
    }

    /// Dispatches all queued asynchronous `toggle`/`close` events once per
    /// task turn, in queue order.
    pub fn flush_toggle_events(&mut self) -> bool {
        if !self.scripting_enabled {
            self.events.pending_toggle.clear();
            return false;
        }
        if self.events.pending_toggle.is_empty() || self.agent_checkpoint_pending() {
            return false;
        }
        // Keep undispatched tasks in the queue while earlier listeners run:
        // queue_toggle_event() must still see a pending toggle for another
        // element so a listener changing that element coalesces its task
        // instead of leaving a stale event behind (Chrome 159). Requeued
        // tasks move to the back, so drain in the live queue order while
        // limiting delivery to the tasks present when this flush started.
        let mut queued_keys: Vec<(u16, ferrum_html::NodeId, &'static str)> = self
            .events
            .pending_toggle
            .iter()
            .map(|entry| (entry.0, entry.1, entry.2))
            .collect();
        let mut ran = false;
        while !queued_keys.is_empty() {
            if self.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || (ran && crate::interrupt::yield_requested())
            {
                break;
            }
            let Some((position, key)) = self
                .events
                .pending_toggle
                .iter()
                .enumerate()
                .find(|(_, entry)| {
                    queued_keys.contains(&(entry.0, entry.1, entry.2))
                })
                .map(|(i, entry)| (i, (entry.0, entry.1, entry.2)))
            else {
                break;
            };
            let (realm, target, kind, old_state, new_state) =
                self.events.pending_toggle.remove(position);
            if let Some(key_pos) = queued_keys.iter().position(|queued| *queued == key) {
                queued_keys.remove(key_pos);
            }
            if !self.is_live_context_realm(realm) {
                continue;
            }
            self.with_realm(realm, |rt| {
                let _ = ctx_toggle(rt, target, kind, old_state, new_state);
            });
            ran = true;
        }
        ran
    }

    /// Dispatches all queued coalesced `scroll` events once per frame tick.
    pub fn flush_scroll_events(&mut self) -> bool {
        if !self.scripting_enabled {
            self.events.pending_scroll.clear();
            return false;
        }
        if self.events.pending_scroll.is_empty() || self.agent_checkpoint_pending() {
            return false;
        }
        let queued = std::mem::take(&mut self.events.pending_scroll);
        let mut ran = false;
        for (i, (realm, target)) in queued.iter().copied().enumerate() {
            if self.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || (ran && crate::interrupt::yield_requested())
            {
                let mut rest = queued[i..].to_vec();
                for entry in self.events.pending_scroll.drain(..) {
                    if !rest.contains(&entry) {
                        rest.push(entry);
                    }
                }
                self.events.pending_scroll = rest;
                break;
            }
            if !self.is_live_context_realm(realm) {
                continue;
            }
            self.with_realm(realm, |rt| {
                let _ = crate::web_apis::dispatch_dom_event(
                    rt,
                    target,
                    crate::web_apis::DomEventInit {
                        event_type: String::from("scroll"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            });
            ran = true;
        }
        ran
    }

    /// Fast O(1) check whether any listener for the specific CSS animation/transition
    /// lifecycle event `kind` (e.g. `"animationiteration"` vs `"transitionend"`) is
    /// currently registered anywhere in the runtime so `css::tick` avoids allocating
    /// & dispatching unobserved `animationiteration` storms across 100+ shimmer nodes.
    pub(crate) fn has_animation_event_listener_kind(&mut self, kind: &str) -> bool {
        if !self.scripting_enabled {
            return false;
        }
        if self.events.anim_defined_prop {
            return true;
        }
        if self.events.anim_registered {
            let active_any = ANIM_EVENT_NAMES.iter().any(|&ty| {
                self.win_listeners.get(ty).is_some_and(|v| !v.is_empty())
                    || self.doc_listeners.get(ty).is_some_and(|v| !v.is_empty())
            }) || self.node_listeners.iter().any(|((_, ty), v)| {
                is_animation_event_name(ty.as_str()) && !v.is_empty()
            }) || self.events.other.values().any(|m| {
                ANIM_EVENT_NAMES
                    .iter()
                    .any(|&ty| m.get(ty).is_some_and(|v| !v.is_empty()))
            }) || self
                .events
                .handlers
                .values()
                .any(|m| ANIM_EVENT_NAMES.iter().any(|&ty| m.contains_key(ty)));
            if !active_any {
                self.events.anim_registered = false;
            } else {
                let active_kind = self.win_listeners.get(kind).is_some_and(|v| !v.is_empty())
                    || self.doc_listeners.get(kind).is_some_and(|v| !v.is_empty())
                    || self
                        .node_listeners
                        .iter()
                        .any(|((_, ty), v)| ty == kind && !v.is_empty())
                    || self
                        .events
                        .other
                        .values()
                        .any(|m| m.get(kind).is_some_and(|v| !v.is_empty()))
                    || self
                        .events
                        .handlers
                        .values()
                        .any(|m| m.contains_key(kind));
                if active_kind {
                    return true;
                }
            }
        }
        let generation = self.doc.visual_generation;
        if self.events.anim_attr_gen != Some(generation) {
            self.events.has_anim_attr = self.doc.nodes.iter().any(|node| {
                matches!(&node.kind, ferrum_html::NodeKind::Element(el)
                    if ANIM_EVENT_ATTRS.iter().any(|a| el.get_attr(a).is_some()))
            });
            self.events.anim_attr_gen = Some(generation);
        }
        self.events.has_anim_attr
    }
}

const ANIM_EVENT_NAMES: &[&str] = &[
    "animationstart",
    "animationiteration",
    "animationend",
    "animationcancel",
    "transitionrun",
    "transitionstart",
    "transitionend",
    "transitioncancel",
];

const ANIM_EVENT_ATTRS: &[&str] = &[
    "onanimationstart",
    "onanimationiteration",
    "onanimationend",
    "onanimationcancel",
    "ontransitionrun",
    "ontransitionstart",
    "ontransitionend",
    "ontransitioncancel",
];

#[inline]
fn is_animation_event_name(name: &str) -> bool {
    ANIM_EVENT_NAMES.contains(&name)
}
pub(crate) fn install_window(rt: &mut JsRuntime) {
    rt.set_global_fn("addEventListener", add);
    rt.set_global_fn("removeEventListener", remove);
    rt.set_global_fn("dispatchEvent", dispatch_from_script);
}
fn stop(rt: &mut JsRuntime, ev: ObjId, immediate: bool) {
    set_event_field(rt, ev, "_stopped", JsVal::Bool(true));
    set_event_field(rt, ev, "cancelBubble", JsVal::Bool(true));
    if immediate {
        set_event_field(rt, ev, "_imm_stopped", JsVal::Bool(true));
    }
}
fn cancel(rt: &mut JsRuntime, ev: ObjId) {
    if own(rt, ev, "cancelable").to_bool() && !rt.events.passive.contains(&ev) {
        set_event_field(rt, ev, "defaultPrevented", JsVal::Bool(true));
        set_event_field(rt, ev, "returnValue", JsVal::Bool(false));
    }
}

fn report(rt: &mut JsRuntime, error: JsVal) {
    if crate::interrupt::requested() {
        return;
    }
    rt.report_exception(error);
}
fn call(rt: &mut JsRuntime, callback: ObjId, id: ObjId, event: ObjId, handler: bool) {
    let (cb, receiver) = if rt.is_callable(callback) {
        (callback, id)
    } else {
        match rt.get_prop(&JsVal::Object(callback), "handleEvent") {
            Ok(JsVal::Object(f)) if rt.is_callable(f) => (f, callback),
            value => {
                let e = value.err().unwrap_or_else(|| {
                    rt.throw_str("TypeError: listener handleEvent is not callable")
                });
                rt.events.failed.insert(event);
                report(rt, e);
                return;
            }
        }
    };
    // WHATWG HTML §8.1.7.2: OnErrorEventHandler on Window / WorkerGlobalScope
    // passes (message, filename, lineno, colno, error) for ErrorEvent instances
    // and cancels the event only when the handler strictly returns `true`.
    let on_error_handler = handler
        && (id == rt.global_obj || rt.realms.realm_for_global(id).is_some())
        && event_type(rt, event) == "error"
        && event_is_brand(rt, event, "ErrorEvent");
    let one_arg = [JsVal::Object(event)];
    let five_args;
    let args: &[JsVal] = if on_error_handler {
        let field = |rt: &JsRuntime, key: &str| {
            rt.heap[event.0]
                .props
                .get(key)
                .map(|s| s.value.clone())
                .unwrap_or_else(|| event_attr_default("ErrorEvent", key))
        };
        five_args = [
            field(rt, "message"),
            field(rt, "filename"),
            field(rt, "lineno"),
            field(rt, "colno"),
            field(rt, "error"),
        ];
        &five_args
    } else {
        &one_arg
    };
    rt.begin_task();
    let call_res = rt.call_function(cb, JsVal::Object(receiver), args);
    match call_res {
        Ok(JsVal::Bool(true)) if on_error_handler => cancel(rt, event),
        Ok(JsVal::Bool(false)) if handler && !on_error_handler => cancel(rt, event),
        Err(e) => {
            rt.events.failed.insert(event);
            report(rt, e);
        }
        _ => (),
    }
    // Returning from a host-invoked listener empties the JS execution
    // context stack. Nested dispatch from script defers the checkpoint.
    rt.drain_microtasks();
}
fn property(rt: &mut JsRuntime, id: ObjId, name: &str, event: ObjId) {
    let mut stack_buf = [0u8; 64];
    let owned_key;
    let key: &str = if name.len() <= 62 {
        stack_buf[0] = b'o';
        stack_buf[1] = b'n';
        stack_buf[2..2 + name.len()].copy_from_slice(name.as_bytes());
        // SAFETY: "on" is ASCII and `name` is valid UTF-8.
        std::str::from_utf8(&stack_buf[..2 + name.len()]).unwrap()
    } else {
        owned_key = format!("on{name}");
        owned_key.as_str()
    };
    if let Some(&f)=rt.requests.targets.get(&id).and_then(|handlers|handlers.get(key)){
        call(rt,f,id,event,true);
        return;
    }
    if let Some(f) = rt.indexed.callback(id, key) {
        call(rt, f, id, event, true);
        return;
    }
    if let Some(prop) = rt.heap[id.0].props.get(key) {
        if let JsVal::Object(f) = prop.value
            && rt.is_callable(f)
        {
            call(rt, f, id, event, true);
            return;
        }
        if !(name == "load" && rt.realms.realm_for_global(id).is_some()) {
            return;
        }
    }
    let node = if name == "load" && rt.realms.realm_for_global(id).is_some() {
        let doc_root = rt
            .realms
            .realm_for_global(id)
            .and_then(|r| rt.realms.meta(r))
            .map_or_else(|| rt.doc.root(), |m| m.document_root);
        rt.doc
            .element_children(doc_root)
            .into_iter()
            .next()
            .and_then(|de| {
                rt.doc
                    .element_children(de)
                    .into_iter()
                    .find(|&c| rt.doc.as_element(c).is_some_and(|e| e.tag_name == "body"))
            })
    } else {
        kind(rt, id)
    };
    // Inline source belongs to the node's own realm and CSP. A frame copy
    // can expose attributes to its same-origin parent, but must never run
    // its handler a second time in that parent or revive sandboxed code.
    let target_realm = if let Some(n) = node {
        let owner = rt.doc.nodes[n.0].owner_doc;
        if owner == rt.doc.root() {
            0
        } else if let Some(r) = rt.realms.active_realm_for_doc(owner) {
            if !rt.realms.scripts_allowed(r) {
                return;
            }
            r
        } else {
            return;
        }
    } else {
        rt.realms.current
    };
    if crate::trusted::handler(key)
        && let Some(code) = node.and_then(|n| rt.doc.get_attribute(n, key))
    {
        let is_window_handler = rt.realms.realm_for_global(id).is_some();
        let compiled = rt.with_realm(target_realm, |rt| {
            if rt
                .csp
                .as_ref()
                .is_some_and(|p| !p.allows_handler_source(&code))
            {
                if rt.console.len() < 512 {
                    rt.console.push(ConsoleEntry {
                        level: LogLevel::Warn,
                        text: format!(
                            "Blocked inline event handler '{key}' by Content-Security-Policy"
                        ),
                    });
                }
                return None;
            }
            // WHATWG HTML §8.1.7.1: lexical scope chain for inline event handlers:
            // window -> document -> form (if form-associated) -> element (if element handler).
            let mut scopes = Vec::with_capacity(3);
            let doc_obj = node
                .map(|n| rt.doc.nodes[n.0].owner_doc)
                .and_then(|od| {
                    if od == rt.doc.root() {
                        Some(rt.realms.main_doc_obj())
                    } else {
                        rt.realms.doc_obj_for_root(od)
                    }
                })
                .unwrap_or_else(|| rt.realms.main_doc_obj());
            scopes.push(JsVal::Object(doc_obj));
            if !is_window_handler
                && let Some(elem_nid) = node
            {
                if crate::forms::is_form_associated(&rt.doc, elem_nid)
                    && let Some(form_nid) = crate::forms::owner(&rt.doc, elem_nid)
                {
                    scopes.push(wrap_dom_node(rt, form_nid));
                }
                scopes.push(wrap_dom_node(rt, elem_nid));
            }
            match node {
                Some(n) => compiled_attribute_handler(rt, key, n, &code, &scopes),
                None => rt.compile_event_handler(&code, &scopes),
            }
        });
        if let Some(JsVal::Object(f)) = compiled {
            call(rt, f, id, event, true);
        }
    }
}

/// Compiles (or reuses) the inline `on*` handler function for `node`, keyed
/// by `AttrHandlerKey`. Cached functions pin their §8.1.7.1 scope chain, so
/// the GC marks them alongside the elements they wrap.
fn compiled_attribute_handler(
    rt: &mut JsRuntime,
    attr: &str,
    node: NodeId,
    code: &str,
    scopes: &[JsVal],
) -> Option<JsVal> {
    let key = {
        let owner_doc = rt.doc.nodes[node.0].owner_doc;
        let attr_generation = rt.doc.as_element(node).map_or(0, |el| el.attribute_generation);
        let (realm, realm_generation) = rt.realms.realm_identity(rt.realms.current)?;
        let mut hasher = crate::value::fxhash::FxHasher::default();
        hasher.write(attr.as_bytes());
        let mut slots = [0usize; 3];
        let mut scope_count = 0usize;
        for scope in scopes {
            let JsVal::Object(obj) = scope else { return None };
            if scope_count == slots.len() {
                return None;
            }
            slots[scope_count] = obj.0;
            scope_count += 1;
        }
        AttrHandlerKey {
            attr_hash: hasher.finish(),
            node,
            owner_doc,
            attr_generation,
            realm,
            realm_generation,
            scopes: slots,
            scope_count: scope_count as u8,
        }
    };
    if let Some(entry) = rt.events.attr_handlers.get(&key)
        && entry.code == code
    {
        return Some(JsVal::Object(entry.f));
    }
    let compiled = rt.compile_event_handler(code, scopes)?;
    let JsVal::Object(f) = compiled else { return Some(compiled) };
    if rt.events.attr_handlers.len() >= MAX_ATTR_HANDLERS {
        rt.events.attr_handlers.clear();
    }
    rt.events
        .attr_handlers
        .insert(key, AttrHandlerEntry { code: code.to_owned(), f });
    Some(JsVal::Object(f))
}

fn phase(rt: &mut JsRuntime, id: ObjId, name: &str, ev: ObjId, capture: bool, at_target: bool) {
    if own(rt, ev, "_stopped").to_bool() {
        return;
    }
    set_event_field(
        rt,
        ev,
        "eventPhase",
        JsVal::Number(if at_target {
            2.
        } else if capture {
            1.
        } else {
            3.
        }),
    );
    set_event_field(rt, ev, "currentTarget", JsVal::Object(id));
    let callbacks = get_list(rt, id, name).cloned().unwrap_or_default();
    let mut handler = if capture {
        None
    } else {
        Some(
            rt.events
                .handlers
                .get(&id)
                .and_then(|m| m.get(name))
                .copied()
                .unwrap_or(0),
        )
    };
    let mut ran_listener = false;
    for listener in callbacks.into_iter().filter(|l| l.capture == capture) {
        // A bounded loading checkpoint can yield with the previous
        // listener's Promise jobs pending; hand them one bounded slice
        // before the next listener's eligibility checks and listener
        // state changes, as the previous uncapped checkpoint did.
        // Self-replenishing chains stay with the host scheduler.
        if ran_listener && rt.has_drainable_microtask_checkpoint() {
            rt.drain_microtasks();
        }
        if handler.is_some_and(|s| s < listener.order) {
            property(rt, id, name, ev);
            handler = None;
        }
        if own(rt, ev, "_imm_stopped").to_bool() {
            break;
        }
        // A listener removed and added again during dispatch is a new listener.
        if !get_list(rt, id, name).is_some_and(|l| l.iter().any(|x| x.order == listener.order)) {
            continue;
        }
        if listener.once {
            list(rt, id, name).retain(|l| l.order != listener.order);
        }
        if listener.passive {
            rt.events.passive.insert(ev);
        }
        call(rt, listener.callback, id, ev, false);
        ran_listener = true;
        rt.events.passive.remove(&ev);
        if own(rt, ev, "_imm_stopped").to_bool() {
            break;
        }
    }
    if handler.is_some() && !own(rt, ev, "_imm_stopped").to_bool() {
        property(rt, id, name, ev);
    }
}

fn dispatch_from_script(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(JsVal::Object(ev)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected Event"));
    };
    if !rt.events.events.contains(ev) {
        return Err(rt.throw_str("TypeError: expected Event"));
    }
    if rt.events.dispatching.contains(ev) || !own(rt, *ev, "__initialized").to_bool() {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    rt.set_prop_raw(*ev, "isTrusted", JsVal::Bool(false));
    let target = object(this).unwrap_or(rt.global_obj);
    let mut boundary = None;
    if let Some(node) = kind(rt, target)
        && rt.doc.nodes[node.0].owner_doc != rt.doc.root()
        && !own(rt, *ev, "_stopped").to_bool()
    {
        boundary = relay_to_child(rt, node, *ev);
    }
    Ok(JsVal::Bool(!dispatch_inner(rt, target, *ev, true, &mut boundary).0))
}

// Count from the target in both realms. The child's Window may be absent
// from the mirrored path, but the target and its ancestors have matching
// indices. A normal stop still permits listeners at the same phase and node.
#[derive(Clone, Copy)]
struct PropagationStop {
    index: usize,
    capture: bool,
    immediate: bool,
}

impl PropagationStop {
    fn allows(self, index: usize, capture: bool) -> bool {
        if self.capture != capture {
            return capture;
        }
        if index == self.index {
            return !self.immediate;
        }
        if capture { index > self.index } else { index < self.index }
    }
}

// Each realm owns its own Event wrapper. Only event data, never foreign
// object identifiers, may be installed in the receiving realm's heap.
struct RelayEvent {
    name: String,
    interface: &'static str,
    trusted: bool,
    fields: Vec<(&'static str, JsVal)>,
    detail: Option<crate::frames::live::Detail>,
}

impl RelayEvent {
    fn capture(rt: &JsRuntime, event: ObjId) -> Self {
        let proto = rt.heap[event.0].proto();
        let interface = rt
            .events
            .brands
            .get(&event)
            .copied()
            .filter(|&b| {
                matches!(
                    b,
                    "KeyboardEvent"
                        | "MouseEvent"
                        | "PointerEvent"
                        | "WheelEvent"
                        | "FocusEvent"
                        | "InputEvent"
                        | "CompositionEvent"
                        | "SubmitEvent"
                        | "CustomEvent"
                        | "ToggleEvent"
                        | "UIEvent"
                )
            })
            .or_else(|| {
                [
                    "KeyboardEvent", "MouseEvent", "PointerEvent", "WheelEvent", "FocusEvent",
                    "InputEvent", "CompositionEvent", "SubmitEvent", "CustomEvent",
                    "ToggleEvent", "UIEvent",
                ]
                .into_iter()
                .find(|ty| prototype(rt, ty).is_some_and(|p| Some(p) == proto))
            })
            .unwrap_or("Event");
        let fields = [
            "bubbles", "cancelable", "composed", "defaultPrevented", "returnValue",
            "altKey", "ctrlKey", "shiftKey", "metaKey", "isComposing", "repeat", "isPrimary",
            "detail", "data", "inputType", "key", "code", "location", "keyCode", "charCode",
            "which", "button", "buttons", "clientX", "clientY", "screenX", "screenY",
            "deltaX", "deltaY", "deltaZ", "deltaMode", "pointerId", "pointerType",
            "oldState", "newState",
        ].into_iter().filter_map(|key| {
            let value = own(rt, event, key);
            (!matches!(value, JsVal::Object(_) | JsVal::Symbol(_) | JsVal::Undefined))
                .then_some((key, value))
        }).collect();
        let detail = match own(rt, event, "detail") {
            v @ JsVal::Object(_) => crate::frames::live::Detail::capture(rt, &v),
            _ => None,
        };
        Self {
            name: event_type(rt, event), interface, fields, detail,
            trusted: own(rt, event, "isTrusted").to_bool(),
        }
    }

    fn fire(self, rt: &mut JsRuntime, node: NodeId, boundary: &mut Option<PropagationStop>) -> bool {
        let copy = create_as(rt, self.interface, &self.name, self.trusted);
        for (key, value) in self.fields {
            rt.set_prop_raw(copy, key, value);
        }
        if let Some(detail) = self.detail {
            let value = detail.restore(rt);
            rt.set_prop_raw(copy, "detail", value);
        }
        let target = object(wrap_dom_node(rt, node)).unwrap();
        dispatch_inner(rt, target, copy, false, boundary).0
    }
}

fn relay_to_child(rt: &mut JsRuntime, node: NodeId, event: ObjId) -> Option<PropagationStop> {
    let copy = RelayEvent::capture(rt, event);
    rt.events.dispatching.insert(event);
    let mut boundary = None;
    let prevented = crate::frames::live::invoke(rt, node, |child, foreign| {
        copy.fire(child, foreign, &mut boundary)
    });
    rt.events.dispatching.remove(&event);
    if prevented == Some(true) {
        rt.set_prop_raw(event, "defaultPrevented", JsVal::Bool(true));
        rt.set_prop_raw(event, "returnValue", JsVal::Bool(false));
    }
    boundary
}
pub(crate) fn dispatch_dom(rt: &mut JsRuntime, target: Option<NodeId>, ev: ObjId) -> bool {
    let id = target
        .and_then(|n| object(wrap_dom_node(rt, n)))
        .unwrap_or(rt.global_obj);
    dispatch(rt, id, ev)
}
pub(crate) fn dispatch(rt: &mut JsRuntime, id: ObjId, ev: ObjId) -> bool {
    dispatch_checked(rt, id, ev).0
}
/// Returns (prevented, listener threw). IndexedDB aborts the current
/// transaction if a request listener throws, even when the error is canceled.
pub(crate) fn dispatch_checked(rt: &mut JsRuntime, id: ObjId, ev: ObjId) -> (bool, bool) {
    dispatch_inner(rt, id, ev, true, &mut None)
}

fn dispatch_inner(
    rt: &mut JsRuntime, id: ObjId, ev: ObjId, relay: bool,
    boundary: &mut Option<PropagationStop>,
) -> (bool, bool) {
    let is_outer_event = rt.events.dispatching.is_empty();
    if is_outer_event {
        rt.begin_task();
    }
    if !rt.scripting_enabled || !rt.events.dispatching.insert(ev) {
        return (false, false);
    }
    dispatch_body(rt, id, ev, relay, boundary)
}

pub(crate) fn observes_gamepads(rt: &JsRuntime) -> bool {
    ["gamepadconnected", "gamepaddisconnected"].iter().any(|&name| {
        get_list(rt, rt.global_obj, name).is_some_and(|v| !v.is_empty())
            || rt.events.handlers.get(&rt.global_obj).is_some_and(|m| m.contains_key(name))
    })
}

fn object_has_listener(rt: &JsRuntime, id: ObjId, name: &str, handler_key: &str) -> bool {
    if get_list(rt, id, name).is_some_and(|l| !l.is_empty()) {
        return true;
    }
    if rt
        .requests
        .targets
        .get(&id)
        .is_some_and(|h| h.contains_key(handler_key))
    {
        return true;
    }
    if rt.indexed.callback(id, handler_key).is_some() {
        return true;
    }
    if rt.heap[id.0]
        .props
        .get(handler_key)
        .is_some_and(|p| matches!(p.value, JsVal::Object(_)))
    {
        return true;
    }
    if crate::trusted::handler(handler_key) {
        let node = if name == "load" && rt.realms.realm_for_global(id).is_some() {
            let doc_root = rt
                .realms
                .realm_for_global(id)
                .and_then(|r| rt.realms.meta(r))
                .map_or_else(|| rt.doc.root(), |m| m.document_root);
            rt.doc
                .element_children(doc_root)
                .into_iter()
                .next()
                .and_then(|de| {
                    rt.doc
                        .element_children(de)
                        .into_iter()
                        .find(|&c| rt.doc.as_element(c).is_some_and(|e| e.tag_name == "body"))
                })
        } else {
            kind(rt, id)
        };
        if node.is_some_and(|n| rt.doc.get_attribute(n, handler_key).is_some()) {
            return true;
        }
    }
    false
}

fn dispatch_body(
    rt: &mut JsRuntime, id: ObjId, ev: ObjId, relay: bool,
    boundary: &mut Option<PropagationStop>,
) -> (bool, bool) {
    let name = event_type(rt, ev);
    let bubbles = own(rt, ev, "bubbles").to_bool();
    let mut path = vec![id];
    rt.indexed.ancestors(id, &mut path);
    if let Some(n) = kind(rt, id) {
        let composed = own(rt, ev, "composed").to_bool();
        for anc in rt.doc.event_path(n, composed) {
            if let JsVal::Object(o) = wrap_dom_node(rt, anc) {
                path.push(o);
            }
        }
        // Detached elements, fragments and documents without a browsing
        // context never propagate events to any window.
        if name != "load"
            && let Some(doc_node) = path.last().and_then(|&o| kind(rt, o))
            && let Some(win_obj) = rt.realms.window_for_doc(doc_node)
        {
            path.push(win_obj);
        }
    }
    // Compute targets before listeners run. A handler is allowed to
    // detach the host, move nodes and dispatch a different event.
    let original_related = own(rt, ev, "relatedTarget");
    let related = unwrap_dom_node(rt, &original_related);
    let node = kind(rt, id);
    let retarget = |rt: &mut JsRuntime, n: Option<NodeId>, against: ObjId, initial: JsVal| {
        let Some(n) = n else {
            return initial;
        };
        if !rt.doc.has_shadow_trees() {
            return initial;
        };
        let current = kind(rt, against);
        rt.doc
            .retarget(n, current)
            .map_or(JsVal::Null, |target| wrap_dom_node(rt, target))
    };
    let mut positions = Vec::with_capacity(path.len());
    for &o in &path {
        let target = retarget(rt, node, o, JsVal::Object(id));
        let rel = retarget(rt, related, o, original_related.clone());
        if matches!((&target,&rel),(JsVal::Object(a),JsVal::Object(b)) if a==b && o!=id) {
            break;
        }
        positions.push((o, target, rel));
    }
    path.truncate(positions.len());
    let handler_key = format!("on{name}");
    let has_any_listener = path
        .iter()
        .any(|&o| object_has_listener(rt, o, &name, &handler_key))
        || (relay && node.is_some_and(|n| rt.doc.nodes[n.0].owner_doc != rt.doc.root()));
    if has_any_listener {
        let ev_label = name.clone();
        rt.with_perf_stage(
            crate::vm::PerfStage::JsEvents,
            move |_| format!("event: {ev_label}"),
            |rt| {
                dispatch_positions(
                    rt,
                    id,
                    ev,
                    &name,
                    bubbles,
                    relay,
                    node,
                    related,
                    positions,
                    path,
                    boundary,
                )
            },
        )
    } else {
        dispatch_positions(
            rt,
            id,
            ev,
            &name,
            bubbles,
            relay,
            node,
            related,
            positions,
            path,
            boundary,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_positions(
    rt: &mut JsRuntime,
    id: ObjId,
    ev: ObjId,
    name: &str,
    bubbles: bool,
    relay: bool,
    node: Option<NodeId>,
    related: Option<NodeId>,
    positions: Vec<(ObjId, JsVal, JsVal)>,
    path: Vec<ObjId>,
    boundary: &mut Option<PropagationStop>,
) -> (bool, bool) {
    rt.events.paths.insert(ev, path);
    let event_window = rt
        .realms
        .meta(rt.heap[id.0].realm)
        .map_or(rt.global_obj, |m| m.global_obj);
    let previous = own(rt, event_window, "event");
    rt.set_prop_raw(event_window, "event", JsVal::Object(ev));
    let run = |rt: &mut JsRuntime, (o, target, rel): &(ObjId, JsVal, JsVal), capture: bool| {
        let at_target = matches!(target,JsVal::Object(t) if *o==*t);
        if !capture && !bubbles && !at_target {
            return;
        }
        set_event_field(rt, ev, "target", target.clone());
        set_event_field(rt, ev, "srcElement", target.clone());
        if related.is_some() {
            set_event_field(rt, ev, "relatedTarget", rel.clone());
        }
        phase(rt, *o, &name, ev, capture, at_target);
    };
    let was_stopped = own(rt, ev, "_stopped").to_bool();
    let capture = positions.iter().enumerate().rev().map(|(i, p)| (i, p, true));
    let bubble = positions.iter().enumerate().map(|(i, p)| (i, p, false));
    for (index, position, capture) in capture.chain(bubble) {
        if was_stopped || boundary.is_some_and(|stop| !stop.allows(index, capture)) {
            break;
        }
        if boundary.is_some_and(|stop| stop.index == index && stop.capture == capture) {
            rt.set_prop_raw(ev, "cancelBubble", JsVal::Bool(true));
        }
        run(rt, position, capture);
        if own(rt, ev, "_stopped").to_bool() {
            *boundary = Some(PropagationStop {
                index,
                capture,
                immediate: own(rt, ev, "_imm_stopped").to_bool(),
            });
            break;
        }
    }
    if relay && !was_stopped && let Some(node) = node {
        let path = rt.events.paths[&ev].iter().filter_map(|&id| kind(rt, id));
        let canceled = crate::frames::live::notify_parent(
            rt, node, path,
            |outer, n| outer.dom_wrappers.get(&n).is_some_and(|&wrapper| {
                get_list(outer, wrapper, &name).is_some_and(|listeners| !listeners.is_empty())
                    || outer.heap[wrapper.0].props.contains_key(&format!("on{name}"))
            }),
            |outer, local| RelayEvent::capture(rt, ev).fire(outer, local, boundary),
        );
        if canceled == Some(true) {
            cancel(rt, ev);
        }
    }
    rt.events.paths.remove(&ev);
    if let Some((_, target, rel)) = positions.last() {
        let clear = unwrap_dom_node(rt, target)
            .and_then(|n| rt.doc.shadow_scope(n))
            .is_some();
        let value = if clear { JsVal::Null } else { target.clone() };
        set_event_field(rt, ev, "target", value.clone());
        set_event_field(rt, ev, "srcElement", value);
        if related.is_some() {
            set_event_field(
                rt,
                ev,
                "relatedTarget",
                if clear { JsVal::Null } else { rel.clone() },
            );
        }
    }
    rt.set_prop_raw(event_window, "event", previous);
    set_event_field(rt, ev, "eventPhase", JsVal::Number(0.0));
    set_event_field(rt, ev, "currentTarget", JsVal::Null);
    for k in ["_stopped", "_imm_stopped", "cancelBubble"] {
        set_event_field(rt, ev, k, JsVal::Bool(false));
    }
    rt.events.dispatching.remove(&ev);
    let prevented = own(rt, ev, "defaultPrevented").to_bool();
    if rt.events.clipboard.is_some() {
        crate::web_apis::clipboard::finish(rt, ev, prevented);
    }
    if rt.events.dispatching.is_empty() {
        rt.drain_microtasks();
    }
    (prevented, rt.events.failed.remove(&ev))
}

fn init(rt: &mut JsRuntime, ev: ObjId, name: &str, bubbles: bool, cancelable: bool) {
    rt.events.events.insert(ev);
    set_event_field(rt, ev, "__initialized", JsVal::Bool(true));
    set_event_field(rt, ev, "type", JsVal::str(name));
    set_event_field(rt, ev, "bubbles", JsVal::Bool(bubbles));
    set_event_field(rt, ev, "cancelable", JsVal::Bool(cancelable));
    set_event_field(rt, ev, "composed", JsVal::Bool(false));
    set_event_field(rt, ev, "defaultPrevented", JsVal::Bool(false));
    set_event_field(rt, ev, "returnValue", JsVal::Bool(true));
    rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(false));
    set_event_field(rt, ev, "timeStamp", JsVal::Number(rt.now_ms()));
    set_event_field(rt, ev, "eventPhase", JsVal::Number(0.0));
    set_event_field(rt, ev, "target", JsVal::Null);
    set_event_field(rt, ev, "srcElement", JsVal::Null);
    set_event_field(rt, ev, "currentTarget", JsVal::Null);
    for k in ["_stopped", "_imm_stopped", "cancelBubble"] {
        set_event_field(rt, ev, k, JsVal::Bool(false));
    }
}

/// Resolve the event interface name through the prototype chain so subclasses
/// inherit the native base interface defaults and initialization behavior.
fn event_interface_for(rt: &JsRuntime, ev: ObjId) -> &'static str {
    let mut proto = rt.heap[ev.0].proto();
    for _ in 0..32 {
        let Some(p) = proto else { break; };
        for name in [
            "MouseEvent", "KeyboardEvent", "PointerEvent", "WheelEvent", "FocusEvent",
            "InputEvent", "ClipboardEvent", "CompositionEvent", "SubmitEvent",
            "CustomEvent", "UIEvent", "ProgressEvent",
            "StorageEvent", "MessageEvent", "MediaQueryListEvent", "CloseEvent",
            "ErrorEvent", "HashChangeEvent", "PopStateEvent", "TransitionEvent",
            "AnimationEvent", "FormDataEvent", "PageTransitionEvent", "ToggleEvent", "Event",
        ] {
            if prototype(rt, name) == Some(p) {
                return name;
            }
        }
        proto = rt.heap[p.0].proto();
    }
    "Event"
}

fn set_event_field(rt: &mut JsRuntime, ev: ObjId, key: &str, val: JsVal) {
    if rt.events.exposed.get(&ev).is_some_and(|keys| keys.contains(key)) {
        if let Some(slot) = rt.heap[ev.0].props.get_mut(key)
            && !slot.accessor
        {
            slot.value = val;
            return;
        }
        if !rt.heap[ev.0].props.contains_key(key) {
            rt.set_hidden(ev, key, val);
        }
        return;
    }
    rt.events.fields.entry(ev).or_default().insert(key.to_owned());
    if let Some(slot) = rt.heap[ev.0].props.get_mut(key)
        && !slot.accessor
    {
        slot.value = val;
        return;
    }
    rt.set_hidden(ev, key, val);
}
pub(crate) fn is_internal_event_field(rt: &JsRuntime, ev: ObjId, key: &str) -> bool {
    rt.events.fields.get(&ev).is_some_and(|fields| fields.contains(key))
}
/// An explicit script definition owns this property now; keep it reflectable
/// even when internal event updates later touch the same field name.
pub(crate) fn note_defined_property(rt: &mut JsRuntime, key: &str) {
    if let Some(ev) = key.strip_prefix("on") {
        if matches!(ev, "wheel" | "mousewheel") {
            rt.events.wheel_defined_prop = true;
        }
        if is_animation_event_name(ev) {
            rt.events.anim_defined_prop = true;
        }
    }
}

pub(crate) fn expose_event_field(rt: &mut JsRuntime, ev: ObjId, key: &str) {
    if let Some(fields) = rt.events.fields.get_mut(&ev) {
        fields.remove(key);
    }
    rt.events.exposed.entry(ev).or_default().insert(key.to_owned());
}

/// Initialise WebIDL event fields with their default values so legacy
/// `createEvent()` instances expose zero/false/null instead of `undefined`.
fn apply_event_defaults(rt: &mut JsRuntime, ev: ObjId, interface: &str) {
    let mouse = matches!(interface, "MouseEvent" | "PointerEvent" | "WheelEvent");
    let keyboard = interface == "KeyboardEvent";
    if mouse || keyboard {
        for key in ["altKey", "ctrlKey", "metaKey", "shiftKey"] {
            set_event_field(rt, ev, key, JsVal::Bool(false));
        }
    }
    if mouse {
        for key in [
            "button", "buttons", "screenX", "screenY", "clientX", "clientY",
            "pageX", "pageY", "x", "y", "offsetX", "offsetY", "movementX",
            "movementY", "which",
        ] {
            set_event_field(rt, ev, key, JsVal::Number(0.));
        }
        set_event_field(rt, ev, "relatedTarget", JsVal::Null);
        set_event_field(rt, ev, "view", JsVal::Null);
        set_event_field(rt, ev, "detail", JsVal::Number(0.));
    }
    if interface == "PointerEvent" {
        for key in ["pointerId", "width", "height", "pressure", "tangentialPressure"] {
            set_event_field(rt, ev, key, JsVal::Number(0.));
        }
        set_event_field(rt, ev, "pointerType", JsVal::str(""));
        set_event_field(rt, ev, "isPrimary", JsVal::Bool(false));
    }
    if interface == "WheelEvent" {
        for key in ["deltaX", "deltaY", "deltaZ", "deltaMode"] {
            set_event_field(rt, ev, key, JsVal::Number(0.));
        }
    }
    if keyboard {
        for key in ["location", "keyCode", "charCode", "which"] {
            set_event_field(rt, ev, key, JsVal::Number(0.));
        }
        for key in ["key", "code"] {
            set_event_field(rt, ev, key, JsVal::str(""));
        }
        for key in ["repeat", "isComposing"] {
            set_event_field(rt, ev, key, JsVal::Bool(false));
        }
    }
    if interface == "FocusEvent" || interface == "UIEvent" {
        set_event_field(rt, ev, "relatedTarget", JsVal::Null);
    }
    if interface == "UIEvent" {
        set_event_field(rt, ev, "detail", JsVal::Number(0.));
        set_event_field(rt, ev, "view", JsVal::Null);
    }
    if interface == "CustomEvent" {
        set_event_field(rt, ev, "detail", JsVal::Null);
    }
    if interface == "CompositionEvent" {
        set_event_field(rt, ev, "data", JsVal::str(""));
    }
    if interface == "MessageEvent" {
        let ports = JsVal::Object(rt.alloc_frozen_array(Vec::new()));
        set_event_field(rt, ev, "ports", ports);
    }
    if interface == "PageTransitionEvent" {
        set_event_field(rt, ev, "persisted", JsVal::Bool(false));
    }
    if interface == "ErrorEvent" {
        set_event_field(rt, ev, "message", JsVal::str(""));
        set_event_field(rt, ev, "filename", JsVal::str(""));
        set_event_field(rt, ev, "lineno", JsVal::Number(0.));
        set_event_field(rt, ev, "colno", JsVal::Number(0.));
        set_event_field(rt, ev, "error", JsVal::Null);
    }
}

fn event_ctor(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(ev) = object(this).filter(|&o| o != rt.global_obj) else {
        return Err(rt.throw_str("TypeError: Event requires new"));
    };
    let name = event_string_arg(rt, args, 0)?;
    init(rt, ev, &name, false, false);
    let interface = event_interface_for(rt, ev);
    set_event_brand(rt, ev, interface);
    apply_event_defaults(rt, ev, interface);
    if matches!(interface, "ClipboardEvent" | "InputEvent")
        && let Some(opts @ JsVal::Object(_)) = args.get(1)
    {
        let key = if interface == "ClipboardEvent" {
            "clipboardData"
        } else {
            "dataTransfer"
        };
        let value = rt.get_prop(opts, key)?;
        if !matches!(value, JsVal::Undefined | JsVal::Null) {
            let valid = matches!(&value, JsVal::Object(id)
                if crate::clipboard_events::is_transfer(rt, *id));
            if !valid {
                return Err(rt.throw_str(format!(
                    "TypeError: {key} must be a DataTransfer"
                )));
            }
        }
    }
    if let Some(opts @ JsVal::Object(_)) = args.get(1) {
        for k in [
            "bubbles",
            "cancelable",
            "composed",
            "ctrlKey",
            "altKey",
            "metaKey",
            "shiftKey",
            "isComposing",
            "repeat",
            "isPrimary",
            "matches",
            "persisted",
        ] {
            let v = rt.get_prop(opts, k)?;
            if !matches!(v, JsVal::Undefined) {
                set_event_field(rt, ev, k, JsVal::Bool(v.to_bool()));
            }
        }
        for k in [
            "detail",
            "data",
            "inputType",
            "media",
            "key",
            "code",
            "location",
            "keyCode",
            "charCode",
            "which",
            "button",
            "buttons",
            "clientX",
            "clientY",
            "screenX",
            "screenY",
            "relatedTarget",
            "view",
            "deltaX",
            "deltaY",
            "deltaZ",
            "deltaMode",
            "pointerId",
            "pointerType",
            "source",
            "origin",
            "lastEventId",
            "ports",
            "error",
            "message",
            "filename",
            "lineno",
            "colno",
            "oldValue",
            "newValue",
            "storageArea",
            "url",
            "oldURL",
            "newURL",
            "state",
            "submitter",
            "loaded",
            "total",
            "lengthComputable",
            "dataTransfer",
            "clipboardData",
            "oldState",
            "newState",
        ] {
            if (k == "dataTransfer" && interface != "InputEvent")
                || (k == "clipboardData" && interface != "ClipboardEvent")
                || (k == "state" && interface == "ToggleEvent")
            {
                continue;
            }
            let v = rt.get_prop(opts, k)?;
            if !matches!(v, JsVal::Undefined) {
                let v = if k == "ports" && interface == "MessageEvent" {
                    message_ports_value(rt, Some(&v))?
                } else if interface == "ErrorEvent" && matches!(k, "message" | "filename") {
                    JsVal::str(rt.checked_text(&v)?.to_string())
                } else if interface == "ErrorEvent" && matches!(k, "lineno" | "colno") {
                    JsVal::Number(JsVal::Number(rt.number_checked(&v)?).to_u32() as f64)
                } else if interface == "WheelEvent" && matches!(k, "deltaX" | "deltaY" | "deltaZ") {
                    JsVal::Number(rt.number_checked(&v)?)
                } else if interface == "WheelEvent" && k == "deltaMode" {
                    JsVal::Number(JsVal::Number(rt.number_checked(&v)?).to_u32() as f64)
                } else {
                    v
                };
                set_event_field(rt, ev, k, v);
            }
        }
    }
    if matches!(interface, "MouseEvent" | "PointerEvent" | "WheelEvent") {
        sync_mouse_aliases(rt, ev);
    }
    Ok(JsVal::Object(ev))
}
fn event_brand_parent(interface: &str) -> Option<&'static str> {
    match interface {
        "Event" => None,
        "UIEvent" => Some("Event"),
        "MouseEvent" | "KeyboardEvent" | "FocusEvent" | "InputEvent"
        | "CompositionEvent" => Some("UIEvent"),
        "PointerEvent" | "WheelEvent" => Some("MouseEvent"),
        _ => Some("Event"),
    }
}
fn event_brand_matches(mut actual: &str, expected: &str) -> bool {
    for _ in 0..8 {
        if actual == expected {
            return true;
        }
        match event_brand_parent(actual) {
            Some(parent) => actual = parent,
            None => return false,
        }
    }
    false
}
fn event_is_brand(rt: &JsRuntime, id: ObjId, interface: &str) -> bool {
    rt.events.events.contains(&id)
        && rt
            .events
            .brands
            .get(&id)
            .is_some_and(|&actual| event_brand_matches(actual, interface))
}
pub(crate) fn set_event_brand(rt: &mut JsRuntime, ev: ObjId, interface: &'static str) {
    rt.events.brands.insert(ev, interface);
}
fn require_event_brand(rt: &mut JsRuntime, this: JsVal, interface: &str) -> Result<ObjId, JsVal> {
    let Some(id) = object(this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if !event_is_brand(rt, id, interface) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    Ok(id)
}
fn legacy_init_as(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    interface: &str,
) -> ValueResult {
    let ev = require_event_brand(rt, this, interface)?;
    let name = event_string_arg(rt, args, 0)?;
    let bubbles = args.get(1).is_some_and(JsVal::to_bool);
    let cancelable = args.get(2).is_some_and(JsVal::to_bool);
    if !rt.events.dispatching.contains(&ev) {
        init(rt, ev, &name, bubbles, cancelable);
    }
    Ok(JsVal::Undefined)
}
fn legacy_init(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    legacy_init_as(rt, this, args, "Event")
}
fn init_custom_event(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let id = require_event_brand(rt, this, "CustomEvent")?;
    let name = event_string_arg(rt, args, 0)?;
    let bubbles = args.get(1).is_some_and(JsVal::to_bool);
    let cancelable = args.get(2).is_some_and(JsVal::to_bool);
    let detail = args.get(3).cloned().unwrap_or(JsVal::Null);
    if !rt.events.dispatching.contains(&id) {
        init(rt, id, &name, bubbles, cancelable);
        set_event_field(rt, id, "detail", detail);
    }
    Ok(JsVal::Undefined)
}
pub(crate) fn prototype(rt: &JsRuntime, interface: &str) -> Option<ObjId> {
    let ctor = object(own(rt, rt.global_obj, interface))?;
    object(own(rt, ctor, "prototype"))
}

pub(crate) fn gamepad_event_ctor(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(ev) = object(this).filter(|&o| o != rt.global_obj
        && rt.active_calls.last().is_some_and(|call| call.is_constructor)) else {
        return Err(rt.throw_str("TypeError: GamepadEvent requires new"));
    };
    let name = event_string_arg(rt, args, 0)?;
    let Some(opts @ JsVal::Object(_)) = args.get(1) else {
        return Err(rt.throw_str("TypeError: GamepadEventInit required"));
    };
    let bubbles = rt.get_prop(opts, "bubbles")?.to_bool();
    let cancelable = rt.get_prop(opts, "cancelable")?.to_bool();
    let composed = rt.get_prop(opts, "composed")?.to_bool();
    let pad = rt.get_prop(opts, "gamepad")?;
    if !matches!(pad, JsVal::Object(id) if rt.gamepads.is_pad(id)) {
        return Err(rt.throw_str("TypeError: Gamepad required"));
    }
    init(rt, ev, &name, bubbles, cancelable);
    set_event_brand(rt, ev, "GamepadEvent");
    set_event_field(rt, ev, "composed", JsVal::Bool(composed));
    set_event_field(rt, ev, "gamepad", pad);
    Ok(JsVal::Object(ev))
}

pub(crate) fn event_gamepad(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let event = require_event_brand(rt, this, "GamepadEvent")?;
    Ok(own(rt, event, "gamepad"))
}

pub(crate) fn fire_gamepad(rt: &mut JsRuntime, ty: &str, pad: ObjId) {
    let event = create_as(rt, "GamepadEvent", ty, true);
    set_event_field(rt, event, "gamepad", JsVal::Object(pad));
    dispatch(rt, rt.global_obj, event);
}
pub(crate) fn create_as(rt: &mut JsRuntime, interface: &'static str, ty: &str, trusted: bool) -> ObjId {
    let proto = prototype(rt, interface)
        .or_else(|| prototype(rt, "Event"))
        .unwrap_or(rt.object_proto);
    let ev = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    if interface=="ProgressEvent" {rt.events.counters.insert(ev,Default::default());}
    if interface == "StorageEvent" {
        rt.events.storage.insert(ev, Default::default());
    }
    init(rt, ev, ty, false, false);
    set_event_brand(rt, ev, interface);
    apply_event_defaults(rt, ev, interface);
    rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(trusted));
    ev
}
pub(crate) fn legacy_event(rt: &mut JsRuntime, args: &[JsVal]) -> JsVal {
    let interface = args
        .first()
        .map(|v| rt.val_to_string(v))
        .unwrap_or_default();
    let interface = match interface.to_ascii_lowercase().as_str() {
        "mouseevents" | "mouseevent" => "MouseEvent",
        "uievents" | "uievent" => "UIEvent",
        "customevent" => "CustomEvent",
        "keyboardevent" => "KeyboardEvent",
        "messageevent" => "MessageEvent",
        "storageevent" => "StorageEvent",
        _ => "Event",
    };
    let ev = create_as(rt, interface, "", false);
    set_event_field(rt, ev, "__initialized", JsVal::Bool(false));
    JsVal::Object(ev)
}
/// `composed` flag of trusted DOM events created by the engine.
/// Measured in Chrome 159: interaction events cross shadow boundaries;
/// form, resource, selection and state events stay inside their tree.
pub(crate) fn composed_by_default(kind: &str) -> bool {
    !matches!(
        kind,
        "submit"
            | "reset"
            | "slotchange"
            | "select"
            | "scroll"
            | "load"
            | "error"
            | "invalid"
            | "change"
            | "toggle"
            | "beforetoggle"
            | "close"
            | "cancel"
    )
}

/// Creates and dispatches a ToggleEvent-shaped engine event (`toggle`,
/// `beforetoggle`) or a plain `close` event with the historical states.
pub(crate) fn ctx_toggle(
    rt: &mut JsRuntime,
    node: NodeId,
    kind: &'static str,
    old_state: &'static str,
    new_state: &'static str,
) -> bool {
    let ev = create(rt, kind, true);
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(false));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(false));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(false));
    if kind != "close" {
        set_event_state(rt, ev, old_state, new_state);
    }
    dispatch_dom(rt, Some(node), ev)
}

/// Fills the `oldState`/`newState` ToggleEvent fields on `ev`. Chrome 159
/// leaves the deprecated `state` property undefined.
pub(crate) fn set_event_state(
    rt: &mut JsRuntime,
    ev: ObjId,
    old_state: &'static str,
    new_state: &'static str,
) {
    set_event_field(rt, ev, "state", JsVal::Undefined);
    set_event_field(rt, ev, "oldState", JsVal::str(old_state));
    set_event_field(rt, ev, "newState", JsVal::str(new_state));
}

pub(crate) fn create(rt: &mut JsRuntime, ty: &str, trusted: bool) -> ObjId {
    let interface = match ty {
        "click" | "auxclick" | "contextmenu" => "PointerEvent",
        "dblclick" | "mousedown" | "mouseup" | "mousemove" | "mouseenter" | "mouseleave"
        | "mouseover" | "mouseout" => "MouseEvent",
        "pointerdown" | "pointermove" | "pointerup" | "pointerover" | "pointerout"
        | "pointerenter" | "pointerleave" | "pointercancel"
        | "gotpointercapture" | "lostpointercapture" => "PointerEvent",
        "keydown" | "keyup" | "keypress" => "KeyboardEvent",
        "input" | "beforeinput" => "InputEvent",
        "compositionstart" | "compositionupdate" | "compositionend" => "CompositionEvent",
        "copy" | "cut" | "paste" => "ClipboardEvent",
        "submit" => "SubmitEvent",
        "focus" | "focusin" | "blur" | "focusout" => "FocusEvent",
        "wheel" => "WheelEvent",
        "message" | "messageerror" => "MessageEvent",
        "storage" => "StorageEvent",
        "animationstart" | "animationiteration" | "animationcancel" | "animationend" => {
            "AnimationEvent"
        }
        "transitionrun" | "transitionstart" | "transitioncancel" | "transitionend" => {
            "TransitionEvent"
        }
        "hashchange" => "HashChangeEvent",
        "popstate" => "PopStateEvent",
        "formdata" => "FormDataEvent",
        "pagehide" | "pageshow" => "PageTransitionEvent",
        "toggle" | "beforetoggle" => "ToggleEvent",
        _ => "Event",
    };
    create_as(rt, interface, ty, trusted)
}
pub(crate) use progress::create as progress;

const EVENT_MEMBERS: &[(&str, &[(&str, u8)])] = &[
    ("Event", &[("type",0), ("target",0), ("currentTarget",0), ("eventPhase",0), ("bubbles",0), ("cancelable",0), ("defaultPrevented",0), ("composed",0), ("timeStamp",0), ("srcElement",0), ("returnValue",0), ("cancelBubble",0), ("NONE",2), ("CAPTURING_PHASE",2), ("AT_TARGET",2), ("BUBBLING_PHASE",2), ("composedPath",1), ("initEvent",1), ("preventDefault",1), ("stopImmediatePropagation",1), ("stopPropagation",1), ("constructor",3)]),
    ("CustomEvent", &[("detail",0), ("initCustomEvent",1), ("constructor",3)]),
    ("MediaQueryListEvent", &[("media",0), ("matches",0), ("constructor",3)]),
    ("UIEvent", &[("view",0), ("detail",0), ("sourceCapabilities",0), ("which",0), ("initUIEvent",1), ("pseudoTarget",0), ("constructor",3)]),
    ("MouseEvent", &[("screenX",0), ("screenY",0), ("clientX",0), ("clientY",0), ("ctrlKey",0), ("shiftKey",0), ("altKey",0), ("metaKey",0), ("button",0), ("buttons",0), ("relatedTarget",0), ("pageX",0), ("pageY",0), ("x",0), ("y",0), ("offsetX",0), ("offsetY",0), ("movementX",0), ("movementY",0), ("fromElement",0), ("toElement",0), ("layerX",0), ("layerY",0), ("getModifierState",1), ("initMouseEvent",1), ("constructor",3)]),
    ("KeyboardEvent", &[("key",0), ("code",0), ("location",0), ("ctrlKey",0), ("shiftKey",0), ("altKey",0), ("metaKey",0), ("repeat",0), ("isComposing",0), ("charCode",0), ("keyCode",0), ("DOM_KEY_LOCATION_STANDARD",2), ("DOM_KEY_LOCATION_LEFT",2), ("DOM_KEY_LOCATION_RIGHT",2), ("DOM_KEY_LOCATION_NUMPAD",2), ("getModifierState",1), ("initKeyboardEvent",1), ("constructor",3)]),
    ("PointerEvent", &[("pointerId",0), ("width",0), ("height",0), ("pressure",0), ("tiltX",0), ("tiltY",0), ("azimuthAngle",0), ("altitudeAngle",0), ("tangentialPressure",0), ("twist",0), ("pointerType",0), ("isPrimary",0), ("persistentDeviceId",0), ("constructor",3)]),
    ("FocusEvent", &[("relatedTarget",0), ("constructor",3)]),
    ("InputEvent", &[("data",0), ("isComposing",0), ("inputType",0), ("dataTransfer",0), ("constructor",3)]),
    ("CompositionEvent", &[("data",0), ("constructor",3)]),
    ("ClipboardEvent", &[("clipboardData",0), ("constructor",3)]),
    ("WheelEvent", &[("deltaX",0), ("deltaY",0), ("deltaZ",0), ("deltaMode",0), ("wheelDeltaX",0), ("wheelDeltaY",0), ("wheelDelta",0), ("DOM_DELTA_PIXEL",2), ("DOM_DELTA_LINE",2), ("DOM_DELTA_PAGE",2), ("momentum",0), ("constructor",3)]),
    ("MessageEvent", &[("data",0), ("origin",0), ("lastEventId",0), ("source",0), ("ports",0), ("userActivation",0), ("initMessageEvent",1), ("constructor",3)]),
    ("CloseEvent", &[("wasClean",0), ("code",0), ("reason",0), ("constructor",3)]),
    ("ErrorEvent", &[("message",0), ("filename",0), ("lineno",0), ("colno",0), ("error",0), ("constructor",3)]),
    ("HashChangeEvent", &[("oldURL",0), ("newURL",0), ("constructor",3)]),
    ("PopStateEvent", &[("state",0), ("hasUAVisualTransition",0), ("constructor",3)]),
    ("TransitionEvent", &[("propertyName",0), ("elapsedTime",0), ("pseudoElement",0), ("pseudoTarget",0), ("animation",0), ("constructor",3)]),
    ("AnimationEvent", &[("animationName",0), ("elapsedTime",0), ("pseudoElement",0), ("pseudoTarget",0), ("animation",0), ("constructor",3)]),
    ("SubmitEvent", &[("submitter",0), ("constructor",3)]),
    ("FormDataEvent", &[("formData",0), ("constructor",3)]),
    ("PageTransitionEvent", &[("persisted",0), ("constructor",3)]),
    ("ToggleEvent", &[("state",0), ("oldState",0), ("newState",0), ("source",0), ("constructor",3)]),
];


fn event_const(name: &str) -> f64 {
    match name {
        "NONE" => 0., "CAPTURING_PHASE" => 1., "AT_TARGET" => 2., "BUBBLING_PHASE" => 3.,
        "DOM_KEY_LOCATION_STANDARD" => 0., "DOM_KEY_LOCATION_LEFT" => 1.,
        "DOM_KEY_LOCATION_RIGHT" => 2., "DOM_KEY_LOCATION_NUMPAD" => 3.,
        "DOM_DELTA_PIXEL" => 0., "DOM_DELTA_LINE" => 1., "DOM_DELTA_PAGE" => 2.,
        _ => 0.,
    }
}
fn event_attr_default(interface: &str, name: &str) -> JsVal {
    match (interface, name) {
        ("CustomEvent", "detail") => return JsVal::Null,
        ("CompositionEvent", "data") => return JsVal::str(""),
        ("UIEvent", "detail") => return JsVal::Number(0.),
        ("StorageEvent", "key" | "oldValue" | "newValue") => return JsVal::Null,
        ("StorageEvent", "url") => return JsVal::str(""),
        ("PageTransitionEvent", "persisted") => return JsVal::Bool(false),
        ("ToggleEvent", "state") => return JsVal::Undefined,
        ("ToggleEvent", "oldState" | "newState") => return JsVal::str(""),
        ("ToggleEvent", "source") => return JsVal::Null,
        _ => {}
    }
    match name {
        "target" | "currentTarget" | "srcElement" | "relatedTarget" | "view"
        | "sourceCapabilities" | "pseudoTarget" | "fromElement" | "toElement"
        | "data" | "source" | "userActivation" | "storageArea" | "error"
        | "state" | "submitter" | "dataTransfer" | "clipboardData" | "formData" => JsVal::Null,
        "bubbles" | "cancelable" | "defaultPrevented" | "composed" | "lengthComputable"
        | "ctrlKey" | "shiftKey" | "altKey" | "metaKey" | "repeat" | "isComposing"
        | "isPrimary" | "matches" => JsVal::Bool(false),
        "type" | "key" | "code" | "pointerType" | "origin" | "lastEventId" | "inputType"
        | "message" | "url" | "oldURL" | "newURL" | "media" | "propertyName"
        | "pseudoElement" | "filename" | "reason" | "animationName" => JsVal::str(""),
        "eventPhase" | "screenX" | "screenY" | "clientX" | "clientY" | "button" | "buttons"
        | "pageX" | "pageY" | "x" | "y" | "offsetX" | "offsetY" | "movementX"
        | "movementY" | "layerX" | "layerY" | "which" | "location" | "keyCode" | "charCode"
        | "width" | "height" | "pressure" | "tiltX" | "tiltY" | "azimuthAngle"
        | "altitudeAngle" | "tangentialPressure" | "twist" | "persistentDeviceId"
        | "wheelDeltaX" | "wheelDeltaY" | "wheelDelta" | "deltaX" | "deltaY" | "deltaZ"
        | "deltaMode" | "loaded" | "total" | "elapsedTime" | "lineno" | "colno"
        | "port" | "ports" => JsVal::Number(0.),
        _ => JsVal::Null,
    }
}
fn event_string_arg(rt: &mut JsRuntime, args: &[JsVal], i: usize) -> Result<String, JsVal> {
    match args.get(i) {
        None => Ok(String::new()),
        Some(v) => Ok(rt.checked_text(v)?.to_string()),
    }
}
fn event_number_arg(rt: &mut JsRuntime, args: &[JsVal], i: usize) -> Result<f64, JsVal> {
    match args.get(i) {
        None | Some(JsVal::Undefined) => Ok(0.),
        Some(JsVal::Number(n)) => Ok(*n),
        Some(other) => rt.number_checked(other),
    }
}
fn event_long_arg(rt: &mut JsRuntime, args: &[JsVal], i: usize) -> Result<f64, JsVal> {
    Ok(JsVal::Number(event_number_arg(rt, args, i)?).to_i32() as f64)
}
fn event_short_arg(rt: &mut JsRuntime, args: &[JsVal], i: usize) -> Result<f64, JsVal> {
    Ok((JsVal::Number(event_number_arg(rt, args, i)?).to_i32() as i16) as f64)
}
fn event_unsigned_long_arg(rt: &mut JsRuntime, args: &[JsVal], i: usize) -> Result<f64, JsVal> {
    Ok(JsVal::Number(event_number_arg(rt, args, i)?).to_u32() as f64)
}
fn sync_mouse_aliases(rt: &mut JsRuntime, ev: ObjId) {
    let cx = match own(rt, ev, "clientX") {
        JsVal::Number(n) => n,
        _ => 0.,
    };
    let cy = match own(rt, ev, "clientY") {
        JsVal::Number(n) => n,
        _ => 0.,
    };
    for key in ["pageX", "x", "offsetX"] {
        set_event_field(rt, ev, key, JsVal::Number(cx));
    }
    for key in ["pageY", "y", "offsetY"] {
        set_event_field(rt, ev, key, JsVal::Number(cy));
    }
}
fn init_ui_event(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let id = require_event_brand(rt, this, "UIEvent")?;
    let name = event_string_arg(rt, args, 0)?;
    let bubbles = args.get(1).is_some_and(JsVal::to_bool);
    let cancelable = args.get(2).is_some_and(JsVal::to_bool);
    let view = args.get(3).cloned().unwrap_or(JsVal::Null);
    let detail = event_long_arg(rt, args, 4)?;
    if !rt.events.dispatching.contains(&id) {
        init(rt, id, &name, bubbles, cancelable);
        set_event_field(rt, id, "view", view);
        set_event_field(rt, id, "detail", JsVal::Number(detail));
    }
    Ok(JsVal::Undefined)
}
fn init_mouse_event(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let id = require_event_brand(rt, this, "MouseEvent")?;
    let name = event_string_arg(rt, args, 0)?;
    let bubbles = args.get(1).is_some_and(JsVal::to_bool);
    let cancelable = args.get(2).is_some_and(JsVal::to_bool);
    let view = args.get(3).cloned().unwrap_or(JsVal::Null);
    let detail = event_long_arg(rt, args, 4)?;
    let screen_x = event_long_arg(rt, args, 5)?;
    let screen_y = event_long_arg(rt, args, 6)?;
    let client_x = event_long_arg(rt, args, 7)?;
    let client_y = event_long_arg(rt, args, 8)?;
    let mut modifiers = [false; 4];
    for (slot, i) in modifiers.iter_mut().zip(9..=12) {
        *slot = args.get(i).is_some_and(JsVal::to_bool);
    }
    let button = event_short_arg(rt, args, 13)?;
    let related_target = args.get(14).cloned().unwrap_or(JsVal::Null);
    if !rt.events.dispatching.contains(&id) {
        init(rt, id, &name, bubbles, cancelable);
        set_event_field(rt, id, "screenX", JsVal::Number(screen_x));
        set_event_field(rt, id, "screenY", JsVal::Number(screen_y));
        set_event_field(rt, id, "clientX", JsVal::Number(client_x));
        set_event_field(rt, id, "clientY", JsVal::Number(client_y));
        for (key, value) in [
            ("ctrlKey", modifiers[0]),
            ("altKey", modifiers[1]),
            ("shiftKey", modifiers[2]),
            ("metaKey", modifiers[3]),
        ] {
            set_event_field(rt, id, key, JsVal::Bool(value));
        }
        set_event_field(rt, id, "button", JsVal::Number(button));
        set_event_field(rt, id, "relatedTarget", related_target);
        set_event_field(rt, id, "view", view);
        set_event_field(rt, id, "detail", JsVal::Number(detail));
        sync_mouse_aliases(rt, id);
    }
    Ok(JsVal::Undefined)
}
fn init_keyboard_event(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let id = require_event_brand(rt, this, "KeyboardEvent")?;
    let name = event_string_arg(rt, args, 0)?;
    let bubbles = args.get(1).is_some_and(JsVal::to_bool);
    let cancelable = args.get(2).is_some_and(JsVal::to_bool);
    let view = args.get(3).cloned().unwrap_or(JsVal::Null);
    let key = event_string_arg(rt, args, 4)?;
    let location = event_unsigned_long_arg(rt, args, 5)?;
    let mut modifiers = [false; 4];
    for (slot, i) in modifiers.iter_mut().zip(6..=9) {
        *slot = args.get(i).is_some_and(JsVal::to_bool);
    }
    if !rt.events.dispatching.contains(&id) {
        init(rt, id, &name, bubbles, cancelable);
        set_event_field(rt, id, "view", view);
        set_event_field(rt, id, "key", JsVal::str(key));
        set_event_field(rt, id, "location", JsVal::Number(location));
        for (key, value) in [
            ("ctrlKey", modifiers[0]),
            ("altKey", modifiers[1]),
            ("shiftKey", modifiers[2]),
            ("metaKey", modifiers[3]),
        ] {
            set_event_field(rt, id, key, JsVal::Bool(value));
        }
    }
    Ok(JsVal::Undefined)
}
fn get_modifier_state_as(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    interface: &str,
) -> ValueResult {
    let id = require_event_brand(rt, this, interface)?;
    let arg = args.first().cloned().unwrap_or(JsVal::Undefined);
    let key = rt.checked_text(&arg)?.to_string();
    let field = match key.as_str() {
        "Alt" => "altKey",
        "Control" => "ctrlKey",
        "Meta" => "metaKey",
        "Shift" => "shiftKey",
        _ => return Ok(JsVal::Bool(false)),
    };
    Ok(own(rt, id, field))
}
fn get_modifier_state_mouse(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    get_modifier_state_as(rt, this, args, "MouseEvent")
}
fn get_modifier_state_keyboard(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    get_modifier_state_as(rt, this, args, "KeyboardEvent")
}
fn message_ports_value(rt: &mut JsRuntime, value: Option<&JsVal>) -> Result<JsVal, JsVal> {
    let items = match value {
        None | Some(JsVal::Undefined) => Vec::new(),
        Some(v) => rt.collect_iterated_with(v, |rt, item| {
            let JsVal::Object(oid) = item else {
                return Err(rt.throw_str("TypeError: expected MessagePort"));
            };
            if !matches!(rt.heap[oid.0].kind, ObjectKind::MessagePort(_)) {
                return Err(rt.throw_str("TypeError: expected MessagePort"));
            }
            Ok(JsVal::Object(oid))
        })?,
    };
    Ok(JsVal::Object(rt.alloc_frozen_array(items)))
}

fn init_message_event(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let id = require_event_brand(rt, this, "MessageEvent")?;
    let name = event_string_arg(rt, args, 0)?;
    let bubbles = args.get(1).is_some_and(JsVal::to_bool);
    let cancelable = args.get(2).is_some_and(JsVal::to_bool);
    let data = args.get(3).cloned().unwrap_or(JsVal::Null);
    let origin = event_string_arg(rt, args, 4)?;
    let last_event_id = event_string_arg(rt, args, 5)?;
    let source = args.get(6).cloned().unwrap_or(JsVal::Null);
    let ports = message_ports_value(rt, args.get(7))?;
    if !rt.events.dispatching.contains(&id) {
        init(rt, id, &name, bubbles, cancelable);
        set_event_field(rt, id, "data", data);
        set_event_field(rt, id, "origin", JsVal::str(origin));
        set_event_field(rt, id, "lastEventId", JsVal::str(last_event_id));
        set_event_field(rt, id, "source", source);
        set_event_field(rt, id, "ports", ports);
    }
    Ok(JsVal::Undefined)
}

fn normalize_event_members(rt: &mut JsRuntime) {
    for (interface, members) in EVENT_MEMBERS {
        let Some(proto) = prototype(rt, interface) else { continue; };
        let old: Vec<(String, crate::value::PropSlot)> = rt.heap[proto.0]
            .props
            .iter()
            .map(|(k, s)| (k.to_string(), s.clone()))
            .collect();
        let tag = old.iter().find(|(k, _)| k == "@@toStringTag").map(|(_, s)| s.value.clone());
        rt.heap[proto.0].props.clear();
        let old_map: std::collections::HashMap<String, crate::value::PropSlot> =
            old.into_iter().filter(|(k, _)| k != "@@toStringTag").collect();
        for &(name, kind) in *members {
            match kind {
                3 => {
                    if let Some(slot) = old_map.get(name) {
                        rt.set_hidden(proto, name, slot.value.clone());
                    }
                }
                2 => {
                    let v = old_map.get(name).map(|s| s.value.clone())
                        .unwrap_or_else(|| JsVal::Number(event_const(name)));
                    rt.set_prop_raw(proto, name, v);
                }
                1 => {
                    let v = if let Some(slot) = old_map.get(name) {
                        slot.value.clone()
                    } else {
                        let f = match name {
                            "initKeyboardEvent" => rt.alloc_native_fn("initKeyboardEvent", init_keyboard_event),
                            "initMessageEvent" => rt.alloc_native_fn("initMessageEvent", init_message_event),
                            _ => continue,
                        };
                        rt.heap[f.0].constructible = false;
                        JsVal::Object(f)
                    };
                    rt.set_prop_raw(proto, name, v);
                }
                _ => {
                    let v = old_map.get(name).map(|s| s.value.clone())
                        .unwrap_or_else(|| event_attr_default(interface, name));
                    rt.set_prop_raw(proto, name, v);
                }
            }
        }
        if let Some(tag) = tag {
            rt.set_hidden(proto, "@@toStringTag", tag);
        }
    }
}


pub(crate) fn install(rt: &mut JsRuntime) {
    for (name, parent) in [
        ("Event", "Object"),
        ("CustomEvent", "Event"),
        ("MediaQueryListEvent", "Event"),
        ("UIEvent", "Event"),
        ("MouseEvent", "UIEvent"),
        ("KeyboardEvent", "UIEvent"),
        ("PointerEvent", "MouseEvent"),
        ("FocusEvent", "UIEvent"),
        ("InputEvent", "UIEvent"),
        ("CompositionEvent", "UIEvent"),
        ("ClipboardEvent", "Event"),
        ("WheelEvent", "MouseEvent"),
        ("MessageEvent", "Event"),
        ("CloseEvent", "Event"),
        ("ErrorEvent", "Event"),
        ("HashChangeEvent", "Event"),
        ("PopStateEvent", "Event"),
        ("TransitionEvent", "Event"),
        ("AnimationEvent", "Event"),
        ("SubmitEvent", "Event"),
        ("FormDataEvent", "Event"),
        ("PageTransitionEvent", "Event"),
        ("ToggleEvent", "Event"),
    ] {
        let base = prototype(rt, parent).unwrap_or(rt.object_proto);
        let proto = rt.alloc_obj(Some(base), ObjectKind::Ordinary);
        rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
        let ctor = rt.alloc_native_fn(name, event_ctor);
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        rt.set_prop_raw(proto, "constructor", JsVal::Object(ctor));
        rt.set_global(name, JsVal::Object(ctor));
        if name == "Event" {
            for (key, n) in [
                ("NONE", 0.),
                ("CAPTURING_PHASE", 1.),
                ("AT_TARGET", 2.),
                ("BUBBLING_PHASE", 3.),
            ] {
                rt.set_prop_raw(proto, key, JsVal::Number(n));
                rt.set_prop_raw(ctor, key, JsVal::Number(n));
            }
            rt.set_native_method(proto, "preventDefault", |rt, this, _| {
                if let Some(id) = object(this) {
                    cancel(rt, id);
                }
                Ok(JsVal::Undefined)
            });
            rt.set_native_method(proto, "stopImmediatePropagation", |rt, this, _| {
                if let Some(id) = object(this) {
                    stop(rt, id, true);
                }
                Ok(JsVal::Undefined)
            });
            rt.set_native_method(proto, "stopPropagation", |rt, this, _| {
                if let Some(id) = object(this) {
                    stop(rt, id, false);
                }
                Ok(JsVal::Undefined)
            });
            rt.set_native_method(proto, "initEvent", legacy_init);
            rt.set_native_method(proto, "composedPath", |rt, this, _| {
                let vals = object(this)
                    .and_then(|ev| {
                        let current =
                            object(own(rt, ev, "currentTarget")).and_then(|o| kind(rt, o));
                        rt.events.paths.get(&ev).map(|path| {
                            path.iter()
                                .copied()
                                .filter(|&o| {
                                    kind(rt, o).is_none_or(|n| rt.doc.visible_in_path(n, current))
                                })
                                .map(JsVal::Object)
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                Ok(JsVal::Object(rt.alloc_array(vals)))
            });
        } else if name == "MediaQueryListEvent" {
            rt.set_prop_raw(proto, "media", JsVal::str(""));
            rt.set_prop_raw(proto, "matches", JsVal::Bool(false));
        } else if name == "CustomEvent" {
            rt.set_prop_raw(proto, "detail", JsVal::Null);
            rt.set_native_method(proto, "initCustomEvent", init_custom_event);
        } else if name == "UIEvent" {
            rt.set_prop_raw(proto, "detail", JsVal::Number(0.));
            rt.set_native_method(proto, "initUIEvent", init_ui_event);
        } else if name == "CompositionEvent" {
            rt.set_prop_raw(proto, "data", JsVal::str(""));
        }
        if name == "MouseEvent" {
            rt.set_native_method(proto, "getModifierState", get_modifier_state_mouse);
        }
        if name == "KeyboardEvent" {
            rt.set_native_method(proto, "getModifierState", get_modifier_state_keyboard);
        }
        if name == "MouseEvent" {
            rt.set_native_method(proto, "initMouseEvent", init_mouse_event);
        }
        if name == "WheelEvent" {
            for (key, n) in [
                ("DOM_DELTA_PIXEL", 0.),
                ("DOM_DELTA_LINE", 1.),
                ("DOM_DELTA_PAGE", 2.),
            ] {
                rt.set_prop_raw(proto, key, JsVal::Number(n));
                rt.set_prop_raw(ctor, key, JsVal::Number(n));
            }
        }
    }
    normalize_event_members(rt);
    if !rt.workers.dedicated() {
        web_storage::install(rt);
    }
    progress::install(rt);
    promise_rejection::install(rt);
    install_signals(rt);
}

pub(crate) fn is_signal(rt: &JsRuntime, id: ObjId) -> bool {
    rt.events.signals.contains_key(&id)
}
pub(crate) fn follow_signal(rt: &mut JsRuntime, source: Option<ObjId>) -> Result<ObjId, JsVal> {
    let id = signal(rt);
    if let Some(from) = source {
        let Some(src) = rt.events.signals.get(&from) else {
            return Err(rt.throw_str("TypeError: Expected AbortSignal"));
        };
        if src.aborted {
            let reason = own(rt, from, "reason");
            abort(rt, id, reason);
        } else {
            rt.events.signals.get_mut(&id).unwrap().sources.push(from);
        }
    }
    Ok(id)
}
pub(crate) fn signal(rt: &mut JsRuntime) -> ObjId {
    let p = prototype(rt, "AbortSignal");
    let sig = rt.alloc_obj(p, ObjectKind::Ordinary);
    rt.events.signals.insert(sig, Signal::default());
    rt.set_prop_raw(sig, "aborted", JsVal::Bool(false));
    rt.set_prop_raw(sig, "reason", JsVal::Undefined);
    sig
}

pub(crate) fn reason(rt: &JsRuntime, id: ObjId) -> Option<JsVal> {
    rt.events
        .signals
        .get(&id)
        .filter(|s| s.aborted)
        .map(|_| own(rt, id, "reason"))
}
pub(crate) fn abort(rt: &mut JsRuntime, id: ObjId, reason: JsVal) {
    if rt.events.signals.get(&id).is_none_or(|s| s.aborted) {
        return;
    }
    let sig_realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
    let why = if matches!(reason, JsVal::Undefined) {
        rt.with_realm(sig_realm, |rt| throw_dom_exception(rt, 20, "AbortError"))
    } else {
        reason
    };
    let mut affected = vec![id];
    let mut n = 0;
    while n < affected.len() {
        let current = affected[n];
        n += 1;
        let Some(s) = rt.events.signals.get_mut(&current) else {
            continue;
        };
        s.aborted = true;
        s.deadline = None;
        s.sources.clear();
        rt.set_prop_raw(current, "aborted", JsVal::Bool(true));
        rt.set_prop_raw(current, "reason", why.clone());
        for (&o, sub) in &rt.events.signals {
            if !sub.aborted && sub.sources.contains(&current) && !affected.contains(&o) {
                affected.push(o);
            }
        }
    }
    for listeners in rt
        .win_listeners
        .values_mut()
        .chain(rt.doc_listeners.values_mut())
        .chain(rt.node_listeners.values_mut())
        .chain(rt.events.other.values_mut().flat_map(|m| m.values_mut()))
    {
        listeners.retain(|l| l.signal.is_none_or(|id| !affected.contains(&id)));
    }
    for o in affected {
        let o_realm = rt.heap.get(o.0).map_or(0, |obj| obj.realm);
        rt.with_realm(o_realm, |rt| {
            crate::streams::signal_aborted(rt, o, why.clone());
            let e = create(rt, "abort", true);
            dispatch(rt, o, e);
        });
    }
}
pub(crate) fn discard_realm_signals(rt: &mut JsRuntime, realm: u16) {
    for (&id, sig) in &mut rt.events.signals {
        if rt.heap.get(id.0).map_or(0, |o| o.realm) == realm {
            sig.deadline = None;
        }
    }
}
pub(crate) fn tick(rt: &mut JsRuntime, now: f64) -> bool {
    let due = rt
        .events
        .signals
        .iter()
        .filter_map(|(&id, s)| s.deadline.is_some_and(|d| now >= d).then_some(id))
        .collect::<Vec<_>>();
    let mut fired = false;
    for &id in &due {
        let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        if !rt.is_live_context_realm(realm) {
            if let Some(s) = rt.events.signals.get_mut(&id) {
                s.deadline = None;
            }
            continue;
        }
        fired = true;
        rt.with_realm(realm, |rt| {
            let why = throw_dom_exception(rt, 23, "TimeoutError");
            abort(rt, id, why);
        });
    }
    fired
}
fn install_signals(rt: &mut JsRuntime) {
    let base = prototype(rt, "EventTarget").unwrap_or(rt.object_proto);
    let proto = rt.alloc_obj(Some(base), ObjectKind::Ordinary);
    let ctor = rt.alloc_native_fn("AbortSignal", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_prop_raw(proto, "constructor", JsVal::Object(ctor));
    rt.set_native_method(proto, "throwIfAborted", |rt, this, _| {
        if let Some(id) = object(this)
            && rt.events.signals.get(&id).is_some_and(|s| s.aborted)
        {
            return Err(own(rt, id, "reason"));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(ctor, "abort", |rt, _, args| {
        let id = signal(rt);
        abort(rt, id, args.first().cloned().unwrap_or(JsVal::Undefined));
        Ok(JsVal::Object(id))
    });
    rt.set_native_method(ctor, "timeout", |rt, _, args| {
        let delay = args.first().map(JsVal::to_number).unwrap_or(f64::NAN);
        if !(0.0..=9_007_199_254_740_991.0).contains(&delay) {
            return Err(rt.throw_str("TypeError: Invalid timeout"));
        }
        let deadline = rt.now_ms() + delay.trunc();
        let id = signal(rt);
        rt.events.signals.get_mut(&id).unwrap().deadline = Some(deadline);
        Ok(JsVal::Object(id))
    });
    rt.set_native_method(ctor, "any", |rt, _, args| {
        let input = rt.iterable_to_vec(args.first().unwrap_or(&JsVal::Undefined))?;
        let mut sources = Vec::new();
        let mut why = None;
        for v in input {
            let Some(source) = object(v).filter(|o| rt.events.signals.contains_key(o)) else {
                return Err(rt.throw_str("TypeError: expected AbortSignal"));
            };
            if rt.events.signals[&source].aborted && why.is_none() {
                why = Some(own(rt, source, "reason"));
            }
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
        let id = signal(rt);
        if let Some(reason) = why {
            abort(rt, id, reason);
        } else {
            rt.events.signals.get_mut(&id).unwrap().sources = sources;
        }
        Ok(JsVal::Object(id))
    });
    rt.set_global("AbortSignal", JsVal::Object(ctor));
    let ctrl_proto = rt.alloc_plain_obj();
    let controller = rt.alloc_native_fn("AbortController", |rt, this, _| {
        let Some(id) = object(this).filter(|&id| id != rt.global_obj) else {
            return Err(rt.throw_str("TypeError: AbortController requires new"));
        };
        let sig = signal(rt);
        rt.set_prop_raw(id, "signal", JsVal::Object(sig));
        Ok(JsVal::Object(id))
    });
    rt.set_prop_raw(controller, "prototype", JsVal::Object(ctrl_proto));
    rt.set_prop_raw(ctrl_proto, "constructor", JsVal::Object(controller));
    rt.set_native_method(ctrl_proto, "abort", |rt, this, args| {
        if let Some(id) = object(this).and_then(|o| object(own(rt, o, "signal"))) {
            abort(rt, id, args.first().cloned().unwrap_or(JsVal::Undefined));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_global("AbortController", JsVal::Object(controller));
}

impl JsRuntime {
    /// Boundary events may be required for every ancestor at once. Avoid
    /// allocating a JS object and wrapping the whole DOM path when nobody
    /// can observe the event. Capturing listeners see non-bubbling events.
    pub fn pointer_event_observed(&self, target: NodeId, name: &str, bubbles: bool) -> bool {
        if !self.scripting_enabled {
            return false;
        }
        let key = format!("on{name}");
        let listens = |list: Option<&Vec<Listener>>, at_target: bool| {
            list.is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.capture || bubbles || at_target)
            })
        };
        let win_list = if self.realms.current == 0 {
            self.win_listeners.get(name)
        } else {
            self.events
                .other
                .get(&self.global_obj)
                .and_then(|m| m.get(name))
        };
        let doc_root = self.current_doc_root();
        let doc_list = if self.realms.current == 0 {
            self.doc_listeners.get(name)
        } else if self.events.listened_nodes.contains(&doc_root) {
            self.node_listeners.get(&(doc_root, name.to_owned()))
        } else {
            None
        };
        if listens(win_list, false)
            || listens(doc_list, false)
            || bubbles && self.heap[self.global_obj.0].props.contains_key(&key)
        {
            return true;
        }
        let mut lookup: Option<(NodeId, String)> = None;
        let mut observes = |id: NodeId| {
            let has_node_listener = if self.events.listened_nodes.contains(&id) {
                let pair = lookup.get_or_insert_with(|| (id, name.to_owned()));
                pair.0 = id;
                listens(self.node_listeners.get(pair), id == target)
            } else {
                false
            };
            has_node_listener
                || (bubbles || id == target)
                    && (self
                        .dom_wrappers
                        .get(&id)
                        .is_some_and(|o| self.heap[o.0].props.contains_key(&key))
                        || self
                            .doc
                            .as_element(id)
                            .is_some_and(|e| e.get_attr(&key).is_some()))
        };
        observes(target)
            || self
                .doc
                .event_path(target, bubbles)
                .into_iter()
                .any(observes)
    }

    pub fn client_box(&self, node: NodeId) -> Option<(f32, f32, f32, f32)> {
        crate::view::rect(self, node)
    }

    pub fn set_pointer_active(&mut self, pointer_id: i32, present: bool, buttons_active: bool) {
        if present {
            self.events
                .pointer_capture
                .active_pointers
                .insert(pointer_id, buttons_active);
        } else {
            self.events
                .pointer_capture
                .active_pointers
                .remove(&pointer_id);
        }
    }

    pub fn pointer_capture_target(&self, pointer_id: i32) -> Option<NodeId> {
        self.events
            .pointer_capture
            .capture
            .get(&pointer_id)
            .copied()
            .filter(|&n| crate::realms::is_connected_in_active_doc(self, n))
    }

    /// Returns `(realm, node)` for an active or pending pointer capture target,
    /// if the capturing node is connected to the main document or an active child realm.
    pub fn pointer_capture_realm(&self, pointer_id: i32) -> Option<(u16, NodeId)> {
        let node = self
            .events
            .pointer_capture
            .capture
            .get(&pointer_id)
            .or_else(|| self.events.pointer_capture.pending.get(&pointer_id))
            .copied()?;
        let realm = crate::realms::active_realm_for_node(self, node)?;
        Some((realm, node))
    }

    pub fn has_any_pointer_capture(&self, pointer_id: i32) -> bool {
        self.events
            .pointer_capture
            .capture
            .get(&pointer_id)
            .copied()
            .is_some_and(|id| crate::realms::is_connected_in_active_doc(self, id))
            || self
                .events
                .pointer_capture
                .pending
                .get(&pointer_id)
                .copied()
                .is_some_and(|id| crate::realms::is_connected_in_active_doc(self, id))
    }

    /// Runs W3C Pointer Events §10.1 "Process Pending Pointer Capture", firing
    /// `lostpointercapture` / `gotpointercapture` as needed and returning the
    /// active capture target override (if any).
    pub fn process_pending_pointer_capture(
        &mut self,
        pointer_id: i32,
        base_init: &crate::DomEventInit,
    ) -> Option<NodeId> {
        for _ in 0..8 {
            let active = self.events.pointer_capture.capture.get(&pointer_id).copied();
            let mut pend = self.events.pointer_capture.pending.get(&pointer_id).copied();
            if let Some(p) = pend
                && !crate::realms::is_connected_in_active_doc(self, p)
            {
                self.events.pointer_capture.pending.remove(&pointer_id);
                pend = None;
            }
            let active_connected = active
                .is_some_and(|a| crate::realms::is_connected_in_active_doc(self, a));
            if active == pend && (active.is_none() || active_connected) {
                break;
            }
            if let Some(old) = active {
                self.events.pointer_capture.capture.remove(&pointer_id);
                if !active_connected
                    && self.events.pointer_capture.pending.get(&pointer_id) == Some(&old)
                {
                    self.events.pointer_capture.pending.remove(&pointer_id);
                }
                let owner_doc = self
                    .doc
                    .nodes
                    .get(old.0)
                    .map_or_else(|| self.doc.root(), |n| n.owner_doc);
                let lost_realm = if active_connected {
                    crate::realms::active_realm_for_node(self, old)
                } else if owner_doc == self.doc.root() {
                    Some(0)
                } else {
                    self.realms.active_realm_for_doc(owner_doc)
                };
                if let Some(target_realm) = lost_realm {
                    let lost_target = if active_connected {
                        Some(old)
                    } else {
                        Some(owner_doc)
                    };
                    let (ox, oy) = if active_connected
                        && let Some((left, top, _, _)) = self.client_box(old)
                    {
                        (base_init.client_x - left, base_init.client_y - top)
                    } else {
                        (base_init.offset_x, base_init.offset_y)
                    };
                    self.with_realm(target_realm, |rt| {
                        crate::dispatch_dom_event(
                            rt,
                            lost_target,
                            crate::DomEventInit {
                                event_type: String::from("lostpointercapture"),
                                bubbles: true,
                                cancelable: false,
                                button: 0,
                                offset_x: ox,
                                offset_y: oy,
                                pointer_id: Some(pointer_id),
                                ..base_init.clone()
                            },
                        );
                    });
                }
            }
            let next_pend = self.events.pointer_capture.pending.get(&pointer_id).copied();
            if let Some(new_node) = next_pend {
                if let Some(target_realm) = crate::realms::active_realm_for_node(self, new_node) {
                    self.events.pointer_capture.capture.insert(pointer_id, new_node);
                    let (ox, oy) = if let Some((left, top, _, _)) = self.client_box(new_node) {
                        (base_init.client_x - left, base_init.client_y - top)
                    } else {
                        (base_init.offset_x, base_init.offset_y)
                    };
                    self.with_realm(target_realm, |rt| {
                        crate::dispatch_dom_event(
                            rt,
                            Some(new_node),
                            crate::DomEventInit {
                                event_type: String::from("gotpointercapture"),
                                bubbles: true,
                                cancelable: false,
                                button: 0,
                                offset_x: ox,
                                offset_y: oy,
                                pointer_id: Some(pointer_id),
                                ..base_init.clone()
                            },
                        );
                    });
                } else {
                    self.events.pointer_capture.pending.remove(&pointer_id);
                }
            }
        }
        self.pointer_capture_target(pointer_id)
    }

    /// Implicitly releases pointer capture for `pointer_id` after `pointerup` or `pointercancel`.
    pub fn implicit_release_pointer_capture(
        &mut self,
        pointer_id: i32,
        base_init: &crate::DomEventInit,
    ) {
        self.events.pointer_capture.pending.remove(&pointer_id);
        let _ = self.process_pending_pointer_capture(pointer_id, base_init);
    }

    /// Releases any pointer capture whose capturing element has been removed from the document.
    pub fn release_disconnected_pointer_captures(&mut self) {
        let disconnected: Vec<i32> = self
            .events
            .pointer_capture
            .capture
            .iter()
            .filter_map(|(&pid, &node)| {
                (!crate::realms::is_connected_in_active_doc(self, node)).then_some(pid)
            })
            .collect();
        for pid in disconnected {
            let init = crate::DomEventInit {
                pointer_id: Some(pid),
                ..Default::default()
            };
            let _ = self.process_pending_pointer_capture(pid, &init);
        }
        let stale_pending: Vec<i32> = self
            .events
            .pointer_capture
            .pending
            .iter()
            .filter_map(|(&pid, &node)| {
                (!crate::realms::is_connected_in_active_doc(self, node)).then_some(pid)
            })
            .collect();
        for pid in stale_pending {
            self.events.pointer_capture.pending.remove(&pid);
        }
    }
}

#[cfg(test)]
mod onerror_tests {
    use crate::{DomEventInit, JsRuntime, dispatch_dom_event};
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    fn runtime(html: &str) -> JsRuntime {
        JsRuntime::new(
            parse_html(html),
            Url::parse("https://example.test/page.html").unwrap(),
            HttpClient::new(),
        )
    }

    fn eval_str(rt: &mut JsRuntime, code: &str) -> String {
        let v = rt.eval_script(code).unwrap_or_else(|e| panic!("eval failed: {e}"));
        rt.val_to_string(&v)
    }

    #[test]
    fn window_onerror_receives_five_args_and_strict_true_cancels_error_event() {
        let mut rt = runtime("<!doctype html><html><body></body></html>");
        rt.eval_script(
            r#"
            window.__calls = [];
            window.__listeners = [];
            window.onerror = function(msg, url, line, col, err) {
                window.__calls.push([
                    arguments.length,
                    typeof msg,
                    msg.toLowerCase().includes('kaboom'),
                    typeof url,
                    url,
                    typeof line,
                    line,
                    typeof col,
                    col,
                    err instanceof Error,
                    err && err.message,
                ].join('|'));
                return true;
            };
            window.addEventListener('error', function(e) {
                window.__listeners.push([
                    arguments.length,
                    e instanceof ErrorEvent,
                    typeof e.message,
                    e.filename,
                    typeof e.lineno,
                    typeof e.colno,
                    e.error instanceof Error,
                    e.defaultPrevented,
                ].join('|'));
            });
            "#,
        )
        .unwrap();

        let _ = rt.eval_script("throw new Error('Kaboom!');");

        assert_eq!(
            eval_str(&mut rt, "window.__calls.join(';;')"),
            "5|string|true|string|https://example.test/page.html|number|0|number|0|true|Kaboom!"
        );
        assert_eq!(
            eval_str(&mut rt, "window.__listeners.join(';;')"),
            "1|true|string|https://example.test/page.html|number|number|true|true"
        );
        // No handler crash (`Event Error: ...`) in console!
        assert!(
            !rt.console.iter().any(|c| c.text.starts_with("Event Error:")),
            "unexpected event error: {:?}",
            rt.console
        );
    }

    #[test]
    fn window_onerror_return_false_or_truthy_non_boolean_does_not_cancel() {
        let mut rt = runtime("<!doctype html><html><body></body></html>");
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const results = [];
                const err = new TypeError('bad');
                for (const ret of [false, 1, 'true', undefined, null, true]) {
                    window.onerror = function(msg, url, line, col, e) {
                        results.push([arguments.length, msg, url, line, col, e === err].join(':'));
                        return ret;
                    };
                    const ev = new ErrorEvent('error', {
                        message: 'msg',
                        filename: 'app.js',
                        lineno: 42,
                        colno: 7,
                        error: err,
                        cancelable: true,
                    });
                    const notCanceled = window.dispatchEvent(ev);
                    results.push(String(notCanceled) + '/' + String(ev.defaultPrevented));
                }
                results.join('|');
                "#,
            ),
            "5:msg:app.js:42:7:true|true/false|\
             5:msg:app.js:42:7:true|true/false|\
             5:msg:app.js:42:7:true|true/false|\
             5:msg:app.js:42:7:true|true/false|\
             5:msg:app.js:42:7:true|true/false|\
             5:msg:app.js:42:7:true|false/true"
        );
    }

    #[test]
    fn plain_event_on_window_and_element_onerror_keep_one_arg_semantics() {
        let mut rt = runtime(
            "<!doctype html><html><body>\
             <img id='i1' onerror='window.__inline(arguments.length, event instanceof Event, !(event instanceof ErrorEvent), event.type)'>\
             <img id='i2'>\
             </body></html>",
        );

        rt.eval_script(
            r#"
            window.__out = [];
            window.__inline = function(len, isEv, notErrEv, ty) {
                window.__out.push('inline:' + [len, isEv, notErrEv, ty].join(','));
            };
            // Plain Event('error') on window keeps 1-arg EventHandler & cancels on `return false`
            window.onerror = function(e) {
                window.__out.push('winPlain:' + arguments.length + ',' + (e instanceof Event) + ',' + (e instanceof ErrorEvent));
                return false;
            };
            const plain = new Event('error', { cancelable: true });
            const plainRes = window.dispatchEvent(plain);
            window.__out.push('plainCanceled:' + (!plainRes) + ',' + plain.defaultPrevented);

            // Returning true on plain Event('error') must NOT cancel
            window.onerror = function() { return true; };
            const plain2 = new Event('error', { cancelable: true });
            window.dispatchEvent(plain2);
            window.__out.push('plain2Canceled:' + plain2.defaultPrevented);

            // Element onerror IDL property keeps 1-arg EventHandler even for ErrorEvent
            const i2 = document.getElementById('i2');
            i2.onerror = function(e) {
                window.__out.push('imgIdl:' + arguments.length + ',' + (e instanceof ErrorEvent));
                return false;
            };
            const imgEv = new ErrorEvent('error', { message: 'x', cancelable: true });
            i2.dispatchEvent(imgEv);
            window.__out.push('imgCanceled:' + imgEv.defaultPrevented);
            "#,
        )
        .unwrap();

        let i1 = rt.doc.get_element_by_id("i1").unwrap();
        dispatch_dom_event(
            &mut rt,
            Some(i1),
            DomEventInit {
                event_type: "error".into(),
                bubbles: false,
                ..Default::default()
            },
        );

        assert_eq!(
            eval_str(&mut rt, "window.__out.join('|')"),
            "winPlain:1,true,false|plainCanceled:true,true|plain2Canceled:false|imgIdl:1,true|imgCanceled:true|inline:1,true,true,error"
        );
    }

    #[test]
    fn syntax_error_and_reentrant_error_reporting_mode() {
        let mut rt = runtime("<!doctype html><html><body></body></html>");
        rt.eval_script(
            r#"
            window.__count = 0;
            window.__isSyntax = false;
            window.onerror = function(msg, url, line, col, err) {
                window.__count++;
                if (err instanceof SyntaxError) window.__isSyntax = true;
                // Re-entrant uncaught error from inline script must be suppressed by error reporting mode.
                if (window.__count === 1) {
                    const s = document.createElement('script');
                    s.textContent = 'throw new Error("nested");';
                    document.body.appendChild(s);
                }
                return true;
            };
            "#,
        )
        .unwrap();

        let _ = rt.eval_script("function broken( {");
        assert_eq!(
            eval_str(&mut rt, "window.__count + ':' + window.__isSyntax"),
            "1:true"
        );
    }

    #[test]
    fn wheel_event_constructor_constants_and_dispatch_properties() {
        let mut rt = runtime("<!doctype html><html><body><div id='box'></div></body></html>");
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const e = new WheelEvent('wheel', {
                    deltaX: '12.5',
                    deltaY: 64,
                    deltaZ: 1,
                    deltaMode: 1,
                    clientX: 40,
                    clientY: 50,
                    bubbles: true,
                    cancelable: true,
                });
                [
                    e instanceof WheelEvent,
                    e instanceof MouseEvent,
                    WheelEvent.DOM_DELTA_PIXEL,
                    WheelEvent.DOM_DELTA_LINE,
                    WheelEvent.DOM_DELTA_PAGE,
                    e.DOM_DELTA_PIXEL,
                    e.deltaX,
                    e.deltaY,
                    e.deltaZ,
                    e.deltaMode,
                    e.clientX,
                    e.clientY,
                    e.bubbles,
                    e.cancelable,
                ].join('|');
                "#,
            ),
            "true|true|0|1|2|0|12.5|64|1|1|40|50|true|true"
        );

        rt.eval_script(
            r#"
            window.__seen = null;
            document.getElementById('box').addEventListener('wheel', ev => {
                window.__seen = [
                    ev instanceof WheelEvent,
                    ev.type,
                    ev.deltaX,
                    ev.deltaY,
                    ev.deltaZ,
                    ev.deltaMode,
                    ev.wheelDeltaY,
                    ev.clientX,
                    ev.clientY,
                    ev.bubbles,
                    ev.cancelable,
                ].join('|');
                ev.preventDefault();
            });
            "#,
        )
        .unwrap();

        let box_id = rt.doc.get_element_by_id("box").unwrap();
        let prevented = dispatch_dom_event(
            &mut rt,
            Some(box_id),
            DomEventInit {
                event_type: "wheel".into(),
                client_x: 15.0,
                client_y: 25.0,
                delta_x: -16.0,
                delta_y: 64.0,
                delta_z: 0.0,
                delta_mode: 0,
                bubbles: true,
                cancelable: true,
                ..Default::default()
            },
        );
        assert!(prevented);
        assert_eq!(
            eval_str(&mut rt, "window.__seen"),
            "true|wheel|-16|64|0|0|-120|15|25|true|true"
        );
    }

    #[test]
    fn wheel_listener_tracking_covers_all_registration_forms() {
        let mut rt = runtime("<!doctype html><html><body><div id='box'></div></body></html>");
        assert!(!rt.has_wheel_listener());

        // 1. window addEventListener / removeEventListener
        rt.eval_script("window.__h = () => {}; window.addEventListener('wheel', window.__h);")
            .unwrap();
        assert!(rt.has_wheel_listener());
        rt.eval_script("window.removeEventListener('wheel', window.__h);")
            .unwrap();
        assert!(!rt.has_wheel_listener());

        // 2. document capture listener
        rt.eval_script("document.addEventListener('wheel', window.__h, { capture: true });")
            .unwrap();
        assert!(rt.has_wheel_listener());
        rt.eval_script("document.removeEventListener('wheel', window.__h, { capture: true });")
            .unwrap();
        assert!(!rt.has_wheel_listener());

        // 3. element mousewheel listener
        rt.eval_script("document.getElementById('box').addEventListener('mousewheel', window.__h);")
            .unwrap();
        assert!(rt.has_wheel_listener());
        rt.eval_script("document.getElementById('box').removeEventListener('mousewheel', window.__h);")
            .unwrap();
        assert!(!rt.has_wheel_listener());

        // 4. onwheel JS property on element and window
        rt.eval_script("document.getElementById('box').onwheel = window.__h;")
            .unwrap();
        assert!(rt.has_wheel_listener());
        rt.eval_script("document.getElementById('box').onwheel = null;")
            .unwrap();
        assert!(!rt.has_wheel_listener());
        rt.eval_script("window.onwheel = window.__h;").unwrap();
        assert!(rt.has_wheel_listener());
        rt.eval_script("window.onwheel = null;").unwrap();
        assert!(!rt.has_wheel_listener());

        // 5. HTML onwheel attribute set and removed
        rt.eval_script("document.getElementById('box').setAttribute('onwheel', 'return false;');")
            .unwrap();
        assert!(rt.has_wheel_listener());
        rt.eval_script("document.getElementById('box').removeAttribute('onwheel');")
            .unwrap();
        assert!(!rt.has_wheel_listener());
    }

    #[test]
    fn select_yield_prepends_remaining_events_before_newly_queued() {
        let mut rt = runtime(
            r#"<!doctype html><html><body>
            <input id="a" value="abcd"><input id="b" value="abcd"><input id="c" value="abcd">
            </body></html>"#,
        );
        rt.eval_script(
            r#"
            window.__log = [];
            const a = document.getElementById('a');
            const b = document.getElementById('b');
            const c = document.getElementById('c');
            a.addEventListener('select', () => {
                __log.push('a');
                if (__log.length === 1) {
                    __log.push('a-queues');
                    c.setSelectionRange(0, 1);
                }
            });
            b.addEventListener('select', () => __log.push('b'));
            c.addEventListener('select', () => __log.push('c'));
            a.setSelectionRange(0, 1);
            b.setSelectionRange(0, 1);
            "#,
        )
        .unwrap();
        assert_eq!(rt.events.pending_select.len(), 2);
        let interrupt = crate::Interrupt::default();
        interrupt.request_yield();
        assert!(interrupt.run(0, || rt.flush_select_events()));
        assert_eq!(eval_str(&mut rt, "__log.join('|')"), "a|a-queues");
        // The remaining original event stays ahead of the listener-queued one.
        assert_eq!(rt.events.pending_select.len(), 2);
        interrupt.clear_yield();
        assert!(interrupt.run(0, || rt.flush_select_events()));
        assert!(rt.events.pending_select.is_empty());
        assert_eq!(eval_str(&mut rt, "__log.join('|')"), "a|a-queues|b|c");
    }

    #[test]
    fn relay_event_capture_preserves_toggle_event_state() {
        let mut rt = runtime("<!doctype html><html><body></body></html>");
        let event = super::create(&mut rt, "toggle", true);
        super::set_event_state(&mut rt, event, "closed", "open");
        let copy = super::RelayEvent::capture(&rt, event);
        assert_eq!(copy.interface, "ToggleEvent");
        let old = copy
            .fields
            .iter()
            .find(|(name, _)| *name == "oldState")
            .map(|(_, value)| value);
        let new = copy
            .fields
            .iter()
            .find(|(name, _)| *name == "newState")
            .map(|(_, value)| value);
        assert_eq!(
            old.map(|value| rt.val_to_string(value)).as_deref(),
            Some("closed")
        );
        assert_eq!(
            new.map(|value| rt.val_to_string(value)).as_deref(),
            Some("open")
        );
    }

    #[test]
    fn coalesced_toggle_requeues_at_end_with_original_old_state() {
        let mut rt = runtime(
            r#"<!doctype html><html><body>
            <details id="a"><summary>A</summary></details>
            <details id="b"><summary>B</summary></details>
            </body></html>"#,
        );
        rt.eval_script(
            r#"
            const a = document.getElementById('a');
            const b = document.getElementById('b');
            a.open = true;
            b.open = true;
            a.open = false;
            "#,
        )
        .unwrap();
        let a = rt.doc.get_element_by_id("a").unwrap();
        let b = rt.doc.get_element_by_id("b").unwrap();
        assert_eq!(rt.events.pending_toggle.len(), 2);
        let first = rt.events.pending_toggle[0];
        let second = rt.events.pending_toggle[1];
        assert_eq!((first.1, first.3, first.4), (b, "closed", "open"));
        assert_eq!((second.1, second.3, second.4), (a, "closed", "closed"));
    }

    #[test]
    fn select_event_queued_from_parent_uses_control_realm() {
        let mut rt = runtime("<!doctype html><html><body></body></html>");
        let value = rt
            .eval_script(
                r#"
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const d = f.contentDocument;
                d.body.innerHTML = '<input id="i" value="abcdef">';
                d.getElementById('i');
                "#,
            )
            .unwrap();
        let node = crate::web_apis::unwrap_dom_node(&rt, &value).expect("child input");
        assert_eq!(rt.realms.current, 0);
        rt.queue_select_event(node);
        let (realm, target) = rt.events.pending_select[0];
        assert_eq!(target, node);
        assert_ne!(realm, 0, "child control must queue in its own realm");
        assert!(rt.is_live_context_realm(realm));
    }
}
