//! Shadow trees and slot distribution. Never expose closed roots through
//! host.shadowRoot, assignedSlot or an outside event path.
use super::*;
use crate::events;
use ferrum_html::ShadowRoot;

fn attach(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = node(rt, &this)?;
    let Some(opts @ JsVal::Object(_)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected shadow options"));
    };
    let mode = rt.get_prop(opts, "mode")?;
    let closed = match rt.val_to_string(&mode).as_str() {
        "open" => false,
        "closed" => true,
        _ => return Err(rt.throw_str("TypeError: invalid shadow root mode")),
    };
    let assignment = rt.get_prop(opts, "slotAssignment")?;
    let manual = if matches!(assignment, JsVal::Undefined) {
        false
    } else {
        match rt.val_to_string(&assignment).as_str() {
            "manual" => true,
            "named" => false,
            _ => return Err(rt.throw_str("TypeError: invalid slotAssignment")),
        }
    };
    let config = ShadowRoot {
        host: id,
        closed,
        manual,
        delegates_focus: rt.get_prop(opts, "delegatesFocus")?.to_bool(),
        clonable: rt.get_prop(opts, "clonable")?.to_bool(),
        serializable: rt.get_prop(opts, "serializable")?.to_bool(),
        declarative: false,
    };
    if !rt.doc.shadow_host_allowed(id) {
        return Err(unsupported(rt));
    }
    if super::shadow_disabled_for(rt, id) {
        return Err(unsupported(rt));
    }
    let root = rt
        .doc
        .attach_shadow(config)
        .ok_or_else(|| unsupported(rt))?;
    rt.dom_mutated = true;
    Ok(wrap_dom_node(rt, root))
}
fn assigned(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], elements: bool) -> ResultVal {
    let slot = node(rt, &this)?;
    if !rt.doc.is_slot(slot) {
        return Err(rt.throw_str("TypeError: expected HTMLSlotElement"));
    }
    let flatten =
        matches!(args.first(),Some(v@JsVal::Object(_)) if rt.get_prop(v,"flatten")?.to_bool());
    let mut list = if flatten {
        rt.doc.flattened_nodes(slot)
    } else {
        rt.doc.assigned_nodes(slot)
    };
    if elements {
        list.retain(|&id| rt.doc.as_element(id).is_some());
    }
    let values = list.into_iter().map(|id| wrap_dom_node(rt, id)).collect();
    Ok(JsVal::Object(rt.alloc_array(values)))
}
fn assign(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let slot = node(rt, &this)?;
    if !rt.doc.is_slot(slot) {
        return Err(rt.throw_str("TypeError: expected HTMLSlotElement"));
    }
    let mut list = Vec::new();
    for arg in args {
        let n = node(rt, arg)?;
        if !rt.doc.slottable(n) {
            return Err(rt.throw_str("TypeError: expected Element or Text"));
        }
        list.push(n);
    }
    rt.doc.assign(slot, list);
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}
fn access(rt: &mut JsRuntime, this: JsVal, key: &str) -> ResultVal {
    let id = node(rt, &this)?;
    if key == "shadowRoot" {
        let root = rt
            .doc
            .shadow_root(id)
            .filter(|&n| rt.doc.shadow(n).is_some_and(|s| !s.closed));
        return Ok(root.map_or(JsVal::Null, |n| wrap_dom_node(rt, n)));
    }
    if key == "assignedSlot" {
        let slot = rt.doc.assigned_slot(id).filter(|&n| {
            rt.doc
                .shadow(rt.doc.tree_root(n))
                .is_some_and(|s| !s.closed)
        });
        return Ok(slot.map_or(JsVal::Null, |n| wrap_dom_node(rt, n)));
    }
    let Some(&info) = rt.doc.shadow(id) else {
        return Err(rt.throw_str("TypeError: expected ShadowRoot"));
    };
    Ok(match key {
        "host" => wrap_dom_node(rt, info.host),
        "mode" => JsVal::str(if info.closed { "closed" } else { "open" }),
        "slotAssignment" => JsVal::str(if info.manual { "manual" } else { "named" }),
        "delegatesFocus" => JsVal::Bool(info.delegates_focus),
        "clonable" => JsVal::Bool(info.clonable),
        "serializable" => JsVal::Bool(info.serializable),
        "activeElement" => crate::realms::focused_node_for_root(rt, id)
            .map_or(JsVal::Null, |n| wrap_dom_node(rt, n)),
        _ => JsVal::Undefined,
    })
}
fn get_html(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = node(rt, &this)?;
    let mut serializable = false;
    let mut roots = vec![];
    if let Some(options @ JsVal::Object(_)) = args.first() {
        serializable = rt.get_prop(options, "serializableShadowRoots")?.to_bool();
        let list = rt.get_prop(options, "shadowRoots")?;
        if !matches!(list, JsVal::Undefined) {
            for value in rt.iterable_to_vec(&list)? {
                let root = node(rt, &value)?;
                if rt.doc.shadow(root).is_none() {
                    return Err(rt.throw_str("TypeError: expected ShadowRoot"));
                }
                roots.push(root);
            }
        }
    }
    Ok(JsVal::str(rt.doc.get_html(id, serializable, &roots)))
}
fn set_html_unsafe(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let id = node(rt, &this)?;
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: missing HTML"));
    };
    if let Some(options @ JsVal::Object(_)) = args.get(1)
        && (!matches!(rt.get_prop(options, "sanitizer")?, JsVal::Undefined)
            || rt.get_prop(options, "runScripts")?.to_bool())
    {
        // Never discard a requested security policy silently.
        return Err(unsupported(rt));
    }
    let sink = if rt.doc.shadow(id).is_some() {
        "ShadowRoot setHTMLUnsafe"
    } else {
        "Element setHTMLUnsafe"
    };
    let text = crate::trusted::html(rt, value, sink)?;
    crate::realms::detach_children(rt, id);
    rt.doc.set_inner_html(id, &text);
    rt.doc.materialize_declarative(id);
    if crate::realms::connected_active_realm(rt, id).is_some() {
        for c in rt.doc.children(id) {
            crate::web_apis::process_connected_nodes(rt, c);
        }
    }
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}
fn reflect_template(
    rt: &mut JsRuntime,
    this: JsVal,
    key: &str,
    value: Option<&JsVal>,
) -> ResultVal {
    let id = node(rt, &this)?;
    if rt.doc.template_contents(id).is_none() {
        return Err(rt.throw_str("TypeError: expected HTMLTemplateElement"));
    }
    let key = key.to_ascii_lowercase();
    let choices = match key.as_str() {
        "shadowrootmode" => Some(["open", "closed"]),
        "shadowrootslotassignment" => Some(["named", "manual"]),
        _ => None,
    };
    if let Some(v) = value {
        if choices.is_some() {
            let attr = rt.val_to_string(v);
            rt.doc.set_attribute(id, &key, &attr);
        } else if v.to_bool() {
            rt.doc.set_attribute(id, &key, "")
        } else {
            rt.doc.remove_attribute(id, &key)
        }
        rt.dom_mutated = true;
        return Ok(JsVal::Undefined);
    }
    let v = rt.doc.get_attribute(id, &key);
    if let Some(choices) = choices {
        let raw = v.unwrap_or_default();
        Ok(JsVal::str(
            choices
                .into_iter()
                .find(|item| raw.eq_ignore_ascii_case(item))
                .unwrap_or(""),
        ))
    } else {
        Ok(JsVal::Bool(v.is_some()))
    }
}
pub(super) fn install(rt: &mut JsRuntime) {
    let el = rt.dom_interfaces["Element"];
    let p = rt.dom_interfaces["ShadowRoot"];
    let slot = rt.dom_interfaces["HTMLSlotElement"];
    let frag = rt.dom_interfaces["DocumentFragment"];
    rt.set_native_method(el, "attachShadow", attach);
    for p in [el, p] {
        rt.set_native_method(p, "getHTML", get_html);
        rt.set_native_method(p, "setHTMLUnsafe", set_html_unsafe);
    }
    let template = rt.dom_interfaces["HTMLTemplateElement"];
    macro_rules! reflect {
        ($($key:literal),*)=>{$({
            let getter=rt.alloc_native_fn(concat!("get ",$key),|rt,this,_|reflect_template(rt,this,$key,None));
            let setter=rt.alloc_native_fn(concat!("set ",$key),|rt,this,args|reflect_template(rt,this,$key,Some(args.first().unwrap_or(&JsVal::Undefined))));
            rt.heap[template.0].accessor($key,getter,true,true);
            rt.heap[template.0].accessor($key,setter,false,true);
        })*}
    }
    reflect!(
        "shadowRootMode",
        "shadowRootDelegatesFocus",
        "shadowRootClonable",
        "shadowRootSerializable",
        "shadowRootSlotAssignment"
    );
    rt.set_native_method(frag, "getElementById", crate::web_apis::selectors::get_by_id);
    rt.set_native_method(slot, "assign", assign);
    rt.set_native_method(slot, "assignedElements", |rt, t, args| {
        assigned(rt, t, args, true)
    });
    rt.set_native_method(slot, "assignedNodes", |rt, t, args| {
        assigned(rt, t, args, false)
    });
    if let Some(prop) = rt.heap[el.0].props.get("innerHTML").cloned() {
        rt.heap[p.0].put("innerHTML", prop);
    }
    macro_rules! properties{
        ($p:expr,$($key:literal),*)=>{$({
            let getter=rt.alloc_native_fn(concat!("get ",$key), |rt,t,_|access(rt,t,$key));
            rt.heap[$p.0].accessor($key,getter,true,true);
        })*}
    }
    properties!(el, "shadowRoot", "assignedSlot");
    let text = rt.dom_interfaces["Text"];
    properties!(text, "assignedSlot");
    properties!(
        p,
        "host",
        "delegatesFocus",
        "mode",
        "clonable",
        "serializable",
        "slotAssignment",
        "activeElement"
    );
}
/// Slot distribution sampled before MutationObserver callbacks run. A slot
/// first changed by a callback belongs to the next notification instead of
/// overtaking promises queued by that callback (DOM notify mutation observers).
pub(crate) struct SlotSnapshot {
    generation: u64,
    assignments: Vec<(NodeId, Vec<NodeId>)>,
}

