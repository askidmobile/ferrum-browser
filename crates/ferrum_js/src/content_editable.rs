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

/// Subtrees that are never rendered and never edited (skipped without becoming
/// an atomic island).
fn is_invisible_subtree(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc.as_element(node).is_some_and(|el| {
        matches!(el.tag_name.as_str(), "script" | "style" | "template" | "noscript")
    })
}

/// Void/replaced elements rendered as a single glyph. `br` is handled
/// separately because it is a line break, not content.
fn is_void_replaced_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "audio" | "base" | "canvas" | "col" | "embed" | "frame" | "hr" | "iframe"
            | "img" | "input" | "link" | "math" | "meta" | "meter" | "object" | "param"
            | "picture" | "progress" | "select" | "source" | "svg" | "textarea" | "track"
            | "video" | "wbr" | "button"
    )
}

/// Inline editing atoms: void/replaced elements and `contenteditable=false`
/// islands (or form controls) are treated as one unit by caret and deletion
/// commands, like Chrome.
fn is_atomic_element(rt: &JsRuntime, node: NodeId) -> bool {
    let Some(el) = rt.doc.as_element(node) else {
        return false;
    };
    if is_invisible_subtree(rt, node) || el.tag_name == "br" {
        return false;
    }
    if is_form_control_tag(&el.tag_name) || is_void_replaced_tag(&el.tag_name) {
        return true;
    }
    !is_content_editable(rt, node)
}

/// True when `node` is still attached to a `Document` tree.
fn connected_to_document(rt: &JsRuntime, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { return false };
        match rt.doc.nodes.get(id.0).map(|n| &n.kind) {
            Some(NodeKind::Document) => return true,
            None => return false,
            _ => {}
        }
        cur = parent_of(rt, id);
    }
    false
}

fn container_children(rt: &JsRuntime, node: NodeId) -> Option<Vec<NodeId>> {
    match rt.doc.nodes.get(node.0).map(|n| &n.kind) {
        Some(NodeKind::Element(_))
        | Some(NodeKind::DocumentFragment)
        | Some(NodeKind::Document) => Some(rt.doc.children(node)),
        _ => None,
    }
}

/// Default paragraph tag used by Enter. `document.execCommand(
/// "defaultParagraphSeparator", ...)` is not supported by this engine, so the
/// Chrome default (`div`) is always used.
const DEFAULT_PARAGRAPH_TAG: &str = "div";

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
    reset_composition(rt);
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
    reset_composition(rt);
    rt.contenteditable_goal_x = None;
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
    reset_composition(rt);
    rt.contenteditable_goal_x = None;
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

fn replace_delete_data(
    rt: &mut JsRuntime,
    node: NodeId,
    offset: usize,
    count: usize,
    emptied: &mut Vec<NodeId>,
) {
    if count == 0 {
        return;
    }
    if replace_data_with_mirror(rt, node, offset, count, "").is_ok() {
        rt.dom_mutated = true;
        if kind_is_text(rt, node) && text_len(rt, node) == 0 && !emptied.contains(&node) {
            emptied.push(node);
        }
    }
}

