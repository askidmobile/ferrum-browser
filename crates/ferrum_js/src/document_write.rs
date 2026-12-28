//! Streaming `document.open()/write()/close()` implementation.
//!
//! The HTML parser in `ferrum_html` accepts a complete string, so streaming is
//! modelled as repeated parsing of a safe prefix followed by merging the parsed
//! consequence into the live document. Each pass reparses the whole safe prefix
//! in a temporary document, verifies that the previously written live nodes are
//! still a prefix of the new pre-order list, updates growing text nodes, and
//! inserts only the new tail. Scripts are activated in document order as soon as
//! their complete element is inserted; reentrant `document.write()` calls append
//! to the stream (splicing at the executing script's source boundary) and the
//! outer loop reparses the extended stream.

use crate::web_apis::{DomEventInit, dispatch_dom_event};
use crate::JsRuntime;
use ferrum_html::dom::NodeKind;
use ferrum_html::{CompatMode, Document, ElementData, Namespace, NodeId};
use std::collections::{HashMap, HashSet};

pub(crate) struct WriteStream {
    pub(crate) html: String,
    /// Live nodes created by the stream so far, in document pre-order.
    pub(crate) written: Vec<NodeId>,
    /// Byte length of the stream prefix already parsed and merged.
    pub(crate) consumed: usize,
    /// A previous pass did not match the live document; the unmerged tail is
    /// buffered until `close()` and inserted as a fragment fallback.
    pub(crate) broken: bool,
    pub(crate) generation: u64,
    /// True while a parse/merge pass is executing document scripts.
    pub(crate) merging: bool,
    /// Incremented by `document.write()` calls happening during a merge pass.
    pub(crate) reentry: u64,
    /// Active parser-insertion offsets for scripts executed by the stream;
    /// the top entry is the source position where `document.write()` from the
    /// currently executing script is spliced. Entries are byte offsets in
    /// `html` and are shifted whenever nested text is inserted before them.
    pub(crate) splice_stack: Vec<usize>,
    /// Compatibility mode has been determined from the stream's leading token.
    pub(crate) compat_committed: bool,
}

impl WriteStream {
    fn new(generation: u64) -> Self {
        Self {
            html: String::new(),
            written: Vec::new(),
            consumed: 0,
            broken: false,
            generation,
            merging: false,
            reentry: 0,
            splice_stack: Vec::new(),
            compat_committed: false,
        }
    }
}

fn next_generation(rt: &mut JsRuntime) -> u64 {
    let generation = rt.next_write_stream_generation;
    rt.next_write_stream_generation = generation.wrapping_add(1).max(1);
    generation
}

/// Detects a leading HTML DOCTYPE in markup written through `document.write()`.
/// Returns the parsed doctype data only when the DOCTYPE is the first token
/// besides whitespace and complete comments, matching the parser's "initial"
/// mode.
pub(crate) fn leading_doctype_from_html(html: &str) -> Option<ferrum_html::DoctypeData> {
    let mut rest = html;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let Some(after) = rest.strip_prefix("<!--") else {
            break;
        };
        let end = after.find("-->")?;
        rest = &after[end + 3..];
    }
    if !rest.get(..9)?.eq_ignore_ascii_case("<!doctype") {
        return None;
    }
    let (body, terminated) = match rest[9..].split_once('>') {
        Some((body, _)) => (body, true),
        None => (&rest[9..], false),
    };
    Some(ferrum_html::DoctypeData::from_html(body, terminated))
}

fn doc_ready_state(rt: &JsRuntime, doc_nid: NodeId) -> String {
    let Some(obj) = rt.realms.doc_obj_for_root(doc_nid) else {
        return String::new();
    };
    match rt.heap[obj.0].props.get("readyState").map(|slot| &slot.value) {
        Some(crate::JsVal::Str(text)) => text.to_string(),
        _ => String::new(),
    }
}

fn doc_realm(rt: &JsRuntime, doc_nid: NodeId) -> Option<u16> {
    if doc_nid == rt.doc.root() {
        Some(0)
    } else {
        rt.realms.active_realm_for_doc(doc_nid)
    }
}

// ============================================================================
// Safe prefix scanner
// ============================================================================

fn is_raw_text_tag(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "xmp"
            | "noembed"
            | "noframes"
            | "iframe"
            | "textarea"
            | "title"
    )
}

fn skip_tag(input: &str, bytes: &[u8], start: usize) -> Option<(usize, String, bool)> {
    let len = bytes.len();
    let mut j = start + 1;
    let name_start = j;
    while j < len
        && !bytes[j].is_ascii_whitespace()
        && bytes[j] != b'>'
        && bytes[j] != b'/'
    {
        j += 1;
    }
    let name = input
        .get(name_start..j)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut self_closing = false;
    while j < len {
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= len {
            return None;
        }
        if bytes[j] == b'>' {
            return Some((j + 1, name, self_closing));
        }
        if bytes[j] == b'/' {
            self_closing = true;
            j += 1;
            if j < len && bytes[j] == b'>' {
                return Some((j + 1, name, self_closing));
            }
            continue;
        }
        let attr_start = j;
        while j < len
            && !bytes[j].is_ascii_whitespace()
            && bytes[j] != b'='
            && bytes[j] != b'>'
            && (bytes[j] != b'/' || j == attr_start)
        {
            j += 1;
        }
        if j == attr_start {
            j += 1;
            continue;
        }
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < len && bytes[j] == b'=' {
            j += 1;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                let quote = bytes[j];
                j += 1;
                while j < len && bytes[j] != quote {
                    j += 1;
                }
                if j < len {
                    j += 1;
                }
            } else {
                while j < len
                    && !bytes[j].is_ascii_whitespace()
                    && bytes[j] != b'>'
                {
                    j += 1;
                }
            }
        }
    }
    None
}

