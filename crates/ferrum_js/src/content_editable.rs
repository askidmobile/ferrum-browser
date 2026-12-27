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

/// HTML form controls are never editable hosts or caret stops. Mirrors the
/// namespace check in `ferrum_layout::content_editable`.
fn is_form_control(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc
        .as_element(node)
        .is_some_and(|el| el.namespace == Namespace::Html && is_form_control_tag(&el.tag_name))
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

/// Parent in the editing tree used by mutations: ordinary DOM parents within
/// one tree, then the host at a shadow root boundary (the pre-flat
/// `composed_parent`). Unlike `Document::flat_parent`, a distributed node
/// never continues through its `<slot>`: a light-DOM node stays in its own
/// DOM chain, so select-all, delete and insert only touch real DOM children
/// of its editing host. Editability itself is still resolved through the flat
/// tree by `is_content_editable`.
fn mutation_parent(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    let Some(parent) = parent_of(rt, node) else {
        if !rt.doc.has_shadow_trees() {
            return None;
        }
        return rt.doc.shadow(node).map(|shadow| shadow.host);
    };
    if rt.doc.has_shadow_trees()
        && let Some(shadow) = rt.doc.shadow(parent)
    {
        return Some(shadow.host);
    }
    Some(parent)
}

fn child_index(rt: &JsRuntime, parent: NodeId, child: NodeId) -> Option<usize> {
    rt.doc
        .children(parent)
        .iter()
        .position(|&c| c == child)
}

/// True when `node` is an HTML editing host: the outermost editable element
/// along its DOM tree (crossing a shadow root boundary to its host, but never
/// a `<slot>`), or the body element when the document is in design mode.
/// Editability is resolved through the flat tree by `is_content_editable`.
pub fn is_editing_host(rt: &JsRuntime, nid: NodeId) -> bool {
    let Some(el) = rt.doc.as_element(nid) else {
        return false;
    };
    if el.namespace != Namespace::Html || is_form_control_tag(&el.tag_name) {
        return false;
    }
    let doc_root = rt.doc.composed_root(nid);
    if design_mode_on(rt, doc_root) {
        return rt.doc.body() == Some(nid)
            || (rt.doc.body().is_none() && rt.doc.document_element() == Some(nid));
    }
    if !is_content_editable(rt, nid) {
        return false;
    }
    let parent = mutation_parent(rt, nid);
    match parent {
        Some(p) if rt.doc.as_element(p).is_some() => !is_content_editable(rt, p),
        _ => true,
    }
}

/// Returns the editing host that owns `node`, if it is inside editable content.
/// Editability is resolved through the flat tree (`is_content_editable`), but
/// the host itself is found along the mutation chain (DOM parents plus the
/// shadow host boundary, never through a `<slot>`) so select-all, delete and
/// insert operate on its real DOM children.
pub fn editing_host(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    if !rt.doc.contains(node) || is_form_control(rt, node) {
        return None;
    }
    let doc_root = rt.doc.composed_root(node);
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
        cur = mutation_parent(rt, id);
    }
    host
}

/// True when the editing host is `contenteditable="plaintext-only"`. A host
/// without its own attribute (a light-DOM node editable only through a
/// slotted shadow wrapper) inherits the state along the flat-tree ancestors.
pub(crate) fn is_plaintext_only(rt: &JsRuntime, host: NodeId) -> bool {
    let mut cur = Some(host);
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        if let Some(el) = rt
            .doc
            .as_element(id)
            .filter(|el| el.namespace == Namespace::Html)
            && let Some(raw) = el.get_attr("contenteditable")
        {
            return raw.eq_ignore_ascii_case("plaintext-only");
        }
        cur = rt.doc.flat_parent(id);
    }
    false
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
        cur = mutation_parent(rt, id);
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
        cur = mutation_parent(rt, id);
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

/// Document root that owns the live `Selection` for `host`. Selections are
/// stored per composed document, so a host inside a shadow tree still resolves
/// to the top-level document. Tree-scope isolation of edits is enforced by
/// `host_contains`/`position_editable` walking the mutation chain instead.
fn selection_doc_root(rt: &JsRuntime, host: NodeId) -> NodeId {
    rt.doc.composed_root(host)
}

fn normalize_point(rt: &JsRuntime, host: NodeId, p: Point) -> Point {
    if !host_contains(rt, host, p.node) || !position_editable(rt, host, p.node) {
        return start_of_host(rt, host);
    }
    clamp_point(rt, p)
}

fn current_points(rt: &JsRuntime, host: NodeId) -> Option<(Point, Point)> {
    let doc_root = selection_doc_root(rt, host);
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
    let doc_root = selection_doc_root(rt, host);
    selection::set_doc_selection_collapsed(rt, doc_root, p.node, p.offset);
}

fn set_selection_directed(rt: &mut JsRuntime, host: NodeId, anchor: Point, focus: Point) {
    let a = normalize_point(rt, host, anchor);
    let f = normalize_point(rt, host, focus);
    let doc_root = selection_doc_root(rt, host);
    selection::set_doc_selection_directed(rt, doc_root, (a.node, a.offset), (f.node, f.offset));
}

