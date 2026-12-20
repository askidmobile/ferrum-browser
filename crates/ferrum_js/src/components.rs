//! HTML templates and nodes that move between document trees.
use crate::{
    JsRuntime, JsVal,
    web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::{NodeId, NodeKind};

pub(crate) mod shadow;

type ResultVal = Result<JsVal, JsVal>;
fn node(rt: &mut JsRuntime, v: &JsVal) -> Result<NodeId, JsVal> {
    unwrap_dom_node(rt, v).ok_or_else(|| rt.throw_str("TypeError: expected Node"))
}
fn transfer(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], clone: bool) -> ResultVal {
    let owner = node(rt, &this)?;
    if !matches!(rt.doc.nodes[owner.0].kind, NodeKind::Document) {
        return Err(rt.throw_str("TypeError: expected Document"));
    }
    let Some(first_arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required"));
    };
    if let JsVal::Object(attr_oid) = first_arg
        && let crate::value::ObjectKind::Attribute(attr_box) = rt.heap[attr_oid.0].kind.clone()
    {
        if clone {
            let mut copy = *attr_box;
            copy.value = crate::attributes::live_attr_value(rt, &copy);
            copy.owner_element = None;
            copy.owner_doc = owner;
            let new_attr = rt.alloc_obj(
                Some(rt.dom_interfaces["Attr"]),
                crate::value::ObjectKind::Attribute(Box::new(copy)),
            );
            return Ok(JsVal::Object(new_attr));
        } else {
            let mut data = *attr_box;
            data.value = crate::attributes::live_attr_value(rt, &data);
            if let Some(el_id) = data.owner_element {
                let local = data.local_name().to_owned();
                crate::attributes::remove_ns(
                    rt,
                    el_id,
                    data.namespace_uri.as_deref(),
                    &local,
                );
                if data.namespace_uri.is_none() {
                    rt.image_attr_changed(el_id, &data.name);
                    crate::media::attr_changed(rt, el_id, &data.name);
                }
                data.owner_element = None;
            }
            data.owner_doc = owner;
            rt.heap[attr_oid.0].kind = crate::value::ObjectKind::Attribute(Box::new(data));
            return Ok(JsVal::Object(*attr_oid));
        }
    }
    let source = node(rt, first_arg)?;
    if rt.doc.shadow(source).is_some() || matches!(rt.doc.nodes[source.0].kind, NodeKind::Document)
    {
        return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
    }
    let id = if clone {
        rt.doc
            .clone_node(source, args.get(1).is_some_and(JsVal::to_bool))
    } else {
        let prev_owner = rt.doc.nodes[source.0].owner_doc;
        if prev_owner != owner {
            crate::frames::live::adopt_out_of_mirror(rt, source, owner);
        }
        if rt.doc.nodes[source.0].parent.is_some() {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, source);
            rt.doc.detach(source);
            rt.dom_mutated = true;
        }
        source
    };
    rt.doc.set_subtree_owner_doc(id, owner);
    if !clone {
        crate::attributes::adopt_subtree_attrs(rt, id, owner);
    }
    if clone {
        // HTML §4.12.1 `<script>` cloning steps: copy `already started` from `source` to `copy`.
        // Only unstarted source scripts (`rt.created_scripts.contains(&src_id)`) remain unstarted!
        let src_nodes: Vec<NodeId> = std::iter::once(source)
            .chain(rt.doc.descendant_ids(source))
            .collect();
        let dst_nodes: Vec<NodeId> = std::iter::once(id)
            .chain(rt.doc.descendant_ids(id))
            .collect();
        for (src_id, node_id) in src_nodes.into_iter().zip(dst_nodes) {
            if rt.doc.as_element(node_id).is_some_and(|e| {
                e.namespace == ferrum_html::Namespace::Html && e.tag_name == "script"
            }) {
                if rt.created_scripts.contains(&src_id) {
                    rt.created_scripts.insert(node_id);
                }
                if rt.force_async_scripts.contains(&src_id)
                    || rt.doc.get_attribute(node_id, "async").is_none()
                {
                    rt.force_async_scripts.insert(node_id);
                }
            }
        }
        if owner == rt.doc.root() {
            rt.with_realm(0, |rt| upgrade_tree(rt, id));
        } else if let Some(realm) = rt.realms.active_realm_for_doc(owner) {
            rt.with_realm(realm, |rt| upgrade_tree(rt, id));
        }
    }
    Ok(wrap_dom_node(rt, id))
}
pub(crate) fn install(rt: &mut JsRuntime) {
    install_registry(rt);
    shadow::install(rt);
    let dp = rt.dom_interfaces["Document"];
    rt.set_native_method(dp, "importNode", |rt, t, args| transfer(rt, t, args, true));
    rt.set_native_method(dp, "adoptNode", |rt, t, args| transfer(rt, t, args, false));
    let p = rt.dom_interfaces["HTMLTemplateElement"];
    let getter = rt.alloc_native_fn("get content", |rt, t, _| {
        let host = node(rt, &t)?;
        let Some(content) = rt.doc.template_contents(host) else {
            return Err(rt.throw_str("TypeError: expected HTMLTemplateElement"));
        };
        Ok(wrap_dom_node(rt, content))
    });
    rt.heap[p.0].accessor("content", getter, true, true);
}

