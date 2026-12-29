//! W3C DOM Level 2 / WHATWG DOM Traversal (`NodeIterator`, `TreeWalker`) and `Range` implementation.

use crate::value::{JsString, JsVal, ObjId, ObjectKind};
use crate::vm::JsRuntime;
use crate::web_apis::{throw_dom_exception, unwrap_dom_node, wrap_dom_node};
use ferrum_html::{Document, NodeId, NodeKind};
mod geometry;
pub(crate) use geometry::rect_list;

pub const FILTER_ACCEPT: u32 = 1;
pub const FILTER_REJECT: u32 = 2;
pub const FILTER_SKIP: u32 = 3;

#[derive(Debug, Clone)]
pub struct NodeIteratorState {
    pub root: NodeId,
    pub what_to_show: u32,
    pub filter: Option<ObjId>,
    pub reference_node: NodeId,
    pub pointer_before: bool,
}

#[derive(Debug, Clone)]
pub struct TreeWalkerState {
    pub root: NodeId,
    pub what_to_show: u32,
    pub filter: Option<ObjId>,
    pub current_node: NodeId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeState {
    pub start_container: NodeId,
    pub start_offset: usize,
    pub end_container: NodeId,
    pub end_offset: usize,
    /// True when this slot is on `JsRuntime::free_ranges` and holds no live
    /// range. Hot mutation hooks check the flag instead of scanning the
    /// free list.
    pub released: bool,
}

impl RangeState {
    #[inline]
    pub fn new(
        start_container: NodeId,
        start_offset: usize,
        end_container: NodeId,
        end_offset: usize,
    ) -> Self {
        Self {
            start_container,
            start_offset,
            end_container,
            end_offset,
            released: false,
        }
    }

