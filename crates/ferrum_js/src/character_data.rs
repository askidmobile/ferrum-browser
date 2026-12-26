//! WHATWG DOM `CharacterData`, `Text.splitText()` and `Node.normalize()`.

use crate::dom_traversal_range::{notify_character_data_replace, notify_dom_post_insert, notify_dom_pre_remove, utf16_slice};
use crate::value::{JsString, JsVal};
use crate::vm::JsRuntime;
use crate::web_apis::{
    process_connected_nodes, throw_dom_exception, unwrap_dom_node, wrap_dom_node,
};
use ferrum_html::{NodeId, NodeKind};

/// Removes the temporary-NBSP offsets tracked for `node`. Called whenever a
/// Text node is removed so the runtime map cannot retain stale entries.
pub(crate) fn forget_temporary_nbsp(rt: &mut JsRuntime, node: NodeId) {
    rt.temporary_nbsp.remove(&node);
}

/// Registers newly inserted editor-created temporary NBSPs at `[start, start+len)`.
pub(crate) fn note_temporary_nbsp_insert(
    rt: &mut JsRuntime,
    node: NodeId,
    start: usize,
    data: &str,
) {
    let mut units = 0usize;
    let mut offsets = Vec::new();
    for ch in data.chars() {
        if ch == '\u{00A0}' {
            offsets.push(start + units);
        }
        units += ch.len_utf16();
    }
    if !offsets.is_empty() {
        if rt.temporary_nbsp.len() > 256 {
            let doc = &rt.doc;
            let map = &mut rt.temporary_nbsp;
            map.retain(|id, _| doc.contains(*id));
        }
        let entry = rt.temporary_nbsp.entry(node).or_default();
        entry.extend(offsets);
    }
}

/// Updates tracked temporary-NBSP offsets after replacing `count` UTF-16 units
/// at `offset` with `data_len` units. Offsets before/after the replaced span
/// shift as needed; an offset inside the overwritten span is dropped, and
/// replacement data never becomes temporary implicitly (editor paths add new
/// temporary NBSPs explicitly via `note_temporary_nbsp_insert`).
fn update_temporary_nbsp_replace(
    rt: &mut JsRuntime,
    node: NodeId,
    offset: usize,
    count: usize,
    data_len: usize,
) {
    let Some(offsets) = rt.temporary_nbsp.get(&node).cloned() else {
        return;
    };
    let end = offset.saturating_add(count);
    let mut next = std::collections::HashSet::new();
    for off in offsets {
        if off < offset {
            next.insert(off);
        } else if off >= end {
            next.insert(off.saturating_sub(count) + data_len);
        }
    }
    if next.is_empty() {
        rt.temporary_nbsp.remove(&node);
    } else {
        rt.temporary_nbsp.insert(node, next);
    }
}