pub(crate) fn snapshot_assignments(rt: &JsRuntime) -> SlotSnapshot {
    SlotSnapshot {
        generation: rt.doc.dirty_generation,
        assignments: rt
            .doc
            .slots()
            .iter()
            .map(|&slot| (slot, rt.doc.assigned_nodes(slot)))
            .collect(),
    }
}

pub(crate) fn notify_snapshot(rt: &mut JsRuntime, snapshot: SlotSnapshot) -> bool {
    if !rt.doc.has_shadow_trees()
        || rt.custom.notifying
        || snapshot.generation == rt.custom.slot_generation
    {
        return false;
    }
    rt.custom.slot_generation = snapshot.generation;
    let mut changed = Vec::new();
    for (slot, list) in snapshot.assignments {
        if !rt.doc.is_slot(slot) {
            continue;
        }
        let old = rt.custom.assignments.entry(slot).or_default();
        if list != *old {
            *old = list;
            changed.push(slot);
        }
    }
    rt.custom.notifying = true;
    for &slot in &changed {
        let ev = events::create(rt, "slotchange", true);
        rt.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
        events::dispatch_dom(rt, Some(slot), ev);
    }
    rt.custom.notifying = false;
    !changed.is_empty()
}

/// Coalesce assignment changes made during a script before notifying
/// listeners. Do not send a slotchange for an initial empty slot.
pub(crate) fn notify(rt: &mut JsRuntime) -> bool {
    if !rt.doc.has_shadow_trees()
        || rt.doc.dirty_generation == rt.custom.slot_generation
        || rt.custom.notifying
    {
        return false;
    }
    let snapshot = snapshot_assignments(rt);
    notify_snapshot(rt, snapshot)
}