/// Returns the safe complete prefix length and the source end offsets of
/// complete `<script>` elements in source order.
fn scan_html(input: &str) -> (usize, Vec<usize>) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut safe = 0usize;
    let mut script_ends = Vec::new();

    while i < len {
        if bytes[i] == b'<' {
            if input[i..].starts_with("<!--") {
                let tail = &input[i + 4..];
                let end = if tail.starts_with('>') {
                    Some(i + 5)
                } else if tail.starts_with("->") {
                    Some(i + 6)
                } else {
                    tail.find("-->").map(|off| i + 4 + off + 3)
                };
                let Some(end) = end else {
                    return (i, script_ends);
                };
                safe = end;
                i = end;
                continue;
            }
            if input[i..].starts_with("<![CDATA[") {
                let Some(off) = input[i + 9..].find("]]>") else {
                    return (i, script_ends);
                };
                let end = i + 9 + off + 3;
                safe = end;
                i = end;
                continue;
            }
            if input[i..].starts_with("<?") {
                let Some(off) = input[i + 2..].find('>') else {
                    return (i, script_ends);
                };
                let end = i + 2 + off + 1;
                safe = end;
                i = end;
                continue;
            }
            if input[i..].starts_with("<!") {
                let Some(off) = input[i + 2..].find('>') else {
                    return (i, script_ends);
                };
                let end = i + 2 + off + 1;
                safe = end;
                i = end;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'/') {
                if bytes.get(i + 2).is_some_and(|b| b.is_ascii_alphabetic()) {
                    let Some(off) = input[i + 2..].find('>') else {
                        return (i, script_ends);
                    };
                    let end = i + 2 + off + 1;
                    safe = end;
                    i = end;
                    continue;
                }
                if i + 2 >= len {
                    return (i, script_ends);
                }
                safe = i + 1;
                i += 1;
                continue;
            }
            if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
                let Some((tag_end, name, self_closing)) = skip_tag(input, bytes, i) else {
                    return (i, script_ends);
                };
                if is_raw_text_tag(&name) && !self_closing {
                    let raw_start = i;
                    let mut cursor = tag_end;
                    let mut close_end = None;
                    loop {
                        let Some(rel) = input[cursor..].find('<') else {
                            break;
                        };
                        let close_pos = cursor + rel;
                        let name_end = close_pos + 2 + name.len();
                        if let Some(candidate) = input.get(close_pos + 2..name_end)
                            && bytes.get(close_pos + 1) == Some(&b'/')
                            && candidate.eq_ignore_ascii_case(&name)
                        {
                            let after = bytes.get(name_end).copied().unwrap_or(b'>');
                            if after == b'>' || after == b'/' || after.is_ascii_whitespace() {
                                let Some(rest) = input.get(name_end..) else {
                                    break;
                                };
                                let Some(off) = rest.find('>') else {
                                    break;
                                };
                                close_end = Some(name_end + off + 1);
                                break;
                            }
                        }
                        cursor = close_pos + 1;
                    }
                    let Some(end) = close_end else {
                        return (raw_start, script_ends);
                    };
                    if name == "script" {
                        script_ends.push(end);
                    }
                    safe = end;
                    i = end;
                    continue;
                }
                if name == "script" {
                    script_ends.push(tag_end);
                }
                safe = tag_end;
                i = tag_end;
                continue;
            }
            // A trailing `<` may become a tag on the next write; keep it buffered.
            if i + 1 >= len {
                return (i, script_ends);
            }
            safe = i + 1;
            i += 1;
            continue;
        }

        // Plain text, including possible entity references.
        let mut j = i;
        let mut pending_amp = None;
        while j < len && bytes[j] != b'<' {
            if bytes[j] == b'&' {
                pending_amp = Some(j);
                j += 1;
                while j < len {
                    let c = bytes[j];
                    if c == b';' {
                        j += 1;
                        pending_amp = None;
                        break;
                    }
                    if c.is_ascii_alphanumeric() || c == b'#' {
                        j += 1;
                        continue;
                    }
                    pending_amp = None;
                    break;
                }
                continue;
            }
            if bytes[j] >= 0x80 {
                let ch_len = input[j..]
                    .chars()
                    .next()
                    .map_or(1, |ch| ch.len_utf8());
                j += ch_len;
            } else {
                j += 1;
            }
        }
        if j >= len {
            return (pending_amp.unwrap_or(j), script_ends);
        }
        if let Some(amp) = pending_amp {
            return (amp, script_ends);
        }
        safe = j;
        i = j;
    }
    (safe, script_ends)
}

fn safe_prefix_len(input: &str) -> usize {
    scan_html(input).0
}

// ============================================================================
// Temporary parse tree representation
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum TempKind {
    Element,
    Text,
    Comment,
    Doctype,
}

struct TempNode {
    id: NodeId,
    parent: Option<usize>,
    kind: TempKind,
    script_ordinal: Option<usize>,
    inside_template: bool,
}

fn is_script_element_in(doc: &Document, id: NodeId) -> bool {
    doc.as_element(id).is_some_and(|el| {
        el.local_name() == "script"
            && matches!(el.namespace, Namespace::Html | Namespace::Svg)
    })
}

fn content_children(doc: &Document, id: NodeId) -> Vec<NodeId> {
    if let Some(content) = doc.template_contents(id) {
        doc.children(content)
    } else {
        doc.children(id)
    }
}

fn flatten_temp_nodes(doc: &Document) -> Vec<TempNode> {
    let mut out = Vec::new();
    let mut stack: Vec<(NodeId, Option<usize>, bool)> = doc
        .children(doc.root())
        .into_iter()
        .rev()
        .map(|id| (id, None, false))
        .collect();
    let mut script_ordinal = 0usize;
    while let Some((id, parent, inside_template)) = stack.pop() {
        let Some(node) = doc.nodes.get(id.0) else {
            continue;
        };
        let (kind, tag_is_template, script_here) = match &node.kind {
            NodeKind::Element(el) => (
                TempKind::Element,
                el.namespace == Namespace::Html && el.tag_name == "template",
                el.local_name() == "script"
                    && matches!(el.namespace, Namespace::Html | Namespace::Svg),
            ),
            NodeKind::Text(_) => (TempKind::Text, false, false),
            NodeKind::Comment(_) => (TempKind::Comment, false, false),
            NodeKind::Doctype(_) => (TempKind::Doctype, false, false),
            _ => continue,
        };
        let ordinal = if script_here {
            let ordinal = script_ordinal;
            script_ordinal += 1;
            Some(ordinal)
        } else {
            None
        };
        let idx = out.len();
        out.push(TempNode {
            id,
            parent,
            kind,
            script_ordinal: ordinal,
            inside_template,
        });
        let child_in_template = inside_template || tag_is_template;
        let children = content_children(doc, id);
        for child in children.into_iter().rev() {
            stack.push((child, Some(idx), child_in_template));
        }
    }
    out
}

fn temp_is_descendant(nodes: &[TempNode], index: usize, ancestor: usize) -> bool {
    let mut parent = nodes.get(index).and_then(|n| n.parent);
    while let Some(idx) = parent {
        if idx == ancestor {
            return true;
        }
        if idx >= index {
            break;
        }
        parent = nodes.get(idx).and_then(|n| n.parent);
    }
    false
}

