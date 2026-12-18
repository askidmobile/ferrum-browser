//! Messages crossing realms contain data only. Never share object identifiers,
//! runtime handles, callbacks, or a DOM tree across origins.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{JsFunction, ObjectKind},
    web_apis::{create_blank_html_subdoc, throw_dom_exception, wrap_sub_document},
};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_net::Url;
use std::collections::{HashMap, HashSet, VecDeque};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
pub(crate) mod live;
pub use live::{link_child, refresh_child};

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub enum Endpoint {
    Local,
    Parent,
    Top,
    Child(NodeId),
}

/// Host-facing navigation override for an `<iframe>` initiated by a child
/// realm's `Location` API or `<form>` submission without mutating the `src` attribute.
#[derive(Clone)]
pub enum FrameNav {
    Url(Url, Option<ferrum_net::ReferrerPolicy>),
    Form(ferrum_net::HttpRequest),
}

impl FrameNav {
    pub fn url(&self) -> &Url {
        match self {
            Self::Url(u, _) => u,
            Self::Form(req) => &req.url,
        }
    }
}

#[derive(Default)]
pub struct FrameState {
    pub restricted: HashSet<NodeId>,
    pub(crate) proxies: HashMap<Endpoint, ObjId>,
    pub outbox: VecDeque<Message>,
    pub opaque: bool,
    pub forms_disabled: bool,
    pub host_managed: bool,
    pub waiting: usize,
    pub written_docs: HashMap<NodeId, (u64, String)>,
    pub write_seq: u64,
    pub nav_overrides: HashMap<NodeId, (u64, FrameNav)>,
    pub nav_seq: u64,
    mirrors: HashMap<NodeId, live::Mirror>,
    functions: live::Functions,
    embedding: Option<(NodeId, NodeId)>,
    parent: Weak<RefCell<JsRuntime>>,
}

impl FrameState {
    pub(crate) fn has_mirror(&self, sub: NodeId) -> bool {
        self.mirrors.contains_key(&sub)
    }
}

enum Data {
    Null,
    Undefined,
    Number(f64),
    BigInt(crate::value::BigInt),
    Bool(bool),
    Text(String),
    Array(Vec<Data>),
    Fields(Vec<(String, Data)>),
}
pub struct Message {
    pub to: Endpoint,
    data: crate::structured::Snapshot,
    origin: String,
    destination: Option<String>,
}

