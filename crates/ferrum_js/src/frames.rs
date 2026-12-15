//! Messages crossing realms contain data only. Never share object identifiers,
//! runtime handles, callbacks, or a DOM tree across origins.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{JsFunction, ObjectKind},
    web_apis::{throw_dom_exception, wrap_sub_document},
};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_net::Url;
use std::collections::{HashMap, HashSet, VecDeque};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub enum Endpoint {
    Local,
    Parent,
    Top,
    Child(NodeId),
}

#[derive(Default)]
pub struct FrameState {
    pub restricted: HashSet<NodeId>,
    pub(crate) proxies: HashMap<Endpoint, ObjId>,
    pub outbox: VecDeque<Message>,
    pub opaque: bool,
    pub forms_disabled: bool,
    pub waiting: usize,
    pub written_docs: HashMap<NodeId, (u64, String)>,
    pub write_seq: u64,
    parent: Weak<RefCell<JsRuntime>>,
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
fn post(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let to = match this {
        JsVal::Object(o) if o != rt.global_obj => rt
            .frames
            .proxies
            .iter()
            .find_map(|(&target, &id)| (id == o).then_some(target))
            .ok_or_else(|| rt.throw_str("TypeError: invalid window receiver"))?,
        _ => Endpoint::Local,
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
    let win = rt.alloc_plain_obj();
    rt.frames.proxies.insert(target, win);
    rt.set_native_method(win, "postMessage", post);
    rt.set_prop_raw(win, "closed", JsVal::Bool(false));
    rt.set_prop_raw(win, "self", JsVal::Object(win));
    rt.set_prop_raw(win, "window", JsVal::Object(win));
    if let Endpoint::Child(id) = target
        && !rt.frames.restricted.contains(&id)
        && let Some(&doc) = rt.iframe_docs.get(&id)
    {
        let val = wrap_sub_document(rt, doc);
        rt.set_prop_raw(win, "document", val);
    }
    JsVal::Object(win)
}
pub fn embedded(rt: &mut JsRuntime, depth: usize, opaque: bool, disable_forms: bool) {
    rt.restrict_fullscreen(false);
    rt.frames.opaque = opaque;
    rt.frames.forms_disabled = disable_forms;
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
    rt.iframe_docs.remove(&id);
    rt.frames.restricted.remove(&id);
}

pub fn set_document(rt: &mut JsRuntime, id: NodeId, doc: Option<&Document>) {
    rt.iframe_docs.remove(&id);
    if let Some(&o) = rt.frames.proxies.get(&Endpoint::Child(id)) {
        rt.heap[o.0].props.remove("document");
    }
    let Some(doc) = doc else {
        rt.frames.restricted.insert(id);
        return;
    };
    rt.frames.restricted.remove(&id);
    let sub = rt.doc.alloc_node(NodeKind::Document);
    for child in doc.children(doc.root()) {
        let node = rt.doc.import_subtree(doc, child);
        rt.doc.append_child(sub, node);
    }
    rt.doc.set_subtree_owner_doc(sub, sub);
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
        ObjectKind::Function(JsFunction::User { .. } | JsFunction::Bound { .. })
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
            ObjectKind::Function(JsFunction::Bound {
                target,
                bound_this: JsVal::str(key),
                bound_args: Vec::new(),
            }),
        );
        rt.set_prop_raw(id, key, JsVal::Object(bound));
        return Some(JsVal::Object(bound));
    }
    let data = copy_data(&outer, val, 0, &mut 1_048_576, &mut HashSet::new())?;
    Some(restore(rt, data))
}
