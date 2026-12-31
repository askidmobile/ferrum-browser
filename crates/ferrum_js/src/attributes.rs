//! The attribute collection is live. Retain wrapper identity when an element
//! changes and preserve the value, namespace, and owner document of a detached Attr.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{AttrData, ObjectKind},
    web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::{NodeId, NodeKind};

pub(crate) fn is_valid_attr_local_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| !matches!(c, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | '=' | '>'))
}

pub(crate) fn is_valid_ns_prefix(p: &str) -> bool {
    !p.is_empty()
        && p.chars()
            .all(|c| !matches!(c, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | ':' | '>'))
}

pub(crate) fn validate_and_extract_attr_qname<'a>(
    rt: &mut JsRuntime,
    ns_uri: Option<&str>,
    qname: &'a str,
) -> Result<(Option<&'a str>, &'a str), JsVal> {
    let (prefix, local) = if let Some((p, l)) = qname.split_once(':') {
        if !is_valid_ns_prefix(p) || !is_valid_attr_local_name(l) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        (Some(p), l)
    } else {
        if !is_valid_attr_local_name(qname) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        (None, qname)
    };
    if ns_uri.is_none() && prefix.is_some() {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if prefix == Some("xml") && ns_uri != Some("http://www.w3.org/XML/1998/namespace") {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if (qname == "xmlns" || prefix == Some("xmlns"))
        && ns_uri != Some("http://www.w3.org/2000/xmlns/")
    {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if ns_uri == Some("http://www.w3.org/2000/xmlns/")
        && qname != "xmlns"
        && prefix != Some("xmlns")
    {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    Ok((prefix, local))
}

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
    unwrap_dom_node(rt, this).filter(|&n| rt.doc.as_element(n).is_some())
}

fn canonical(rt: &JsRuntime, node: NodeId, key: &str) -> String {
    let owner_doc = rt.doc.nodes[node.0].owner_doc;
    if rt.doc.is_html_doc(owner_doc)
        && rt
            .doc
            .as_element(node)
            .is_some_and(|e| e.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml"))
    {
        key.to_ascii_lowercase()
    } else {
        key.to_string()
    }
}

fn wrap_attr_at(rt: &mut JsRuntime, node: NodeId, idx: usize) -> Option<ObjId> {
    let (qname, val, ns_opt, local) = {
        let el = rt.doc.as_element(node)?;
        let (k, v) = el.attributes.get(idx)?;
        let ns = el.attr_namespace(idx).map(str::to_owned);
        let local = el.attr_local_name(idx)?.to_owned();
        (k.clone(), v.clone(), ns, local)
    };
    let map_key = (node, ns_opt.clone(), local);
    if let Some(&o) = rt.attributes.get(&map_key) {
        return Some(o);
    }
    let owner_doc = rt.doc.nodes[node.0].owner_doc;
    let o = rt.alloc_obj(
        Some(rt.dom_interfaces["Attr"]),
        ObjectKind::Attribute(Box::new(AttrData {
            owner_element: Some(node),
            owner_doc,
            namespace_uri: ns_opt,
            name: qname,
            value: val,
        })),
    );
    rt.attributes.insert(map_key, o);
    Some(o)
}

pub(crate) fn by_name(rt: &mut JsRuntime, node: NodeId, key: &str) -> Option<JsVal> {
    let name = canonical(rt, node, key);
    let idx = rt.doc.as_element(node)?.find_attr_by_qname(&name, false)?;
    wrap_attr_at(rt, node, idx).map(JsVal::Object)
}

pub(crate) fn by_name_or_default(rt: &mut JsRuntime, node: NodeId, key: &str) -> JsVal {
    if let Some(v) = by_name(rt, node, key) {
        return v;
    }
    let owner_doc = rt.doc.nodes[node.0].owner_doc;
    let val = rt.doc.get_attribute(node, key).unwrap_or_default();
    let o = rt.alloc_obj(
        Some(rt.dom_interfaces["Attr"]),
        ObjectKind::Attribute(Box::new(AttrData {
            owner_element: Some(node),
            owner_doc,
            namespace_uri: None,
            name: key.to_owned(),
            value: val,
        })),
    );
    rt.attributes
        .insert((node, None, key.to_owned()), o);
    JsVal::Object(o)
}

pub(crate) fn by_ns(
    rt: &mut JsRuntime,
    node: NodeId,
    ns: Option<&str>,
    local_name: &str,
) -> Option<JsVal> {
    let ns = ns.filter(|s| !s.is_empty());
    let idx = rt.doc.as_element(node)?.find_attr_ns(ns, local_name)?;
    wrap_attr_at(rt, node, idx).map(JsVal::Object)
}

pub(crate) fn by_index(rt: &mut JsRuntime, node: NodeId, i: usize) -> Option<JsVal> {
    wrap_attr_at(rt, node, i).map(JsVal::Object)
}

pub(crate) fn get_map(rt: &mut JsRuntime, node: NodeId, key: &str) -> Option<JsVal> {
    if key == "length" {
        return Some(JsVal::Number(
            rt.doc.as_element(node)?.attributes.len() as f64,
        ));
    }
    if let Ok(i) = key.parse::<usize>() {
        return by_index(rt, node, i);
    }
    if matches!(
        key,
        "item"
            | "getNamedItem"
            | "getNamedItemNS"
            | "removeNamedItem"
            | "removeNamedItemNS"
            | "setNamedItem"
            | "setNamedItemNS"
            | "@@iterator"
            | "constructor"
    ) {
        return None;
    }
    by_name(rt, node, key)
}

pub(crate) fn live_attr_value(rt: &JsRuntime, attr: &AttrData) -> String {
    if let Some(n) = attr.owner_element {
        rt.doc
            .get_attribute_ns(n, attr.namespace_uri.as_deref(), attr.local_name())
            .unwrap_or_else(|| attr.value.clone())
    } else {
        attr.value.clone()
    }
}

pub(crate) fn get_attr(rt: &mut JsRuntime, attr: &AttrData, key: &str) -> Option<JsVal> {
    let owner_doc_id = attr
        .owner_element
        .map_or(attr.owner_doc, |n| rt.doc.nodes[n.0].owner_doc);
    Some(match key {
        "nodeType" => JsVal::Number(2.0),
        "name" | "nodeName" => JsVal::str(&attr.name),
        "localName" => JsVal::str(attr.local_name()),
        "value" | "nodeValue" | "textContent" => JsVal::str(live_attr_value(rt, attr)),
        "ownerElement" => attr
            .owner_element
            .map(|n| wrap_dom_node(rt, n))
            .unwrap_or(JsVal::Null),
        "ownerDocument" => {
            if owner_doc_id == rt.doc.root() {
                JsVal::Object(rt.realms.main_doc_obj())
            } else if let Some(doc_obj) = rt.realms.doc_obj_for_root(owner_doc_id) {
                JsVal::Object(doc_obj)
            } else {
                crate::web_apis::wrap_sub_document(rt, owner_doc_id)
            }
        }
        "prefix" => attr.prefix().map(JsVal::str).unwrap_or(JsVal::Null),
        "namespaceURI" => attr
            .namespace_uri
            .as_deref()
            .map(JsVal::str)
            .unwrap_or(JsVal::Null),
        "parentElement" | "parentNode" | "firstChild" | "lastChild" | "previousSibling"
        | "nextSibling" => JsVal::Null,
        "specified" => JsVal::Bool(true),
        _ => return None,
    })
}

/// Shared attribute setter: keeps pending `<details>` toggle state in sync.
pub(crate) fn set(rt: &mut JsRuntime, node: NodeId, name: &str, value: &str) {
    let was_open = rt.doc.get_attribute(node, "open").is_some();
    rt.doc.set_attribute(node, name, value);
    crate::forms::details_open_changed(rt, node, name, was_open);
}

pub(crate) fn remove(rt: &mut JsRuntime, node: NodeId, name: &str) {
    let was_open = rt.doc.get_attribute(node, "open").is_some();
    let key = canonical(rt, node, name);
    let found = rt.doc.as_element(node).and_then(|el| {
        let idx = el.find_attr_by_qname(&key, false)?;
        Some((
            el.attr_namespace(idx).map(str::to_owned),
            el.attr_local_name(idx)?.to_owned(),
            el.attributes[idx].0.clone(),
            el.attributes[idx].1.clone(),
        ))
    });
    if let Some((ns, local, qname, value)) = found {
        let owner_doc = rt.doc.nodes[node.0].owner_doc;
        if let Some(o) = rt.attributes.remove(&(node, ns.clone(), local)) {
            rt.heap[o.0].kind = ObjectKind::Attribute(Box::new(AttrData {
                owner_element: None,
                owner_doc,
                namespace_uri: ns,
                name: qname,
                value,
            }));
        }
    }
    rt.doc.remove_attribute(node, name);
    crate::forms::details_open_changed(rt, node, name, was_open);
    rt.dom_mutated = true;
}

fn remove_ns_raw(rt: &mut JsRuntime, node: NodeId, ns: Option<&str>, local_name: &str) {
    let ns_clean = ns.filter(|s| !s.is_empty()).map(str::to_owned);
    let owner_doc = rt.doc.nodes[node.0].owner_doc;
    if let Some((old_qname, old_val)) =
        rt.doc
            .remove_attribute_ns(node, ns_clean.as_deref(), local_name)
    {
        if let Some(o) = rt
            .attributes
            .remove(&(node, ns_clean.clone(), local_name.to_owned()))
        {
            rt.heap[o.0].kind = ObjectKind::Attribute(Box::new(AttrData {
                owner_element: None,
                owner_doc,
                namespace_uri: ns_clean,
                name: old_qname,
                value: old_val,
            }));
        }
        rt.dom_mutated = true;
    }
}

pub(crate) fn remove_ns(rt: &mut JsRuntime, node: NodeId, ns: Option<&str>, local_name: &str) {
    let track_open = ns.filter(|s| !s.is_empty()).is_none();
    let was_open = track_open && rt.doc.get_attribute(node, "open").is_some();
    remove_ns_raw(rt, node, ns, local_name);
    if track_open {
        crate::forms::details_open_changed(rt, node, local_name, was_open);
    }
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
    let data = (**attr_data).clone();
    let local = data.local_name().to_owned();
    let map_key = (node, data.namespace_uri.clone(), local.clone());
    // Check identity, not just the name. A detached Attr can have the
    // same spelling as a newly installed attribute on the same element.
    if data.owner_element != Some(node) || rt.attributes.get(&map_key) != Some(&attr) {
        return Err(throw_dom_exception(rt, 8, "NotFoundError"));
    }
    if data.namespace_uri.is_none() {
        if let Some(result) = crate::frames::live::method(
            rt,
            node,
            "removeAttributeNS",
            &[JsVal::Null, JsVal::str(&local)],
        ) {
            result?;
        }
        remove_ns(rt, node, None, &local);
        rt.image_attr_changed(node, &data.name);
        crate::media::attr_changed(rt, node, &data.name);
    } else {
        if let Some(ns) = data.namespace_uri.as_deref()
            && let Some(result) = crate::frames::live::method(
                rt,
                node,
                "removeAttributeNS",
                &[JsVal::str(ns), JsVal::str(&local)],
            )
        {
            result?;
        }
        remove_ns(rt, node, data.namespace_uri.as_deref(), &local);
    }
    Ok(JsVal::Object(attr))
}

fn set_attr_node_impl(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    _ns_aware: bool,
) -> Result<JsVal, JsVal> {
    let Some(n) = owner(rt, &this) else {
        return Err(rt.throw_str("TypeError: expected Element or NamedNodeMap"));
    };
    let Some(&JsVal::Object(o)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected Attr"));
    };
    let ObjectKind::Attribute(attr_data) = rt.heap[o.0].kind.clone() else {
        return Err(rt.throw_str("TypeError: expected Attr"));
    };
    let mut data = *attr_data;
    if let Some(p) = data.owner_element {
        if p == n {
            return Ok(JsVal::Object(o));
        }
        return Err(throw_dom_exception(rt, 10, "INUSE_ATTRIBUTE_ERR"));
    }
    let local = data.local_name().to_owned();
    let value = crate::trusted::attribute(rt, n, &local, &JsVal::str(&data.value))?;
    if !matches!(&rt.heap[o.0].kind, ObjectKind::Attribute(a) if a.owner_element.is_none()) {
        return Err(throw_dom_exception(rt, 10, "INUSE_ATTRIBUTE_ERR"));
    }
    let owner_doc = rt.doc.nodes[n.0].owner_doc;
    let plain_ns = data.namespace_uri.as_deref().filter(|s| !s.is_empty()).is_none();
    let was_open = rt.doc.get_attribute(n, "open").is_some();
    let old = by_ns(rt, n, data.namespace_uri.as_deref(), &local);
    if old.is_some() {
        remove_ns_raw(rt, n, data.namespace_uri.as_deref(), &local);
    }
    rt.doc
        .set_attribute_ns(n, data.namespace_uri.as_deref(), &data.name, &value);
    if plain_ns {
        crate::forms::details_open_changed(rt, n, &local, was_open);
    }
    rt.attributes
        .insert((n, data.namespace_uri.clone(), local), o);
    data.owner_element = Some(n);
    data.owner_doc = owner_doc;
    data.value = value;
    rt.heap[o.0].kind = ObjectKind::Attribute(Box::new(data));
    rt.dom_mutated = true;
    Ok(old.unwrap_or(JsVal::Null))
}

fn ns_arg(rt: &mut JsRuntime, val: Option<&JsVal>) -> Result<Option<String>, JsVal> {
    match val {
        None | Some(JsVal::Null) | Some(JsVal::Undefined) => Ok(None),
        Some(v) => {
            let s = rt.checked_text(v)?.to_string();
            Ok((!s.is_empty()).then_some(s))
        }
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let el = rt.dom_interfaces["Element"];
    let map = rt.dom_interfaces["NamedNodeMap"];
    let doc = rt.dom_interfaces["Document"];
    let remove_attr = rt.alloc_native_fn("removeAttributeNode", remove_node);
    rt.heap[remove_attr.0].constructible = false;
    rt.heap[remove_attr.0].native_length = 1;
    rt.set_prop_raw(el, "removeAttributeNode", JsVal::Object(remove_attr));

    rt.set_native_method(doc, "createAttribute", |rt, this, args| {
        let Some(owner_doc) = unwrap_dom_node(rt, &this)
            .filter(|&n| matches!(rt.doc.nodes[n.0].kind, NodeKind::Document))
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let mut name = rt.checked_text(arg0)?.to_string();
        if !is_valid_attr_local_name(&name) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        if rt.doc.is_html_doc(owner_doc) {
            name.make_ascii_lowercase();
        }
        let o = rt.alloc_obj(
            Some(rt.dom_interfaces["Attr"]),
            ObjectKind::Attribute(Box::new(AttrData {
                owner_element: None,
                owner_doc,
                namespace_uri: None,
                name,
                value: String::new(),
            })),
        );
        Ok(JsVal::Object(o))
    });

    rt.set_native_method(doc, "createAttributeNS", |rt, this, args| {
        let Some(owner_doc) = unwrap_dom_node(rt, &this)
            .filter(|&n| matches!(rt.doc.nodes[n.0].kind, NodeKind::Document))
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = ns_arg(rt, args.first())?;
        let qname = rt.checked_text(&args[1])?.to_string();
        validate_and_extract_attr_qname(rt, ns_opt.as_deref(), &qname)?;
        let o = rt.alloc_obj(
            Some(rt.dom_interfaces["Attr"]),
            ObjectKind::Attribute(Box::new(AttrData {
                owner_element: None,
                owner_doc,
                namespace_uri: ns_opt,
                name: qname,
                value: String::new(),
            })),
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
            let Some(n) = owner(rt, &this) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str("TypeError: 1 argument required"));
            };
            let key = rt.checked_text(arg0)?.to_string();
            Ok(by_name(rt, n, &key).unwrap_or(JsVal::Null))
        });
    }
    for (proto, method) in [(el, "getAttributeNodeNS"), (map, "getNamedItemNS")] {
        rt.set_native_method(proto, method, |rt, this, args| {
            let Some(n) = owner(rt, &this) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            if args.len() < 2 {
                return Err(rt.throw_str("TypeError: 2 arguments required"));
            }
            let ns_opt = ns_arg(rt, args.first())?;
            let local = rt.checked_text(&args[1])?.to_string();
            Ok(by_ns(rt, n, ns_opt.as_deref(), &local).unwrap_or(JsVal::Null))
        });
    }
    for (proto, method) in [(el, "setAttributeNode"), (map, "setNamedItem")] {
        rt.set_native_method(proto, method, |rt, this, args| {
            set_attr_node_impl(rt, this, args, false)
        });
    }
    for (proto, method) in [(el, "setAttributeNodeNS"), (map, "setNamedItemNS")] {
        rt.set_native_method(proto, method, |rt, this, args| {
            set_attr_node_impl(rt, this, args, true)
        });
    }
    rt.set_native_method(map, "item", |rt, this, args| {
        let Some(n) = owner(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let i = args.first().map(JsVal::to_u32).unwrap_or_default() as usize;
        Ok(by_index(rt, n, i).unwrap_or(JsVal::Null))
    });
    rt.set_native_method(map, "removeNamedItem", |rt, this, args| {
        let Some(n) = owner(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let key = rt.checked_text(arg0)?.to_string();
        if let Some(old) = by_name(rt, n, &key) {
            remove(rt, n, &key);
            return Ok(old);
        }
        Err(throw_dom_exception(rt, 8, "NOT_FOUND_ERR"))
    });
    rt.set_native_method(map, "removeNamedItemNS", |rt, this, args| {
        let Some(n) = owner(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = ns_arg(rt, args.first())?;
        let local = rt.checked_text(&args[1])?.to_string();
        if let Some(old) = by_ns(rt, n, ns_opt.as_deref(), &local) {
            remove_ns(rt, n, ns_opt.as_deref(), &local);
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

pub(crate) fn adopt_subtree_attrs(rt: &mut JsRuntime, root: NodeId, new_owner: NodeId) {
    if rt.attributes.is_empty() {
        return;
    }
    let subtree: std::collections::HashSet<NodeId> =
        rt.doc.including_shadow(root).into_iter().collect();
    let attr_oids: Vec<ObjId> = rt
        .attributes
        .iter()
        .filter_map(|((el_id, _, _), &oid)| subtree.contains(el_id).then_some(oid))
        .collect();
    for oid in attr_oids {
        if let ObjectKind::Attribute(ref mut data) = rt.heap[oid.0].kind {
            data.owner_doc = new_owner;
        }
    }
}