    /// Storage written into a released slot. `released` is authoritative;
    /// the rest only keeps the DOM arena collection from pinning nodes.
    pub(crate) const RELEASED: Self = Self {
        start_container: NodeId::ROOT,
        start_offset: 0,
        end_container: NodeId::ROOT,
        end_offset: 0,
        released: true,
    };
}

/// Reserves a slot in `JsRuntime::ranges`, reusing a released one when any.
/// Stale free-list entries above the trimmed length are skipped in O(1).
pub(crate) fn alloc_range(rt: &mut JsRuntime, state: RangeState) -> usize {
    while let Some(idx) = rt.free_ranges.pop() {
        if idx < rt.ranges.len() && rt.ranges[idx].released {
            rt.ranges[idx] = state;
            return idx;
        }
    }
    let idx = rt.ranges.len();
    rt.ranges.push(state);
    idx
}

/// `true` while any JS `Range` wrapper still references this slot, so its
/// value is observable and must neither change underneath script nor be
/// handed to another range.
pub(crate) fn range_slot_exposed(rt: &JsRuntime, idx: usize) -> bool {
    rt.range_wrappers.get(&idx).is_some_and(|ids| !ids.is_empty())
}

/// Releases an unused range slot so later ranges can reuse it instead of
/// growing `JsRuntime::ranges` without bound.
pub(crate) fn release_range(rt: &mut JsRuntime, idx: usize) {
    if idx >= rt.ranges.len() || rt.ranges[idx].released || range_slot_exposed(rt, idx) {
        return;
    }
    rt.ranges[idx] = RangeState::RELEASED;
    rt.free_ranges.push(idx);
    // Drop trailing released slots so the vector only spans live ranges.
    // Their free-list entries stay as lazy holes that `alloc_range` skips
    // whenever the index is no longer inside `ranges`.
    while rt.ranges.last().is_some_and(|r| r.released) {
        rt.ranges.pop();
    }
}

// ============================================================================
// Tree order & live-mutation helpers
// ============================================================================

fn node_type_bit(doc: &Document, nid: NodeId) -> u32 {
    match &doc.nodes[nid.0].kind {
        NodeKind::Element(_) => 1 << 0, // SHOW_ELEMENT (0x01)
        NodeKind::Text(_) => {
            if doc.is_cdata(nid) {
                1 << 3 // SHOW_CDATA_SECTION (0x08)
            } else {
                1 << 2 // SHOW_TEXT (0x04)
            }
        }
        NodeKind::Comment(_) => {
            if doc.pi_target(nid).is_some() {
                1 << 6 // SHOW_PROCESSING_INSTRUCTION (0x40)
            } else {
                1 << 7 // SHOW_COMMENT (0x80)
            }
        }
        NodeKind::Document => 1 << 8,          // SHOW_DOCUMENT (0x100)
        NodeKind::Doctype(_) => 1 << 9,    // SHOW_DOCUMENT_TYPE (0x200)
        NodeKind::DocumentFragment => 1 << 10, // SHOW_DOCUMENT_FRAGMENT (0x400)
    }
}

pub(crate) fn node_length(doc: &Document, nid: NodeId) -> usize {
    match &doc.nodes[nid.0].kind {
        NodeKind::Text(t) | NodeKind::Comment(t) => JsString::utf16_len_str(t),
        NodeKind::Doctype(_) => 0,
        _ => doc.children(nid).len(),
    }
}

fn child_index_in_parent(doc: &Document, nid: NodeId) -> Option<(NodeId, usize)> {
    let parent = doc.nodes[nid.0].parent?;
    let mut idx = 0usize;
    let mut cur = doc.nodes[parent.0].first_child;
    while let Some(c) = cur {
        if c == nid {
            return Some((parent, idx));
        }
        idx += 1;
        cur = doc.nodes[c.0].next_sibling;
    }
    None
}

fn is_inclusive_ancestor(doc: &Document, anc: NodeId, mut node: NodeId) -> bool {
    loop {
        if node == anc {
            return true;
        }
        match doc.nodes[node.0].parent {
            Some(p) => node = p,
            None => return false,
        }
    }
}

fn last_inclusive_descendant(doc: &Document, mut node: NodeId) -> NodeId {
    while let Some(last) = doc.nodes[node.0].last_child {
        node = last;
    }
    node
}

fn next_node_in_tree_order(doc: &Document, root: NodeId, node: NodeId) -> Option<NodeId> {
    if let Some(fc) = doc.nodes[node.0].first_child {
        return Some(fc);
    }
    let mut cur = node;
    while cur != root {
        if let Some(ns) = doc.nodes[cur.0].next_sibling {
            return Some(ns);
        }
        cur = doc.nodes[cur.0].parent?;
    }
    None
}

fn next_node_following_subtree(doc: &Document, root: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = node;
    while cur != root {
        if let Some(ns) = doc.nodes[cur.0].next_sibling {
            return Some(ns);
        }
        cur = doc.nodes[cur.0].parent?;
    }
    None
}

fn prev_node_in_tree_order(doc: &Document, root: NodeId, node: NodeId) -> Option<NodeId> {
    if node == root {
        return None;
    }
    if let Some(ps) = doc.nodes[node.0].prev_sibling {
        return Some(last_inclusive_descendant(doc, ps));
    }
    doc.nodes[node.0].parent
}

/// Compare two `(container, offset)` boundary points in the same tree.
/// Returns `Some(-1 | 0 | 1)`, or `None` if in different trees.
pub fn compare_points(
    doc: &Document,
    a_node: NodeId,
    a_off: usize,
    b_node: NodeId,
    b_off: usize,
) -> Option<i32> {
    if a_node == b_node {
        return Some(a_off.cmp(&b_off) as i32);
    }
    let a_chain = ancestor_chain_from_root(doc, a_node);
    let b_chain = ancestor_chain_from_root(doc, b_node);
    if a_chain[0] != b_chain[0] {
        return None;
    }
    // Check if `a_node` is ancestor of `b_node`
    if a_chain.len() < b_chain.len() && b_chain[a_chain.len() - 1] == a_node {
        let child_of_a = b_chain[a_chain.len()];
        let child_idx = child_index_in_parent(doc, child_of_a)?.1;
        return Some(if a_off <= child_idx { -1 } else { 1 });
    }
    // Check if `b_node` is ancestor of `a_node`
    if b_chain.len() < a_chain.len() && a_chain[b_chain.len() - 1] == b_node {
        let child_of_b = a_chain[b_chain.len()];
        let child_idx = child_index_in_parent(doc, child_of_b)?.1;
        return Some(if child_idx < b_off { -1 } else { 1 });
    }
    // Diverge at lowest common ancestor
    let mut k = 0usize;
    while k < a_chain.len() && k < b_chain.len() && a_chain[k] == b_chain[k] {
        k += 1;
    }
    let ia = child_index_in_parent(doc, a_chain[k])?.1;
    let ib = child_index_in_parent(doc, b_chain[k])?.1;
    Some(ia.cmp(&ib) as i32)
}

fn ancestor_chain_from_root(doc: &Document, mut nid: NodeId) -> Vec<NodeId> {
    let mut chain = vec![nid];
    while let Some(p) = doc.nodes[nid.0].parent {
        chain.push(p);
        nid = p;
    }
    chain.reverse();
    chain
}

fn common_ancestor(doc: &Document, a: NodeId, b: NodeId) -> NodeId {
    let ca = ancestor_chain_from_root(doc, a);
    let cb = ancestor_chain_from_root(doc, b);
    let mut lca = ca[0];
    for (&x, &y) in ca.iter().zip(cb.iter()) {
        if x == y {
            lca = x;
        } else {
            break;
        }
    }
    lca
}

/// Live DOM pre-remove hook: MUST be called BEFORE detaching `node` from its parent!
pub fn notify_dom_pre_remove(rt: &mut JsRuntime, node: NodeId) {
    crate::realms::detach_subtree(rt, node);
    if rt.ranges.is_empty() && rt.node_iterators.is_empty() {
        return;
    }
    let Some((parent, idx)) = child_index_in_parent(&rt.doc, node) else {
        return;
    };

    // 1. WHATWG DOM §6.1 NodeIterator pre-removing steps
    for it in &mut rt.node_iterators {
        if !is_inclusive_ancestor(&rt.doc, node, it.reference_node) || node == it.root {
            continue;
        }
        if it.pointer_before {
            if let Some(next) = next_node_following_subtree(&rt.doc, it.root, node) {
                it.reference_node = next;
                continue;
            }
            it.pointer_before = false;
        }
        if let Some(ps) = rt.doc.nodes[node.0].prev_sibling {
            it.reference_node = last_inclusive_descendant(&rt.doc, ps);
        } else {
            it.reference_node = parent;
        }
    }

    // 2. WHATWG DOM §5.5 Live Range pre-removing steps
    let mut changed = Vec::new();
    for (range_idx, r) in rt.ranges.iter_mut().enumerate() {
        if r.released {
            continue;
        }
        let mut moved = false;
        if is_inclusive_ancestor(&rt.doc, node, r.start_container) {
            if r.start_container != parent || r.start_offset != idx {
                moved = true;
            }
            r.start_container = parent;
            r.start_offset = idx;
        } else if r.start_container == parent && r.start_offset > idx {
            r.start_offset -= 1;
            moved = true;
        }
        if is_inclusive_ancestor(&rt.doc, node, r.end_container) {
            if r.end_container != parent || r.end_offset != idx {
                moved = true;
            }
            r.end_container = parent;
            r.end_offset = idx;
        } else if r.end_container == parent && r.end_offset > idx {
            r.end_offset -= 1;
            moved = true;
        }
        if moved {
            changed.push(range_idx);
        }
    }
    for range_idx in changed {
        crate::selection::notify_range_changed(rt, range_idx);
    }
}

/// Live DOM pre-insert hook: adjusts range offsets when inserting a node at `idx` in `parent`.
pub fn notify_dom_post_insert(rt: &mut JsRuntime, parent: NodeId, idx: usize) {
    let mut changed = Vec::new();
    for (range_idx, r) in rt.ranges.iter_mut().enumerate() {
        if r.released {
            continue;
        }
        let mut moved = false;
        if r.start_container == parent && r.start_offset > idx {
            r.start_offset += 1;
            moved = true;
        }
        if r.end_container == parent && r.end_offset > idx {
            r.end_offset += 1;
            moved = true;
        }
        if moved {
            changed.push(range_idx);
        }
    }
    for range_idx in changed {
        crate::selection::notify_range_changed(rt, range_idx);
    }
}

/// Live DOM "replace data" hook: adjusts Text/Comment range endpoints after
/// replacing `count` UTF-16 code units at `offset` with `new_len - old_len + count`.
pub fn notify_character_data_replace(
    rt: &mut JsRuntime,
    node: NodeId,
    offset: usize,
    count: usize,
    old_len: usize,
    new_len: usize,
) {
    if rt.ranges.is_empty() {
        return;
    }
    let end = offset.saturating_add(count);
    let mut changed = Vec::new();
    for (range_idx, r) in rt.ranges.iter_mut().enumerate() {
        if r.released {
            continue;
        }
        let mut moved = false;
        if r.start_container == node {
            if r.start_offset > offset && r.start_offset <= end {
                if r.start_offset != offset {
                    r.start_offset = offset;
                    moved = true;
                }
            } else if r.start_offset > end {
                let adjusted = if new_len >= old_len {
                    r.start_offset.saturating_add(new_len - old_len)
                } else {
                    r.start_offset.saturating_sub(old_len - new_len)
                };
                if adjusted != r.start_offset {
                    r.start_offset = adjusted;
                    moved = true;
                }
            }
        }
        if r.end_container == node {
            if r.end_offset > offset && r.end_offset <= end {
                if r.end_offset != offset {
                    r.end_offset = offset;
                    moved = true;
                }
            } else if r.end_offset > end {
                let adjusted = if new_len >= old_len {
                    r.end_offset.saturating_add(new_len - old_len)
                } else {
                    r.end_offset.saturating_sub(old_len - new_len)
                };
                if adjusted != r.end_offset {
                    r.end_offset = adjusted;
                    moved = true;
                }
            }
        }
        if moved {
            changed.push(range_idx);
        }
    }
    for range_idx in changed {
        crate::selection::notify_range_changed(rt, range_idx);
    }
}

// ============================================================================
// Filter invocation helper
// ============================================================================

fn extract_filter(_rt: &JsRuntime, arg: Option<&JsVal>) -> Option<ObjId> {
    match arg {
        Some(JsVal::Object(oid)) => Some(*oid),
        _ => None,
    }
}

fn invoke_node_filter(
    rt: &mut JsRuntime,
    what_to_show: u32,
    filter: Option<ObjId>,
    nid: NodeId,
) -> Result<u32, JsVal> {
    let bit = node_type_bit(&rt.doc, nid);
    if (what_to_show & bit) == 0 {
        return Ok(FILTER_SKIP);
    }
    let Some(f_obj) = filter else {
        return Ok(FILTER_ACCEPT);
    };
    let node_val = wrap_dom_node(rt, nid);
    let ret = match rt.heap[f_obj.0].kind {
        ObjectKind::Function(_) => rt.call_function(f_obj, JsVal::Undefined, &[node_val])?,
        _ => {
            if let Ok(JsVal::Object(accept_fn)) =
                rt.get_prop(&JsVal::Object(f_obj), "acceptNode")
                && matches!(rt.heap[accept_fn.0].kind, ObjectKind::Function(_))
            {
                rt.call_function(accept_fn, JsVal::Object(f_obj), &[node_val])?
            } else {
                return Ok(FILTER_ACCEPT);
            }
        }
    };
    Ok(ret.to_u32())
}

// ============================================================================
// NodeIterator
// ============================================================================

pub fn create_node_iterator(rt: &mut JsRuntime, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(root) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(throw_dom_exception(rt, 9, "NOT_SUPPORTED_ERR"));
    };
    let what_to_show = args.get(1).map(JsVal::to_u32).unwrap_or(0xFFFF_FFFF);
    let filter = extract_filter(rt, args.get(2));
    let idx = rt.node_iterators.len();
    rt.node_iterators.push(NodeIteratorState {
        root,
        what_to_show,
        filter,
        reference_node: root,
        pointer_before: true,
    });
    let obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
    rt.set_prop_raw(obj, "__ni_idx", JsVal::Number(idx as f64));
    let root_val = wrap_dom_node(rt, root);
    rt.set_prop_raw(obj, "root", root_val);
    rt.set_prop_raw(obj, "whatToShow", JsVal::Number(what_to_show as f64));
    rt.set_native_method(obj, "nextNode", |rt, this, _| {
        let idx = rt.get_prop(&this, "__ni_idx")?.to_u32() as usize;
        node_iterator_traverse(rt, idx, true)
    });
    rt.set_native_method(obj, "previousNode", |rt, this, _| {
        let idx = rt.get_prop(&this, "__ni_idx")?.to_u32() as usize;
        node_iterator_traverse(rt, idx, false)
    });
    rt.set_native_method(obj, "detach", |_, _, _| Ok(JsVal::Undefined));
    Ok(JsVal::Object(obj))
}

