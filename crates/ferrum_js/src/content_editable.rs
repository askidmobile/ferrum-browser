//! Native editing for `contenteditable` editing hosts and `designMode`.
//!
//! The host-side input pipeline calls these helpers for printable text,
//! deletion, Enter and caret movement. Selection state lives in the document's
//! live `Selection` (backed by `JsRuntime::ranges`), and DOM changes go through
//! the same CharacterData / child-list hooks as script-driven edits so live
//! ranges, mirror documents and mutation observers stay in sync.

use crate::character_data::replace_data_with_mirror;
use crate::dom_traversal_range::{
    compare_points, notify_dom_post_insert, notify_dom_pre_remove, utf16_slice,
};
use crate::selection;
use crate::vm::JsRuntime;
use crate::web_apis::{
    DomEventInit, dispatch_dom_event, is_content_editable, process_connected_nodes,
};
use ferrum_html::{Namespace, NodeId, NodeKind};
use ferrum_net::unicode::breaks::{next_grapheme, previous_grapheme, word_position};
use ferrum_platform::{Key, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub node: NodeId,
    pub offset: usize,
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn utf16_to_byte(s: &str, offset: usize) -> usize {
    let mut units = 0usize;
    for (byte, ch) in s.char_indices() {
        if units >= offset {
            return byte;
        }
        units += ch.len_utf16();
    }
    s.len()
}

fn byte_to_utf16(s: &str, byte: usize) -> usize {
    let mut byte = byte.min(s.len());
    while byte > 0 && !s.is_char_boundary(byte) {
        byte -= 1;
    }
    s[..byte].encode_utf16().count()
}

fn next_cluster(text: &str, offset: usize) -> usize {
    let byte = utf16_to_byte(text, offset);
    let next = next_grapheme(text, byte);
    byte_to_utf16(text, next).max(offset + 1)
}

fn prev_cluster(text: &str, offset: usize) -> usize {
    let byte = utf16_to_byte(text, offset);
    let prev = previous_grapheme(text, byte);
    byte_to_utf16(text, prev).min(offset.saturating_sub(1))
}

fn next_word(text: &str, offset: usize) -> usize {
    let byte = utf16_to_byte(text, offset);
    let next = word_position(text, byte, true);
    if next > byte {
        byte_to_utf16(text, next).max(offset + 1)
    } else {
        next_cluster(text, offset)
    }
}

fn prev_word(text: &str, offset: usize) -> usize {
    let byte = utf16_to_byte(text, offset);
    let prev = word_position(text, byte, false);
    if prev < byte {
        byte_to_utf16(text, prev).min(offset.saturating_sub(1))
    } else {
        prev_cluster(text, offset)
    }
}

fn design_mode_on(rt: &JsRuntime, doc_root: NodeId) -> bool {
    rt.design_mode_docs.get(&doc_root).copied().unwrap_or(false)
}

fn kind_is_text(rt: &JsRuntime, node: NodeId) -> bool {
    matches!(
        rt.doc.nodes.get(node.0).map(|n| &n.kind),
        Some(NodeKind::Text(_))
    )
}

fn kind_is_element(rt: &JsRuntime, node: NodeId) -> bool {
    matches!(
        rt.doc.nodes.get(node.0).map(|n| &n.kind),
        Some(NodeKind::Element(_))
    )
}

fn text_owned(rt: &JsRuntime, node: NodeId) -> Option<String> {
    match rt.doc.nodes.get(node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => Some(t.clone()),
        _ => None,
    }
}

fn text_len(rt: &JsRuntime, node: NodeId) -> usize {
    text_owned(rt, node).map_or(0, |t| utf16_len(&t))
}

fn is_br(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc
        .as_element(node)
        .is_some_and(|el| el.tag_name == "br")
}

fn is_form_control_tag(tag: &str) -> bool {
    matches!(tag, "input" | "textarea" | "select" | "button")
}

fn is_form_control(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc
        .as_element(node)
        .is_some_and(|el| is_form_control_tag(&el.tag_name))
}

fn is_skipped_subtree(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc.as_element(node).is_some_and(|el| {
        matches!(
            el.tag_name.as_str(),
            "script" | "style" | "template" | "noscript" | "input" | "textarea" | "select"
                | "button"
        )
    })
}

fn parent_of(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    rt.doc.nodes.get(node.0).and_then(|n| n.parent)
}

fn child_index(rt: &JsRuntime, parent: NodeId, child: NodeId) -> Option<usize> {
    rt.doc
        .children(parent)
        .iter()
        .position(|&c| c == child)
}

/// True when `node` is an HTML editing host: the outermost element whose
/// `contenteditable` attribute is in the true/plaintext-only state, or the
/// body element when the document is in design mode.
pub fn is_editing_host(rt: &JsRuntime, nid: NodeId) -> bool {
    let Some(el) = rt.doc.as_element(nid) else {
        return false;
    };
    if el.namespace != Namespace::Html || is_form_control_tag(&el.tag_name) {
        return false;
    }
    let doc_root = rt.doc.tree_root(nid);
    if design_mode_on(rt, doc_root) {
        return rt.doc.body() == Some(nid)
            || (rt.doc.body().is_none() && rt.doc.document_element() == Some(nid));
    }
    if !is_content_editable(rt, nid) {
        return false;
    }
    let parent = rt.doc.nodes.get(nid.0).and_then(|n| n.parent);
    match parent {
        Some(p) if rt.doc.as_element(p).is_some() => !is_content_editable(rt, p),
        _ => true,
    }
}

/// Returns the editing host that owns `node`, if it is inside editable content.
pub fn editing_host(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    if !rt.doc.contains(node) || is_form_control(rt, node) {
        return None;
    }
    let doc_root = rt.doc.tree_root(node);
    if design_mode_on(rt, doc_root) {
        return rt.doc.body().or_else(|| rt.doc.document_element());
    }
    let mut cur = Some(node);
    let mut host = None;
    let mut hops = 0usize;
    while let Some(id) = cur {
        hops += 1;
        if hops > 4096 {
            break;
        }
        let Some(n) = rt.doc.nodes.get(id.0) else {
            break;
        };
        match &n.kind {
            NodeKind::Document | NodeKind::DocumentFragment => break,
            NodeKind::Element(_) => {
                if is_form_control(rt, id) {
                    return None;
                }
                if is_content_editable(rt, id) {
                    host = Some(id);
                } else if host.is_some() {
                    break;
                } else {
                    return None;
                }
            }
            _ => {}
        }
        cur = n.parent;
    }
    host
}

fn is_plaintext_only(rt: &JsRuntime, host: NodeId) -> bool {
    rt.doc
        .as_element(host)
        .and_then(|el| el.get_attr("contenteditable"))
        .is_some_and(|v| v.eq_ignore_ascii_case("plaintext-only"))
}

fn host_contains(rt: &JsRuntime, host: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    let mut hops = 0usize;
    while let Some(id) = cur {
        hops += 1;
        if hops > 4096 {
            return false;
        }
        if id == host {
            return true;
        }
        let Some(n) = rt.doc.nodes.get(id.0) else {
            return false;
        };
        match &n.kind {
            NodeKind::Document | NodeKind::DocumentFragment => return false,
            _ => {}
        }
        cur = n.parent;
    }
    false
}

fn position_editable(rt: &JsRuntime, host: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    let mut hops = 0usize;
    while let Some(id) = cur {
        hops += 1;
        if hops > 4096 {
            return false;
        }
        if id == host {
            return true;
        }
        let Some(n) = rt.doc.nodes.get(id.0) else {
            return false;
        };
        match &n.kind {
            NodeKind::Element(_) => {
                if is_form_control(rt, id) || !is_content_editable(rt, id) {
                    return false;
                }
            }
            NodeKind::Document | NodeKind::DocumentFragment => return false,
            _ => {}
        }
        cur = n.parent;
    }
    false
}

fn valid_point(rt: &JsRuntime, p: Point) -> bool {
    match rt.doc.nodes.get(p.node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => p.offset <= utf16_len(t),
        Some(NodeKind::Element(_)) | Some(NodeKind::Document) | Some(NodeKind::DocumentFragment) => {
            p.offset <= rt.doc.children(p.node).len()
        }
        Some(NodeKind::Doctype(_)) | Some(NodeKind::Comment(_)) | None => false,
    }
}

fn clamp_point(rt: &JsRuntime, p: Point) -> Point {
    let max = match rt.doc.nodes.get(p.node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => utf16_len(t),
        Some(NodeKind::Element(_))
        | Some(NodeKind::Document)
        | Some(NodeKind::DocumentFragment) => rt.doc.children(p.node).len(),
        _ => 0,
    };
    Point {
        node: p.node,
        offset: p.offset.min(max),
    }
}

fn first_text_in(rt: &JsRuntime, host: NodeId, root: NodeId) -> Option<NodeId> {
    for child in rt.doc.children(root) {
        if kind_is_text(rt, child) {
            if position_editable(rt, host, child) {
                return Some(child);
            }
            continue;
        }
        if rt.doc.as_element(child).is_some() {
            if is_skipped_subtree(rt, child) {
                continue;
            }
            if !is_content_editable(rt, child) {
                continue;
            }
            if let Some(found) = first_text_in(rt, host, child) {
                return Some(found);
            }
        }
    }
    None
}

fn last_text_in(rt: &JsRuntime, host: NodeId, root: NodeId) -> Option<NodeId> {
    for child in rt.doc.children(root).into_iter().rev() {
        if kind_is_text(rt, child) {
            if position_editable(rt, host, child) {
                return Some(child);
            }
            continue;
        }
        if rt.doc.as_element(child).is_some() {
            if is_skipped_subtree(rt, child) {
                continue;
            }
            if !is_content_editable(rt, child) {
                continue;
            }
            if let Some(found) = last_text_in(rt, host, child) {
                return Some(found);
            }
        }
    }
    None
}

pub fn start_of_host(rt: &JsRuntime, host: NodeId) -> Point {
    if let Some(text) = first_text_in(rt, host, host) {
        Point {
            node: text,
            offset: 0,
        }
    } else {
        Point {
            node: host,
            offset: 0,
        }
    }
}

fn end_of_host(rt: &JsRuntime, host: NodeId) -> Point {
    if let Some(text) = last_text_in(rt, host, host) {
        Point {
            node: text,
            offset: text_len(rt, text),
        }
    } else {
        Point {
            node: host,
            offset: rt.doc.children(host).len(),
        }
    }
}

fn normalize_point(rt: &JsRuntime, host: NodeId, p: Point) -> Point {
    if !host_contains(rt, host, p.node) || !position_editable(rt, host, p.node) {
        return start_of_host(rt, host);
    }
    clamp_point(rt, p)
}

fn current_points(rt: &JsRuntime, host: NodeId) -> Option<(Point, Point)> {
    let doc_root = rt.doc.tree_root(host);
    let (range, _) = selection::doc_selection_state(rt, doc_root)?;
    let start = Point {
        node: range.start_container,
        offset: range.start_offset,
    };
    let end = Point {
        node: range.end_container,
        offset: range.end_offset,
    };
    if !valid_point(rt, start) || !valid_point(rt, end) {
        return None;
    }
    if !host_contains(rt, host, start.node) || !host_contains(rt, host, end.node) {
        return None;
    }
    if !position_editable(rt, host, start.node) || !position_editable(rt, host, end.node) {
        return None;
    }
    Some((clamp_point(rt, start), clamp_point(rt, end)))
}

fn selection_points_or_start(rt: &JsRuntime, host: NodeId) -> (Point, Point) {
    if let Some((mut start, mut end)) = current_points(rt, host) {
        if let Some(cmp) = compare_points(&rt.doc, start.node, start.offset, end.node, end.offset)
            && cmp > 0
        {
            std::mem::swap(&mut start, &mut end);
        }
        (start, end)
    } else {
        let p = start_of_host(rt, host);
        (p, p)
    }
}

fn set_caret_collapsed(rt: &mut JsRuntime, host: NodeId, point: Point) {
    let p = normalize_point(rt, host, point);
    let doc_root = rt.doc.tree_root(host);
    selection::set_doc_selection_collapsed(rt, doc_root, p.node, p.offset);
}

fn set_selection_directed(rt: &mut JsRuntime, host: NodeId, anchor: Point, focus: Point) {
    let a = normalize_point(rt, host, anchor);
    let f = normalize_point(rt, host, focus);
    let doc_root = rt.doc.tree_root(host);
    selection::set_doc_selection_directed(rt, doc_root, (a.node, a.offset), (f.node, f.offset));
}

/// Ensures the document selection has a usable caret inside `host` when it is
/// focused. Existing selections inside editable content are preserved.
pub(crate) fn ensure_caret_in_host(rt: &mut JsRuntime, host: NodeId) {
    if !is_editing_host(rt, host) {
        return;
    }
    if current_points(rt, host).is_some() {
        return;
    }
    let p = start_of_host(rt, host);
    set_caret_collapsed(rt, host, p);
}

/// Places the caret at the start of `host`'s editable content.
pub fn select_start(rt: &mut JsRuntime, host: NodeId) {
    if !is_editing_host(rt, host) {
        return;
    }
    let p = start_of_host(rt, host);
    set_caret_collapsed(rt, host, p);
}

/// Places the caret (or extends the selection) inside `host`.
pub fn place_caret(
    rt: &mut JsRuntime,
    host: NodeId,
    pos: Option<(NodeId, usize)>,
    extend: bool,
) -> bool {
    if !is_editing_host(rt, host) {
        return false;
    }
    let target = match pos {
        Some((node, offset)) => normalize_point(rt, host, Point { node, offset }),
        None => start_of_host(rt, host),
    };
    let doc_root = rt.doc.tree_root(host);
    if extend
        && let Some(((an, ao), _)) = selection::doc_selection_anchor_focus(rt, doc_root)
    {
        set_selection_directed(rt, host, Point { node: an, offset: ao }, target);
    } else {
        set_caret_collapsed(rt, host, target);
    }
    true
}

fn select_all(rt: &mut JsRuntime, host: NodeId) {
    let len = rt.doc.children(host).len();
    let doc_root = rt.doc.tree_root(host);
    selection::set_doc_selection_directed(rt, doc_root, (host, 0), (host, len));
}

fn detach_node(rt: &mut JsRuntime, node: NodeId) {
    if rt
        .doc
        .nodes
        .get(node.0)
        .and_then(|n| n.parent)
        .is_none()
    {
        return;
    }
    crate::frames::live::detach_in_mirror(rt, node);
    notify_dom_pre_remove(rt, node);
    rt.doc.detach(node);
    rt.dom_mutated = true;
}

fn insert_node_at(rt: &mut JsRuntime, parent: NodeId, new_node: NodeId, before: Option<NodeId>) {
    let owner = rt
        .doc
        .nodes
        .get(parent.0)
        .map(|n| n.owner_doc)
        .unwrap_or(rt.doc.root());
    if rt
        .doc
        .nodes
        .get(new_node.0)
        .is_some_and(|n| n.owner_doc != owner)
    {
        rt.doc.set_subtree_owner_doc(new_node, owner);
    }
    let children = rt.doc.children(parent);
    let index = children
        .iter()
        .position(|&c| Some(c) == before)
        .unwrap_or(children.len());
    rt.doc.mutations.begin_children(parent);
    rt.doc.insert_before(parent, new_node, before);
    notify_dom_post_insert(rt, parent, index);
    rt.doc.end_children(parent);
    if rt.frames.has_mirror(owner) {
        crate::frames::live::insert_batch_into_mirror(rt, parent, &[new_node], before);
    }
    process_connected_nodes(rt, new_node);
    rt.dom_mutated = true;
}

fn make_text(rt: &mut JsRuntime, text: &str) -> NodeId {
    rt.doc.create_text(text)
}

fn make_br(rt: &mut JsRuntime) -> NodeId {
    rt.doc
        .create_element("br", Namespace::Html, Vec::new())
}

fn insert_text_at(rt: &mut JsRuntime, host: NodeId, point: Point, text: &str) -> Option<Point> {
    if text.is_empty() {
        return Some(point);
    }
    if kind_is_text(rt, point.node) {
        replace_data_with_mirror(rt, point.node, point.offset, 0, text).ok()?;
        rt.dom_mutated = true;
        return Some(Point {
            node: point.node,
            offset: point.offset + utf16_len(text),
        });
    }
    if kind_is_element(rt, point.node)
        || matches!(
            rt.doc.nodes.get(point.node.0).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        )
    {
        let children = rt.doc.children(point.node);
        let off = point.offset.min(children.len());
        if off < children.len()
            && kind_is_text(rt, children[off])
            && position_editable(rt, host, children[off])
        {
            let target = children[off];
            replace_data_with_mirror(rt, target, 0, 0, text).ok()?;
            rt.dom_mutated = true;
            return Some(Point {
                node: target,
                offset: utf16_len(text),
            });
        }
        if off > 0 {
            let prev = children[off - 1];
            if kind_is_text(rt, prev) && position_editable(rt, host, prev) {
                let len = text_len(rt, prev);
                replace_data_with_mirror(rt, prev, len, 0, text).ok()?;
                rt.dom_mutated = true;
                return Some(Point {
                    node: prev,
                    offset: len + utf16_len(text),
                });
            }
        }
        let new_node = make_text(rt, text);
        let before = children.get(off).copied();
        insert_node_at(rt, point.node, new_node, before);
        Some(Point {
            node: new_node,
            offset: utf16_len(text),
        })
    } else {
        None
    }
}

fn lca_node(rt: &JsRuntime, a: NodeId, b: NodeId) -> NodeId {
    let mut path = Vec::new();
    let mut cur = Some(a);
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        path.push(id);
        cur = parent_of(rt, id);
    }
    let mut cur = Some(b);
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        if path.contains(&id) {
            return id;
        }
        cur = parent_of(rt, id);
    }
    a
}