use crate::{
    ConsoleEntry, LogLevel, ObjId,
    value::{JsFunction, ObjectKind, PromiseState},
};
use ferrum_html::{Namespace, Reaction};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

/// Per-window `CustomElementRegistry` state swapped on realm switches.
#[derive(Default)]
pub(crate) struct RealmRegistry {
    definitions: HashMap<String, Rc<Definition>>,
    names: HashMap<ObjId, String>,
    waiting: HashMap<String, ObjId>,
    stack: Vec<Construction>,
    defining: bool,
}

impl RealmRegistry {
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.definitions
            .values()
            .flat_map(|d| {
                [
                    Some(d.ctor),
                    Some(d.proto),
                    d.connected,
                    d.disconnected,
                    d.adopted,
                    d.attribute,
                ]
                .into_iter()
                .flatten()
            })
            .chain(self.waiting.values().copied())
    }
}

#[derive(Default)]
pub(crate) struct Registry {
    slot_generation: u64,
    notifying: bool,
    assignments: HashMap<NodeId, Vec<NodeId>>,
    definitions: HashMap<String, Rc<Definition>>,
    names: HashMap<ObjId, String>,
    waiting: HashMap<String, ObjId>,
    // Upgraded element associations live globally across document adoptions:
    // `(defining_realm, definition)` stays pinned to the element even if moved
    // into an iframe or parent document with a different CustomElementRegistry.
    elements: HashMap<NodeId, (u16, Rc<Definition>)>,
    failed: HashSet<NodeId>,
    stack: Vec<Construction>,
    defining: bool,
    depth: usize,
}
struct Construction {
    receiver: ObjId,
    called: bool,
}
struct Definition {
    name: String,
    local: String,
    ctor: ObjId,
    proto: ObjId,
    connected: Option<ObjId>,
    disconnected: Option<ObjId>,
    adopted: Option<ObjId>,
    attribute: Option<ObjId>,
    observed: Vec<String>,
    shadow_disabled: bool,
}
impl Registry {
    pub(crate) fn swap_realm(&mut self, other: &mut RealmRegistry) {
        std::mem::swap(&mut self.definitions, &mut other.definitions);
        std::mem::swap(&mut self.names, &mut other.names);
        std::mem::swap(&mut self.waiting, &mut other.waiting);
        std::mem::swap(&mut self.stack, &mut other.stack);
        std::mem::swap(&mut self.defining, &mut other.defining);
    }
    pub(crate) fn sweep_realms(&mut self, realm_marked: &[bool]) {
        self.elements
            .retain(|_, (r, _)| (*r as usize) < realm_marked.len() && realm_marked[*r as usize]);
    }
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.definitions
            .values()
            .flat_map(|d| {
                [
                    Some(d.ctor),
                    Some(d.proto),
                    d.connected,
                    d.disconnected,
                    d.adopted,
                    d.attribute,
                ]
                .into_iter()
                .flatten()
            })
            .chain(self.waiting.values().copied())
    }
    pub fn defined(&self, ctor: ObjId) -> bool {
        self.names.contains_key(&ctor)
    }
}
use ferrum_html::valid_custom_element_name as valid_name;
fn function(rt: &mut JsRuntime, v: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = v
        && matches!(
            rt.heap[id.0].kind,
            ObjectKind::Function(_) | ObjectKind::Proxy { .. }
        )
    {
        Ok(id)
    } else {
        Err(rt.throw_str("TypeError: expected a function"))
    }
}
fn callback(rt: &mut JsRuntime, proto: ObjId, key: &str) -> Result<Option<ObjId>, JsVal> {
    let value = rt.get_prop(&JsVal::Object(proto), key)?;
    if matches!(value, JsVal::Undefined) {
        Ok(None)
    } else {
        function(rt, value).map(Some)
    }
}
fn unsupported(rt: &mut JsRuntime) -> JsVal {
    throw_dom_exception(rt, 9, "NotSupportedError")
}
fn definition(
    rt: &mut JsRuntime,
    name: String,
    local: String,
    ctor: ObjId,
) -> Result<Definition, JsVal> {
    let JsVal::Object(proto) = rt.get_prop(&JsVal::Object(ctor), "prototype")? else {
        return Err(rt.throw_str("TypeError: missing element prototype"));
    };
    let connected = callback(rt, proto, "connectedCallback")?;
    let disconnected = callback(rt, proto, "disconnectedCallback")?;
    let adopted = callback(rt, proto, "adoptedCallback")?;
    let attribute = callback(rt, proto, "attributeChangedCallback")?;
    let mut observed = Vec::new();
    if attribute.is_some() {
        let names = rt.get_prop(&JsVal::Object(ctor), "observedAttributes")?;
        if !matches!(names, JsVal::Undefined) {
            for item in rt.iterable_to_vec(&names)? {
                observed.push(rt.val_to_string(&item));
            }
        }
    }
    let disabled = rt.get_prop(&JsVal::Object(ctor), "disabledFeatures")?;
    let shadow_disabled = !matches!(disabled, JsVal::Undefined)
        && rt
            .iterable_to_vec(&disabled)?
            .iter()
            .any(|v| matches!(v,JsVal::Str(name) if name.as_ref()=="shadow"));
    Ok(Definition {
        shadow_disabled,
        name,
        local,
        ctor,
        proto,
        connected,
        disconnected,
        adopted,
        attribute,
        observed,
    })
}
fn define(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let name = args
        .first()
        .map(|v| rt.val_to_string(v))
        .unwrap_or_default();
    let ctor = function(rt, args.get(1).cloned().unwrap_or(JsVal::Undefined))?;
    if !valid_name(&name) {
        return Err(throw_dom_exception(rt, 12, "SyntaxError"));
    }
    let local = if let Some(o @ JsVal::Object(_)) = args.get(2)
        && let ext = rt.get_prop(o, "extends")?
        && !matches!(ext, JsVal::Undefined)
    {
        let tag = rt.val_to_string(&ext);
        if valid_name(&tag) || !crate::interfaces::known_element(&tag) {
            return Err(unsupported(rt));
        }
        tag
    } else {
        name.clone()
    };
    if rt.custom.defining
        || rt.custom.names.contains_key(&ctor)
        || rt.custom.definitions.contains_key(&name)
    {
        return Err(unsupported(rt));
    }
    rt.custom.defining = true;
    let info = definition(rt, name.clone(), local, ctor);
    rt.custom.defining = false;
    let info = Rc::new(info?);
    let mut cur_proto = Some(info.proto);
    for _ in 0..32 {
        let Some(p) = cur_proto else {
            break;
        };
        if rt.heap[p.0].dom_proto || p == rt.object_proto {
            break;
        }
        rt.heap[p.0].dom_proto = true;
        cur_proto = rt.heap[p.0].proto;
    }
    let doc_root = rt.current_doc_root();
    rt.doc.register_custom_in_doc(doc_root, name.clone());
    rt.custom.names.insert(ctor, name.clone());
    rt.custom.definitions.insert(name.clone(), info.clone());
    let nodes = rt.doc.including_shadow(doc_root);
    for id in nodes {
        if rt.doc.custom_name(id) == Some(&name) {
            upgrade(rt, id, &info);
        }
    }
    if let Some(p) = rt.custom.waiting.remove(&name) {
        rt.settle_promise(p, JsVal::Object(ctor), false);
    }
    Ok(JsVal::Undefined)
}
fn when_defined(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let name = args
        .first()
        .map(|v| rt.val_to_string(v))
        .unwrap_or_default();
    let id = if !valid_name(&name) {
        let err = throw_dom_exception(rt, 12, "SyntaxError");
        rt.create_promise(PromiseState::Rejected(err))
    } else if let Some(def) = rt.custom.definitions.get(&name) {
        rt.create_promise(PromiseState::Fulfilled(JsVal::Object(def.ctor)))
    } else if let Some(&id) = rt.custom.waiting.get(&name) {
        id
    } else {
        let id = rt.create_promise(PromiseState::Pending);
        rt.custom.waiting.insert(name, id);
        id
    };
    Ok(JsVal::Object(id))
}
fn registry_realm(rt: &JsRuntime, this: &JsVal) -> u16 {
    if let JsVal::Object(id) = this {
        let r = rt.heap[id.0].realm;
        if rt.realms.meta(r).is_some() {
            return r;
        }
    }
    rt.realms.current
}
fn node_realm(rt: &JsRuntime, id: NodeId) -> Option<u16> {
    let owner = rt.doc.nodes[id.0].owner_doc;
    if owner == rt.doc.root() {
        Some(0)
    } else {
        rt.realms.active_realm_for_doc(owner)
    }
}
pub(crate) fn shadow_disabled_for(rt: &mut JsRuntime, id: NodeId) -> bool {
    if let Some((_, def)) = rt.custom.elements.get(&id) {
        return def.shadow_disabled;
    }
    let Some(r) = node_realm(rt, id) else {
        return false;
    };
    rt.with_realm(r, |rt| {
        rt.doc
            .custom_name(id)
            .and_then(|name| rt.custom.definitions.get(name))
            .is_some_and(|d| d.shadow_disabled)
    })
}
fn install_registry(rt: &mut JsRuntime) {
    let (_, p) = crate::channels::interface(
        rt,
        "CustomElementRegistry",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    rt.set_native_method(p, "define", |rt, this, args| {
        let r = registry_realm(rt, &this);
        rt.with_realm(r, |rt| define(rt, this, args))
    });
    rt.set_native_method(p, "get", |rt, this, args| {
        let r = registry_realm(rt, &this);
        rt.with_realm(r, |rt| {
            let name = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            Ok(rt
                .custom
                .definitions
                .get(&name)
                .map_or(JsVal::Undefined, |d| JsVal::Object(d.ctor)))
        })
    });
    rt.set_native_method(p, "getName", |rt, this, args| {
        let r = registry_realm(rt, &this);
        rt.with_realm(r, |rt| {
            let ctor = function(rt, args.first().cloned().unwrap_or(JsVal::Undefined))?;
            Ok(rt
                .custom
                .names
                .get(&ctor)
                .map_or(JsVal::Null, |name| JsVal::str(name.as_str())))
        })
    });
    rt.set_native_method(p, "whenDefined", |rt, this, args| {
        let r = registry_realm(rt, &this);
        rt.with_realm(r, |rt| when_defined(rt, this, args))
    });
    rt.set_native_method(p, "upgrade", |rt, this, args| {
        let r = registry_realm(rt, &this);
        rt.with_realm(r, |rt| {
            let root = node(rt, args.first().unwrap_or(&JsVal::Undefined))?;
            upgrade_tree(rt, root);
            Ok(JsVal::Undefined)
        })
    });
    let reg = rt.alloc_obj(Some(p), ObjectKind::Ordinary);
    rt.set_global("customElements", JsVal::Object(reg));
}

fn report(rt: &mut JsRuntime, node: NodeId, error: JsVal) {
    if crate::interrupt::requested() || rt.console.len() >= 1024 {
        return;
    }
    let name = rt.doc.custom_name(node).unwrap_or_default().to_owned();
    let reason = rt.format_console_val(&error, 0);
    rt.console.push(ConsoleEntry {
        level: LogLevel::Error,
        text: format!("<{name}> {reason}"),
    });
}
fn invoke(rt: &mut JsRuntime, id: NodeId, method: Option<ObjId>, args: &[JsVal]) {
    if let Some(f) = method {
        let receiver = wrap_dom_node(rt, id);
        if let Err(error) = rt.call_function(f, receiver, args) {
            report(rt, id, error);
        }
    }
}
/// A native HTML constructor invoked via super() reuses the node being
/// constructed. Constructors must never return a second DOM wrapper.
pub(crate) fn html_constructor(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    if let Some(entry) = rt.custom.stack.last_mut()
        && let JsVal::Object(receiver) = this
        && entry.receiver == receiver
        && !entry.called
    {
        entry.called = true;
        return Ok(this);
    }
    Err(rt.throw_str("TypeError: Illegal constructor"))
}
fn initialize(rt: &mut JsRuntime, id: NodeId, def: &Rc<Definition>, args: &[JsVal]) -> ResultVal {
    let JsVal::Object(wrapper) = wrap_dom_node(rt, id) else {
        unreachable!()
    };
    rt.heap[wrapper.0].proto = Some(def.proto);
    rt.custom.failed.insert(id);
    rt.custom.stack.push(Construction {
        receiver: wrapper,
        called: false,
    });
    let out = rt.invoke(def.ctor, JsVal::Object(wrapper), args,Some(def.ctor));
    let entry = rt.custom.stack.pop().unwrap();
    let ret = out?;
    if !entry.called
        || !matches!(ret, JsVal::Undefined) && !matches!(ret,JsVal::Object(o) if o==wrapper)
    {
        return Err(
            rt.throw_str("TypeError: custom element constructor did not return the element")
        );
    }
    rt.custom.failed.remove(&id);
    rt.custom
        .elements
        .insert(id, (rt.realms.current, def.clone()));
    rt.doc.mark_defined_element(id);
    rt.doc.observe_custom(id, &def.observed);
    Ok(JsVal::Object(wrapper))
}
fn upgrade(rt: &mut JsRuntime, id: NodeId, def: &Rc<Definition>) {
    if rt.custom.failed.contains(&id)
        || rt.custom.elements.contains_key(&id)
        || rt
            .doc
            .as_element(id)
            .is_none_or(|el| el.tag_name != def.local)
    {
        return;
    }
    let observed = {
        let el = rt.doc.as_element(id).unwrap();
        el.attributes
            .iter()
            .enumerate()
            .filter_map(|(i, (k, v))| {
                let local = el.attr_local_name(i).unwrap_or(k);
                def.observed.iter().any(|o| o == local).then(|| {
                    (
                        local.to_owned(),
                        v.clone(),
                        el.attr_namespace(i).map(str::to_owned),
                    )
                })
            })
            .collect::<Vec<_>>()
    };
    let connected = rt.doc.composed_root(id) == rt.current_doc_root();
    if let Err(error) = initialize(rt, id, def, &[]) {
        report(rt, id, error);
        return;
    }
    for (name, value, ns) in observed {
        invoke(
            rt,
            id,
            def.attribute,
            &[
                JsVal::str(name),
                JsVal::Null,
                JsVal::str(value),
                ns.map_or(JsVal::Null, JsVal::str),
            ],
        );
    }
    if connected {
        invoke(rt, id, def.connected, &[]);
    }
}
pub(crate) fn upgrade_node(rt: &mut JsRuntime, id: NodeId) {
    if let Some(name) = rt.doc.custom_name(id)
        && let Some(def) = rt.custom.definitions.get(name).cloned()
    {
        upgrade(rt, id, &def);
    }
}
pub(crate) fn upgrade_tree(rt: &mut JsRuntime, root: NodeId) {
    if rt.custom.definitions.is_empty() {
        return;
    }
    for id in rt.doc.including_shadow(root) {
        upgrade_node(rt, id);
    }
}
pub(crate) fn created(rt: &mut JsRuntime, id: NodeId, options: Option<&JsVal>) -> ResultVal {
    if let Some(o @ JsVal::Object(_)) = options
        && let is = rt.get_prop(o, "is")?
        && !matches!(is, JsVal::Undefined)
    {
        let name = rt.val_to_string(&is);
        rt.doc.set_attribute(id, "is", &name);
    }
    if let Some(r) = node_realm(rt, id) {
        rt.with_realm(r, |rt| upgrade_node(rt, id));
    }
    Ok(wrap_dom_node(rt, id))
}
pub(crate) fn construct(
    rt: &mut JsRuntime,
    ctor: ObjId,
    target: ObjId,
    args: &[JsVal],
) -> Option<ResultVal> {
    let name = rt.custom.names.get(&target)?;
    let def = rt.custom.definitions.get(name)?.clone();
    let via_base = matches!(rt.heap[ctor.0].kind,ObjectKind::Function(JsFunction::Native{name,..}) if name.starts_with("HTML") && name.ends_with("Element"));
    if ctor != target && !via_base {
        return None;
    }
    if via_base
        && let Some(top) = rt.custom.stack.last()
        && rt.heap[top.receiver.0].proto == Some(def.proto)
    {
        return Some(html_constructor(rt, JsVal::Object(top.receiver), args));
    }
    let attrs = if def.local != def.name {
        vec![("is".to_owned(), def.name.clone())]
    } else {
        vec![]
    };
    let id = rt.doc.create_element(&def.local, Namespace::Html, attrs);
    rt.doc.nodes[id.0].owner_doc = rt.current_doc_root();
    if via_base {
        let o = wrap_dom_node(rt, id);
        if let JsVal::Object(oid) = o {
            rt.heap[oid.0].proto = Some(def.proto);
        }
        rt.custom
            .elements
            .insert(id, (rt.realms.current, def.clone()));
        rt.doc.observe_custom(id, &def.observed);
        return Some(Ok(o));
    }
    Some(initialize(rt, id, &def, args))
}
pub(crate) fn flush(rt: &mut JsRuntime) {
    if !rt.doc.pending_reactions() || rt.custom.depth >= 64 || ferrum_platform::stack_is_low() {
        return;
    }
    rt.custom.depth += 1;
    let mut changes = rt.doc.take_reactions().into_iter();
    while let Some(reaction) = changes.next() {
        if rt.step_budget == 0 {
            rt.doc.defer_reactions(std::iter::once(reaction).chain(changes));
            break;
        }
        match reaction {
            Reaction::Connection(id, added) => {
                if let Some((def_realm, def)) = rt.custom.elements.get(&id).cloned() {
                    if rt.realms.meta(def_realm).is_some() {
                        let f = if added {
                            def.connected
                        } else {
                            def.disconnected
                        };
                        rt.with_realm(def_realm, |rt| invoke(rt, id, f, &[]));
                    }
                } else if added
                    && let Some(r) = node_realm(rt, id)
                {
                    rt.with_realm(r, |rt| upgrade_node(rt, id));
                }
            }
            Reaction::Attribute(id, k, old, new, ns) => {
                if let Some((def_realm, def)) = rt.custom.elements.get(&id).cloned()
                    && let Some(f) = def.attribute
                    && rt.realms.meta(def_realm).is_some()
                {
                    rt.with_realm(def_realm, |rt| {
                        invoke(
                            rt,
                            id,
                            Some(f),
                            &[
                                JsVal::str(k),
                                old.map_or(JsVal::Null, JsVal::str),
                                new.map_or(JsVal::Null, JsVal::str),
                                ns.map_or(JsVal::Null, JsVal::str),
                            ],
                        );
                    });
                }
            }
            Reaction::Adopted(id, old, new) => {
                if let Some((def_realm, def)) = rt.custom.elements.get(&id).cloned()
                    && let Some(f) = def.adopted
                    && rt.realms.meta(def_realm).is_some()
                {
                    rt.with_realm(def_realm, |rt| {
                        let from = wrap_dom_node(rt, old);
                        let to = wrap_dom_node(rt, new);
                        invoke(rt, id, Some(f), &[from, to]);
                    });
                }
            }
        }
    }
    rt.custom.depth -= 1;
}