fn character_data_node(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    let Some(node) = unwrap_dom_node(rt, this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if !matches!(
        rt.doc.nodes.get(node.0).map(|n| &n.kind),
        Some(NodeKind::Text(_) | NodeKind::Comment(_))
    ) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    Ok(node)
}

fn text_node(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    let Some(node) = unwrap_dom_node(rt, this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if !matches!(
        rt.doc.nodes.get(node.0).map(|n| &n.kind),
        Some(NodeKind::Text(_))
    ) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    Ok(node)
}

fn require_args(rt: &mut JsRuntime, args: &[JsVal], count: usize, name: &str) -> Result<(), JsVal> {
    if args.len() < count {
        return Err(rt.throw_str(format!(
            "TypeError: {name} requires {count} argument(s)"
        )));
    }
    Ok(())
}

fn offset_arg(rt: &mut JsRuntime, args: &[JsVal], index: usize, name: &str) -> Result<usize, JsVal> {
    args.get(index)
        .map(|v| v.to_u32() as usize)
        .ok_or_else(|| rt.throw_str(format!("TypeError: {name} requires an offset")))
}

fn data_arg(rt: &mut JsRuntime, args: &[JsVal], index: usize, name: &str) -> Result<String, JsVal> {
    let Some(value) = args.get(index) else {
        return Err(rt.throw_str(format!("TypeError: {name} requires data")));
    };
    Ok(rt.checked_text(value)?.to_string())
}

fn current_data(rt: &JsRuntime, node: NodeId) -> Option<String> {
    match &rt.doc.nodes.get(node.0)?.kind {
        NodeKind::Text(t) | NodeKind::Comment(t) => Some(t.clone()),
        _ => None,
    }
}

/// Core "replace data" algorithm (WHATWG DOM §4.2.3).
///
/// Adjusts live Range endpoints (including the selection's range) and queues a
/// `characterData` mutation record through `Document::set_character_data`.
pub(crate) fn replace_data_raw(
    rt: &mut JsRuntime,
    node: NodeId,
    offset: usize,
    count: usize,
    data: &str,
    propagate_mirror: bool,
) -> Result<(), JsVal> {
    let Some(old) = current_data(rt, node) else {
        return Err(rt.throw_str("TypeError: expected CharacterData"));
    };
    let len = JsString::utf16_len_str(&old);
    if offset > len {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let count = count.min(len - offset);
    let new_len = len - count + JsString::utf16_len_str(data);
    let new_data = format!(
        "{}{}{}",
        utf16_slice(&old, 0, offset),
        data,
        utf16_slice(&old, offset + count, len)
    );
    notify_character_data_replace(rt, node, offset, count, len, new_len);
    update_temporary_nbsp_replace(rt, node, offset, count, new_len - (len - count));
    rt.doc.set_character_data(node, new_data);
    if propagate_mirror {
        crate::frames::live::replace_data_in_mirror(rt, node, offset, count, data);
    }
    rt.dom_mutated = true;
    Ok(())
}

pub(crate) fn replace_data_with_mirror(
    rt: &mut JsRuntime,
    node: NodeId,
    offset: usize,
    count: usize,
    data: &str,
) -> Result<(), JsVal> {
    replace_data_raw(rt, node, offset, count, data, true)
}

fn node_data(rt: &JsRuntime, node: NodeId) -> String {
    match &rt.doc.nodes[node.0].kind {
        NodeKind::Text(t) | NodeKind::Comment(t) => t.clone(),
        _ => String::new(),
    }
}

fn detach_node(rt: &mut JsRuntime, node: NodeId) {
    if rt.doc.nodes[node.0].parent.is_none() {
        return;
    }
    forget_temporary_nbsp(rt, node);
    crate::frames::live::detach_in_mirror(rt, node);
    notify_dom_pre_remove(rt, node);
    rt.doc.detach(node);
    rt.dom_mutated = true;
}

fn insert_text_after(rt: &mut JsRuntime, node: NodeId, new_node: NodeId) {
    let Some(parent) = rt.doc.nodes[node.0].parent else {
        return;
    };
    let before = rt.doc.nodes[node.0].next_sibling;
    let kids = rt.doc.children(parent);
    let index = kids
        .iter()
        .position(|&child| Some(child) == before)
        .unwrap_or(kids.len());
    rt.doc.mutations.begin_children(parent);
    rt.doc.insert_before(parent, new_node, before);
    notify_dom_post_insert(rt, parent, index);
    rt.doc.end_children(parent);
    process_connected_nodes(rt, new_node);
    rt.dom_mutated = true;
}

fn append_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = character_data_node(rt, &this)?;
    require_args(rt, args, 1, "appendData")?;
    let data = data_arg(rt, args, 0, "appendData")?;
    let len = JsString::utf16_len_str(&node_data(rt, node));
    replace_data_with_mirror(rt, node, len, 0, &data)?;
    Ok(JsVal::Undefined)
}

fn insert_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = character_data_node(rt, &this)?;
    require_args(rt, args, 2, "insertData")?;
    let offset = offset_arg(rt, args, 0, "insertData")?;
    let data = data_arg(rt, args, 1, "insertData")?;
    replace_data_with_mirror(rt, node, offset, 0, &data)?;
    Ok(JsVal::Undefined)
}

fn delete_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = character_data_node(rt, &this)?;
    require_args(rt, args, 2, "deleteData")?;
    let offset = offset_arg(rt, args, 0, "deleteData")?;
    let count = offset_arg(rt, args, 1, "deleteData")?;
    replace_data_with_mirror(rt, node, offset, count, "")?;
    Ok(JsVal::Undefined)
}

fn replace_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = character_data_node(rt, &this)?;
    require_args(rt, args, 3, "replaceData")?;
    let offset = offset_arg(rt, args, 0, "replaceData")?;
    let count = offset_arg(rt, args, 1, "replaceData")?;
    let data = data_arg(rt, args, 2, "replaceData")?;
    replace_data_with_mirror(rt, node, offset, count, &data)?;
    Ok(JsVal::Undefined)
}

