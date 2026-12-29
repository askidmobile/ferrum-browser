//! ParentNode, ChildNode and the underlying insertion algorithm.
use crate::{
    JsRuntime, JsVal,
    dom_traversal_range::{notify_dom_post_insert, notify_dom_pre_remove},
    web_apis::{process_connected_batch, throw_dom_exception, unwrap_dom_node},
};
use ferrum_html::{NodeId, NodeKind};
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum Operation {
    Append,
    Prepend,
    ReplaceAll,
    Before,
    After,
    Replace,
}

fn detach(rt: &mut JsRuntime, node: NodeId) {
    if rt.doc.nodes[node.0].parent.is_some() {
        rt.caret_placeholders.remove(&node);
        rt.temporary_nbsp.remove(&node);
        if !rt.temporary_nbsp.is_empty() {
            let tracked: Vec<NodeId> = rt
                .temporary_nbsp
                .keys()
                .copied()
                .filter(|&id| id != node && is_descendant_of(&rt.doc, id, node))
                .collect();
            for id in tracked {
                rt.temporary_nbsp.remove(&id);
            }
        }
        crate::frames::live::detach_in_mirror(rt, node);
        notify_dom_pre_remove(rt, node);
        rt.doc.detach(node);
        rt.dom_mutated = true;
    }
}

fn mutate(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], op: Operation) -> Result<JsVal, JsVal> {
    let Some(target) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: expected Node"));
    };
    let (parent, before, old) = match op {
        Operation::Append => (target, None, None),
        Operation::Prepend => (target, rt.doc.nodes[target.0].first_child, None),
        Operation::ReplaceAll => (target, None, None),
        _ => {
            let Some(parent) = rt.doc.nodes[target.0].parent else {
                return Ok(JsVal::Undefined);
            };
            let before = if matches!(op, Operation::Before) {
                Some(target)
            } else {
                rt.doc.nodes[target.0].next_sibling
            };
            (
                parent,
                before,
                matches!(op, Operation::Replace).then_some(target),
            )
        }
    };
    insert(
        rt,
        parent,
        args,
        before,
        old,
        matches!(op, Operation::ReplaceAll),
    )?;
    Ok(JsVal::Undefined)
}

fn insert(
    rt: &mut JsRuntime,
    parent: NodeId,
    args: &[JsVal],
    mut before: Option<NodeId>,
    old: Option<NodeId>,
    replace_all: bool,
) -> Result<(), JsVal> {
    if !matches!(
        rt.doc.nodes[parent.0].kind,
        NodeKind::Document | NodeKind::Element(_) | NodeKind::DocumentFragment
    ) {
        return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
    }
    for n in old.into_iter().chain(before) {
        if rt.doc.nodes[n.0].parent != Some(parent) {
            return Err(throw_dom_exception(rt, 8, "NOT_FOUND_ERR"));
        }
    }
    let mut nodes = Vec::new();
    let mut fragments = HashSet::new();
    for arg in args {
        let Some(n) = unwrap_dom_node(rt, arg) else {
            let s = rt.val_to_string(arg);
            nodes.push(rt.doc.create_text(&s));
            continue;
        };
        if rt.doc.shadow(n).is_some()
            || rt.doc.would_cycle(parent, n)
            || matches!(rt.doc.nodes[n.0].kind, NodeKind::Document)
        {
            return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
        }
        if matches!(rt.doc.nodes[n.0].kind, NodeKind::DocumentFragment) {
            fragments.insert(n);
            nodes.extend(rt.doc.children(n));
        } else {
            nodes.push(n);
        }
    }
    // Inserting a node twice moves the first occurrence to its final position.
    let mut moving = HashSet::new();
    nodes.reverse();
    nodes.retain(|&n| moving.insert(n));
    nodes.reverse();
    if matches!(rt.doc.nodes[parent.0].kind, NodeKind::Document) {
        let current = if replace_all {
            0
        } else {
            rt.doc
                .element_children(parent)
                .into_iter()
                .filter(|id| !moving.contains(id) && Some(*id) != old)
                .count()
        };
        let incoming = nodes
            .iter()
            .filter(|&&id| rt.doc.as_element(id).is_some())
            .count();
        if current + incoming > 1
            || nodes
                .iter()
                .any(|n| matches!(rt.doc.nodes[n.0].kind, NodeKind::Text(_)))
        {
            return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
        }
    }
    while let Some(id) = before
        && (moving.contains(&id) || Some(id) == old)
    {
        before = rt.doc.nodes[id.0].next_sibling;
    }
    for &f in &fragments {
        rt.doc.mutations.begin_children(f);
    }
    // Moving a node out of a parent and adding it back has distinct
    // removal and insertion records.
    for &n in &nodes {
        if !replace_all && Some(n) != old {
            detach(rt, n);
        }
    }
    for f in fragments {
        rt.doc.end_children(f);
    }
    rt.doc.mutations.begin_children(parent);
    if replace_all {
        for c in rt.doc.children(parent) {
            detach(rt, c);
        }
    } else if let Some(id) = old {
        detach(rt, id);
    }
    if replace_all {
        for &n in &nodes {
            detach(rt, n);
        }
    }
    let owner = rt.doc.nodes[parent.0].owner_doc;
    let mut index = if rt.ranges.is_empty() {
        0
    } else {
        let children = rt.doc.children(parent);
        children
            .iter()
            .position(|&n| Some(n) == before)
            .unwrap_or(children.len())
    };
    for &id in &nodes {
        let prev_owner = rt.doc.nodes[id.0].owner_doc;
        if prev_owner != owner {
            crate::frames::live::adopt_out_of_mirror(rt, id, owner);
            rt.doc.set_subtree_owner_doc(id, owner);
            crate::attributes::adopt_subtree_attrs(rt, id, owner);
        }
        rt.doc.insert_before(parent, id, before);
        notify_dom_post_insert(rt, parent, index);
        index += 1;
        rt.dom_mutated = true;
    }
    rt.doc.end_children(parent);
    if rt.frames.has_mirror(owner) {
        crate::frames::live::insert_batch_into_mirror(rt, parent, &nodes, before);
    }
    // Fragment children are now siblings in the target. Only run connection
    // steps once the entire list is present.
    process_connected_batch(rt, &nodes);
    Ok(())
}

