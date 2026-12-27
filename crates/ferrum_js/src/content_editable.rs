//! Native editing for `contenteditable` editing hosts and `designMode`.
//!
//! The host-side input pipeline calls these helpers for printable text,
//! deletion, Enter and caret movement. Selection state lives in the document's
//! live `Selection` (backed by `JsRuntime::ranges`), and DOM changes go through
//! the same CharacterData / child-list hooks as script-driven edits so live
//! ranges, mirror documents and mutation observers stay in sync.

use crate::character_data::replace_data_with_mirror;
use crate::dom_traversal_range::{
    RangeState, compare_points, notify_dom_post_insert, notify_dom_pre_remove, range_to_string,
    utf16_slice,
};
use crate::selection;
use crate::vm::JsRuntime;
use crate::web_apis::{
    DomEventInit, dispatch_dom_event, is_editable_content, process_connected_nodes,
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

/// The document whose `designMode` covers `node`, if any. Design mode makes
/// the document's own tree editable with the body as the editing host, but
/// never reaches into a shadow tree: an explicit editor inside a shadow root
/// stays the host of its content while the document is in design mode.
fn design_mode_document(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    let root = rt.doc.tree_root(node);
    matches!(rt.doc.nodes.get(root.0).map(|n| &n.kind), Some(NodeKind::Document))
        .then_some(root)
        .filter(|root| design_mode_on(rt, *root))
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

/// Empty `Text` node created by this engine as a caret anchor directly after
/// a line-break `<br>`. Placeholders are tracked explicitly by `NodeId` in
/// `JsRuntime::caret_placeholders`, so a foreign empty anchor sitting after a
/// user `<br>` is never rewritten by typing.
fn is_caret_placeholder(rt: &JsRuntime, node: NodeId) -> bool {
    if !kind_is_text(rt, node) || text_len(rt, node) != 0 {
        return false;
    }
    if !rt.caret_placeholders.contains(&node) {
        return false;
    }
    let Some(parent) = parent_of(rt, node) else {
        return false;
    };
    if rt
        .doc
        .nodes
        .get(node.0)
        .and_then(|n| n.next_sibling)
        .is_some()
    {
        return false;
    }
    rt.doc.nodes.get(node.0).and_then(|n| n.prev_sibling).is_some_and(|prev| {
        is_br(rt, prev)
            && rt.doc.as_element(parent).is_some_and(|el| {
                el.tag_name != "br" && is_editable_content(rt, parent)
            })
    })
}

/// Inserts an empty caret Text immediately after `br` (not at the end of
/// `parent`, where following inline content would swallow the caret) and
/// records it as our own placeholder.
fn insert_caret_placeholder(rt: &mut JsRuntime, parent: NodeId, br: NodeId) -> NodeId {
    if rt.caret_placeholders.len() > 256 {
        let doc = &rt.doc;
        let placeholders = &mut rt.caret_placeholders;
        placeholders.retain(|id| doc.contains(*id));
    }
    let placeholder = make_text(rt, "");
    let before = rt.doc.nodes.get(br.0).and_then(|n| n.next_sibling);
    insert_node_at(rt, parent, placeholder, before);
    rt.caret_placeholders.insert(placeholder);
    placeholder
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

/// Subtrees that are never rendered and never edited (skipped without becoming
/// an atomic island).
fn is_invisible_subtree(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc.as_element(node).is_some_and(|el| {
        matches!(el.tag_name.as_str(), "script" | "style" | "template" | "noscript")
    })
}

/// Replaced/rendered elements treated as one editing unit. Non-rendered
/// metadata elements (`source`, `track`, `param`, `area`, `base`, `link`,
/// `meta`, `col`) and `wbr` are excluded; `picture` is a container around its
/// rendered `<img>`. `br` is handled separately as a line break.
fn is_void_replaced_tag(tag: &str) -> bool {
    matches!(
        tag,
        "img"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "iframe"
            | "canvas"
            | "video"
            | "audio"
            | "object"
            | "embed"
            | "svg"
            | "math"
            | "hr"
            | "meter"
            | "progress"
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
    !is_editable_content(rt, node)
}

/// True when `node` is still attached to a `Document` tree, including through
/// a shadow-root host link (`composed_root` walks shadow host chains).
fn connected_to_document(rt: &JsRuntime, node: NodeId) -> bool {
    let root = rt.doc.composed_root(node);
    matches!(
        rt.doc.nodes.get(root.0).map(|n| &n.kind),
        Some(NodeKind::Document)
    )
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

/// Parent in the editing tree used by mutations: the ordinary DOM parent
/// only. Unlike `Document::flat_parent`, the walk never continues through a
/// `<slot>` or from a shadow root to its host, so an editor stays inside its
/// own tree: select-all, delete and insert only touch real DOM children of
/// the editing host, never a slotted light-DOM editor or the light-DOM
/// children of an editable shadow host. Editability itself is still resolved
/// through the flat tree by `is_editable_content`.
fn mutation_parent(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    parent_of(rt, node)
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
/// Editability is resolved through the flat tree by `is_editable_content`.
pub fn is_editing_host(rt: &JsRuntime, nid: NodeId) -> bool {
    let Some(el) = rt.doc.as_element(nid) else {
        return false;
    };
    if el.namespace != Namespace::Html || is_form_control_tag(&el.tag_name) {
        return false;
    }
    if design_mode_document(rt, nid).is_some() {
        return rt.doc.body() == Some(nid)
            || (rt.doc.body().is_none() && rt.doc.document_element() == Some(nid));
    }
    if !is_editable_content(rt, nid) {
        return false;
    }
    let parent = mutation_parent(rt, nid);
    match parent {
        Some(p) if rt.doc.as_element(p).is_some() => !is_editable_content(rt, p),
        _ => true,
    }
}

/// Returns the editing host that owns `node`, if it is inside editable content.
/// Editability is resolved through the flat tree (`is_editable_content`), but
/// the host itself is found along the mutation chain (DOM parents plus the
/// shadow host boundary, never through a `<slot>`) so select-all, delete and
/// insert operate on its real DOM children.
pub fn editing_host(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    if !rt.doc.contains(node) || is_form_control(rt, node) {
        return None;
    }
    if design_mode_document(rt, node).is_some() {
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
                if is_editable_content(rt, id) {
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

/// Returns the nearest enclosing editing host, even when `node` itself is in a
/// `contenteditable=false` island or a form control. Used to keep focus on the
/// outer host instead of a `tabindex` wrapper.
pub fn enclosing_editing_host(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let id = cur?;
        if is_editing_host(rt, id) {
            return Some(id);
        }
        cur = parent_of(rt, id);
    }
    None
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
                if is_form_control(rt, id) || !is_editable_content(rt, id) {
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
            // Empty Text nodes are framework anchors, not caret targets.
            if text_len(rt, child) > 0 && position_editable(rt, host, child) {
                return Some(child);
            }
            continue;
        }
        if rt.doc.as_element(child).is_some() {
            if is_skipped_subtree(rt, child) {
                continue;
            }
            if !is_editable_content(rt, child) {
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
            // Empty Text nodes are framework anchors, not caret targets.
            if text_len(rt, child) > 0 && position_editable(rt, host, child) {
                return Some(child);
            }
            continue;
        }
        if rt.doc.as_element(child).is_some() {
            if is_skipped_subtree(rt, child) {
                continue;
            }
            if !is_editable_content(rt, child) {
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
    reset_composition(rt);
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
    rt.caret_placeholders.remove(&node);
    rt.temporary_nbsp.remove(&node);
    crate::frames::live::detach_in_mirror(rt, node);
    detach_node_local(rt, node);
}

/// Detaches a node locally without touching its mirror; used after a
/// single-turn mirror helper already applied the same removal. Bookkeeping
/// such as `caret_placeholders` and `temporary_nbsp` is intentionally kept
/// here: callers that re-attach the node (moves and splits) must not lose the
/// editor metadata, while real removals clear it in `detach_node`.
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

fn node_in_subtree(rt: &JsRuntime, root: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { return false };
        if id == root {
            return true;
        }
        cur = parent_of(rt, id);
    }
    false
}

/// Moves an attached node while keeping live Range endpoints that were inside
/// its subtree attached to the same nodes/offsets instead of collapsing them
/// to the old parent offset during the pre-remove hook.
///
/// A Range whose endpoints straddle the moved subtree boundary would otherwise
/// become inverted when only the in-subtree endpoint is restored (for example
/// start inside moved `<b>` and end in the old parent's next offset). Only
/// endpoints of fully contained Ranges are preserved; a straddling Range is
/// normalized to the move destination point after insertion.
fn move_node_preserving_ranges(
    rt: &mut JsRuntime,
    node: NodeId,
    new_parent: NodeId,
    before: Option<NodeId>,
) -> bool {
    if rt.doc.nodes.get(node.0).is_none() {
        return false;
    }
    let attached = parent_of(rt, node).is_some();
    // (range idx, both endpoints inside?, original start, original end)
    let mut saved: Vec<(
        usize,
        bool,
        Option<(NodeId, usize)>,
        Option<(NodeId, usize)>,
    )> = Vec::new();
    if attached {
        for (idx, r) in rt.ranges.iter().enumerate() {
            let start_inside = node_in_subtree(rt, node, r.start_container);
            let end_inside = node_in_subtree(rt, node, r.end_container);
            if start_inside || end_inside {
                saved.push((
                    idx,
                    start_inside && end_inside,
                    start_inside.then_some((r.start_container, r.start_offset)),
                    end_inside.then_some((r.end_container, r.end_offset)),
                ));
            }
        }
        // Preserve caret-placeholder and temporary-NBSP bookkeeping: the node
        // is re-attached right below, so this is a move, not a removal.
        crate::frames::live::detach_in_mirror(rt, node);
        detach_node_local(rt, node);
    }
    insert_node_at(rt, new_parent, node, before);
    let fallback_index = rt
        .doc
        .children(new_parent)
        .iter()
        .position(|&c| c == node)
        .unwrap_or(rt.doc.children(new_parent).len());
    let fallback = (
        new_parent,
        fallback_index.min(rt.doc.children(new_parent).len()),
    );
    let mut changed = Vec::new();
    for (idx, both, start, end) in saved {
        if let Some(r) = rt.ranges.get_mut(idx) {
            let mut moved = false;
            if both {
                if let Some((container, offset)) = start
                    && (r.start_container != container || r.start_offset != offset)
                {
                    r.start_container = container;
                    r.start_offset = offset;
                    moved = true;
                }
                if let Some((container, offset)) = end
                    && (r.end_container != container || r.end_offset != offset)
                {
                    r.end_container = container;
                    r.end_offset = offset;
                    moved = true;
                }
            } else {
                // Straddling Range: collapse to the move destination instead
                // of leaving start > end.
                if r.start_container != fallback.0 || r.start_offset != fallback.1 {
                    r.start_container = fallback.0;
                    r.start_offset = fallback.1;
                    moved = true;
                }
                if r.end_container != fallback.0 || r.end_offset != fallback.1 {
                    r.end_container = fallback.0;
                    r.end_offset = fallback.1;
                    moved = true;
                }
            }
            if moved {
                changed.push(idx);
            }
        }
    }
    for &idx in &changed {
        selection::notify_range_changed(rt, idx);
    }
    // Defensive normalization for any other path that may have produced an
    // inverted Range around this move (prefer a collapsed range at start).
    let mut clamped = Vec::new();
    for (idx, r) in rt.ranges.iter_mut().enumerate() {
        if let Some(cmp) = compare_points(
            &rt.doc,
            r.start_container,
            r.start_offset,
            r.end_container,
            r.end_offset,
        ) && cmp > 0
        {
            r.end_container = r.start_container;
            r.end_offset = r.start_offset;
            clamped.push(idx);
        }
    }
    for idx in clamped {
        if !changed.contains(&idx) {
            selection::notify_range_changed(rt, idx);
        }
    }
    true
}

/// Re-targets live Range endpoints inside a Text node being split by Enter:
/// endpoints after `at` follow the tail into `right_text`.
fn remap_ranges_split(
    rt: &mut JsRuntime,
    from_text: NodeId,
    right_text: NodeId,
    at: usize,
    tail_len: usize,
) {
    let mut changed = Vec::new();
    for (idx, r) in rt.ranges.iter_mut().enumerate() {
        let mut moved = false;
        if r.start_container == from_text {
            if r.start_offset > at {
                r.start_container = right_text;
                r.start_offset = (r.start_offset - at).min(tail_len);
                moved = true;
            } else if r.start_offset == at
                && r.end_container == from_text
                && r.end_offset > at
            {
                r.start_container = right_text;
                r.start_offset = 0;
                moved = true;
            }
        }
        if r.end_container == from_text && r.end_offset > at {
            r.end_container = right_text;
            r.end_offset = (r.end_offset - at).min(tail_len);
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

/// Moves tracked temporary-NBSP offsets at/after `split_at` from the left Text
/// to the newly created right Text (shifted by `split_at`).
fn transfer_temporary_nbsp_tail(
    rt: &mut JsRuntime,
    left: NodeId,
    right: NodeId,
    split_at: usize,
) {
    let Some(offsets) = rt.temporary_nbsp.get(&left).cloned() else {
        return;
    };
    let mut left_kept = std::collections::HashSet::new();
    let mut right_moved = std::collections::HashSet::new();
    for off in offsets {
        if off < split_at {
            left_kept.insert(off);
        } else {
            right_moved.insert(off - split_at);
        }
    }
    if left_kept.is_empty() {
        rt.temporary_nbsp.remove(&left);
    } else {
        rt.temporary_nbsp.insert(left, left_kept);
    }
    if !right_moved.is_empty() {
        rt.temporary_nbsp.insert(right, right_moved);
    }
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
        if text_len(rt, point.node) == 0 {
            // Never mutate an existing empty Text node (framework anchor or
            // our own caret placeholder): insert a fresh text sibling and
            // keep the anchor/placeholder empty for its owner.
            let parent = parent_of(rt, point.node)?;
            let fresh = make_text(rt, text);
            insert_node_at(rt, parent, fresh, Some(point.node));
            return Some(Point {
                node: fresh,
                offset: utf16_len(text),
            });
        }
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
            && text_len(rt, children[off]) > 0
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
            if kind_is_text(rt, prev)
                && text_len(rt, prev) > 0
                && position_editable(rt, host, prev)
            {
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
            | "dt"
            | "dd"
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
            Some(NodeKind::Text(t)) if whitespace_is_collapsible_at(rt, id, t) => {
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
        let dest = if block_is_visually_empty(rt, prev_block) {
            block_start_point(rt, host, prev_block)
        } else {
            block_end_point(rt, host, prev_block)
        };
        detach_node(rt, block);
        return dest;
    }
    if block_is_visually_empty(rt, prev_block) {
        detach_node(rt, prev_block);
        return point;
    }
    // Caret stays at the merge junction (end of the previous content), before
    // the moved children of the block being removed.
    let caret = block_end_point(rt, host, prev_block);
    move_children_for_merge(rt, prev_block, block);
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
    if block_is_visually_empty(rt, next_block) {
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
    move_children_for_merge(rt, block, next_block);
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
    let block = block_or_host_of_point(rt, host, point);
    if let Some(block) = block
        && block != host
    {
        let empty = block_is_visually_empty(rt, block);
        let at_start = empty || !has_content_before(rt, host, block, point);
        if at_start
            && let Some(prev_block) = adjacent_block_sibling(rt, host, block, false)
        {
            if !block_is_mergeable(rt, block) || !block_is_mergeable(rt, prev_block) {
                return None;
            }
            return Some(backspace_merge_blocks(
                rt, host, block, prev_block, point, empty,
            ));
        }
        // No adjacent block sibling: fall through to leaf handling so atoms /
        // void / islands at the boundary can still be removed. Character
        // deletion from a leaf in another block is rejected below.
    }
    let prev = previous_leaf_of_point(rt, host, point)?;
    if kind_is_text(rt, prev) {
        let prev_block = block_or_host_of_point(rt, host, Point {
            node: prev,
            offset: 0,
        });
        if prev_block != block {
            return None;
        }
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
    let block = block_or_host_of_point(rt, host, point);
    if let Some(block) = block
        && block != host
    {
        let empty = block_is_visually_empty(rt, block);
        let at_end = empty || !has_content_after(rt, host, block, point);
        if at_end
            && let Some(next_block) = adjacent_block_sibling(rt, host, block, true)
        {
            if !block_is_mergeable(rt, block) || !block_is_mergeable(rt, next_block) {
                return None;
            }
            return Some(forward_merge_blocks(
                rt, host, block, next_block, point, empty,
            ));
        }
        // No adjacent block sibling: allow removing an atom/void boundary
        // leaf; reject character deletion across different blocks below.
    }
    let next = next_leaf_of_point(rt, host, point)?;
    if kind_is_text(rt, next) {
        let next_block = block_or_host_of_point(rt, host, Point {
            node: next,
            offset: 0,
        });
        if next_block != block {
            return None;
        }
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
    let Some(container) = enclosing_block_or_host(rt, host, point.node) else {
        return None;
    };
    if let Some(el) = rt.doc.as_element(container)
        && enter_block_kind(&el.tag_name) == EnterBlockKind::Structural
    {
        // Never insert a `<br>` directly inside tr/table/tbody/ul/ol/dl.
        return None;
    }
    if kind_is_text(rt, point.node) {
        let data = text_owned(rt, point.node)?;
        let len = utf16_len(&data);
        let off = point.offset.min(len);
        let parent = parent_of(rt, point.node).unwrap_or(host);
        if off == 0 {
            // Insert the break before the text without emptying or deleting it.
            let br = make_br(rt);
            insert_node_at(rt, parent, br, Some(point.node));
            if len > 0 {
                return Some(Point {
                    node: point.node,
                    offset: 0,
                });
            }
            if is_caret_placeholder(rt, point.node) {
                return Some(Point {
                    node: point.node,
                    offset: 0,
                });
            }
            let placeholder = insert_caret_placeholder(rt, parent, br);
            return Some(Point {
                node: placeholder,
                offset: 0,
            });
        }
        let br = make_br(rt);
        let next = rt.doc.nodes.get(point.node.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, parent, br, next);
        if off >= len {
            // Caret after the break: reuse an existing non-empty text sibling
            // when possible, otherwise create our own caret placeholder.
            if let Some(next) = next
                && kind_is_text(rt, next)
                && text_len(rt, next) > 0
                && position_editable(rt, host, next)
            {
                return Some(Point {
                    node: next,
                    offset: 0,
                });
            }
            let placeholder = insert_caret_placeholder(rt, parent, br);
            return Some(Point {
                node: placeholder,
                offset: 0,
            });
        }
        let right = utf16_slice(&data, off, len);
        let tail_len = utf16_len(&right);
        let right_node = make_text(rt, &right);
        transfer_temporary_nbsp_tail(rt, point.node, right_node, off);
        insert_node_at(rt, parent, right_node, next);
        remap_ranges_split(rt, point.node, right_node, off, tail_len);
        replace_data_with_mirror(rt, point.node, off, len - off, "").ok()?;
        rt.dom_mutated = true;
        Some(Point {
            node: right_node,
            offset: 0,
        })
    } else if kind_is_element(rt, point.node) {
        if enter_block_kind(
            rt.doc
                .as_element(point.node)
                .map(|el| el.tag_name.as_str())
                .unwrap_or(""),
        ) == EnterBlockKind::Structural
        {
            return None;
        }
        let kids = rt.doc.children(point.node);
        let off = point.offset.min(kids.len());
        let before = kids.get(off).copied();
        let br = make_br(rt);
        insert_node_at(rt, point.node, br, before);
        let after = rt.doc.nodes.get(br.0).and_then(|n| n.next_sibling);
        if let Some(next) = after
            && kind_is_text(rt, next)
            && text_len(rt, next) > 0
            && position_editable(rt, host, next)
        {
            return Some(Point {
                node: next,
                offset: 0,
            });
        }
        let placeholder = insert_caret_placeholder(rt, point.node, br);
        Some(Point {
            node: placeholder,
            offset: 0,
        })
    } else {
        None
    }
}

/// Nearest block (or `host` itself) around `node`. Used to reject line breaks
/// that would create invalid children of structural containers.
fn enclosing_block_or_host(rt: &JsRuntime, host: NodeId, node: NodeId) -> Option<NodeId> {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let id = cur?;
        if id == host {
            return Some(host);
        }
        if let Some(el) = rt.doc.as_element(id)
            && is_block_tag(&el.tag_name)
        {
            return Some(id);
        }
        cur = parent_of(rt, id);
    }
    Some(host)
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

/// Host itself when caret content sits directly in the host's inline flow;
/// otherwise the nearest containing block.
fn block_or_host_of_point(rt: &JsRuntime, host: NodeId, point: Point) -> Option<NodeId> {
    if let Some(block) = block_of_point(rt, host, point) {
        return Some(block);
    }
    if host_contains(rt, host, point.node) {
        return Some(host);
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

fn create_paragraph_block(rt: &mut JsRuntime, source: NodeId, tag: &str) -> NodeId {
    let block = create_split_block(rt, source, tag);
    let br = make_br(rt);
    insert_node_at(rt, block, br, None);
    block
}

/// True when `node` is a block-level HTML element or contains one in its
/// subtree. Used to decide whether children may be moved into a phrasing-only
/// container during a block merge.
fn subtree_has_block_level(rt: &JsRuntime, node: NodeId) -> bool {
    let mut stack = vec![node];
    for _ in 0..4096 {
        let Some(id) = stack.pop() else { break };
        if let Some(el) = rt.doc.as_element(id)
            && el.namespace == Namespace::Html
            && is_block_tag(&el.tag_name)
        {
            return true;
        }
        stack.extend(rt.doc.children(id));
    }
    false
}

/// HTML phrasing-only containers that must never receive block descendants
/// when adjacent blocks are merged.
fn block_accepts_block_children(rt: &JsRuntime, node: NodeId) -> bool {
    rt.doc.as_element(node).is_none_or(|el| {
        el.namespace != Namespace::Html
            || !matches!(
                el.tag_name.as_str(),
                "p" | "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "summary"
            )
    })
}

/// Moves children of `source` into `target` during a block merge. Block-level
/// children are always kept out of phrasing-only containers (such as `<p>`):
/// compatible mergeable, editable blocks are unwrapped recursively and their
/// content merged into `target`. Further blocks and non-mergeable blocks (for
/// example a table, list or a `contenteditable=false` island) are moved as
/// siblings before `anchor` in source order, so a phrasing-only `target` never
/// gets invalid block descendants and protected islands stay atomic. `source`
/// itself is detached by the caller.
fn move_children_for_merge(rt: &mut JsRuntime, target: NodeId, source: NodeId) {
    move_children_for_merge_with(rt, target, source, source, true);
}

/// Returns true when at least one child (directly or through a nested merge)
/// was placed outside `target` as a sibling before `anchor`. Callers must
/// switch following content to the same sibling position once that happens so
/// source order is preserved across arbitrary nesting depth.
fn move_children_for_merge_with(
    rt: &mut JsRuntime,
    target: NodeId,
    source: NodeId,
    anchor: NodeId,
    allow_merge_first: bool,
) -> bool {
    let mut can_append = true;
    let mut can_merge_first = allow_merge_first;
    let mut emitted_siblings = false;
    for child in rt.doc.children(source) {
        if !subtree_has_block_level(rt, child) {
            if can_append {
                move_node_preserving_ranges(rt, child, target, None);
            } else {
                let parent = parent_of(rt, target).unwrap_or(target);
                move_node_preserving_ranges(rt, child, parent, Some(anchor));
                emitted_siblings = true;
            }
            continue;
        }
        if block_accepts_block_children(rt, target) {
            move_node_preserving_ranges(rt, child, target, None);
            continue;
        }
        if can_merge_first && block_level_child_mergeable(rt, child) {
            can_merge_first = false;
            // A nested merge that emitted sibling blocks switches the rest of
            // this level to the same sibling position so source order holds.
            if move_children_for_merge_with(rt, target, child, anchor, true) {
                can_append = false;
                emitted_siblings = true;
            }
            detach_node(rt, child);
            continue;
        }
        can_merge_first = false;
        can_append = false;
        let parent = parent_of(rt, target).unwrap_or(target);
        move_node_preserving_ranges(rt, child, parent, Some(anchor));
        emitted_siblings = true;
    }
    emitted_siblings
}

/// True when a block-level child of `source` may be unwrapped into `target`.
/// Non-editable islands (including inherited `contenteditable="false"`) are
/// never unwrapped: they are moved as atomic sibling blocks instead.
fn block_level_child_mergeable(rt: &JsRuntime, child: NodeId) -> bool {
    rt.doc.as_element(child).is_some_and(|el| {
        el.namespace == Namespace::Html
            && is_block_tag(&el.tag_name)
            && mergeable_block_tag(&el.tag_name)
            && is_editable_content(rt, child)
    })
}

/// ASCII whitespace that HTML collapses. U+00A0 (NBSP) and other non-ASCII
/// spacing characters are always visible content.
fn is_collapsible_whitespace(s: &str) -> bool {
    s.chars()
        .all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
}

fn white_space_preserves(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "pre" | "pre-wrap" | "pre-line" | "break-spaces" => Some(true),
        "normal" | "nowrap" => Some(false),
        _ => None,
    }
}

fn inline_white_space_preserves(raw: &str) -> Option<bool> {
    let mut result = None;
    for decl in ferrum_css::parse_declarations(raw) {
        if decl.property.eq_ignore_ascii_case("white-space") {
            if let Some(v) = white_space_preserves(&decl.value) {
                result = Some(v);
            }
        }
    }
    result
}

fn cssom_white_space_preserves(items: &[(String, String, bool)]) -> Option<bool> {
    let mut result = None;
    for (property, value, _) in items {
        if property.eq_ignore_ascii_case("white-space") {
            if let Some(v) = white_space_preserves(value) {
                result = Some(v);
            }
        }
    }
    result
}

/// Resolves whether whitespace at `node` is preserved (`white-space: pre` /
/// `pre-wrap` / `pre-line` / `break-spaces`). Uses the published computed
/// style map (which includes inherited values), then walks ancestors and
/// checks inline `style`/CSSOM declarations and the UA `<pre>` default when
/// styles have not been published yet.
fn node_preserves_whitespace(rt: &JsRuntime, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        if let Some(el) = rt.doc.as_element(id) {
            if let Some(items) = el.cssom_style.as_ref() {
                if let Some(value) = cssom_white_space_preserves(items) {
                    return value;
                }
            }
            if let Some(raw) = el.get_attr("style") {
                if let Some(value) = inline_white_space_preserves(raw) {
                    return value;
                }
            }
        }
        if let Some(style) = rt.view.styles.get(&id) {
            return matches!(
                style.white_space,
                ferrum_css::WhiteSpace::Pre
                    | ferrum_css::WhiteSpace::PreWrap
            );
        }
        if let Some(el) = rt.doc.as_element(id)
            && el.namespace == Namespace::Html
            && el.tag_name == "pre"
        {
            return true;
        }
        // Text nodes inherit from their element parent; styles map may not
        // contain Text entries, so continue to the parent element.
        cur = rt.doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    false
}

fn whitespace_is_collapsible_at(rt: &JsRuntime, node: NodeId, text: &str) -> bool {
    is_collapsible_whitespace(text) && !node_preserves_whitespace(rt, node)
}

/// True when `child` is visible content for trailing-placeholder checks:
/// comments, collapsible-whitespace-only Text (including empty anchors) and
/// invisible subtrees are not content; preserved whitespace stays visible.
fn is_visible_block_content(rt: &JsRuntime, child: NodeId) -> bool {
    if is_invisible_subtree(rt, child) {
        return false;
    }
    match rt.doc.nodes.get(child.0).map(|n| &n.kind) {
        Some(NodeKind::Comment(_)) | Some(NodeKind::Doctype(_)) => false,
        Some(NodeKind::Text(t)) => !whitespace_is_collapsible_at(rt, child, t),
        Some(NodeKind::Element(_)) => true,
        _ => false,
    }
}

fn block_is_visually_empty(rt: &JsRuntime, block: NodeId) -> bool {
    let mut stack = vec![block];
    let mut br_count = 0usize;
    for _ in 0..4096 {
        let Some(node) = stack.pop() else { break };
        let kids = rt.doc.children(node);
        for (idx, child) in kids.iter().copied().enumerate() {
            match rt.doc.nodes.get(child.0).map(|n| &n.kind) {
                Some(NodeKind::Text(t)) if utf16_len(t) == 0 => {}
                Some(NodeKind::Text(t)) if whitespace_is_collapsible_at(rt, child, t) => {}
                Some(NodeKind::Text(_)) => return false,
                Some(NodeKind::Comment(_)) | Some(NodeKind::Doctype(_)) => {}
                Some(NodeKind::Element(_)) if is_invisible_subtree(rt, child) => {}
                Some(NodeKind::Element(el)) if el.tag_name == "br" => {
                    // Only a single trailing placeholder break keeps a block
                    // empty; comments, empty/whitespace Text anchors and
                    // invisible subtrees after it are not visible content.
                    br_count += 1;
                    if br_count > 1
                        || kids[idx + 1..].iter().any(|&c| is_visible_block_content(rt, c))
                    {
                        return false;
                    }
                }
                Some(NodeKind::Element(_)) => {
                    if is_atomic_element(rt, child) {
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

/// How Enter splits the current block. Mirrors Chrome's model: p/div/li and
/// definition/other block wrappers keep their own tag, headings create a
/// default paragraph, table cells use an inline break, and structural
/// containers never receive a blind `<br>` child.
fn enter_block_kind(tag: &str) -> EnterBlockKind {
    match tag {
        "p" | "div" => EnterBlockKind::Paragraph,
        "li" => EnterBlockKind::ListItem,
        "dt" | "dd" => EnterBlockKind::DefinitionItem,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => EnterBlockKind::Heading,
        "td" | "th" | "caption" => EnterBlockKind::TableCell,
        "pre" | "form" => EnterBlockKind::LineBreak,
        "tr" | "table" | "tbody" | "thead" | "tfoot" | "ul" | "ol" | "dl" => {
            EnterBlockKind::Structural
        }
        _ => EnterBlockKind::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnterBlockKind {
    Paragraph,
    ListItem,
    DefinitionItem,
    Heading,
    TableCell,
    LineBreak,
    Structural,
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

/// Escapes an empty `<li>`: removes the item and inserts a default paragraph.
/// If items follow the empty item, the list is split into two lists with the
/// paragraph between them; an empty list container is removed.
fn has_list_material(rt: &JsRuntime, nodes: &[NodeId]) -> bool {
    nodes.iter().any(|&c| {
        if is_invisible_subtree(rt, c) {
            return false;
        }
        match rt.doc.nodes.get(c.0).map(|n| &n.kind) {
            Some(NodeKind::Element(el)) if el.tag_name == "br" => false,
            Some(NodeKind::Element(_)) => true,
            Some(NodeKind::Text(t)) => !whitespace_is_collapsible_at(rt, c, t),
            _ => false,
        }
    })
}

fn exit_empty_list_item(rt: &mut JsRuntime, host: NodeId, item: NodeId) -> Option<Point> {
    let list = nearest_list_container(rt, host, item)?;
    let list_parent = parent_of(rt, list)?;
    let kids = rt.doc.children(list);
    let item_idx = kids.iter().position(|&c| c == item)?;
    let following: Vec<NodeId> = kids[item_idx + 1..].to_vec();
    let preceding_material = has_list_material(rt, &kids[..item_idx]);
    let following_material = has_list_material(rt, &following);
    let para_tag = default_paragraph_tag(rt);
    let owner_doc = rt.doc.nodes.get(list.0).map(|n| n.owner_doc).unwrap_or(rt.doc.root());
    if following_material {
        let new_list = clone_inline_shallow(rt, list)?;
        for child in following {
            move_node_preserving_ranges(rt, child, new_list, None);
        }
        detach_node(rt, item);
        let after_list = rt.doc.nodes.get(list.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, list_parent, new_list, after_list);
        if !preceding_material {
            detach_node(rt, list);
        }
        let new_block = create_block_with_owner_doc(rt, para_tag, owner_doc);
        let br = make_br(rt);
        insert_node_at(rt, new_block, br, None);
        insert_node_at(rt, list_parent, new_block, Some(new_list));
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    detach_node(rt, item);
    let list_has_material = has_list_material(rt, &rt.doc.children(list));
    let new_block = create_block_with_owner_doc(rt, para_tag, owner_doc);
    let br = make_br(rt);
    insert_node_at(rt, new_block, br, None);
    if list_has_material {
        let next = rt.doc.nodes.get(list.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, list_parent, new_block, next);
    } else {
        let next = rt.doc.nodes.get(list.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, list_parent, new_block, next);
        detach_node(rt, list);
    }
    Some(Point {
        node: new_block,
        offset: 0,
    })
}

fn clone_inline_shallow(rt: &mut JsRuntime, node: NodeId) -> Option<NodeId> {
    rt.doc.as_element(node)?;
    let clone = rt.doc.clone_node(node, false);
    let _ = rt.doc.remove_attribute(clone, "id");
    if let Some(owner) = rt.doc.nodes.get(node.0).map(|n| n.owner_doc) {
        rt.doc.nodes[clone.0].owner_doc = owner;
    }
    Some(clone)
}

fn create_block_with_owner(rt: &mut JsRuntime, tag: &str, block: NodeId) -> NodeId {
    let node = rt.doc.create_element(tag, Namespace::Html, Vec::new());
    if let Some(owner) = rt.doc.nodes.get(block.0).map(|n| n.owner_doc) {
        rt.doc.nodes[node.0].owner_doc = owner;
    }
    node
}

/// Creates the trailing block for a split. When the split keeps the source
/// tag (`p`→`p`, `div`→`div`, `li`→`li`, ...), the source block's attributes
/// are copied except `id`, matching Chrome and the previous `execCommand`
/// implementation; headings split into the default paragraph tag and do not
/// inherit source attributes.
fn create_split_block(rt: &mut JsRuntime, block: NodeId, split_tag: &str) -> NodeId {
    let same_tag = rt
        .doc
        .as_element(block)
        .is_some_and(|el| el.tag_name == split_tag);
    if same_tag
        && let Some(clone) = clone_inline_shallow(rt, block)
    {
        return clone;
    }
    create_block_with_owner(rt, split_tag, block)
}

fn create_block_with_owner_doc(rt: &mut JsRuntime, tag: &str, owner: NodeId) -> NodeId {
    let node = rt.doc.create_element(tag, Namespace::Html, Vec::new());
    rt.doc.nodes[node.0].owner_doc = owner;
    node
}

fn attach_moved_node(rt: &mut JsRuntime, node: NodeId, parent: NodeId) {
    if parent_of(rt, node).is_some() {
        move_node_preserving_ranges(rt, node, parent, None);
    } else {
        insert_node_at(rt, parent, node, None);
    }
}

/// Splits `block` at an arbitrary point inside its inline descendants. A Text
/// node split in the middle keeps its left prefix and moves the right suffix
/// (with live Ranges after the split offset) into the new block; inline
/// ancestors (`<b>`, `<span>`, ...) are cloned shallowly without `id` so the
/// tail keeps its formatting. `split_tag` is inserted right after `block`.
fn split_block_at_point(
    rt: &mut JsRuntime,
    host: NodeId,
    block: NodeId,
    point: Point,
    split_tag: &str,
) -> Option<Point> {
    if !host_contains(rt, host, block) || !host_contains(rt, block, point.node) {
        return None;
    }
    let block_parent = parent_of(rt, block)?;
    let new_block = create_split_block(rt, block, split_tag);
    let mut path_child: NodeId;
    let mut child_kept: bool;
    let mut tail_nodes: Vec<NodeId> = Vec::new();

    if point.node == block {
        let kids = rt.doc.children(block);
        let off = point.offset.min(kids.len());
        if off == 0 || off >= kids.len() {
            return None;
        }
        let next = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, block_parent, new_block, next);
        for child in kids.into_iter().skip(off) {
            move_node_preserving_ranges(rt, child, new_block, None);
        }
        let _ = ensure_block_caret_placeholder(rt, host, new_block);
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }

    if kind_is_text(rt, point.node) {
        let text = text_owned(rt, point.node)?;
        let len = utf16_len(&text);
        let off = point.offset.min(len);
        if off >= len {
            path_child = point.node;
            child_kept = true;
        } else if off == 0 {
            path_child = point.node;
            child_kept = false;
        } else {
            let parent = parent_of(rt, point.node)?;
            let right_data = utf16_slice(&text, off, len);
            let tail_len = utf16_len(&right_data);
            let right = make_text(rt, &right_data);
            if let Some(owner) = rt.doc.nodes.get(point.node.0).map(|n| n.owner_doc) {
                rt.doc.nodes[right.0].owner_doc = owner;
            }
            transfer_temporary_nbsp_tail(rt, point.node, right, off);
            let next = rt.doc.nodes.get(point.node.0).and_then(|n| n.next_sibling);
            insert_node_at(rt, parent, right, next);
            remap_ranges_split(rt, point.node, right, off, tail_len);
            replace_data_with_mirror(rt, point.node, off, len - off, "").ok()?;
            rt.dom_mutated = true;
            path_child = right;
            child_kept = false;
        }
    } else if kind_is_element(rt, point.node) {
        let kids = rt.doc.children(point.node);
        let off = point.offset.min(kids.len());
        if off == 0 {
            path_child = point.node;
            child_kept = false;
        } else if off >= kids.len() {
            path_child = point.node;
            child_kept = true;
        } else {
            let clone = clone_inline_shallow(rt, point.node)?;
            for child in kids.into_iter().skip(off) {
                move_node_preserving_ranges(rt, child, clone, None);
            }
            path_child = point.node;
            child_kept = true;
            tail_nodes.push(clone);
        }
    } else {
        return None;
    }

    let mut parent = parent_of(rt, path_child)?;
    loop {
        let kids = rt.doc.children(parent);
        let idx_child = kids.iter().position(|&c| c == path_child)?;
        let following: Vec<NodeId> = kids[idx_child + 1..].to_vec();
        let level_tail: Vec<NodeId> = if child_kept {
            let mut out = tail_nodes.clone();
            out.extend(following);
            out
        } else {
            let mut out = Vec::with_capacity(following.len() + 1);
            out.push(path_child);
            out.extend(following);
            out
        };
        if parent == block {
            for node in level_tail {
                attach_moved_node(rt, node, new_block);
            }
            break;
        }
        let all_tail = !child_kept && idx_child == 0;
        if all_tail {
            path_child = parent;
            child_kept = false;
            tail_nodes.clear();
            parent = parent_of(rt, path_child)?;
            continue;
        }
        if level_tail.is_empty() {
            path_child = parent;
            child_kept = true;
            tail_nodes.clear();
            parent = parent_of(rt, path_child)?;
            continue;
        }
        let clone = clone_inline_shallow(rt, parent)?;
        for node in level_tail {
            attach_moved_node(rt, node, clone);
        }
        path_child = parent;
        child_kept = true;
        tail_nodes = vec![clone];
        parent = parent_of(rt, path_child)?;
    }

    let next = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
    insert_node_at(rt, block_parent, new_block, next);
    Some(ensure_block_caret_placeholder(rt, host, new_block))
}

/// True when the block subtree already contains a visible `<br>`.
fn block_contains_br(rt: &JsRuntime, block: NodeId) -> bool {
    let mut stack = vec![block];
    for _ in 0..4096 {
        let Some(node) = stack.pop() else { break };
        for child in rt.doc.children(node) {
            if is_invisible_subtree(rt, child) {
                continue;
            }
            if rt
                .doc
                .as_element(child)
                .is_some_and(|el| el.tag_name == "br")
            {
                return true;
            }
            stack.push(child);
        }
    }
    false
}

/// Inserts a caret placeholder (`<br>`) at the start of a freshly created
/// trailing block when its moved content is visually empty (only comments or
/// empty/whitespace-only inline wrappers) and no break already creates a line.
/// Returns the block start point so the caret does not attach to the comment
/// or empty anchor.
fn ensure_block_caret_placeholder(
    rt: &mut JsRuntime,
    host: NodeId,
    new_block: NodeId,
) -> Point {
    if block_is_visually_empty(rt, new_block) && !block_contains_br(rt, new_block) {
        let br = make_br(rt);
        let before = rt.doc.nodes.get(new_block.0).and_then(|n| n.first_child);
        insert_node_at(rt, new_block, br, before);
    }
    block_start_point(rt, host, new_block)
}

fn insert_paragraph_at(rt: &mut JsRuntime, host: NodeId, point: Point) -> Option<Point> {
    let block = match block_of_point(rt, host, point) {
        Some(block) => block,
        // Host-level inline flow has no block to split; Enter is a line break.
        None => return insert_break_at(rt, host, point),
    };
    if block == host || !host_contains(rt, host, block) || !host_contains(rt, block, point.node) {
        return None;
    }
    let tag = rt.doc.as_element(block)?.tag_name.clone();
    let kind = enter_block_kind(&tag);

    match kind {
        EnterBlockKind::Structural => return None,
        EnterBlockKind::TableCell | EnterBlockKind::LineBreak => {
            return insert_break_at(rt, host, point);
        }
        EnterBlockKind::ListItem => {
            if nearest_list_item(rt, host, block) == Some(block)
                && block_is_visually_empty(rt, block)
            {
                return exit_empty_list_item(rt, host, block);
            }
        }
        _ => {}
    }

    let split_tag = match kind {
        EnterBlockKind::Heading => default_paragraph_tag(rt),
        _ => tag.as_str(),
    };
    let start = block_start_point(rt, host, block);
    let end = block_end_point(rt, host, block);
    let cmp_start = compare_points(&rt.doc, point.node, point.offset, start.node, start.offset)?;
    let cmp_end = compare_points(&rt.doc, point.node, point.offset, end.node, end.offset)?;
    let at_start = cmp_start <= 0;
    let at_end = cmp_end >= 0;
    let empty = block_is_visually_empty(rt, block);
    let parent = parent_of(rt, block)?;

    if at_end || (at_start && empty) {
        let new_block = create_paragraph_block(rt, block, split_tag);
        let next = rt.doc.nodes.get(block.0).and_then(|n| n.next_sibling);
        insert_node_at(rt, parent, new_block, next);
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    if at_start {
        let new_block = create_paragraph_block(rt, block, split_tag);
        insert_node_at(rt, parent, new_block, Some(block));
        return Some(Point {
            node: new_block,
            offset: 0,
        });
    }
    split_block_at_point(rt, host, block, point, split_tag)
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

/// Merges `second` into `first` (both non-empty editable Text children of
/// `parent`) by appending its data and remapping live ranges/caret, then
/// detaches `second`. Only immediate non-empty Text neighbours of the edit
/// caret are merged; empty framework anchors and unrelated text nodes are left
/// untouched, so this destructive merge is intentionally limited to `normalize_text_at`.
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
    // Append locally first, then hand the mirrored child document the
    // append, range remap and removal in a single turn.
    if crate::character_data::replace_data_raw(rt, first, first_len, 0, &second_data, false)
        .is_err()
    {
        return false;
    }
    let mirrored = crate::frames::live::merge_text_in_mirror(rt, first, second, &second_data);
    if let Some(second_set) = rt.temporary_nbsp.remove(&second) {
        let entry = rt.temporary_nbsp.entry(first).or_default();
        for off in second_set {
            entry.insert(first_len + off);
        }
    }
    rt.dom_mutated = true;
    let kids = rt.doc.children(parent);
    let first_idx = kids.iter().position(|&c| c == first);
    let second_idx = kids.iter().position(|&c| c == second);
    // The boundary before the removed Text node moves to the end of the
    // surviving node, matching `Node.normalize()`.
    let boundary = match (first_idx, second_idx) {
        (Some(fi), Some(si)) if si > fi => Some((parent, si)),
        _ => None,
    };
    remap_ranges_merge(rt, second, first, first_len, second_len, boundary);
    if point.node == second {
        *point = Point {
            node: first,
            offset: first_len + point.offset.min(second_len),
        };
    } else if point.node == parent
        && let (Some(fi), Some(si)) = (first_idx, second_idx)
        && si > fi
    {
        if point.offset == si {
            *point = Point {
                node: first,
                offset: first_len,
            };
        } else if point.offset > si {
            point.offset = point.offset.saturating_sub(1);
        }
    }
    if mirrored {
        detach_node_local(rt, second);
    } else {
        detach_node(rt, second);
    }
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
        let remap = if idx > 0
            && kind_is_text(rt, kids[idx - 1])
            && position_editable(rt, host, kids[idx - 1])
        {
            (kids[idx - 1], text_len(rt, kids[idx - 1]))
        } else if idx + 1 < kids.len()
            && kind_is_text(rt, kids[idx + 1])
            && position_editable(rt, host, kids[idx + 1])
        {
            (kids[idx + 1], 0)
        } else {
            // Do not skip intervening <br>/img/island to a non-adjacent Text:
            // leave the caret at the deleted node's parent/index boundary.
            (parent, idx)
        };
        remap_ranges_merge(rt, node, remap.0, remap.1, 0, None);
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
        // Element point: merge immediate editable Text siblings around the
        // offset only; comments and empty anchor Text nodes between them are
        // never skipped or removed.
        let off = point.offset.min(kids.len());
        if off > 0
            && off < kids.len()
            && kind_is_text(rt, kids[off - 1])
            && kind_is_text(rt, kids[off])
        {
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
/// Inside whitespace-preserving contexts (`white-space: pre`/`pre-wrap`/
/// `pre-line`/`break-spaces`) an ordinary U+0020 already survives, so the
/// typed space is kept as-is instead of changing document content.
fn space_needs_nbsp(rt: &JsRuntime, host: NodeId, point: Point) -> bool {
    if node_preserves_whitespace(rt, point.node) {
        return false;
    }
    let before = char_before_point(rt, host, point);
    let after = char_after_point(rt, host, point);
    let whitespace = |c: char| c.is_whitespace();
    before.is_none_or(whitespace) || after.is_none_or(whitespace)
}

/// Chrome-like temporary-NBSP rebalancing: only NBSP positions that the
/// editor itself inserted as temporary collapsible spaces are turned back into
/// U+0020 once the space becomes an ordinary interior space. Document-authored
/// or pasted U+00A0 is preserved untouched.
fn rebalance_temporary_nbsp(rt: &mut JsRuntime, caret: Point, insert: &str) {
    if insert.is_empty() || !kind_is_text(rt, caret.node) {
        return;
    }
    let Some(data) = text_owned(rt, caret.node) else {
        return;
    };
    let end = caret.offset.min(utf16_len(&data));
    let ins_len = utf16_len(insert);
    if end < ins_len {
        return;
    }
    let start = end - ins_len;
    if utf16_slice(&data, start, end).as_str() != insert {
        return;
    }
    let first = insert.chars().next();
    let last = insert.chars().next_back();
    let mut offsets = Vec::new();
    if first.is_some_and(|c| !c.is_whitespace()) && start > 0 {
        let byte = utf16_to_byte(&data, start);
        let before = &data[..byte];
        let prev_char = before.chars().next_back();
        if prev_char == Some('\u{00A0}')
            && rt
                .temporary_nbsp
                .get(&caret.node)
                .is_some_and(|set| set.contains(&(start - 1)))
        {
            let prev_byte = before.len() - '\u{00A0}'.len_utf8();
            let before_nbsp = before[..prev_byte].chars().next_back();
            if before_nbsp.is_some_and(|c| !c.is_whitespace()) {
                offsets.push(start - 1);
            }
        }
    }
    if last.is_some_and(|c| !c.is_whitespace()) {
        let byte = utf16_to_byte(&data, end);
        let after = &data[byte..];
        let mut chars = after.chars();
        if chars.next() == Some('\u{00A0}')
            && rt
                .temporary_nbsp
                .get(&caret.node)
                .is_some_and(|set| set.contains(&end))
        {
            let next_after = chars.next();
            if next_after.is_some_and(|c| !c.is_whitespace()) {
                offsets.push(end);
            }
        }
    }
    offsets.sort_unstable();
    offsets.dedup();
    for off in offsets.into_iter().rev() {
        if replace_data_with_mirror(rt, caret.node, off, 1, " ").is_ok() {
            rt.dom_mutated = true;
            if let Some(set) = rt.temporary_nbsp.get_mut(&caret.node) {
                set.remove(&off);
                if set.is_empty() {
                    rt.temporary_nbsp.remove(&caret.node);
                }
            }
        }
    }
}

fn is_composition_input_type(kind: &str) -> bool {
    matches!(
        kind,
        "insertCompositionText" | "insertFromComposition" | "deleteCompositionText"
    )
}

/// Emits `compositionend` on `host` when the node still exists in the arena.
/// Used by the single composition-session completion helper and explicit end.
fn emit_composition_end(rt: &mut JsRuntime, host: NodeId, data: &str) {
    if rt.doc.nodes.get(host.0).is_some() {
        let _ = dispatch_composition_event(rt, host, "compositionend", data, false);
    }
}

/// Completes an active composition session (if any) with a non-cancelable
/// `compositionend` carrying the current composition data. Called on blur,
/// click/place_caret, ordinary input, node loss and stale ranges so a session
/// is never dropped silently.
pub fn reset_composition(rt: &mut JsRuntime) {
    if let Some(state) = rt.composition.take() {
        let data = state.data.clone();
        emit_composition_end(rt, state.host, &data);
    }
}

fn dispatch_beforeinput_event(
    rt: &mut JsRuntime,
    host: NodeId,
    kind: &str,
    data: Option<String>,
    is_composing: bool,
    cancelable: bool,
) -> bool {
    dispatch_dom_event(
        rt,
        Some(host),
        DomEventInit {
            event_type: "beforeinput".into(),
            input_type: kind.into(),
            data,
            is_composing,
            bubbles: true,
            cancelable,
            ..Default::default()
        },
    )
}

fn dispatch_input_event(
    rt: &mut JsRuntime,
    host: NodeId,
    kind: &str,
    data: Option<String>,
    is_composing: bool,
) {
    let _ = dispatch_dom_event(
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

fn mark_edited_dom(rt: &mut JsRuntime, host: NodeId) {
    rt.doc.mark_tree_mutated(host);
    rt.dom_mutated = true;
    rt.view.invalidate();
}

fn apply_dom_edit(rt: &mut JsRuntime, host: NodeId, kind: &str, insert: &str, word: bool) -> bool {
    apply_dom_edit_with_range(rt, host, kind, insert, word, None)
}

/// Core edit application. When `forced_range` is present the edit uses those
/// recorded points instead of the live selection (composition updates and
/// execCommand), so event handlers cannot redirect it to unrelated text.
fn apply_dom_edit_with_range(
    rt: &mut JsRuntime,
    host: NodeId,
    kind: &str,
    insert: &str,
    word: bool,
    forced_range: Option<(Point, Point)>,
) -> bool {
    rt.contenteditable_goal_x = None;
    let (mut start, mut end) = match forced_range {
        Some((s, e)) => (s, e),
        None => selection_points_or_start(rt, host),
    };
    if !valid_point(rt, start)
        || !valid_point(rt, end)
        || !host_contains(rt, host, start.node)
        || !host_contains(rt, host, end.node)
        || !position_editable(rt, host, start.node)
        || !position_editable(rt, host, end.node)
    {
        return false;
    }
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
                    // Preserve the historical no-op contract for
                    // execCommand('insertText') with empty data: report
                    // success so input:insertText is still dispatched.
                    return kind == "insertText";
                }
                let point = normalize_text_at(rt, host, point, &emptied);
                set_caret_collapsed(rt, host, point);
                return true;
            }
            let mut substituted_nbsp = false;
            let effective;
            let insert = if kind == "insertText"
                && insert == " "
                && space_needs_nbsp(rt, host, point)
            {
                substituted_nbsp = true;
                effective = "\u{00A0}".to_owned();
                effective.as_str()
            } else {
                insert
            };
            let Some(caret) = insert_text_at(rt, host, point, insert) else {
                return had_selection;
            };
            if kind == "insertText" {
                // Only NBSP characters introduced by our own U+0020 -> U+00A0
                // substitution are temporary and may be rebalanced later;
                // explicit U+00A0 input and document/paste NBSPs stay intact.
                if substituted_nbsp && kind_is_text(rt, caret.node) {
                    let start = caret.offset.saturating_sub(utf16_len(insert));
                    crate::character_data::note_temporary_nbsp_insert(
                        rt,
                        caret.node,
                        start,
                        insert,
                    );
                }
                rebalance_temporary_nbsp(rt, caret, insert);
            }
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
            let entry = if kind == "insertParagraph" {
                insert_paragraph_at(rt, host, point)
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

/// Applies an editing command at an explicit Range without dispatching
/// events. Used by `document.execCommand` so it shares Enter, NBSP and local
/// Text normalization rules with native keyboard editing.
pub(crate) fn apply_edit_range_command(
    rt: &mut JsRuntime,
    host: NodeId,
    kind: &str,
    insert: &str,
    word: bool,
    start: Point,
    end: Point,
) -> bool {
    apply_dom_edit_with_range(rt, host, kind, insert, word, Some((start, end)))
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
    let canceled = dispatch_beforeinput_event(
        rt,
        host,
        kind,
        data.clone(),
        is_composing,
        cancelable,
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
        mark_edited_dom(rt, host);
        dispatch_input_event(rt, host, kind, data, is_composing);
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
    reset_composition(rt);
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
    let computed_goal = stored_goal.or_else(|| caret.map(|rect| rect.x));
    let target = match layout_target {
        Some((node, offset)) => Point { node, offset },
        None => dom_vertical_target(rt, host, focus, down),
    };
    let target = normalize_point(rt, host, target);
    if let Some(goal_x) = computed_goal {
        rt.contenteditable_goal_x = Some((host, goal_x));
    }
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
            // Enter always reports/uses insertParagraph (including
            // plaintext-only hosts); Shift+Enter is insertLineBreak.
            let kind = if mods.shift {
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
    reset_composition(rt);
    let down = key == Key::Down;
    // Selections live per composed document, so a host inside a shadow tree
    // resolves to the document that owns the selection, not to the shadow root.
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
        // One geometry pass per key press, as in the non-mirror path: the
        // caret and the vertical target share the same host run index and
        // line contexts.
        let Some((caret, target)) = ferrum_layout::content_editable_vertical_step(
            layout.as_ref(),
            &mut rt.fonts,
            mirror_doc.as_ref(),
            mhost,
            mnode,
            focus.offset,
            zoom,
            down,
            stored_goal,
        ) else {
            return false;
        };
        let Some((mirror_node, offset)) = target else {
            return false;
        };
        let Some(&live_node) = mirror_to_live.get(&mirror_node) else {
            return false;
        };
        (
            Point {
                node: live_node,
                offset,
            },
            stored_goal.or(Some(caret.x)),
        )
    };
    let (target, computed_goal) = mapped;
    let target = normalize_point(rt, host, target);
    if let Some(goal_x) = computed_goal {
        rt.contenteditable_goal_x = Some((host, goal_x));
    }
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

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompositionState {
    pub host: NodeId,
    pub start: Point,
    pub end: Point,
    pub data: String,
    /// Text selected when composition started; used to validate a pending
    /// selection-replacement range before the first update.
    pub selected_text: String,
    /// True after at least one update applied composition text. Before the
    /// first update `start..end` is the user's original selection, not
    /// intermediate composition text, so cancel/end must not delete it.
    pub applied: bool,
    /// Tree mutation generation of the host's document when the session
    /// started. Used before the first update to notice DOM edits that moved
    /// the live selection away from the recorded original selection.
    pub tree_generation: u64,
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

fn range_text_between(rt: &JsRuntime, mut start: Point, mut end: Point) -> String {
    if let Some(cmp) = compare_points(&rt.doc, start.node, start.offset, end.node, end.offset)
        && cmp > 0
    {
        std::mem::swap(&mut start, &mut end);
    }
    let range = RangeState::new(start.node, start.offset, end.node, end.offset);
    range_to_string(&rt.doc, &range)
}

fn composition_is_current(rt: &JsRuntime, state: &CompositionState) -> bool {
    rt.composition.as_ref().is_some_and(|current| {
        current.host == state.host
            && current.start == state.start
            && current.end == state.end
            && current.data == state.data
            && current.selected_text == state.selected_text
            && current.applied == state.applied
            && current.tree_generation == state.tree_generation
    })
}

fn finish_composition_if_current(rt: &mut JsRuntime, expected: &CompositionState) -> bool {
    if !composition_is_current(rt, expected) {
        return false;
    }
    if let Some(state) = rt.composition.take() {
        let data = state.data.clone();
        emit_composition_end(rt, state.host, &data);
        return true;
    }
    false
}

fn finish_composition_for_host(
    rt: &mut JsRuntime,
    host: NodeId,
    data_override: Option<&str>,
) -> bool {
    let Some(state) = rt.composition.take() else {
        return false;
    };
    if state.host != host {
        rt.composition = Some(state);
        return false;
    }
    let data = data_override
        .map(str::to_owned)
        .unwrap_or_else(|| state.data.clone());
    emit_composition_end(rt, host, &data);
    true
}

/// Bounds for an edit in a composition session.
///
/// Before the first update the live selection is authoritative: handlers may
/// have edited `Text` before the caret, which shifts the live range, and the
/// recorded `state.start..end` coordinates become stale. When the session or a
/// handler has not mutated the document, a selection-only change keeps the
/// bounds captured before the handler (`initial`), so listeners cannot
/// redirect the edit to unrelated text. A missing live caret invalidates the
/// session without inserting.
///
/// After at least one update applied composition text, the recorded range must
/// still contain exactly `state.data` (or the original selected text when the
/// update cleared the composition); handlers may change the selection but
/// never redirect the edit to unrelated text.
fn composition_edit_bounds(
    rt: &JsRuntime,
    host: NodeId,
    state: &CompositionState,
    initial: Option<(Point, Point)>,
) -> Option<(Point, Point)> {
    if !composition_host_valid(rt, host, state) {
        return None;
    }
    if !state.applied {
        // Before the first update the saved range is only the user's original
        // selection. A handler may have edited Text before the caret (shifting
        // the live selection); once the document mutated, the live selection
        // is authoritative. A handler that only changes the selection keeps
        // `initial` bounds, and a host with no live caret invalidates the
        // session so no stale offset is ever used.
        if rt.doc.tree_mutation_generation(host) != state.tree_generation {
            return current_points(rt, host);
        }
        let current = current_points(rt, host)?;
        return Some(initial.unwrap_or(current));
    }
    if !composition_points_editable(rt, host, state.start, state.end) {
        return None;
    }
    if state.start == state.end {
        return state.data.is_empty().then_some((state.start, state.end));
    }
    if state.data.is_empty() {
        return (range_text_between(rt, state.start, state.end) == state.selected_text)
            .then_some((state.start, state.end));
    }
    if state.start.node != state.end.node
        || !kind_is_text(rt, state.start.node)
        || !kind_is_text(rt, state.end.node)
    {
        return None;
    }
    let Some(text) = text_owned(rt, state.start.node) else {
        return None;
    };
    if state.start.offset > state.end.offset || state.end.offset > utf16_len(&text) {
        return None;
    }
    let recorded = utf16_slice(&text, state.start.offset, state.end.offset);
    (recorded.as_str() == state.data.as_str()).then_some((state.start, state.end))
}

fn composition_host_valid(rt: &JsRuntime, host: NodeId, state: &CompositionState) -> bool {
    state.host == host
        && connected_to_document(rt, host)
        && is_editing_host(rt, host)
        && host_focused(rt, host)
}

fn composition_points_editable(
    rt: &JsRuntime,
    host: NodeId,
    start: Point,
    end: Point,
) -> bool {
    valid_point(rt, start)
        && valid_point(rt, end)
        && host_contains(rt, host, start.node)
        && host_contains(rt, host, end.node)
        && position_editable(rt, host, start.node)
        && position_editable(rt, host, end.node)
}

fn composition_state_from_caret(
    rt: &JsRuntime,
    host: NodeId,
    caret: Point,
    data_len: usize,
) -> (Point, Point) {
    let end = normalize_point(rt, host, caret);
    if data_len > 0 && kind_is_text(rt, end.node) && end.offset >= data_len {
        let start = Point {
            node: end.node,
            offset: end.offset - data_len,
        };
        (start, end)
    } else {
        (end, end)
    }
}

/// Starts a trusted IME composition session on `host` and dispatches
/// `compositionstart`. A previous session (including a repeated start on the
/// same host) is finished with `compositionend` first. The selected range's
/// end is preserved so the first update replaces the whole selection, not only
/// a collapsed caret. `compositionstart` is cancelable: `preventDefault()` does
/// not create a session and does not emit `compositionend`.
pub fn composition_start(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        finish_composition_for_host(rt, host, None);
        return false;
    }
    if let Some(prev) = rt.composition.take() {
        emit_composition_end(rt, prev.host, &prev.data);
    }
    ensure_caret_in_host(rt, host);
    let (start, end) = selection_points_or_start(rt, host);
    let selected_text = range_text_between(rt, start, end);
    let tree_generation = rt.doc.tree_mutation_generation(host);
    let state = CompositionState {
        host,
        start,
        end,
        data: String::new(),
        selected_text,
        applied: false,
        tree_generation,
    };
    rt.composition = Some(state.clone());
    let canceled = dispatch_composition_event(rt, host, "compositionstart", data, true);
    if canceled {
        if composition_is_current(rt, &state) {
            rt.composition = None;
        }
        return false;
    }
    rt.composition.as_ref().is_some_and(|s| s.host == host)
}

/// Updates the active composition text. Event order follows the current UI
/// Events pipeline: `beforeinput` (composition inputType, non-cancelable,
/// isComposing=true) → `compositionupdate` (non-cancelable) → DOM edit →
/// `input` (isComposing=true). Before the first update the live selection
/// provides the bounds (a handler may have edited Text before the caret);
/// after it the recorded composition range is revalidated after every handler
/// and used explicitly, so listeners cannot redirect the edit to unrelated
/// text. Returns false on stale/reset/error.
pub fn composition_update(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        finish_composition_for_host(rt, host, None);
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
    let Some(mut bounds) = composition_edit_bounds(rt, host, &state, None) else {
        finish_composition_if_current(rt, &state);
        return false;
    };
    let has_old = state.applied && (state.start != state.end || !state.data.is_empty());
    let delete_kind =
        data.is_empty() && (has_old || (!state.applied && bounds.0 != bounds.1));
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
    set_selection_directed(rt, host, bounds.0, bounds.1);
    let initial = (!state.applied).then_some(bounds);
    let canceled = dispatch_beforeinput_event(rt, host, kind, event_data.clone(), true, false);
    if canceled {
        return false;
    }
    if !composition_is_current(rt, &state) {
        return false;
    }
    let Some(next_bounds) = composition_edit_bounds(rt, host, &state, initial) else {
        finish_composition_if_current(rt, &state);
        return false;
    };
    bounds = next_bounds;
    let _ = dispatch_composition_event(rt, host, "compositionupdate", data, false);
    if !composition_is_current(rt, &state) {
        return false;
    }
    let Some(next_bounds) = composition_edit_bounds(rt, host, &state, Some(bounds)) else {
        finish_composition_if_current(rt, &state);
        return false;
    };
    bounds = next_bounds;
    let changed = apply_dom_edit_with_range(
        rt,
        host,
        kind,
        inserted,
        false,
        Some(bounds),
    );
    if !changed {
        return false;
    }
    mark_edited_dom(rt, host);
    let Some(caret) = current_points(rt, host).map(|(s, _)| s) else {
        finish_composition_if_current(rt, &state);
        return false;
    };
    let data_len = if delete_kind { 0 } else { utf16_len(data) };
    let (start, end) = composition_state_from_caret(rt, host, caret, data_len);
    let updated = rt
        .composition
        .as_mut()
        .filter(|s| {
            s.host == host
                && s.start == state.start
                && s.end == state.end
                && s.data == state.data
                && s.selected_text == state.selected_text
                && s.applied == state.applied
        })
        .map(|active| {
            active.start = start;
            active.end = end;
            active.data = data.to_owned();
            active.selected_text = String::new();
            active.applied = true;
        })
        .is_some();
    if !updated {
        return false;
    }
    let Some(active) = rt.composition.as_ref().filter(|s| s.host == host).cloned() else {
        return false;
    };
    dispatch_input_event(rt, host, kind, event_data, true);
    if !composition_is_current(rt, &active) {
        return false;
    }
    if composition_edit_bounds(rt, host, &active, None).is_none() {
        finish_composition_if_current(rt, &active);
        return false;
    }
    true
}

/// Commits the active composition. Chrome-like order for the commit pipeline:
/// `beforeinput` (insertFromComposition/deleteCompositionText, isComposing=true,
/// non-cancelable) → DOM edit → `input` (isComposing=true, non-cancelable) →
/// `compositionend` (non-cancelable). Returns false on stale/error.
pub fn composition_end(rt: &mut JsRuntime, host: NodeId, data: &str) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        finish_composition_for_host(rt, host, Some(data));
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
    let Some(mut bounds) = composition_edit_bounds(rt, host, &state, None) else {
        finish_composition_for_host(rt, host, Some(data));
        return false;
    };
    let taken = rt.composition.take();
    if !taken.as_ref().is_some_and(|s| s.host == host) {
        rt.composition = taken;
        return false;
    }
    let has_old = state.applied && (state.start != state.end || !state.data.is_empty());
    let needs_change = if state.applied {
        data != state.data || (data.is_empty() && has_old)
    } else {
        // A commit without prior updates applies the final data over the
        // original selection; an empty commit leaves the selection untouched.
        !data.is_empty()
    };
    if !needs_change {
        if state.applied {
            set_caret_collapsed(rt, host, state.end);
        }
        emit_composition_end(rt, host, data);
        return true;
    }
    let delete_kind = data.is_empty();
    let kind = if delete_kind {
        "deleteCompositionText"
    } else {
        "insertFromComposition"
    };
    let inserted = if delete_kind { "" } else { data };
    let event_data = if delete_kind {
        None
    } else {
        Some(data.to_owned())
    };
    set_selection_directed(rt, host, bounds.0, bounds.1);
    let initial = (!state.applied).then_some(bounds);
    let canceled = dispatch_beforeinput_event(rt, host, kind, event_data.clone(), true, false);
    if canceled {
        emit_composition_end(rt, host, data);
        return false;
    }
    let Some(next_bounds) = composition_edit_bounds(rt, host, &state, initial) else {
        emit_composition_end(rt, host, data);
        return false;
    };
    bounds = next_bounds;
    let changed = apply_dom_edit_with_range(
        rt,
        host,
        kind,
        inserted,
        false,
        Some(bounds),
    );
    if !changed {
        emit_composition_end(rt, host, data);
        return false;
    }
    mark_edited_dom(rt, host);
    dispatch_input_event(rt, host, kind, event_data, true);
    emit_composition_end(rt, host, data);
    true
}

/// Cancels an active composition: removes its intermediate text with
/// `deleteCompositionText`, dispatches the matching input event, and ends the
/// session with an empty `data` payload. Returns false on stale/error.
pub fn composition_cancel(rt: &mut JsRuntime, host: NodeId) -> bool {
    if !connected_to_document(rt, host) || !is_editing_host(rt, host) || !host_focused(rt, host) {
        finish_composition_for_host(rt, host, Some(""));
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
    let Some(mut bounds) = composition_edit_bounds(rt, host, &state, None) else {
        finish_composition_for_host(rt, host, Some(""));
        return false;
    };
    let taken = rt.composition.take();
    if !taken.as_ref().is_some_and(|s| s.host == host) {
        rt.composition = taken;
        return false;
    }
    let has_old = state.applied && (state.start != state.end || !state.data.is_empty());
    if !has_old {
        emit_composition_end(rt, host, "");
        return true;
    }
    set_selection_directed(rt, host, bounds.0, bounds.1);
    let initial = (!state.applied).then_some(bounds);
    let canceled =
        dispatch_beforeinput_event(rt, host, "deleteCompositionText", None, true, false);
    if canceled {
        emit_composition_end(rt, host, "");
        return false;
    }
    let Some(next_bounds) = composition_edit_bounds(rt, host, &state, initial) else {
        emit_composition_end(rt, host, "");
        return false;
    };
    bounds = next_bounds;
    let changed = apply_dom_edit_with_range(
        rt,
        host,
        "deleteCompositionText",
        "",
        false,
        Some(bounds),
    );
    if !changed {
        emit_composition_end(rt, host, "");
        return false;
    }
    mark_edited_dom(rt, host);
    dispatch_input_event(rt, host, "deleteCompositionText", None, true);
    emit_composition_end(rt, host, "");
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

    #[test]
    fn slotted_light_editor_under_non_editable_host_keeps_command_host() {
        // The light span inherits editability through the shadow wrapper while
        // its DOM parent, the host, is explicitly `contenteditable="false"`:
        // the command host must stay the light element, as the native editing
        // host resolver has it, so `execCommand` edits it too.
        let (mut rt, host, light, _shadow, _wrapper, _slot, text) = slotted_editor_fixture(false);
        rt.doc.set_attribute(host, "contenteditable", "false");
        set_doc_selection(&mut rt, (text, 5), (text, 5));
        assert_eq!(editing_host(&rt, text), Some(light));
        let value = rt
            .eval_script("document.execCommand('insertText', false, '!');")
            .expect("execCommand insertText");
        assert_eq!(rt.val_to_string(&value), "true");
        assert_eq!(rt.doc.inner_html(light), "hello!");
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
        assert!(crate::web_apis::is_content_editable(&rt, light), "light editor is editable");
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
    fn shadow_tree_editor_keeps_mutations_inside_its_shadow_tree() {
        // An editable shadow host with an explicit editor in its shadow tree:
        // the editor owns its own tree, and the host's light-DOM children
        // must survive select-all and deletion in the shadow editor.
        let mut rt = runtime(
            "<!doctype html><body>\
             <div id='host' contenteditable='true'><span id='light'>keep</span></div>\
             </body>",
        );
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
        let text = rt.doc.create_text("hello");
        rt.doc.append_child(editor, text);
        rt.doc.append_child(shadow, editor);
        assert_eq!(
            editing_host(&rt, text),
            Some(editor),
            "the shadow-tree editor, not its host, owns the editing host"
        );
        assert!(is_editing_host(&rt, host) && is_editing_host(&rt, editor));

        // Ctrl+A then Backspace through the native key pipeline.
        rt.focused_node = Some(editor);
        assert!(handle_key(
            &mut rt,
            editor,
            Key::Char('a'),
            Modifiers { ctrl: true, ..Default::default() },
            false,
        ));
        let (sn, so, en, eo) = selection_bounds(&rt).expect("selection after select-all");
        assert_eq!(
            (sn, so, en, eo),
            (editor, 0, editor, 1),
            "select-all must cover the shadow editor's own DOM children"
        );
        assert!(handle_key(
            &mut rt,
            editor,
            Key::Backspace,
            Modifiers::default(),
            false,
        ));
        assert!(
            rt.doc.children(editor).iter().all(|&c| is_br(&rt, c)),
            "the shadow editor's text must be gone (empty or placeholder <br>)"
        );

        // The same boundary for `execCommand`: the command host is resolved
        // through the same walk.
        let text = rt.doc.create_text("again");
        rt.doc.append_child(editor, text);
        set_doc_selection(&mut rt, (text, 2), (text, 2));
        let value = rt
            .eval_script("document.execCommand('selectAll');")
            .expect("execCommand selectAll");
        assert_eq!(rt.val_to_string(&value), "true");
        let (sn, so, en, eo) = selection_bounds(&rt).expect("selection after exec selectAll");
        assert_eq!((sn, so, en, eo), (editor, 0, editor, 1));
        let value = rt.eval_script("document.execCommand('delete')").expect("execCommand delete");
        assert_eq!(rt.val_to_string(&value), "true");
        assert!(rt.doc.children(editor).is_empty(), "shadow editor content removed");
        assert_eq!(
            rt.doc.inner_html(host),
            "<span id=\"light\">keep</span>",
            "the host's light-DOM children are untouched"
        );
        assert_eq!(rt.doc.children(shadow), vec![editor], "editor stays in its shadow tree");
    }

    #[test]
    fn design_mode_keeps_a_shadow_tree_editor_as_its_own_host() {
        // Chrome 159: with `document.designMode = "on"` a position inside an
        // explicit editor of a shadow root still resolves to that editor, not
        // to the document body, and plain shadow content is not editable at
        // all; only the light DOM gets the body as its editing host.
        let mut rt = runtime(
            "<!doctype html><body>\
             <div id='host'><span id='light'>keep</span></div>\
             <div id='plain'><span>h</span></div>\
             </body>",
        );
        let host = rt.doc.get_element_by_id("host").unwrap();
        let light = rt.doc.get_element_by_id("light").unwrap();
        let plain_host = rt.doc.get_element_by_id("plain").unwrap();
        let new_shadow = |rt: &mut JsRuntime, host: NodeId| {
            rt.doc
                .attach_shadow(ShadowRoot {
                    host,
                    closed: false,
                    delegates_focus: false,
                    manual: false,
                    clonable: false,
                    serializable: false,
                    declarative: false,
                })
                .expect("shadow root")
        };
        let shadow = new_shadow(&mut rt, host);
        let editor = rt.doc.create_element(
            "div",
            Namespace::Html,
            vec![("contenteditable".into(), "true".into())],
        );
        let text = rt.doc.create_text("hello");
        rt.doc.append_child(editor, text);
        rt.doc.append_child(shadow, editor);
        let plain_shadow = new_shadow(&mut rt, plain_host);
        let plain = rt.doc.create_element("div", Namespace::Html, vec![]);
        let plain_text = rt.doc.create_text("not editable");
        rt.doc.append_child(plain, plain_text);
        rt.doc.append_child(plain_shadow, plain);
        let value = rt
            .eval_script("document.designMode = 'on'; document.designMode;")
            .expect("design mode");
        assert_eq!(rt.val_to_string(&value), "on");
        let body = rt.doc.body().expect("body");

        assert_eq!(
            editing_host(&rt, text),
            Some(editor),
            "the shadow-tree editor, not the document body, owns the position"
        );
        assert!(is_editing_host(&rt, editor));
        assert!(is_editing_host(&rt, body));
        assert!(
            !is_editing_host(&rt, host),
            "under design mode the light DOM has the body as its only editing host"
        );
        assert_eq!(editing_host(&rt, light), Some(body));
        assert_eq!(
            editing_host(&rt, plain_text),
            None,
            "design mode does not reach plain shadow content"
        );
        assert!(!is_editing_host(&rt, plain));
        assert!(
            crate::web_apis::is_content_editable(&rt, plain),
            "`isContentEditable` still reports the design-mode state (Chrome)"
        );

        // Ctrl+A then Backspace with the caret in the shadow editor: only the
        // editor's own content goes, the light DOM keeps its text.
        rt.focused_node = Some(editor);
        assert!(handle_key(
            &mut rt,
            editor,
            Key::Char('a'),
            Modifiers { ctrl: true, ..Default::default() },
            false,
        ));
        let (sn, so, en, eo) = selection_bounds(&rt).expect("selection after select-all");
        assert_eq!((sn, so, en, eo), (editor, 0, editor, 1));
        assert!(handle_key(
            &mut rt,
            editor,
            Key::Backspace,
            Modifiers::default(),
            false,
        ));
        assert!(
            rt.doc.children(editor).iter().all(|&c| is_br(&rt, c)),
            "the shadow editor's text must be gone (empty or placeholder <br>)"
        );
        assert_eq!(rt.doc.inner_html(host), "<span id=\"light\">keep</span>");
        assert_eq!(rt.doc.children(plain), vec![plain_text], "plain shadow content untouched");
    }

    #[test]
    fn slotted_light_inherited_editor_inserts_text_in_light_scope() {
        let (mut rt, _host, light, shadow, wrapper, slot, text) = slotted_editor_fixture(false);
        assert!(
            crate::web_apis::is_content_editable(&rt, light),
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
