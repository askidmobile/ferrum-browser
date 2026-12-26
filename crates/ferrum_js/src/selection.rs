//! W3C Selection API backed by live DOM ranges.
//!
//! Each document owns at most one live `Selection` object (a singleton per
//! document/realm). Its range is stored in `JsRuntime::ranges`, so the existing
//! live-range mutation hooks update it automatically when DOM nodes move or
//! character data changes.

use crate::dom_traversal_range::{
    RangeState, alloc_range, compare_points, node_length, range_slot_exposed, range_to_string,
    release_range, wrap_range_index,
};
use crate::value::{FxHashMap, JsVal, ObjId, ObjectKind, fx_hash_map};
use crate::vm::JsRuntime;
use crate::web_apis::{
    DomEventInit, dispatch_dom_event, throw_dom_exception, unwrap_dom_node, wrap_dom_node,
};
use ferrum_html::{NodeId, NodeKind};

#[derive(Debug, Clone)]
pub struct SelectionState {
    pub doc_root: Option<NodeId>,
    pub range_idx: Option<usize>,
    /// True when `range_idx` was allocated by the selection itself and may be
    /// updated in place while no JS Range wrapper has been handed out for it.
    pub owns_range: bool,
    pub backward: bool,
    pub wrapper: Option<ObjId>,
}

impl SelectionState {
    fn empty(doc_root: Option<NodeId>) -> Self {
        Self {
            doc_root,
            range_idx: None,
            owns_range: false,
            backward: false,
            wrapper: None,
        }
    }

    /// A detached slot whose JS `Selection` wrapper may still be reachable.
    /// The wrapper stays attached to the slot so `ensure_slot` never hands
    /// the index to another document until GC collects it, and `selection_index`
    /// verifies the receiver wrapper before resolving any state.
    fn detached(wrapper: Option<ObjId>) -> Self {
        Self {
            doc_root: None,
            range_idx: None,
            owns_range: false,
            backward: false,
            wrapper,
        }
    }
}

fn node_exists(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc.contains(node)
}

fn state_doc_root(rt: &JsRuntime, idx: usize) -> Option<NodeId> {
    rt.selections.get(idx)?.doc_root
}

fn state_range(rt: &JsRuntime, idx: usize) -> Option<RangeState> {
    let st = rt.selections.get(idx)?;
    let r = st.range_idx.and_then(|ri| rt.ranges.get(ri))?;
    if !node_exists(rt, r.start_container) || !node_exists(rt, r.end_container) {
        return None;
    }
    Some(r.clone())
}

fn anchor_focus(rt: &JsRuntime, idx: usize) -> Option<((NodeId, usize), (NodeId, usize))> {
    let st = rt.selections.get(idx)?;
    let r = state_range(rt, idx)?;
    if st.backward {
        Some(((r.end_container, r.end_offset), (r.start_container, r.start_offset)))
    } else {
        Some(((r.start_container, r.start_offset), (r.end_container, r.end_offset)))
    }
}

fn node_bounds(rt: &JsRuntime, node: NodeId) -> ((NodeId, usize), (NodeId, usize)) {
    ((node, 0), (node, node_length(&rt.doc, node)))
}

/// Boundary points of the selection in (anchor, focus) order.
fn selection_points(rt: &JsRuntime, idx: usize) -> Option<((NodeId, usize), (NodeId, usize))> {
    anchor_focus(rt, idx)
}

fn selection_index(rt: &JsRuntime, this: &JsVal) -> Option<usize> {
    let JsVal::Object(oid) = this else {
        return None;
    };
    let ObjectKind::Selection(idx) = rt.heap.get(oid.0)?.kind else {
        return None;
    };
    let st = rt.selections.get(idx)?;
    // Verify the receiver wrapper still owns this slot. A surviving wrapper
    // from a discarded document must not resolve to a slot that was later
    // reused for another document; a detached tombstone (`doc_root: None`)
    // keeps the wrapper bound and behaves as an empty selection.
    (st.wrapper == Some(*oid)).then_some(idx)
}

fn require_selection(rt: &mut JsRuntime, this: &JsVal) -> Result<usize, JsVal> {
    selection_index(rt, this).ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))
}

fn selection_obj(rt: &JsRuntime, idx: usize) -> Option<ObjId> {
    let oid = rt.selections.get(idx)?.wrapper?;
    let obj = rt.heap.get(oid.0)?;
    (obj.alive && matches!(obj.kind, ObjectKind::Selection(i) if i == idx)).then_some(oid)
}

fn ensure_slot(rt: &mut JsRuntime, doc_root: NodeId) -> usize {
    if let Some(idx) = rt
        .selections
        .iter()
        .position(|s| s.doc_root == Some(doc_root))
    {
        return idx;
    }
    // Never reuse a slot that still carries a live (detached) wrapper: the
    // old `ObjectKind::Selection(idx)` must remain bound to its tombstone
    // until GC collects the wrapper and sweep clears it. If a host reset the
    // slot while its wrapper was still alive, detach that wrapper first.
    if let Some(idx) = rt
        .selections
        .iter()
        .position(|s| s.doc_root.is_none() && s.wrapper.is_none())
    {
        rt.selections[idx] = SelectionState::empty(Some(doc_root));
        return idx;
    }
    let idx = rt.selections.len();
    rt.selections.push(SelectionState::empty(Some(doc_root)));
    idx
}