fn node_iterator_traverse(rt: &mut JsRuntime, idx: usize, forward: bool) -> Result<JsVal, JsVal> {
    let mut guard = 0usize;
    loop {
        guard += 1;
        if guard > 50_000 {
            return Ok(JsVal::Null);
        }
        let st = rt.node_iterators[idx].clone();
        let (cand, next_before) = if forward {
            if st.pointer_before {
                (st.reference_node, false)
            } else {
                let Some(nxt) = next_node_in_tree_order(&rt.doc, st.root, st.reference_node) else {
                    return Ok(JsVal::Null);
                };
                (nxt, false)
            }
        } else if !st.pointer_before {
            (st.reference_node, true)
        } else {
            let Some(prv) = prev_node_in_tree_order(&rt.doc, st.root, st.reference_node) else {
                return Ok(JsVal::Null);
            };
            (prv, true)
        };

        let saved_ref = rt.node_iterators[idx].reference_node;
        let saved_before = rt.node_iterators[idx].pointer_before;
        rt.node_iterators[idx].reference_node = cand;
        rt.node_iterators[idx].pointer_before = next_before;

        match invoke_node_filter(rt, st.what_to_show, st.filter, cand) {
            Ok(FILTER_ACCEPT) => return Ok(wrap_dom_node(rt, cand)),
            Ok(_) => continue,
            Err(e) => {
                // If filter threw an exception, keep iterator position unchanged
                rt.node_iterators[idx].reference_node = saved_ref;
                rt.node_iterators[idx].pointer_before = saved_before;
                return Err(e);
            }
        }
    }
}

// ============================================================================
// TreeWalker (WHATWG DOM §6.2)
// ============================================================================

pub fn create_tree_walker(rt: &mut JsRuntime, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(root) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(throw_dom_exception(rt, 9, "NOT_SUPPORTED_ERR"));
    };
    let what_to_show = args.get(1).map(JsVal::to_u32).unwrap_or(0xFFFF_FFFF);
    let filter = extract_filter(rt, args.get(2));
    let idx = rt.tree_walkers.len();
    rt.tree_walkers.push(TreeWalkerState {
        root,
        what_to_show,
        filter,
        current_node: root,
    });
    let obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::TreeWalker(idx));
    let root_val = wrap_dom_node(rt, root);
    rt.set_prop_raw(obj, "root", root_val);
    rt.set_prop_raw(obj, "whatToShow", JsVal::Number(what_to_show as f64));
    rt.set_native_method(obj, "parentNode", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_parent_node(rt, idx)
    });
    rt.set_native_method(obj, "firstChild", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_traverse_children(rt, idx, true)
    });
    rt.set_native_method(obj, "lastChild", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_traverse_children(rt, idx, false)
    });
    rt.set_native_method(obj, "previousSibling", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_traverse_siblings(rt, idx, false)
    });
    rt.set_native_method(obj, "nextSibling", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_traverse_siblings(rt, idx, true)
    });
    rt.set_native_method(obj, "previousNode", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_previous_node(rt, idx)
    });
    rt.set_native_method(obj, "nextNode", |rt, this, _| {
        let idx = get_tw_idx(rt, &this)?;
        tw_next_node(rt, idx)
    });
    Ok(JsVal::Object(obj))
}

fn get_tw_idx(rt: &mut JsRuntime, this: &JsVal) -> Result<usize, JsVal> {
    if let JsVal::Object(oid) = this
        && let ObjectKind::TreeWalker(idx) = rt.heap[oid.0].kind
    {
        return Ok(idx);
    }
    Err(rt.throw_str("TypeError: Illegal invocation on TreeWalker"))
}

fn tw_parent_node(rt: &mut JsRuntime, idx: usize) -> Result<JsVal, JsVal> {
    let st = rt.tree_walkers[idx].clone();
    let mut node = st.current_node;
    while node != st.root {
        let Some(p) = rt.doc.nodes[node.0].parent else {
            break;
        };
        node = p;
        if invoke_node_filter(rt, st.what_to_show, st.filter, node)? == FILTER_ACCEPT {
            rt.tree_walkers[idx].current_node = node;
            return Ok(wrap_dom_node(rt, node));
        }
    }
    Ok(JsVal::Null)
}

fn tw_traverse_children(rt: &mut JsRuntime, idx: usize, first: bool) -> Result<JsVal, JsVal> {
    let st = rt.tree_walkers[idx].clone();
    let mut node = if first {
        rt.doc.nodes[st.current_node.0].first_child
    } else {
        rt.doc.nodes[st.current_node.0].last_child
    };
    while let Some(cur) = node {
        let res = invoke_node_filter(rt, st.what_to_show, st.filter, cur)?;
        if res == FILTER_ACCEPT {
            rt.tree_walkers[idx].current_node = cur;
            return Ok(wrap_dom_node(rt, cur));
        }
        if res == FILTER_SKIP {
            let child = if first {
                rt.doc.nodes[cur.0].first_child
            } else {
                rt.doc.nodes[cur.0].last_child
            };
            if child.is_some() {
                node = child;
                continue;
            }
        }
        let mut walker = Some(cur);
        while let Some(w) = walker {
            let sib = if first {
                rt.doc.nodes[w.0].next_sibling
            } else {
                rt.doc.nodes[w.0].prev_sibling
            };
            if sib.is_some() {
                node = sib;
                break;
            }
            let parent = rt.doc.nodes[w.0].parent;
            if parent.is_none() || parent == Some(st.root) || parent == Some(st.current_node) {
                return Ok(JsVal::Null);
            }
            walker = parent;
        }
    }
    Ok(JsVal::Null)
}

fn tw_traverse_siblings(rt: &mut JsRuntime, idx: usize, next: bool) -> Result<JsVal, JsVal> {
    let st = rt.tree_walkers[idx].clone();
    let mut node = st.current_node;
    if node == st.root {
        return Ok(JsVal::Null);
    }
    loop {
        let mut sibling = if next {
            rt.doc.nodes[node.0].next_sibling
        } else {
            rt.doc.nodes[node.0].prev_sibling
        };
        while let Some(sib) = sibling {
            node = sib;
            let res = invoke_node_filter(rt, st.what_to_show, st.filter, node)?;
            if res == FILTER_ACCEPT {
                rt.tree_walkers[idx].current_node = node;
                return Ok(wrap_dom_node(rt, node));
            }
            sibling = if next {
                rt.doc.nodes[node.0].first_child
            } else {
                rt.doc.nodes[node.0].last_child
            };
            if res == FILTER_REJECT || sibling.is_none() {
                sibling = if next {
                    rt.doc.nodes[node.0].next_sibling
                } else {
                    rt.doc.nodes[node.0].prev_sibling
                };
            }
        }
        let Some(parent) = rt.doc.nodes[node.0].parent else {
            return Ok(JsVal::Null);
        };
        if parent == st.root {
            return Ok(JsVal::Null);
        }
        if invoke_node_filter(rt, st.what_to_show, st.filter, parent)? == FILTER_ACCEPT {
            return Ok(JsVal::Null);
        }
        node = parent;
    }
}

fn tw_previous_node(rt: &mut JsRuntime, idx: usize) -> Result<JsVal, JsVal> {
    let st = rt.tree_walkers[idx].clone();
    let mut node = st.current_node;
    while node != st.root {
        let mut sibling = rt.doc.nodes[node.0].prev_sibling;
        while let Some(sib) = sibling {
            node = sib;
            let mut res = invoke_node_filter(rt, st.what_to_show, st.filter, node)?;
            while res != FILTER_REJECT && rt.doc.nodes[node.0].last_child.is_some() {
                node = rt.doc.nodes[node.0].last_child.unwrap();
                res = invoke_node_filter(rt, st.what_to_show, st.filter, node)?;
            }
            if res == FILTER_ACCEPT {
                rt.tree_walkers[idx].current_node = node;
                return Ok(wrap_dom_node(rt, node));
            }
            sibling = rt.doc.nodes[node.0].prev_sibling;
        }
        if node == st.root {
            return Ok(JsVal::Null);
        }
        let Some(parent) = rt.doc.nodes[node.0].parent else {
            return Ok(JsVal::Null);
        };
        node = parent;
        if invoke_node_filter(rt, st.what_to_show, st.filter, node)? == FILTER_ACCEPT {
            rt.tree_walkers[idx].current_node = node;
            return Ok(wrap_dom_node(rt, node));
        }
    }
    Ok(JsVal::Null)
}