fn child_of_ancestor(rt: &JsRuntime, anc: NodeId, mut node: NodeId) -> Option<NodeId> {
    for _ in 0..4096 {
        let parent = parent_of(rt, node)?;
        if parent == anc {
            return Some(node);
        }
        if parent == node {
            return None;
        }
        node = parent;
    }
    None
}

/// Removes the content of `start.node` from `start.offset` onwards and every
/// following sibling along the path up to (excluding) `root`.
fn delete_tail_from_point(rt: &mut JsRuntime, root: NodeId, start: Point) {
    if kind_is_text(rt, start.node) {
        let len = text_len(rt, start.node);
        if start.offset < len {
            let _ = replace_data_with_mirror(
                rt,
                start.node,
                start.offset,
                len - start.offset,
                "",
            );
        }
    } else if kind_is_element(rt, start.node) {
        let kids = rt.doc.children(start.node);
        for child in kids.into_iter().skip(start.offset) {
            detach_node(rt, child);
        }
    }
    let mut cur = start.node;
    for _ in 0..4096 {
        if cur == root {
            break;
        }
        let Some(parent) = parent_of(rt, cur) else {
            break;
        };
        let mut next = rt.doc.nodes.get(cur.0).and_then(|n| n.next_sibling);
        while let Some(sib) = next {
            let next_next = rt.doc.nodes.get(sib.0).and_then(|n| n.next_sibling);
            detach_node(rt, sib);
            next = next_next;
        }
        cur = parent;
    }
}