/// Returns the live Selection object associated with `doc_root`.
pub(crate) fn get_selection(rt: &mut JsRuntime, doc_root: NodeId) -> JsVal {
    let idx = ensure_slot(rt, doc_root);
    if let Some(oid) = selection_obj(rt, idx)
        && rt.heap.get(oid.0).is_some_and(|o| o.alive)
    {
        return JsVal::Object(oid);
    }
    let target_realm = rt
        .realms
        .realm_for_doc(doc_root)
        .unwrap_or(rt.realms.current);
    let oid = rt.with_realm(target_realm, |rt| {
        let proto = rt
            .dom_interfaces
            .get("Selection")
            .copied()
            .unwrap_or(rt.object_proto);
        rt.alloc_obj(Some(proto), ObjectKind::Selection(idx))
    });
    rt.selections[idx].wrapper = Some(oid);
    if let JsVal::Object(doc_obj) = wrap_dom_node(rt, doc_root) {
        rt.set_hidden(doc_obj, "@@selection", JsVal::Object(oid));
    }
    JsVal::Object(oid)
}

fn window_doc_root(rt: &JsRuntime, this: &JsVal) -> NodeId {
    if let JsVal::Object(oid) = this
        && let Some(realm) = rt.realms.realm_for_global(*oid)
        && let Some(meta) = rt.realms.meta(realm)
    {
        return meta.document_root;
    }
    rt.current_doc_root()
}

pub(crate) fn window_get_selection(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let doc_root = window_doc_root(rt, &this);
    Ok(get_selection(rt, doc_root))
}

pub(crate) fn document_get_selection(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(doc_root) = unwrap_dom_node(rt, &this)
        .filter(|&id| matches!(rt.doc.nodes.get(id.0).map(|n| &n.kind), Some(NodeKind::Document)))
    else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    Ok(get_selection(rt, doc_root))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Snapshot {
    range: Option<(NodeId, usize, NodeId, usize, bool)>,
}

fn snapshot(rt: &JsRuntime, idx: usize) -> Snapshot {
    let st = match rt.selections.get(idx) {
        Some(st) => st,
        None => return Snapshot { range: None },
    };
    let range = st.range_idx.and_then(|ri| rt.ranges.get(ri)).map(|r| {
        (
            r.start_container,
            r.start_offset,
            r.end_container,
            r.end_offset,
            st.backward,
        )
    });
    Snapshot { range }
}

fn queue_if_changed(rt: &mut JsRuntime, idx: usize, before: Snapshot) {
    if snapshot(rt, idx) != before {
        if let Some(doc_root) = state_doc_root(rt, idx) {
            rt.queue_selectionchange(doc_root);
        }
    }
}

fn clear_range_hidden(rt: &mut JsRuntime, idx: usize) {
    if let Some(oid) = selection_obj(rt, idx) {
        rt.heap[oid.0].props.remove("@@range");
    }
}

fn set_range(
    rt: &mut JsRuntime,
    idx: usize,
    start_container: NodeId,
    start_offset: usize,
    end_container: NodeId,
    end_offset: usize,
    backward: bool,
) {
    let before = snapshot(rt, idx);
    let old = rt.selections[idx].range_idx;
    let owns = rt.selections[idx].owns_range;
    let exposed = old.is_some_and(|ri| range_slot_exposed(rt, ri));
    let reusable = old.filter(|&ri| owns && !exposed && ri < rt.ranges.len());
    let new_idx = match reusable {
        Some(ri) => {
            rt.ranges[ri] = RangeState::new(
                start_container,
                start_offset,
                end_container,
                end_offset,
            );
            ri
        }
        None => alloc_range(
            rt,
            RangeState::new(start_container, start_offset, end_container, end_offset),
        ),
    };
    if old != Some(new_idx) {
        clear_range_hidden(rt, idx);
        if let Some(old_idx) = old
            && owns
            && !exposed
            && old_idx != new_idx
            && !rt.selections.iter().any(|s| s.range_idx == Some(old_idx))
        {
            release_range(rt, old_idx);
        }
    }
    rt.selections[idx].range_idx = Some(new_idx);
    rt.selections[idx].owns_range = true;
    rt.selections[idx].backward = backward;
    queue_if_changed(rt, idx, before);
}

fn clear_range(rt: &mut JsRuntime, idx: usize) {
    let before = snapshot(rt, idx);
    let old = rt.selections[idx].range_idx;
    let owns = rt.selections[idx].owns_range;
    let exposed = old.is_some_and(|ri| range_slot_exposed(rt, ri));
    clear_range_hidden(rt, idx);
    rt.selections[idx].range_idx = None;
    rt.selections[idx].owns_range = false;
    rt.selections[idx].backward = false;
    if let Some(old_idx) = old
        && owns
        && !exposed
        && !rt.selections.iter().any(|s| s.range_idx == Some(old_idx))
    {
        release_range(rt, old_idx);
    }
    queue_if_changed(rt, idx, before);
}

/// Validates a document tree root check shared by selection operations.
fn in_document_tree(rt: &JsRuntime, doc_root: NodeId, node: NodeId) -> bool {
    node_exists(rt, node) && rt.doc.tree_root(node) == doc_root
}

fn in_shadow_including_document(rt: &JsRuntime, doc_root: NodeId, node: NodeId) -> bool {
    node_exists(rt, node) && rt.doc.composed_root(node) == doc_root
}

fn anchor_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    Ok(anchor_focus(rt, idx)
        .map(|(anchor, _)| wrap_dom_node(rt, anchor.0))
        .unwrap_or(JsVal::Null))
}

fn anchor_offset_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    Ok(JsVal::Number(
        anchor_focus(rt, idx).map(|(anchor, _)| anchor.1 as f64).unwrap_or(0.0),
    ))
}

fn focus_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    Ok(anchor_focus(rt, idx)
        .map(|(_, focus)| wrap_dom_node(rt, focus.0))
        .unwrap_or(JsVal::Null))
}

fn focus_offset_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    Ok(JsVal::Number(
        anchor_focus(rt, idx).map(|(_, focus)| focus.1 as f64).unwrap_or(0.0),
    ))
}

fn is_collapsed_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let collapsed = state_range(rt, idx)
        .map(|r| r.start_container == r.end_container && r.start_offset == r.end_offset)
        .unwrap_or(true);
    Ok(JsVal::Bool(collapsed))
}

