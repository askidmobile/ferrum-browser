//! Fullscreen state belongs to a document. The host owns window placement,
//! trusted input, revocation and the exit control above the page viewport.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::PromiseState,
    web_apis::{DomEventInit, dispatch_dom_event, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::{Namespace, NodeId};
use ferrum_net::Url;
use std::time::{Duration, Instant};

type ResultVal = Result<JsVal, JsVal>;

pub(crate) struct State {
    allowed: bool,
    activated: bool,
    gesture: Option<Instant>,
    pub(crate) active_stack: Vec<NodeId>,
    pub(crate) completions: Vec<(ObjId, Option<NodeId>)>,
    pending: Vec<(&'static str, NodeId)>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            allowed: true,
            activated: false,
            gesture: None,
            active_stack: Vec::new(),
            completions: Vec::new(),
            pending: Vec::new(),
        }
    }
}
impl State {
    pub(crate) fn with_initial(initial: &[NodeId]) -> Self {
        Self {
            active_stack: initial.to_vec(),
            ..Default::default()
        }
    }
    pub(crate) fn note(&mut self) {
        self.activated = true;
        self.gesture = Some(Instant::now());
    }
    pub(crate) fn transient(&self) -> bool {
        self.gesture
            .is_some_and(|then| then.elapsed() < Duration::from_secs(5))
    }
    fn event(&mut self, name: &'static str, node: NodeId) {
        if self.pending.len() < 512 {
            self.pending.push((name, node))
        }
    }
}

// Only the fullscreen member is consumed. Unknown policy features do not
// grant anything. Intersect multiple headers rather than widening a denial.
pub fn allowed_by_header(header: &str, url: &Url) -> bool {
    feature_allowed(header, url, "fullscreen")
}

pub fn feature_allowed(header: &str, url: &Url, feature: &str) -> bool {
    header.split(',').all(|member| {
        let Some((key, value)) = member.split_once('=') else {
            return !member.trim().eq_ignore_ascii_case(feature);
        };
        if !key.trim().eq_ignore_ascii_case(feature) {
            return true;
        }
        let value = value.trim();
        if value == "*" {
            return true;
        }
        let Some(list) = value.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
            return false;
        };
        list.split_ascii_whitespace().any(|item| {
            item == "self"
                || item == "*"
                || item
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .is_some_and(|origin| origin == url.web_origin())
        })
    })
}

fn active_node_doc_root(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    let root = rt.doc.composed_root(node);
    if root == rt.doc.root() || rt.realms.active_realm_for_doc(root).is_some() {
        Some(root)
    } else {
        None
    }
}

fn ancestor_chain_nodes(rt: &JsRuntime, node: NodeId) -> Vec<NodeId> {
    let mut chain = vec![node];
    let mut cur = node;
    for _ in 0..=16 {
        let Some(owner) = rt.doc.nodes.get(cur.0).map(|n| n.owner_doc) else {
            break;
        };
        if owner == rt.doc.root() {
            break;
        }
        let Some(realm) = rt.realms.active_realm_for_doc(owner) else {
            break;
        };
        let Some(frame) = rt.realms.meta(realm).and_then(|m| m.frame_node) else {
            break;
        };
        chain.push(frame);
        cur = frame;
    }
    chain
}

pub(crate) fn project_node_to_root(
    rt: &JsRuntime,
    mut cur: NodeId,
    target_root: NodeId,
) -> Option<NodeId> {
    for _ in 0..=16 {
        if let Some(retargeted) = rt.doc.retarget(cur, Some(target_root))
            && rt.doc.tree_root(retargeted) == target_root
        {
            return Some(retargeted);
        }
        let owner = rt.doc.nodes.get(cur.0)?.owner_doc;
        if owner == rt.doc.root() {
            return None;
        }
        let realm = rt.realms.active_realm_for_doc(owner)?;
        cur = rt.realms.meta(realm)?.frame_node?;
    }
    None
}

pub(crate) fn fullscreen_node_for_root(rt: &JsRuntime, target_root: NodeId) -> Option<NodeId> {
    let top = rt.fullscreen.active_stack.last().copied()?;
    project_node_to_root(rt, top, target_root)
}

fn sync_main_doc_fullscreen(rt: &mut JsRuntime) {
    let main_root = rt.doc.root();
    let mut out = Vec::new();
    let mut main_nodes = Vec::new();
    for &node in &rt.fullscreen.active_stack {
        for anc in ancestor_chain_nodes(rt, node) {
            if rt.doc.composed_root(anc) == main_root {
                main_nodes.retain(|&n| n != anc);
                main_nodes.push(anc);
            } else if !out.contains(&anc) {
                out.push(anc);
            }
        }
    }
    out.extend(main_nodes);
    rt.doc.fullscreen = out;
}