/// Removes the content of `end.node` before `end.offset` and every preceding
/// sibling along the path up to (excluding) `root`.
fn delete_head_to_point(rt: &mut JsRuntime, root: NodeId, end: Point) {
    if kind_is_text(rt, end.node) {
        if end.offset > 0 {
            let _ = replace_data_with_mirror(rt, end.node, 0, end.offset, "");
        }
    } else if kind_is_element(rt, end.node) {
        let kids = rt.doc.children(end.node);
        for child in kids.into_iter().take(end.offset) {
            detach_node(rt, child);
        }
    }
    let mut cur = end.node;
    for _ in 0..4096 {
        if cur == root {
            break;
        }
        let Some(parent) = parent_of(rt, cur) else {
            break;
        };
        let mut prev = rt.doc.nodes.get(cur.0).and_then(|n| n.prev_sibling);
        while let Some(sib) = prev {
            let prev_prev = rt.doc.nodes.get(sib.0).and_then(|n| n.prev_sibling);
            detach_node(rt, sib);
            prev = prev_prev;
        }
        cur = parent;
    }
}

/// Deletes the content between `start` and `end` and returns the collapse point.
fn delete_between(rt: &mut JsRuntime, _host: NodeId, start: Point, end: Point) -> Point {
    if start.node == end.node {
        if kind_is_text(rt, start.node) {
            if end.offset > start.offset {
                let _ = replace_data_with_mirror(
                    rt,
                    start.node,
                    start.offset,
                    end.offset - start.offset,
                    "",
                );
            }
        } else if kind_is_element(rt, start.node) {
            let kids = rt.doc.children(start.node);
            for child in kids
                .into_iter()
                .skip(start.offset)
                .take(end.offset.saturating_sub(start.offset))
            {
                detach_node(rt, child);
            }
        }
        return start;
    }
    let lca = lca_node(rt, start.node, end.node);
    if start.node == lca {
        let Some(end_child) = child_of_ancestor(rt, lca, end.node) else {
            return start;
        };
        let kids = rt.doc.children(lca);
        let Some(end_idx) = kids.iter().position(|&c| c == end_child) else {
            return start;
        };
        let start_idx = start.offset.min(kids.len());
        for child in kids
            .into_iter()
            .skip(start_idx)
            .take(end_idx.saturating_sub(start_idx))
        {
            detach_node(rt, child);
        }
        delete_head_to_point(rt, end_child, end);
        let collapse = start_idx.min(rt.doc.children(lca).len());
        return Point {
            node: lca,
            offset: collapse,
        };
    }
    if end.node == lca {
        let Some(start_child) = child_of_ancestor(rt, lca, start.node) else {
            return start;
        };
        let kids = rt.doc.children(lca);
        let Some(start_idx) = kids.iter().position(|&c| c == start_child) else {
            return start;
        };
        delete_tail_from_point(rt, start_child, start);
        let kids = rt.doc.children(lca);
        let end_idx = end.offset.min(kids.len());
        for child in kids
            .into_iter()
            .skip(start_idx + 1)
            .take(end_idx.saturating_sub(start_idx + 1))
        {
            detach_node(rt, child);
        }
        return start;
    }
    let Some(start_child) = child_of_ancestor(rt, lca, start.node) else {
        return start;
    };
    let Some(end_child) = child_of_ancestor(rt, lca, end.node) else {
        return start;
    };
    delete_tail_from_point(rt, start_child, start);
    delete_head_to_point(rt, end_child, end);
    let kids = rt.doc.children(lca);
    let start_idx = kids.iter().position(|&c| c == start_child);
    let end_idx = kids.iter().position(|&c| c == end_child);
    if let (Some(si), Some(ei)) = (start_idx, end_idx)
        && ei > si + 1
    {
        for child in kids.into_iter().skip(si + 1).take(ei - si - 1) {
            detach_node(rt, child);
        }
    }
    start
}