fn range_count_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    Ok(JsVal::Number(if state_range(rt, idx).is_some() { 1.0 } else { 0.0 }))
}

fn type_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let ty = match state_range(rt, idx) {
        None => "None",
        Some(r) if r.start_container == r.end_container && r.start_offset == r.end_offset => {
            "Caret"
        }
        Some(_) => "Range",
    };
    Ok(JsVal::str(ty))
}

fn to_string_method(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let text = state_range(rt, idx)
        .map(|r| range_to_string(&rt.doc, &r))
        .unwrap_or_default();
    Ok(JsVal::str(text))
}

fn remove_all_ranges(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    clear_range(rt, idx);
    Ok(JsVal::Undefined)
}

fn add_range(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(JsVal::Object(range_oid)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected Range"));
    };
    let range_oid = *range_oid;
    let Some(&ObjectKind::DomRange(range_idx)) =
        rt.heap.get(range_oid.0).map(|o| &o.kind)
    else {
        return Err(rt.throw_str("TypeError: expected Range"));
    };
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Ok(JsVal::Undefined);
    };
    if state_range(rt, idx).is_some() {
        return Ok(JsVal::Undefined);
    }
    let Some(range) = rt.ranges.get(range_idx).cloned() else {
        return Ok(JsVal::Undefined);
    };
    if !in_document_tree(rt, doc_root, range.start_container)
        || !in_document_tree(rt, doc_root, range.end_container)
    {
        return Ok(JsVal::Undefined);
    }
    let before = snapshot(rt, idx);
    let old = rt.selections[idx].range_idx;
    let owns = rt.selections[idx].owns_range;
    let exposed = old.is_some_and(|ri| range_slot_exposed(rt, ri));
    rt.selections[idx].range_idx = Some(range_idx);
    rt.selections[idx].owns_range = false;
    rt.selections[idx].backward = false;
    if let Some(old_idx) = old
        && owns
        && !exposed
        && old_idx != range_idx
        && !rt.selections.iter().any(|s| s.range_idx == Some(old_idx))
    {
        release_range(rt, old_idx);
    }
    if let JsVal::Object(sel_oid) = this {
        rt.set_hidden(sel_oid, "@@range", JsVal::Object(range_oid));
    }
    queue_if_changed(rt, idx, before);
    Ok(JsVal::Undefined)
}

fn remove_range(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(JsVal::Object(range_oid)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected Range"));
    };
    let Some(&ObjectKind::DomRange(range_idx)) =
        rt.heap.get(range_oid.0).map(|o| &o.kind)
    else {
        return Err(rt.throw_str("TypeError: expected Range"));
    };
    if rt.selections[idx].range_idx == Some(range_idx) {
        clear_range(rt, idx);
        Ok(JsVal::Undefined)
    } else {
        Err(throw_dom_exception(rt, 8, "NotFoundError"))
    }
}

fn collapse_method(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(node_arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required"));
    };
    let node = match node_arg {
        JsVal::Null | JsVal::Undefined => {
            clear_range(rt, idx);
            return Ok(JsVal::Undefined);
        }
        v => unwrap_dom_node(rt, v)
            .ok_or_else(|| rt.throw_str("TypeError: expected Node"))?,
    };
    if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype(_)) {
        return Err(throw_dom_exception(rt, 24, "InvalidNodeTypeError"));
    }
    let offset = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
    if offset > node_length(&rt.doc, node) {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Ok(JsVal::Undefined);
    };
    if !in_shadow_including_document(rt, doc_root, node) {
        return Ok(JsVal::Undefined);
    }
    set_range(rt, idx, node, offset, node, offset, false);
    Ok(JsVal::Undefined)
}

fn collapse_to_start(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(r) = state_range(rt, idx) else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    };
    set_range(rt, idx, r.start_container, r.start_offset, r.start_container, r.start_offset, false);
    Ok(JsVal::Undefined)
}

fn collapse_to_end(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(r) = state_range(rt, idx) else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    };
    set_range(rt, idx, r.end_container, r.end_offset, r.end_container, r.end_offset, false);
    Ok(JsVal::Undefined)
}

fn select_all_children(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(rt.throw_str("TypeError: expected Node"));
    };
    if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype(_)) {
        return Err(throw_dom_exception(rt, 24, "InvalidNodeTypeError"));
    }
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Ok(JsVal::Undefined);
    };
    if !in_document_tree(rt, doc_root, node) {
        return Ok(JsVal::Undefined);
    }
    // Selection API: the range ends at the number of children of `node`
    // (`0` for Text/Comment; not the CharacterData length).
    let child_count = rt.doc.children(node).len();
    set_range(rt, idx, node, 0, node, child_count, false);
    Ok(JsVal::Undefined)
}

fn contains_node(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(rt.throw_str("TypeError: expected Node"));
    };
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Ok(JsVal::Bool(false));
    };
    let Some(r) = state_range(rt, idx) else {
        return Ok(JsVal::Bool(false));
    };
    if !in_document_tree(rt, doc_root, node) {
        return Ok(JsVal::Bool(false));
    }
    let partial = args.get(1).is_some_and(JsVal::to_bool);
    let (first, last) = node_bounds(rt, node);
    let start = (r.start_container, r.start_offset);
    let end = (r.end_container, r.end_offset);
    let Some(start_first) = compare_points(&rt.doc, start.0, start.1, first.0, first.1) else {
        return Ok(JsVal::Bool(false));
    };
    let Some(end_last) = compare_points(&rt.doc, end.0, end.1, last.0, last.1) else {
        return Ok(JsVal::Bool(false));
    };
    if partial {
        let Some(start_last) = compare_points(&rt.doc, start.0, start.1, last.0, last.1) else {
            return Ok(JsVal::Bool(false));
        };
        let Some(end_first) = compare_points(&rt.doc, end.0, end.1, first.0, first.1) else {
            return Ok(JsVal::Bool(false));
        };
        Ok(JsVal::Bool(start_last <= 0 && end_first >= 0))
    } else {
        Ok(JsVal::Bool(start_first <= 0 && end_last >= 0))
    }
}