fn copy_data(
    rt: &JsRuntime,
    val: &JsVal,
    depth: usize,
    remaining: &mut usize,
    seen: &mut HashSet<ObjId>,
) -> Option<Data> {
    if depth > 48 || ferrum_platform::stack_is_low() {
        return None;
    }
    *remaining = remaining.checked_sub(32)?;
    Some(match val {
        JsVal::Null => Data::Null,
        JsVal::Undefined => Data::Undefined,
        JsVal::Bool(v) => Data::Bool(*v),
        JsVal::Number(n) => Data::Number(*n),
        JsVal::BigInt(n) => {
            *remaining = remaining.checked_sub(n.bits().div_ceil(8))?;
            Data::BigInt(n.clone())
        }
        JsVal::Str(s) => {
            *remaining = remaining.checked_sub(s.len())?;
            Data::Text(s.to_string())
        }
        JsVal::Symbol(_) => return None,
        JsVal::Object(o) => {
            if !seen.insert(*o) {
                return None;
            }
            let obj = &rt.heap[o.0];
            let out = match &obj.kind {
                ObjectKind::Array(a) => {
                    let mut vals = Vec::new();
                    for item in a {
                        vals.push(copy_data(rt, item, depth + 1, remaining, seen)?);
                    }
                    Data::Array(vals)
                }
                ObjectKind::Ordinary if *o != rt.global_obj => {
                    let mut fields = Vec::new();
                    for (key, slot) in &obj.props {
                        *remaining = remaining.checked_sub(key.len())?;
                        fields.push((
                            key.as_ref().to_owned(),
                            copy_data(rt, &slot.value, depth + 1, remaining, seen)?,
                        ));
                    }
                    Data::Fields(fields)
                }
                _ => return None,
            };
            seen.remove(o);
            out
        }
    })
}
fn restore(rt: &mut JsRuntime, data: Data) -> JsVal {
    match data {
        Data::Null => JsVal::Null,
        Data::Undefined => JsVal::Undefined,
        Data::Number(n) => JsVal::Number(n),
        Data::BigInt(n) => JsVal::BigInt(n),
        Data::Bool(b) => JsVal::Bool(b),
        Data::Text(s) => JsVal::str(s),
        Data::Array(a) => {
            let items = a.into_iter().map(|v| restore(rt, v)).collect();
            JsVal::Object(rt.alloc_array(items))
        }
        Data::Fields(f) => {
            let o = rt.alloc_plain_obj();
            for (k, v) in f {
                let value = restore(rt, v);
                rt.set_prop_raw(o, &k, value);
            }
            JsVal::Object(o)
        }
    }
}
fn origin(rt: &JsRuntime) -> String {
    if rt.frames.opaque || !matches!(rt.base_url.scheme.as_str(), "http" | "https") {
        "null".into()
    } else {
        rt.base_url.origin()
    }
}
pub(crate) fn origin_string(rt: &JsRuntime) -> String {
    origin(rt)
}
fn post(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let target_realm = match this {
        JsVal::Object(o) => rt.realms.realm_for_global(o),
        JsVal::Undefined | JsVal::Null => Some(rt.realms.current),
        _ => None,
    };
    let sender = origin(rt);
    let target = match args.get(1) {
        Some(opts @ JsVal::Object(_)) => match rt.get_prop(opts, "targetOrigin")? {
            JsVal::Undefined => "/".into(),
            v => rt.val_to_string(&v),
        },
        None | Some(JsVal::Undefined) => "/".into(),
        Some(v) => rt.val_to_string(v),
    };
    let destination = match target.as_str() {
        "*" => None,
        "/" => Some(sender.clone()),
        _ => Some(
            Url::parse(&target)
                .map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))?
                .origin(),
        ),
    };
    if let Some(to_realm) = target_realm
        && (to_realm != 0 || rt.realms.caller != 0)
    {
        if !rt.realms.is_active(to_realm) {
            return Ok(JsVal::Undefined);
        }
        let data = crate::structured::Snapshot::capture(
            rt,
            args.first().unwrap_or(&JsVal::Undefined),
            512 * 1024,
        )?;
        let msg = crate::realms::InHeapMessage {
            from_realm: rt.realms.caller,
            to_realm,
            data,
            origin: sender,
            destination,
        };
        if !rt.realms.enqueue_message(msg) {
            return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
        }
        return Ok(JsVal::Undefined);
    }
    let to = if target_realm == Some(0) {
        Endpoint::Local
    } else {
        match this {
            JsVal::Object(o) => rt
                .frames
                .proxies
                .iter()
                .find_map(|(&target, &id)| (id == o).then_some(target))
                .ok_or_else(|| rt.throw_str("TypeError: invalid window receiver"))?,
            _ => Endpoint::Local,
        }
    };
    if rt.frames.outbox.len() >= 128 {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let data = crate::structured::Snapshot::capture(
        rt,
        args.first().unwrap_or(&JsVal::Undefined),
        512 * 1024,
    )?;
    rt.frames.outbox.push_back(Message {
        to,
        data,
        origin: sender,
        destination,
    });
    Ok(JsVal::Undefined)
}

pub(crate) fn install(rt: &mut JsRuntime) {
    rt.set_global_fn("postMessage", post);
    rt.set_global("frameElement", JsVal::Null);
    rt.set_global("origin", JsVal::str(origin(rt)));
}
pub(crate) fn proxy(rt: &mut JsRuntime, target: Endpoint) -> JsVal {
    if target == Endpoint::Local {
        return JsVal::Object(rt.global_obj);
    }
    if let Some(&id) = rt.frames.proxies.get(&target) {
        return JsVal::Object(id);
    }
    if let Endpoint::Child(frame) = target {
        // An initially restricted window may later commit a same-origin
        // document. Check access in every trap, including retained references.
        return child_window_proxy(rt, frame);
    }
    let win = rt.alloc_plain_obj();
    rt.frames.proxies.insert(target, win);
    rt.set_native_method(win, "postMessage", post);
    rt.set_prop_raw(win, "closed", JsVal::Bool(false));
    rt.set_prop_raw(win, "self", JsVal::Object(win));
    rt.set_prop_raw(win, "window", JsVal::Object(win));
    JsVal::Object(win)
}

fn current_frame(rt: &JsRuntime, handler: ObjId) -> Option<NodeId> {
    let JsVal::Number(n) = rt.heap[handler.0].props.get("__frame")?.value else {
        return None;
    };
    let frame = NodeId(n as usize);
    let proxy = rt.frames.proxies.get(&Endpoint::Child(frame))?;
    matches!(rt.heap[proxy.0].kind, ObjectKind::Proxy { handler: current, .. } if current == handler)
        .then_some(frame)
}