fn rightmost_leaf(rt: &JsRuntime, _host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = node;
    for _ in 0..4096 {
        let mut child = rt.doc.nodes.get(cur.0).and_then(|n| n.last_child);
        let mut chosen = None;
        while let Some(c) = child {
            let skip = is_skipped_subtree(rt, c) || !is_content_editable(rt, c);
            if skip {
                child = rt.doc.nodes.get(c.0).and_then(|n| n.prev_sibling);
                continue;
            }
            chosen = Some(c);
            break;
        }
        match chosen {
            Some(c) => cur = c,
            None => return Some(cur),
        }
    }
    Some(cur)
}

fn leftmost_leaf(rt: &JsRuntime, _host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = node;
    for _ in 0..4096 {
        let mut child = rt.doc.nodes.get(cur.0).and_then(|n| n.first_child);
        let mut chosen = None;
        while let Some(c) = child {
            let skip = is_skipped_subtree(rt, c) || !is_content_editable(rt, c);
            if skip {
                child = rt.doc.nodes.get(c.0).and_then(|n| n.next_sibling);
                continue;
            }
            chosen = Some(c);
            break;
        }
        match chosen {
            Some(c) => cur = c,
            None => return Some(cur),
        }
    }
    Some(cur)
}

fn previous_leaf(rt: &JsRuntime, host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = node;
    for _ in 0..4096 {
        if let Some(mut prev) = rt.doc.nodes.get(cur.0).and_then(|n| n.prev_sibling) {
            loop {
                let skip = is_skipped_subtree(rt, prev) || !is_content_editable(rt, prev);
                if skip {
                    let Some(older) = rt.doc.nodes.get(prev.0).and_then(|n| n.prev_sibling) else {
                        return None;
                    };
                    prev = older;
                    continue;
                }
                break;
            }
            return rightmost_leaf(rt, host, prev);
        }
        let parent = parent_of(rt, cur)?;
        if parent == host {
            return None;
        }
        cur = parent;
    }
    None
}

