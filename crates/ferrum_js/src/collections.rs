//! DOM collections use the document generation to refresh indexed and named
//! access. A selector result is a static NodeList even when its nodes move.
use crate::{
    JsRuntime, JsVal, forms,
    value::ObjectKind,
    web_apis::{collect_form_controls, set_input_checked_state, wrap_dom_node},
};
use ferrum_html::{Document, NodeId};
use std::{cell::RefCell, rc::Rc};

pub(crate) enum Source {
    Snapshot(Rc<Vec<NodeId>>),
    Children,
    ChildNodes,
    Tag(String),
    TagNs(Option<String>, String),
    Class(String),
    Name(String),
    Options,
    Selected,
    Controls,
    NamedControls(String),
    Labels,
    Links,
    All,
    AllNamed(String),
}

pub struct Collection {
    source: Source,
    root: NodeId,
    live: RefCell<Option<(u64, Rc<Vec<NodeId>>)>>,
}
impl Collection {
    pub(crate) fn trace_nodes(&self, mut visit: impl FnMut(NodeId)) {
        match &self.source {
            Source::Snapshot(ids) => ids.iter().copied().for_each(visit),
            _ => visit(self.root),
        }
    }

    pub(crate) fn is_all(&self) -> bool {
        matches!(self.source, Source::All)
    }

    pub(crate) fn has(&self, doc: &Document, key: &str) -> bool {
        if key == "length" {
            return true;
        }
        if let Some(i) = crate::vm::array::index(key) {
            return i < self.list(doc).len();
        }
        if key.is_empty()
            || matches!(
                self.source,
                Source::ChildNodes
                    | Source::Snapshot(_)
                    | Source::Name(_)
                    | Source::NamedControls(_)
                    | Source::Labels
            )
        {
            return false;
        }
        self.list(doc).iter().any(|&id| {
            if self.is_all() {
                all_named(doc, id, key)
            } else {
                named(doc, id, key)
            }
        })
    }
    fn list(&self, doc: &Document) -> Rc<Vec<NodeId>> {
        if let Some((generation, ids)) = &*self.live.borrow()
            && *generation == doc.dirty_generation
            && !matches!(self.source, Source::Selected)
        {
            return Rc::clone(ids);
        }
        let root = self.root;
        let ids = match &self.source {
            Source::Snapshot(ids) => return Rc::clone(ids),
            Source::Children => doc.element_children(root),
            Source::ChildNodes => doc.children(root),
            Source::Tag(s) => doc.get_elements_by_tag_name(root, s),
            Source::TagNs(ns, local) => doc.get_elements_by_tag_name_ns(root, ns.as_deref(), local),
            Source::Class(s) => doc.get_elements_by_class_name(root, s),
            Source::Name(s) => doc
                .descendants(root)
                .into_iter()
                .filter(|&id| doc.as_element(id).and_then(|e| e.get_attr("name")) == Some(s))
                .collect(),
            Source::Options => forms::options(doc, root),
            Source::Selected => forms::selected(doc, root),
            Source::Controls => collect_form_controls(doc, root),
            Source::NamedControls(name) => collect_form_controls(doc, root)
                .into_iter()
                .filter(|&id| named(doc, id, name))
                .collect(),
            Source::Labels => forms::labels(doc, root),
            Source::All => doc.get_elements_by_tag_name(root, "*"),
            Source::AllNamed(name) => doc
                .descendants(root)
                .into_iter()
                .filter(|&id| all_named(doc, id, name))
                .collect(),
            Source::Links => doc
                .descendants(root)
                .into_iter()
                .filter(|&id| {
                    doc.as_element(id).is_some_and(|e| {
                        matches!(e.tag_name.as_str(), "a" | "area") && e.get_attr("href").is_some()
                    })
                })
                .collect(),
        };
        let ids = Rc::new(ids);
        *self.live.borrow_mut() = Some((doc.dirty_generation, Rc::clone(&ids)));
        ids
    }

    fn lookup(&self, rt: &mut JsRuntime, name: &str) -> Option<JsVal> {
        if name.is_empty() {
            return None;
        }
        if matches!(self.source, Source::Controls) {
            return forms::named_control(rt, self.root, name);
        }
        let ids = self.list(&rt.doc);
        if self.is_all() {
            let mut matches = ids
                .iter()
                .copied()
                .filter(|&id| all_named(&rt.doc, id, name));
            let first = matches.next()?;
            if matches.next().is_some() {
                return Some(create(rt, self.root, Source::AllNamed(name.into())));
            }
            return Some(wrap_dom_node(rt, first));
        }
        let id = ids.iter().find(|&&id| named(&rt.doc, id, name))?;
        Some(wrap_dom_node(rt, *id))
    }