/// Ensures the document selection has a usable caret inside `host` when it is
/// focused. Existing selections inside editable content are preserved.
pub(crate) fn ensure_caret_in_host(rt: &mut JsRuntime, host: NodeId) {
    if !is_editing_host(rt, host) {
        return;
    }
    rt.contenteditable_goal_x = None;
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
    rt.contenteditable_goal_x = None;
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
    rt.contenteditable_goal_x = None;
    let target = match pos {
        Some((node, offset)) => normalize_point(rt, host, Point { node, offset }),
        None => start_of_host(rt, host),
    };
    let doc_root = selection_doc_root(rt, host);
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
    rt.contenteditable_goal_x = None;
    let len = rt.doc.children(host).len();
    let doc_root = selection_doc_root(rt, host);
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
    detach_node_local(rt, node);
}

/// Detaches a node locally without touching its mirror; used after a
/// single-turn mirror helper already applied the same removal.
fn detach_node_local(rt: &mut JsRuntime, node: NodeId) {
    if rt
        .doc
        .nodes
        .get(node.0)
        .and_then(|n| n.parent)
        .is_none()
    {
        return;
    }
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

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "dd" | "details" | "dialog"
            | "div" | "dl" | "dt" | "fieldset" | "figcaption" | "figure" | "footer"
            | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "li"
            | "main" | "nav" | "ol" | "p" | "pre" | "section" | "summary" | "table"
            | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" | "ul"
    )
}

fn block_of_point(rt: &JsRuntime, host: NodeId, point: Point) -> Option<NodeId> {
    let mut cur = Some(point.node);
    for _ in 0..4096 {
        let id = cur?;
        if id == host {
            return None;
        }
        if let Some(el) = rt.doc.as_element(id)
            && is_block_tag(&el.tag_name)
        {
            return Some(id);
        }
        cur = parent_of(rt, id);
    }
    None
}

fn block_start_point(rt: &JsRuntime, host: NodeId, block: NodeId) -> Point {
    if let Some(text) = first_text_in(rt, host, block) {
        Point { node: text, offset: 0 }
    } else {
        Point { node: block, offset: 0 }
    }
}

fn block_end_point(rt: &JsRuntime, host: NodeId, block: NodeId) -> Point {
    if let Some(text) = last_text_in(rt, host, block) {
        Point {
            node: text,
            offset: text_len(rt, text),
        }
    } else {
        Point {
            node: block,
            offset: rt.doc.children(block).len(),
        }
    }
}

fn create_paragraph_block(rt: &mut JsRuntime, tag: &str) -> NodeId {
    let block = rt.doc.create_element(tag, Namespace::Html, Vec::new());
    let br = make_br(rt);
    insert_node_at(rt, block, br, None);
    block
}

fn move_children_after(
    rt: &mut JsRuntime,
    block: NodeId,
    after: Option<NodeId>,
    target: NodeId,
) {
    let mut sib = match after {
        Some(node) => rt.doc.nodes.get(node.0).and_then(|n| n.next_sibling),
        None => rt.doc.nodes.get(block.0).and_then(|n| n.first_child),
    };
    while let Some(s) = sib {
        let next = rt.doc.nodes.get(s.0).and_then(|n| n.next_sibling);
        detach_node(rt, s);
        insert_node_at(rt, target, s, None);
        sib = next;
    }
}

fn block_is_visually_empty(rt: &JsRuntime, host: NodeId, block: NodeId) -> bool {
    let mut stack = vec![block];
    for _ in 0..4096 {
        let Some(node) = stack.pop() else { break };
        for child in rt.doc.children(node) {
            match rt.doc.nodes.get(child.0).map(|n| &n.kind) {
                Some(NodeKind::Text(t)) if utf16_len(t) == 0 => {}
                Some(NodeKind::Text(_)) => return false,
                Some(NodeKind::Comment(_)) => {}
                Some(NodeKind::Element(el)) if el.tag_name == "br" => {}
                Some(NodeKind::Element(_)) => {
                    if is_skipped_subtree(rt, child) || !position_editable(rt, host, child) {
                        return false;
                    }
                    stack.push(child);
                }
                _ => {}
            }
        }
    }
    true
}