fn next_leaf(rt: &JsRuntime, host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = node;
    for _ in 0..4096 {
        if let Some(mut next) = rt.doc.nodes.get(cur.0).and_then(|n| n.next_sibling) {
            loop {
                let skip = is_skipped_subtree(rt, next) || !is_content_editable(rt, next);
                if skip {
                    let Some(newer) = rt.doc.nodes.get(next.0).and_then(|n| n.next_sibling) else {
                        return None;
                    };
                    next = newer;
                    continue;
                }
                break;
            }
            return leftmost_leaf(rt, host, next);
        }
        let parent = parent_of(rt, cur)?;
        if parent == host {
            return None;
        }
        cur = parent;
    }
    None
}

fn delete_backward(
    rt: &mut JsRuntime,
    host: NodeId,
    point: Point,
    word: bool,
) -> Option<Point> {
    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        if point.offset > 0 {
            let start = if word {
                prev_word(&text, point.offset)
            } else {
                prev_cluster(&text, point.offset)
            }
            .min(point.offset.saturating_sub(1));
            if start < point.offset {
                let _ = replace_data_with_mirror(rt, point.node, start, point.offset - start, "");
                rt.dom_mutated = true;
                return Some(Point {
                    node: point.node,
                    offset: start,
                });
            }
            return None;
        }
        let cursor = point.node;
        for _ in 0..4096 {
            let Some(prev) = previous_leaf(rt, host, cursor) else {
                return None;
            };
            if kind_is_text(rt, prev) {
                let Some(text) = text_owned(rt, prev) else {
                    return None;
                };
                let len = utf16_len(&text);
                if len > 0 {
                    let start = if word {
                        prev_word(&text, len)
                    } else {
                        prev_cluster(&text, len)
                    }
                    .min(len.saturating_sub(1));
                    if start < len {
                        let _ = replace_data_with_mirror(rt, prev, start, len - start, "");
                        rt.dom_mutated = true;
                        return Some(Point {
                            node: prev,
                            offset: start,
                        });
                    }
                }
                let parent = parent_of(rt, prev)?;
                let idx = child_index(rt, parent, prev).unwrap_or(0);
                detach_node(rt, prev);
                let new_idx = idx.min(rt.doc.children(parent).len());
                return delete_backward(
                    rt,
                    host,
                    Point {
                        node: parent,
                        offset: new_idx,
                    },
                    word,
                );
            }
            if is_br(rt, prev) {
                let parent = parent_of(rt, prev)?;
                let idx = child_index(rt, parent, prev).unwrap_or(0);
                detach_node(rt, prev);
                let new_idx = idx.min(rt.doc.children(parent).len());
                return Some(Point {
                    node: parent,
                    offset: new_idx,
                });
            }
            return None;
        }
        return None;
    }
    if kind_is_element(rt, point.node) {
        let kids = rt.doc.children(point.node);
        let off = point.offset.min(kids.len());
        let prev = off.checked_sub(1).and_then(|i| kids.get(i).copied())?;
        let leaf = rightmost_leaf(rt, host, prev).unwrap_or(prev);
        if kind_is_text(rt, leaf) {
            let text = text_owned(rt, leaf)?;
            let len = utf16_len(&text);
            if len > 0 {
                let start = if word {
                    prev_word(&text, len)
                } else {
                    prev_cluster(&text, len)
                }
                .min(len.saturating_sub(1));
                if start < len {
                    let _ = replace_data_with_mirror(rt, leaf, start, len - start, "");
                    rt.dom_mutated = true;
                    return Some(Point {
                        node: leaf,
                        offset: start,
                    });
                }
            }
            let parent = parent_of(rt, leaf)?;
            let idx = child_index(rt, parent, leaf).unwrap_or(0);
            detach_node(rt, leaf);
            let new_idx = idx.min(rt.doc.children(parent).len());
            return Some(Point {
                node: parent,
                offset: new_idx,
            });
        }
        if is_br(rt, leaf) {
            let parent = parent_of(rt, leaf)?;
            let idx = child_index(rt, parent, leaf).unwrap_or(0);
            detach_node(rt, leaf);
            let new_idx = idx.min(rt.doc.children(parent).len());
            return Some(Point {
                node: parent,
                offset: new_idx,
            });
        }
    }
    None
}