fn tw_next_node(rt: &mut JsRuntime, idx: usize) -> Result<JsVal, JsVal> {
    let st = rt.tree_walkers[idx].clone();
    let mut node = st.current_node;
    let mut result = FILTER_ACCEPT;
    loop {
        while result != FILTER_REJECT && rt.doc.nodes[node.0].first_child.is_some() {
            node = rt.doc.nodes[node.0].first_child.unwrap();
            result = invoke_node_filter(rt, st.what_to_show, st.filter, node)?;
            if result == FILTER_ACCEPT {
                rt.tree_walkers[idx].current_node = node;
                return Ok(wrap_dom_node(rt, node));
            }
        }
        let mut temp = Some(node);
        let mut found_next = None;
        while let Some(t) = temp {
            if t == st.root {
                return Ok(JsVal::Null);
            }
            if let Some(ns) = rt.doc.nodes[t.0].next_sibling {
                found_next = Some(ns);
                break;
            }
            temp = rt.doc.nodes[t.0].parent;
        }
        let Some(nxt) = found_next else {
            return Ok(JsVal::Null);
        };
        node = nxt;
        result = invoke_node_filter(rt, st.what_to_show, st.filter, node)?;
        if result == FILTER_ACCEPT {
            rt.tree_walkers[idx].current_node = node;
            return Ok(wrap_dom_node(rt, node));
        }
    }
}

// ============================================================================
// DOM Range (WHATWG DOM §5.5)
// ============================================================================

pub fn create_range(rt: &mut JsRuntime, doc_node: NodeId) -> JsVal {
    let idx = alloc_range(rt, RangeState::new(doc_node, 0, doc_node, 0));
    wrap_range(rt, idx)
}

fn wrap_range(rt: &mut JsRuntime, idx: usize) -> JsVal {
    let proto = rt.dom_interfaces["Range"];
    let produced = rt.alloc_obj(Some(proto), ObjectKind::DomRange(idx));
    rt.range_wrappers.entry(idx).or_default().push(produced);
    JsVal::Object(produced)
}

pub(crate) fn wrap_range_index(rt: &mut JsRuntime, idx: usize) -> JsVal {
    wrap_range(rt, idx)
}

pub(crate) fn install_range(rt: &mut JsRuntime) {
    let obj = rt.alloc_plain_obj();
    let ctor = rt.alloc_native_fn("Range", |rt, this, _| {
        if !matches!(this, JsVal::Object(o) if o != rt.global_obj) {
            return Err(rt.throw_str("TypeError: Range requires new"));
        }
        let root = rt.current_doc_root();
        Ok(create_range(rt, root))
    });
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(obj));
    rt.set_hidden(obj, "constructor", JsVal::Object(ctor));
    rt.set_hidden(obj, "@@toStringTag", JsVal::str("Range"));
    rt.dom_interfaces.insert("Range", obj);
    rt.set_global("Range", JsVal::Object(ctor));
    geometry::install(rt, obj);
    rt.set_prop_raw(obj, "START_TO_START", JsVal::Number(0.0));
    rt.set_prop_raw(obj, "START_TO_END", JsVal::Number(1.0));
    rt.set_prop_raw(obj, "END_TO_END", JsVal::Number(2.0));
    rt.set_prop_raw(obj, "END_TO_START", JsVal::Number(3.0));

    rt.set_native_method(obj, "setStart", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let off = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
        range_set_start(rt, idx, node, off)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "setEnd", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let off = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
        range_set_end(rt, idx, node, off)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "setStartBefore", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let Some((p, ci)) = child_index_in_parent(&rt.doc, node) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        range_set_start(rt, idx, p, ci)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "setStartAfter", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let Some((p, ci)) = child_index_in_parent(&rt.doc, node) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        range_set_start(rt, idx, p, ci + 1)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "setEndBefore", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let Some((p, ci)) = child_index_in_parent(&rt.doc, node) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        range_set_end(rt, idx, p, ci)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "setEndAfter", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let Some((p, ci)) = child_index_in_parent(&rt.doc, node) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        range_set_end(rt, idx, p, ci + 1)?;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "collapse", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let to_start = args.first().map(JsVal::to_bool).unwrap_or(false);
        let before = rt.ranges[idx].clone();
        let r = &mut rt.ranges[idx];
        if to_start {
            r.end_container = r.start_container;
            r.end_offset = r.start_offset;
        } else {
            r.start_container = r.end_container;
            r.start_offset = r.end_offset;
        }
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "selectNode", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let Some((p, ci)) = child_index_in_parent(&rt.doc, node) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        let before = rt.ranges[idx].clone();
        rt.ranges[idx] = RangeState::new(p, ci, p, ci + 1);
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "selectNodeContents", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        };
        if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype(_)) {
            return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
        }
        let len = node_length(&rt.doc, node);
        let before = rt.ranges[idx].clone();
        rt.ranges[idx] = RangeState::new(node, 0, node, len);
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "compareBoundaryPoints", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let how = args.first().map(JsVal::to_i32).unwrap_or(0);
        let Some(other_val) = args.get(1) else {
            return Err(throw_dom_exception(rt, 9, "NOT_SUPPORTED_ERR"));
        };
        let other_idx = get_range_idx(rt, other_val)?;
        let a = rt.ranges[idx].clone();
        let b = rt.ranges[other_idx].clone();
        let ((n1, o1), (n2, o2)) = match how {
            0 => ((a.start_container, a.start_offset), (b.start_container, b.start_offset)),
            1 => ((a.end_container, a.end_offset), (b.start_container, b.start_offset)),
            2 => ((a.end_container, a.end_offset), (b.end_container, b.end_offset)),
            3 => ((a.start_container, a.start_offset), (b.end_container, b.end_offset)),
            _ => return Err(throw_dom_exception(rt, 9, "NOT_SUPPORTED_ERR")),
        };
        let cmp = compare_points(&rt.doc, n1, o1, n2, o2)
            .ok_or_else(|| throw_dom_exception(rt, 4, "WRONG_DOCUMENT_ERR"))?;
        Ok(JsVal::Number(cmp as f64))
    });
    rt.set_native_method(obj, "cloneRange", |rt, this, _| {
        let idx = get_range_idx(rt, &this)?;
        let cloned = rt.ranges[idx].clone();
        let new_idx = alloc_range(rt, cloned);
        Ok(wrap_range(rt, new_idx))
    });
    rt.set_native_method(obj, "comparePoint", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(rt.throw_str("TypeError: expected Node"));
        };
        let r = rt.ranges[idx].clone();
        if rt.doc.tree_root(node) != rt.doc.tree_root(r.start_container) {
            return Err(throw_dom_exception(rt, 4, "WrongDocumentError"));
        }
        if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype(_)) {
            return Err(throw_dom_exception(rt, 24, "InvalidNodeTypeError"));
        }
        let offset = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
        if offset > node_length(&rt.doc, node) {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        }
        let to_start = compare_points(&rt.doc, node, offset, r.start_container, r.start_offset)
            .ok_or_else(|| throw_dom_exception(rt, 4, "WrongDocumentError"))?;
        if to_start < 0 {
            return Ok(JsVal::Number(-1.0));
        }
        let to_end = compare_points(&rt.doc, node, offset, r.end_container, r.end_offset)
            .ok_or_else(|| throw_dom_exception(rt, 4, "WrongDocumentError"))?;
        Ok(JsVal::Number(if to_end > 0 { 1.0 } else { 0.0 }))
    });
    rt.set_native_method(obj, "isPointInRange", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(rt.throw_str("TypeError: expected Node"));
        };
        let r = rt.ranges[idx].clone();
        if rt.doc.tree_root(node) != rt.doc.tree_root(r.start_container) {
            return Ok(JsVal::Bool(false));
        }
        if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype(_)) {
            return Err(throw_dom_exception(rt, 24, "InvalidNodeTypeError"));
        }
        let offset = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
        if offset > node_length(&rt.doc, node) {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        }
        let to_start = compare_points(&rt.doc, node, offset, r.start_container, r.start_offset);
        let to_end = compare_points(&rt.doc, node, offset, r.end_container, r.end_offset);
        Ok(JsVal::Bool(
            to_start.is_some_and(|c| c >= 0) && to_end.is_some_and(|c| c <= 0),
        ))
    });
    rt.set_native_method(obj, "intersectsNode", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(rt.throw_str("TypeError: expected Node"));
        };
        let r = rt.ranges[idx].clone();
        if rt.doc.tree_root(node) != rt.doc.tree_root(r.start_container) {
            return Ok(JsVal::Bool(false));
        }
        let Some(parent) = rt.doc.nodes[node.0].parent else {
            return Ok(JsVal::Bool(true));
        };
        let Some(offset) = child_index_in_parent(&rt.doc, node).map(|(_, i)| i) else {
            return Ok(JsVal::Bool(false));
        };
        let before_end = compare_points(&rt.doc, parent, offset, r.end_container, r.end_offset);
        let after_start =
            compare_points(&rt.doc, parent, offset + 1, r.start_container, r.start_offset);
        Ok(JsVal::Bool(
            before_end.is_some_and(|c| c < 0) && after_start.is_some_and(|c| c > 0),
        ))
    });
    rt.set_native_method(obj, "toString", |rt, this, _| {
        let idx = get_range_idx(rt, &this)?;
        Ok(JsVal::str(range_to_string(&rt.doc, &rt.ranges[idx])))
    });
    rt.set_native_method(obj, "createContextualFragment", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let start = rt.ranges[idx].start_container;
        let owner = rt.doc.nodes[start.0].owner_doc;
        let context_el = rt.doc.as_element(start)
            .or_else(|| rt.doc.nodes[start.0].parent.and_then(|p| rt.doc.as_element(p)))
            .cloned();
        let context = match &context_el {
            Some(el) => ferrum_html::FragmentContext::element(el),
            None => ferrum_html::FragmentContext::new(ferrum_html::Namespace::Html),
        };
        let Some(markup) = args.first() else {
            return Err(rt.throw_str("TypeError: createContextualFragment requires markup"));
        };
        let source = crate::trusted::html(rt,markup,"Range createContextualFragment")?;
        let tree = ferrum_html::parse_fragment_with_scripting(
            &source,
            context,
            rt.doc.scripting_enabled(start),
        );
        let fragment = rt.doc.create_fragment();
        for child in tree.children(tree.root()) {
            let node = rt.doc.import_subtree(&tree, child);
            rt.doc.append_child(fragment, node);
        }
        rt.doc.set_subtree_owner_doc(fragment, owner);
        // A Range creates a detached fragment with script execution enabled.
        // Connection steps still enforce type, policy and one-time execution.
        for node in rt.doc.descendants(fragment) {
            if let Some(el) = rt.doc.as_element(node)
                && el.tag_name == "script"
            {
                rt.created_scripts.insert(node);
                if el.namespace == ferrum_html::Namespace::Html && el.get_attr("async").is_none() {
                    rt.force_async_scripts.insert(node);
                }
            }
        }
        Ok(wrap_dom_node(rt, fragment))
    });
    rt.set_native_method(obj, "cloneContents", |rt, this, _| {
        let idx = get_range_idx(rt, &this)?;
        let frag = range_clone_or_extract(rt, idx, false)?;
        Ok(wrap_dom_node(rt, frag))
    });
    rt.set_native_method(obj, "extractContents", |rt, this, _| {
        let idx = get_range_idx(rt, &this)?;
        let before = rt.ranges[idx].clone();
        let frag = range_clone_or_extract(rt, idx, true)?;
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(wrap_dom_node(rt, frag))
    });
    rt.set_native_method(obj, "deleteContents", |rt, this, _| {
        let idx = get_range_idx(rt, &this)?;
        let before = rt.ranges[idx].clone();
        let _ = range_clone_or_extract(rt, idx, true)?;
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "insertNode", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(node) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
        };
        let before = rt.ranges[idx].clone();
        range_insert_node(rt, idx, node)?;
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "surroundContents", |rt, this, args| {
        let idx = get_range_idx(rt, &this)?;
        let Some(new_parent) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
        };
        let before = rt.ranges[idx].clone();
        range_surround_contents(rt, idx, new_parent)?;
        if rt.ranges[idx] != before {
            crate::selection::notify_range_changed(rt, idx);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "detach", |_, _, _| Ok(JsVal::Undefined));
}