    #[inline]
    pub(crate) fn len(&self, doc: &Document) -> usize {
        self.list(doc).len()
    }

    #[inline]
    pub(crate) fn node_at(&self, doc: &Document, i: usize) -> Option<NodeId> {
        self.list(doc).get(i).copied()
    }

    pub(crate) fn at(&self, rt: &mut JsRuntime, i: usize) -> Option<JsVal> {
        self.node_at(&rt.doc, i).map(|id| wrap_dom_node(rt, id))
    }

    pub(crate) fn get(&self, rt: &mut JsRuntime, key: &str) -> Option<JsVal> {
        if key == "length" {
            return Some(JsVal::Number(self.list(&rt.doc).len() as f64));
        }
        if let Some(i) = crate::vm::array::index(key) {
            return self.at(rt, i);
        }
        if key == "value" && matches!(&self.source, Source::NamedControls(_)) {
            let ids = self.list(&rt.doc);
            let value = ids
                .iter()
                .find(|&&id| radio(&rt.doc, id) && rt.doc.as_element(id).is_some_and(|e| e.checked))
                .map(|&id| forms::value(&rt.doc, id))
                .unwrap_or_default();
            return Some(JsVal::str(value));
        }
        if matches!(
            self.source,
            Source::ChildNodes
                | Source::Snapshot(_)
                | Source::Name(_)
                | Source::NamedControls(_)
                | Source::Labels
        ) || matches!(
            key,
            "@@iterator"
                | "item"
                | "namedItem"
                | "constructor"
                | "toString"
                | "valueOf"
                | "__proto__"
        ) {
            return None;
        }
        self.lookup(rt, key)
    }

    pub(crate) fn set_value(&self, rt: &mut JsRuntime, val: &JsVal) -> bool {
        if !matches!(&self.source, Source::NamedControls(_)) {
            return false;
        }
        let s = rt.val_to_string(val);
        let ids = self.list(&rt.doc);
        if let Some(&id) = ids
            .iter()
            .find(|&&id| radio(&rt.doc, id) && forms::value(&rt.doc, id) == s)
        {
            set_input_checked_state(rt, id, true);
        }
        true
    }
}

fn all_named(doc: &Document, id: NodeId, key: &str) -> bool {
    doc.as_element(id).is_some_and(|e| {
        e.get_attr("id") == Some(key)
            || (e.namespace == ferrum_html::Namespace::Html
                && e.get_attr("name") == Some(key)
                && matches!(
                    e.tag_name.as_str(),
                    "a" | "button"
                        | "embed"
                        | "form"
                        | "frame"
                        | "frameset"
                        | "iframe"
                        | "img"
                        | "input"
                        | "map"
                        | "meta"
                        | "object"
                        | "select"
                        | "textarea"
                ))
    })
}

pub(crate) fn call_all(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let c = unwrap(rt, &this)?;
    if !c.is_all() {
        return Err(rt.throw_str("TypeError: expected HTMLAllCollection"));
    }
    let Some(arg) = args.first().filter(|v| !matches!(v, JsVal::Undefined)) else {
        return Ok(JsVal::Null);
    };
    let name = rt.val_to_string(arg);
    let found = if let Some(i) = crate::vm::array::index(&name) {
        c.list(&rt.doc).get(i).map(|&id| wrap_dom_node(rt, id))
    } else {
        c.lookup(rt, &name)
    };
    Ok(found.unwrap_or(JsVal::Null))
}

fn named(doc: &Document, id: NodeId, key: &str) -> bool {
    doc.as_element(id)
        .is_some_and(|e| e.get_attr("id") == Some(key) || e.get_attr("name") == Some(key))
}
fn radio(doc: &Document, id: NodeId) -> bool {
    doc.as_element(id).is_some_and(|e| {
        e.tag_name == "input"
            && e.get_attr("type")
                .is_some_and(|v| v.eq_ignore_ascii_case("radio"))
    })
}