pub(crate) fn on_realm_detached(rt: &mut JsRuntime, doc_root: NodeId) {
    if rt.fullscreen.active_stack.is_empty() {
        return;
    }
    let removed: Vec<NodeId> = rt
        .fullscreen
        .active_stack
        .iter()
        .copied()
        .filter(|&n| rt.doc.nodes.get(n.0).is_some_and(|nd| nd.owner_doc == doc_root))
        .collect();
    if removed.is_empty() {
        return;
    }
    rt.fullscreen
        .active_stack
        .retain(|n| !removed.contains(n));
    sync_main_doc_fullscreen(rt);
    rt.doc.mark_dirty();
    rt.dom_mutated = true;
    for node in removed {
        for anc in ancestor_chain_nodes(rt, node).into_iter().skip(1) {
            rt.doc.mark_tree_mutated(anc);
            rt.fullscreen.event("fullscreenchange", anc);
        }
    }
}

impl JsRuntime {
    pub fn restrict_fullscreen(&mut self, allowed: bool) {
        self.fullscreen.allowed &= allowed;
        if !self.fullscreen.allowed {
            self.leave_fullscreen();
        }
    }
    pub fn fullscreen_element(&self) -> Option<NodeId> {
        self.doc
            .fullscreen
            .last()
            .copied()
            .filter(|&id| self.doc.composed_root(id) == self.doc.root())
    }
    pub fn leave_fullscreen(&mut self) {
        self.fullscreen.gesture = None;
        if let Some(node) = self.fullscreen.active_stack.last().copied() {
            let chain = ancestor_chain_nodes(self, node);
            self.fullscreen.active_stack.clear();
            self.doc.fullscreen.clear();
            self.fullscreen_changed_chain(&chain);
        } else if let Some(&node) = self.doc.fullscreen.last() {
            self.doc.fullscreen.clear();
            self.fullscreen_changed(node);
        }
    }
    fn fullscreen_changed(&mut self, node: NodeId) {
        self.doc.mark_tree_mutated(node);
        self.doc.mark_dirty();
        self.dom_mutated = true;
        self.fullscreen.event("fullscreenchange", node);
    }
    fn fullscreen_changed_chain(&mut self, chain: &[NodeId]) {
        for &n in chain {
            self.doc.mark_tree_mutated(n);
            self.fullscreen.event("fullscreenchange", n);
        }
        self.doc.mark_dirty();
        self.dom_mutated = true;
    }
}

pub(crate) fn activation(rt: &mut JsRuntime, nav: ObjId) {
    let obj = rt.alloc_plain_obj();
    rt.native_getter(obj, "hasBeenActive", "get hasBeenActive", |rt, _, _| {
        Ok(JsVal::Bool(rt.fullscreen.activated))
    });
    rt.native_getter(obj, "isActive", "get isActive", |rt, _, _| {
        Ok(JsVal::Bool(rt.fullscreen.transient()))
    });
    rt.set_prop_raw(nav, "userActivation", JsVal::Object(obj));
}

fn exposed(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(root) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Invalid fullscreen getter"));
    };
    let target = fullscreen_node_for_root(rt, root);
    Ok(target.map_or(JsVal::Null, |id| wrap_dom_node(rt, id)))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let doc = rt.dom_interfaces["Document"];
    let element = rt.dom_interfaces["Element"];
    let shadow = rt.dom_interfaces["ShadowRoot"];
    for proto in [doc, shadow] {
        rt.native_getter(proto, "fullscreenElement", "get fullscreenElement", exposed);
    }
    rt.native_getter(
        doc,
        "fullscreenEnabled",
        "get fullscreenEnabled",
        |rt, this, _| {
            let allowed = unwrap_dom_node(rt, &this)
                .is_some_and(|d| rt.fullscreen.allowed && crate::realms::document_allows_fullscreen(rt, d));
            Ok(JsVal::Bool(allowed))
        },
    );
    rt.native_getter(doc, "fullscreen", "get fullscreen", |rt, this, _| {
        let active = unwrap_dom_node(rt, &this)
            .is_some_and(|d| fullscreen_node_for_root(rt, d).is_some());
        Ok(JsVal::Bool(active))
    });
    rt.set_native_method(element, "requestFullscreen", request);
    rt.set_native_method(doc, "exitFullscreen", exit);
    for proto in [doc, element] {
        for property in ["onfullscreenchange", "onfullscreenerror"] {
            rt.set_prop_raw(proto, property, JsVal::Null);
        }
    }
}