fn extend_method(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(rt.throw_str("TypeError: expected Node"));
    };
    let offset = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
    if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype(_)) {
        return Err(throw_dom_exception(rt, 24, "InvalidNodeTypeError"));
    }
    if offset > node_length(&rt.doc, node) {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    };
    if !in_shadow_including_document(rt, doc_root, node) {
        return Ok(JsVal::Undefined);
    }
    let Some(((anchor_node, anchor_offset), _)) = selection_points(rt, idx) else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    };
    let Some(r) = state_range(rt, idx) else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    };
    if rt.doc.tree_root(node) != rt.doc.tree_root(r.start_container) {
        set_range(rt, idx, node, offset, node, offset, false);
        return Ok(JsVal::Undefined);
    }
    let cmp = compare_points(&rt.doc, anchor_node, anchor_offset, node, offset).unwrap_or(0);
    if cmp <= 0 {
        set_range(rt, idx, anchor_node, anchor_offset, node, offset, false);
    } else {
        set_range(rt, idx, node, offset, anchor_node, anchor_offset, true);
    }
    Ok(JsVal::Undefined)
}

fn set_base_and_extent(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    if args.len() < 4 {
        return Err(rt.throw_str("TypeError: 4 arguments required"));
    }
    let Some(anchor_node) = unwrap_dom_node(rt, &args[0]) else {
        return Err(rt.throw_str("TypeError: anchorNode must be a Node"));
    };
    let Some(focus_node) = unwrap_dom_node(rt, &args[2]) else {
        return Err(rt.throw_str("TypeError: focusNode must be a Node"));
    };
    let anchor_offset = args[1].to_u32() as usize;
    let focus_offset = args[3].to_u32() as usize;
    if anchor_offset > node_length(&rt.doc, anchor_node)
        || focus_offset > node_length(&rt.doc, focus_node)
    {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Ok(JsVal::Undefined);
    };
    if !in_shadow_including_document(rt, doc_root, anchor_node)
        || !in_shadow_including_document(rt, doc_root, focus_node)
    {
        return Ok(JsVal::Undefined);
    }
    match compare_points(&rt.doc, anchor_node, anchor_offset, focus_node, focus_offset) {
        Some(cmp) if cmp < 0 => {
            set_range(rt, idx, anchor_node, anchor_offset, focus_node, focus_offset, false);
        }
        Some(cmp) if cmp > 0 => {
            set_range(rt, idx, focus_node, focus_offset, anchor_node, anchor_offset, true);
        }
        Some(_) => {
            set_range(rt, idx, anchor_node, anchor_offset, focus_node, focus_offset, false);
        }
        None => {
            // Shadow-including points in different trees have no linear order;
            // keep the selection valid by collapsing at the anchor.
            set_range(rt, idx, anchor_node, anchor_offset, anchor_node, anchor_offset, false);
        }
    }
    Ok(JsVal::Undefined)
}

