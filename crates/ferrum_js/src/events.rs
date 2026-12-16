//! DOM event targets. The dispatch path is fixed before invoking JavaScript.
//! Listener lists are snapshotted separately for each target and phase.
use crate::{
    ConsoleEntry, JsRuntime, JsVal, LogLevel, ObjId,
    value::ObjectKind,
    web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::NodeId;
use std::collections::{HashMap, HashSet};

pub(crate) mod web_storage;
mod progress;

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
pub(crate) struct State {
    order: u64,
    other: HashMap<ObjId, HashMap<String, Vec<Listener>>>,
    handlers: HashMap<ObjId, HashMap<String, u64>>,
    dispatching: HashSet<ObjId>,
    failed: HashSet<ObjId>,
    paths: HashMap<ObjId, Vec<ObjId>>,
    passive: HashSet<ObjId>,
    events: HashSet<ObjId>,
    pub(crate) storage: HashMap<ObjId, web_storage::Details>,
    counters: HashMap<ObjId, progress::Counters>,
    signals: HashMap<ObjId, Signal>,
}
#[derive(Default)]
struct Signal {
    deadline: Option<f64>,
    sources: Vec<ObjId>,
    aborted: bool,
}

impl State {
    pub(crate) fn is_event_or_signal(&self, id: ObjId) -> bool {
        self.events.contains(&id) || self.signals.contains_key(&id)
    }
    fn next(&mut self) -> u64 {
        self.order = self.order.wrapping_add(1);
        self.order
    }
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.dispatching
            .iter()
            .copied()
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
        self.counters.retain(|o,_|marked[o.0]);
        self.storage.retain(|o, _| marked[o.0]);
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
        self.signals.values().any(|s| s.deadline.is_some())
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
    if id == rt.global_obj {
        return rt.win_listeners.entry(name.to_owned()).or_default();
    }
    match kind(rt, id) {
        Some(n) if n == rt.doc.root() => rt.doc_listeners.entry(name.to_owned()).or_default(),
        Some(n) => rt.node_listeners.entry((n, name.to_owned())).or_default(),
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
    if id == rt.global_obj {
        return rt.win_listeners.get(name);
    }
    match kind(rt, id) {
        Some(n) if n == rt.doc.root() => rt.doc_listeners.get(name),
        Some(n) => rt.node_listeners.get(&(n, name.to_string())),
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
            && matches!(rt.heap[cb.0].kind, ObjectKind::Function(_))
        {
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
        || kind(rt, target).is_some_and(|n| {
            n == rt.doc.root() || Some(n) == rt.doc.body() || Some(n) == rt.doc.document_element()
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
pub(crate) fn install_window(rt: &mut JsRuntime) {
    rt.set_global_fn("addEventListener", add);
    rt.set_global_fn("removeEventListener", remove);
    rt.set_global_fn("dispatchEvent", dispatch_from_script);
}
fn stop(rt: &mut JsRuntime, ev: ObjId, immediate: bool) {
    rt.set_prop_raw(ev, "_stopped", JsVal::Bool(true));
    rt.set_prop_raw(ev, "cancelBubble", JsVal::Bool(true));
    if immediate {
        rt.set_prop_raw(ev, "_imm_stopped", JsVal::Bool(true));
    }
}
fn cancel(rt: &mut JsRuntime, ev: ObjId) {
    if own(rt, ev, "cancelable").to_bool() && !rt.events.passive.contains(&ev) {
        rt.set_prop_raw(ev, "defaultPrevented", JsVal::Bool(true));
        rt.set_prop_raw(ev, "returnValue", JsVal::Bool(false));
    }
}

fn report(rt: &mut JsRuntime, error: JsVal) {
    let msg = rt.format_console_val(&error, 0);
    rt.console.push(ConsoleEntry {
        level: LogLevel::Error,
        text: format!("Event Error: {msg}"),
    });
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
    rt.begin_task();
    match rt.call_function(cb, JsVal::Object(receiver), &[JsVal::Object(event)]) {
        Ok(JsVal::Bool(false)) if handler => cancel(rt, event),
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
    let key = format!("on{name}");
    if let Some(&f)=rt.requests.targets.get(&id).and_then(|handlers|handlers.get(key.as_str())){
        call(rt,f,id,event,true);
        return;
    }
    if let Some(f) = rt.indexed.callback(id, &key) {
        call(rt, f, id, event, true);
        return;
    }
    if let Some(prop) = rt.heap[id.0].props.get(&key) {
        if let JsVal::Object(f) = prop.value
            && matches!(rt.heap[f.0].kind, ObjectKind::Function(_))
        {
            call(rt, f, id, event, true);
        }
        return;
    }
    let node = if id == rt.global_obj && name == "load" {
        rt.doc.body()
    } else {
        kind(rt, id)
    };
    // Inline source belongs to the node's own realm and CSP. A frame copy
    // can expose attributes to its same-origin parent, but must never run
    // its handler a second time in that parent or revive sandboxed code.
    if node.is_some_and(|n| rt.doc.nodes[n.0].owner_doc != rt.doc.root()) {
        return;
    }
    if crate::trusted::handler(&key)
        && let Some(code) = node.and_then(|n| rt.doc.get_attribute(n, &key))
        && rt
            .csp
            .as_ref()
            .is_none_or(|p| p.allows_handler_source(&code))
        && let Ok(JsVal::Object(f)) = rt.eval_script(&format!("(function(event) {{ {code}\n}})"))
    {
        call(rt, f, id, event, true);
    }
}
fn phase(rt: &mut JsRuntime, id: ObjId, name: &str, ev: ObjId, capture: bool, at_target: bool) {
    if own(rt, ev, "_stopped").to_bool() {
        return;
    }
    rt.set_prop_raw(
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
    rt.set_prop_raw(ev, "currentTarget", JsVal::Object(id));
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
    for listener in callbacks.into_iter().filter(|l| l.capture == capture) {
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
        let proto = rt.heap[event.0].proto;
        let interface = [
            "KeyboardEvent", "MouseEvent", "PointerEvent", "WheelEvent", "FocusEvent",
            "InputEvent", "SubmitEvent", "CustomEvent", "UIEvent",
        ].into_iter().find(|ty| prototype(rt, ty).is_some_and(|p| Some(p) == proto))
            .unwrap_or("Event");
        let fields = [
            "bubbles", "cancelable", "composed", "defaultPrevented", "returnValue",
            "altKey", "ctrlKey", "shiftKey", "metaKey", "isComposing", "repeat", "isPrimary",
            "detail", "data", "inputType", "key", "code", "location", "keyCode", "charCode",
            "which", "button", "buttons", "clientX", "clientY", "screenX", "screenY",
            "deltaX", "deltaY", "deltaZ", "deltaMode", "pointerId", "pointerType",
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
    if rt.events.dispatching.is_empty() {
        rt.begin_task();
    }
    if !rt.scripting_enabled || !rt.events.dispatching.insert(ev) {
        return (false, false);
    }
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
        // context never propagate events to this window.
        if name != "load" && path.last().and_then(|&o| kind(rt, o)) == Some(rt.doc.root()) {
            path.push(rt.global_obj);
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
        }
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
    rt.events.paths.insert(ev, path);
    let previous = own(rt, rt.global_obj, "event");
    rt.set_prop_raw(rt.global_obj, "event", JsVal::Object(ev));
    let run = |rt: &mut JsRuntime, (o, target, rel): &(ObjId, JsVal, JsVal), capture: bool| {
        let at_target = matches!(target,JsVal::Object(t) if *o==*t);
        if !capture && !bubbles && !at_target {
            return;
        }
        rt.set_prop_raw(ev, "target", target.clone());
        rt.set_prop_raw(ev, "srcElement", target.clone());
        if related.is_some() {
            rt.set_prop_raw(ev, "relatedTarget", rel.clone());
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
        rt.set_prop_raw(ev, "target", value.clone());
        rt.set_prop_raw(ev, "srcElement", value);
        if related.is_some() {
            rt.set_prop_raw(
                ev,
                "relatedTarget",
                if clear { JsVal::Null } else { rel.clone() },
            );
        }
    }
    rt.set_prop_raw(rt.global_obj, "event", previous);
    rt.set_prop_raw(ev, "eventPhase", JsVal::Number(0.0));
    rt.set_prop_raw(ev, "currentTarget", JsVal::Null);
    for k in ["_stopped", "_imm_stopped", "cancelBubble"] {
        rt.set_prop_raw(ev, k, JsVal::Bool(false));
    }
    rt.events.dispatching.remove(&ev);
    let prevented = own(rt, ev, "defaultPrevented").to_bool();
    if rt.events.dispatching.is_empty() {
        rt.drain_microtasks();
    }
    (prevented, rt.events.failed.remove(&ev))
}

fn init(rt: &mut JsRuntime, ev: ObjId, name: &str, bubbles: bool, cancelable: bool) {
    rt.events.events.insert(ev);
    rt.set_prop_raw(ev, "__initialized", JsVal::Bool(true));
    rt.set_prop_raw(ev, "type", JsVal::str(name));
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(bubbles));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(cancelable));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(false));
    rt.set_prop_raw(ev, "defaultPrevented", JsVal::Bool(false));
    rt.set_prop_raw(ev, "returnValue", JsVal::Bool(true));
    rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(false));
    rt.set_prop_raw(ev, "timeStamp", JsVal::Number(rt.now_ms()));
    rt.set_prop_raw(ev, "eventPhase", JsVal::Number(0.0));
    rt.set_prop_raw(ev, "target", JsVal::Null);
    rt.set_prop_raw(ev, "currentTarget", JsVal::Null);
    for k in ["_stopped", "_imm_stopped", "cancelBubble"] {
        rt.set_prop_raw(ev, k, JsVal::Bool(false));
    }
}

fn event_ctor(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let Some(ev) = object(this).filter(|&o| o != rt.global_obj) else {
        return Err(rt.throw_str("TypeError: Event requires new"));
    };
    let name = args
        .first()
        .map(|v| rt.val_to_string(v))
        .unwrap_or_default();
    init(rt, ev, &name, false, false);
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
        ] {
            let v = rt.get_prop(opts, k)?;
            if !matches!(v, JsVal::Undefined) {
                rt.set_prop_raw(ev, k, JsVal::Bool(v.to_bool()));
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
        ] {
            let v = rt.get_prop(opts, k)?;
            if !matches!(v, JsVal::Undefined) {
                rt.set_prop_raw(ev, k, v);
            }
        }
    }
    Ok(JsVal::Object(ev))
}
fn legacy_init(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    if let Some(ev) = object(this)
        && rt.events.events.contains(&ev)
        && !rt.events.dispatching.contains(&ev)
    {
        let name = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        init(
            rt,
            ev,
            &name,
            args.get(1).is_some_and(JsVal::to_bool),
            args.get(2).is_some_and(JsVal::to_bool),
        );
    }
    Ok(JsVal::Undefined)
}
pub(crate) fn prototype(rt: &JsRuntime, interface: &str) -> Option<ObjId> {
    let ctor = object(own(rt, rt.global_obj, interface))?;
    object(own(rt, ctor, "prototype"))
}
pub(crate) fn create_as(rt: &mut JsRuntime, interface: &str, ty: &str, trusted: bool) -> ObjId {
    let proto = prototype(rt, interface)
        .or_else(|| prototype(rt, "Event"))
        .unwrap_or(rt.object_proto);
    let ev = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    if interface=="ProgressEvent" {rt.events.counters.insert(ev,Default::default());}
    if interface == "StorageEvent" {
        rt.events.storage.insert(ev, Default::default());
    }
    init(rt, ev, ty, false, false);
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
    rt.set_prop_raw(ev, "__initialized", JsVal::Bool(false));
    JsVal::Object(ev)
}
pub(crate) fn create(rt: &mut JsRuntime, ty: &str, trusted: bool) -> ObjId {
    let interface = match ty {
        "click" | "auxclick" | "contextmenu" => "PointerEvent",
        "dblclick" | "mousedown" | "mouseup" | "mousemove" | "mouseenter" | "mouseleave"
        | "mouseover" | "mouseout" => "MouseEvent",
        "pointerdown" | "pointermove" | "pointerup" | "pointerover" | "pointerout"
        | "pointerenter" | "pointerleave" | "pointercancel" => "PointerEvent",
        "keydown" | "keyup" | "keypress" => "KeyboardEvent",
        "input" | "beforeinput" => "InputEvent",
        "submit" => "SubmitEvent",
        "focus" | "focusin" | "blur" | "focusout" => "FocusEvent",
        "wheel" => "WheelEvent",
        "message" => "MessageEvent",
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
        _ => "Event",
    };
    create_as(rt, interface, ty, trusted)
}
pub(crate) use progress::create as progress;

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
    ] {
        let base = prototype(rt, parent).unwrap_or(rt.object_proto);
        let proto = rt.alloc_obj(Some(base), ObjectKind::Ordinary);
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
            rt.set_native_method(proto, "initCustomEvent", |rt, this, args| {
                legacy_init(rt, this.clone(), args)?;
                if let Some(id) = object(this)
                    && !rt.events.dispatching.contains(&id)
                {
                    rt.set_prop_raw(id, "detail", args.get(3).cloned().unwrap_or(JsVal::Null));
                }
                Ok(JsVal::Undefined)
            });
        } else if name == "UIEvent" {
            rt.set_prop_raw(proto, "detail", JsVal::Number(0.));
            rt.set_native_method(proto, "initUIEvent", |rt, this, args| {
                legacy_init(rt, this.clone(), args)?;
                if let Some(id) = object(this)
                    && !rt.events.dispatching.contains(&id)
                {
                    rt.set_prop_raw(id, "view", args.get(3).cloned().unwrap_or(JsVal::Null));
                    rt.set_prop_raw(
                        id,
                        "detail",
                        args.get(4).cloned().unwrap_or(JsVal::Number(0.)),
                    );
                }
                Ok(JsVal::Undefined)
            });
        }
    }
    if !rt.workers.dedicated() {
        web_storage::install(rt);
    }
    progress::install(rt);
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
    let why = if matches!(reason, JsVal::Undefined) {
        throw_dom_exception(rt, 20, "AbortError")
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
        crate::streams::signal_aborted(rt, o, why.clone());
        let e = create(rt, "abort", true);
        dispatch(rt, o, e);
    }
}
pub(crate) fn tick(rt: &mut JsRuntime, now: f64) -> bool {
    let due = rt
        .events
        .signals
        .iter()
        .filter_map(|(&id, s)| s.deadline.is_some_and(|d| now >= d).then_some(id))
        .collect::<Vec<_>>();
    for &id in &due {
        let why = throw_dom_exception(rt, 23, "TimeoutError");
        abort(rt, id, why);
    }
    !due.is_empty()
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
        if listens(self.win_listeners.get(name), false)
            || listens(self.doc_listeners.get(name), false)
            || bubbles && self.heap[self.global_obj.0].props.contains_key(&key)
        {
            return true;
        }
        let mut lookup = (target, name.to_owned());
        let mut observes = |id: NodeId| {
            lookup.0 = id;
            listens(self.node_listeners.get(&lookup), id == target)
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
}
