//! Editing primitives behind clipboard defaults and `document.execCommand`.
//!
//! Supported commands are intentionally limited to operations this engine
//! can perform for real: `insertText`, `insertLineBreak`, `insertParagraph`,
//! `delete`, `selectAll`, `copy`, `cut` and `paste`. Unknown commands return
//! false and `queryCommandSupported` reports only this set.

use crate::clipboard_events::{
    dispatch_event, get_data_raw, is_modified, new_transfer, seed_text, text_transfer,
};
use crate::dom_traversal_range::{
    self, RangeState, clone_range_fragment, compare_points, delete_range_contents,
    insert_node_at_range, node_length, range_to_string,
};
use crate::value::{JsString, JsVal, ObjId};
use crate::vm::JsRuntime;
use crate::web_apis::{DomEventInit, dispatch_dom_event, unwrap_dom_node};
use ferrum_html::{Namespace, NodeId, NodeKind};
use ferrum_platform::ipc::Service;
use std::ops::Range as ByteRange;

const MAX_CLIPBOARD_TEXT: usize = 4 * 1024 * 1024;

const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "td",
    "th",
    "tr",
    "ul",
];

#[derive(Debug, Clone)]
pub struct ClipboardCopyResult {
    pub handled: bool,
    pub prevented: bool,
    pub modified: bool,
    pub plain: String,
    pub html: Option<String>,
    pub has_selection: bool,
    pub editable: bool,
    /// Editable target and selection range captured before the `cut` event
    /// was dispatched. Native default deletions must revalidate this exact
    /// target after event handlers run instead of resolving whatever control
    /// happens to be focused afterwards.
    pub cut_target: Option<ClipboardCutTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardCutTarget {
    Text {
        node: NodeId,
        start: usize,
        end: usize,
    },
    Dom {
        doc_root: NodeId,
        host: NodeId,
        start_container: NodeId,
        start_offset: usize,
        end_container: NodeId,
        end_offset: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardPasteResult {
    pub handled: bool,
    pub prevented: bool,
    pub inserted: bool,
}

#[derive(Clone)]
struct DomTarget {
    doc_root: NodeId,
    host: NodeId,
    plaintext: bool,
}

impl DomTarget {
    /// Resolves the live range slot backing this document's selection on every
    /// access. The slot index is never cached across native editing steps:
    /// dispatching `beforeinput`/`input` events can run script callbacks and a
    /// GC sweep compacts `JsRuntime::ranges`, remapping slot indices.
    fn range_index(&self, rt: &JsRuntime) -> Option<usize> {
        crate::selection::document_range_index(rt, self.doc_root)
    }

    fn range(&self, rt: &JsRuntime) -> Option<(usize, RangeState)> {
        let idx = self.range_index(rt)?;
        Some((idx, rt.ranges.get(idx)?.clone()))
    }
}

enum ActiveEdit {
    Text(NodeId),
    Dom(DomTarget),
}

struct CopyPayload {
    target: NodeId,
    plain: String,
    html: Option<String>,
    has_selection: bool,
    editable: bool,
    cut_target: Option<ClipboardCutTarget>,
}

fn focused_node(rt: &JsRuntime) -> Option<NodeId> {
    rt.focused_node
        .filter(|&n| rt.doc.nodes.get(n.0).is_some())
}

fn document_root_for_node(rt: &JsRuntime, node: NodeId) -> NodeId {
    match rt.doc.nodes.get(node.0).map(|n| &n.kind) {
        Some(NodeKind::Document) => node,
        Some(_) => {
            let owner = rt.doc.nodes[node.0].owner_doc;
            if rt.doc.nodes.get(owner.0).is_some() {
                owner
            } else {
                rt.current_doc_root()
            }
        }
        None => rt.current_doc_root(),
    }
}

fn document_body(rt: &JsRuntime, doc_root: NodeId) -> Option<NodeId> {
    let html = rt.doc.element_children(doc_root).into_iter().next()?;
    rt.doc
        .element_children(html)
        .into_iter()
        .find(|&c| {
            rt.doc
                .as_element(c)
                .is_some_and(|e| matches!(e.tag_name.as_str(), "body" | "frameset"))
        })
        .or(Some(html))
}

fn candidate_doc_roots(rt: &JsRuntime) -> Vec<NodeId> {
    let mut docs = Vec::new();
    if let Some(f) = focused_node(rt) {
        let doc = document_root_for_node(rt, f);
        if rt.doc.nodes.get(doc.0).is_some() {
            docs.push(doc);
        }
    }
    let current = rt.current_doc_root();
    if !docs.contains(&current) && rt.doc.nodes.get(current.0).is_some() {
        docs.push(current);
    }
    docs
}

/// Nearest editable host for `node`: the closest `contenteditable=true` /
/// `plaintext-only` element, or the document body under `designMode`.
/// Explicit `contenteditable=false` stops the walk.
fn editing_host(rt: &JsRuntime, node: NodeId) -> Option<(NodeId, bool)> {
    let mut cur = Some(node);
    while let Some(id) = cur {
        match rt.doc.nodes.get(id.0).map(|n| &n.kind) {
            Some(NodeKind::Document) => {
                if rt.design_mode_docs.get(&id).copied().unwrap_or(false) {
                    let host = document_body(rt, id).unwrap_or(id);
                    return Some((host, false));
                }
                return None;
            }
            Some(NodeKind::Element(el)) if el.namespace == Namespace::Html => {
                if let Some(raw) = el.get_attr("contenteditable") {
                    if raw.is_empty() || raw.eq_ignore_ascii_case("true") {
                        return Some((id, false));
                    }
                    if raw.eq_ignore_ascii_case("plaintext-only") {
                        return Some((id, true));
                    }
                    if raw.eq_ignore_ascii_case("false") {
                        return None;
                    }
                }
            }
            _ => {}
        }
        cur = rt.doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    None
}

fn selection_for_root(rt: &JsRuntime, doc_root: NodeId) -> Option<(usize, RangeState)> {
    let range = crate::selection::document_range(rt, doc_root)?;
    let range_idx = crate::selection::document_range_index(rt, doc_root)?;
    Some((range_idx, range))
}

fn editing_target_for_selection(
    rt: &JsRuntime,
    range: &RangeState,
) -> Option<(NodeId, bool)> {
    if !rt.doc.contains(range.start_container) || !rt.doc.contains(range.end_container) {
        return None;
    }
    let start_host = editing_host(rt, range.start_container)?;
    let end_host = editing_host(rt, range.end_container)?;
    (start_host.0 == end_host.0).then_some(start_host)
}

fn active_edit(rt: &mut JsRuntime, allow_fallback: bool) -> Option<ActiveEdit> {
    if let Some(f) = focused_node(rt)
        && let Some(el) = rt.doc.as_element(f)
        && el.is_text_control()
    {
        return el.can_edit().then_some(ActiveEdit::Text(f));
    }
    for doc in candidate_doc_roots(rt) {
        if let Some((_range_idx, range)) = selection_for_root(rt, doc)
            && let Some((host, plaintext)) = editing_target_for_selection(rt, &range)
        {
            return Some(ActiveEdit::Dom(DomTarget {
                doc_root: doc,
                host,
                plaintext,
            }));
        }
    }
    if !allow_fallback {
        return None;
    }
    if let Some(f) = focused_node(rt)
        && let Some((host, plaintext)) = editing_host(rt, f)
    {
        let doc_root = document_root_for_node(rt, host);
        let len = node_length(&rt.doc, host);
        let _ =
            crate::selection::set_document_range(rt, doc_root, host, len, host, len, false)?;
        return Some(ActiveEdit::Dom(DomTarget {
            doc_root,
            host,
            plaintext,
        }));
    }
    let doc_root = rt.current_doc_root();
    if rt.design_mode_docs.get(&doc_root).copied().unwrap_or(false)
        && let Some(host) = document_body(rt, doc_root)
            .or_else(|| rt.doc.element_children(doc_root).into_iter().next())
    {
        let len = node_length(&rt.doc, host);
        let _ =
            crate::selection::set_document_range(rt, doc_root, host, len, host, len, false)?;
        return Some(ActiveEdit::Dom(DomTarget {
            doc_root,
            host,
            plaintext: false,
        }));
    }
    None
}

fn has_editable_context(rt: &JsRuntime) -> bool {
    if let Some(f) = focused_node(rt) {
        if let Some(el) = rt.doc.as_element(f) {
            if el.is_text_control() {
                return el.can_edit();
            }
            if editing_host(rt, f).is_some() {
                return true;
            }
        }
    }
    for doc in candidate_doc_roots(rt) {
        if rt.design_mode_docs.get(&doc).copied().unwrap_or(false) {
            return true;
        }
        if let Some((_, range)) = selection_for_root(rt, doc)
            && editing_target_for_selection(rt, &range).is_some()
        {
            return true;
        }
    }
    false
}

fn has_selection_content(rt: &JsRuntime) -> bool {
    if let Some(f) = focused_node(rt)
        && let Some(el) = rt.doc.as_element(f)
        && el.is_text_control()
        && !el.disabled
    {
        return !el.selection_range().is_empty();
    }
    for doc in candidate_doc_roots(rt) {
        if let Some((_, range)) = selection_for_root(rt, doc) {
            if !(range.start_container == range.end_container
                && range.start_offset == range.end_offset)
            {
                return true;
            }
            if !range_to_string(&rt.doc, &range).is_empty() {
                return true;
            }
        }
    }
    false
}

fn selection_html(rt: &mut JsRuntime, range_idx: usize) -> Option<String> {
    let fragment = clone_range_fragment(rt, range_idx).ok()?;
    let mut html = String::new();
    for child in rt.doc.children(fragment) {
        html.push_str(&rt.doc.outer_html(child));
    }
    (!html.is_empty()).then_some(html)
}

fn build_copy_payload(rt: &mut JsRuntime, fallback: &str) -> CopyPayload {
    let focused = focused_node(rt);
    let docs = candidate_doc_roots(rt);
    let fallback_doc = docs.first().copied().unwrap_or_else(|| rt.current_doc_root());
    if let Some(f) = focused
        && let Some(el) = rt.doc.as_element(f)
        && el.is_text_control()
        && !el.disabled
    {
        let range = el.selection_range();
        let plain = el.input_value[range.clone()].to_owned();
        let has_selection = !range.is_empty();
        let editable = el.can_edit();
        let cut_target = (editable && !range.is_empty()).then_some(ClipboardCutTarget::Text {
            node: f,
            start: range.start,
            end: range.end,
        });
        return CopyPayload {
            target: f,
            plain,
            html: None,
            has_selection,
            editable,
            cut_target,
        };
    }
    let mut collapsed = None;
    for doc in &docs {
        if let Some((range_idx, range)) = selection_for_root(rt, *doc) {
            let target_host = editing_target_for_selection(rt, &range);
            let editable = target_host.is_some();
            let target = focused
                .filter(|&n| document_root_for_node(rt, n) == *doc)
                .or(target_host.map(|(host, _)| host))
                .or_else(|| document_body(rt, *doc))
                .unwrap_or(*doc);
            let collapsed_range =
                range.start_container == range.end_container && range.start_offset == range.end_offset;
            let plain = range_to_string(&rt.doc, &range);
            if !collapsed_range || !plain.is_empty() {
                let html = if !collapsed_range {
                    selection_html(rt, range_idx)
                } else {
                    None
                };
                let has_selection = !collapsed_range || !plain.is_empty();
                let cut_target = target_host.and_then(|(host, _)| {
                    editable.then_some(ClipboardCutTarget::Dom {
                        doc_root: *doc,
                        host,
                        start_container: range.start_container,
                        start_offset: range.start_offset,
                        end_container: range.end_container,
                        end_offset: range.end_offset,
                    })
                });
                return CopyPayload {
                    target,
                    plain,
                    html,
                    has_selection,
                    editable,
                    cut_target,
                };
            }
            if collapsed.is_none() {
                collapsed = Some(CopyPayload {
                    target,
                    plain: String::new(),
                    html: None,
                    has_selection: false,
                    editable,
                    cut_target: None,
                });
            }
        }
    }
    if !fallback.is_empty() {
        let target = focused
            .or_else(|| document_body(rt, fallback_doc))
            .unwrap_or(fallback_doc);
        let editable = focused.is_some_and(|f| {
            rt.doc.as_element(f).is_some_and(|el| {
                if el.is_text_control() {
                    el.can_edit()
                } else {
                    editing_host(rt, f).is_some()
                }
            })
        });
        return CopyPayload {
            target,
            plain: fallback.to_owned(),
            html: None,
            has_selection: true,
            editable,
            cut_target: None,
        };
    }
    if let Some(payload) = collapsed {
        return payload;
    }
    let target = focused
        .or_else(|| document_body(rt, fallback_doc))
        .unwrap_or(fallback_doc);
    let editable = focused.is_some_and(|f| {
        rt.doc.as_element(f).is_some_and(|el| {
            if el.is_text_control() {
                el.can_edit()
            } else {
                editing_host(rt, f).is_some()
            }
        })
    });
    CopyPayload {
        target,
        plain: String::new(),
        html: None,
        has_selection: false,
        editable,
        cut_target: None,
    }
}

fn default_target(rt: &JsRuntime, preferred: Option<NodeId>) -> NodeId {
    if let Some(node) = preferred.filter(|&n| rt.doc.nodes.get(n.0).is_some()) {
        return node;
    }
    if let Some(f) = focused_node(rt) {
        return f;
    }
    let doc = rt.current_doc_root();
    document_body(rt, doc)
        .or_else(|| rt.doc.element_children(doc).into_iter().next())
        .unwrap_or(doc)
}

fn dispatch_before_input(
    rt: &mut JsRuntime,
    target: NodeId,
    input_type: &str,
    data: Option<&str>,
    data_transfer: Option<ObjId>,
) -> bool {
    dispatch_dom_event(
        rt,
        Some(target),
        DomEventInit {
            event_type: String::from("beforeinput"),
            input_type: input_type.to_owned(),
            data: data.map(str::to_owned),
            bubbles: true,
            cancelable: true,
            data_transfer,
            ..Default::default()
        },
    )
}

fn dispatch_input(
    rt: &mut JsRuntime,
    target: NodeId,
    input_type: &str,
    data: Option<&str>,
    data_transfer: Option<ObjId>,
) {
    let _ = dispatch_dom_event(
        rt,
        Some(target),
        DomEventInit {
            event_type: String::from("input"),
            input_type: input_type.to_owned(),
            data: data.map(str::to_owned),
            bubbles: true,
            cancelable: false,
            data_transfer,
            ..Default::default()
        },
    );
}

fn utf16_len(text: &str) -> usize {
    JsString::utf16_len_str(text)
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn delete_range_in_dom(rt: &mut JsRuntime, range_idx: usize) -> bool {
    let Some(r) = rt.ranges.get(range_idx).cloned() else {
        return false;
    };
    if r.start_container == r.end_container && r.start_offset == r.end_offset {
        return false;
    }
    if r.start_container == r.end_container
        && matches!(
            rt.doc.nodes.get(r.start_container.0).map(|n| &n.kind),
            Some(NodeKind::Text(_))
        )
    {
        let start = r.start_offset;
        let count = r.end_offset.saturating_sub(start);
        if count == 0 {
            return false;
        }
        return crate::character_data::replace_data_with_mirror(
            rt,
            r.start_container,
            start,
            count,
            "",
        )
        .is_ok();
    }
    delete_range_contents(rt, range_idx).is_ok()
}

fn insert_text_in_dom(rt: &mut JsRuntime, target: &DomTarget, text: &str) -> bool {
    let Some((range_idx, r)) = target.range(rt) else {
        return false;
    };
    if !rt.doc.contains(r.start_container) || !rt.doc.contains(r.end_container) {
        return false;
    }
    if matches!(
        rt.doc.nodes.get(r.start_container.0).map(|n| &n.kind),
        Some(NodeKind::Text(_))
    ) {
        let offset = r.start_offset;
        if crate::character_data::replace_data_with_mirror(rt, r.start_container, offset, 0, text)
            .is_err()
        {
            return false;
        }
        let caret = offset.saturating_add(utf16_len(text));
        let _ = crate::selection::set_document_range(
            rt,
            target.doc_root,
            r.start_container,
            caret,
            r.start_container,
            caret,
            false,
        );
    } else if matches!(
        rt.doc.nodes.get(r.start_container.0).map(|n| &n.kind),
        Some(NodeKind::Element(_) | NodeKind::DocumentFragment)
    ) {
        let owner = rt.doc.nodes[r.start_container.0].owner_doc;
        let text_node = rt.doc.create_text(text);
        rt.doc.nodes[text_node.0].owner_doc = owner;
        let old_len = rt.doc.children(r.start_container).len();
        let pos = r.start_offset.min(old_len);
        if insert_node_at_range(rt, range_idx, text_node).is_err() {
            return false;
        }
        let _ = crate::selection::set_document_range(
            rt,
            target.doc_root,
            r.start_container,
            pos + 1,
            r.start_container,
            pos + 1,
            false,
        );
    } else {
        return false;
    }
    rt.doc.mark_tree_mutated(target.host);
    rt.dom_mutated = true;
    true
}

fn insert_break_in_dom(rt: &mut JsRuntime, target: &DomTarget) -> bool {
    let Some((range_idx, r)) = target.range(rt) else {
        return false;
    };
    if !rt.doc.contains(r.start_container) || !rt.doc.contains(r.end_container) {
        return false;
    }
    if !(r.start_container == r.end_container && r.start_offset == r.end_offset)
        && !delete_range_in_dom(rt, range_idx)
    {
        return false;
    }
    let Some(range_idx) = target.range_index(rt) else {
        return false;
    };
    let owner = rt.doc.nodes.get(target.host.0).map(|n| n.owner_doc).unwrap_or_else(|| rt.current_doc_root());
    let br = rt.doc.create_element("br", Namespace::Html, Vec::new());
    rt.doc.nodes[br.0].owner_doc = owner;
    if insert_node_at_range(rt, range_idx, br).is_err() {
        return false;
    }
    if let Some(parent) = rt.doc.nodes.get(br.0).and_then(|n| n.parent) {
        let kids = rt.doc.children(parent);
        if let Some(index) = kids.iter().position(|&c| c == br) {
            let _ = crate::selection::set_document_range(
                rt,
                target.doc_root,
                parent,
                index + 1,
                parent,
                index + 1,
                false,
            );
        }
    }
    rt.doc.mark_tree_mutated(target.host);
    rt.dom_mutated = true;
    true
}

fn is_block_tag(tag: &str) -> bool {
    BLOCK_TAGS.contains(&tag)
}

fn nearest_block_below_host(rt: &JsRuntime, node: NodeId, host: NodeId) -> Option<NodeId> {
    let mut cur = Some(node);
    while let Some(id) = cur {
        if id == host {
            return None;
        }
        if let Some(el) = rt.doc.as_element(id)
            && is_block_tag(&el.tag_name)
        {
            return Some(id);
        }
        cur = rt.doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    None
}

/// Split the content from the caret to the end of `split_root` into a new
/// block element. The returned node is the new block; the caret is moved to
/// its start.
fn split_block_tail(
    rt: &mut JsRuntime,
    target: &DomTarget,
    split_root: NodeId,
    new_block: NodeId,
) -> bool {
    let Some((_range_idx, start)) = target.range(rt) else {
        return false;
    };
    if !rt.doc.contains(start.start_container) || !rt.doc.contains(split_root) {
        return false;
    }
    let end_len = node_length(&rt.doc, split_root);
    let at_end = compare_points(
        &rt.doc,
        start.start_container,
        start.start_offset,
        split_root,
        end_len,
    )
    .is_some_and(|cmp| cmp >= 0);
    let mut tail = Vec::new();
    if !at_end {
        let temp_idx = dom_traversal_range::alloc_range(
            rt,
            RangeState::new(start.start_container, start.start_offset, split_root, end_len),
        );
        let fragment = match clone_range_fragment(rt, temp_idx) {
            Ok(fragment) => fragment,
            Err(_) => {
                dom_traversal_range::release_range(rt, temp_idx);
                return false;
            }
        };
        tail = rt.doc.children(fragment);
        let deleted = delete_range_contents(rt, temp_idx).is_ok();
        dom_traversal_range::release_range(rt, temp_idx);
        if !deleted {
            return false;
        }
    }
    let owner = rt
        .doc
        .nodes
        .get(target.host.0)
        .map(|n| n.owner_doc)
        .unwrap_or_else(|| rt.current_doc_root());
    rt.doc.nodes[new_block.0].owner_doc = owner;
    for child in tail {
        rt.doc.append_child(new_block, child);
    }
    if rt.doc.children(new_block).is_empty() {
        let br = rt.doc.create_element("br", Namespace::Html, Vec::new());
        rt.doc.nodes[br.0].owner_doc = owner;
        rt.doc.append_child(new_block, br);
    }
    // Insert after the split root (or append to editing host when splitting
    // directly inside the host).
    if split_root == target.host {
        let index = rt.doc.children(target.host).len();
        rt.doc.append_child(target.host, new_block);
        dom_traversal_range::notify_dom_post_insert(rt, target.host, index);
    } else {
        let Some(parent) = rt.doc.nodes.get(split_root.0).and_then(|n| n.parent) else {
            return false;
        };
        let kids = rt.doc.children(parent);
        let Some(index) = kids.iter().position(|&c| c == split_root) else {
            return false;
        };
        let next = kids.get(index + 1).copied();
        rt.doc.insert_before(parent, new_block, next);
        dom_traversal_range::notify_dom_post_insert(rt, parent, index + 1);
    }
    let _ = crate::selection::set_document_range(
        rt,
        target.doc_root,
        new_block,
        0,
        new_block,
        0,
        false,
    );
    rt.doc.mark_tree_mutated(target.host);
    rt.dom_mutated = true;
    true
}

fn insert_paragraph_in_dom(rt: &mut JsRuntime, target: &DomTarget) -> bool {
    let Some((range_idx, r)) = target.range(rt) else {
        return false;
    };
    if !rt.doc.contains(r.start_container) || !rt.doc.contains(r.end_container) {
        return false;
    }
    if !(r.start_container == r.end_container && r.start_offset == r.end_offset)
        && !delete_range_in_dom(rt, range_idx)
    {
        return false;
    }
    let Some((_range_idx, caret)) = target.range(rt) else {
        return false;
    };
    let Some(block) = nearest_block_below_host(rt, caret.start_container, target.host) else {
        let new_block = rt.doc.create_element("div", Namespace::Html, Vec::new());
        return split_block_tail(rt, target, target.host, new_block);
    };
    let Some(el) = rt.doc.as_element(block) else {
        return false;
    };
    let tag = el.tag_name.clone();
    let ns = el.namespace;
    let attrs: Vec<(String, String)> = el
        .attributes
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("id"))
        .cloned()
        .collect();
    let new_block = rt.doc.create_element(&tag, ns, attrs);
    split_block_tail(rt, target, block, new_block)
}

fn text_control_insert(
    rt: &mut JsRuntime,
    node: NodeId,
    input_type: &str,
    text: &str,
    data_transfer: Option<ObjId>,
) -> bool {
    let Some(el) = rt
        .doc
        .as_element(node)
        .filter(|el| el.is_text_control() && el.can_edit())
    else {
        return false;
    };
    if rt.focused_node != Some(node) {
        return false;
    }
    let prepared = el.prepare_input(text);
    if !text.is_empty() && prepared.is_empty() {
        return false;
    }
    let event_data = if matches!(input_type, "insertLineBreak" | "insertParagraph") {
        None
    } else {
        Some(prepared.as_str())
    };
    if dispatch_before_input(rt, node, input_type, event_data, data_transfer) {
        return false;
    }
    if rt.focused_node != Some(node) {
        return false;
    }
    let Some(el) = rt
        .doc
        .as_element_mut(node)
        .filter(|el| el.is_text_control() && el.can_edit())
    else {
        return false;
    };
    let range = el.selection_range();
    if range.is_empty() && prepared.is_empty() {
        return false;
    }
    let was_empty = el.input_value.is_empty();
    el.replace_range(range, &prepared);
    if was_empty != el.input_value.is_empty() && el.get_attr("placeholder").is_some() {
        rt.view.invalidate();
    }
    el.user_edited = true;
    rt.doc.mark_tree_mutated(node);
    rt.dom_mutated = true;
    dispatch_input(rt, node, input_type, event_data, data_transfer);
    true
}

fn text_control_delete(
    rt: &mut JsRuntime,
    node: NodeId,
    input_type: &str,
    data_transfer: Option<ObjId>,
    allow_collapsed_backward: bool,
) -> bool {
    text_control_delete_matching(rt, node, input_type, data_transfer, allow_collapsed_backward, None)
}

/// Deletes from a text control after dispatching `beforeinput`. When
/// `expected` is `Some`, the selection must still cover the exact byte range
/// that was copied before the cut; a handler that collapsed or shifted it
/// must not cause unrelated characters to be deleted.
fn text_control_delete_matching(
    rt: &mut JsRuntime,
    node: NodeId,
    input_type: &str,
    data_transfer: Option<ObjId>,
    allow_collapsed_backward: bool,
    expected: Option<ByteRange<usize>>,
) -> bool {
    let Some(el) = rt
        .doc
        .as_element(node)
        .filter(|el| el.is_text_control() && el.can_edit())
    else {
        return false;
    };
    if rt.focused_node != Some(node) {
        return false;
    }
    let range = el.selection_range();
    if range.is_empty() && (!allow_collapsed_backward || range.start == 0) {
        return false;
    }
    if let Some(expected) = expected.as_ref()
        && (range.start != expected.start || range.end != expected.end)
    {
        return false;
    }
    if dispatch_before_input(rt, node, input_type, None, data_transfer) {
        return false;
    }
    if rt.focused_node != Some(node) {
        return false;
    }
    let Some(el) = rt
        .doc
        .as_element_mut(node)
        .filter(|el| el.is_text_control() && el.can_edit())
    else {
        return false;
    };
    let mut range = el.selection_range();
    // Revalidate after `beforeinput`: a handler may have collapsed or changed
    // the selection. A collapsed or moved cut has nothing valid left to remove
    // and must not expand backward into a character that was never copied
    // (the previous `self.edit` path left it untouched). Backspace/Delete use
    // `allow_collapsed_backward` and are allowed to delete one character.
    if let Some(expected) = expected {
        if range.start != expected.start || range.end != expected.end {
            return false;
        }
    } else if range.is_empty() && !allow_collapsed_backward {
        return false;
    }
    if range.is_empty() {
        let prev = el.input_value[..range.start]
            .chars()
            .next_back()
            .map(char::len_utf8)
            .unwrap_or(0);
        if prev == 0 {
            return false;
        }
        range.start -= prev;
    }
    let was_empty = el.input_value.is_empty();
    el.replace_range(range, "");
    if was_empty != el.input_value.is_empty() && el.get_attr("placeholder").is_some() {
        rt.view.invalidate();
    }
    el.user_edited = true;
    rt.doc.mark_tree_mutated(node);
    rt.dom_mutated = true;
    dispatch_input(rt, node, input_type, None, data_transfer);
    true
}

fn previous_char_before(rt: &JsRuntime, host: NodeId, container: NodeId, offset: usize) -> Option<(NodeId, usize, usize)> {
    if matches!(
        rt.doc.nodes.get(container.0).map(|n| &n.kind),
        Some(NodeKind::Text(_))
    ) && offset > 0
    {
        let text = match &rt.doc.nodes[container.0].kind {
            NodeKind::Text(t) => t.clone(),
            _ => String::new(),
        };
        let mut units = 0usize;
        let mut last = None;
        for ch in text.chars() {
            let next = units + ch.len_utf16();
            if next > offset {
                break;
            }
            last = Some((units, ch.len_utf16()));
            units = next;
        }
        if let Some((start, count)) = last {
            return Some((container, start, count));
        }
    }
    let mut best: Option<(NodeId, usize, usize)> = None;
    for node in rt.doc.descendants(host) {
        let len = node_length(&rt.doc, node);
        if len == 0 || !matches!(rt.doc.nodes.get(node.0).map(|n| &n.kind), Some(NodeKind::Text(_))) {
            continue;
        }
        if compare_points(&rt.doc, node, len, container, offset).is_some_and(|cmp| cmp <= 0) {
            let text = match &rt.doc.nodes[node.0].kind {
                NodeKind::Text(t) => t.clone(),
                _ => continue,
            };
            let mut units = 0usize;
            let mut last = None;
            for ch in text.chars() {
                let next = units + ch.len_utf16();
                last = Some((units, ch.len_utf16()));
                units = next;
            }
            if let Some((start, count)) = last {
                best = Some((node, start, count));
            }
        }
    }
    best
}

fn dom_delete_command(rt: &mut JsRuntime, target: &DomTarget, input_type: &str, dt: Option<ObjId>) -> bool {
    if dispatch_before_input(rt, target.host, input_type, None, dt) {
        return false;
    }
    let Some(fresh) = active_edit(rt, true) else {
        return false;
    };
    let ActiveEdit::Dom(target) = fresh else {
        return false;
    };
    let Some((range_idx, r)) = target.range(rt) else {
        return false;
    };
    if !rt.doc.contains(r.start_container) || !rt.doc.contains(r.end_container) {
        return false;
    }
    let collapsed = r.start_container == r.end_container && r.start_offset == r.end_offset;
    let changed = if !collapsed {
        delete_range_in_dom(rt, range_idx)
    } else {
        match previous_char_before(rt, target.host, r.start_container, r.start_offset) {
            Some((node, start, count)) => {
                let ok = crate::character_data::replace_data_with_mirror(
                    rt,
                    node,
                    start,
                    count,
                    "",
                )
                .is_ok();
                if ok {
                    let _ = crate::selection::set_document_range(
                        rt,
                        target.doc_root,
                        node,
                        start,
                        node,
                        start,
                        false,
                    );
                }
                ok
            }
            None => false,
        }
    };
    if !changed {
        return false;
    }
    rt.doc.mark_tree_mutated(target.host);
    rt.dom_mutated = true;
    dispatch_input(rt, target.host, input_type, None, dt);
    true
}

fn dom_insert_command(
    rt: &mut JsRuntime,
    target: &DomTarget,
    input_type: &str,
    text: &str,
    dt: Option<ObjId>,
    kind: InsertKind,
) -> bool {
    let event_data = match kind {
        InsertKind::Text => Some(text),
        InsertKind::LineBreak | InsertKind::Paragraph => None,
    };
    if dispatch_before_input(rt, target.host, input_type, event_data, dt) {
        return false;
    }
    let Some(fresh) = active_edit(rt, true) else {
        return false;
    };
    let ActiveEdit::Dom(target) = fresh else {
        return false;
    };
    let changed = match kind {
        InsertKind::Text => {
            let Some((range_idx, r)) = target.range(rt) else {
                return false;
            };
            let has_selection = !(r.start_container == r.end_container
                && r.start_offset == r.end_offset);
            if has_selection && !delete_range_in_dom(rt, range_idx) {
                return false;
            }
            if text.is_empty() {
                true
            } else {
                insert_text_in_dom(rt, &target, text)
            }
        }
        InsertKind::LineBreak => {
            if target.plaintext {
                let Some((range_idx, r)) = target.range(rt) else {
                    return false;
                };
                let has_selection = !(r.start_container == r.end_container
                    && r.start_offset == r.end_offset);
                if has_selection && !delete_range_in_dom(rt, range_idx) {
                    return false;
                }
                insert_text_in_dom(rt, &target, "\n")
            } else {
                insert_break_in_dom(rt, &target)
            }
        }
        InsertKind::Paragraph => {
            if target.plaintext {
                let Some((range_idx, r)) = target.range(rt) else {
                    return false;
                };
                let has_selection = !(r.start_container == r.end_container
                    && r.start_offset == r.end_offset);
                if has_selection && !delete_range_in_dom(rt, range_idx) {
                    return false;
                }
                insert_text_in_dom(rt, &target, "\n")
            } else {
                insert_paragraph_in_dom(rt, &target)
            }
        }
    };
    if !changed {
        return false;
    }
    let host = target.host;
    dispatch_input(rt, host, input_type, event_data, dt);
    true
}

#[derive(Clone, Copy)]
enum InsertKind {
    Text,
    LineBreak,
    Paragraph,
}

fn command_insert_text(rt: &mut JsRuntime, text: &str) -> bool {
    let Some(ctx) = active_edit(rt, true) else {
        return false;
    };
    match ctx {
        ActiveEdit::Text(node) => text_control_insert(rt, node, "insertText", text, None),
        ActiveEdit::Dom(target) => {
            dom_insert_command(rt, &target, "insertText", text, None, InsertKind::Text)
        }
    }
}

fn command_insert_line_break(rt: &mut JsRuntime) -> bool {
    let Some(ctx) = active_edit(rt, true) else {
        return false;
    };
    match ctx {
        ActiveEdit::Text(node) => text_control_insert(rt, node, "insertLineBreak", "\n", None),
        ActiveEdit::Dom(target) => {
            dom_insert_command(rt, &target, "insertLineBreak", "", None, InsertKind::LineBreak)
        }
    }
}

fn command_insert_paragraph(rt: &mut JsRuntime) -> bool {
    let Some(ctx) = active_edit(rt, true) else {
        return false;
    };
    match ctx {
        ActiveEdit::Text(node) => text_control_insert(rt, node, "insertParagraph", "\n", None),
        ActiveEdit::Dom(target) => {
            dom_insert_command(rt, &target, "insertParagraph", "", None, InsertKind::Paragraph)
        }
    }
}

fn command_delete(rt: &mut JsRuntime) -> bool {
    let Some(ctx) = active_edit(rt, true) else {
        return false;
    };
    match ctx {
        ActiveEdit::Text(node) => {
            text_control_delete(rt, node, "deleteContentBackward", None, true)
        }
        ActiveEdit::Dom(target) => dom_delete_command(rt, &target, "deleteContentBackward", None),
    }
}

fn command_select_all(rt: &mut JsRuntime, doc_nid: NodeId) -> bool {
    if let Some(f) = focused_node(rt)
        && let Some(el) = rt.doc.as_element_mut(f).filter(|el| el.is_text_control())
    {
        el.selection = Some((0, el.input_value.len()));
        rt.doc.mark_tree_mutated(f);
        rt.dom_mutated = true;
        return true;
    }
    let host = if let Some(f) = focused_node(rt) {
        editing_host(rt, f).map(|(host, _)| host)
    } else {
        None
    };
    let target = host
        .or_else(|| {
            rt.design_mode_docs
                .get(&doc_nid)
                .copied()
                .unwrap_or(false)
                .then(|| document_body(rt, doc_nid))
                .flatten()
        })
        .or_else(|| document_body(rt, doc_nid))
        .or_else(|| rt.doc.element_children(doc_nid).into_iter().next())
        .unwrap_or(doc_nid);
    let len = node_length(&rt.doc, target);
    crate::selection::set_document_range(rt, doc_nid, target, 0, target, len, false).is_some()
}

pub fn clipboard_copy_event(
    rt: &mut JsRuntime,
    cut: bool,
    fallback_text: &str,
) -> ClipboardCopyResult {
    let payload = build_copy_payload(rt, fallback_text);
    let dt = new_transfer(rt, true);
    seed_text(rt, dt, &payload.plain, payload.html.as_deref());
    let prevented = dispatch_event(
        rt,
        if cut { "cut" } else { "copy" },
        Some(payload.target),
        dt,
    );
    let modified = is_modified(rt, dt);
    let plain = get_data_raw(rt, dt, "text/plain");
    let html = {
        let h = get_data_raw(rt, dt, "text/html");
        (!h.is_empty()).then_some(h)
    };
    ClipboardCopyResult {
        handled: payload.has_selection || payload.editable || prevented || modified,
        prevented,
        modified,
        plain,
        html,
        has_selection: payload.has_selection,
        editable: payload.editable,
        cut_target: if cut {
            payload.cut_target
        } else {
            None
        },
    }
}

pub fn clipboard_paste_event(
    rt: &mut JsRuntime,
    plain: &str,
    html: Option<&str>,
) -> ClipboardPasteResult {
    let target = default_target(rt, None);
    let dt = text_transfer(rt, plain, html);
    let prevented = dispatch_event(rt, "paste", Some(target), dt);
    ClipboardPasteResult {
        handled: has_editable_context(rt) || prevented,
        prevented,
        inserted: false,
    }
}

fn dom_cut_range_matches(range: &RangeState, target: ClipboardCutTarget) -> bool {
    match target {
        ClipboardCutTarget::Dom {
            start_container,
            start_offset,
            end_container,
            end_offset,
            ..
        } => {
            range.start_container == start_container
                && range.start_offset == start_offset
                && range.end_container == end_container
                && range.end_offset == end_offset
        }
        ClipboardCutTarget::Text { .. } => false,
    }
}

/// Whether focus still belongs to the original contenteditable/designMode
/// host. A cut handler that moved focus to another control must not cause the
/// default deletion to run against the old selection.
fn dom_focus_matches(rt: &JsRuntime, doc_root: NodeId, host: NodeId) -> bool {
    let design_mode = rt.design_mode_docs.get(&doc_root).copied().unwrap_or(false);
    let Some(f) = focused_node(rt) else {
        // In `designMode` the document itself is editable and an active
        // Selection does not require an element focus; without designMode a
        // blurred or refocused document no longer matches the cut target.
        return design_mode;
    };
    if f == host || editing_host(rt, f).is_some_and(|(h, _)| h == host) {
        return true;
    }
    design_mode && document_root_for_node(rt, f) == doc_root
}

fn dom_cut_delete(rt: &mut JsRuntime, target: ClipboardCutTarget, selected: &str) -> bool {
    let ClipboardCutTarget::Dom { doc_root, host, .. } = target else {
        return false;
    };
    let current_range = |rt: &mut JsRuntime| -> Option<RangeState> {
        if !dom_focus_matches(rt, doc_root, host) {
            return None;
        }
        let Some(ActiveEdit::Dom(fresh)) = active_edit(rt, false) else {
            return None;
        };
        if fresh.doc_root != doc_root || fresh.host != host {
            return None;
        }
        let range = fresh.range(rt).map(|(_, range)| range)?;
        if !dom_cut_range_matches(&range, target) {
            return None;
        }
        Some(range)
    };
    if current_range(rt).is_none() {
        return false;
    }
    let dt = text_transfer(rt, selected, None);
    if dispatch_before_input(rt, host, "deleteByCut", None, Some(dt)) {
        return false;
    }
    // Revalidate focus, the editing host and the exact copied range after
    // `beforeinput`: a handler may have moved focus or collapsed/shifted the
    // selection without cancelling the event. Only the range that was copied
    // may be removed.
    if current_range(rt).is_none() {
        return false;
    }
    let Some(ActiveEdit::Dom(fresh)) = active_edit(rt, false) else {
        return false;
    };
    let Some((range_idx, r)) = fresh.range(rt) else {
        return false;
    };
    if fresh.doc_root != doc_root
        || fresh.host != host
        || !dom_cut_range_matches(&r, target)
    {
        return false;
    }
    if !delete_range_in_dom(rt, range_idx) {
        return false;
    }
    if let Some((_after_idx, after)) = fresh.range(rt) {
        if rt.doc.contains(after.start_container) && rt.doc.contains(after.end_container) {
            let _ = crate::selection::set_document_range(
                rt,
                fresh.doc_root,
                after.start_container,
                after.start_offset,
                after.start_container,
                after.start_offset,
                false,
            );
        }
    }
    rt.doc.mark_tree_mutated(fresh.host);
    rt.dom_mutated = true;
    dispatch_input(rt, fresh.host, "deleteByCut", None, Some(dt));
    true
}

pub fn clipboard_default_cut(rt: &mut JsRuntime) -> bool {
    let Some(ctx) = active_edit(rt, false) else {
        return false;
    };
    match ctx {
        ActiveEdit::Text(node) => {
            let Some(el) = rt
                .doc
                .as_element(node)
                .filter(|el| el.is_text_control() && el.can_edit())
            else {
                return false;
            };
            let range = el.selection_range();
            if range.is_empty() {
                return false;
            }
            let selected = el.input_value[range.clone()].to_owned();
            let dt = text_transfer(rt, &selected, None);
            text_control_delete_matching(rt, node, "deleteByCut", Some(dt), false, Some(range))
        }
        ActiveEdit::Dom(target) => {
            let Some((_range_idx, r)) = target.range(rt) else {
                return false;
            };
            let selected = range_to_string(&rt.doc, &r);
            // Nothing textual to put on the clipboard (e.g. an `<img>`-only
            // selection): the cut must not destroy content.
            if selected.is_empty() {
                return false;
            }
            let expected = ClipboardCutTarget::Dom {
                doc_root: target.doc_root,
                host: target.host,
                start_container: r.start_container,
                start_offset: r.start_offset,
                end_container: r.end_container,
                end_offset: r.end_offset,
            };
            dom_cut_delete(rt, expected, &selected)
        }
    }
}

/// Completes a native cut for the target captured before its `cut` event was
/// dispatched. A missing target refuses the deletion: native input paths
/// always pass the captured target so a focus-changing handler cannot
/// redirect the deletion to unrelated text.
pub fn clipboard_default_cut_for(
    rt: &mut JsRuntime,
    target: Option<ClipboardCutTarget>,
) -> bool {
    let Some(target) = target else {
        return false;
    };
    match target {
        ClipboardCutTarget::Text { node, start, end } => {
            if rt.focused_node != Some(node) {
                return false;
            }
            let Some(el) = rt
                .doc
                .as_element(node)
                .filter(|el| el.is_text_control() && el.can_edit())
            else {
                return false;
            };
            let range = el.selection_range();
            if range.start != start || range.end != end || range.is_empty() {
                return false;
            }
            let selected = el.input_value[range.clone()].to_owned();
            let dt = text_transfer(rt, &selected, None);
            text_control_delete_matching(
                rt,
                node,
                "deleteByCut",
                Some(dt),
                false,
                Some(start..end),
            )
        }
        ClipboardCutTarget::Dom { doc_root, host, .. } => {
            if !dom_focus_matches(rt, doc_root, host) {
                return false;
            }
            let Some(ActiveEdit::Dom(current)) = active_edit(rt, false) else {
                return false;
            };
            if current.doc_root != doc_root || current.host != host {
                return false;
            }
            let Some(r) = current.range(rt).map(|(_, r)| r) else {
                return false;
            };
            if !dom_cut_range_matches(&r, target) {
                return false;
            }
            let selected = range_to_string(&rt.doc, &r);
            if selected.is_empty() {
                return false;
            }
            dom_cut_delete(rt, target, &selected)
        }
    }
}

pub fn clipboard_default_paste(
    rt: &mut JsRuntime,
    plain: &str,
    html: Option<&str>,
) -> bool {
    if plain.is_empty() {
        return false;
    }
    let Some(ctx) = active_edit(rt, true) else {
        return false;
    };
    match ctx {
        ActiveEdit::Text(node) => {
            let dt = text_transfer(rt, plain, html);
            text_control_insert(rt, node, "insertFromPaste", plain, Some(dt))
        }
        ActiveEdit::Dom(target) => {
            let normalized = normalize_newlines(plain);
            let dt = text_transfer(rt, &normalized, html);
            if dispatch_before_input(
                rt,
                target.host,
                "insertFromPaste",
                Some(&normalized),
                Some(dt),
            ) {
                return false;
            }
            let Some(fresh) = active_edit(rt, true) else {
                return false;
            };
            let ActiveEdit::Dom(target) = fresh else {
                return false;
            };
            let Some((range_idx, r)) = target.range(rt) else {
                return false;
            };
            if !(r.start_container == r.end_container && r.start_offset == r.end_offset)
                && !delete_range_in_dom(rt, range_idx)
            {
                return false;
            }
            if !insert_text_in_dom(rt, &target, &normalized) {
                return false;
            }
            dispatch_input(
                rt,
                target.host,
                "insertFromPaste",
                Some(&normalized),
                Some(dt),
            );
            true
        }
    }
}

pub fn clipboard_paste_action(
    rt: &mut JsRuntime,
    plain: &str,
    html: Option<&str>,
) -> ClipboardPasteResult {
    let result = clipboard_paste_event(rt, plain, html);
    if result.prevented {
        return result;
    }
    let inserted = clipboard_default_paste(rt, plain, html);
    ClipboardPasteResult {
        handled: result.handled || inserted,
        prevented: false,
        inserted,
    }
}

/// Builds the read-only clipboard payload attached to `InputEvent.dataTransfer`.
pub fn clipboard_input_transfer(rt: &mut JsRuntime, text: &str) -> ObjId {
    text_transfer(rt, text, None)
}

/// Common preconditions for any system clipboard access from script.
/// Clipboard API access is deliberately top-level-only: a host-managed child
/// `Tab` has `parent_frame_node` set, and in-heap realms already fail the
/// realm checks below. Permissions-Policy only narrows this decision.
fn clipboard_available(rt: &JsRuntime) -> bool {
    rt.realms.current == 0
        && rt.realms.caller == 0
        && !rt.frames.opaque
        && rt.frames.parent_frame_node.is_none()
        && rt.http_client.renderer.is_some()
        && crate::webcrypto::is_secure_context(rt)
}

/// Reads require a trusted paste grant (`Shortcut::authorizes(rt, false)`).
/// Ambient transient activation is deliberately not enough: during its 5 s
/// window any click handler or timer could otherwise exfiltrate the clipboard.
fn clipboard_read_grant(rt: &JsRuntime) -> bool {
    clipboard_available(rt)
        && rt.clipboard_allowed(false)
        && crate::web_apis::clipboard::Shortcut::authorizes(rt, false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipboardWriteGrant {
    Shortcut,
    /// Transient activation version captured before event dispatch. Handlers
    /// that spend activation (fullscreen, popup, `consume_user_activation`)
    /// bump the serial, so the captured value can no longer authorize a write.
    Transient(u64),
}

/// Writes may use a trusted copy/cut shortcut or transient user activation.
/// A trusted shortcut wins when both are present; transient activation is
/// reported only when it is actually the source of permission.
fn clipboard_write_grant(rt: &JsRuntime) -> Option<ClipboardWriteGrant> {
    if !clipboard_available(rt) || !rt.clipboard_allowed(true) {
        return None;
    }
    if crate::web_apis::clipboard::Shortcut::authorizes(rt, true) {
        Some(ClipboardWriteGrant::Shortcut)
    } else if let Some(serial) = rt.fullscreen.activation_version() {
        Some(ClipboardWriteGrant::Transient(serial))
    } else {
        None
    }
}

/// Spends only the grant that authorized the operation: a shortcut is
/// direction-checked (and rejects any pending `navigator.clipboard` promise),
/// transient activation is consumed only when it was the source.
fn consume_write_grant(rt: &mut JsRuntime, grant: ClipboardWriteGrant) {
    match grant {
        ClipboardWriteGrant::Shortcut => {
            crate::web_apis::clipboard::Shortcut::consume(rt, true);
        }
        ClipboardWriteGrant::Transient(_) => rt.fullscreen.consume_transient(),
    }
}

/// Revalidates a write grant captured before event dispatch. A `copy`/`cut`
/// handler may spend transient activation (`requestFullscreen`, popups,
/// top-level navigation) or otherwise invalidate the shortcut; a consumed
/// grant must not authorize the clipboard IPC write that follows the handler.
fn write_grant_still_valid(rt: &JsRuntime, grant: ClipboardWriteGrant) -> bool {
    if !clipboard_available(rt) || !rt.clipboard_allowed(true) {
        return false;
    }
    match grant {
        ClipboardWriteGrant::Shortcut => crate::web_apis::clipboard::Shortcut::authorizes(rt, true),
        ClipboardWriteGrant::Transient(serial) => {
            rt.fullscreen.activation_version() == Some(serial)
        }
    }
}

fn read_clipboard_ipc(rt: &JsRuntime) -> Option<String> {
    let renderer = rt.http_client.renderer.as_ref()?;
    renderer
        .peer
        .request::<Option<String>>(Service::Clipboard, &(renderer.document, None::<String>))
        .ok()
        .flatten()
        .filter(|s| s.len() <= MAX_CLIPBOARD_TEXT)
}

fn write_clipboard_ipc(rt: &JsRuntime, text: &str) -> bool {
    let Some(renderer) = rt.http_client.renderer.as_ref() else {
        return false;
    };
    renderer
        .peer
        .request::<Option<String>>(Service::Clipboard, &(renderer.document, Some(text.to_owned())))
        .ok()
        .flatten()
        .is_some()
}

fn command_copy(rt: &mut JsRuntime, cut: bool) -> bool {
    if rt.events.clipboard_command {
        return false;
    }
    let Some(grant) = clipboard_write_grant(rt) else {
        return false;
    };
    rt.events.clipboard_command = true;
    let outcome = command_copy_inner(rt, cut, grant);
    rt.events.clipboard_command = false;
    outcome
}

fn command_copy_inner(
    rt: &mut JsRuntime,
    cut: bool,
    grant: ClipboardWriteGrant,
) -> bool {
    let result = clipboard_copy_event(rt, cut, "");
    if result.prevented && !result.modified {
        // The page canceled the clipboard event without replacing its data:
        // report success and spend the one-shot grant, but issue no IPC write.
        consume_write_grant(rt, grant);
        return true;
    }
    // Cheap validations before spending the one-shot grant: an unsuccessful
    // copy/cut (nothing selected, no editable context, only non-text content
    // such as an `<img>`, or oversized/unsafe text) keeps the activation.
    if !result.has_selection && !result.editable && !result.modified {
        return false;
    }
    if cut && !result.prevented && !result.editable {
        return false;
    }
    if result.plain.is_empty() && !result.modified {
        return false;
    }
    if result.plain.len() > MAX_CLIPBOARD_TEXT || result.plain.contains('\0') {
        return false;
    }
    // Revalidate the captured grant after the event handlers ran and before
    // touching the clipboard IPC. A `copy`/`cut` handler may have spent
    // transient activation (`requestFullscreen`, popup) or invalidated the
    // shortcut; a grant consumed by the handler must not authorize this write.
    if !write_grant_still_valid(rt, grant) {
        return false;
    }
    // Write first. A cut only removes the selection once the clipboard write
    // actually succeeded, so a failed write (or a selection with no text,
    // such as an `<img>`) never destroys content.
    if !write_clipboard_ipc(rt, &result.plain) {
        return false;
    }
    // Explicit contract: the one-shot write grant is spent after a successful
    // clipboard write even when a cut's default deletion is canceled later.
    // The write already happened; keeping the grant would authorize a second
    // clipboard operation on the next tick or within the transient window.
    consume_write_grant(rt, grant);
    if cut && !result.prevented && result.editable {
        // Explicit contract: `execCommand('cut')` returns true only when the
        // selection was actually removed. The clipboard write already
        // happened, so a canceled `beforeinput`, a replaced target or a
        // selection shift keeps the content in place and reports false.
        if !clipboard_default_cut_for(rt, result.cut_target) {
            return false;
        }
    }
    true
}

fn command_paste(rt: &mut JsRuntime) -> bool {
    if rt.events.clipboard_command {
        return false;
    }
    if !has_editable_context(rt) {
        return false;
    }
    if !clipboard_read_grant(rt) {
        return false;
    }
    rt.events.clipboard_command = true;
    let outcome = command_paste_inner(rt);
    rt.events.clipboard_command = false;
    outcome
}

fn command_paste_inner(rt: &mut JsRuntime) -> bool {
    // Spend the read grant before the IPC read so a handler cannot use it to
    // read again. Reads are shortcut-only; transient activation is not
    // consumed by a read. The read happens before any page handler, so a
    // handler spending the grant cannot authorize a later clipboard IPC for
    // this command.
    crate::web_apis::clipboard::Shortcut::consume(rt, false);
    let Some(text) = read_clipboard_ipc(rt) else {
        return false;
    };
    let result = clipboard_paste_event(rt, &text, None);
    if result.prevented {
        return result.handled;
    }
    clipboard_default_paste(rt, &text, None)
}

fn require_document(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    unwrap_dom_node(rt, this)
        .filter(|&n| matches!(rt.doc.nodes.get(n.0).map(|x| &x.kind), Some(NodeKind::Document)))
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))
}

fn command_arg(rt: &mut JsRuntime, args: &[JsVal]) -> Result<String, JsVal> {
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required"));
    };
    Ok(rt.checked_text(value)?.to_string())
}

fn supported_command(command: &str) -> bool {
    matches!(
        command,
        "inserttext"
            | "insertlinebreak"
            | "insertparagraph"
            | "delete"
            | "selectall"
            | "copy"
            | "cut"
            | "paste"
    )
}

fn exec_command(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let doc_nid = require_document(rt, &this)?;
    let command = command_arg(rt, args)?.to_ascii_lowercase();
    let value = match args.get(2) {
        None | Some(JsVal::Undefined) => String::new(),
        Some(v) => rt.checked_text(v)?.to_string(),
    };
    let ok = match command.as_str() {
        "inserttext" => command_insert_text(rt, &value),
        "insertlinebreak" => command_insert_line_break(rt),
        "insertparagraph" => command_insert_paragraph(rt),
        "delete" => command_delete(rt),
        "selectall" => command_select_all(rt, doc_nid),
        "copy" => command_copy(rt, false),
        "cut" => command_copy(rt, true),
        "paste" => command_paste(rt),
        _ => false,
    };
    Ok(JsVal::Bool(ok))
}

fn query_supported(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let _ = require_document(rt, &this)?;
    let command = command_arg(rt, args)?.to_ascii_lowercase();
    Ok(JsVal::Bool(supported_command(&command)))
}

fn query_enabled(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let _ = require_document(rt, &this)?;
    let command = command_arg(rt, args)?.to_ascii_lowercase();
    let enabled = match command.as_str() {
        "inserttext" | "insertlinebreak" | "insertparagraph" | "delete" | "paste" => {
            has_editable_context(rt)
        }
        "selectall" => true,
        "copy" => has_selection_content(rt),
        "cut" => has_editable_context(rt) && has_selection_content(rt),
        _ => false,
    };
    Ok(JsVal::Bool(enabled))
}

fn query_state(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let _ = require_document(rt, &this)?;
    let command = command_arg(rt, args)?.to_ascii_lowercase();
    // None of the supported commands are toggles; unsupported commands have
    // no state either, so the honest answer is always false.
    let _ = supported_command(&command);
    Ok(JsVal::Bool(false))
}

fn query_value(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let _ = require_document(rt, &this)?;
    let _ = command_arg(rt, args)?;
    Ok(JsVal::str(""))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let Some(doc_proto) = rt.dom_interfaces.get("Document").copied() else {
        return;
    };
    rt.set_native_method(doc_proto, "execCommand", exec_command);
    rt.set_native_method(doc_proto, "queryCommandSupported", query_supported);
    rt.set_native_method(doc_proto, "queryCommandEnabled", query_enabled);
    rt.set_native_method(doc_proto, "queryCommandState", query_state);
    rt.set_native_method(doc_proto, "queryCommandValue", query_value);
}