fn get_range_idx(rt: &mut JsRuntime, val: &JsVal) -> Result<usize, JsVal> {
    if let JsVal::Object(oid) = val
        && let ObjectKind::DomRange(idx) = rt.heap[oid.0].kind
    {
        return Ok(idx);
    }
    Err(rt.throw_str("TypeError: Illegal invocation on Range"))
}

pub fn get_range_prop(rt: &mut JsRuntime, idx: usize, key: &str) -> Option<Result<JsVal, JsVal>> {
    let r = rt.ranges.get(idx)?.clone();
    match key {
        "startContainer" => Some(Ok(wrap_dom_node(rt, r.start_container))),
        "startOffset" => Some(Ok(JsVal::Number(r.start_offset as f64))),
        "endContainer" => Some(Ok(wrap_dom_node(rt, r.end_container))),
        "endOffset" => Some(Ok(JsVal::Number(r.end_offset as f64))),
        "collapsed" => Some(Ok(JsVal::Bool(
            r.start_container == r.end_container && r.start_offset == r.end_offset,
        ))),
        "commonAncestorContainer" => {
            let lca = common_ancestor(&rt.doc, r.start_container, r.end_container);
            Some(Ok(wrap_dom_node(rt, lca)))
        }
        _ => None,
    }
}

pub fn get_tree_walker_prop(
    rt: &mut JsRuntime,
    idx: usize,
    key: &str,
) -> Option<Result<JsVal, JsVal>> {
    let tw = rt.tree_walkers.get(idx)?;
    match key {
        "currentNode" => Some(Ok(wrap_dom_node(rt, tw.current_node))),
        _ => None,
    }
}

pub fn set_tree_walker_prop(
    rt: &mut JsRuntime,
    idx: usize,
    key: &str,
    val: JsVal,
) -> Result<bool, JsVal> {
    if key == "currentNode" {
        let Some(nid) = unwrap_dom_node(rt, &val) else {
            return Err(throw_dom_exception(rt, 9, "NOT_SUPPORTED_ERR"));
        };
        if let Some(tw) = rt.tree_walkers.get_mut(idx) {
            tw.current_node = nid;
        }
        return Ok(true);
    }
    Ok(false)
}

fn range_set_start(
    rt: &mut JsRuntime,
    idx: usize,
    node: NodeId,
    offset: usize,
) -> Result<(), JsVal> {
    if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype { .. }) {
        return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
    }
    let max_len = node_length(&rt.doc, node);
    if offset > max_len {
        return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
    }
    let end_c = rt.ranges[idx].end_container;
    let end_o = rt.ranges[idx].end_offset;
    let collapse = match compare_points(&rt.doc, node, offset, end_c, end_o) {
        Some(c) => c > 0,
        None => true,
    };
    let before = rt.ranges[idx].clone();
    rt.ranges[idx].start_container = node;
    rt.ranges[idx].start_offset = offset;
    if collapse {
        rt.ranges[idx].end_container = node;
        rt.ranges[idx].end_offset = offset;
    }
    if rt.ranges[idx] != before {
        crate::selection::notify_range_changed(rt, idx);
    }
    Ok(())
}

fn range_set_end(
    rt: &mut JsRuntime,
    idx: usize,
    node: NodeId,
    offset: usize,
) -> Result<(), JsVal> {
    if matches!(rt.doc.nodes[node.0].kind, NodeKind::Doctype { .. }) {
        return Err(throw_dom_exception(rt, 24, "INVALID_NODE_TYPE_ERR"));
    }
    let max_len = node_length(&rt.doc, node);
    if offset > max_len {
        return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
    }
    let start_c = rt.ranges[idx].start_container;
    let start_o = rt.ranges[idx].start_offset;
    let collapse = match compare_points(&rt.doc, node, offset, start_c, start_o) {
        Some(c) => c < 0,
        None => true,
    };
    let before = rt.ranges[idx].clone();
    rt.ranges[idx].end_container = node;
    rt.ranges[idx].end_offset = offset;
    if collapse {
        rt.ranges[idx].start_container = node;
        rt.ranges[idx].start_offset = offset;
    }
    if rt.ranges[idx] != before {
        crate::selection::notify_range_changed(rt, idx);
    }
    Ok(())
}