fn node(rt: &mut JsRuntime, val: Option<&JsVal>) -> Result<NodeId, JsVal> {
    val.and_then(|v| unwrap_dom_node(rt, v))
        .ok_or_else(|| rt.throw_str("TypeError: expected Node"))
}

#[derive(Clone, Copy, PartialEq)]
enum Adjacent {
    Element,
    Text,
    Html,
}

// Use the same pre-insertion algorithm as insertBefore: preserve object
// identity, adoption, live ranges, CE reactions and mutation records.
fn markup_fragment(rt: &mut JsRuntime, parent: NodeId, html: &str) -> NodeId {
    let context_el = rt.doc.as_element(parent).cloned();
    let context = match &context_el {
        Some(el) => ferrum_html::FragmentContext::element(el),
        None => ferrum_html::FragmentContext::new(ferrum_html::Namespace::Html),
    };
    let parsed = ferrum_html::parse_fragment_with_scripting(html, context, rt.doc.scripting_enabled(parent));
    // Scripts parsed as markup stay inert, including after moving.
    let fragment = rt.doc.create_fragment();
    for id in parsed.children(parsed.root()) {
        let child = rt.doc.import_subtree(&parsed, id);
        rt.doc.append_child(fragment, child);
    }
    let owner_doc = rt.doc.nodes[parent.0].owner_doc;
    rt.doc.set_subtree_owner_doc(fragment, owner_doc);
    fragment
}
pub(crate) fn outer_html(rt: &mut JsRuntime, node: NodeId, html: &str) -> Result<(), JsVal> {
    let Some(parent) = rt.doc.nodes[node.0].parent else {
        return Ok(());
    };
    if matches!(rt.doc.nodes[parent.0].kind, NodeKind::Document) {
        return Err(throw_dom_exception(rt, 7, "NoModificationAllowedError"));
    }
    let fragment = markup_fragment(rt, parent, html);
    let value = crate::web_apis::wrap_dom_node(rt, fragment);
    insert(rt, parent, &[value], Some(node), Some(node), false)
}