fn insert_paragraph_at(rt: &mut JsRuntime, host: NodeId, point: Point) -> Option<Point> {
    let block = block_of_point(rt, host, point)?;
    if block == host || !host_contains(rt, host, block) || !host_contains(rt, block, point.node) {
        return None;
    }
    let tag = rt.doc.as_element(block)?.tag_name.clone();
    let start = block_start_point(rt, host, block);
    let end = block_end_point(rt, host, block);
    let cmp_start = compare_points(
        &rt.doc,
        point.node,
        point.offset,
        start.node,
        start.offset,
    )?;
    let cmp_end = compare_points(&rt.doc, point.node, point.offset, end.node, end.offset)?;
    let at_start = cmp_start <= 0;
    let at_end = cmp_end >= 0;
    let parent = parent_of(rt, block)?;
    if at_end || (at_start && block_is_visually_empty(rt, host, block)) {
        let new_block = create_paragraph_block(rt, &tag);
        let next = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, parent, new_block, next);
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    if at_start {
        let new_block = create_paragraph_block(rt, &tag);
        insert_node_at(rt, parent, new_block, Some(block));
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    if kind_is_text(rt, point.node) && parent_of(rt, point.node) == Some(block) {
        let data = text_owned(rt, point.node)?;
        let len = utf16_len(&data);
        let off = point.offset.min(len);
        if off == 0 || off >= len {
            return None;
        }
        let right = utf16_slice(&data, off, len);
        replace_data_with_mirror(rt, point.node, off, len - off, "").ok()?;
        rt.dom_mutated = true;
        let new_block = rt.doc.create_element(&tag, Namespace::Html, Vec::new());
        let right_node = make_text(rt, &right);
        insert_node_at(rt, new_block, right_node, None);
        move_children_after(rt, block, Some(point.node), new_block);
        insert_node_at(rt, parent, new_block, rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling));
        return Some(Point {
            node: right_node,
            offset: 0,
        });
    }
    if kind_is_element(rt, point.node) && point.node == block {
        let kids = rt.doc.children(block);
        let off = point.offset.min(kids.len());
        if off == 0 || off >= kids.len() {
            return None;
        }
        let new_block = rt.doc.create_element(&tag, Namespace::Html, Vec::new());
        move_children_after(rt, block, off.checked_sub(1).and_then(|i| kids.get(i).copied()), new_block);
        insert_node_at(rt, parent, new_block, rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling));
        if let Some(text) = first_text_in(rt, host, new_block) {
            return Some(Point { node: text, offset: 0 });
        }
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    None
}

fn remap_ranges_merge(
    rt: &mut JsRuntime,
    from: NodeId,
    to: NodeId,
    base: usize,
    from_len: usize,
    boundary: Option<(NodeId, usize)>,
) {
    let mut changed = Vec::new();
    for (idx, r) in rt.ranges.iter_mut().enumerate() {
        if r.released {
            continue;
        }
        let mut moved = false;
        if r.start_container == from {
            r.start_container = to;
            r.start_offset = base + r.start_offset.min(from_len);
            moved = true;
        }
        if r.end_container == from {
            r.end_container = to;
            r.end_offset = base + r.end_offset.min(from_len);
            moved = true;
        }
        if let Some((parent, index)) = boundary {
            if r.start_container == parent && r.start_offset == index {
                r.start_container = to;
                r.start_offset = base;
                moved = true;
            }
            if r.end_container == parent && r.end_offset == index {
                r.end_container = to;
                r.end_offset = base;
                moved = true;
            }
        }
        if moved {
            changed.push(idx);
        }
    }
    for idx in changed {
        selection::notify_range_changed(rt, idx);
    }
}

fn merge_text_children(rt: &mut JsRuntime, host: NodeId, parent: NodeId, point: &mut Point) {
    let mut i = 0usize;
    for _ in 0..4096 {
        let kids = rt.doc.children(parent);
        if i >= kids.len() {
            break;
        }
        let child = kids[i];
        if !kind_is_text(rt, child) || !position_editable(rt, host, child) {
            i += 1;
            continue;
        }
        let len = text_len(rt, child);
        if len == 0 {
            let prev = i
                .checked_sub(1)
                .and_then(|pi| kids.get(pi).copied())
                .filter(|&p| kind_is_text(rt, p) && position_editable(rt, host, p));
            let next = kids
                .get(i + 1)
                .copied()
                .filter(|&n| kind_is_text(rt, n) && position_editable(rt, host, n));
            let (map_node, map_off) = if let Some(p) = prev {
                (p, text_len(rt, p))
            } else if let Some(n) = next {
                (n, 0)
            } else {
                (parent, i)
            };
            remap_ranges_merge(rt, child, map_node, map_off, 0, None);
            if point.node == child {
                *point = Point {
                    node: map_node,
                    offset: map_off,
                };
            } else if point.node == parent && point.offset > i {
                point.offset -= 1;
            }
            detach_node(rt, child);
            i = i.saturating_sub(1);
            continue;
        }
        let next = kids
            .get(i + 1)
            .copied()
            .filter(|&n| kind_is_text(rt, n) && position_editable(rt, host, n));
        let Some(next) = next else {
            i += 1;
            continue;
        };
        let next_data = text_owned(rt, next).unwrap_or_default();
        let next_len = utf16_len(&next_data);
        // Append locally first, then hand the mirrored child document the
        // append, range remap and removal in a single turn.
        let _ = crate::character_data::replace_data_raw(rt, child, len, 0, &next_data, false);
        let mirrored = crate::frames::live::merge_text_in_mirror(rt, child, next, &next_data);
        // The boundary before the removed Text node (index i + 1) moves to the
        // end of the surviving node (`len`), matching `Node.normalize()`.
        remap_ranges_merge(rt, next, child, len, next_len, Some((parent, i + 1)));
        if point.node == next {
            *point = Point {
                node: child,
                offset: len + point.offset.min(next_len),
            };
        } else if point.node == parent && point.offset > i + 1 {
            point.offset -= 1;
        }
        if mirrored {
            detach_node_local(rt, next);
        } else {
            detach_node(rt, next);
        }
        rt.dom_mutated = true;
    }
}