fn delete_forward(
    rt: &mut JsRuntime,
    host: NodeId,
    point: Point,
    word: bool,
) -> Option<Point> {
    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        let len = utf16_len(&text);
        if point.offset < len {
            let end = if word {
                next_word(&text, point.offset)
            } else {
                next_cluster(&text, point.offset)
            }
            .max(point.offset + 1)
            .min(len);
            if end > point.offset {
                let _ = replace_data_with_mirror(rt, point.node, point.offset, end - point.offset, "");
                rt.dom_mutated = true;
            }
            return Some(Point {
                node: point.node,
                offset: point.offset,
            });
        }
        let cursor = point.node;
        for _ in 0..4096 {
            let Some(next) = next_leaf(rt, host, cursor) else {
                return None;
            };
            if kind_is_text(rt, next) {
                let Some(text) = text_owned(rt, next) else {
                    return None;
                };
                let len = utf16_len(&text);
                if len > 0 {
                    let end = if word {
                        next_word(&text, 0)
                    } else {
                        next_cluster(&text, 0)
                    }
                    .max(1)
                    .min(len);
                    let _ = replace_data_with_mirror(rt, next, 0, end, "");
                    rt.dom_mutated = true;
                    return Some(Point {
                        node: next,
                        offset: 0,
                    });
                }
                let parent = parent_of(rt, next)?;
                let idx = child_index(rt, parent, next).unwrap_or(0);
                detach_node(rt, next);
                let new_idx = idx.min(rt.doc.children(parent).len());
                return delete_forward(
                    rt,
                    host,
                    Point {
                        node: parent,
                        offset: new_idx,
                    },
                    word,
                );
            }
            if is_br(rt, next) {
                let parent = parent_of(rt, next)?;
                let idx = child_index(rt, parent, next).unwrap_or(0);
                detach_node(rt, next);
                let _ = idx;
                return Some(point);
            }
            return None;
        }
        return None;
    }
    if kind_is_element(rt, point.node) {
        let kids = rt.doc.children(point.node);
        let off = point.offset.min(kids.len());
        let next = kids.get(off).copied()?;
        let leaf = leftmost_leaf(rt, host, next).unwrap_or(next);
        if kind_is_text(rt, leaf) {
            let text = text_owned(rt, leaf)?;
            let len = utf16_len(&text);
            if len > 0 {
                let end = if word {
                    next_word(&text, 0)
                } else {
                    next_cluster(&text, 0)
                }
                .max(1)
                .min(len);
                let _ = replace_data_with_mirror(rt, leaf, 0, end, "");
                rt.dom_mutated = true;
                return Some(Point {
                    node: leaf,
                    offset: 0,
                });
            }
            let parent = parent_of(rt, leaf)?;
            let idx = child_index(rt, parent, leaf).unwrap_or(0);
            detach_node(rt, leaf);
            let new_idx = idx.min(rt.doc.children(parent).len());
            return Some(Point {
                node: parent,
                offset: new_idx,
            });
        }
        if is_br(rt, leaf) {
            let parent = parent_of(rt, leaf)?;
            let idx = child_index(rt, parent, leaf).unwrap_or(0);
            detach_node(rt, leaf);
            let new_idx = idx.min(rt.doc.children(parent).len());
            return Some(Point {
                node: parent,
                offset: new_idx,
            });
        }
    }
    None
}

fn insert_break_at(rt: &mut JsRuntime, host: NodeId, point: Point) -> Option<Point> {
    if kind_is_text(rt, point.node) {
        let data = text_owned(rt, point.node)?;
        let len = utf16_len(&data);
        let off = point.offset.min(len);
        let right = utf16_slice(&data, off, len);
        if off < len {
            replace_data_with_mirror(rt, point.node, off, len - off, "").ok()?;
            rt.dom_mutated = true;
        }
        let parent = parent_of(rt, point.node).unwrap_or(host);
        let br = make_br(rt);
        let next = rt.doc.nodes.get(point.node.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, parent, br, next);
        let right_node = make_text(rt, &right);
        insert_node_at(rt, parent, right_node, next);
        Some(Point {
            node: right_node,
            offset: 0,
        })
    } else if kind_is_element(rt, point.node) {
        let kids = rt.doc.children(point.node);
        let off = point.offset.min(kids.len());
        let before = kids.get(off).copied();
        let br = make_br(rt);
        insert_node_at(rt, point.node, br, before);
        let after = rt.doc.nodes.get(br.0).and_then(|n| n.next_sibling);
        if let Some(next) = after
            && kind_is_text(rt, next)
            && position_editable(rt, host, next)
        {
            return Some(Point {
                node: next,
                offset: 0,
            });
        }
        let empty = make_text(rt, "");
        insert_node_at(rt, point.node, empty, after);
        Some(Point {
            node: empty,
            offset: 0,
        })
    } else {
        None
    }
}