fn frame_window_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let handler = match this {
        JsVal::Object(id) => id,
        _ => return Err(rt.throw_str("TypeError: invalid frame window receiver")),
    };
    let target = match args.first() {
        Some(JsVal::Object(id)) => *id,
        _ => return Ok(JsVal::Undefined),
    };
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    let receiver = args.get(2).cloned().unwrap_or(JsVal::Object(handler));
    let Some(frame) = current_frame(rt, handler) else {
        return Ok(if key == "closed" { JsVal::Bool(true) } else { JsVal::Undefined });
    };
    let proxy_val = match &receiver {
        JsVal::Object(_) => receiver.clone(),
        _ => rt
            .frames
            .proxies
            .get(&Endpoint::Child(frame))
            .map(|&id| JsVal::Object(id))
            .unwrap_or(JsVal::Undefined),
    };
    match key.as_str() {
        "window" | "self" | "frames" => return Ok(proxy_val),
        "parent" => {
            let parent_obj = crate::realms::connected_active_realm(rt, frame)
                .and_then(|r| rt.realms.meta(r))
                .map_or(rt.global_obj, |m| m.global_obj);
            return Ok(JsVal::Object(parent_obj));
        }
        "top" => {
            let top_val = rt.with_realm(0, |rt| {
                rt.get_prop(&JsVal::Object(rt.global_obj), "top")
                    .unwrap_or(JsVal::Object(rt.global_obj))
            });
            return Ok(top_val);
        }
        "closed" => return Ok(JsVal::Bool(false)),
        "postMessage" => {
            if let JsVal::Object(id) = rt.get_prop(&JsVal::Object(handler), "__post")? {
                return Ok(JsVal::Object(id));
            }
            let id = rt.alloc_native_fn("postMessage", post);
            rt.heap[id.0].constructible = false;
            rt.set_hidden(handler, "__post", JsVal::Object(id));
            return Ok(JsVal::Object(id));
        }
        _ if rt.frames.restricted.contains(&frame)
            || crate::realms::is_restricted_iframe(rt, frame) =>
        {
            return Ok(JsVal::Undefined)
        }
        "document" => {
            let sub = if let Some(&doc) = rt.iframe_docs.get(&frame) {
                doc
            } else {
                let doc = create_blank_html_subdoc(rt, "");
                rt.iframe_docs.insert(frame, doc);
                doc
            };
            let doc_val = wrap_sub_document(rt, sub);
            if let JsVal::Object(doc_obj) = doc_val {
                rt.set_prop_raw(doc_obj, "defaultView", proxy_val);
                return Ok(JsVal::Object(doc_obj));
            }
            return Ok(doc_val);
        }
        "location" => return Ok(JsVal::Object(rt.location)),
        _ => {}
    }
    if rt.heap[target.0].props.contains_key(key.as_str()) {
        return rt.get_prop(&JsVal::Object(target), &key);
    }
    if let Some(result) = live::window_get(rt, frame, &key) {
        return result;
    }
    let global = rt.global_obj;
    let val = rt.get_prop(&JsVal::Object(global), &key)?;
    if let JsVal::Object(fid) = val {
        if rt.is_callable(fid) {
            let wrappers = match rt.get_prop(&JsVal::Object(handler), "__wrappers")? {
                JsVal::Object(id) => id,
                _ => return Ok(JsVal::Object(fid)),
            };
            let existing = rt.get_prop(&JsVal::Object(wrappers), &key)?;
            if let JsVal::Object(id) = existing {
                return Ok(JsVal::Object(id));
            }
            let wrapper = frame_function_wrapper(rt, fid);
            rt.set_prop_raw(wrappers, &key, JsVal::Object(wrapper));
            return Ok(JsVal::Object(wrapper));
        }
    }
    Ok(val)
}

fn frame_function_wrapper(rt: &mut JsRuntime, target: ObjId) -> ObjId {
    let wrapper = rt.alloc_obj(
        Some(rt.function_proto),
        ObjectKind::Function(JsFunction::bound(target, JsVal::Undefined, Vec::new())),
    );
    rt.heap[wrapper.0].constructible = rt.heap[target.0].constructible;
    for prop in ["name", "length", "prototype"] {
        if let Ok(val) = rt.get_prop(&JsVal::Object(target), prop)
            && !matches!(val, JsVal::Undefined)
        {
            rt.set_prop_raw(wrapper, prop, val);
        }
    }
    wrapper
}