fn normalize_text_at(rt: &mut JsRuntime, host: NodeId, mut point: Point) -> Point {
    let mut parents = Vec::new();
    let mut cur = if kind_is_text(rt, point.node) {
        parent_of(rt, point.node)
    } else {
        Some(point.node)
    };
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        if !host_contains(rt, host, id) {
            break;
        }
        parents.push(id);
        if id == host {
            break;
        }
        cur = parent_of(rt, id);
    }
    for parent in parents {
        if kind_is_element(rt, parent) {
            merge_text_children(rt, host, parent, &mut point);
        }
    }
    point
}

fn apply_dom_edit(rt: &mut JsRuntime, host: NodeId, kind: &str, insert: &str, word: bool) -> bool {
    rt.contenteditable_goal_x = None;
    let (mut start, mut end) = selection_points_or_start(rt, host);
    if let Some(cmp) = compare_points(&rt.doc, start.node, start.offset, end.node, end.offset)
        && cmp > 0
    {
        std::mem::swap(&mut start, &mut end);
    }
    match kind {
        "insertText"
        | "insertFromPaste"
        | "insertCompositionText"
        | "replaceCompositionText"
        | "commitCompositionText"
        | "deleteCompositionText" => {
            let had_selection = start != end;
            let point = if had_selection {
                delete_between(rt, host, start, end)
            } else {
                start
            };
            if insert.is_empty() {
                if had_selection {
                    let point = if kind == "insertText" || kind == "insertFromPaste" {
                        normalize_text_at(rt, host, point)
                    } else {
                        point
                    };
                    set_caret_collapsed(rt, host, point);
                }
                return had_selection;
            }
            let Some(caret) = insert_text_at(rt, host, point, insert) else {
                return had_selection;
            };
            let caret = if (kind == "insertText" || kind == "insertFromPaste") && had_selection {
                normalize_text_at(rt, host, caret)
            } else {
                caret
            };
            set_caret_collapsed(rt, host, caret);
            true
        }
        "deleteContentBackward" | "deleteWordBackward" => {
            if start != end {
                let point = delete_between(rt, host, start, end);
                let point = normalize_text_at(rt, host, point);
                set_caret_collapsed(rt, host, point);
                true
            } else if let Some(point) =
                delete_backward(rt, host, start, word || kind == "deleteWordBackward")
            {
                let point = normalize_text_at(rt, host, point);
                set_caret_collapsed(rt, host, point);
                true
            } else {
                false
            }
        }
        "deleteContentForward" | "deleteWordForward" => {
            if start != end {
                let point = delete_between(rt, host, start, end);
                let point = normalize_text_at(rt, host, point);
                set_caret_collapsed(rt, host, point);
                true
            } else if let Some(point) =
                delete_forward(rt, host, start, word || kind == "deleteWordForward")
            {
                let point = normalize_text_at(rt, host, point);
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
            let entry = if kind == "insertParagraph" && !is_plaintext_only(rt, host) {
                insert_paragraph_at(rt, host, point)
                    .or_else(|| insert_break_at(rt, host, point))
            } else {
                insert_break_at(rt, host, point)
            };
            let Some(caret) = entry else {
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
    let data = match kind {
        "insertText" | "insertFromPaste" => Some(insert.to_owned()),
        _ => None,
    };
    apply_input_events(rt, host, kind, insert, word, data, false)
}

fn apply_input_events(
    rt: &mut JsRuntime,
    host: NodeId,
    kind: &str,
    insert: &str,
    word: bool,
    data: Option<String>,
    is_composing: bool,
) -> bool {
    if !is_editing_host(rt, host) {
        return false;
    }
    let canceled = dispatch_dom_event(
        rt,
        Some(host),
        DomEventInit {
            event_type: "beforeinput".into(),
            input_type: kind.into(),
            data: data.clone(),
            is_composing,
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
                is_composing,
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
    rt.contenteditable_goal_x = None;
    let doc_root = selection_doc_root(rt, host);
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

fn next_block_sibling(rt: &JsRuntime, host: NodeId, block: NodeId) -> Option<NodeId> {
    let parent = parent_of(rt, block)?;
    let mut cur = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
    while let Some(id) = cur {
        if let Some(el) = rt.doc.as_element(id)
            && position_editable(rt, host, id)
            && is_block_tag(&el.tag_name)
        {
            return Some(id);
        }
        cur = rt.doc.nodes.get(id.0).and_then(|n| n.next_sibling);
    }
    let _ = parent;
    None
}

fn prev_block_sibling(rt: &JsRuntime, host: NodeId, block: NodeId) -> Option<NodeId> {
    let mut cur = rt.doc.nodes.get(block.0).and_then(|n| n.prev_sibling);
    while let Some(id) = cur {
        if let Some(el) = rt.doc.as_element(id)
            && position_editable(rt, host, id)
            && is_block_tag(&el.tag_name)
        {
            return Some(id);
        }
        cur = rt.doc.nodes.get(id.0).and_then(|n| n.prev_sibling);
    }
    None
}

fn dom_vertical_target(rt: &JsRuntime, host: NodeId, point: Point, down: bool) -> Point {
    let block = block_of_point(rt, host, point);
    if down {
        if let Some(block) = block
            && let Some(next) = next_block_sibling(rt, host, block)
        {
            return block_start_point(rt, host, next);
        }
        end_of_host(rt, host)
    } else {
        if let Some(block) = block
            && let Some(prev) = prev_block_sibling(rt, host, block)
        {
            return block_end_point(rt, host, prev);
        }
        start_of_host(rt, host)
    }
}

fn move_caret_vertical(
    rt: &mut JsRuntime,
    host: NodeId,
    key: Key,
    mods: Modifiers,
    layout: Option<&ferrum_layout::LayoutTree>,
    zoom: f32,
) {
    let down = key == Key::Down;
    let doc_root = selection_doc_root(rt, host);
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
        let p = if down { end } else { start };
        (p, p)
    } else {
        (start, start)
    };
    let focus = normalize_point(rt, host, focus);
    let stored_goal = rt
        .contenteditable_goal_x
        .filter(|&(h, _)| h == host)
        .map(|(_, x)| x);
    // One geometry pass per key press: the caret and the vertical target share
    // the same host run index and line contexts. A missing target (first/last
    // line) still returns the caret so `goal_x` can be preserved.
    let step = layout.and_then(|layout| {
        ferrum_layout::content_editable_vertical_step(
            layout,
            &mut rt.fonts,
            &rt.doc,
            host,
            focus.node,
            focus.offset,
            zoom,
            down,
            stored_goal,
        )
    });
    let (caret, layout_target) = match step {
        Some((caret, target)) => (Some(caret), target),
        None => (None, None),
    };
    let goal_x = stored_goal
        .or_else(|| caret.map(|rect| rect.x))
        .unwrap_or(0.0);
    let target = match layout_target {
        Some((node, offset)) => Point { node, offset },
        None => dom_vertical_target(rt, host, focus, down),
    };
    let target = normalize_point(rt, host, target);
    rt.contenteditable_goal_x = Some((host, goal_x));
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
    repeat: bool,
) -> bool {
    handle_key_with_layout(rt, host, key, mods, repeat, None, 1.0)
}

/// Layout-aware variant of [`handle_key`]: Up/Down use line geometry when
/// the caller has the current layout tree.
pub fn handle_key_with_layout(
    rt: &mut JsRuntime,
    host: NodeId,
    key: Key,
    mods: Modifiers,
    _repeat: bool,
    layout: Option<&ferrum_layout::LayoutTree>,
    zoom: f32,
) -> bool {
    if !is_editing_host(rt, host) {
        return false;
    }
    if !matches!(key, Key::Up | Key::Down) {
        rt.contenteditable_goal_x = None;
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
        Key::Up | Key::Down if !mods.alt => {
            move_caret_vertical(rt, host, key, mods, layout, zoom);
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

#[derive(Debug, Clone, Copy)]
pub(crate) struct CompositionState {
    pub host: NodeId,
    pub start: Point,
    pub end: Point,
    pub data_len: usize,
}

fn host_focused(rt: &JsRuntime, host: NodeId) -> bool {
    rt.focused_node
        .is_some_and(|f| f == host || editing_host(rt, f) == Some(host))
}

fn dispatch_composition_event(rt: &mut JsRuntime, host: NodeId, ty: &str, data: &str) -> bool {
    dispatch_dom_event(
        rt,
        Some(host),
        DomEventInit {
            event_type: ty.into(),
            data: Some(data.to_owned()),
            bubbles: true,
            cancelable: true,
            ..Default::default()
        },
    )
}

/// Starts a trusted IME composition session on `host` and dispatches
/// `compositionstart`. The host must be focused and editable.
pub fn composition_start(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !is_editing_host(rt, host) || !host_focused(rt, host) {
        return false;
    }
    ensure_caret_in_host(rt, host);
    let (start, _) = selection_points_or_start(rt, host);
    rt.composition = Some(CompositionState {
        host,
        start,
        end: start,
        data_len: 0,
    });
    dispatch_composition_event(rt, host, "compositionstart", data);
    true
}

/// Updates the active composition text, dispatching `compositionupdate`,
/// `beforeinput` (`insertCompositionText`/`replaceCompositionText`,
/// `isComposing=true`) and the matching `input` event.
pub fn composition_update(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !is_editing_host(rt, host) || !host_focused(rt, host) {
        return false;
    }
    let Some(state) = rt.composition.filter(|s| s.host == host) else {
        return false;
    };
    dispatch_composition_event(rt, host, "compositionupdate", data);
    let kind = if state.data_len > 0 {
        "replaceCompositionText"
    } else {
        "insertCompositionText"
    };
    if state.start != state.end {
        set_selection_directed(rt, host, state.start, state.end);
    }
    let start = state.start;
    let changed = apply_input_events(
        rt,
        host,
        kind,
        data,
        false,
        Some(data.to_owned()),
        true,
    );
    if changed
        && let Some(end) = current_points(rt, host).map(|(s, _)| s)
        && let Some(active) = rt.composition.as_mut()
        && active.host == host
    {
        active.start = start;
        active.end = end;
        active.data_len = utf16_len(data);
    }
    true
}

/// Commits the active composition, dispatching `beforeinput`/`input`
/// (`commitCompositionText`, `isComposing=false`) and then `compositionend`.
pub fn composition_end(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !is_editing_host(rt, host) || !host_focused(rt, host) {
        return false;
    }
    let Some(state) = rt.composition.take() else {
        return false;
    };
    if state.host != host {
        rt.composition = Some(state);
        return false;
    }
    let has_old = state.data_len > 0 || state.start != state.end;
    if has_old {
        set_selection_directed(rt, host, state.start, state.end);
    }
    if has_old || !data.is_empty() {
        let _ = apply_input_events(
            rt,
            host,
            "commitCompositionText",
            data,
            false,
            Some(data.to_owned()),
            false,
        );
    }
    dispatch_composition_event(rt, host, "compositionend", data);
    true
}

/// Cancels an active composition: removes its intermediate text and ends the
/// session with an empty `data` payload.
pub fn composition_cancel(rt: &mut JsRuntime, host: NodeId) -> bool {
    if !host_focused(rt, host) {
        return false;
    }
    let Some(state) = rt.composition.take() else {
        return false;
    };
    if state.host != host {
        rt.composition = Some(state);
        return false;
    }
    if state.data_len > 0 || state.start != state.end {
        set_selection_directed(rt, host, state.start, state.end);
        let _ = apply_input_events(
            rt,
            host,
            "deleteCompositionText",
            "",
            false,
            Some(String::new()),
            true,
        );
    }
    dispatch_composition_event(rt, host, "compositionend", "");
    true
}

/// Returns the page-space caret rect for the focused editing host when its
/// selection is collapsed inside editable content (including empty lines).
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
    let doc_root = selection_doc_root(rt, host);
    let (range, _) = selection::doc_selection_state(rt, doc_root)?;
    if range.start_container != range.end_container || range.start_offset != range.end_offset {
        return None;
    }
    ferrum_layout::content_editable_caret_rect_at(
        layout,
        &mut rt.fonts,
        &rt.doc,
        host,
        range.start_container,
        range.start_offset,
        zoom,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::JsRuntime;
    use ferrum_html::{ShadowRoot, parse_html};
    use ferrum_net::{HttpClient, Url};

    fn runtime(markup: &str) -> JsRuntime {
        JsRuntime::new(
            parse_html(markup),
            Url::parse("https://example.test/app/").unwrap(),
            HttpClient::new(),
        )
    }

    #[test]
    fn editing_host_climbs_through_slot_into_shadow_wrapper() {
        // A light-DOM editor distributed into an editable shadow wrapper is
        // editable through the flat tree, but its mutations stay in its own
        // DOM chain: the slotted editor is its own editing host instead of
        // resolving to the wrapper across the slot.
        let mut rt = runtime(
            "<!doctype html><body><div id='host'><p id='ed'></p></div></body>",
        );
        let host = rt.doc.get_element_by_id("host").unwrap();
        let ed = rt.doc.get_element_by_id("ed").unwrap();
        let shadow = rt
            .doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .expect("shadow root");
        let wrapper = rt.doc.create_element(
            "section",
            Namespace::Html,
            vec![("contenteditable".into(), "true".into())],
        );
        let slot = rt.doc.create_element("slot", Namespace::Html, Vec::new());
        rt.doc.append_child(wrapper, slot);
        rt.doc.append_child(shadow, wrapper);
        let text = rt.doc.create_text("abc");
        rt.doc.append_child(ed, text);
        assert_eq!(
            rt.doc.assigned_slot(ed),
            Some(slot),
            "the light-DOM editor must be distributed into the shadow slot"
        );
        assert_eq!(
            editing_host(&rt, text),
            Some(ed),
            "the slotted light editor must stay its own editing host"
        );
        assert_eq!(editing_host(&rt, ed), Some(ed));
        assert!(is_editing_host(&rt, ed));
        assert!(is_editing_host(&rt, wrapper));
        assert!(!is_editing_host(&rt, slot));

        // Shadow-tree content inside the wrapper itself resolves to the
        // wrapper, since it lives in the wrapper's own tree.
        let section_text = rt.doc.create_text("own");
        rt.doc.append_child(wrapper, section_text);
        assert_eq!(
            editing_host(&rt, section_text),
            Some(wrapper),
            "shadow-tree content climbs within the wrapper's own tree"
        );

        // An explicit contenteditable="false" island inside the slotted
        // editor stops the climb.
        let island = rt.doc.create_element(
            "span",
            Namespace::Html,
            vec![("contenteditable".into(), "false".into())],
        );
        let island_text = rt.doc.create_text("x");
        rt.doc.append_child(island, island_text);
        rt.doc.append_child(ed, island);
        assert_eq!(editing_host(&rt, island_text), None);

        // plaintext-only wrapper is still recognised as a host (placed in
        // the document body, outside the shadow slot).
        let plain_wrapper = rt.doc.create_element(
            "div",
            Namespace::Html,
            vec![("contenteditable".into(), "plaintext-only".into())],
        );
        let plain_text = rt.doc.create_text("p");
        rt.doc.append_child(plain_wrapper, plain_text);
        rt.doc.append_child(rt.doc.body().unwrap(), plain_wrapper);
        assert_eq!(editing_host(&rt, plain_text), Some(plain_wrapper));
        assert!(is_editing_host(&rt, plain_wrapper));

        // Form controls never become hosts.
        let input = rt.doc.create_element("input", Namespace::Html, Vec::new());
        rt.doc.append_child(host, input);
        assert_eq!(editing_host(&rt, input), None);
        assert!(!is_editing_host(&rt, input));
    }

    #[test]
    fn original_parent_chain_sees_shadow_host_direct_child_as_host() {
        // A contenteditable element inside a shadow tree has no parent within
        // its own tree: is_editing_host must still treat it as editable.
        let mut rt = runtime("<!doctype html><body><div id='host'></div></body>");
        let host = rt.doc.get_element_by_id("host").unwrap();
        let shadow = rt
            .doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .expect("shadow root");
        let editor = rt.doc.create_element(
            "div",
            Namespace::Html,
            vec![("contenteditable".into(), "true".into())],
        );
        let text = rt.doc.create_text("hi");
        rt.doc.append_child(editor, text);
        rt.doc.append_child(shadow, editor);
        assert!(is_editing_host(&rt, editor));
        assert_eq!(editing_host(&rt, text), Some(editor));

        // Without an editable host inside the shadow tree, the host element
        // inherited contenteditable applies through the shadow boundary.
        let outer = rt.doc.create_element(
            "section",
            Namespace::Html,
            vec![("id".into(), "outer".into()), ("contenteditable".into(), "true".into())],
        );
        let inner = rt.doc.create_element("span", Namespace::Html, Vec::new());
        let inner_text = rt.doc.create_text("t");
        rt.doc.append_child(inner, inner_text);
        rt.doc.append_child(outer, inner);
        rt.doc.append_child(shadow, outer);
        assert_eq!(
            editing_host(&rt, inner_text),
            Some(outer),
            "shadow-tree ancestor chain keeps the editing host"
        );
        assert!(!is_editing_host(&rt, inner));
    }

    /// Builds the PR #171 review fixture: a shadow host with a light-DOM
    /// editor distributed into a `<slot>` inside an editable shadow wrapper.
    fn slotted_editor_fixture(
        light_editable: bool,
    ) -> (JsRuntime, NodeId, NodeId, NodeId, NodeId, NodeId, NodeId) {
        let mut rt = runtime(
            "<!doctype html><body><div id='host'><span id='light'>hello</span></div></body>",
        );
        let host = rt.doc.get_element_by_id("host").unwrap();
        let light = rt.doc.get_element_by_id("light").unwrap();
        if light_editable {
            rt.doc.set_attribute(light, "contenteditable", "true");
        }
        let shadow = rt
            .doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .expect("shadow root");
        let wrapper = rt.doc.create_element(
            "div",
            Namespace::Html,
            vec![("contenteditable".into(), "true".into())],
        );
        let slot = rt.doc.create_element("slot", Namespace::Html, Vec::new());
        rt.doc.append_child(wrapper, slot);
        rt.doc.append_child(shadow, wrapper);
        let text = rt.doc.children(light)[0];
        (rt, host, light, shadow, wrapper, slot, text)
    }

    fn set_doc_selection(
        rt: &mut JsRuntime,
        start: (NodeId, usize),
        end: (NodeId, usize),
    ) {
        let doc_root = rt.doc.root();
        let _ = selection::set_document_range(
            rt,
            doc_root,
            start.0,
            start.1,
            end.0,
            end.1,
            false,
        );
    }

    fn selection_bounds(rt: &JsRuntime) -> Option<(NodeId, usize, NodeId, usize)> {
        let doc_root = rt.doc.root();
        let (range, _) = selection::doc_selection_state(rt, doc_root)?;
        Some((
            range.start_container,
            range.start_offset,
            range.end_container,
            range.end_offset,
        ))
    }

    #[test]
    fn slotted_light_editor_select_all_deletes_text_not_shadow_structure() {
        let (mut rt, host, light, shadow, wrapper, slot, text) = slotted_editor_fixture(true);
        assert!(is_content_editable(&rt, light), "light editor is editable");
        assert_eq!(
            editing_host(&rt, text),
            Some(light),
            "a slotted light-DOM editor must own its editing host"
        );
        assert!(is_editing_host(&rt, light));
        let shadow_before = rt.doc.inner_html(shadow);
        assert_eq!(shadow_before, "<div contenteditable=\"true\"><slot></slot></div>");
        rt.focused_node = Some(light);

        // Ctrl+A then Backspace through the native key pipeline.
        assert!(handle_key(
            &mut rt,
            light,
            Key::Char('a'),
            Modifiers { ctrl: true, ..Default::default() },
            false,
        ));
        let (sn, so, en, eo) = selection_bounds(&rt).expect("selection after select-all");
        assert_eq!(
            (sn, so, en, eo),
            (light, 0, light, 1),
            "select-all must cover the light editor's own DOM children, not the slot"
        );
        assert!(handle_key(
            &mut rt,
            light,
            Key::Backspace,
            Modifiers::default(),
            false,
        ));
        assert!(
            rt.doc.children(light).is_empty()
                || (rt.doc.children(light).len() == 1 && is_br(&rt, rt.doc.children(light)[0])),
            "the slotted editor's text must be gone (empty or placeholder <br>)"
        );
        assert_eq!(rt.doc.children(wrapper), vec![slot], "wrapper keeps its slot");
        assert!(rt.doc.children(slot).is_empty(), "slot is untouched");
        assert_eq!(rt.doc.inner_html(shadow), shadow_before, "shadow tree stays intact");
        assert_eq!(rt.doc.children(host), vec![light], "light editor stays in place");
        assert!(
            rt.doc.children(light).iter().all(|&c| is_br(&rt, c)),
            "no text remains inside the slotted editor"
        );
    }

    #[test]
    fn slotted_light_inherited_editor_inserts_text_in_light_scope() {
        let (mut rt, _host, light, shadow, wrapper, slot, text) = slotted_editor_fixture(false);
        assert!(
            is_content_editable(&rt, light),
            "light editor inherits editability through the slot"
        );
        assert_eq!(
            editing_host(&rt, text),
            Some(light),
            "inherited light editor is the mutation boundary in its own tree"
        );
        assert!(is_editing_host(&rt, light));
        let shadow_before = rt.doc.inner_html(shadow);
        rt.focused_node = Some(light);

        set_doc_selection(&mut rt, (text, 0), (text, 0));
        assert!(apply_input(&mut rt, light, "insertText", "X", false));
        assert_eq!(rt.doc.children(light), vec![text]);
        assert_eq!(text_owned(&rt, text).as_deref(), Some("Xhello"));
        assert_eq!(rt.doc.children(wrapper), vec![slot]);
        assert!(rt.doc.children(slot).is_empty());
        assert_eq!(rt.doc.inner_html(shadow), shadow_before);

        // The native typing path goes through `place_caret` and ends at the
        // light text node as well.
        assert!(place_caret(&mut rt, light, Some((text, 6)), false));
        assert!(apply_input(&mut rt, light, "insertText", "!", false));
        assert_eq!(text_owned(&rt, text).as_deref(), Some("Xhello!"));
    }

    #[test]
    fn slotted_light_editor_exec_command_keeps_component_structure() {
        let (mut rt, _host, light, shadow, wrapper, slot, text) = slotted_editor_fixture(false);
        let shadow_before = rt.doc.inner_html(shadow);
        rt.focused_node = Some(light);
        set_doc_selection(&mut rt, (text, 2), (text, 2));
        let value = rt
            .eval_script(
                "document.execCommand('insertText', false, 'Z') + '|' + document.execCommand('selectAll');",
            )
            .expect("execCommand");
        assert_eq!(
            rt.val_to_string(&value),
            "true|true",
            "insertText and selectAll must succeed"
        );
        // `selectAll` selected the light editor element's children only.
        let (sn, so, en, eo) = selection_bounds(&rt).expect("selection after exec selectAll");
        assert_eq!(
            (sn, so, en, eo),
            (light, 0, light, 1),
            "execCommand selectAll must not select the shadow slot"
        );
        assert!(
            text_owned(&rt, text).as_deref().is_some_and(|t| t.contains('Z')),
            "inserted text must land in the light-DOM text node"
        );
        assert_eq!(rt.doc.children(wrapper), vec![slot]);
        assert_eq!(rt.doc.inner_html(shadow), shadow_before);
        let value = rt
            .eval_script("document.execCommand('delete')")
            .expect("execCommand delete");
        assert!(rt.val_to_string(&value) == "true", "delete must succeed");
        assert!(rt.doc.children(light).is_empty(), "light content removed");
        assert_eq!(rt.doc.children(wrapper), vec![slot], "slot survives delete");
        assert_eq!(rt.doc.inner_html(shadow), shadow_before);
    }

    #[test]
    fn slotted_light_editor_backspace_and_delete_do_not_cross_tree_scope() {
        let (mut rt, _host, light, shadow, wrapper, slot, text) = slotted_editor_fixture(true);
        let shadow_before = rt.doc.inner_html(shadow);
        rt.focused_node = Some(light);

        // Backspace at the very start of the slotted editor must not remove
        // the slot or merge light content with shadow siblings.
        set_doc_selection(&mut rt, (text, 0), (text, 0));
        let _ = apply_input(&mut rt, light, "deleteContentBackward", "", false);
        assert_eq!(rt.doc.children(light), vec![text]);
        assert_eq!(text_owned(&rt, text).as_deref(), Some("hello"));
        assert_eq!(rt.doc.children(wrapper), vec![slot]);
        assert_eq!(rt.doc.inner_html(shadow), shadow_before);

        // Delete at the very end behaves the same.
        set_doc_selection(&mut rt, (text, 5), (text, 5));
        let _ = apply_input(&mut rt, light, "deleteContentForward", "", false);
        assert_eq!(rt.doc.children(light), vec![text]);
        assert_eq!(text_owned(&rt, text).as_deref(), Some("hello"));
        assert_eq!(rt.doc.children(wrapper), vec![slot]);
        assert!(rt.doc.children(slot).is_empty());
        assert_eq!(rt.doc.inner_html(shadow), shadow_before);

        // Regular in-text deletion still works.
        set_doc_selection(&mut rt, (text, 2), (text, 2));
        assert!(apply_input(&mut rt, light, "deleteContentBackward", "", false));
        assert_eq!(text_owned(&rt, text).as_deref(), Some("hllo"));
        assert_eq!(rt.doc.children(wrapper), vec![slot]);
        assert_eq!(rt.doc.inner_html(shadow), shadow_before);
    }
}