fn get_range_at(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let idx = require_selection(rt, &this)?;
    let Some(index) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required"));
    };
    if index.to_u32() != 0 {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    if state_range(rt, idx).is_none() {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let Some(doc_root) = state_doc_root(rt, idx) else {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    };
    let Some(((anchor_node, _), (focus_node, _))) = selection_points(rt, idx) else {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    };
    if !in_document_tree(rt, doc_root, anchor_node)
        || !in_document_tree(rt, doc_root, focus_node)
    {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let Some(range_idx) = rt.selections[idx].range_idx else {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    };
    let sel_oid = match this {
        JsVal::Object(oid) => oid,
        _ => unreachable!(),
    };
    if let Some(JsVal::Object(cached)) = rt.get_hidden(sel_oid, "@@range")
        && rt.heap.get(cached.0).is_some_and(|o| o.alive)
        && matches!(
            rt.heap.get(cached.0).map(|o| &o.kind),
            Some(ObjectKind::DomRange(ri)) if *ri == range_idx
        )
    {
        return Ok(JsVal::Object(cached));
    }
    let realm = rt.heap[sel_oid.0].realm;
    let value = rt.with_realm(realm, |rt| wrap_range_index(rt, range_idx));
    rt.set_hidden(sel_oid, "@@range", value.clone());
    Ok(value)
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let Some(proto) = rt.dom_interfaces.get("Selection").copied() else {
        return;
    };
    macro_rules! accessor {
        ($key:literal, $name:literal, $f:ident) => {{
            let getter = rt.alloc_native_fn($name, $f);
            rt.heap[getter.0].constructible = false;
            rt.heap[proto.0].accessor($key, getter, true, true);
        }};
    }
    accessor!("anchorNode", "get anchorNode", anchor_getter);
    accessor!("anchorOffset", "get anchorOffset", anchor_offset_getter);
    accessor!("focusNode", "get focusNode", focus_getter);
    accessor!("focusOffset", "get focusOffset", focus_offset_getter);
    accessor!("isCollapsed", "get isCollapsed", is_collapsed_getter);
    accessor!("rangeCount", "get rangeCount", range_count_getter);
    accessor!("type", "get type", type_getter);

    rt.set_native_method(proto, "toString", to_string_method);
    rt.set_native_method(proto, "removeAllRanges", remove_all_ranges);
    rt.set_native_method(proto, "empty", remove_all_ranges);
    rt.set_native_method(proto, "addRange", add_range);
    rt.set_native_method(proto, "removeRange", remove_range);
    rt.set_native_method(proto, "collapse", collapse_method);
    rt.set_native_method(proto, "setPosition", collapse_method);
    rt.set_native_method(proto, "collapseToStart", collapse_to_start);
    rt.set_native_method(proto, "collapseToEnd", collapse_to_end);
    rt.set_native_method(proto, "selectAllChildren", select_all_children);
    rt.set_native_method(proto, "containsNode", contains_node);
    rt.set_native_method(proto, "extend", extend_method);
    rt.set_native_method(proto, "setBaseAndExtent", set_base_and_extent);
    rt.set_native_method(proto, "getRangeAt", get_range_at);
}

/// Returns the live selection state of `doc_root` without allocating a JS wrapper.
pub(crate) fn doc_selection_state(rt: &JsRuntime, doc_root: NodeId) -> Option<(RangeState, bool)> {
    let idx = rt
        .selections
        .iter()
        .position(|s| s.doc_root == Some(doc_root))?;
    Some((state_range(rt, idx)?, rt.selections[idx].backward))
}

/// Returns `(anchor, focus)` points of `doc_root`'s selection in selection order.
pub(crate) fn doc_selection_anchor_focus(
    rt: &JsRuntime,
    doc_root: NodeId,
) -> Option<((NodeId, usize), (NodeId, usize))> {
    let idx = rt
        .selections
        .iter()
        .position(|s| s.doc_root == Some(doc_root))?;
    anchor_focus(rt, idx)
}

fn ensure_doc_selection_slot(rt: &mut JsRuntime, doc_root: NodeId) -> usize {
    let _ = get_selection(rt, doc_root);
    ensure_slot(rt, doc_root)
}

fn clamp_endpoint(rt: &JsRuntime, node: NodeId, offset: usize) -> Option<(NodeId, usize)> {
    if !rt.doc.contains(node) {
        return None;
    }
    Some((node, offset.min(node_length(&rt.doc, node))))
}

/// Collapses `doc_root`'s selection to `(node, offset)`, creating the Selection slot if needed.
pub(crate) fn set_doc_selection_collapsed(
    rt: &mut JsRuntime,
    doc_root: NodeId,
    node: NodeId,
    offset: usize,
) {
    let Some((node, offset)) = clamp_endpoint(rt, node, offset) else {
        return;
    };
    let idx = ensure_doc_selection_slot(rt, doc_root);
    set_range(rt, idx, node, offset, node, offset, false);
}

/// Sets `doc_root`'s selection from anchor to focus, preserving direction.
pub(crate) fn set_doc_selection_directed(
    rt: &mut JsRuntime,
    doc_root: NodeId,
    anchor: (NodeId, usize),
    focus: (NodeId, usize),
) {
    let Some((anchor, focus)) = clamp_endpoint(rt, anchor.0, anchor.1)
        .zip(clamp_endpoint(rt, focus.0, focus.1))
    else {
        return;
    };
    let idx = ensure_doc_selection_slot(rt, doc_root);
    match compare_points(&rt.doc, anchor.0, anchor.1, focus.0, focus.1) {
        Some(cmp) if cmp <= 0 => {
            set_range(rt, idx, anchor.0, anchor.1, focus.0, focus.1, false);
        }
        Some(_) => {
            set_range(rt, idx, focus.0, focus.1, anchor.0, anchor.1, true);
        }
        None => {
            set_range(rt, idx, anchor.0, anchor.1, anchor.0, anchor.1, false);
        }
    }
}

/// Called by the live-range hooks when a range's boundary points changed.
pub(crate) fn notify_range_changed(rt: &mut JsRuntime, range_idx: usize) {
    let mut docs = Vec::new();
    for st in &rt.selections {
        if st.range_idx == Some(range_idx)
            && let Some(doc_root) = st.doc_root
            && !docs.contains(&doc_root)
        {
            docs.push(doc_root);
        }
    }
    for doc_root in docs {
        rt.queue_selectionchange(doc_root);
    }
}

/// Fires one queued `selectionchange` event (one document per task) from the
/// host task loop. The document is removed from the queue right before its
/// event is dispatched — clearing the per-document "scheduled" flag — so a
/// listener that changes that same selection queues a *later* task instead of
/// recursing, while changes in a document still waiting in the tail coalesce
/// into its already-queued event rather than producing a second one.
pub(crate) fn dispatch_task(rt: &mut JsRuntime) -> bool {
    if rt.pending_selectionchange.is_empty()
        || rt.call_depth != 0
        || crate::interrupt::requested()
    {
        return false;
    }
    let mut doc_root = None;
    while !rt.pending_selectionchange.is_empty() {
        let candidate = rt.pending_selectionchange.remove(0);
        if rt
            .doc
            .nodes
            .get(candidate.0)
            .is_some_and(|n| matches!(n.kind, NodeKind::Document))
        {
            doc_root = Some(candidate);
            break;
        }
    }
    let Some(doc_root) = doc_root else {
        return false;
    };
    dispatch_dom_event(
        rt,
        Some(doc_root),
        DomEventInit {
            event_type: String::from("selectionchange"),
            bubbles: false,
            cancelable: false,
            synthetic: false,
            ..Default::default()
        },
    );
    true
}

/// Returns `true` while `doc_root` can still own a live document selection:
/// the main document, an active in-heap child realm, a mirrored child
/// document, an embedded frame document, or a document reachable from marked
/// JS wrappers (`reachable` contains nodes pinned by the mark phase).
///
/// `Document` roots are separate arena roots (`tree_root(doc_root) ==
/// doc_root` is true for detached documents too), so `rt.doc.contains` alone
/// would keep a detached root alive until it is reclaimed. This predicate is
/// used both by `sweep` before its empty-`ranges` early return and by
/// `collect_live_dom_nodes` so a `SelectionState { doc_root: Some(doc),
/// range_idx: None }` created by `window.getSelection()` cannot pin `doc`.
pub(crate) fn doc_root_is_live(
    rt: &JsRuntime,
    doc_root: NodeId,
    reachable: &std::collections::HashSet<NodeId>,
) -> bool {
    if !rt.doc.contains(doc_root) {
        return false;
    }
    doc_root == rt.doc.root()
        || rt.realms.is_connected_doc(doc_root)
        || rt.frames.has_mirror(doc_root)
        || rt.iframe_docs.values().any(|&doc| doc == doc_root)
        || reachable.contains(&doc_root)
}

/// Drops selection state owned by a document whose realm or mirrored frame is
/// torn down. Without this the `SelectionState.doc_root` (and an owned range
/// slot) keep pinning the detached document root in `collect_live_dom_nodes`
/// and leak the range slot.
pub(crate) fn discard_document(rt: &mut JsRuntime, doc_root: NodeId) {
    rt.pending_selectionchange.retain(|doc| *doc != doc_root);
    let mut released = Vec::new();
    for idx in 0..rt.selections.len() {
        if rt.selections[idx].doc_root != Some(doc_root) {
            continue;
        }
        let owns = rt.selections[idx].owns_range;
        if let Some(ri) = rt.selections[idx].range_idx
            && owns
        {
            released.push(ri);
        }
        clear_range_hidden(rt, idx);
        // Keep the wrapper id as a tombstone while the JS object is alive so
        // `ensure_slot` cannot reuse this index for another document and a
        // held old `Selection` cannot observe the new document's selection.
        let wrapper = rt.selections[idx]
            .wrapper
            .filter(|oid| rt.heap.get(oid.0).is_some_and(|o| o.alive));
        rt.selections[idx] = SelectionState::detached(wrapper);
    }
    for ri in released {
        if !rt.selections.iter().any(|s| s.range_idx == Some(ri)) {
            release_range(rt, ri);
        }
    }
}

/// Snapshot of the live selection range for `doc_root`, if it has one.
pub(crate) fn document_range(rt: &JsRuntime, doc_root: NodeId) -> Option<RangeState> {
    let idx = rt
        .selections
        .iter()
        .position(|s| s.doc_root == Some(doc_root))?;
    state_range(rt, idx)
}

/// Index of the live `RangeState` backing the selection for `doc_root`.
pub(crate) fn document_range_index(rt: &JsRuntime, doc_root: NodeId) -> Option<usize> {
    let idx = rt
        .selections
        .iter()
        .position(|s| s.doc_root == Some(doc_root))?;
    let range_idx = rt.selections.get(idx)?.range_idx?;
    let r = rt.ranges.get(range_idx)?;
    (node_exists(rt, r.start_container) && node_exists(rt, r.end_container))
        .then_some(range_idx)
}

/// Sets the document selection range (creating its slot when needed) and
/// returns the range index that now backs it.
pub(crate) fn set_document_range(
    rt: &mut JsRuntime,
    doc_root: NodeId,
    start_container: NodeId,
    start_offset: usize,
    end_container: NodeId,
    end_offset: usize,
    backward: bool,
) -> Option<usize> {
    let idx = ensure_slot(rt, doc_root);
    set_range(
        rt,
        idx,
        start_container,
        start_offset,
        end_container,
        end_offset,
        backward,
    );
    rt.selections[idx].range_idx
}

/// Drops selection state whose live JS object did not survive GC, clears
/// live ranges/selections that reference arena slots reclaimed by GC, and
/// releases range slots no live `Range` wrapper or selection references so
/// they can be reused.
///
/// The sweep is O(live ranges), not O(heap): live `Range` wrappers are tracked
/// per slot in `JsRuntime::range_wrappers` (object ids collected from the
/// mark phase's `marked` bitset), so no heap walk is needed to remap them.
pub(crate) fn sweep(
    rt: &mut JsRuntime,
    marked: &[bool],
    reachable: &std::collections::HashSet<NodeId>,
) {
    // A selection state can exist without a range slot (`window.getSelection()`
    // with no range). Clean unreachable document roots before the empty-range
    // early return so `doc_root` cannot stay in `selections` and be re-pinned
    // by `collect_live_dom_nodes` forever.
    let mut dead_docs = Vec::new();
    for st in &rt.selections {
        if let Some(doc_root) = st.doc_root
            && !doc_root_is_live(rt, doc_root, reachable)
            && !dead_docs.contains(&doc_root)
        {
            dead_docs.push(doc_root);
        }
    }
    for doc_root in dead_docs {
        discard_document(rt, doc_root);
    }
    let dead_pending: Vec<NodeId> = rt
        .pending_selectionchange
        .iter()
        .copied()
        .filter(|&doc_root| !doc_root_is_live(rt, doc_root, reachable))
        .collect();
    if !dead_pending.is_empty() {
        rt.pending_selectionchange
            .retain(|doc_root| !dead_pending.contains(doc_root));
    }
    for st in &mut rt.selections {
        let wrapper_alive = st
            .wrapper
            .is_some_and(|id| marked.get(id.0).copied().unwrap_or(false));
        if st.wrapper.is_some() && !wrapper_alive {
            *st = SelectionState::empty(None);
        } else if let Some(doc_root) = st.doc_root
            && !rt.doc.contains(doc_root)
        {
            let wrapper = if wrapper_alive { st.wrapper } else { None };
            *st = SelectionState::detached(wrapper);
        }
    }
    if rt.ranges.is_empty() {
        for st in &mut rt.selections {
            st.range_idx = None;
            st.owns_range = false;
            st.backward = false;
        }
        rt.free_ranges.clear();
        rt.range_wrappers.clear();
        return;
    }
    // NodeArena frees detached slots with a generation bump. A range or a
    // selection still holding such a stale NodeId must be reset before its
    // slot can be reused; NodeId equality already prevents accidental matches,
    // but storing dead handles would keep stale references in runtime tables.
    let stale: Vec<bool> = rt
        .ranges
        .iter()
        .map(|r| {
            r.released
                || !rt.doc.contains(r.start_container)
                || !rt.doc.contains(r.end_container)
        })
        .collect();
    let mut detached_selections = Vec::new();
    for (idx, st) in rt.selections.iter_mut().enumerate() {
        if st
            .range_idx
            .is_some_and(|ri| stale.get(ri).copied().unwrap_or(true))
        {
            st.range_idx = None;
            st.owns_range = false;
            st.backward = false;
            detached_selections.push(idx);
        }
    }
    for idx in detached_selections {
        if let Some(oid) = rt.selections.get(idx).and_then(|st| st.wrapper)
            && rt.heap.get(oid.0).is_some_and(|o| o.alive)
        {
            rt.heap[oid.0].props.remove("@@range");
        }
    }
    // Only live JS Range wrappers and surviving selections own range slots;
    // slots of collected wrappers (including selection ranges replaced after
    // `getRangeAt` exposed them) are dropped and the remaining slots are
    // compacted so later mutations only walk live ranges.
    let mut owned = vec![false; rt.ranges.len()];
    let wrappers = std::mem::take(&mut rt.range_wrappers);
    let mut live_wrappers: FxHashMap<usize, Vec<ObjId>> = fx_hash_map();
    let mut wrapper_objects: Vec<(ObjId, usize)> = Vec::new();
    for (old_idx, ids) in wrappers {
        if old_idx >= rt.ranges.len() {
            continue;
        }
        let kept: Vec<ObjId> = ids
            .into_iter()
            .filter(|oid| marked.get(oid.0).copied().unwrap_or(false))
            .collect();
        if kept.is_empty() {
            continue;
        }
        owned[old_idx] = true;
        for &oid in &kept {
            wrapper_objects.push((oid, old_idx));
        }
        live_wrappers.insert(old_idx, kept);
    }
    for st in &rt.selections {
        if let Some(ri) = st.range_idx
            && let Some(flag) = owned.get_mut(ri)
        {
            *flag = true;
        }
    }
    let mut remap: Vec<Option<usize>> = vec![None; rt.ranges.len()];
    let mut compacted = Vec::with_capacity(rt.ranges.len());
    for (old_idx, is_owned) in owned.into_iter().enumerate() {
        if !is_owned {
            continue;
        }
        remap[old_idx] = Some(compacted.len());
        if stale[old_idx] {
            compacted.push(RangeState::new(
                NodeId::ROOT,
                0,
                NodeId::ROOT,
                0,
            ));
        } else {
            let mut state = rt.ranges[old_idx].clone();
            state.released = false;
            compacted.push(state);
        }
    }
    rt.ranges = compacted;
    rt.free_ranges.clear();
    rt.range_wrappers.clear();
    for (old_idx, ids) in live_wrappers {
        if let Some(Some(new_idx)) = remap.get(old_idx).copied() {
            rt.range_wrappers.insert(new_idx, ids);
        }
    }
    for st in &mut rt.selections {
        if let Some(ri) = st.range_idx {
            st.range_idx = remap.get(ri).copied().flatten();
            if st.range_idx.is_none() {
                st.owns_range = false;
                st.backward = false;
            }
        }
    }
    // Rewrite indices stored in live `Range` wrappers to the compacted slots.
    // Unmarked wrappers are recycled in the same GC pass and were dropped above.
    for (oid, old_idx) in wrapper_objects {
        if let Some(Some(new_idx)) = remap.get(old_idx).copied()
            && let ObjectKind::DomRange(idx) = &mut rt.heap[oid.0].kind
        {
            *idx = new_idx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    #[test]
    fn iframe_teardown_discards_host_created_selection_state() {
        let mut rt = JsRuntime::new(
            parse_html("<!doctype html><html><body><iframe id='f'></iframe></body></html>"),
            Url::parse("https://example.test/app/").unwrap(),
            HttpClient::new(),
        );
        rt.connect_initial_blank_iframes();
        let frame = rt.doc.get_element_by_id("f").unwrap();
        let doc_root = *rt.iframe_docs.get(&frame).unwrap();
        let body = rt
            .doc
            .descendant_ids(doc_root)
            .find(|&n| {
                rt.doc
                    .as_element(n)
                    .is_some_and(|e| e.tag_name == "body")
            })
            .expect("blank iframe body");
        let text = rt.doc.create_text("hello");
        rt.doc.append_child(body, text);
        // Host-created selection: state exists without any JS `Selection`
        // wrapper object, so wrapper-based cleanup cannot notice it died.
        let range_idx =
            set_document_range(&mut rt, doc_root, text, 1, text, 4, false).expect("range");
        assert!(rt
            .selections
            .iter()
            .any(|s| s.doc_root == Some(doc_root) && s.wrapper.is_none()));
        assert!(rt.pending_selectionchange.contains(&doc_root));
        assert!(!rt.ranges[range_idx].released);

        crate::dom_traversal_range::notify_dom_pre_remove(&mut rt, frame);
        rt.doc.detach(frame);
        assert!(
            !rt.selections
                .iter()
                .any(|s| s.doc_root == Some(doc_root)),
            "selection state for the discarded realm must be removed"
        );
        assert!(!rt.pending_selectionchange.contains(&doc_root));
        assert!(rt.ranges.get(range_idx).is_none_or(|r| r.released));

        rt.collect_garbage();
        assert!(
            !rt.doc.contains(doc_root),
            "selection state must not pin the discarded document root"
        );
    }

    #[test]
    fn gc_clears_host_created_selection_for_detached_document_without_range() {
        let mut rt = JsRuntime::new(
            parse_html("<!doctype html><html><body><iframe id='f'></iframe></body></html>"),
            Url::parse("https://example.test/app/").unwrap(),
            HttpClient::new(),
        );
        let frame = rt.doc.get_element_by_id("f").unwrap();
        let url = rt.base_url.clone();
        let child = JsRuntime::new(
            parse_html("<!doctype html><html><body>child</body></html>"),
            url.clone(),
            HttpClient::new(),
        );
        crate::frames::set_document_with_base(
            &mut rt,
            frame,
            Some((&child.doc, &url, &url)),
        );
        let doc_root = *rt.iframe_docs.get(&frame).unwrap();
        // `window.getSelection()` inside the mirror realm without any range
        // creates `SelectionState { doc_root: Some(doc), range_idx: None }`
        // and no range slot. Keep the returned wrapper reachable from the
        // main global to model a live JS `Selection` object across teardown.
        let realm = rt
            .realms
            .realm_for_doc(doc_root)
            .expect("mirror realm for frame document");
        let sel = rt.with_realm(realm, |rt| {
            rt.eval_script_with_url("window.getSelection()", Some("https://example.test/frame"))
                .expect("mirror window.getSelection()")
        });
        assert!(matches!(sel, JsVal::Object(_)));
        let idx = rt
            .selections
            .iter()
            .position(|s| s.doc_root == Some(doc_root))
            .expect("selection slot for mirror document");
        assert!(rt.selections[idx].range_idx.is_none());
        assert!(rt.ranges.is_empty(), "no range slot was allocated");
        assert!(rt.selections[idx].wrapper.is_some());

        // Tear down the mirror frame through `frames::detach`, which removes
        // the mirror realm/maps and calls `discard_document`.
        crate::frames::detach(&mut rt, frame);
        assert!(
            !rt.selections.iter().any(|s| s.doc_root == Some(doc_root)),
            "discard_document clears the selection state on mirror detach"
        );
        // Drop the inactive mirror realm slot without running the GC's
        // `dropped_realm_docs` cleanup path, then recreate the range-less
        // selection state as if a detached document were still referenced by
        // a live `Selection` wrapper. `doc_root` is still in the arena
        // (`contains` is true) but is no longer reachable from any table.
        let mut open_buffers = std::collections::HashMap::new();
        let mut dropped_docs = Vec::new();
        rt.realms.sweep(
            &[],
            &mut rt.doc,
            &mut open_buffers,
            &mut dropped_docs,
        );
        assert!(dropped_docs.contains(&doc_root));
        assert!(rt.realms.realm_for_doc(doc_root).is_none());
        assert!(!rt.frames.has_mirror(doc_root));
        assert!(!rt.iframe_docs.contains_key(&frame));
        // The document wrapper created by the earlier `window.getSelection()`
        // is dead and would be dropped by `dom_wrappers.retain` before
        // `collect_live_dom_nodes`; mirror that state here.
        rt.dom_wrappers.remove(&doc_root);
        let sel = get_selection(&mut rt, doc_root);
        rt.set_global("__orphanSelection", sel);
        rt.dom_wrappers.remove(&doc_root);
        let idx = rt
            .selections
            .iter()
            .position(|s| s.doc_root == Some(doc_root))
            .expect("recreated selection slot");
        assert!(rt.selections[idx].range_idx.is_none());
        assert!(rt.selections[idx].wrapper.is_some());
        assert!(rt.doc.contains(doc_root), "document root is not yet reclaimed");
        assert!(rt.ranges.is_empty(), "empty ranges take the early return");

        let mut reachable = std::collections::HashSet::new();
        rt.collect_live_dom_nodes(&mut reachable);
        assert!(
            !reachable.contains(&doc_root),
            "collect_live_dom_nodes must not pin an unreachable selection doc_root"
        );

        rt.collect_garbage();
        assert!(
            !rt.selections
                .iter()
                .any(|s| s.doc_root == Some(doc_root)),
                "GC must drop selection state with an unreachable detached doc_root"
        );
        assert!(
            !rt.doc.contains(doc_root),
            "detached document root must be reclaimed after selection cleanup"
        );
    }

    #[test]
    fn held_selection_of_removed_iframe_does_not_alias_new_document_selection() {
        let mut rt = JsRuntime::new(
            parse_html(
                "<!doctype html><html><body><div id='main'>main text</div>\
                 <iframe id='f'></iframe></body></html>",
            ),
            Url::parse("https://example.test/app/").unwrap(),
            HttpClient::new(),
        );
        rt.connect_initial_blank_iframes();
        let out = rt
            .eval_script(
                r#"
                (() => {
                    const out = [];
                    const f = document.getElementById('f');
                    const w = f.contentWindow;
                    const d = f.contentDocument;
                    const oldSel = w.getSelection();
                    const oldText = w.eval(
                        "window.__t = document.createTextNode('child');" +
                        "document.body.appendChild(window.__t);" +
                        "window.__t");
                    oldSel.setBaseAndExtent(oldText, 1, oldText, 4);
                    window.__oldSel = oldSel;
                    window.__oldText = oldText;
                    out.push(oldSel.toString(), oldSel.rangeCount,
                        oldSel.anchorNode === oldText, oldSel.focusOffset);
                    f.remove();
                    out.push(window.__oldSel.anchorNode === null,
                        window.__oldSel.focusNode === null,
                        window.__oldSel.anchorOffset,
                        window.__oldSel.focusOffset,
                        window.__oldSel.rangeCount,
                        window.__oldSel.isCollapsed,
                        window.__oldSel.type,
                        window.__oldSel.toString());
                    const mainText = document.getElementById('main').firstChild;
                    const newSel = window.getSelection();
                    newSel.setBaseAndExtent(mainText, 0, mainText, 4);
                    // A detached Selection wrapper is an empty selection and
                    // must not mutate (or observe) the new document's slot.
                    try { window.__oldSel.setBaseAndExtent(mainText, 0, mainText, 2); }
                    catch (e) {}
                    out.push(newSel.anchorNode === mainText,
                        newSel.anchorOffset, newSel.focusOffset, newSel.toString());
                    return out.join('|');
                })();
                "#,
            )
            .unwrap_or_else(|e| panic!("JS error: {e}"));
        let text = rt.val_to_string(&out);
        assert_eq!(
            text,
            "hil|1|true|4|true|true|0|0|0|true|None||true|0|4|main"
        );
    }
}