fn normalize_temp_document(doc: &mut Document) {
    // The Ferrum parser keeps leading text tokens as direct children of
    // `<html>` until a body-opening tag arrives; browsers place that text in
    // the implicit body before any later body content.
    let Some(html) = doc
        .children(doc.root())
        .into_iter()
        .find(|&id| {
            doc.as_element(id).is_some_and(|el| {
                el.namespace == Namespace::Html && el.tag_name == "html"
            })
        })
    else {
        return;
    };
    let Some(body) = doc.children(html).into_iter().find(|&id| {
        doc.as_element(id)
            .is_some_and(|el| el.namespace == Namespace::Html && el.tag_name == "body")
    }) else {
        return;
    };
    let texts: Vec<NodeId> = doc
        .children(html)
        .into_iter()
        .filter(|&id| matches!(doc.nodes[id.0].kind, NodeKind::Text(_)))
        .collect();
    if texts.is_empty() {
        return;
    }
    let anchor = doc.children(body).first().copied();
    for tid in texts {
        doc.detach(tid);
        doc.insert_before(body, tid, anchor);
    }
}

fn copy_temp_shallow(
    rt: &mut JsRuntime,
    temp: &Document,
    temp_id: NodeId,
    doc_nid: NodeId,
) -> NodeId {
    let Some(node) = temp.nodes.get(temp_id.0) else {
        return rt.doc.create_text("");
    };
    let id = match &node.kind {
        NodeKind::Element(el) => {
            let el: ElementData = el.clone();
            rt.doc.alloc_node(NodeKind::Element(el))
        }
        NodeKind::Text(text) => rt.doc.create_text(text),
        NodeKind::Comment(text) => {
            if let Some(target) = temp.pi_target(temp_id) {
                rt.doc.create_processing_instruction(target, text)
            } else {
                rt.doc.create_comment(text)
            }
        }
        NodeKind::Doctype(dt) => rt.doc.alloc_node(NodeKind::Doctype(dt.clone())),
        NodeKind::Document | NodeKind::DocumentFragment => rt.doc.create_fragment(),
    };
    rt.doc.nodes[id.0].owner_doc = doc_nid;
    if let Some(content) = rt.doc.template_contents(id) {
        rt.doc.nodes[content.0].owner_doc = doc_nid;
    }
    id
}

// ============================================================================
// Compatibility mode while streaming
// ============================================================================

fn update_stream_compat(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    temp: &Document,
) {
    let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid) else {
        return;
    };
    if stream.generation != generation || stream.compat_committed {
        return;
    }
    // The first meaningful prefix (or final EOF) has already been parsed.
    // Use its initial insertion mode, including any force-quirks flag.
    if !rt.doc.is_fixed_no_quirks(doc_nid) {
        let mode = temp.compat_mode(temp.root(), "text/html");
        rt.doc.set_compat_override(doc_nid, Some(mode));
    }
    stream.compat_committed = true;
}

// ============================================================================
// Script activation
// ============================================================================