/// Removes the content of `start.node` from `start.offset` onwards and every
/// following sibling along the path up to (excluding) `root`.
fn delete_tail_from_point(
    rt: &mut JsRuntime,
    root: NodeId,
    start: Point,
    emptied: &mut Vec<NodeId>,
) {
    if kind_is_text(rt, start.node) {
        let len = text_len(rt, start.node);
        if start.offset < len {
            replace_delete_data(rt, start.node, start.offset, len - start.offset, emptied);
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
fn delete_head_to_point(
    rt: &mut JsRuntime,
    root: NodeId,
    end: Point,
    emptied: &mut Vec<NodeId>,
) {
    if kind_is_text(rt, end.node) {
        if end.offset > 0 {
            replace_delete_data(rt, end.node, 0, end.offset, emptied);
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
/// Text nodes emptied by the deletion are recorded in `emptied` so local
/// normalization removes only nodes this edit emptied.
fn delete_between(
    rt: &mut JsRuntime,
    _host: NodeId,
    start: Point,
    end: Point,
    emptied: &mut Vec<NodeId>,
) -> Point {
    if start.node == end.node {
        if kind_is_text(rt, start.node) {
            if end.offset > start.offset {
                replace_delete_data(
                    rt,
                    start.node,
                    start.offset,
                    end.offset - start.offset,
                    emptied,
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
        delete_head_to_point(rt, end_child, end, emptied);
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
        delete_tail_from_point(rt, start_child, start, emptied);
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
    delete_tail_from_point(rt, start_child, start, emptied);
    delete_head_to_point(rt, end_child, end, emptied);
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
    if is_invisible_subtree(rt, node) {
        return None;
    }
    let mut cur = node;
    for _ in 0..4096 {
        if kind_is_text(rt, cur) {
            return (text_len(rt, cur) > 0).then_some(cur);
        }
        if is_br(rt, cur) || is_atomic_element(rt, cur) {
            return Some(cur);
        }
        let mut child = rt.doc.nodes.get(cur.0).and_then(|n| n.last_child);
        let mut chosen = None;
        while let Some(c) = child {
            let skip = is_invisible_subtree(rt, c)
                || matches!(
                    rt.doc.nodes.get(c.0).map(|n| &n.kind),
                    Some(NodeKind::Text(t)) if t.is_empty()
                );
            if skip {
                child = rt.doc.nodes.get(c.0).and_then(|n| n.prev_sibling);
                continue;
            }
            chosen = Some(c);
            break;
        }
        match chosen {
            Some(c) => cur = c,
            None => return None,
        }
    }
    None
}

fn leftmost_leaf(rt: &JsRuntime, _host: NodeId, node: NodeId) -> Option<NodeId> {
    if is_invisible_subtree(rt, node) {
        return None;
    }
    let mut cur = node;
    for _ in 0..4096 {
        if kind_is_text(rt, cur) {
            return (text_len(rt, cur) > 0).then_some(cur);
        }
        if is_br(rt, cur) || is_atomic_element(rt, cur) {
            return Some(cur);
        }
        let mut child = rt.doc.nodes.get(cur.0).and_then(|n| n.first_child);
        let mut chosen = None;
        while let Some(c) = child {
            let skip = is_invisible_subtree(rt, c)
                || matches!(
                    rt.doc.nodes.get(c.0).map(|n| &n.kind),
                    Some(NodeKind::Text(t)) if t.is_empty()
                );
            if skip {
                child = rt.doc.nodes.get(c.0).and_then(|n| n.next_sibling);
                continue;
            }
            chosen = Some(c);
            break;
        }
        match chosen {
            Some(c) => cur = c,
            None => return None,
        }
    }
    None
}

fn is_ignored_leaf_candidate(rt: &JsRuntime, node: NodeId) -> bool {
    is_invisible_subtree(rt, node)
        || matches!(
            rt.doc.nodes.get(node.0).map(|n| &n.kind),
            Some(NodeKind::Text(t)) if t.is_empty()
        )
        || matches!(rt.doc.nodes.get(node.0).map(|n| &n.kind), Some(NodeKind::Comment(_)))
}

fn previous_leaf(rt: &JsRuntime, host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = node;
    for _ in 0..4096 {
        if cur == host {
            return None;
        }
        let mut prev = rt.doc.nodes.get(cur.0).and_then(|n| n.prev_sibling);
        while let Some(p) = prev {
            if !is_ignored_leaf_candidate(rt, p) {
                if let Some(leaf) = rightmost_leaf(rt, host, p) {
                    return Some(leaf);
                }
            }
            prev = rt.doc.nodes.get(p.0).and_then(|n| n.prev_sibling);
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
        if cur == host {
            return None;
        }
        let mut next = rt.doc.nodes.get(cur.0).and_then(|n| n.next_sibling);
        while let Some(n) = next {
            if !is_ignored_leaf_candidate(rt, n) {
                if let Some(leaf) = leftmost_leaf(rt, host, n) {
                    return Some(leaf);
                }
            }
            next = rt.doc.nodes.get(n.0).and_then(|n| n.next_sibling);
        }
        let parent = parent_of(rt, cur)?;
        if parent == host {
            return None;
        }
        cur = parent;
    }
    None
}

/// Returns true when two adjacent block siblings may be merged by Backspace or
/// Delete. Table/list structure is preserved instead of merging cells/items.
fn mergeable_block_tag(tag: &str) -> bool {
    !matches!(
        tag,
        "table"
            | "tbody"
            | "thead"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "ul"
            | "ol"
            | "dl"
    )
}

fn adjacent_block_sibling(
    rt: &JsRuntime,
    host: NodeId,
    block: NodeId,
    forward: bool,
) -> Option<NodeId> {
    let sibling = |id: NodeId| {
        if forward {
            rt.doc.nodes.get(id.0).and_then(|n| n.next_sibling)
        } else {
            rt.doc.nodes.get(id.0).and_then(|n| n.prev_sibling)
        }
    };
    let mut cur = sibling(block);
    for _ in 0..4096 {
        let id = cur?;
        if is_invisible_subtree(rt, id) {
            cur = sibling(id);
            continue;
        }
        match rt.doc.nodes.get(id.0).map(|n| &n.kind) {
            Some(NodeKind::Comment(_)) | Some(NodeKind::Doctype(_)) | None => {
                cur = sibling(id);
            }
            Some(NodeKind::Text(t)) if t.trim().is_empty() => {
                cur = sibling(id);
            }
            Some(NodeKind::Element(el)) => {
                if !is_block_tag(&el.tag_name) || !position_editable(rt, host, id) {
                    return None;
                }
                return Some(id);
            }
            _ => return None,
        }
    }
    None
}

fn block_is_mergeable(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc
        .as_element(node)
        .is_some_and(|el| mergeable_block_tag(&el.tag_name))
}

fn previous_leaf_of_point(rt: &JsRuntime, host: NodeId, point: Point) -> Option<NodeId> {
    if kind_is_text(rt, point.node) {
        if point.offset > 0 {
            return Some(point.node);
        }
        return previous_leaf(rt, host, point.node);
    }
    if let Some(kids) = container_children(rt, point.node) {
        let off = point.offset.min(kids.len());
        for &child in kids.iter().take(off).rev() {
            if is_ignored_leaf_candidate(rt, child) {
                continue;
            }
            if let Some(leaf) = rightmost_leaf(rt, host, child) {
                return Some(leaf);
            }
        }
    }
    previous_leaf(rt, host, point.node)
}

fn next_leaf_of_point(rt: &JsRuntime, host: NodeId, point: Point) -> Option<NodeId> {
    if kind_is_text(rt, point.node) {
        if point.offset < text_len(rt, point.node) {
            return Some(point.node);
        }
        return next_leaf(rt, host, point.node);
    }
    if let Some(kids) = container_children(rt, point.node) {
        let off = point.offset.min(kids.len());
        for &child in kids.iter().skip(off) {
            if is_ignored_leaf_candidate(rt, child) {
                continue;
            }
            if let Some(leaf) = leftmost_leaf(rt, host, child) {
                return Some(leaf);
            }
        }
    }
    next_leaf(rt, host, point.node)
}

fn remove_node_adjust_point(rt: &mut JsRuntime, node: NodeId, mut point: Point) -> Point {
    let Some(parent) = parent_of(rt, node) else {
        return point;
    };
    let idx = child_index(rt, parent, node);
    detach_node(rt, node);
    if point.node == parent
        && let Some(idx) = idx
        && point.offset > idx
    {
        point.offset = point
            .offset
            .saturating_sub(1)
            .min(rt.doc.children(parent).len());
    }
    point
}

fn backspace_merge_blocks(
    rt: &mut JsRuntime,
    host: NodeId,
    block: NodeId,
    prev_block: NodeId,
    point: Point,
    cur_empty: bool,
) -> Point {
    if cur_empty {
        let dest = if block_is_visually_empty(rt, host, prev_block) {
            block_start_point(rt, host, prev_block)
        } else {
            block_end_point(rt, host, prev_block)
        };
        detach_node(rt, block);
        return dest;
    }
    if block_is_visually_empty(rt, host, prev_block) {
        detach_node(rt, prev_block);
        return point;
    }
    let caret = block_end_point(rt, host, prev_block);
    move_children_after(rt, block, None, prev_block);
    detach_node(rt, block);
    caret
}

fn forward_merge_blocks(
    rt: &mut JsRuntime,
    host: NodeId,
    block: NodeId,
    next_block: NodeId,
    point: Point,
    cur_empty: bool,
) -> Point {
    if block_is_visually_empty(rt, host, next_block) {
        detach_node(rt, next_block);
        return point;
    }
    if cur_empty {
        for child in rt.doc.children(block) {
            if is_br(rt, child) {
                detach_node(rt, child);
            }
        }
    }
    move_children_after(rt, next_block, None, block);
    detach_node(rt, next_block);
    if cur_empty {
        return block_start_point(rt, host, block);
    }
    point
}

fn delete_backward(
    rt: &mut JsRuntime,
    host: NodeId,
    point: Point,
    word: bool,
    emptied: &mut Vec<NodeId>,
) -> Option<Point> {
    let point = clamp_point(rt, point);
    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        let len = utf16_len(&text);
        let off = point.offset.min(len);
        if off > 0 {
            let start = if word {
                prev_word(&text, off)
            } else {
                prev_cluster(&text, off)
            }
            .min(off.saturating_sub(1));
            if start < off {
                replace_delete_data(rt, point.node, start, off - start, emptied);
                return Some(Point {
                    node: point.node,
                    offset: start,
                });
            }
            return None;
        }
    }
    if let Some(block) = block_of_point(rt, host, point) {
        let empty = block_is_visually_empty(rt, host, block);
        let at_start = empty || !has_content_before(rt, host, block, point);
        if at_start {
            if let Some(prev_block) = adjacent_block_sibling(rt, host, block, false) {
                if !block_is_mergeable(rt, block) || !block_is_mergeable(rt, prev_block) {
                    return None;
                }
                return Some(backspace_merge_blocks(
                    rt, host, block, prev_block, point, empty,
                ));
            }
            return None;
        }
    }
    let prev = previous_leaf_of_point(rt, host, point)?;
    if kind_is_text(rt, prev) {
        let text = text_owned(rt, prev)?;
        let len = utf16_len(&text);
        if len > 0 {
            let start = if word {
                prev_word(&text, len)
            } else {
                prev_cluster(&text, len)
            }
            .min(len.saturating_sub(1));
            if start < len {
                replace_delete_data(rt, prev, start, len - start, emptied);
                return Some(Point {
                    node: prev,
                    offset: start,
                });
            }
        }
        return None;
    }
    if is_br(rt, prev) || is_atomic_element(rt, prev) {
        return Some(remove_node_adjust_point(rt, prev, point));
    }
    None
}

fn delete_forward(
    rt: &mut JsRuntime,
    host: NodeId,
    point: Point,
    word: bool,
    emptied: &mut Vec<NodeId>,
) -> Option<Point> {
    let point = clamp_point(rt, point);
    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        let len = utf16_len(&text);
        let off = point.offset.min(len);
        if off < len {
            let end = if word {
                next_word(&text, off)
            } else {
                next_cluster(&text, off)
            }
            .max(off + 1)
            .min(len);
            if end > off {
                replace_delete_data(rt, point.node, off, end - off, emptied);
                return Some(Point {
                    node: point.node,
                    offset: off,
                });
            }
            return None;
        }
    }
    if let Some(block) = block_of_point(rt, host, point) {
        let empty = block_is_visually_empty(rt, host, block);
        let at_end = empty || !has_content_after(rt, host, block, point);
        if at_end {
            if let Some(next_block) = adjacent_block_sibling(rt, host, block, true) {
                if !block_is_mergeable(rt, block) || !block_is_mergeable(rt, next_block) {
                    return None;
                }
                return Some(forward_merge_blocks(
                    rt, host, block, next_block, point, empty,
                ));
            }
            return None;
        }
    }
    let next = next_leaf_of_point(rt, host, point)?;
    if kind_is_text(rt, next) {
        let text = text_owned(rt, next)?;
        let len = utf16_len(&text);
        if len > 0 {
            let end = if word {
                next_word(&text, 0)
            } else {
                next_cluster(&text, 0)
            }
            .max(1)
            .min(len);
            replace_delete_data(rt, next, 0, end, emptied);
            return Some(Point {
                node: next,
                offset: 0,
            });
        }
        return None;
    }
    if is_br(rt, next) || is_atomic_element(rt, next) {
        return Some(remove_node_adjust_point(rt, next, point));
    }
    None
}

fn insert_break_at(rt: &mut JsRuntime, host: NodeId, point: Point) -> Option<Point> {
    if kind_is_text(rt, point.node) {
        let data = text_owned(rt, point.node)?;
        let len = utf16_len(&data);
        let off = point.offset.min(len);
        let right = utf16_slice(&data, off, len);
        let parent = parent_of(rt, point.node).unwrap_or(host);
        if off == 0 {
            // Insert the break before the text without emptying or deleting it.
            let br = make_br(rt);
            insert_node_at(rt, parent, br, Some(point.node));
            return Some(Point {
                node: point.node,
                offset: 0,
            });
        }
        if off < len {
            replace_data_with_mirror(rt, point.node, off, len - off, "").ok()?;
            rt.dom_mutated = true;
        }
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
        "address" | "article" | "aside" | "blockquote" | "caption" | "dd" | "details"
            | "dialog" | "div" | "dl" | "dt" | "fieldset" | "figcaption" | "figure"
            | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header"
            | "li" | "main" | "nav" | "ol" | "p" | "pre" | "section" | "summary" | "table"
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

fn path_from_ancestor(
    rt: &JsRuntime,
    ancestor: NodeId,
    descendant: NodeId,
) -> Option<Vec<NodeId>> {
    let mut path = Vec::new();
    let mut cur = Some(descendant);
    for _ in 0..4096 {
        let id = cur?;
        path.push(id);
        if id == ancestor {
            path.reverse();
            return Some(path);
        }
        cur = parent_of(rt, id);
    }
    None
}

/// True when `root` contains editable text, a `<br>`, a void/replaced element
/// or a non-editable island.
fn subtree_has_content(rt: &JsRuntime, host: NodeId, root: NodeId) -> bool {
    let mut stack = vec![root];
    for _ in 0..4096 {
        let Some(node) = stack.pop() else { break };
        match rt.doc.nodes.get(node.0).map(|n| &n.kind) {
            Some(NodeKind::Text(t)) => {
                if !t.is_empty() && position_editable(rt, host, node) {
                    return true;
                }
            }
            Some(NodeKind::Comment(_)) | Some(NodeKind::Doctype(_)) | None => {}
            Some(NodeKind::Element(el)) => {
                if is_invisible_subtree(rt, node) {
                    continue;
                }
                if el.tag_name == "br" || is_atomic_element(rt, node) {
                    return true;
                }
                if !position_editable(rt, host, node) {
                    return true;
                }
                stack.extend(rt.doc.children(node));
            }
            _ => {}
        }
    }
    false
}

/// True when editable content precedes `point` inside `block`.
fn has_content_before(rt: &JsRuntime, host: NodeId, block: NodeId, point: Point) -> bool {
    let Some(path) = path_from_ancestor(rt, block, point.node) else {
        return false;
    };
    for pair in path.windows(2) {
        let parent = pair[0];
        let child = pair[1];
        let kids = rt.doc.children(parent);
        if let Some(idx) = kids.iter().position(|&c| c == child)
            && kids[..idx].iter().any(|&c| subtree_has_content(rt, host, c))
        {
            return true;
        }
    }
    match rt.doc.nodes.get(point.node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => {
            let byte = utf16_to_byte(t, point.offset.min(utf16_len(t)));
            byte > 0
        }
        Some(NodeKind::Element(_)) | Some(NodeKind::DocumentFragment) => {
            let kids = rt.doc.children(point.node);
            let off = point.offset.min(kids.len());
            kids[..off].iter().any(|&c| subtree_has_content(rt, host, c))
        }
        _ => false,
    }
}

/// True when editable content follows `point` inside `block`.
fn has_content_after(rt: &JsRuntime, host: NodeId, block: NodeId, point: Point) -> bool {
    let Some(path) = path_from_ancestor(rt, block, point.node) else {
        return false;
    };
    for pair in path.windows(2) {
        let parent = pair[0];
        let child = pair[1];
        let kids = rt.doc.children(parent);
        if let Some(idx) = kids.iter().position(|&c| c == child)
            && kids[idx + 1..].iter().any(|&c| subtree_has_content(rt, host, c))
        {
            return true;
        }
    }
    match rt.doc.nodes.get(point.node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => {
            let byte = utf16_to_byte(t, point.offset.min(utf16_len(t)));
            byte < t.len()
        }
        Some(NodeKind::Element(_)) | Some(NodeKind::DocumentFragment) => {
            let kids = rt.doc.children(point.node);
            let off = point.offset.min(kids.len());
            kids[off..].iter().any(|&c| subtree_has_content(rt, host, c))
        }
        _ => false,
    }
}

fn block_start_point(rt: &JsRuntime, host: NodeId, block: NodeId) -> Point {
    match leftmost_leaf(rt, host, block) {
        Some(leaf) if kind_is_text(rt, leaf) => Point { node: leaf, offset: 0 },
        Some(leaf) => {
            let parent = parent_of(rt, leaf).unwrap_or(block);
            let idx = child_index(rt, parent, leaf).unwrap_or(0);
            Point { node: parent, offset: idx }
        }
        None => Point { node: block, offset: 0 },
    }
}

fn block_end_point(rt: &JsRuntime, host: NodeId, block: NodeId) -> Point {
    match rightmost_leaf(rt, host, block) {
        Some(leaf) if kind_is_text(rt, leaf) => Point {
            node: leaf,
            offset: text_len(rt, leaf),
        },
        Some(leaf) => {
            let parent = parent_of(rt, leaf).unwrap_or(block);
            let idx = child_index(rt, parent, leaf).map(|i| i + 1).unwrap_or(0);
            Point { node: parent, offset: idx }
        }
        None => Point {
            node: block,
            offset: rt.doc.children(block).len(),
        },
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

fn block_is_visually_empty(rt: &JsRuntime, _host: NodeId, block: NodeId) -> bool {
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
                    // Void/replaced elements and non-editable islands are visible content.
                    if is_invisible_subtree(rt, child) || is_atomic_element(rt, child) {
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

/// Tag copied by Enter when splitting a block. Only paragraph-like blocks are
/// cloned; headings, list items, table cells, pre and structural containers
/// use the default paragraph or an inline line break instead.
fn enter_block_kind(tag: &str) -> EnterBlockKind {
    match tag {
        "p" | "div" => EnterBlockKind::Paragraph,
        "li" => EnterBlockKind::ListItem,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => EnterBlockKind::Heading,
        "td" | "th" | "caption" => EnterBlockKind::TableCell,
        "tr" | "table" | "tbody" | "thead" | "tfoot" | "ul" | "ol" | "pre" => {
            EnterBlockKind::Container
        }
        _ => EnterBlockKind::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnterBlockKind {
    Paragraph,
    ListItem,
    Heading,
    TableCell,
    Container,
    Other,
}

/// Returns the default paragraph tag used when Enter must create a paragraph
/// rather than clone the current block. `defaultParagraphSeparator` is not
/// supported by `Document.execCommand` here, so Chrome's default `div` is used.
fn default_paragraph_tag(_rt: &JsRuntime) -> &'static str {
    DEFAULT_PARAGRAPH_TAG
}

fn nearest_list_item(rt: &JsRuntime, host: NodeId, block: NodeId) -> Option<NodeId> {
    let mut cur = Some(block);
    for _ in 0..4096 {
        let id = cur?;
        if id == host {
            return None;
        }
        if let Some(el) = rt.doc.as_element(id)
            && el.tag_name == "li"
        {
            return Some(id);
        }
        cur = parent_of(rt, id);
    }
    None
}

fn nearest_list_container(rt: &JsRuntime, host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let id = cur?;
        if id == host {
            return None;
        }
        if let Some(el) = rt.doc.as_element(id)
            && (el.tag_name == "ul" || el.tag_name == "ol")
        {
            return Some(id);
        }
        cur = parent_of(rt, id);
    }
    None
}

fn item_is_visually_empty(rt: &JsRuntime, host: NodeId, item: NodeId) -> bool {
    let mut stack = vec![item];
    for _ in 0..4096 {
        let Some(node) = stack.pop() else { break };
        for child in rt.doc.children(node) {
            if child == item {
                continue;
            }
            match rt.doc.nodes.get(child.0).map(|n| &n.kind) {
                Some(NodeKind::Text(t)) if utf16_len(t) == 0 => {}
                Some(NodeKind::Text(_)) => return false,
                Some(NodeKind::Comment(_)) => {}
                Some(NodeKind::Element(el)) if el.tag_name == "br" => {}
                Some(NodeKind::Element(_)) => {
                    if is_invisible_subtree(rt, child) || is_atomic_element(rt, child) {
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

/// Inserts a new block after `block` in its parent. When `paragraph_tag` is
/// `Some`, the new block is an empty paragraph with a placeholder `<br>`;
/// otherwise the split tail is moved into a new block of `tag` and no
/// placeholder is added (used when content was moved into the new block).
fn insert_block_after(
    rt: &mut JsRuntime,
    parent: NodeId,
    after: NodeId,
    tag: &str,
    with_placeholder: bool,
) -> NodeId {
    let block = rt.doc.create_element(tag, Namespace::Html, Vec::new());
    if with_placeholder {
        let br = make_br(rt);
        insert_node_at(rt, block, br, None);
    }
    let next = rt.doc.nodes.get(after.0).and_then(|n| n.next_sibling);
    insert_node_at(rt, parent, block, next);
    block
}

/// Escapes an empty `<li>`: the item is removed and a new paragraph is placed
/// after the list (removing the list too when it becomes empty).
fn exit_empty_list_item(rt: &mut JsRuntime, host: NodeId, item: NodeId) -> Option<Point> {
    let list = nearest_list_container(rt, host, item)?;
    let list_parent = parent_of(rt, list)?;
    detach_node(rt, item);
    let new_block = insert_block_after(rt, list_parent, list, default_paragraph_tag(rt), true);
    let list_empty = rt.doc.children(list).iter().all(|&c| {
        matches!(
            rt.doc.nodes.get(c.0).map(|n| &n.kind),
            Some(NodeKind::Text(t)) if t.trim().is_empty()
        ) || matches!(
            rt.doc.nodes.get(c.0).map(|n| &n.kind),
            Some(NodeKind::Comment(_))
        )
    });
    if list_empty {
        detach_node(rt, list);
    }
    Some(Point {
        node: new_block,
        offset: 0,
    })
}

fn insert_paragraph_at(rt: &mut JsRuntime, host: NodeId, point: Point) -> Option<Point> {
    let block = block_of_point(rt, host, point)?;
    if block == host || !host_contains(rt, host, block) || !host_contains(rt, block, point.node) {
        return None;
    }
    let tag = rt.doc.as_element(block)?.tag_name.clone();
    let kind = enter_block_kind(&tag);

    // Headings, table cells, list items and structural containers do not clone.
    if kind == EnterBlockKind::TableCell || kind == EnterBlockKind::Container {
        return None;
    }
    if kind == EnterBlockKind::Heading {
        let start = block_start_point(rt, host, block);
        let end = block_end_point(rt, host, block);
        let cmp_start = compare_points(&rt.doc, point.node, point.offset, start.node, start.offset)?;
        let cmp_end = compare_points(&rt.doc, point.node, point.offset, end.node, end.offset)?;
        let at_start = cmp_start <= 0;
        let at_end = cmp_end >= 0;
        let parent = parent_of(rt, block)?;
        let para_tag = default_paragraph_tag(rt);
        if at_end || (at_start && block_is_visually_empty(rt, host, block)) {
            let new_block = create_paragraph_block(rt, para_tag);
            let next = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
            insert_node_at(rt, parent, new_block, next);
            return Some(Point {
                node: new_block,
                offset: 0,
            });
        }
        if at_start {
            let new_block = create_paragraph_block(rt, para_tag);
            insert_node_at(rt, parent, new_block, Some(block));
            return Some(Point {
                node: new_block,
                offset: 0,
            });
        }
        // Split inside the heading: tail moves to a new default paragraph.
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
            let new_block = rt.doc.create_element(para_tag, Namespace::Html, Vec::new());
            let right_node = make_text(rt, &right);
            insert_node_at(rt, new_block, right_node, None);
            move_children_after(rt, block, Some(point.node), new_block);
            insert_node_at(rt, parent, new_block, rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling));
            return Some(Point {
                node: right_node,
                offset: 0,
            });
        }
        return None;
    }

    if kind == EnterBlockKind::ListItem {
        let item = nearest_list_item(rt, host, block);
        // An empty `li` exits the list instead of creating another empty item.
        if let Some(item) = item
            && item == block
            && item_is_visually_empty(rt, host, item)
        {
            return exit_empty_list_item(rt, host, item);
        }
    }

    let split_tag = match kind {
        EnterBlockKind::Paragraph => tag.as_str(),
        EnterBlockKind::ListItem => tag.as_str(),
        _ => default_paragraph_tag(rt),
    };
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
        let new_block = create_paragraph_block(rt, split_tag);
        let next = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, parent, new_block, next);
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    if at_start {
        let new_block = create_paragraph_block(rt, split_tag);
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
        let new_block = rt.doc.create_element(split_tag, Namespace::Html, Vec::new());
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
        let new_block = rt.doc.create_element(split_tag, Namespace::Html, Vec::new());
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
) {
    let mut changed = Vec::new();
    for (idx, r) in rt.ranges.iter_mut().enumerate() {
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
        if moved {
            changed.push(idx);
        }
    }
    for idx in changed {
        selection::notify_range_changed(rt, idx);
    }
}

/// Merges `second` into `first` (both editable Text children of `parent`) and
/// remaps live ranges and the caret. Only pairs adjacent to the edit caret are
/// merged; unrelated text nodes (framework anchors) are left alone.
fn merge_text_pair(
    rt: &mut JsRuntime,
    host: NodeId,
    parent: NodeId,
    first: NodeId,
    second: NodeId,
    point: &mut Point,
) -> bool {
    if !kind_is_text(rt, first) || !kind_is_text(rt, second) {
        return false;
    }
    if parent_of(rt, first) != Some(parent) || parent_of(rt, second) != Some(parent) {
        return false;
    }
    if !position_editable(rt, host, second) || !position_editable(rt, host, first) {
        return false;
    }
    let first_len = text_len(rt, first);
    let second_data = text_owned(rt, second).unwrap_or_default();
    let second_len = utf16_len(&second_data);
    if first_len == 0 || second_len == 0 {
        // Foreign empty Text nodes (framework markers) must survive.
        return false;
    }
    if replace_data_with_mirror(rt, first, first_len, 0, &second_data).is_err() {
        return false;
    }
    rt.dom_mutated = true;
    remap_ranges_merge(rt, second, first, first_len, second_len);
    let kids = rt.doc.children(parent);
    let first_idx = kids.iter().position(|&c| c == first);
    let second_idx = kids.iter().position(|&c| c == second);
    if point.node == second {
        *point = Point {
            node: first,
            offset: first_len + point.offset.min(second_len),
        };
    } else if point.node == parent
        && let (Some(fi), Some(si)) = (first_idx, second_idx)
        && si > fi
        && point.offset > si
    {
        point.offset = point.offset.saturating_sub(1);
    }
    detach_node(rt, second);
    true
}

/// Removes Text nodes that this edit emptied and moves live ranges off them.
/// Text nodes emptied by other code are never touched.
fn remove_emptied_text(rt: &mut JsRuntime, host: NodeId, point: &mut Point, emptied: &[NodeId]) {
    for &node in emptied {
        if !kind_is_text(rt, node) || text_len(rt, node) != 0 {
            continue;
        }
        let Some(parent) = parent_of(rt, node) else {
            continue;
        };
        if !host_contains(rt, host, parent) {
            continue;
        }
        let kids = rt.doc.children(parent);
        let Some(idx) = kids.iter().position(|&c| c == node) else {
            continue;
        };
        let remap = kids[..idx]
            .iter()
            .rev()
            .find(|&&c| kind_is_text(rt, c) && position_editable(rt, host, c))
            .map(|&c| (c, text_len(rt, c)))
            .or_else(|| {
                kids[idx + 1..]
                    .iter()
                    .find(|&&c| kind_is_text(rt, c) && position_editable(rt, host, c))
                    .map(|&c| (c, 0))
            })
            .unwrap_or((parent, idx));
        remap_ranges_merge(rt, node, remap.0, remap.1, 0);
        if point.node == node {
            *point = Point {
                node: remap.0,
                offset: remap.1,
            };
        } else if point.node == parent && point.offset > idx {
            point.offset = point.offset.saturating_sub(1);
        }
        detach_node(rt, node);
    }
}

/// Normalizes adjacency only around the edit caret: emptiness left by this edit
/// is cleaned, and the caret's Text node is merged with its immediate Text
/// neighbours in the same parent. Unlike the previous implementation this does
/// not walk every ancestor, so framework-managed empty anchors and unrelated
/// text nodes stay intact.
fn normalize_text_at(
    rt: &mut JsRuntime,
    host: NodeId,
    mut point: Point,
    emptied: &[NodeId],
) -> Point {
    if emptied.is_empty() && !kind_is_text(rt, point.node) {
        return point;
    }
    remove_emptied_text(rt, host, &mut point, emptied);
    let parent = if kind_is_text(rt, point.node) {
        parent_of(rt, point.node)
    } else if kind_is_element(rt, point.node) {
        Some(point.node)
    } else {
        None
    };
    let Some(parent) = parent else {
        return point;
    };
    if !host_contains(rt, host, parent) || !position_editable(rt, host, parent) {
        return point;
    }
    let kids = rt.doc.children(parent);
    if kind_is_text(rt, point.node) {
        let Some(idx) = kids.iter().position(|&c| c == point.node) else {
            return point;
        };
        if idx > 0 {
            let _ = merge_text_pair(rt, host, parent, kids[idx - 1], point.node, &mut point);
        }
        let kids = rt.doc.children(parent);
        if let Some(idx) = kids.iter().position(|&c| c == point.node)
            && let Some(&next) = kids.get(idx + 1)
        {
            let _ = merge_text_pair(rt, host, parent, point.node, next, &mut point);
        }
    } else {
        let off = point.offset.min(kids.len());
        if off > 0 && off < kids.len() {
            let _ = merge_text_pair(rt, host, parent, kids[off - 1], kids[off], &mut point);
        }
    }
    point
}

fn char_before_point(rt: &JsRuntime, host: NodeId, point: Point) -> Option<char> {
    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        let len = utf16_len(&text);
        let off = point.offset.min(len);
        if off > 0 {
            let byte = utf16_to_byte(&text, off);
            return text[..byte].chars().next_back();
        }
    }
    let prev = previous_leaf_of_point(rt, host, point)?;
    let prev_point = Point {
        node: prev,
        offset: text_len(rt, prev),
    };
    if block_of_point(rt, host, point) != block_of_point(rt, host, prev_point) {
        return None;
    }
    if kind_is_text(rt, prev) {
        text_owned(rt, prev)?.chars().next_back()
    } else if is_br(rt, prev) {
        None
    } else if is_atomic_element(rt, prev) {
        Some('\u{FFFC}')
    } else {
        None
    }
}

fn char_after_point(rt: &JsRuntime, host: NodeId, point: Point) -> Option<char> {
    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        let len = utf16_len(&text);
        let off = point.offset.min(len);
        if off < len {
            let byte = utf16_to_byte(&text, off);
            return text[byte..].chars().next();
        }
    }
    let next = next_leaf_of_point(rt, host, point)?;
    let next_point = Point {
        node: next,
        offset: 0,
    };
    if block_of_point(rt, host, point) != block_of_point(rt, host, next_point) {
        return None;
    }
    if kind_is_text(rt, next) {
        text_owned(rt, next)?.chars().next()
    } else if is_br(rt, next) {
        None
    } else if is_atomic_element(rt, next) {
        Some('\u{FFFC}')
    } else {
        None
    }
}

/// Chrome inserts U+00A0 for a space that would otherwise collapse: at the
/// start/end of a block line, next to another space, or between inline breaks.
fn space_needs_nbsp(rt: &JsRuntime, host: NodeId, point: Point) -> bool {
    let before = char_before_point(rt, host, point);
    let after = char_after_point(rt, host, point);
    let whitespace = |c: char| c.is_whitespace();
    before.is_none_or(whitespace) || after.is_none_or(whitespace)
}

fn is_composition_input_type(kind: &str) -> bool {
    matches!(
        kind,
        "insertCompositionText" | "insertFromComposition" | "deleteCompositionText"
    )
}

/// Clears an active composition session without touching the DOM. Called on
/// focus changes, caret placement and ordinary edits so a later
/// `composition_update` never selects and deletes unrelated text.
pub fn reset_composition(rt: &mut JsRuntime) {
    rt.composition = None;
}

fn apply_dom_edit(rt: &mut JsRuntime, host: NodeId, kind: &str, insert: &str, word: bool) -> bool {
    rt.contenteditable_goal_x = None;
    if !is_composition_input_type(kind) {
        reset_composition(rt);
    }
    let (mut start, mut end) = selection_points_or_start(rt, host);
    if let Some(cmp) = compare_points(&rt.doc, start.node, start.offset, end.node, end.offset)
        && cmp > 0
    {
        std::mem::swap(&mut start, &mut end);
    }
    let mut emptied: Vec<NodeId> = Vec::new();
    match kind {
        "insertText"
        | "insertFromPaste"
        | "insertCompositionText"
        | "insertFromComposition"
        | "deleteCompositionText" => {
            let had_selection = start != end;
            let point = if had_selection {
                delete_between(rt, host, start, end, &mut emptied)
            } else {
                start
            };
            if insert.is_empty() {
                if !had_selection {
                    return false;
                }
                let point = normalize_text_at(rt, host, point, &emptied);
                set_caret_collapsed(rt, host, point);
                return true;
            }
            let effective;
            let insert = if kind == "insertText"
                && insert == " "
                && space_needs_nbsp(rt, host, point)
            {
                effective = "\u{00A0}".to_owned();
                effective.as_str()
            } else {
                insert
            };
            let Some(caret) = insert_text_at(rt, host, point, insert) else {
                return had_selection;
            };
            let caret = normalize_text_at(rt, host, caret, &emptied);
            set_caret_collapsed(rt, host, caret);
            true
        }
        "deleteContentBackward" | "deleteWordBackward" => {
            let edited = if start != end {
                Some(delete_between(rt, host, start, end, &mut emptied))
            } else {
                delete_backward(
                    rt,
                    host,
                    start,
                    word || kind == "deleteWordBackward",
                    &mut emptied,
                )
            };
            if let Some(point) = edited {
                let point = normalize_text_at(rt, host, point, &emptied);
                set_caret_collapsed(rt, host, point);
                true
            } else {
                false
            }
        }
        "deleteContentForward" | "deleteWordForward" => {
            let edited = if start != end {
                Some(delete_between(rt, host, start, end, &mut emptied))
            } else {
                delete_forward(
                    rt,
                    host,
                    start,
                    word || kind == "deleteWordForward",
                    &mut emptied,
                )
            };
            if let Some(point) = edited {
                let point = normalize_text_at(rt, host, point, &emptied);
                set_caret_collapsed(rt, host, point);
                true
            } else {
                false
            }
        }
        "insertLineBreak" | "insertParagraph" => {
            let had_selection = start != end;
            let point = if had_selection {
                delete_between(rt, host, start, end, &mut emptied)
            } else {
                start
            };
            let entry = if kind == "insertParagraph" && !is_plaintext_only(rt, host) {
                insert_paragraph_at(rt, host, point).or_else(|| insert_break_at(rt, host, point))
            } else {
                insert_break_at(rt, host, point)
            };
            match entry {
                Some(caret) => {
                    let caret = normalize_text_at(rt, host, caret, &emptied);
                    set_caret_collapsed(rt, host, caret);
                    true
                }
                None if had_selection => {
                    let point = normalize_text_at(rt, host, point, &emptied);
                    set_caret_collapsed(rt, host, point);
                    true
                }
                None => false,
            }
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
    if !is_composition_input_type(kind) {
        reset_composition(rt);
    }
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) {
        if is_composition_input_type(kind) {
            reset_composition(rt);
        }
        return false;
    }
    let cancelable = !is_composition_input_type(kind);
    let canceled = dispatch_dom_event(
        rt,
        Some(host),
        DomEventInit {
            event_type: "beforeinput".into(),
            input_type: kind.into(),
            data: data.clone(),
            is_composing,
            bubbles: true,
            cancelable,
            ..Default::default()
        },
    );
    if canceled {
        return false;
    }
    // A beforeinput listener may have detached the host or made it
    // non-editable/moved focus; never apply the edit in that case.
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) {
        if is_composition_input_type(kind) {
            reset_composition(rt);
        }
        return false;
    }
    let focus_ok = rt
        .focused_node
        .is_some_and(|f| f == host || editing_host(rt, f) == Some(host));
    if !focus_ok {
        if is_composition_input_type(kind) {
            reset_composition(rt);
        }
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

fn point_before_node(rt: &JsRuntime, node: NodeId) -> Point {
    let parent = parent_of(rt, node).unwrap_or(node);
    let idx = child_index(rt, parent, node).unwrap_or(0);
    Point {
        node: parent,
        offset: idx,
    }
}

fn point_after_node(rt: &JsRuntime, node: NodeId) -> Point {
    let parent = parent_of(rt, node).unwrap_or(node);
    let idx = child_index(rt, parent, node).map(|i| i + 1).unwrap_or(0);
    Point {
        node: parent,
        offset: idx.min(rt.doc.children(parent).len()),
    }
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
                if is_br(rt, next) || is_atomic_element(rt, next) {
                    return point_after_node(rt, next);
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
                if is_br(rt, prev) || is_atomic_element(rt, prev) {
                    return point_before_node(rt, prev);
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
                if is_br(rt, leaf) || is_atomic_element(rt, leaf) {
                    return point_after_node(rt, leaf);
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
            if is_br(rt, leaf) || is_atomic_element(rt, leaf) {
                return point_before_node(rt, leaf);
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
    reset_composition(rt);
    rt.contenteditable_goal_x = None;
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
    let mut goal_x = stored_goal;
    if goal_x.is_none()
        && let Some(layout) = layout
        && let Some(rect) = ferrum_layout::content_editable_caret_rect_at(
            layout,
            &mut rt.fonts,
            &rt.doc,
            host,
            focus.node,
            focus.offset,
            zoom,
        )
    {
        goal_x = Some(rect.x);
    }
    let goal_x = goal_x.unwrap_or(0.0);
    let layout_target = layout.and_then(|layout| {
        ferrum_layout::content_editable_vertical_target(
            layout,
            &mut rt.fonts,
            &rt.doc,
            host,
            focus.node,
            focus.offset,
            zoom,
            down,
            goal_x,
        )
    });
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

/// Vertical caret movement for an in-heap iframe realm. The layout tree stored
/// in the realm metadata uses mirror node IDs, so the focus point is mapped
/// live -> mirror, queried against the layout, and the result mapped back.
/// Callers refresh the layout with `ensure_child_layout(realm)` beforehand;
/// this keeps Up/Down on the current visual line instead of jumping to the
/// beginning/end of the editing host.
fn move_caret_vertical_mirror(
    rt: &mut JsRuntime,
    host: NodeId,
    realm: u16,
    key: Key,
    mods: Modifiers,
    zoom: f32,
) -> bool {
    let down = key == Key::Down;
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
    let mapped = {
        let Some((layout, live_to_mirror, mirror_to_live, Some(mirror_doc), _, _)) =
            rt.realms.hit_test_layout_for(realm)
        else {
            return false;
        };
        let Some(mhost) = live_to_mirror.get(&host).copied() else {
            return false;
        };
        let Some(mnode) = live_to_mirror.get(&focus.node).copied() else {
            return false;
        };
        let mut goal_x = stored_goal;
        if goal_x.is_none()
            && let Some(rect) = ferrum_layout::content_editable_caret_rect_at(
                layout.as_ref(),
                &mut rt.fonts,
                mirror_doc.as_ref(),
                mhost,
                mnode,
                focus.offset,
                zoom,
            )
        {
            goal_x = Some(rect.x);
        }
        let goal_x = goal_x.unwrap_or(0.0);
        let Some((mirror_node, offset)) = ferrum_layout::content_editable_vertical_target(
            layout.as_ref(),
            &mut rt.fonts,
            mirror_doc.as_ref(),
            mhost,
            mnode,
            focus.offset,
            zoom,
            down,
            goal_x,
        ) else {
            return false;
        };
        let Some(&live_node) = mirror_to_live.get(&mirror_node) else {
            return false;
        };
        (Point {
            node: live_node,
            offset,
        }, goal_x)
    };
    let (target, goal_x) = mapped;
    let target = normalize_point(rt, host, target);
    rt.contenteditable_goal_x = Some((host, goal_x));
    if mods.shift {
        set_selection_directed(rt, host, anchor, target);
    } else {
        set_caret_collapsed(rt, host, target);
    }
    true
}

/// Key entry point for an active in-heap frame realm. Uses the realm's
/// published mirror layout for Up/Down and otherwise delegates to
/// [`handle_key_with_layout`].
pub fn handle_key_with_mirror_layout(
    rt: &mut JsRuntime,
    host: NodeId,
    realm: u16,
    key: Key,
    mods: Modifiers,
    repeat: bool,
    zoom: f32,
) -> bool {
    if !is_editing_host(rt, host) {
        return false;
    }
    if matches!(key, Key::Up | Key::Down)
        && !mods.alt
        && move_caret_vertical_mirror(rt, host, realm, key, mods, zoom)
    {
        return true;
    }
    handle_key_with_layout(rt, host, key, mods, repeat, None, zoom)
}

#[derive(Debug, Clone)]
pub(crate) struct CompositionState {
    pub host: NodeId,
    pub start: Point,
    pub end: Point,
    pub data: String,
}

fn host_focused(rt: &JsRuntime, host: NodeId) -> bool {
    rt.focused_node
        .is_some_and(|f| f == host || editing_host(rt, f) == Some(host))
}

fn dispatch_composition_event(
    rt: &mut JsRuntime,
    host: NodeId,
    ty: &str,
    data: &str,
    cancelable: bool,
) -> bool {
    dispatch_dom_event(
        rt,
        Some(host),
        DomEventInit {
            event_type: ty.into(),
            data: Some(data.to_owned()),
            bubbles: true,
            cancelable,
            ..Default::default()
        },
    )
}

/// Verifies that the recorded composition range still contains exactly the
/// intermediate composition text inside the focused host. If the DOM or
/// selection was changed elsewhere, callers drop the session instead of
/// selecting a stale range and deleting unrelated text.
fn composition_state_valid(rt: &JsRuntime, host: NodeId, state: &CompositionState) -> bool {
    if state.host != host
        || !connected_to_document(rt, host)
        || !is_editing_host(rt, host)
        || !host_focused(rt, host)
    {
        return false;
    }
    if !valid_point(rt, state.start) || !valid_point(rt, state.end) {
        return false;
    }
    if !host_contains(rt, host, state.start.node)
        || !host_contains(rt, host, state.end.node)
        || !position_editable(rt, host, state.start.node)
        || !position_editable(rt, host, state.end.node)
    {
        return false;
    }
    if state.start == state.end {
        return state.data.is_empty();
    }
    if !kind_is_text(rt, state.start.node) {
        return false;
    }
    if state.start.node != state.end.node || !kind_is_text(rt, state.start.node) {
        return false;
    }
    let Some(text) = text_owned(rt, state.start.node) else {
        return false;
    };
    if state.start.offset > state.end.offset || state.end.offset > utf16_len(&text) {
        return false;
    }
    let recorded = utf16_slice(&text, state.start.offset, state.end.offset);
    recorded.as_str() == state.data.as_str()
}

fn composition_state_from_caret(
    rt: &JsRuntime,
    host: NodeId,
    caret: Point,
    data_len: usize,
) -> (Point, Point) {
    let end = normalize_point(rt, host, caret);
    if data_len > 0
        && kind_is_text(rt, end.node)
        && end.offset >= data_len
    {
        let start = Point {
            node: end.node,
            offset: end.offset - data_len,
        };
        (start, end)
    } else {
        (end, end)
    }
}

fn clear_composition_for_host(rt: &mut JsRuntime, host: NodeId) {
    let matches_host = rt.composition.as_ref().is_some_and(|s| s.host == host);
    if matches_host {
        rt.composition = None;
    }
}

/// Starts a trusted IME composition session on `host` and dispatches
/// `compositionstart`. A previous session (including a repeated start on the
/// same host) is finished with `compositionend` first. The host must be
/// focused and editable.
pub fn composition_start(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        clear_composition_for_host(rt, host);
        return false;
    }
    if let Some(prev) = rt.composition.take() {
        let _ = dispatch_composition_event(rt, prev.host, "compositionend", &prev.data, false);
    }
    ensure_caret_in_host(rt, host);
    let (start, _) = selection_points_or_start(rt, host);
    rt.composition = Some(CompositionState {
        host,
        start,
        end: start,
        data: String::new(),
    });
    dispatch_composition_event(rt, host, "compositionstart", data, true);
    true
}

/// Updates the active composition text. Intermediate updates use the UI
/// Events input type `insertCompositionText` (or `deleteCompositionText` when
/// the composition becomes empty); both `beforeinput` for composition input
/// types and `compositionupdate` are non-cancelable.
pub fn composition_update(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        clear_composition_for_host(rt, host);
        return false;
    }
    let Some(state) = rt
        .composition
        .as_ref()
        .filter(|s| s.host == host)
        .cloned()
    else {
        return false;
    };
    if !composition_state_valid(rt, host, &state) {
        clear_composition_for_host(rt, host);
        return false;
    }
    dispatch_composition_event(rt, host, "compositionupdate", data, false);
    let has_old = state.start != state.end || !state.data.is_empty();
    let delete_kind = data.is_empty() && has_old;
    let kind = if delete_kind {
        "deleteCompositionText"
    } else {
        "insertCompositionText"
    };
    let inserted = if delete_kind { "" } else { data };
    let event_data = if delete_kind {
        None
    } else {
        Some(data.to_owned())
    };
    set_selection_directed(rt, host, state.start, state.end);
    let changed = apply_input_events(rt, host, kind, inserted, false, event_data, true);
    if changed
        && let Some(caret) = current_points(rt, host).map(|(s, _)| s)
    {
        let data_len = if delete_kind { 0 } else { utf16_len(data) };
        let (start, end) = composition_state_from_caret(rt, host, caret, data_len);
        if let Some(active) = rt.composition.as_mut().filter(|s| s.host == host) {
            active.start = start;
            active.end = end;
            active.data = data.to_owned();
        }
    }
    true
}

/// Commits the active composition. A non-empty result is applied with
/// `insertFromComposition` (replacing the intermediate range), an empty result
/// removes it with `deleteCompositionText`; then `compositionend` is
/// dispatched. `isComposing` is false for the commit input event.
pub fn composition_end(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        clear_composition_for_host(rt, host);
        return false;
    }
    let Some(state) = rt.composition.take() else {
        return false;
    };
    if state.host != host {
        rt.composition = Some(state);
        return false;
    }
    if !composition_state_valid(rt, host, &state) {
        let _ = dispatch_composition_event(rt, host, "compositionend", data, false);
        return true;
    }
    let has_old = state.start != state.end || !state.data.is_empty();
    if has_old || !data.is_empty() {
        set_selection_directed(rt, host, state.start, state.end);
        if data.is_empty() {
            if has_old {
                let _ = apply_input_events(
                    rt,
                    host,
                    "deleteCompositionText",
                    "",
                    false,
                    None,
                    false,
                );
            }
        } else {
            let _ = apply_input_events(
                rt,
                host,
                "insertFromComposition",
                data,
                false,
                Some(data.to_owned()),
                false,
            );
        }
    }
    dispatch_composition_event(rt, host, "compositionend", data, false);
    true
}

/// Cancels an active composition: removes its intermediate text with
/// `deleteCompositionText` and ends the session with an empty `data` payload.
pub fn composition_cancel(rt: &mut JsRuntime, host: NodeId) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        clear_composition_for_host(rt, host);
        return false;
    }
    let Some(state) = rt.composition.take() else {
        return false;
    };
    if state.host != host {
        rt.composition = Some(state);
        return false;
    }
    if !composition_state_valid(rt, host, &state) {
        let _ = dispatch_composition_event(rt, host, "compositionend", "", false);
        return true;
    }
    let has_old = state.start != state.end || !state.data.is_empty();
    if has_old {
        set_selection_directed(rt, host, state.start, state.end);
        let _ = apply_input_events(
            rt,
            host,
            "deleteCompositionText",
            "",
            false,
            None,
            true,
        );
    }
    dispatch_composition_event(rt, host, "compositionend", "", false);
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
    let doc_root = rt.doc.tree_root(host);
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
