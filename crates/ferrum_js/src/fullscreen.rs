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
    pub(crate) completions: Vec<(ObjId, Option<NodeId>)>,
    pending: Vec<(&'static str, NodeId)>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            allowed: true,
            activated: false,
            gesture: None,
            completions: Vec::new(),
            pending: Vec::new(),
        }
    }
}
impl State {
    pub(crate) fn note(&mut self) {
        self.activated = true;
        self.gesture = Some(Instant::now());
    }
    fn transient(&self) -> bool {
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
        if let Some(&node) = self.doc.fullscreen.last() {
            self.doc.fullscreen.clear();
            self.fullscreen_changed(node);
        }
    }
    fn fullscreen_changed(&mut self, node: NodeId) {
        self.doc.mark_dirty();
        self.dom_mutated = true;
        self.fullscreen.event("fullscreenchange", node);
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
    let target = rt
        .fullscreen_element()
        .and_then(|id| rt.doc.retarget(id, Some(root)))
        .filter(|&n| rt.doc.tree_root(n) == root);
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
            Ok(JsVal::Bool(
                rt.fullscreen.allowed && unwrap_dom_node(rt, &this) == Some(rt.doc.root()),
            ))
        },
    );
    rt.native_getter(doc, "fullscreen", "get fullscreen", |rt, this, _| {
        Ok(JsVal::Bool(
            rt.fullscreen_element().is_some() && unwrap_dom_node(rt, &this) == Some(rt.doc.root()),
        ))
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
    if !valid
        || !rt.fullscreen.allowed
        || !rt.fullscreen.transient()
        || rt.doc.composed_root(node) != rt.doc.root()
    {
        rt.fullscreen.event("fullscreenerror", node);
        return denied(rt);
    }
    rt.fullscreen.gesture = None;
    if rt.fullscreen_element() != Some(node) {
        rt.doc.fullscreen.retain(|&n| n != node);
        rt.doc.fullscreen.push(node);
        rt.fullscreen_changed(node);
    }
    completion(rt, Some(node))
}

fn exit(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    if unwrap_dom_node(rt, &this) != Some(rt.doc.root()) {
        return denied(rt);
    }
    let Some(node) = rt.doc.fullscreen.pop() else {
        return denied(rt);
    };
    rt.fullscreen_changed(node);
    completion(rt, None)
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if !rt.doc.fullscreen.is_empty() {
        let previous = rt.doc.fullscreen.last().copied();
        let root = rt.doc.root();
        let mut stack = std::mem::take(&mut rt.doc.fullscreen);
        stack.retain(|&node| rt.doc.composed_root(node) == root);
        rt.doc.fullscreen = stack;
        if let Some(node) = previous
            && Some(node) != rt.fullscreen_element()
        {
            rt.fullscreen_changed(node)
        }
    }
    if rt.fullscreen.pending.is_empty() && rt.fullscreen.completions.is_empty() {
        return false;
    }
    let events = std::mem::take(&mut rt.fullscreen.pending);
    for (promise, requested) in std::mem::take(&mut rt.fullscreen.completions) {
        if requested.is_some_and(|id| !rt.doc.fullscreen.contains(&id)) {
            let e = rt.throw_str("TypeError: Fullscreen transition cancelled");
            rt.settle_promise(promise, e, true);
        } else {
            rt.settle_promise(promise, JsVal::Undefined, false);
        }
    }
    rt.drain_microtasks();
    for (name, target) in events {
        let root = rt.doc.root();
        let id = if rt.doc.composed_root(target) == root {
            target
        } else {
            root
        };
        dispatch_dom_event(
            rt,
            Some(id),
            DomEventInit {
                event_type: name.into(),
                bubbles: true,
                ..Default::default()
            },
        );
    }
    true
}