pub(crate) fn utf16_slice(s: &str, start_u16: usize, end_u16: usize) -> String {
    if s.is_ascii() {
        let a = start_u16.min(s.len());
        let b = end_u16.min(s.len()).max(a);
        return s[a..b].to_owned();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let a = start_u16.min(units.len());
    let b = end_u16.min(units.len()).max(a);
    String::from_utf16_lossy(&units[a..b])
}

pub(crate) fn range_to_string(doc: &Document, r: &RangeState) -> String {
    if r.start_container == r.end_container {
        if let NodeKind::Text(t) = &doc.nodes[r.start_container.0].kind {
            return utf16_slice(t, r.start_offset, r.end_offset);
        }
        if r.start_offset == r.end_offset {
            return String::new();
        }
    }
    let lca = common_ancestor(doc, r.start_container, r.end_container);
    let mut out = String::new();

    if let NodeKind::Text(t) = &doc.nodes[r.start_container.0].kind {
        out.push_str(&utf16_slice(t, r.start_offset, usize::MAX));
    }

    for nid in doc.descendants(lca) {
        if nid == r.start_container || nid == r.end_container {
            continue;
        }
        if let NodeKind::Text(t) = &doc.nodes[nid.0].kind {
            let after_start = compare_points(doc, r.start_container, r.start_offset, nid, 0)
                .is_some_and(|c| c <= 0);
            let before_end = compare_points(doc, nid, JsString::utf16_len_str(t), r.end_container, r.end_offset)
                .is_some_and(|c| c <= 0);
            if after_start && before_end {
                out.push_str(t);
            }
        }
    }

    if let NodeKind::Text(t) = &doc.nodes[r.end_container.0].kind {
        out.push_str(&utf16_slice(t, 0, r.end_offset));
    }
    out
}

fn range_insert_node(rt: &mut JsRuntime, idx: usize, node: NodeId) -> Result<(), JsVal> {
    let r = rt.ranges[idx].clone();
    let target_parent = match &rt.doc.nodes[r.start_container.0].kind {
        NodeKind::Text(_) | NodeKind::Comment(_) => {
            rt.doc.nodes[r.start_container.0]
                .parent
                .ok_or_else(|| throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"))?
        }
        _ => r.start_container,
    };

    // Hierarchy check: cannot insert an element into a Document that already has a documentElement
    if matches!(rt.doc.nodes[target_parent.0].kind, NodeKind::Document)
        && matches!(rt.doc.nodes[node.0].kind, NodeKind::Element(_))
        && rt.doc.element_children(target_parent).iter().any(|&c| c != node)
    {
        return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
    }
    if is_inclusive_ancestor(&rt.doc, node, target_parent) {
        return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
    }

    let target_doc = if matches!(rt.doc.nodes[target_parent.0].kind, NodeKind::Document) {
        target_parent
    } else {
        rt.doc.nodes[target_parent.0].owner_doc
    };
    let is_frag = matches!(rt.doc.nodes[node.0].kind, NodeKind::DocumentFragment);
    let inserted_nodes = if is_frag {
        rt.doc.children(node)
    } else {
        vec![node]
    };
    let prev_doc = rt.doc.nodes[node.0].owner_doc;
    if is_frag {
        for &child in &inserted_nodes {
            if rt.doc.nodes[child.0].owner_doc != target_doc {
                crate::frames::live::adopt_out_of_mirror(rt, child, target_doc);
            }
        }
    } else {
        if prev_doc != target_doc {
            crate::frames::live::adopt_out_of_mirror(rt, node, target_doc);
        } else {
            crate::frames::live::detach_in_mirror(rt, node);
        }
        // Detach `node` from old position (updating live iterators/ranges first)
        if rt.doc.nodes[node.0].parent.is_some() {
            notify_dom_pre_remove(rt, node);
            rt.doc.detach(node);
        }
    }

    // Re-read range after pre-remove in case `node` was in the same parent!
    let r = rt.ranges[idx].clone();

    if let NodeKind::Text(orig_text) = rt.doc.nodes[r.start_container.0].kind.clone() {
        let left_part = utf16_slice(&orig_text, 0, r.start_offset);
        let right_part = utf16_slice(&orig_text, r.start_offset, usize::MAX);
        let owner = rt.doc.nodes[r.start_container.0].owner_doc;
        if let NodeKind::Text(t) = &mut rt.doc.nodes[r.start_container.0].kind {
            *t = left_part.clone();
        }
        let right_node = rt.doc.create_text(&right_part);
        rt.doc.nodes[right_node.0].owner_doc = owner;

        let parent = rt.doc.nodes[r.start_container.0].parent.unwrap();
        let after_ref = rt.doc.nodes[r.start_container.0].next_sibling;
        // Insert `right_node` right after `start_container` first, then insert `node`
        // immediately before `right_node`. This handles the case where `node` WAS
        // `start_container.next_sibling` (Acid3 test 12).
        rt.doc.insert_before(parent, right_node, after_ref);
        crate::frames::live::split_text_in_mirror(
            rt,
            r.start_container,
            &left_part,
            right_node,
            &right_part,
        );
        rt.doc.set_subtree_owner_doc(node, owner);
        rt.doc.insert_before(parent, node, Some(right_node));
        if prev_doc != owner {
            for &ins in &inserted_nodes {
                crate::attributes::adopt_subtree_attrs(rt, ins, owner);
            }
        }

        let anchor = inserted_nodes.first().copied().unwrap_or(right_node);
        let (_, node_ci) = child_index_in_parent(&rt.doc, anchor).unwrap();
        // Update range so inserted node is at the start of the range (per Acid3 test 12 & WHATWG)
        let same_end = r.end_container == r.start_container;
        rt.ranges[idx].start_container = parent;
        rt.ranges[idx].start_offset = node_ci;
        if same_end {
            rt.ranges[idx].end_container = right_node;
            rt.ranges[idx].end_offset = r.end_offset.saturating_sub(r.start_offset);
        }

        if !inserted_nodes.is_empty() {
            crate::frames::live::insert_batch_into_mirror(
                rt,
                parent,
                &inserted_nodes,
                Some(right_node),
            );
            for &ins in &inserted_nodes {
                crate::web_apis::process_connected_nodes(rt, ins);
            }
        }
        rt.dom_mutated = true;
        return Ok(());
    }

    let kids = rt.doc.children(r.start_container);
    let ref_child = kids.get(r.start_offset).copied();
    let owner = if matches!(rt.doc.nodes[r.start_container.0].kind, NodeKind::Document) {
        r.start_container
    } else {
        rt.doc.nodes[r.start_container.0].owner_doc
    };
    rt.doc.set_subtree_owner_doc(node, owner);
    rt.doc.insert_before(r.start_container, node, ref_child);
    if prev_doc != owner {
        for &ins in &inserted_nodes {
            crate::attributes::adopt_subtree_attrs(rt, ins, owner);
        }
    }
    if !inserted_nodes.is_empty() {
        crate::frames::live::insert_batch_into_mirror(
            rt,
            r.start_container,
            &inserted_nodes,
            ref_child,
        );
        for &ins in &inserted_nodes {
            crate::web_apis::process_connected_nodes(rt, ins);
        }
    }
    rt.dom_mutated = true;
    Ok(())
}

fn range_surround_contents(rt: &mut JsRuntime, idx: usize, new_parent: NodeId) -> Result<(), JsVal> {
    let r = rt.ranges[idx].clone();
    let lca = common_ancestor(&rt.doc, r.start_container, r.end_container);

    // Check if any non-Text node is partially contained
    let mut cur = r.start_container;
    while cur != lca {
        if !matches!(rt.doc.nodes[cur.0].kind, NodeKind::Text(_)) {
            return Err(throw_dom_exception(rt, 11, "INVALID_STATE_ERR"));
        }
        cur = rt.doc.nodes[cur.0].parent.unwrap();
    }
    let mut cur = r.end_container;
    while cur != lca {
        if !matches!(rt.doc.nodes[cur.0].kind, NodeKind::Text(_)) {
            return Err(throw_dom_exception(rt, 11, "INVALID_STATE_ERR"));
        }
        cur = rt.doc.nodes[cur.0].parent.unwrap();
    }

    // Validate hierarchy before mutating
    let target_parent = match &rt.doc.nodes[r.start_container.0].kind {
        NodeKind::Text(_) | NodeKind::Comment(_) => {
            rt.doc.nodes[r.start_container.0]
                .parent
                .ok_or_else(|| throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"))?
        }
        _ => r.start_container,
    };
    if matches!(rt.doc.nodes[target_parent.0].kind, NodeKind::Document)
        && matches!(rt.doc.nodes[new_parent.0].kind, NodeKind::Element(_))
        && rt.doc.element_children(target_parent).iter().any(|&c| c != new_parent)
    {
        return Err(throw_dom_exception(rt, 3, "HIERARCHY_REQUEST_ERR"));
    }

    let frag = range_clone_or_extract(rt, idx, true)?;
    crate::realms::detach_children(rt, new_parent);
    rt.doc.clear_children(new_parent);
    range_insert_node(rt, idx, new_parent)?;
    for c in rt.doc.children(frag) {
        rt.doc.append_child(new_parent, c);
        crate::web_apis::process_connected_nodes(rt, c);
    }
    if let Some((p, ci)) = child_index_in_parent(&rt.doc, new_parent) {
        rt.ranges[idx] = RangeState::new(p, ci, p, ci + 1);
    }
    Ok(())
}

/// Full WHATWG DOM §5.5 `extractContents` (`extract=true`) / `cloneContents` (`extract=false`).
fn range_clone_or_extract(
    rt: &mut JsRuntime,
    idx: usize,
    extract: bool,
) -> Result<NodeId, JsVal> {
    let Some(r) = rt.ranges.get(idx).cloned() else {
        return Err(rt.throw_str("TypeError: invalid range index"));
    };
    if !rt.doc.contains(r.start_container) || !rt.doc.contains(r.end_container) {
        return Err(rt.throw_str("TypeError: range endpoints are detached"));
    }
    let owner = if matches!(rt.doc.nodes[r.start_container.0].kind, NodeKind::Document) {
        r.start_container
    } else {
        rt.doc.nodes[r.start_container.0].owner_doc
    };
    let frag = rt.doc.create_fragment();
    rt.doc.nodes[frag.0].owner_doc = owner;

    if r.start_container == r.end_container && r.start_offset == r.end_offset {
        return Ok(frag);
    }

    let original_start = r.start_container;
    let original_start_off = r.start_offset;
    let original_end = r.end_container;
    let original_end_off = r.end_offset;

    // Case 1: start and end in the same Text/Comment node
    if original_start == original_end {
        match rt.doc.nodes[original_start.0].kind.clone() {
            NodeKind::Text(t) => {
                let sub = utf16_slice(&t, original_start_off, original_end_off);
                let clone_t = if rt.doc.is_cdata(original_start) {
                    rt.doc.create_cdata_section(&sub)
                } else {
                    rt.doc.create_text(&sub)
                };
                rt.doc.nodes[clone_t.0].owner_doc = owner;
                rt.doc.append_child(frag, clone_t);
                if extract {
                    let remaining = format!(
                        "{}{}",
                        utf16_slice(&t, 0, original_start_off),
                        utf16_slice(&t, original_end_off, usize::MAX)
                    );
                    if let NodeKind::Text(dst) = &mut rt.doc.nodes[original_start.0].kind {
                        *dst = remaining;
                    }
                    // Layout (and incremental reuse) must see the edit: the
                    // string replacement bypasses the usual mutation helpers.
                    rt.doc.mark_tree_mutated(original_start);
                    rt.ranges[idx].end_offset = original_start_off;
                    rt.dom_mutated = true;
                }
                return Ok(frag);
            }
            NodeKind::Comment(c) => {
                let sub = utf16_slice(&c, original_start_off, original_end_off);
                let clone_c =
                    if let Some(target) = rt.doc.pi_target(original_start).map(str::to_owned) {
                        rt.doc.create_processing_instruction(&target, &sub)
                    } else {
                        rt.doc.create_comment(&sub)
                    };
                rt.doc.nodes[clone_c.0].owner_doc = owner;
                rt.doc.append_child(frag, clone_c);
                if extract {
                    let remaining = format!(
                        "{}{}",
                        utf16_slice(&c, 0, original_start_off),
                        utf16_slice(&c, original_end_off, usize::MAX)
                    );
                    if let NodeKind::Comment(dst) = &mut rt.doc.nodes[original_start.0].kind {
                        *dst = remaining;
                    }
                    rt.ranges[idx].end_offset = original_start_off;
                    rt.dom_mutated = true;
                }
                return Ok(frag);
            }
            _ => {
                let kids = rt.doc.children(original_start);
                let end_i = original_end_off.min(kids.len());
                for &child in &kids[original_start_off.min(end_i)..end_i] {
                    if extract {
                        crate::realms::detach_subtree(rt, child);
                        rt.doc.append_child(frag, child);
                    } else {
                        let cl = rt.doc.clone_node(child, true);
                        rt.doc.append_child(frag, cl);
                    }
                }
                if extract {
                    rt.ranges[idx].end_offset = original_start_off;
                    rt.dom_mutated = true;
                }
                return Ok(frag);
            }
        }
    }

    let common = common_ancestor(&rt.doc, original_start, original_end);

    // Find first partially contained child (ancestor of start whose parent is `common`)
    let first_partial = if is_inclusive_ancestor(&rt.doc, original_start, original_end) {
        None
    } else {
        let mut cur = original_start;
        while let Some(p) = rt.doc.nodes[cur.0].parent {
            if p == common {
                break;
            }
            cur = p;
        }
        if rt.doc.nodes[cur.0].parent == Some(common) {
            Some(cur)
        } else {
            None
        }
    };

    // Find last partially contained child (ancestor of end whose parent is `common`)
    let last_partial = if is_inclusive_ancestor(&rt.doc, original_end, original_start) {
        None
    } else {
        let mut cur = original_end;
        while let Some(p) = rt.doc.nodes[cur.0].parent {
            if p == common {
                break;
            }
            cur = p;
        }
        if rt.doc.nodes[cur.0].parent == Some(common) {
            Some(cur)
        } else {
            None
        }
    };

    // Snapshot all direct children of `common` that are fully contained between start and end
    let common_kids = rt.doc.children(common);
    let mut contained_children = Vec::new();
    for &c in &common_kids {
        if Some(c) == first_partial || Some(c) == last_partial {
            continue;
        }
        let Some((_, ci)) = child_index_in_parent(&rt.doc, c) else {
            continue;
        };
        let after_start =
            compare_points(&rt.doc, original_start, original_start_off, common, ci)
                .is_some_and(|cmp| cmp <= 0);
        let before_end =
            compare_points(&rt.doc, common, ci + 1, original_end, original_end_off)
                .is_some_and(|cmp| cmp <= 0);
        if after_start && before_end {
            contained_children.push(c);
        }
    }

    // Compute collapse point for `extract`
    let (new_node, new_off) = if is_inclusive_ancestor(&rt.doc, original_start, original_end) {
        (original_start, original_start_off)
    } else {
        let mut ref_node = original_start;
        while let Some(p) = rt.doc.nodes[ref_node.0].parent {
            if is_inclusive_ancestor(&rt.doc, p, original_end) {
                break;
            }
            ref_node = p;
        }
        if let Some((p, ci)) = child_index_in_parent(&rt.doc, ref_node) {
            (p, ci + 1)
        } else {
            (common, 0)
        }
    };

    // 1. Handle `first_partial` (shallow-clone chain down to `original_start`, extract/clone right half)
    if let Some(fp) = first_partial {
        match rt.doc.nodes[fp.0].kind.clone() {
            NodeKind::Text(t) => {
                let sub = utf16_slice(&t, original_start_off, usize::MAX);
                let ct = if rt.doc.is_cdata(fp) {
                    rt.doc.create_cdata_section(&sub)
                } else {
                    rt.doc.create_text(&sub)
                };
                rt.doc.nodes[ct.0].owner_doc = owner;
                rt.doc.append_child(frag, ct);
                if extract {
                    if let NodeKind::Text(dst) = &mut rt.doc.nodes[fp.0].kind {
                        *dst = utf16_slice(&t, 0, original_start_off);
                    }
                    rt.doc.mark_tree_mutated(fp);
                }
            }
            NodeKind::Comment(c) => {
                let sub = utf16_slice(&c, original_start_off, usize::MAX);
                let cc = if let Some(target) = rt.doc.pi_target(fp).map(str::to_owned) {
                    rt.doc.create_processing_instruction(&target, &sub)
                } else {
                    rt.doc.create_comment(&sub)
                };
                rt.doc.nodes[cc.0].owner_doc = owner;
                rt.doc.append_child(frag, cc);
                if extract
                    && let NodeKind::Comment(dst) = &mut rt.doc.nodes[fp.0].kind
                {
                    *dst = utf16_slice(&c, 0, original_start_off);
                }
            }
            _ => {
                let fp_clone = rt.doc.clone_node(fp, false);
                rt.doc.append_child(frag, fp_clone);
                let fp_len = node_length(&rt.doc, fp);
                let sub_idx = alloc_range(
                    rt,
                    RangeState::new(original_start, original_start_off, fp, fp_len),
                );
                let sub_frag = range_clone_or_extract(rt, sub_idx, extract);
                release_range(rt, sub_idx);
                let sub_frag = sub_frag?;
                for c in rt.doc.children(sub_frag) {
                    rt.doc.append_child(fp_clone, c);
                }
            }
        }
    }

    // 2. Move or clone all fully contained children of `common`
    for c in contained_children {
        if extract {
            crate::realms::detach_subtree(rt, c);
            rt.doc.append_child(frag, c);
        } else {
            let cl = rt.doc.clone_node(c, true);
            rt.doc.append_child(frag, cl);
        }
    }

    // 3. Handle `last_partial` (shallow-clone chain down to `original_end`, extract/clone left half)
    if let Some(lp) = last_partial {
        match rt.doc.nodes[lp.0].kind.clone() {
            NodeKind::Text(t) => {
                let sub = utf16_slice(&t, 0, original_end_off);
                let ct = if rt.doc.is_cdata(lp) {
                    rt.doc.create_cdata_section(&sub)
                } else {
                    rt.doc.create_text(&sub)
                };
                rt.doc.nodes[ct.0].owner_doc = owner;
                rt.doc.append_child(frag, ct);
                if extract {
                    if let NodeKind::Text(dst) = &mut rt.doc.nodes[lp.0].kind {
                        *dst = utf16_slice(&t, original_end_off, usize::MAX);
                    }
                    rt.doc.mark_tree_mutated(lp);
                }
            }
            NodeKind::Comment(c) => {
                let sub = utf16_slice(&c, 0, original_end_off);
                let cc = if let Some(target) = rt.doc.pi_target(lp).map(str::to_owned) {
                    rt.doc.create_processing_instruction(&target, &sub)
                } else {
                    rt.doc.create_comment(&sub)
                };
                rt.doc.nodes[cc.0].owner_doc = owner;
                rt.doc.append_child(frag, cc);
                if extract
                    && let NodeKind::Comment(dst) = &mut rt.doc.nodes[lp.0].kind
                {
                    *dst = utf16_slice(&c, original_end_off, usize::MAX);
                }
            }
            _ => {
                let lp_clone = rt.doc.clone_node(lp, false);
                rt.doc.append_child(frag, lp_clone);
                let sub_idx = alloc_range(
                    rt,
                    RangeState::new(lp, 0, original_end, original_end_off),
                );
                let sub_frag = range_clone_or_extract(rt, sub_idx, extract);
                release_range(rt, sub_idx);
                let sub_frag = sub_frag?;
                for c in rt.doc.children(sub_frag) {
                    rt.doc.append_child(lp_clone, c);
                }
            }
        }
    }

    if extract {
        rt.ranges[idx] = RangeState::new(new_node, new_off, new_node, new_off);
        rt.dom_mutated = true;
    }

    Ok(frag)
}

/// Clone the contents of a live range into a detached fragment (used by
/// clipboard `text/html` extraction and editing helpers).
pub(crate) fn clone_range_fragment(rt: &mut JsRuntime, idx: usize) -> Result<NodeId, JsVal> {
    range_clone_or_extract(rt, idx, false)
}

/// Extract (delete) the contents of a live range with the same live-range
/// notifications as `Range.deleteContents()`.
pub(crate) fn delete_range_contents(rt: &mut JsRuntime, idx: usize) -> Result<(), JsVal> {
    let Some(before) = rt.ranges.get(idx).cloned() else {
        return Err(rt.throw_str("TypeError: invalid range index"));
    };
    let _ = range_clone_or_extract(rt, idx, true)?;
    if rt.ranges[idx] != before {
        crate::selection::notify_range_changed(rt, idx);
    }
    rt.dom_mutated = true;
    Ok(())
}

/// Insert a node at a live range's start boundary with Range.insertNode
/// splitting semantics and live-range notifications.
pub(crate) fn insert_node_at_range(
    rt: &mut JsRuntime,
    idx: usize,
    node: NodeId,
) -> Result<(), JsVal> {
    let before = rt.ranges[idx].clone();
    range_insert_node(rt, idx, node)?;
    if rt.ranges[idx] != before {
        crate::selection::notify_range_changed(rt, idx);
    }
    rt.dom_mutated = true;
    Ok(())
}

#[cfg(test)]
mod range_temp_tests {
    use super::*;
    use crate::JsRuntime;
    use ferrum_html::{NodeId, parse_html};
    use ferrum_net::{HttpClient, Url};

    fn eval(rt: &mut JsRuntime, src: &str) -> String {
        let v = rt.eval_script(src).expect("script should succeed");
        rt.val_to_string(&v)
    }

    #[test]
    fn clone_and_delete_range_temporaries_are_released_and_errors_do_not_leak() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<!doctype html><body><div id="host"><p id="p">Hello <b id="b">big</b> world</p></div><div id="host2"><p id="p2">Second <i>part</i></p></div></body>"#,
            ),
            Url::parse("https://example.test/page.html").unwrap(),
            HttpClient::new(),
        );
        eval(
            &mut rt,
            r#"
            window.r = document.createRange();
            const t = document.getElementById('p').firstChild;
            const t2 = document.getElementById('p2').firstChild;
            r.setStart(t, 2);
            r.setEnd(t2, 3);
            "#,
        );
        let baseline = rt.ranges.len();
        assert_eq!(
            eval(&mut rt, "r.cloneContents().textContent"),
            "llo big worldSec"
        );
        assert_eq!(
            rt.ranges.len(),
            baseline,
            "cloneContents leaked temporary RangeState entries"
        );
        assert_eq!(
            eval(&mut rt, "r.extractContents().textContent"),
            "llo big worldSec"
        );
        assert_eq!(
            rt.ranges.len(),
            baseline,
            "extractContents leaked temporary RangeState entries"
        );
        assert_eq!(eval(&mut rt, "r.deleteContents(); 1"), "1");
        assert_eq!(
            rt.ranges.len(),
            baseline,
            "deleteContents leaked temporary RangeState entries"
        );

        // Valid single-node text range: temporary list stays untouched.
        eval(
            &mut rt,
            r#"
            window.p = document.getElementById('p');
            p.textContent = 'Hello world';
            r.setStart(p.firstChild, 0);
            r.setEnd(p.firstChild, 5);
            "#,
        );
        let baseline = rt.ranges.len();
        assert_eq!(eval(&mut rt, "r.cloneContents().textContent"), "Hello");
        assert_eq!(eval(&mut rt, "p.textContent"), "Hello world");
        assert_eq!(eval(&mut rt, "r.deleteContents(); p.textContent"), " world");
        assert_eq!(rt.ranges.len(), baseline);

        // Error branches return Err without appending or truncating unrelated
        // live range entries: out-of-bounds index and invalid/detached nodes.
        assert!(clone_range_fragment(&mut rt, 99).is_err());
        assert!(delete_range_contents(&mut rt, 99).is_err());
        assert_eq!(rt.ranges.len(), baseline);
        rt.ranges.push(RangeState::new(
            NodeId(usize::MAX),
            0,
            NodeId(usize::MAX),
            0,
        ));
        let stale = rt.ranges.len() - 1;
        assert!(clone_range_fragment(&mut rt, stale).is_err());
        assert!(delete_range_contents(&mut rt, stale).is_err());
        assert_eq!(
            rt.ranges.len(),
            stale + 1,
            "failed clone/delete must not append temporaries"
        );
        assert_eq!(rt.ranges[stale].start_container, NodeId(usize::MAX));
        rt.ranges.truncate(baseline);
        assert_eq!(rt.ranges.len(), baseline);
    }
}