fn adjacent(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], op: Adjacent) -> Result<JsVal, JsVal> {
    let target = node(rt, Some(&this))?;
    if rt.doc.as_element(target).is_none() || args.len() < 2 {
        return Err(rt.throw_str(
            "TypeError: insertAdjacent requires an Element receiver and two arguments",
        ));
    }
    let position = rt.checked_text(&args[0])?.to_ascii_lowercase();
    let data = if op == Adjacent::Element {
        let item = node(rt, Some(&args[1]))?;
        if rt.doc.as_element(item).is_none() {
            return Err(rt.throw_str("TypeError: expected Element"));
        }
        None
    } else if op == Adjacent::Html {
        Some(crate::trusted::html(
            rt,
            &args[1],
            "Element insertAdjacentHTML",
        )?)
    } else {
        Some(rt.checked_text(&args[1])?)
    };
    let anchor = &rt.doc.nodes[target.0];
    let (parent, before) = match position.as_str() {
        "beforebegin" | "afterend" => {
            if op == Adjacent::Html
                && anchor
                    .parent
                    .is_none_or(|n| matches!(rt.doc.nodes[n.0].kind, NodeKind::Document))
            {
                return Err(throw_dom_exception(rt, 7, "NoModificationAllowedError"));
            }
            let Some(parent) = anchor.parent else {
                return Ok(if op == Adjacent::Element {
                    JsVal::Null
                } else {
                    JsVal::Undefined
                });
            };
            (
                parent,
                if position == "beforebegin" {
                    Some(target)
                } else {
                    anchor.next_sibling
                },
            )
        }
        "afterbegin" => (target, anchor.first_child),
        "beforeend" => (target, None),
        _ => return Err(throw_dom_exception(rt, 12, "SyntaxError")),
    };
    let value = match data {
        None => args[1].clone(),
        Some(text) if op == Adjacent::Text => JsVal::Str(text),
        Some(html) => {
            let fragment = markup_fragment(rt, parent, &html);
            crate::web_apis::wrap_dom_node(rt, fragment)
        }
    };
    insert(
        rt,
        parent,
        std::slice::from_ref(&value),
        before,
        None,
        false,
    )?;
    Ok(if op == Adjacent::Element {
        value
    } else {
        JsVal::Undefined
    })
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let dp = rt.dom_proto;
    rt.set_native_method(dp, "insertAdjacentElement", |rt, t, a| {
        adjacent(rt, t, a, Adjacent::Element)
    });
    rt.set_native_method(dp, "insertAdjacentText", |rt, t, a| {
        adjacent(rt, t, a, Adjacent::Text)
    });
    rt.set_native_method(dp, "insertAdjacentHTML", |rt, t, a| {
        adjacent(rt, t, a, Adjacent::Html)
    });
    rt.set_native_method(dp, "append", |rt, t, a| mutate(rt, t, a, Operation::Append));
    rt.set_native_method(dp, "prepend", |rt, t, a| {
        mutate(rt, t, a, Operation::Prepend)
    });
    rt.set_native_method(dp, "before", |rt, t, a| mutate(rt, t, a, Operation::Before));
    rt.set_native_method(dp, "after", |rt, t, a| mutate(rt, t, a, Operation::After));
    rt.set_native_method(dp, "replaceWith", |rt, t, a| {
        mutate(rt, t, a, Operation::Replace)
    });
    rt.set_native_method(dp, "replaceChildren", |rt, t, a| {
        mutate(rt, t, a, Operation::ReplaceAll)
    });
    rt.set_native_method(dp, "appendChild", |rt, t, a| {
        let p = node(rt, Some(&t))?;
        node(rt, a.first())?;
        insert(rt, p, &a[..1], None, None, false)?;
        Ok(a[0].clone())
    });
    rt.set_native_method(dp, "insertBefore", |rt, t, a| {
        let p = node(rt, Some(&t))?;
        let child = node(rt, a.first())?;
        let before = match a.get(1) {
            Some(v) if !v.is_nullish() => Some(node(rt, Some(v))?),
            _ => None,
        };
        if before != Some(child) || rt.doc.nodes[child.0].parent != Some(p) {
            insert(rt, p, &a[..1], before, None, false)?;
        }
        Ok(a[0].clone())
    });
    rt.set_native_method(dp, "replaceChild", |rt, t, a| {
        let p = node(rt, Some(&t))?;
        let child = node(rt, a.first())?;
        let old = node(rt, a.get(1))?;
        if child != old || rt.doc.nodes[old.0].parent != Some(p) {
            insert(rt, p, &a[..1], Some(old), Some(old), false)?;
        }
        Ok(a[1].clone())
    });
    rt.set_native_method(dp, "removeChild", |rt, t, a| {
        let p = node(rt, Some(&t))?;
        let c = node(rt, a.first())?;
        if rt.doc.nodes[c.0].parent != Some(p) {
            return Err(throw_dom_exception(rt, 8, "NOT_FOUND_ERR"));
        }
        detach(rt, c);
        Ok(a[0].clone())
    });
    rt.set_native_method(dp, "remove", |rt, t, _| {
        let c = node(rt, Some(&t))?;
        detach(rt, c);
        Ok(JsVal::Undefined)
    });
}

fn is_descendant_of(doc: &ferrum_html::Document, mut node: NodeId, ancestor: NodeId) -> bool {
    for _ in 0..4096 {
        let Some(parent) = doc.nodes.get(node.0).and_then(|n| n.parent) else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        node = parent;
    }
    false
}