fn activate_root_blocking_script(rt: &mut JsRuntime, nid: NodeId) {
    if let Some(raw_src) = rt.doc.get_attribute(nid, "src") {
        rt.record_script_prepared(nid);
        let src = raw_src.trim();
        if src.is_empty() {
            if rt.script_can_execute_in_current_doc(nid) {
                let _ = dispatch_dom_event(
                    rt,
                    Some(nid),
                    DomEventInit {
                        event_type: String::from("error"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
            return;
        }
        let Ok(url) = rt.document_base_url.join(src) else {
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("error"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            return;
        };
        let nonce = rt.doc.get_attribute(nid, "nonce");
        let integrity = rt.doc.get_attribute(nid, "integrity").unwrap_or_default();
        if rt.csp.as_ref().is_some_and(|p| {
            !p.allows_script(&rt.base_url, &url, nonce.as_deref(), &integrity, true)
        }) {
            if rt.console.len() < 512 {
                rt.console.push(crate::ConsoleEntry {
                    level: crate::LogLevel::Warn,
                    text: format!(
                        "Blocked external script '{url}' by Content-Security-Policy"
                    ),
                });
            }
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("error"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            return;
        }
        if rt.written_scripts.len() < 128 {
            let req = rt.element_request(nid, url, ferrum_net::ResourceKind::Script, true);
            rt.written_scripts
                .push_back(crate::vm::PendingWrittenScript::External {
                    node: nid,
                    request: req,
                });
        }
    } else if !rt.written_scripts.is_empty() {
        let code = rt.doc.child_text_content(nid);
        if code.is_empty() {
            rt.created_scripts.insert(nid);
            return;
        }
        rt.record_script_prepared(nid);
        let nonce = rt.doc.get_attribute(nid, "nonce");
        let Ok(code) = crate::trusted::prepare(rt, nid, code) else {
            return;
        };
        if rt
            .csp
            .as_ref()
            .is_some_and(|p| !p.allows_script_source(nonce.as_deref(), &code))
        {
            if rt.console.len() < 512 {
                rt.console.push(crate::ConsoleEntry {
                    level: crate::LogLevel::Warn,
                    text: String::from("Blocked inline script by Content-Security-Policy"),
                });
            }
            return;
        }
        if rt.written_scripts.len() < 128 {
            rt.written_scripts
                .push_back(crate::vm::PendingWrittenScript::Inline { node: nid, code });
        }
    } else {
        crate::web_apis::run_inline_written_script(rt, 0, nid);
    }
}

fn activate_child_blocking_script(rt: &mut JsRuntime, doc_nid: NodeId, nid: NodeId) {
    let Some(realm) = rt.realms.active_realm_for_doc(doc_nid) else {
        return;
    };
    if !rt.realms.scripts_allowed(realm) {
        return;
    }
    if let Some(raw_src) = rt.doc.get_attribute(nid, "src") {
        rt.record_script_prepared(nid);
        if raw_src.trim().is_empty() {
            if crate::realms::child_has_blocking_parser_script(rt, realm) {
                crate::realms::queue_child_written_scripts(rt, realm, vec![(nid, true)]);
            } else if rt.script_can_execute_in_current_doc(nid) {
                rt.with_realm(realm, |rt| {
                    let _ = dispatch_dom_event(
                        rt,
                        Some(nid),
                        DomEventInit {
                            event_type: String::from("error"),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                });
            }
        } else {
            crate::realms::queue_child_written_scripts(rt, realm, vec![(nid, true)]);
        }
    } else if crate::realms::child_has_blocking_parser_script(rt, realm) {
        if rt.doc.child_text_content(nid).is_empty() {
            rt.created_scripts.insert(nid);
        } else {
            rt.record_script_prepared(nid);
            crate::realms::queue_child_written_scripts(rt, realm, vec![(nid, false)]);
        }
    } else {
        crate::web_apis::run_inline_written_script(rt, realm, nid);
    }
}

fn activate_new_element(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    nid: NodeId,
) {
    let Some(realm) = doc_realm(rt, doc_nid) else {
        return;
    };
    rt.with_realm(realm, |rt| {
        crate::components::upgrade_tree(rt, nid);
    });
    crate::web_apis::process_connected_nodes(rt, nid);
}

fn activate_new_script(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    nid: NodeId,
) {
    if crate::web_apis::is_blocking_written_classic_script(rt, nid) {
        if doc_nid == rt.doc.root() {
            activate_root_blocking_script(rt, nid);
        } else {
            activate_child_blocking_script(rt, doc_nid, nid);
        }
    } else {
        rt.created_scripts.insert(nid);
        crate::web_apis::prepare_created_script(rt, nid);
    }
}

// ============================================================================
// Merge pass
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum MergeOutcome {
    Done,
    Restart,
    Broken,
    Gone,
}

fn stream_changed(
    rt: &JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    baseline_reentry: u64,
) -> Option<MergeOutcome> {
    let Some(stream) = rt.open_doc_buffers.get(&doc_nid) else {
        return Some(MergeOutcome::Gone);
    };
    if stream.generation != generation {
        return Some(MergeOutcome::Gone);
    }
    if stream.reentry != baseline_reentry {
        return Some(MergeOutcome::Restart);
    }
    None
}

fn validate_written_prefix(
    rt: &JsRuntime,
    doc_nid: NodeId,
    temp: &Document,
    temp_nodes: &[TempNode],
    old_written: &[NodeId],
) -> Option<Vec<(NodeId, String)>> {
    if old_written.len() > temp_nodes.len() {
        return None;
    }
    let mut text_updates = Vec::new();
    for (i, &live_id) in old_written.iter().enumerate() {
        let live_node = rt.doc.nodes.get(live_id.0)?;
        let temp_node = temp.nodes.get(temp_nodes[i].id.0)?;
        match (&live_node.kind, &temp_node.kind) {
            (NodeKind::Element(live_el), NodeKind::Element(temp_el)) => {
                if live_el.tag_name != temp_el.tag_name
                    || live_el.namespace != temp_el.namespace
                {
                    return None;
                }
            }
            (NodeKind::Text(live_text), NodeKind::Text(temp_text)) => {
                if !temp_text.starts_with(live_text.as_str()) {
                    return None;
                }
                if temp_text != live_text {
                    text_updates.push((live_id, temp_text.clone()));
                }
            }
            (NodeKind::Comment(_), NodeKind::Comment(_)) => {}
            (NodeKind::Doctype(_), NodeKind::Doctype(_)) => {}
            _ => return None,
        }
        let expected_parent = match temp_nodes[i].parent {
            None => doc_nid,
            Some(parent_idx) => {
                let parent_live = old_written[parent_idx];
                rt.doc
                    .template_contents(parent_live)
                    .unwrap_or(parent_live)
            }
        };
        if live_node.parent != Some(expected_parent) {
            return None;
        }
    }
    Some(text_updates)
}

fn insert_new_node(
    rt: &mut JsRuntime,
    _doc_nid: NodeId,
    container: NodeId,
    new_id: NodeId,
    written_set: &HashSet<NodeId>,
    cursors: &mut HashMap<NodeId, Option<NodeId>>,
) {
    let after = if let Some(value) = cursors.get(&container) {
        *value
    } else {
        let initial = rt
            .doc
            .children(container)
            .into_iter()
            .rev()
            .find(|child| written_set.contains(child));
        cursors.insert(container, initial);
        initial
    };
    let ref_child = match after {
        Some(anchor) => rt
            .doc
            .nodes
            .get(anchor.0)
            .and_then(|node| node.next_sibling),
        None => rt.doc.children(container).first().copied(),
    };
    if let Some(reference) = ref_child {
        rt.doc.insert_before(container, new_id, Some(reference));
    } else {
        rt.doc.append_child(container, new_id);
    }
    cursors.insert(container, Some(new_id));
}

fn script_span_for(script_ends: &[usize], ordinal: Option<usize>) -> Option<usize> {
    let ordinal = ordinal?;
    script_ends.get(ordinal).copied()
}

fn prefix_has_meaningful_content(prefix: &str) -> bool {
    use ferrum_html::tokenizer::HtmlToken;
    ferrum_html::tokenizer::tokenize_html(prefix)
        .iter()
        .any(|token| match token {
            HtmlToken::Comment(_) => false,
            HtmlToken::Text(text) => !text.trim_ascii().is_empty(),
            _ => true,
        })
}

fn attempt_merge_inner(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    prefix: &str,
    p: usize,
) -> MergeOutcome {
    let old_written = match rt.open_doc_buffers.get(&doc_nid) {
        Some(stream) if stream.generation == generation => stream.written.clone(),
        _ => return MergeOutcome::Gone,
    };
    let baseline_reentry = rt
        .open_doc_buffers
        .get(&doc_nid)
        .filter(|stream| stream.generation == generation)
        .map_or(0, |stream| stream.reentry);

    let mut temp = ferrum_html::parser::parse_inert_html(prefix);
    normalize_temp_document(&mut temp);
    update_stream_compat(rt, doc_nid, generation, &temp);

    let temp_nodes = flatten_temp_nodes(&temp);
    let Some(text_updates) =
        validate_written_prefix(rt, doc_nid, &temp, &temp_nodes, &old_written)
    else {
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.broken = true;
        }
        return MergeOutcome::Broken;
    };
    for (id, text) in text_updates {
        rt.doc.set_character_data(id, text);
    }

    let (_, script_ends) = scan_html(prefix);
    let mut new_written = old_written.clone();
    let mut written_set: HashSet<NodeId> = old_written.iter().copied().collect();
    let mut cursors: HashMap<NodeId, Option<NodeId>> = HashMap::new();
    let mut pending_script: Option<(usize, NodeId, Option<usize>)> = None;

    let finalize_script = |rt: &mut JsRuntime,
                           pending: (usize, NodeId, Option<usize>),
                           baseline: u64|
     -> Option<MergeOutcome> {
        let (_temp_idx, live_script, ordinal) = pending;
        let span = script_span_for(&script_ends, ordinal);
        let mut pushed = false;
        if let Some(span) = span
            && let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.splice_stack.push(span);
            pushed = true;
        }
        activate_new_script(rt, doc_nid, live_script);
        if pushed
            && let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.splice_stack.pop();
        }
        stream_changed(rt, doc_nid, generation, baseline)
    };

    let mut idx = old_written.len();
    while idx < temp_nodes.len() {
        if let Some(pending) = pending_script
            && !temp_is_descendant(&temp_nodes, idx, pending.0)
        {
            pending_script = None;
            if let Some(outcome) = finalize_script(rt, pending, baseline_reentry) {
                return outcome;
            }
        }
        let tn = &temp_nodes[idx];
        let container = match tn.parent {
            None => doc_nid,
            Some(parent_idx) => {
                let parent_live = *new_written
                    .get(parent_idx)
                    .expect("pre-order parent is already mapped");
                rt.doc
                    .template_contents(parent_live)
                    .unwrap_or(parent_live)
            }
        };
        let live_id = copy_temp_shallow(rt, &temp, tn.id, doc_nid);
        insert_new_node(
            rt,
            doc_nid,
            container,
            live_id,
            &written_set,
            &mut cursors,
        );
        written_set.insert(live_id);
        new_written.push(live_id);
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.written.push(live_id);
        }
        if !tn.inside_template {
            if tn.kind == TempKind::Element && is_script_element_in(&temp, tn.id) {
                pending_script = Some((idx, live_id, tn.script_ordinal));
            } else if tn.kind == TempKind::Element {
                activate_new_element(rt, doc_nid, live_id);
                if let Some(outcome) = stream_changed(rt, doc_nid, generation, baseline_reentry) {
                    return outcome;
                }
            }
        }
        idx += 1;
    }
    if let Some(pending) = pending_script
        && let Some(outcome) = finalize_script(rt, pending, baseline_reentry)
    {
        return outcome;
    }
    let _ = p;
    MergeOutcome::Done
}

fn record_merge_done(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    p: usize,
    outcome: MergeOutcome,
) -> MergeOutcome {
    if outcome == MergeOutcome::Done
        && let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
        && stream.generation == generation
    {
        stream.consumed = p;
    }
    outcome
}

fn attempt_merge(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    prefix: &str,
    p: usize,
) -> MergeOutcome {
    {
        let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid) else {
            return MergeOutcome::Gone;
        };
        if stream.generation != generation {
            return MergeOutcome::Gone;
        }
        stream.merging = true;
    }
    let outcome = attempt_merge_inner(rt, doc_nid, generation, prefix, p);
    if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
        && stream.generation == generation
    {
        stream.merging = false;
    }
    record_merge_done(rt, doc_nid, generation, p, outcome)
}

/// Runs a merge pass for a nested synchronous `document.write()` while the
/// outer pass keeps `merging` set. The caller already advanced `reentry`.
fn attempt_merge_nested(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    prefix: &str,
    p: usize,
) -> MergeOutcome {
    let outcome = attempt_merge_inner(rt, doc_nid, generation, prefix, p);
    record_merge_done(rt, doc_nid, generation, p, outcome)
}

fn pump_stream(rt: &mut JsRuntime, doc_nid: NodeId, final_close: bool) {
    loop {
        let Some((generation, html, consumed, broken, merging, written_empty)) =
            rt.open_doc_buffers.get(&doc_nid).map(|stream| {
                (
                    stream.generation,
                    stream.html.clone(),
                    stream.consumed,
                    stream.broken,
                    stream.merging,
                    stream.written.is_empty(),
                )
            })
        else {
            return;
        };
        if merging || broken {
            return;
        }
        let p = if final_close {
            html.len()
        } else {
            safe_prefix_len(&html)
        };
        // `document.open(); document.close()` still materializes the parser's
        // empty html/head/body skeleton on close.
        let empty_unparsed = final_close && p == 0 && written_empty;
        if !empty_unparsed && (p == 0 || p <= consumed) {
            return;
        }
        let prefix = html[..p].to_owned();
        if !final_close && written_empty && !prefix_has_meaningful_content(&prefix) {
            // Keep the parser in its initial state for comment/whitespace-only
            // prefixes: no html/head/body skeleton is materialized yet.
            return;
        }
        match attempt_merge(rt, doc_nid, generation, &prefix, p) {
            MergeOutcome::Done | MergeOutcome::Restart => continue,
            MergeOutcome::Broken => {
                if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
                    && stream.generation == generation
                {
                    stream.broken = true;
                }
                return;
            }
            MergeOutcome::Gone => return,
        }
    }
}

// ============================================================================
// Public entry points (called from web_apis document methods)
// ============================================================================

/// Starts a new write stream on `doc_nid`, emulating `document.open()`.
/// Returns `false` when called while a stream merge is executing a script:
/// Chrome 159 treats `document.open()` from a parser-blocking script as a
/// no-op while that parser is active.
pub(crate) fn open_document(rt: &mut JsRuntime, doc_nid: NodeId) -> bool {
    if rt
        .open_doc_buffers
        .get(&doc_nid)
        .is_some_and(|stream| stream.merging)
    {
        return false;
    }
    let realm = rt.realms.active_realm_for_doc(doc_nid);
    crate::events::clear_reopened_document_listeners(rt, doc_nid, realm);
    for child in rt.doc.children(doc_nid) {
        crate::realms::detach_subtree(rt, child);
    }
    let generation = next_generation(rt);
    if doc_nid == rt.doc.root() {
        rt.doc
            .set_compat_override(doc_nid, Some(CompatMode::Standards));
        rt.doc.set_write_stream_open(doc_nid, false);
        if let Some(doc_obj) = rt.realms.doc_obj_for_root(doc_nid) {
            rt.set_prop_raw(doc_obj, "readyState", crate::JsVal::str("loading"));
        }
        rt.open_doc_buffers
            .insert(doc_nid, WriteStream::new(generation));
        rt.design_mode_docs.remove(&doc_nid);
        rt.doc.clear_children(doc_nid);
        return true;
    }
    if let Some(realm) = realm {
        rt.realms.mark_lifecycle_open(realm);
        if let Some(doc_obj) = rt.realms.doc_obj_for_root(doc_nid) {
            rt.doc
                .set_compat_override(doc_nid, Some(CompatMode::Standards));
            rt.set_prop_raw(doc_obj, "readyState", crate::JsVal::str("loading"));
        }
    }
    rt.open_doc_buffers
        .insert(doc_nid, WriteStream::new(generation));
    rt.design_mode_docs.remove(&doc_nid);
    rt.doc.clear_children(doc_nid);
    if let Some(realm) = realm {
        crate::realms::update_child_csp_and_base_url(rt, realm);
    }
    true
}

fn append_to_stream(rt: &mut JsRuntime, doc_nid: NodeId, html: &str) {
    let (merging, nested_generation) = {
        let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid) else {
            return;
        };
        if html.is_empty() {
            return;
        }
        if stream.merging {
            if let Some(pos) = stream.splice_stack.last().copied() {
                let pos = pos.min(stream.html.len());
                if stream.html.is_char_boundary(pos) {
                    stream.html.insert_str(pos, html);
                    let added = html.len();
                    for entry in &mut stream.splice_stack {
                        if *entry >= pos {
                            *entry += added;
                        }
                    }
                    stream.reentry = stream.reentry.wrapping_add(1);
                    (true, Some(stream.generation))
                } else {
                    stream.html.push_str(html);
                    stream.reentry = stream.reentry.wrapping_add(1);
                    (true, None)
                }
            } else {
                stream.html.push_str(html);
                stream.reentry = stream.reentry.wrapping_add(1);
                (true, None)
            }
        } else {
            stream.html.push_str(html);
            (false, None)
        }
    };
    if let Some(generation) = nested_generation {
        pump_nested(rt, doc_nid, generation);
    } else if !merging {
        pump_stream(rt, doc_nid, false);
    }
}

/// Parses and merges the complete part of a nested synchronous write up to the
/// active script's insertion boundary. The outer merge pass resumes from the
/// updated `consumed` offset after the script returns.
fn pump_nested(rt: &mut JsRuntime, doc_nid: NodeId, generation: u64) {
    loop {
        let Some((html, consumed, limit)) = rt.open_doc_buffers.get(&doc_nid).and_then(|stream| {
            if stream.generation != generation || !stream.merging || stream.broken {
                return None;
            }
            let limit = *stream.splice_stack.last()?;
            Some((stream.html.clone(), stream.consumed, limit))
        }) else {
            return;
        };
        let limit = limit.min(html.len());
        let q = safe_prefix_len(&html[..limit]);
        if q == 0 || q <= consumed {
            return;
        }
        let prefix = html[..q].to_owned();
        match attempt_merge_nested(rt, doc_nid, generation, &prefix, q) {
            MergeOutcome::Done | MergeOutcome::Restart => continue,
            MergeOutcome::Broken => {
                if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
                    && stream.generation == generation
                {
                    stream.broken = true;
                }
                return;
            }
            MergeOutcome::Gone => return,
        }
    }
}

/// Entry point for `document.write()` / `document.writeln()`.
pub(crate) fn write_markup(rt: &mut JsRuntime, doc_nid: NodeId, html: &str) {
    if rt.open_doc_buffers.contains_key(&doc_nid) {
        append_to_stream(rt, doc_nid, html);
        rt.dom_mutated = true;
        return;
    }
    let root = rt.doc.root();
    let in_script = rt
        .current_script
        .is_some_and(|sid| rt.doc.nodes.get(sid.0).is_some_and(|node| node.owner_doc == doc_nid));
    if doc_nid == root {
        let loading = doc_ready_state(rt, doc_nid) == "loading";
        if in_script && loading {
            crate::web_apis::insert_main_write(rt, html);
            return;
        }
        let _ = open_document(rt, doc_nid);
        append_to_stream(rt, doc_nid, html);
        rt.dom_mutated = true;
        return;
    }
    let loaded = rt
        .realms
        .active_realm_for_doc(doc_nid)
        .and_then(|realm| rt.realms.meta(realm))
        .is_some_and(|meta| meta.load_completed);
    if in_script && !loaded
        && let Some(sid) = rt.current_script
    {
        crate::web_apis::insert_child_write(rt, doc_nid, sid, html);
        return;
    }
    let _ = open_document(rt, doc_nid);
    append_to_stream(rt, doc_nid, html);
    rt.dom_mutated = true;
}

fn find_body(doc: &Document, doc_nid: NodeId) -> Option<NodeId> {
    let html = doc
        .children(doc_nid)
        .into_iter()
        .find(|&id| doc.as_element(id).is_some())?;
    doc.children(html)
        .into_iter()
        .find(|&id| doc.as_element(id).is_some_and(|el| el.tag_name == "body"))
}

fn insert_fallback_fragment(rt: &mut JsRuntime, doc_nid: NodeId, remainder: &str) {
    if remainder.is_empty() {
        return;
    }
    let frag = ferrum_html::parse_fragment(remainder, Namespace::Html);
    let target = find_body(&rt.doc, doc_nid).unwrap_or(doc_nid);
    let mut inserted = Vec::new();
    for child in frag.children(frag.root()) {
        let imp = rt.doc.import_subtree(&frag, child);
        rt.doc.set_subtree_owner_doc(imp, doc_nid);
        rt.doc.append_child(target, imp);
        inserted.push(imp);
    }
    if doc_nid == rt.doc.root() {
        crate::web_apis::activate_written_root_nodes(rt, inserted);
    } else {
        activate_fallback_roots(rt, doc_nid, inserted);
    }
}

fn activate_fallback_roots(rt: &mut JsRuntime, doc_nid: NodeId, roots: Vec<NodeId>) {
    let realm = rt.realms.active_realm_for_doc(doc_nid);
    for root in roots {
        let mut nodes = Vec::new();
        nodes.push(root);
        nodes.extend(rt.doc.descendant_ids(root));
        for &nid in &nodes {
            if !is_script_element_in(&rt.doc, nid) {
                if rt.doc.as_element(nid).is_some() {
                    if let Some(realm) = realm {
                        rt.with_realm(realm, |rt| {
                            crate::components::upgrade_tree(rt, nid);
                        });
                    }
                    crate::web_apis::process_connected_nodes(rt, nid);
                }
            }
        }
        for nid in nodes {
            if is_script_element_in(&rt.doc, nid) {
                activate_new_script(rt, doc_nid, nid);
            }
        }
    }
}

/// Entry point for `document.close()`.
pub(crate) fn close_document(rt: &mut JsRuntime, doc_nid: NodeId) {
    rt.doc.set_write_stream_open(doc_nid, false);
    let Some(initial_generation) = rt
        .open_doc_buffers
        .get(&doc_nid)
        .map(|stream| stream.generation)
    else {
        return;
    };
    pump_stream(rt, doc_nid, true);
    if rt
        .open_doc_buffers
        .get(&doc_nid)
        .is_some_and(|stream| stream.generation != initial_generation)
    {
        // A script called document.open() while close parsed the final tail;
        // leave the freshly opened stream alone.
        return;
    }
    let Some(stream) = rt.open_doc_buffers.remove(&doc_nid) else {
        return;
    };
    if stream.broken {
        let cut = stream.consumed.min(stream.html.len());
        let remainder = stream.html[cut..].to_owned();
        insert_fallback_fragment(rt, doc_nid, &remainder);
    }
    if rt.open_doc_buffers.contains_key(&doc_nid) {
        // Fallback scripts may have called document.open() and started a new stream.
        return;
    }
    let final_html = stream.html;
    rt.doc.set_compat_override(doc_nid, None);
    rt.doc.materialize_declarative(doc_nid);
    if doc_nid == rt.doc.root() {
        dispatch_root_close_events(rt, doc_nid);
        rt.doc.mark_dirty();
    } else {
        if let Some(realm) = rt.realms.active_realm_for_doc(doc_nid) {
            crate::realms::update_child_csp_and_base_url(rt, realm);
            crate::realms::connect_subdoc_iframes(rt, doc_nid, realm);
            let _ = crate::realms::finish_child_document_lifecycle(rt, realm);
        }
        if let Some(iframe_nid) = rt
            .iframe_docs
            .iter()
            .find_map(|(&fid, &did)| (did == doc_nid).then_some(fid))
        {
            if !rt.realms.owns_frame(iframe_nid) {
                rt.frames.write_seq = rt.frames.write_seq.wrapping_add(1).max(1);
                let seq = rt.frames.write_seq;
                rt.frames.written_docs.insert(iframe_nid, (seq, final_html));
            }
            rt.doc.mark_dirty();
        }
    }
    rt.dom_mutated = true;
}

fn dispatch_root_close_events(rt: &mut JsRuntime, doc_nid: NodeId) {
    let set_state = |rt: &mut JsRuntime, state: &str| {
        if let Some(doc_obj) = rt.realms.doc_obj_for_root(doc_nid) {
            rt.set_prop_raw(doc_obj, "readyState", crate::JsVal::str(state));
        }
    };
    let reopened = |rt: &JsRuntime| rt.open_doc_buffers.contains_key(&doc_nid);
    set_state(rt, "interactive");
    let _ = dispatch_dom_event(
        rt,
        Some(doc_nid),
        DomEventInit {
            event_type: String::from("readystatechange"),
            ..Default::default()
        },
    );
    if reopened(rt) {
        return;
    }
    let _ = dispatch_dom_event(
        rt,
        Some(doc_nid),
        DomEventInit {
            event_type: String::from("DOMContentLoaded"),
            bubbles: true,
            ..Default::default()
        },
    );
    if reopened(rt) {
        return;
    }
    set_state(rt, "complete");
    let _ = dispatch_dom_event(
        rt,
        Some(doc_nid),
        DomEventInit {
            event_type: String::from("readystatechange"),
            ..Default::default()
        },
    );
    if reopened(rt) {
        return;
    }
    // Chrome 159 fires window `load` synchronously from `document.close()`.
    let _ = dispatch_dom_event(
        rt,
        None,
        DomEventInit {
            event_type: String::from("load"),
            bubbles: false,
            ..Default::default()
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    fn runtime(html: &str) -> JsRuntime {
        JsRuntime::new(
            parse_html(html),
            Url::parse("https://example.test/page.html").unwrap(),
            HttpClient::new(),
        )
    }

    #[test]
    fn written_doctype_matches_the_complete_document_even_at_eof() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        for (first, last, expected) in [
            ("<!doc", "type html>", "CSS1Compat|html||"),
            ("<!doctype html", "", "BackCompat|html||"),
            ("<!doctype html PUB", "LIC>", "BackCompat|html||"),
            ("<!doctype html PUBLIC 'x' ", "'y'>", "CSS1Compat|html|x|y"),
            ("<!doctype html PUBLIC 'x' ", "SYSTEM 'y'>", "BackCompat|html|x|"),
            ("<!doctype html SYSTEM '", "abc", "BackCompat|html||abc"),
            ("<!---->", "<!doctypehtml>", "CSS1Compat|html||"),
            ("<p>x", "<!doctype html>", "BackCompat|none"),
            ("<!doctype foo>", "<!doctype html>", "BackCompat|foo||"),
        ] {
            open_document(&mut rt, root);
            write_markup(&mut rt, root, first);
            write_markup(&mut rt, root, last);
            close_document(&mut rt, root);
            let result = rt.eval_script(
                "(() => {const d=document.doctype; return document.compatMode+'|'+(d?[d.name,d.publicId,d.systemId].join('|'):'none')})()",
            ).unwrap();
            assert_eq!(rt.val_to_string(&result), expected, "{first:?} + {last:?}");
        }
    }

    #[test]
    fn safe_prefix_cuts_incomplete_constructs() {
        assert_eq!(safe_prefix_len("<div"), 0);
        assert_eq!(safe_prefix_len("<div class=\"a"), 0);
        assert_eq!(safe_prefix_len("<div>"), 5);
        assert_eq!(safe_prefix_len("a <!-- x"), 2);
        assert_eq!(safe_prefix_len("a <!-- x -->"), 12);
        assert_eq!(safe_prefix_len("a &amp"), 2);
        assert_eq!(safe_prefix_len("a &amp;"), 7);
        assert_eq!(safe_prefix_len("a & b"), 5);
        assert_eq!(safe_prefix_len("<script>x"), 0);
        assert_eq!(safe_prefix_len("<style>x"), 0);
        assert_eq!(safe_prefix_len("<textarea>x"), 0);
        assert_eq!(safe_prefix_len("<script>x</script>"), 18);
        assert_eq!(safe_prefix_len("x</div"), 1);
        assert_eq!(safe_prefix_len("a < b"), 5);

        let (_, ends) = scan_html("x<script>a</script>y<script>b</script>");
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0], "x<script>a</script>".len());
        assert_eq!(ends[1], "x<script>a</script>y<script>b</script>".len());
    }

    #[test]
    fn merge_updates_split_text_and_inserts_split_tag() {
        let mut rt = runtime("");
        let root = rt.doc.root();

        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<div");
        assert!(rt.doc.get_element_by_id("x").is_none());
        write_markup(&mut rt, root, " id=\"x\">hi</div>");
        let div = rt.doc.get_element_by_id("x").expect("split tag merged");
        assert_eq!(rt.doc.text_content(div), "hi");

        open_document(&mut rt, root);
        write_markup(&mut rt, root, "a");
        write_markup(&mut rt, root, "b");
        let body = rt.doc.body().expect("body exists");
        let children = rt.doc.children(body);
        assert_eq!(children.len(), 1, "adjacent writes share one text node");
        assert!(matches!(
            &rt.doc.nodes[children[0].0].kind,
            NodeKind::Text(text) if text.as_str() == "ab"
        ));

        open_document(&mut rt, root);
        write_markup(&mut rt, root, "a");
        write_markup(&mut rt, root, "<p id=\"p\">b</p>");
        let body = rt.doc.body().expect("body exists");
        let children = rt.doc.children(body);
        assert_eq!(children.len(), 2);
        assert!(matches!(
            &rt.doc.nodes[children[0].0].kind,
            NodeKind::Text(text) if text.as_str() == "a"
        ));
        assert_eq!(
            rt.doc.as_element(children[1]).and_then(|el| el.get_attr("id")),
            Some("p")
        );
    }

    #[test]
    fn split_raw_text_keeps_its_node_and_waits_for_a_complete_end_tag() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<script id=s>window.count=1</sc");
        let script = rt.doc.get_element_by_id("s").expect("script is visible");
        assert_eq!(rt.doc.text_content(script), "window.count=1");
        write_markup(&mut rt, root, "ript x = '>");
        let before = rt.eval_script("String(window.count)").unwrap();
        assert_eq!(rt.val_to_string(&before), "undefined");
        write_markup(&mut rt, root, "'><p id=done>ok");
        assert_eq!(rt.doc.get_element_by_id("s"), Some(script));
        let after = rt.eval_script("String(window.count)").unwrap();
        assert_eq!(rt.val_to_string(&after), "1");
        assert!(rt.doc.get_element_by_id("done").is_some());
        close_document(&mut rt, root);

        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<textarea id=t>a &am");
        let area = rt.doc.get_element_by_id("t").expect("textarea is visible");
        assert_eq!(rt.doc.text_content(area), "a ");
        write_markup(&mut rt, root, "p; b</text");
        assert_eq!(rt.doc.text_content(area), "a ");
        write_markup(&mut rt, root, "area>");
        assert_eq!(rt.doc.get_element_by_id("t"), Some(area));
        assert_eq!(rt.doc.text_content(area), "a & b");
        close_document(&mut rt, root);
    }

    #[test]
    fn closing_a_stream_at_eof_keeps_the_script_inert() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        for (tail, text) in [
            ("", "window.cut=1"),
            ("</script", "window.cut=1</script"),
            ("</script ", "window.cut=1"),
        ] {
            open_document(&mut rt, root);
            write_markup(&mut rt, root, &format!("<script id=s>window.cut=1{tail}"));
            let id = rt.doc.get_element_by_id("s").expect("script is visible");
            assert_eq!(rt.doc.text_content(id), "window.cut=1");
            close_document(&mut rt, root);
            assert_eq!(rt.doc.get_element_by_id("s"), Some(id));
            assert_eq!(rt.doc.text_content(id), text);
            let result = rt.eval_script("String(window.cut)").unwrap();
            assert_eq!(rt.val_to_string(&result), "undefined");
        }
    }

    #[test]
    fn split_script_runs_once_when_closed() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            "<script>window.__splitCount = (window.__splitCount || 0) + 1;",
        );
        let before = rt.eval_script("String(window.__splitCount)").unwrap();
        assert_eq!(rt.val_to_string(&before), "undefined");
        write_markup(&mut rt, root, "</script>");
        let after = rt.eval_script("String(window.__splitCount)").unwrap();
        assert_eq!(rt.val_to_string(&after), "1");
        close_document(&mut rt, root);
        let closed = rt.eval_script("String(window.__splitCount)").unwrap();
        assert_eq!(rt.val_to_string(&closed), "1");
    }

    #[test]
    fn nested_write_from_stream_script_keeps_parser_position() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            r#"<div id="before">B</div><script>window.__log = []; document.write("<b id='n'>n</b>"); window.__log.push("s");</script><div id="after">A</div>"#,
        );
        let body = rt.doc.body().expect("body exists");
        let order: Vec<String> = rt
            .doc
            .children(body)
            .into_iter()
            .filter_map(|id| {
                let el = rt.doc.as_element(id)?;
                Some(
                    el.get_attr("id")
                        .map(str::to_owned)
                        .unwrap_or_else(|| el.tag_name.clone()),
                )
            })
            .collect();
        assert_eq!(order.join(","), "before,script,n,after");
        let log = rt.eval_script("window.__log.join(',')").unwrap();
        assert_eq!(rt.val_to_string(&log), "s");
    }

    #[test]
    fn nested_write_activates_contained_script_before_returning() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            r#"<script>document.write('<span id="w">w</span><script>window.__inner = (window.__inner || 0) + 1;<\/script>'); window.__afterInner = window.__inner;</script>"#,
        );
        let after = rt.eval_script("window.__afterInner + '|' + window.__inner").unwrap();
        assert_eq!(rt.val_to_string(&after), "1|1");
        assert!(rt.doc.get_element_by_id("w").is_some());
        close_document(&mut rt, root);
        let count = rt.eval_script("document.querySelectorAll('#w').length").unwrap();
        assert_eq!(rt.val_to_string(&count), "1");
    }

    #[test]
    fn nested_incomplete_tail_waits_for_the_next_nested_write() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            r#"<script>document.write('<div id=part'); window.__first = document.getElementById('part') !== null; document.write('>x</div>'); window.__second = document.getElementById('part') ? document.getElementById('part').textContent : 'missing';</script>"#,
        );
        let after = rt
            .eval_script("String(window.__first) + '|' + window.__second")
            .unwrap();
        // Chrome 159 (write_nested_probe.py, "unquoted"): an unquoted attribute
        // value ends on the `>` of the next nested write.
        assert_eq!(rt.val_to_string(&after), "false|x");
        assert_eq!(
            rt.doc
                .get_element_by_id("part")
                .map(|id| rt.doc.text_content(id)),
            Some(String::from("x"))
        );
        close_document(&mut rt, root);
        let count = rt
            .eval_script("document.querySelectorAll('#part').length")
            .unwrap();
        assert_eq!(rt.val_to_string(&count), "1");
    }

    #[test]
    fn nested_write_does_not_close_a_quoted_attribute() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            r#"<script>var o = []; document.write('<div id="part'); o.push(!!document.getElementById('part')); document.write('>x</div>'); var e = document.getElementById('part'); o.push(e ? e.textContent : 'missing'); document.write('"'); var f = document.getElementById('part'); o.push(f ? f.textContent : 'missing'); window.__o = o;</script>"#,
        );
        let after = rt.eval_script("window.__o.join('|')").unwrap();
        // Chrome 159 (write_nested_probe.py, "quoted"): `>` and the closing
        // quote stay inside the attribute value; the tag never closes and the
        // unterminated tag is dropped at the end of the stream.
        assert_eq!(rt.val_to_string(&after), "false|missing|missing");
        assert!(rt.doc.get_element_by_id("part").is_none());
        close_document(&mut rt, root);
        let body = rt.eval_script("document.body.innerHTML").unwrap();
        assert_eq!(rt.val_to_string(&body), "");
    }

    #[test]
    fn broken_prefix_falls_back_to_body_fragment_on_close() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<p id=\"a\">A</p>");
        let a = rt.doc.get_element_by_id("a").expect("first write merged");
        rt.doc.detach(a);
        write_markup(&mut rt, root, "<p id=\"b\">B</p>");
        close_document(&mut rt, root);
        assert!(rt.doc.get_element_by_id("b").is_some());
    }

    #[test]
    fn open_then_close_materializes_empty_skeleton() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        close_document(&mut rt, root);
        assert!(rt.doc.document_element().is_some());
        assert!(rt.doc.body().is_some());
    }
}