fn apply_dom_edit(rt: &mut JsRuntime, host: NodeId, kind: &str, insert: &str, word: bool) -> bool {
    let (mut start, mut end) = selection_points_or_start(rt, host);
    if let Some(cmp) = compare_points(&rt.doc, start.node, start.offset, end.node, end.offset)
        && cmp > 0
    {
        std::mem::swap(&mut start, &mut end);
    }
    match kind {
        "insertText" | "insertFromPaste" => {
            let had_selection = start != end;
            let point = if had_selection {
                delete_between(rt, host, start, end)
            } else {
                start
            };
            if insert.is_empty() {
                if had_selection {
                    set_caret_collapsed(rt, host, point);
                }
                return had_selection;
            }
            let Some(caret) = insert_text_at(rt, host, point, insert) else {
                return had_selection;
            };
            set_caret_collapsed(rt, host, caret);
            true
        }
        "deleteContentBackward" | "deleteWordBackward" => {
            if start != end {
                let point = delete_between(rt, host, start, end);
                set_caret_collapsed(rt, host, point);
                true
            } else if let Some(point) =
                delete_backward(rt, host, start, word || kind == "deleteWordBackward")
            {
                set_caret_collapsed(rt, host, point);
                true
            } else {
                false
            }
        }
        "deleteContentForward" | "deleteWordForward" => {
            if start != end {
                let point = delete_between(rt, host, start, end);
                set_caret_collapsed(rt, host, point);
                true
            } else if let Some(point) =
                delete_forward(rt, host, start, word || kind == "deleteWordForward")
            {
                set_caret_collapsed(rt, host, point);
                true
            } else {
                false
            }
        }
        "insertLineBreak" | "insertParagraph" => {
            let had_selection = start != end;
            let point = if had_selection {
                delete_between(rt, host, start, end)
            } else {
                start
            };
            let Some(caret) = insert_break_at(rt, host, point) else {
                return had_selection;
            };
            set_caret_collapsed(rt, host, caret);
            true
        }
        _ => false,
    }
}

/// Dispatches a trusted `beforeinput`, applies the edit when not cancelled and
/// dispatches the matching `input` event. Returns `true` when the DOM changed.
pub fn apply_input(
    rt: &mut JsRuntime,
    host: NodeId,
    kind: &str,
    insert: &str,
    word: bool,
) -> bool {
    if !is_editing_host(rt, host) {
        return false;
    }
    let data = match kind {
        "insertText" | "insertFromPaste" => Some(insert.to_owned()),
        _ => None,
    };
    let canceled = dispatch_dom_event(
        rt,
        Some(host),
        DomEventInit {
            event_type: "beforeinput".into(),
            input_type: kind.into(),
            data: data.clone(),
            bubbles: true,
            cancelable: true,
            ..Default::default()
        },
    );
    if canceled {
        return false;
    }
    let focus_ok = rt
        .focused_node
        .is_some_and(|f| f == host || editing_host(rt, f) == Some(host));
    if !focus_ok {
        return false;
    }
    let changed = apply_dom_edit(rt, host, kind, insert, word);
    if changed {
        rt.doc.mark_tree_mutated(host);
        rt.dom_mutated = true;
        rt.view.invalidate();
        dispatch_dom_event(
            rt,
            Some(host),
            DomEventInit {
                event_type: "input".into(),
                input_type: kind.into(),
                data,
                bubbles: true,
                cancelable: false,
                ..Default::default()
            },
        );
    }
    changed
}

fn move_point(rt: &JsRuntime, host: NodeId, point: Point, right: bool, word: bool) -> Point {
    let p = normalize_point(rt, host, point);
    if kind_is_text(rt, p.node) {
        let Some(text) = text_owned(rt, p.node) else {
            return p;
        };
        let len = utf16_len(&text);
        let off = p.offset.min(len);
        if right {
            if off < len {
                let next = if word {
                    next_word(&text, off)
                } else {
                    next_cluster(&text, off)
                };
                return Point {
                    node: p.node,
                    offset: next.min(len),
                };
            }
            let mut cursor = p.node;
            for _ in 0..4096 {
                let Some(next) = next_leaf(rt, host, cursor) else {
                    return p;
                };
                if kind_is_text(rt, next) {
                    if text_len(rt, next) > 0 {
                        return Point {
                            node: next,
                            offset: 0,
                        };
                    }
                    cursor = next;
                    continue;
                }
                if is_br(rt, next) {
                    let parent = parent_of(rt, next).unwrap_or(host);
                    let idx = child_index(rt, parent, next)
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    return Point {
                        node: parent,
                        offset: idx.min(rt.doc.children(parent).len()),
                    };
                }
                return p;
            }
            p
        } else {
            if off > 0 {
                let prev = if word {
                    prev_word(&text, off)
                } else {
                    prev_cluster(&text, off)
                };
                return Point {
                    node: p.node,
                    offset: prev.min(off),
                };
            }
            let mut cursor = p.node;
            for _ in 0..4096 {
                let Some(prev) = previous_leaf(rt, host, cursor) else {
                    return p;
                };
                if kind_is_text(rt, prev) {
                    let nlen = text_len(rt, prev);
                    if nlen > 0 {
                        return Point {
                            node: prev,
                            offset: nlen,
                        };
                    }
                    cursor = prev;
                    continue;
                }
                if is_br(rt, prev) {
                    let parent = parent_of(rt, prev).unwrap_or(host);
                    let idx = child_index(rt, parent, prev).unwrap_or(0);
                    return Point {
                        node: parent,
                        offset: idx,
                    };
                }
                return p;
            }
            p
        }
    } else if kind_is_element(rt, p.node) {
        let kids = rt.doc.children(p.node);
        let off = p.offset.min(kids.len());
        if right {
            if let Some(&child) = kids.get(off) {
                let leaf = leftmost_leaf(rt, host, child).unwrap_or(child);
                if kind_is_text(rt, leaf) {
                    return Point {
                        node: leaf,
                        offset: 0,
                    };
                }
                if is_br(rt, leaf) {
                    return Point {
                        node: p.node,
                        offset: (off + 1).min(rt.doc.children(p.node).len()),
                    };
                }
            }
            end_of_host(rt, host)
        } else if off > 0 {
            let child = kids[off - 1];
            let leaf = rightmost_leaf(rt, host, child).unwrap_or(child);
            if kind_is_text(rt, leaf) {
                return Point {
                    node: leaf,
                    offset: text_len(rt, leaf),
                };
            }
            if is_br(rt, leaf) {
                return Point {
                    node: p.node,
                    offset: off - 1,
                };
            }
            start_of_host(rt, host)
        } else {
            start_of_host(rt, host)
        }
    } else {
        p
    }
}