fn denied(rt: &mut JsRuntime) -> ResultVal {
    let error = rt.throw_str("TypeError: Fullscreen request denied");
    Ok(JsVal::Object(
        rt.create_promise(PromiseState::Rejected(error)),
    ))
}

// Resolve only once the host has had a chance to resize the viewport.
// A click handler's microtask checkpoint can precede that resize.
fn completion(rt: &mut JsRuntime, node: Option<NodeId>) -> ResultVal {
    let p = rt.create_promise(PromiseState::Pending);
    rt.fullscreen.completions.push((p, node));
    Ok(JsVal::Object(p))
}

fn request(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(node) = unwrap_dom_node(rt, &this) else {
        return denied(rt);
    };
    let valid = rt.doc.as_element(node).is_some_and(|e| {
        (e.namespace == Namespace::Html && e.tag_name != "dialog")
            || (e.namespace == Namespace::Svg && e.tag_name == "svg")
    });
    let doc_root = active_node_doc_root(rt, node);
    if !valid
        || !rt.fullscreen.allowed
        || !rt.fullscreen.transient()
        || !doc_root.is_some_and(|d| crate::realms::document_allows_fullscreen(rt, d))
    {
        rt.fullscreen.event("fullscreenerror", node);
        return denied(rt);
    }
    rt.fullscreen.gesture = None;
    if rt.fullscreen.active_stack.last().copied() != Some(node) {
        rt.fullscreen.active_stack.retain(|&n| n != node);
        rt.fullscreen.active_stack.push(node);
        sync_main_doc_fullscreen(rt);
        let chain = ancestor_chain_nodes(rt, node);
        rt.fullscreen_changed_chain(&chain);
    }
    completion(rt, Some(node))
}

fn exit(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(doc_nid) = unwrap_dom_node(rt, &this) else {
        return denied(rt);
    };
    if !(doc_nid == rt.doc.root() || rt.realms.active_realm_for_doc(doc_nid).is_some()) {
        return denied(rt);
    }
    if fullscreen_node_for_root(rt, doc_nid).is_none() {
        return denied(rt);
    }
    let Some(node) = rt.fullscreen.active_stack.pop() else {
        return denied(rt);
    };
    let chain = ancestor_chain_nodes(rt, node);
    sync_main_doc_fullscreen(rt);
    rt.fullscreen_changed_chain(&chain);
    completion(rt, None)
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if !rt.fullscreen.active_stack.is_empty() {
        let previous = rt.fullscreen.active_stack.last().copied();
        let mut stack = std::mem::take(&mut rt.fullscreen.active_stack);
        stack.retain(|&node| crate::realms::is_connected_in_active_doc(rt, node));
        rt.fullscreen.active_stack = stack;
        sync_main_doc_fullscreen(rt);
        if let Some(node) = previous
            && Some(node) != rt.fullscreen.active_stack.last().copied()
        {
            let chain = ancestor_chain_nodes(rt, node);
            rt.fullscreen_changed_chain(&chain);
        }
    } else if !rt.doc.fullscreen.is_empty() {
        rt.doc.fullscreen.clear();
        rt.doc.mark_dirty();
    }
    if rt.fullscreen.pending.is_empty() && rt.fullscreen.completions.is_empty() {
        return false;
    }
    let events = std::mem::take(&mut rt.fullscreen.pending);
    for (promise, requested) in std::mem::take(&mut rt.fullscreen.completions) {
        let p_realm = rt.heap.get(promise.0).map_or(0, |o| o.realm);
        if p_realm != 0 && !rt.realms.is_active(p_realm) {
            continue;
        }
        rt.with_realm(p_realm, |rt| {
            if requested.is_some_and(|id| !rt.fullscreen.active_stack.contains(&id)) {
                let e = rt.throw_str("TypeError: Fullscreen transition cancelled");
                rt.settle_promise(promise, e, true);
            } else {
                rt.settle_promise(promise, JsVal::Undefined, false);
            }
        });
    }
    rt.drain_microtasks();
    for (name, target) in events {
        let owner_doc = rt
            .doc
            .nodes
            .get(target.0)
            .map_or_else(|| rt.doc.root(), |n| n.owner_doc);
        let target_realm = if owner_doc == rt.doc.root() {
            0
        } else if let Some(r) = rt.realms.active_realm_for_doc(owner_doc) {
            r
        } else {
            continue;
        };
        let id = if rt.doc.composed_root(target) == owner_doc {
            target
        } else {
            owner_doc
        };
        rt.with_realm(target_realm, |rt| {
            dispatch_dom_event(
                rt,
                Some(id),
                DomEventInit {
                    event_type: name.into(),
                    bubbles: true,
                    ..Default::default()
                },
            );
        });
    }
    true
}
