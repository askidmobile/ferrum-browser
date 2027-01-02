//! Live DOMStringMap and DOMTokenList views. Attribute storage remains the
//! source of truth, including when scripts use setAttribute or delete.
use crate::JsRuntime;
use crate::value::{JsVal, ObjId, ObjectKind};
use ferrum_html::NodeId;

pub(crate) fn cached(rt: &mut JsRuntime, node: NodeId, name: &'static str) -> JsVal {
    if let Some(&o) = rt.dom_collections.get(&(node, name)) {
        return JsVal::Object(o);
    }
    let (kind, proto_name) = match name {
        "DOMStringMap" => (ObjectKind::Dataset(node), name),
        "DOMTokenList" => (ObjectKind::DomClassList(node), name),
        "htmlFor" => (ObjectKind::DomForList(node), "DOMTokenList"),
        "StylePropertyMap" => (
            ObjectKind::StyleMap {
                node,
                computed: false,
            },
            "StylePropertyMap",
        ),
        "StylePropertyMapReadOnly" => (
            ObjectKind::StyleMap {
                node,
                computed: true,
            },
            "StylePropertyMapReadOnly",
        ),
        _ => (ObjectKind::DomStyle(node), name),
    };
    let o = rt.alloc_obj(rt.dom_interfaces.get(proto_name).copied(), kind);
    rt.dom_collections.insert((node, name), o);
    JsVal::Object(o)
}

fn to_key(attr: &str) -> Option<String> {
    let suffix = attr.strip_prefix("data-")?;
    if suffix.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let mut key = String::with_capacity(suffix.len());
    let mut chars = suffix.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '-' && chars.peek().is_some_and(char::is_ascii_lowercase) {
            key.push(chars.next()?.to_ascii_uppercase());
        } else {
            key.push(c)
        }
    }
    Some(key)
}
fn to_attribute(key: &str) -> Option<String> {
    if key
        .as_bytes()
        .windows(2)
        .any(|p| p[0] == b'-' && p[1].is_ascii_lowercase())
    {
        return None;
    }
    let mut name = String::from("data-");
    for c in key.chars() {
        if c.is_ascii_uppercase() {
            name.push('-');
            name.push(c.to_ascii_lowercase());
        } else {
            name.push(c)
        }
    }
    Some(name)
}
pub(crate) fn data_keys(rt: &JsRuntime, node: NodeId) -> Vec<String> {
    let Some(el) = rt.doc.as_element(node) else {
        return vec![];
    };
    el.attributes
        .iter()
        .filter_map(|(k, _)| to_key(k))
        .collect()
}
pub(crate) fn data(rt: &JsRuntime, node: NodeId, key: &str) -> Option<JsVal> {
    if key.starts_with("@@") {
        return None;
    }
    rt.doc
        .as_element(node)?
        .get_attr(&to_attribute(key)?)
        .map(JsVal::str)
}
pub(crate) fn write(
    rt: &mut JsRuntime,
    node: NodeId,
    key: &str,
    value: &JsVal,
) -> Result<(), JsVal> {
    let Some(name) = to_attribute(key) else {
        return Err(crate::errors::dom(
            rt,
            "SyntaxError",
            "Invalid dataset property",
            None,
        ));
    };
    if name
        .chars()
        .any(|c| c.is_ascii_whitespace() || matches!(c, '/' | '>' | '<' | '=' | '"' | '\'' | '\0'))
    {
        return Err(crate::errors::dom(
            rt,
            "InvalidCharacterError",
            "Invalid attribute name",
            None,
        ));
    }
    let s = rt.val_to_string(value);
    rt.doc.set_attribute(node, &name, &s);
    rt.dom_mutated = true;
    Ok(())
}
pub(crate) fn delete(rt: &mut JsRuntime, node: NodeId, key: &str) {
    if let Some(name) = to_attribute(key)
        && rt.doc.get_attribute(node, &name).is_some()
    {
        rt.doc.remove_attribute(node, &name);
        rt.dom_mutated = true;
    }
}
fn receiver(rt: &mut JsRuntime, t: &JsVal) -> Result<(NodeId, &'static str), JsVal> {
    if let JsVal::Object(o) = t {
        match &rt.heap[o.0].kind {
            ObjectKind::DomClassList(n) => return Ok((*n, "class")),
            ObjectKind::DomForList(n) => return Ok((*n, "for")),
            _ => {}
        }
    }
    Err(rt.throw_str("TypeError: invalid DOMTokenList receiver"))
}
pub(crate) fn tokens(rt: &JsRuntime, n: NodeId) -> &[String] {
    rt.doc
        .as_element(n)
        .map(|e| e.classes.as_slice())
        .unwrap_or_default()
}
pub(crate) fn token_kind(kind: &ObjectKind) -> Option<(NodeId, &'static str)> {
    match kind {
        ObjectKind::DomClassList(n) => Some((*n, "class")),
        ObjectKind::DomForList(n) => Some((*n, "for")),
        _ => None,
    }
}
/// Token list for a `DOMTokenList` view backed by either `class` or `for`.
pub(crate) fn list_tokens(rt: &JsRuntime, n: NodeId, attr: &str) -> Vec<String> {
    if attr == "class" {
        return tokens(rt, n).to_vec();
    }
    let mut out: Vec<String> = Vec::new();
    let Some(raw) = rt.doc.get_attribute(n, attr) else {
        return out;
    };
    for token in raw.split(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')) {
        if !token.is_empty() && !out.iter().any(|v| v == token) {
            out.push(token.to_owned());
        }
    }
    out
}
pub(crate) fn value_for(rt: &JsRuntime, n: NodeId, attr: &str) -> JsVal {
    JsVal::str(rt.doc.get_attribute(n, attr).unwrap_or_default())
}
fn validate(rt: &mut JsRuntime, token: &str) -> Result<(), JsVal> {
    if token.is_empty() {
        return Err(crate::errors::dom(
            rt,
            "SyntaxError",
            "A token must not be empty",
            None,
        ));
    }
    if token
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'))
    {
        return Err(crate::errors::dom(
            rt,
            "InvalidCharacterError",
            "A token must not include whitespace",
            None,
        ));
    }
    Ok(())
}
pub(crate) fn set_value(rt: &mut JsRuntime, node: NodeId, v: &JsVal) {
    set_value_for(rt, node, "class", v);
}
pub(crate) fn set_value_for(rt: &mut JsRuntime, node: NodeId, attr: &str, v: &JsVal) {
    let text = rt.val_to_string(v);
    let before = rt.doc.dirty_generation;
    rt.doc.set_attribute(node, attr, &text);
    if rt.doc.dirty_generation != before {
        rt.dom_mutated = true;
    }
}
fn update_for(rt: &mut JsRuntime, node: NodeId, attr: &str, parts: &[String]) {
    if parts.is_empty() && rt.doc.as_element(node).and_then(|e| e.get_attr(attr)).is_none() {
        return;
    }
    let before = rt.doc.dirty_generation;
    rt.doc.set_attribute(node, attr, &parts.join(" "));
    if rt.doc.dirty_generation != before {
        rt.dom_mutated = true;
    }
}
fn change(rt: &mut JsRuntime, t: JsVal, arguments: &[JsVal], add: bool) -> Result<JsVal, JsVal> {
    let (node, attr) = receiver(rt, &t)?;
    let names: Vec<_> = arguments.iter().map(|v| rt.val_to_string(v)).collect();
    for name in &names {
        validate(rt, name)?;
    }
    let mut parts = list_tokens(rt, node, attr);
    if add {
        if parts.len() <= 8 {
            for v in names {
                if !parts.iter().any(|existing| existing == &v) {
                    parts.push(v);
                }
            }
        } else {
            let mut seen = parts
                .iter()
                .cloned()
                .collect::<std::collections::HashSet<_>>();
            for v in names {
                if seen.insert(v.clone()) {
                    parts.push(v);
                }
            }
        }
    } else if names.len() <= 8 {
        parts.retain(|part| !names.iter().any(|n| n == part));
    } else {
        let names = names.into_iter().collect::<std::collections::HashSet<_>>();
        parts.retain(|part| !names.contains(part));
    }
    update_for(rt, node, attr, &parts);
    Ok(JsVal::Undefined)
}
pub(crate) fn interface(rt: &mut JsRuntime, name: &'static str) -> ObjId {
    let p = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(name, p);
    let ctor = rt.alloc_native_fn(name, |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_global(name, JsVal::Object(ctor));
    rt.set_prop_raw(p, "constructor", JsVal::Object(ctor));
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(p));
    p
}