fn move_caret_key(rt: &mut JsRuntime, host: NodeId, key: Key, mods: Modifiers) {
    let doc_root = rt.doc.tree_root(host);
    let (start, end) = selection_points_or_start(rt, host);
    let (anchor, focus) = if mods.shift {
        match selection::doc_selection_anchor_focus(rt, doc_root) {
            Some(((an, ao), (fn_, fo))) => (
                Point {
                    node: an,
                    offset: ao,
                },
                Point {
                    node: fn_,
                    offset: fo,
                },
            ),
            None => (start, start),
        }
    } else if start != end {
        match key {
            Key::Left => {
                set_caret_collapsed(rt, host, start);
                return;
            }
            Key::Right => {
                set_caret_collapsed(rt, host, end);
                return;
            }
            Key::Home => (start, start),
            Key::End => (end, end),
            _ => {
                set_caret_collapsed(rt, host, start);
                return;
            }
        }
    } else {
        (start, start)
    };
    let focus = normalize_point(rt, host, focus);
    let target = match key {
        Key::Left => move_point(rt, host, focus, false, mods.ctrl),
        Key::Right => move_point(rt, host, focus, true, mods.ctrl),
        Key::Home => {
            if mods.ctrl {
                start_of_host(rt, host)
            } else if kind_is_text(rt, focus.node) {
                Point {
                    node: focus.node,
                    offset: 0,
                }
            } else {
                start_of_host(rt, host)
            }
        }
        Key::End => {
            if mods.ctrl {
                end_of_host(rt, host)
            } else if kind_is_text(rt, focus.node) {
                Point {
                    node: focus.node,
                    offset: text_len(rt, focus.node),
                }
            } else {
                end_of_host(rt, host)
            }
        }
        _ => focus,
    };
    let target = normalize_point(rt, host, target);
    if mods.shift {
        set_selection_directed(rt, host, anchor, target);
    } else {
        set_caret_collapsed(rt, host, target);
    }
}

/// Handles editing keys for a focused editing host. Returns `true` when the
/// key was consumed and must not scroll the page or reach form-control paths.
pub fn handle_key(
    rt: &mut JsRuntime,
    host: NodeId,
    key: Key,
    mods: Modifiers,
    _repeat: bool,
) -> bool {
    if !is_editing_host(rt, host) {
        return false;
    }
    match key {
        Key::Char('a') if mods.ctrl && !mods.alt => {
            select_all(rt, host);
            true
        }
        Key::Backspace if !mods.alt => {
            let kind = if mods.ctrl {
                "deleteWordBackward"
            } else {
                "deleteContentBackward"
            };
            let _ = apply_input(rt, host, kind, "", mods.ctrl);
            true
        }
        Key::Delete if !mods.alt => {
            let kind = if mods.ctrl {
                "deleteWordForward"
            } else {
                "deleteContentForward"
            };
            let _ = apply_input(rt, host, kind, "", mods.ctrl);
            true
        }
        Key::Enter if !mods.ctrl && !mods.alt => {
            let plaintext = is_plaintext_only(rt, host);
            let kind = if mods.shift || plaintext {
                "insertLineBreak"
            } else {
                "insertParagraph"
            };
            let _ = apply_input(rt, host, kind, "", false);
            true
        }
        Key::Space if !mods.ctrl && !mods.alt => true,
        Key::Left | Key::Right | Key::Home | Key::End if !mods.alt => {
            move_caret_key(rt, host, key, mods);
            true
        }
        _ => false,
    }
}

/// Returns the page-space caret rect for the focused editing host when its
/// selection is collapsed inside a text node.
pub fn focused_caret_rect(
    rt: &mut JsRuntime,
    layout: &ferrum_layout::LayoutTree,
    zoom: f32,
) -> Option<ferrum_layout::Rect> {
    let focused = rt.focused_node?;
    let host = if is_editing_host(rt, focused) {
        focused
    } else {
        editing_host(rt, focused)?
    };
    let doc_root = rt.doc.tree_root(host);
    let (range, _) = selection::doc_selection_state(rt, doc_root)?;
    if range.start_container != range.end_container || range.start_offset != range.end_offset {
        return None;
    }
    if !kind_is_text(rt, range.start_container) {
        return None;
    }
    ferrum_layout::content_editable_caret_rect(
        layout,
        &mut rt.fonts,
        &rt.doc,
        range.start_container,
        range.start_offset,
        zoom,
    )
}