pub(crate) fn cached(rt: &mut JsRuntime, root: NodeId, key: &'static str, source: Source) -> JsVal {
    if let Some(&o) = rt.dom_collections.get(&(root, key)) {
        return JsVal::Object(o);
    }
    let obj = create(rt, root, source);
    if let JsVal::Object(o) = obj {
        rt.dom_collections.insert((root, key), o);
    }
    obj
}
pub(crate) fn create(rt: &mut JsRuntime, root: NodeId, source: Source) -> JsVal {
    let proto = match &source {
        Source::All => "HTMLAllCollection",
        Source::Controls => "HTMLFormControlsCollection",
        Source::NamedControls(_) => "RadioNodeList",
        Source::Options => "HTMLOptionsCollection",
        Source::Name(_) | Source::Snapshot(_) | Source::ChildNodes | Source::Labels => "NodeList",
        _ => "HTMLCollection",
    };
    let collection = Collection {
        root,
        source,
        live: RefCell::new(None),
    };
    JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[proto]),
        ObjectKind::NodeCollection(Rc::new(collection)),
    ))
}
fn unwrap(rt: &mut JsRuntime, this: &JsVal) -> Result<Rc<Collection>, JsVal> {
    if let JsVal::Object(o) = this
        && let ObjectKind::NodeCollection(coll) = &rt.heap[o.0].kind
    {
        return Ok(coll.clone());
    }
    Err(rt.throw_str("TypeError: expected DOM collection"))
}
fn iterate(rt: &mut JsRuntime, this: JsVal, kind: &str) -> Result<JsVal, JsVal> {
    let ids = unwrap(rt, &this)?.list(&rt.doc);
    let values = ids
        .iter()
        .enumerate()
        .map(|(i, &id)| {
            let k = JsVal::Number(i as f64);
            if kind == "keys" {
                return k;
            }
            let v = wrap_dom_node(rt, id);
            if kind == "entries" {
                JsVal::Object(rt.alloc_array(vec![k, v]))
            } else {
                v
            }
        })
        .collect();
    Ok(JsVal::Object(rt.alloc_iterator(values)))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let node = rt.dom_interfaces["NodeList"];
    let html = rt.dom_interfaces["HTMLCollection"];
    let all = rt.dom_interfaces["HTMLAllCollection"];
    rt.set_native_method(all, "item", call_all);
    rt.set_native_method(all, "@@iterator", |rt, t, _| iterate(rt, t, "values"));
    rt.set_native_method(all, "namedItem", |rt, t, args| {
        let Some(v) = args.first() else {
            return Err(rt.throw_str("TypeError: missing name"));
        };
        let name = rt.val_to_string(v);
        let list = unwrap(rt, &t)?;
        if !list.is_all() {
            return Err(rt.throw_str("TypeError: expected HTMLAllCollection"));
        }
        Ok(list.lookup(rt, &name).unwrap_or(JsVal::Null))
    });
    for proto in [node, html] {
        rt.set_native_method(proto, "item", |rt, this, args| {
            let i = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
            let ids = unwrap(rt, &this)?.list(&rt.doc);
            Ok(ids
                .get(i)
                .map(|&id| wrap_dom_node(rt, id))
                .unwrap_or(JsVal::Null))
        });
        rt.set_native_method(proto, "@@iterator", |rt, t, _| iterate(rt, t, "values"));
    }
    rt.set_native_method(html, "namedItem", |rt, this, args| {
        let name = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        Ok(unwrap(rt, &this)?.lookup(rt, &name).unwrap_or(JsVal::Null))
    });
    rt.set_native_method(node, "entries", |rt, t, _| iterate(rt, t, "entries"));
    rt.set_native_method(node, "keys", |rt, t, _| iterate(rt, t, "keys"));
    rt.set_native_method(node, "values", |rt, t, _| iterate(rt, t, "values"));
    rt.set_native_method(node, "forEach", |rt, this, args| {
        let Some(&JsVal::Object(cb)) = args.first() else {
            return Err(rt.throw_str("TypeError: expected a callback"));
        };
        let receiver = args.get(1).cloned().unwrap_or(JsVal::Undefined);
        let list = unwrap(rt, &this)?;
        for i in 0..list.list(&rt.doc).len() {
            if let Some(&id) = list.list(&rt.doc).get(i) {
                let node = wrap_dom_node(rt, id);
                rt.call_function(
                    cb,
                    receiver.clone(),
                    &[node, JsVal::Number(i as f64), this.clone()],
                )?;
            }
        }
        Ok(JsVal::Undefined)
    });
}