pub(crate) fn install(rt: &mut JsRuntime) {
    interface(rt, "DOMStringMap");
    interface(rt, "CSSStyleDeclaration");
    let proto = interface(rt, "DOMTokenList");
    rt.set_native_method(proto, "item", |rt, t, args| {
        let (node, attr) = receiver(rt, &t)?;
        let i = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
        Ok(list_tokens(rt, node, attr)
            .get(i)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(proto, "add", |rt, t, a| change(rt, t, a, true));
    rt.set_native_method(proto, "remove", |rt, t, a| change(rt, t, a, false));
    rt.set_native_method(proto, "contains", |rt, t, a| {
        let (n, attr) = receiver(rt, &t)?;
        let name = rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined));
        Ok(JsVal::Bool(list_tokens(rt, n, attr).contains(&name)))
    });
    rt.set_native_method(proto, "toggle", |rt, t, a| {
        let (n, attr) = receiver(rt, &t)?;
        let name = rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined));
        validate(rt, &name)?;
        let mut parts = list_tokens(rt, n, attr);
        let had = parts.contains(&name);
        let want = a
            .get(1)
            .filter(|v| !matches!(v, JsVal::Undefined))
            .map(JsVal::to_bool)
            .unwrap_or(!had);
        if want != had {
            if want {
                parts.push(name)
            } else {
                parts.retain(|v| *v != name)
            }
            update_for(rt, n, attr, &parts);
        }
        Ok(JsVal::Bool(want))
    });
    rt.set_native_method(proto, "replace", |rt, t, a| {
        let (n, attr) = receiver(rt, &t)?;
        let old = rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined));
        let new = rt.val_to_string(a.get(1).unwrap_or(&JsVal::Undefined));
        validate(rt, &old)?;
        validate(rt, &new)?;
        let mut parts = list_tokens(rt, n, attr);
        let Some(i) = parts.iter().position(|p| *p == old) else {
            return Ok(JsVal::Bool(false));
        };
        if let Some(j) = parts.iter().position(|p| *p == new)
            && i != j
        {
            parts.remove(i.max(j));
            parts[i.min(j)] = new;
        } else {
            parts[i] = new;
        }
        update_for(rt, n, attr, &parts);
        Ok(JsVal::Bool(true))
    });
    rt.set_native_method(proto, "supports", |rt, _, _| {
        Err(rt.throw_str("TypeError: classList has no supported token set"))
    });
    rt.set_native_method(proto, "toString", |rt, t, _| {
        let (n, attr) = receiver(rt, &t)?;
        Ok(value_for(rt, n, attr))
    });
    for name in ["@@iterator", "entries", "values", "keys", "forEach"] {
        if let Some(m) = rt.heap[rt.array_proto.0]
            .props
            .get(name)
            .map(|s| s.value.clone())
        {
            rt.set_prop_raw(proto, name, m);
        }
    }
}