fn substring_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = character_data_node(rt, &this)?;
    require_args(rt, args, 2, "substringData")?;
    let offset = offset_arg(rt, args, 0, "substringData")?;
    let count = offset_arg(rt, args, 1, "substringData")?;
    let data = node_data(rt, node);
    let len = JsString::utf16_len_str(&data);
    if offset > len {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let end = offset.saturating_add(count).min(len);
    Ok(JsVal::str(utf16_slice(&data, offset, end)))
}

fn split_text(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = text_node(rt, &this)?;
    let offset = offset_arg(rt, args, 0, "splitText")?;
    let data = node_data(rt, node);
    let len = JsString::utf16_len_str(&data);
    if offset > len {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let left = utf16_slice(&data, 0, offset);
    let right = utf16_slice(&data, offset, len);
    let tracked_before = rt.temporary_nbsp.get(&node).cloned().unwrap_or_default();
    // Replace the original node's data without mirror propagation; the split
    // mirror helper performs the matching child-side replace and insertion.
    replace_data_raw(rt, node, offset, len - offset, "", false)?;
    let is_cdata = rt.doc.is_cdata(node);
    let new_node = if is_cdata {
        rt.doc.create_cdata_section(&right)
    } else {
        rt.doc.create_text(&right)
    };
    let owner = rt.doc.nodes[node.0].owner_doc;
    rt.doc.nodes[new_node.0].owner_doc = owner;
    // Tracked temporary NBSPs on the split tail follow the new Text node.
    let mut left_tracked = std::collections::HashSet::new();
    let mut right_tracked = std::collections::HashSet::new();
    for off in tracked_before {
        if off < offset {
            left_tracked.insert(off);
        } else {
            right_tracked.insert(off - offset);
        }
    }
    if left_tracked.is_empty() {
        rt.temporary_nbsp.remove(&node);
    } else {
        rt.temporary_nbsp.insert(node, left_tracked);
    }
    if !right_tracked.is_empty() {
        rt.temporary_nbsp.insert(new_node, right_tracked);
    }
    if rt.doc.nodes[node.0].parent.is_some() {
        crate::frames::live::split_text_in_mirror(rt, node, &left, new_node, &right);
        insert_text_after(rt, node, new_node);
    }
    Ok(wrap_dom_node(rt, new_node))
}

fn normalize(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(root) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if rt.doc.nodes.get(root.0).is_none() {
        return Ok(JsVal::Undefined);
    }
    let mut nodes = vec![root];
    nodes.extend(rt.doc.descendants(root));
    let mut changed = false;
    for node in nodes {
        if rt.doc.nodes.get(node.0).is_none() {
            continue;
        }
        let len = match &rt.doc.nodes[node.0].kind {
            NodeKind::Text(t) => JsString::utf16_len_str(t),
            _ => continue,
        };
        if len == 0 {
            if rt.doc.nodes[node.0].parent.is_some() {
                detach_node(rt, node);
                changed = true;
            }
            continue;
        }
        let next = rt.doc.nodes[node.0].next_sibling;
        if let Some(next_id) = next
            && matches!(
                rt.doc.nodes.get(next_id.0).map(|n| &n.kind),
                Some(NodeKind::Text(_))
            )
        {
            let data = node_data(rt, node);
            let tracked_node = rt.temporary_nbsp.get(&node).cloned().unwrap_or_default();
            replace_data_with_mirror(rt, next_id, 0, 0, &data)?;
            if !tracked_node.is_empty() {
                // node's data was prepended at the front of next_id, so its
                // tracked offsets keep the same absolute positions.
                let entry = rt.temporary_nbsp.entry(next_id).or_default();
                entry.extend(tracked_node);
            }
            detach_node(rt, node);
            changed = true;
        }
    }
    if changed {
        rt.dom_mutated = true;
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let Some(char_proto) = rt.dom_interfaces.get("CharacterData").copied() else {
        return;
    };
    rt.set_native_method(char_proto, "appendData", append_data);
    rt.set_native_method(char_proto, "insertData", insert_data);
    rt.set_native_method(char_proto, "deleteData", delete_data);
    rt.set_native_method(char_proto, "replaceData", replace_data);
    rt.set_native_method(char_proto, "substringData", substring_data);
    if let Some(&text_proto) = rt.dom_interfaces.get("Text") {
        rt.set_native_method(text_proto, "splitText", split_text);
    }
    rt.set_native_method(rt.dom_proto, "normalize", normalize);
}