fn frame_window_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(handler) = this else { return Ok(JsVal::Bool(false)) };
    let Some(frame) = current_frame(rt, handler) else { return Ok(JsVal::Bool(false)) };
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        return Ok(JsVal::Bool(false));
    }
    let Some(JsVal::Object(target)) = args.first() else {
        return Ok(JsVal::Bool(true));
    };
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    let val = args.get(2).cloned().unwrap_or(JsVal::Undefined);
    if matches!(key.as_str(), "window" | "self" | "frames" | "top" | "parent" | "closed" | "postMessage" | "document" | "location") {
        return Ok(JsVal::Bool(true));
    }
    if let Some(result) = live::window_set(rt, frame, &key, &val) {
        return result;
    }
    rt.set_prop_raw(*target, &key, val);
    Ok(JsVal::Bool(true))
}

fn frame_window_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
    let JsVal::Object(handler) = this else { return Ok(JsVal::Bool(false)) };
    let Some(frame) = current_frame(rt, handler) else { return Ok(JsVal::Bool(key == "closed")) };
    if rt.frames.restricted.contains(&frame) || crate::realms::is_restricted_iframe(rt, frame) {
        return Ok(JsVal::Bool(matches!(key.as_str(), "window" | "self" | "frames" | "top" | "parent" | "closed" | "postMessage")));
    }
    if matches!(key.as_str(), "window" | "self" | "frames" | "top" | "parent" | "closed" | "postMessage" | "document" | "location") {
        return Ok(JsVal::Bool(true));
    }
    if let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some(found) = live::invoke(rt, sub, |child, _| {
            child.has_property(child.global_obj, &key).unwrap_or(false)
        })
    {
        return Ok(JsVal::Bool(found));
    }
    if rt.has_property(rt.global_obj, &key)? {
        return Ok(JsVal::Bool(true));
    }
    Ok(JsVal::Bool(false))
}

fn child_window_proxy(rt: &mut JsRuntime, frame: NodeId) -> JsVal {
    let target = rt.alloc_plain_obj();
    let handler = rt.alloc_plain_obj();
    let wrappers = rt.alloc_plain_obj();
    rt.set_hidden(handler, "__frame", JsVal::Number(frame.0 as f64));
    rt.set_hidden(handler, "__wrappers", JsVal::Object(wrappers));
    rt.set_native_method(handler, "get", frame_window_get);
    rt.set_native_method(handler, "set", frame_window_set);
    rt.set_native_method(handler, "has", frame_window_has);
    let win = rt.alloc_obj(
        Some(rt.object_proto),
        ObjectKind::Proxy { target, handler },
    );
    rt.frames.proxies.insert(Endpoint::Child(frame), win);
    JsVal::Object(win)
}
pub fn embedded(rt: &mut JsRuntime, depth: usize, opaque: bool, disable_forms: bool) {
    rt.restrict_fullscreen(false);
    rt.frames.opaque = opaque;
    rt.frames.forms_disabled = disable_forms;
    rt.realms.set_main_depth(depth.min(u8::MAX as usize) as u8);
    let parent = proxy(rt, Endpoint::Parent);
    let top = if depth == 1 {
        parent.clone()
    } else {
        proxy(rt, Endpoint::Top)
    };
    rt.set_global("parent", parent);
    rt.set_global("top", top);
    rt.set_global("origin", JsVal::str(origin(rt)));
}

pub fn deliver(rt: &mut JsRuntime, source: Endpoint, msg: Message) {
    if let Some(target) = &msg.destination
        && (target != &origin(rt) || (target == "null" && source != Endpoint::Local))
    {
        return;
    }
    let from = proxy(rt, source);
    let (kind,data)=if msg.data.allowed(rt){("message",msg.data.restore(rt))}else{("messageerror",JsVal::Null)};
    let ev = crate::events::create(rt, kind, true);
    rt.set_prop_raw(ev, "source", from);
    rt.set_prop_raw(ev, "origin", JsVal::str(msg.origin));
    rt.set_prop_raw(ev, "data", data);
    rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(true));
    rt.step_budget = rt.task_budget();
    crate::events::dispatch_dom(rt, None, ev);
}

pub fn detach(rt: &mut JsRuntime, id: NodeId) {
    if let Some(win) = rt.frames.proxies.remove(&Endpoint::Child(id)) {
        rt.set_prop_raw(win, "closed", JsVal::Bool(true));
        rt.heap[win.0].props.remove("document");
    }
    if let Some(sub) = rt.iframe_docs.remove(&id) {
        rt.frames.mirrors.remove(&sub);
    }
    rt.frames.restricted.remove(&id);
}

