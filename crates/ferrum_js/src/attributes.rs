//! The attribute collection is live. Retain wrapper identity when an element
//! changes and preserve the value of a detached Attr.
use crate::{
    JsRuntime, JsVal,
    value::ObjectKind,
    web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::{Namespace, NodeId};

pub(crate) fn map(rt: &mut JsRuntime, node: NodeId) -> JsVal {
    if let Some(&o) = rt.attribute_maps.get(&node) {
        return JsVal::Object(o);
    }
    let o = rt.alloc_obj(
        Some(rt.dom_interfaces["NamedNodeMap"]),
        ObjectKind::NamedNodeMap(node),
    );
    rt.attribute_maps.insert(node, o);
    JsVal::Object(o)
}

fn owner(rt: &JsRuntime, this: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(o) = this
        && let ObjectKind::NamedNodeMap(node) = rt.heap[o.0].kind
    {
        return Some(node);
    }
    unwrap_dom_node(rt, this)
}

fn canonical(rt: &JsRuntime, node: NodeId, key: &str) -> String {
    if rt
        .doc
        .as_element(node)
        .is_some_and(|e| e.namespace == Namespace::Html)
    {
        key.to_ascii_lowercase()
    } else {
        key.to_string()
    }
}

fn by_name(rt: &mut JsRuntime, node: NodeId, key: &str) -> Option<JsVal> {
    let name = canonical(rt, node, key);
    let val = rt.doc.get_attribute(node, &name)?;
    if let Some(&o) = rt.attributes.get(&(node, name.clone())) {
        return Some(JsVal::Object(o));
    }
    let o = rt.alloc_obj(
        Some(rt.dom_interfaces["Attr"]),
        ObjectKind::Attribute(Box::new((Some(node), name.clone(), val))),
    );
    rt.attributes.insert((node, name), o);
    Some(JsVal::Object(o))
}
fn by_index(rt: &mut JsRuntime, node: NodeId, i: usize) -> Option<JsVal> {
    let name = rt.doc.as_element(node)?.attributes.get(i)?.0.clone();
    by_name(rt, node, &name)
}

pub(crate) fn get_map(rt: &mut JsRuntime, node: NodeId, key: &str) -> Option<JsVal> {
    if key == "length" {
        return Some(JsVal::Number(
            rt.doc.as_element(node)?.attributes.len() as f64
        ));
    }
    if let Ok(i) = key.parse::<usize>() {
        return by_index(rt, node, i);
    }
    if matches!(
        key,
        "item" | "getNamedItem" | "removeNamedItem" | "setNamedItem" | "@@iterator" | "constructor"
    ) {
        return None;
    }
    by_name(rt, node, key)
}

pub(crate) fn get_attr(
    rt: &mut JsRuntime,
    node: Option<NodeId>,
    name: &str,
    old: String,
    key: &str,
) -> Option<JsVal> {
    Some(match key {
        "nodeType" => JsVal::Number(2.0),
        "name" | "nodeName" => JsVal::str(name),
        "localName" => JsVal::str(name.rsplit(':').next().unwrap_or(name)),
        "value" | "nodeValue" | "textContent" => JsVal::str(
            node.and_then(|n| rt.doc.get_attribute(n, name))
                .unwrap_or(old),
        ),
        "ownerElement" => node.map(|n| wrap_dom_node(rt, n)).unwrap_or(JsVal::Null),
        "ownerDocument" => wrap_dom_node(
            rt,
            node.map_or(rt.doc.root(), |n| rt.doc.nodes[n.0].owner_doc),
        ),
        "prefix" => name
            .split_once(':')
            .map(|(p, _)| JsVal::str(p))
            .unwrap_or(JsVal::Null),
        "namespaceURI" | "parentElement" | "parentNode" | "firstChild" | "lastChild" => JsVal::Null,
        "specified" => JsVal::Bool(true),
        _ => return None,
    })
}

pub(crate) fn remove(rt: &mut JsRuntime, node: NodeId, name: &str) {
    let key = canonical(rt, node, name);
    if let Some(o) = rt.attributes.remove(&(node, key.clone())) {
        let value = rt.doc.get_attribute(node, &key).unwrap_or_default();
        rt.heap[o.0].kind = ObjectKind::Attribute(Box::new((None, key, value)));
    }
    rt.doc.remove_attribute(node, name);
    rt.dom_mutated = true;
}

fn remove_node(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(node) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some()) else {
        return Err(rt.throw_str("TypeError: expected Element"));
    };
    let Some(&JsVal::Object(attr)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected Attr"));
    };
    let ObjectKind::Attribute(attr_data) = &rt.heap[attr.0].kind else {
        return Err(rt.throw_str("TypeError: expected Attr"));
    };
    let (owner, name, _) = &**attr_data;
    // Check identity, not just the name. A detached Attr can have the
    // same spelling as a newly installed attribute on the same element.
    if *owner != Some(node)
        || rt.attributes.get(&(node, name.clone())) != Some(&attr)
        || rt.doc.as_element(node).and_then(|e| e.get_attr(name)).is_none()
    {
        return Err(throw_dom_exception(rt, 8, "NotFoundError"));
    }
    let name = name.clone();
    if let Some(result) =
        crate::frames::live::method(rt, node, "removeAttribute", &[JsVal::str(&name)])
    {
        result?;
    }
    remove(rt, node, &name);
    rt.image_attr_changed(node, &name);
    crate::media::attr_changed(rt, node, &name);
    Ok(JsVal::Object(attr))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let el = rt.dom_interfaces["Element"];
    let map = rt.dom_interfaces["NamedNodeMap"];
    let doc = rt.dom_interfaces["Document"];
    let remove_attr = rt.alloc_native_fn("removeAttributeNode", remove_node);
    rt.heap[remove_attr.0].constructible = false;
    rt.heap[remove_attr.0].native_length = 1;
    rt.set_prop_raw(el, "removeAttributeNode", JsVal::Object(remove_attr));
    rt.set_native_method(doc, "createAttribute", |rt, _, args| {
        let name = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name.is_empty() || name.contains([' ', '\n', '\t', '>', '<', '=', '/', '"']) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let o = rt.alloc_obj(
            Some(rt.dom_interfaces["Attr"]),
            ObjectKind::Attribute(Box::new((None, name, String::new()))),
        );
        Ok(JsVal::Object(o))
    });
    rt.set_native_method(el, "hasAttributes", |rt, this, _| {
        let present = unwrap_dom_node(rt, &this)
            .and_then(|n| rt.doc.as_element(n))
            .is_some_and(|e| !e.attributes.is_empty());
        Ok(JsVal::Bool(present))
    });
    rt.set_native_method(el, "getAttributeNames", |rt, this, _| {
        let names = unwrap_dom_node(rt, &this)
            .and_then(|n| rt.doc.as_element(n))
            .map(|e| e.attributes.iter().map(|(k, _)| JsVal::str(k)).collect())
            .unwrap_or_default();
        Ok(JsVal::Object(rt.alloc_array(names)))
    });
    for (proto, method) in [(el, "getAttributeNode"), (map, "getNamedItem")] {
        rt.set_native_method(proto, method, |rt, this, args| {
            let key = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            Ok(owner(rt, &this)
                .and_then(|n| by_name(rt, n, &key))
                .unwrap_or(JsVal::Null))
        });
    }
    for (proto, method) in [(el, "setAttributeNode"), (map, "setNamedItem")] {
        rt.set_native_method(proto, method, |rt, this, args| {
            let Some(n) = owner(rt, &this) else {
                return Err(rt.throw_str("TypeError: expected element"));
            };
            let Some(&JsVal::Object(o)) = args.first() else {
                return Err(rt.throw_str("TypeError: expected attribute"));
            };
            let ObjectKind::Attribute(attr_data) = rt.heap[o.0].kind.clone() else {
                return Err(rt.throw_str("TypeError: expected attribute"));
            };
            let (prev, name, value) = *attr_data;
            if let Some(p) = prev {
                if p == n {
                    return Ok(JsVal::Object(o));
                }
                return Err(throw_dom_exception(rt, 10, "INUSE_ATTRIBUTE_ERR"));
            }
            let value = crate::trusted::attribute(rt, n, &name, &JsVal::str(value))?;
            if !matches!(&rt.heap[o.0].kind, ObjectKind::Attribute(a) if a.0.is_none()) {
                return Err(throw_dom_exception(rt, 10, "INUSE_ATTRIBUTE_ERR"));
            }
            let old = by_name(rt, n, &name);
            if old.is_some() {
                remove(rt, n, &name);
            }
            rt.doc.set_attribute(n, &name, &value);
            rt.attributes.insert((n, name.clone()), o);
            rt.heap[o.0].kind = ObjectKind::Attribute(Box::new((Some(n), name, value)));
            rt.dom_mutated = true;
            Ok(old.unwrap_or(JsVal::Null))
        });
    }
    rt.set_native_method(map, "item", |rt, this, args| {
        let i = args.first().map(JsVal::to_u32).unwrap_or_default() as usize;
        Ok(owner(rt, &this)
            .and_then(|n| by_index(rt, n, i))
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(map, "removeNamedItem", |rt, this, args| {
        let key = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        if let Some(n) = owner(rt, &this)
            && let Some(old) = by_name(rt, n, &key)
        {
            remove(rt, n, &key);
            return Ok(old);
        }
        Err(throw_dom_exception(rt, 8, "NOT_FOUND_ERR"))
    });
    rt.set_native_method(map, "@@iterator", |rt, this, _| {
        let mut items = Vec::new();
        if let Some(n) = owner(rt, &this) {
            let len = rt.doc.as_element(n).map_or(0, |e| e.attributes.len());
            items.extend((0..len).filter_map(|i| by_index(rt, n, i)));
        }
        Ok(JsVal::Object(rt.alloc_iterator(items)))
    });
}