pub fn set_document(rt: &mut JsRuntime, id: NodeId, doc: Option<&Document>) {
    if let Some(sub) = rt.iframe_docs.remove(&id) {
        rt.frames.mirrors.remove(&sub);
    }
    if let Some(&o) = rt.frames.proxies.get(&Endpoint::Child(id)) {
        rt.heap[o.0].props.remove("document");
    }
    let Some(doc) = doc else {
        rt.frames.restricted.insert(id);
        return;
    };
    rt.frames.restricted.remove(&id);
    let sub = rt.doc.alloc_node(NodeKind::Document);
    live::install(rt, id, sub, doc);
    rt.iframe_docs.insert(id, sub);
    if let Some(&o) = rt.frames.proxies.get(&Endpoint::Child(id)) {
        let val = wrap_sub_document(rt, sub);
        rt.set_prop_raw(o, "document", val);
    }
}

/// Available only for the duration of a nested event-loop turn. The parent
/// is suspended while a child runs. Never keep it alive across navigation.
pub type Parent = Weak<RefCell<JsRuntime>>;

pub fn link_parent(rt: &mut JsRuntime, parent: &Parent) {
    rt.frames.parent = Weak::new();
    if parent.upgrade().is_some_and(|p| {
        p.try_borrow().is_ok_and(|outer| {
            !rt.frames.opaque
                && !outer.frames.opaque
                && matches!(rt.base_url.scheme.as_str(), "http" | "https")
                && rt.base_url.same_origin(&outer.base_url)
        })
    }) {
        rt.frames.parent = parent.clone();
    }
}

fn same_origin_parent(rt: &JsRuntime) -> Option<Rc<RefCell<JsRuntime>>> {
    let p = rt.frames.parent.upgrade()?;
    let valid = p.try_borrow().ok().is_some_and(|outer| {
        !rt.frames.opaque && !outer.frames.opaque && rt.base_url.same_origin(&outer.base_url)
    });
    valid.then_some(p)
}

fn callable(rt: &JsRuntime, id: ObjId) -> bool {
    matches!(
        rt.heap[id.0].kind,
        ObjectKind::Function(JsFunction::User { .. } | JsFunction::Bound(_))
    )
}

/// Support synchronous calls to functions defined by the embedding page.
/// Transfer plain values, never heap handles, and recheck after navigation.
fn call_parent(rt: &mut JsRuntime, name: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(p) = same_origin_parent(rt) else {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    };
    let JsVal::Str(name) = name else {
        return Err(rt.throw_str("TypeError: Invalid parent function"));
    };
    let mut parent = p
        .try_borrow_mut()
        .map_err(|_| rt.throw_str("InvalidStateError: Parent is busy"))?;
    let global = parent.global_obj;
    let Some(JsVal::Object(target)) = parent.heap[global.0]
        .props
        .get(name.as_ref())
        .map(|p| p.value.clone())
    else {
        return Err(rt.throw_str("TypeError: Parent function has been removed"));
    };
    if !callable(&parent, target) {
        return Err(rt.throw_str("TypeError: Not a page function"));
    }
    let mut limit = 1_048_576;
    let mut params = Vec::new();
    for v in args {
        let data = copy_data(rt, v, 0, &mut limit, &mut HashSet::new())
            .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
        params.push(restore(&mut parent, data));
    }
    let result = parent
        .call_function(target, JsVal::Object(global), &params)
        .map_err(|err| rt.throw_str(parent.format_console_val(&err, 0)))?;
    let data = copy_data(&parent, &result, 0, &mut limit, &mut HashSet::new())
        .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
    Ok(restore(rt, data))
}

pub(crate) fn parent_property(rt: &mut JsRuntime, id: ObjId, key: &str) -> Option<JsVal> {
    if rt.frames.proxies.get(&Endpoint::Parent) != Some(&id)
        || rt.heap[id.0].props.contains_key(key)
    {
        return None;
    }
    let p = same_origin_parent(rt)?;
    let outer = p.try_borrow().ok()?;
    let val = &outer.heap[outer.global_obj.0].props.get(key)?.value;
    if let JsVal::Object(func) = val
        && callable(&outer, *func)
    {
        let target = rt.alloc_native_fn("Window", call_parent);
        let bound = rt.alloc_obj(
            Some(rt.function_proto),
            ObjectKind::Function(JsFunction::bound(target, JsVal::str(key), Vec::new())),
        );
        rt.set_prop_raw(id, key, JsVal::Object(bound));
        return Some(JsVal::Object(bound));
    }
    let data = copy_data(&outer, val, 0, &mut 1_048_576, &mut HashSet::new())?;
    Some(restore(rt, data))
}
