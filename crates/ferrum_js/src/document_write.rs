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
    /// The last text node of `written` that can still grow: its pre-order
    /// index and the byte length of its text already inserted.
    pub(crate) text_inserted: Option<(usize, usize)>,
    /// Root html/head/body attributes already supplied by parsed start tags.
    /// Script removals of these names are not undone by later merges.
    pub(crate) root_attrs_seen: Vec<(NodeId, String)>,
    /// A queued external classic script the parser is paused on: its live node
    /// and the byte offset where `document.write()` from it must splice.
    pub(crate) paused_script: Option<(NodeId, usize)>,
    /// `document.close()` was called while a merge or queued script was active.
    pub(crate) close_requested: bool,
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
            text_inserted: None,
            root_attrs_seen: Vec::new(),
            paused_script: None,
            close_requested: false,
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
            | "noscript"
    )
}

fn skip_tag(input: &str, name_start: usize) -> Option<(usize, String)> {
    let name_len = input[name_start..]
        .bytes()
        .position(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))?;
    let end = name_start + name_len;
    let len = ferrum_html::tokenizer::tag_tail_len(&input[end..])?;
    Some((end + len, input[name_start..end].to_ascii_lowercase()))
}

/// Returns the prefix visible after a write and offsets of completed scripts.
/// `consumed` is the part of this stream already reflected in the live DOM.
fn scan_html(input: &str, consumed: usize) -> (usize, Vec<usize>) {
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
                    let Some((end, _)) = skip_tag(input, i + 2) else {
                        return (i, script_ends);
                    };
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
                let Some((tag_end, name)) = skip_tag(input, i + 1) else {
                    return (i, script_ends);
                };
                if is_raw_text_tag(&name) {
                    let (visible, close) = ferrum_html::tokenizer::raw_text_boundary(
                        &input[tag_end..], &name, false,
                    );
                    let Some(len) = close else {
                        // Expose the element and initial text now. Further
                        // character tokens stay buffered until its end tag.
                        let end = if consumed > i { consumed } else { tag_end + visible };
                        return (end, script_ends);
                    };
                    let end = tag_end + len;
                    if name == "script" {
                        script_ends.push(end);
                    }
                    safe = end;
                    i = end;
                    continue;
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

fn normalize_temp_document(doc: &mut Document, final_close: bool) {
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
    if !final_close && !doc.parsed_html_opened {
        // Only the initial-state tokens arrived so far (doctype, comments,
        // instructions, whitespace): the parser synthesized `html` at EOF but
        // Chrome leaves it unexposed until real content opens it, so a later
        // comment before `html` or the first element must still match the
        // prefix (Chrome 159).
        doc.detach(html);
        return;
    }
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
        // A whole-document parse synthesizes a body at EOF. While the parser
        // has not opened a body yet (head-only writes), keep it out of the
        // temporary tree so later head writes match the same prefix.
        if !final_close && !doc.parsed_body_opened && doc.nodes[body.0].first_child.is_none() {
            doc.detach(body);
        }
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

fn activate_root_blocking_script(rt: &mut JsRuntime, nid: NodeId) -> bool {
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
            return false;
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
            return false;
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
            return false;
        }
        if rt.written_scripts.len() < 128 {
            let req = rt.element_request(nid, url, ferrum_net::ResourceKind::Script, true);
            rt.written_scripts
                .push_back(crate::vm::PendingWrittenScript::External {
                    node: nid,
                    request: req,
                });
            return true;
        }
        false
    } else if !rt.written_scripts.is_empty() {
        let code = rt.doc.child_text_content(nid);
        if code.is_empty() {
            rt.created_scripts.insert(nid);
            return false;
        }
        rt.record_script_prepared(nid);
        let nonce = rt.doc.get_attribute(nid, "nonce");
        let Ok(code) = crate::trusted::prepare(rt, nid, code) else {
            return false;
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
            return false;
        }
        if rt.written_scripts.len() < 128 {
            rt.written_scripts
                .push_back(crate::vm::PendingWrittenScript::Inline { node: nid, code });
        }
        false
    } else {
        crate::web_apis::run_inline_written_script(rt, 0, nid);
        false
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
) -> bool {
    if rt.doc.as_element(nid).is_some_and(|el| el.raw_text_unterminated) {
        return false;
    }
    if crate::web_apis::is_blocking_written_classic_script(rt, nid) {
        if doc_nid == rt.doc.root() {
            return activate_root_blocking_script(rt, nid);
        }
        activate_child_blocking_script(rt, doc_nid, nid);
        false
    } else {
        rt.created_scripts.insert(nid);
        crate::web_apis::prepare_created_script(rt, nid);
        false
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
    /// The parser stopped at a queued external script and waits for the host
    /// to execute it (Chrome 159 blocks the parser on classic scripts).
    Paused,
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

/// The nodes an earlier pass inserted must still map onto the start of the
/// freshly parsed prefix: same kinds and tag names. The open elements of
/// Chrome's parser are the nodes themselves, so whatever a script did to them
/// is left alone: a removed or moved element still takes the children the
/// stream writes into it, and changed text stays as the script left it.
fn written_prefix_matches(
    rt: &JsRuntime,
    temp: &Document,
    temp_nodes: &[TempNode],
    old_written: &[NodeId],
) -> bool {
    if old_written.len() > temp_nodes.len() {
        return false;
    }
    for (i, &live_id) in old_written.iter().enumerate() {
        let Some(live_node) = rt.doc.nodes.get(live_id.0) else {
            return false;
        };
        let Some(temp_node) = temp.nodes.get(temp_nodes[i].id.0) else {
            return false;
        };
        match (&live_node.kind, &temp_node.kind) {
            (NodeKind::Element(live_el), NodeKind::Element(temp_el)) => {
                if live_el.tag_name != temp_el.tag_name || live_el.namespace != temp_el.namespace {
                    return false;
                }
            }
            (NodeKind::Text(_), NodeKind::Text(_)) => {}
            (NodeKind::Comment(_), NodeKind::Comment(_)) => {}
            (NodeKind::Doctype(_), NodeKind::Doctype(_)) => {}
            _ => return false,
        }
    }
    true
}

/// The live element that takes the children of the temp node `tn`: the
/// document, or the live node of its temp parent (the contents of a template).
fn live_container(
    rt: &JsRuntime,
    doc_nid: NodeId,
    new_written: &[NodeId],
    tn: &TempNode,
) -> NodeId {
    match tn.parent {
        None => doc_nid,
        Some(parent_idx) => {
            let parent_live = new_written[parent_idx];
            rt.doc.template_contents(parent_live).unwrap_or(parent_live)
        }
    }
}

fn text_of(doc: &Document, id: NodeId) -> Option<&str> {
    match &doc.nodes.get(id.0)?.kind {
        NodeKind::Text(text) => Some(text),
        _ => None,
    }
}

/// Adds the characters the stream wrote since the previous pass to the end of
/// `container`, like Chrome 159: appended to the last child when that is a
/// text node, whichever node the script left there, and otherwise a new
/// text node. Returns the node that now carries the stream's text.
fn append_stream_text(rt: &mut JsRuntime, doc_nid: NodeId, container: NodeId, delta: &str) -> NodeId {
    let last = rt.doc.children(container).last().copied();
    if let Some(last) = last.filter(|&id| text_of(&rt.doc, id).is_some()) {
        let mut data = text_of(&rt.doc, last).unwrap_or("").to_owned();
        data.push_str(delta);
        rt.doc.set_character_data(last, data);
        return last;
    }
    let id = rt.doc.create_text(delta);
    rt.doc.nodes[id.0].owner_doc = doc_nid;
    rt.doc.append_child(container, id);
    id
}

/// Adds the characters the stream wrote since the previous pass to the text
/// node it is still writing into (see `append_stream_text`). The mapping of
/// that temp node follows the node that now carries the text.
fn append_pending_text(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    temp: &Document,
    temp_nodes: &[TempNode],
    new_written: &mut Vec<NodeId>,
    text_inserted: &mut Option<(usize, usize)>,
) -> bool {
    let Some((index, inserted)) = *text_inserted else {
        return true;
    };
    if index + 1 != new_written.len() {
        *text_inserted = None;
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.text_inserted = None;
        }
        return true;
    }
    let Some(temp_text) = text_of(temp, temp_nodes[index].id) else {
        return false;
    };
    if !temp_text.is_char_boundary(inserted) {
        return false;
    }
    if temp_text.len() > inserted {
        let container = live_container(rt, doc_nid, new_written, &temp_nodes[index]);
        let id = append_stream_text(rt, doc_nid, container, &temp_text[inserted..]);
        new_written[index] = id;
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.written[index] = id;
        }
    }
    *text_inserted = Some((index, temp_text.len()));
    if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
        && stream.generation == generation
    {
        stream.text_inserted = *text_inserted;
    }
    true
}

// Chrome 159 appends every node of a `document.write()` stream at the end of
// the current element, after whatever a script has put there.
fn insert_new_node(rt: &mut JsRuntime, container: NodeId, new_id: NodeId) {
    rt.doc.append_child(container, new_id);
}

// At the streaming boundary the element can only be followed by its text.
fn pending_raw_index(doc: &Document, written: &[NodeId]) -> Option<usize> {
    (written.len().saturating_sub(2)..written.len()).rev().find(|&index| {
        doc.as_element(written[index]).is_some_and(|el| el.raw_text_unterminated)
    })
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

fn merge_root_attributes(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    temp: &Document,
    temp_nodes: &[TempNode],
    old_written: &[NodeId],
) {
    let mut updates = Vec::new();
    let mut newly_seen = Vec::new();
    {
        let Some(stream) = rt.open_doc_buffers.get(&doc_nid) else {
            return;
        };
        if stream.generation != generation {
            return;
        }
        for (index, &live_id) in old_written.iter().enumerate() {
            let Some(tn) = temp_nodes.get(index) else {
                break;
            };
            let Some(temp_el) = temp.as_element(tn.id) else {
                continue;
            };
            let Some(live_el) = rt.doc.as_element(live_id) else {
                continue;
            };
            if live_el.namespace != Namespace::Html
                || !matches!(live_el.tag_name.as_str(), "html" | "head" | "body")
            {
                continue;
            }
            for (key, value) in &temp_el.attributes {
                if stream
                    .root_attrs_seen
                    .iter()
                    .any(|(id, seen)| *id == live_id && seen == key)
                {
                    continue;
                }
                newly_seen.push((live_id, key.clone()));
                if live_el.get_attr(key).is_none() {
                    updates.push((live_id, key.clone(), value.clone()));
                }
            }
        }
    }
    for (id, key, value) in updates {
        rt.doc.set_attribute(id, &key, &value);
    }
    if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
        && stream.generation == generation
    {
        stream.root_attrs_seen.extend(newly_seen);
    }
}

fn attempt_merge_inner(
    rt: &mut JsRuntime,
    doc_nid: NodeId,
    generation: u64,
    prefix: &str,
    final_close: bool,
) -> MergeOutcome {
    let (old_written, text_inserted) = match rt.open_doc_buffers.get(&doc_nid) {
        Some(stream) if stream.generation == generation => {
            (stream.written.clone(), stream.text_inserted)
        }
        _ => return MergeOutcome::Gone,
    };
    let baseline_reentry = rt
        .open_doc_buffers
        .get(&doc_nid)
        .filter(|stream| stream.generation == generation)
        .map_or(0, |stream| stream.reentry);

    let mut temp = ferrum_html::parser::parse_inert_html(prefix);
    normalize_temp_document(&mut temp, final_close);
    update_stream_compat(rt, doc_nid, generation, &temp);

    let temp_nodes = flatten_temp_nodes(&temp);
    let mut new_written = old_written.clone();
    let mut text_inserted = text_inserted;
    if !written_prefix_matches(rt, &temp, &temp_nodes, &old_written)
        || !append_pending_text(
            rt,
            doc_nid,
            generation,
            &temp,
            &temp_nodes,
            &mut new_written,
            &mut text_inserted,
        )
    {
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.broken = true;
        }
        return MergeOutcome::Broken;
    }

    merge_root_attributes(rt, doc_nid, generation, &temp, &temp_nodes, &old_written);
    let (_, script_ends) = scan_html(prefix, 0);
    let mut pending_script: Option<(usize, NodeId, Option<usize>)> = None;
    // The start tag may have been exposed by an earlier write. Reuse its
    // node and wait for any newly appended text before running the script.
    if let Some(index) = pending_raw_index(&rt.doc, &old_written) {
        let tn = &temp_nodes[index];
        let live_id = old_written[index];
        if let (Some(parsed), Some(live)) = (temp.as_element(tn.id), rt.doc.as_element_mut(live_id)) {
            live.raw_text_unterminated = parsed.raw_text_unterminated;
            if live.tag_name == "textarea" && !live.dirty_value {
                live.input_value.clone_from(&parsed.input_value);
            }
            if !live.raw_text_unterminated && !tn.inside_template && tn.script_ordinal.is_some() {
                pending_script = Some((index, live_id, tn.script_ordinal));
            }
        }
    }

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
        let queued_external = activate_new_script(rt, doc_nid, live_script);
        if pushed
            && let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.splice_stack.pop();
        }
        if queued_external
            && let Some(span) = span
            && let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.paused_script = Some((live_script, span));
            stream.consumed = span;
            return Some(MergeOutcome::Paused);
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
        let container = live_container(rt, doc_nid, &new_written, tn);
        let live_id = copy_temp_shallow(rt, &temp, tn.id, doc_nid);
        insert_new_node(rt, container, live_id);
        // Only the last text node of the stream can still grow.
        text_inserted = text_of(&temp, tn.id).map(|text| (idx, text.len()));
        new_written.push(live_id);
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.written.push(live_id);
            stream.text_inserted = text_inserted;
            if tn.kind == TempKind::Element
                && let Some(el) = temp.as_element(tn.id)
                && el.namespace == Namespace::Html
                && matches!(el.tag_name.as_str(), "html" | "head" | "body")
            {
                for (key, _) in &el.attributes {
                    if !stream
                        .root_attrs_seen
                        .iter()
                        .any(|(id, seen)| *id == live_id && seen == key)
                    {
                        stream.root_attrs_seen.push((live_id, key.clone()));
                    }
                }
            }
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
    final_close: bool,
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
    let outcome = attempt_merge_inner(rt, doc_nid, generation, prefix, final_close);
    if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
        && stream.generation == generation
    {
        stream.merging = false;
    }
    record_merge_done(rt, doc_nid, generation, prefix.len(), outcome)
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
    let outcome = attempt_merge_inner(rt, doc_nid, generation, prefix, false);
    record_merge_done(rt, doc_nid, generation, p, outcome)
}

fn pump_stream(rt: &mut JsRuntime, doc_nid: NodeId, final_close: bool) {
    loop {
        let Some((generation, html, consumed, broken, merging, written_empty, close_requested, paused)) =
            rt.open_doc_buffers.get(&doc_nid).map(|stream| {
                (
                    stream.generation,
                    stream.html.clone(),
                    stream.consumed,
                    stream.broken,
                    stream.merging,
                    stream.written.is_empty(),
                    stream.close_requested,
                    stream.paused_script.is_some(),
                )
            })
        else {
            return;
        };
        let final_close = final_close || close_requested;
        if merging || paused {
            return;
        }
        if broken {
            if final_close {
                finish_closed_stream(rt, doc_nid, generation);
            }
            return;
        }
        let p = if final_close {
            html.len()
        } else {
            scan_html(&html, consumed).0
        };
        // EOF can complete the implicit body even without additional bytes.
        if !final_close && p <= consumed {
            return;
        }
        let prefix = &html[..p];
        if !final_close && written_empty && !prefix_has_meaningful_content(prefix) {
            // Keep the parser in its initial state for comment/whitespace-only
            // prefixes: no html/head/body skeleton is materialized yet.
            return;
        }
        match attempt_merge(rt, doc_nid, generation, prefix, final_close) {
            MergeOutcome::Done if final_close => {
                finish_closed_stream(rt, doc_nid, generation);
                return;
            }
            MergeOutcome::Done | MergeOutcome::Restart => continue,
            MergeOutcome::Broken => {
                if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid)
                    && stream.generation == generation
                {
                    stream.broken = true;
                }
                if final_close {
                    finish_closed_stream(rt, doc_nid, generation);
                }
                return;
            }
            MergeOutcome::Paused | MergeOutcome::Gone => return,
        }
    }
}

// ============================================================================
// Public entry points (called from web_apis document methods)
// ============================================================================

/// Cancels parser scripts of `doc_nid`: queued `document.write()` scripts
/// are dropped and every script in the old document tree is marked unable
/// to execute, so an abandoned parser or write stream cannot modify the
/// replacement document (Chrome 159).
fn invalidate_document_scripts(rt: &mut JsRuntime, doc_nid: NodeId) {
    let mut scripts: std::collections::HashSet<NodeId> = rt
        .doc
        .descendant_ids(doc_nid)
        .filter(|&nid| {
            rt.doc.as_element(nid).is_some_and(|el| {
                el.tag_name == "script"
                    && matches!(
                        el.namespace_uri.as_deref(),
                        Some("http://www.w3.org/1999/xhtml" | "http://www.w3.org/2000/svg")
                    )
            })
        })
        .collect();
    if let Some(paused) = rt
        .open_doc_buffers
        .get(&doc_nid)
        .and_then(|stream| stream.paused_script.map(|(nid, _)| nid))
    {
        scripts.insert(paused);
    }
    if scripts.is_empty() {
        return;
    }
    rt.invalidated_scripts.extend(scripts.iter().copied());
    rt.pending_scripts.retain(|script| !scripts.contains(&script.node));
    rt.written_scripts.retain(|script| {
        let node = match script {
            crate::vm::PendingWrittenScript::External { node, .. }
            | crate::vm::PendingWrittenScript::Inline { node, .. } => *node,
        };
        !scripts.contains(&node)
    });
}

/// Starts a new write stream on `doc_nid`, emulating `document.open()`.
/// Returns `false` when called while the document's parser-blocking script
/// is executing or a stream merge is active: Chrome 159 treats
/// `document.open()` from a parser-blocking script as a no-op while that
/// parser is active.
pub(crate) fn open_document(rt: &mut JsRuntime, doc_nid: NodeId) -> bool {
    if rt.active_parser_docs.contains(&doc_nid)
        || rt
            .open_doc_buffers
            .get(&doc_nid)
            .is_some_and(|stream| stream.merging)
    {
        return false;
    }
    invalidate_document_scripts(rt, doc_nid);
    let realm = rt.realms.active_realm_for_doc(doc_nid);
    crate::events::clear_reopened_document_listeners(rt, doc_nid, realm);
    for child in rt.doc.children(doc_nid) {
        crate::realms::detach_subtree(rt, child);
    }
    let generation = next_generation(rt);
    rt.doc_open_generations.insert(doc_nid, generation);
    if doc_nid == rt.doc.root() {
        rt.doc
            .set_compat_override(doc_nid, Some(CompatMode::Standards));
        rt.doc.set_write_stream_open(doc_nid, false);
        if let Some(doc_obj) = rt.realms.doc_obj_for_root(doc_nid) {
            rt.set_prop_raw(doc_obj, "readyState", crate::JsVal::str("loading"));
        }
        rt.open_doc_buffers
            .insert(doc_nid, WriteStream::new(generation));
        rt.pending_root_close = None;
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
        let q = scan_html(&html[..limit], consumed).0;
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
            MergeOutcome::Gone | MergeOutcome::Paused => return,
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
                let _ = activate_new_script(rt, doc_nid, nid);
            }
        }
    }
}

/// Entry point for `document.close()`.
pub(crate) fn close_document(rt: &mut JsRuntime, doc_nid: NodeId) {
    rt.doc.set_write_stream_open(doc_nid, false);
    if rt
        .open_doc_buffers
        .get(&doc_nid)
        .is_some_and(|stream| stream.merging || stream.paused_script.is_some())
    {
        // A script of this stream is running right now or the parser is
        // paused on a queued external script: finish closing when it returns.
        if let Some(stream) = rt.open_doc_buffers.get_mut(&doc_nid) {
            stream.close_requested = true;
        }
        return;
    }
    pump_stream(rt, doc_nid, true);
}

fn finish_closed_stream(rt: &mut JsRuntime, doc_nid: NodeId, initial_generation: u64) {
    if rt
        .open_doc_buffers
        .get(&doc_nid)
        .is_none_or(|stream| stream.generation != initial_generation)
    {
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
        if rt.written_scripts.is_empty() {
            dispatch_root_close_events(rt, doc_nid);
        } else {
            rt.pending_root_close = Some(doc_nid);
        }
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

impl JsRuntime {
    /// Restores the paused stream insertion point while a queued written
    /// external classic script executes. Returns a token for finishing it.
    pub fn begin_written_script_write(&mut self, script_nid: NodeId) -> Option<(NodeId, u64, NodeId)> {
        for (&doc_nid, stream) in self.open_doc_buffers.iter_mut() {
            if let Some((paused_nid, span)) = stream.paused_script
                && paused_nid == script_nid
            {
                stream.merging = true;
                stream.splice_stack.push(span);
                return Some((doc_nid, stream.generation, script_nid));
            }
        }
        None
    }

    /// Resumes a stream paused on the queued external script after it ran.
    pub fn finish_written_script_write(&mut self, token: Option<(NodeId, u64, NodeId)>) {
        let Some((doc_nid, generation, script_nid)) = token else {
            return;
        };
        let mut close_now = false;
        if let Some(stream) = self.open_doc_buffers.get_mut(&doc_nid)
            && stream.generation == generation
        {
            stream.splice_stack.pop();
            stream.merging = false;
            if stream
                .paused_script
                .is_some_and(|(paused, _)| paused == script_nid)
            {
                stream.paused_script = None;
            }
            close_now = stream.close_requested;
        }
        if self
            .open_doc_buffers
            .get(&doc_nid)
            .is_some_and(|stream| stream.generation == generation)
        {
            pump_stream(self, doc_nid, close_now);
        }
    }

    /// Delivers the deferred root `document.close()` lifecycle after the
    /// written script queue has drained. Returns true when events fired.
    pub fn finish_pending_root_close(&mut self) -> bool {
        let Some(doc_nid) = self.pending_root_close.take() else {
            return false;
        };
        dispatch_root_close_events(self, doc_nid);
        true
    }
}

fn dispatch_root_close_events(rt: &mut JsRuntime, doc_nid: NodeId) {
    let set_state = |rt: &mut JsRuntime, state: &str| {
        if let Some(doc_obj) = rt.realms.doc_obj_for_root(doc_nid) {
            rt.set_prop_raw(doc_obj, "readyState", crate::JsVal::str(state));
        }
    };
    let open_generation = rt.doc_open_generations.get(&doc_nid).copied().unwrap_or(0);
    let reopened = |rt: &JsRuntime| {
        rt.open_doc_buffers.contains_key(&doc_nid)
            || rt.doc_open_generations.get(&doc_nid).copied().unwrap_or(0) != open_generation
    };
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
    fn reopened_root_writes_are_visible_before_close_like_chrome_159() {
        // Chrome 159 (codex182c_159.py, «sync-write»): a reopened document is
        // empty after `open()` and takes its written nodes synchronously, so
        // scripts find and change them between the writes and `close()`.
        let mut rt = runtime("<!doctype html><html><head></head><body>start</body></html>");
        let result = rt
            .eval_script(
                r#"
                (() => {
                  const out = [];
                  const run = (name, fn) => { try { out.push(name + ': ' + fn()); } catch (e) { out.push(name + ': THROWS ' + e.name); } };
                  run('A', () => { document.open(); document.write('<div id=target></div>'); const e = document.getElementById('target'); const found = !!e; if (e) e.textContent = 'ready'; document.close(); return [found, document.body.innerHTML, document.readyState].join('|'); });
                  run('B', () => { document.open(); document.write('<div id=u>1</div>'); const e = document.getElementById('u'); const r = [!!e, e && e.textContent, document.readyState, document.documentElement.outerHTML]; document.close(); return r.join('|'); });
                  run('C', () => { document.open(); document.write('<div id=t><span>x'); const t = document.getElementById('t'); const r = [!!t, t && t.innerHTML, document.body.innerHTML]; document.write('</span>y'); r.push(t && t.innerHTML, document.body.innerHTML); document.close(); r.push(document.body.innerHTML); return r.join('|'); });
                  run('D', () => { window.__x = 0; document.open(); document.write('<script>window.__x=1<\/script>'); const r = [window.__x]; document.close(); r.push(window.__x); return r.join('|'); });
                  run('E', () => { document.open(); const r = [String(document.body), document.documentElement ? document.documentElement.outerHTML : 'NODOC', document.readyState, document.compatMode, document.doctype ? document.doctype.name : 'NODOCTYPE']; document.write(''); r.push(String(document.body), document.documentElement ? document.documentElement.outerHTML : 'NODOC'); document.write('<p id=a>1'); r.push(String(document.body), document.body.innerHTML, !!document.getElementById('a'), document.head.innerHTML); document.write('<p id=b>2'); r.push(document.body.innerHTML, !!document.getElementById('b')); document.close(); r.push(document.body.innerHTML, document.readyState); return r.join('|'); });
                  run('F', () => { document.write('<div id=w>1</div>'); const r = [!!document.getElementById('w'), document.readyState, document.body.innerHTML]; document.close(); r.push(document.body.innerHTML, document.readyState); return r.join('|'); });
                  run('G', () => { document.open(); document.write('<table><tr><td id=c>x'); const c = document.getElementById('c'); const r = [!!c, c && c.textContent, document.body.innerHTML]; document.close(); r.push(document.body.innerHTML); return r.join('|'); });
                  run('J', () => { document.open(); document.write('<html><head><title>t</title></head><body><p id=a>1'); const r = [!!document.getElementById('a'), document.title, document.head.innerHTML]; document.close(); r.push(document.documentElement.outerHTML); return r.join('|'); });
                  run('K', () => { document.open(); document.write('<!--c--><p id=a>1'); const r = [!!document.getElementById('a'), document.documentElement.outerHTML]; document.close(); r.push(document.documentElement.outerHTML); return r.join('|'); });
                  run('L', () => { document.open(); document.write('<p id=a>1'); document.open(); const r = [!!document.getElementById('a'), document.documentElement ? document.documentElement.outerHTML : 'NODOC']; document.write('<p id=b>2'); r.push(!!document.getElementById('a'), !!document.getElementById('b'), document.getElementById('b').isSameNode(document.body.lastElementChild)); document.close(); r.push(document.body.innerHTML); return r.join('|'); });
                  run('M', () => { document.open(); document.write('<p id=a>1'); const a = document.getElementById('a'); document.write('<div id=b>2</div>'); const b = document.getElementById('b'); const r = [!!a, !!b, a.isSameNode(document.getElementById('a')), document.body.innerHTML]; document.close(); r.push(a.isSameNode(document.getElementById('a')), b.isSameNode(document.getElementById('b')), document.body.innerHTML); return r.join('|'); });
                  run('N', () => { document.open(); document.write('<p id=a>1'); const r = [document.getElementById('a').textContent]; document.getElementById('a').textContent = 'changed'; document.write('<div id=b>2</div>'); r.push(document.body.innerHTML); document.close(); r.push(document.body.innerHTML); return r.join('|'); });
                  return out.join('\n');
                })()
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&result),
            [
                "A: true|<div id=\"target\">ready</div>|complete",
                "B: true|1|loading|<html><head></head><body><div id=\"u\">1</div></body></html>",
                "C: true|<span>x</span>|<div id=\"t\"><span>x</span></div>|<span>x</span>y|<div id=\"t\"><span>x</span>y</div>|<div id=\"t\"><span>x</span>y</div>",
                "D: 1|1",
                "E: null|NODOC|loading|CSS1Compat|NODOCTYPE|null|NODOC|[object HTMLBodyElement]|<p id=\"a\">1</p>|true||<p id=\"a\">1</p><p id=\"b\">2</p>|true|<p id=\"a\">1</p><p id=\"b\">2</p>|complete",
                "F: true|loading|<div id=\"w\">1</div>|<div id=\"w\">1</div>|complete",
                "G: true|x|<table><tbody><tr><td id=\"c\">x</td></tr></tbody></table>|<table><tbody><tr><td id=\"c\">x</td></tr></tbody></table>",
                "J: true|t|<title>t</title>|<html><head><title>t</title></head><body><p id=\"a\">1</p></body></html>",
                "K: true|<html><head></head><body><p id=\"a\">1</p></body></html>|<html><head></head><body><p id=\"a\">1</p></body></html>",
                "L: false|NODOC|false|true|true|<p id=\"b\">2</p>",
                "M: true|true|true|<p id=\"a\">1</p><div id=\"b\">2</div>|true|true|<p id=\"a\">1</p><div id=\"b\">2</div>",
                "N: 1|<p id=\"a\">changed</p><div id=\"b\">2</div>|<p id=\"a\">changed</p><div id=\"b\">2</div>",
            ]
            .join("\n")
        );
    }

    // CODEX182D-TESTS-START
    #[test]
    fn stream_continues_after_script_changes_written_nodes_like_chrome_159() {
        // Chrome 159 (codex182d_159.py, codex182e_159.py): the parser keeps its
        // open elements whatever a script does between the writes to the nodes
        // the stream inserted. New nodes go to the end of the current element,
        // after what the script put there, even when a script moved or removed
        // that element; new characters go to the last child when it is a text
        // node and otherwise make a new text node; text a script changed stays
        // as it left it.
        let mut rt = runtime("<!doctype html><html><head></head><body>start</body></html>");
        let result = rt
            .eval_script(
                r#"
(() => {
  const out = [];
  const run = (name, fn) => { try { out.push(name + ': ' + fn()); } catch (e) { out.push(name + ': THROWS ' + e.name); } };
  const bi = () => document.body ? document.body.innerHTML : 'NOBODY';
  run('P1', () => { document.open(); document.write('<p id=a>1'); document.getElementById('a').firstChild.data = 'changed'; const r = [bi()]; document.write('<div id=b>2</div>'); r.push(bi()); document.close(); r.push(bi()); return r.join('|'); });
  run('P2', () => { document.open(); document.write('<p id=a>1'); document.getElementById('a').firstChild.data = 'changed'; const r = [bi()]; document.write(' more'); r.push(bi(), document.getElementById('a').textContent); document.close(); r.push(bi()); return r.join('|'); });
  run('P3', () => { document.open(); document.write('<p id=a>1'); document.getElementById('a').textContent = 'changed'; const r = [bi()]; document.write(' more'); r.push(bi(), document.getElementById('a').textContent); document.close(); r.push(bi()); return r.join('|'); });
  run('P4', () => { document.open(); document.write('<p id=a>1<p id=b>2'); document.getElementById('a').remove(); const r = [bi()]; document.write('<div id=c>3</div>'); r.push(bi(), document.getElementById('c').isSameNode(document.body.lastElementChild)); document.close(); r.push(bi()); return r.join('|'); });
  run('P5', () => { document.open(); document.write('<div id=a>'); const a = document.getElementById('a'); a.remove(); document.write('<span id=s>x</span></div>'); const r = [bi(), a.innerHTML, !!document.getElementById('s')]; document.close(); r.push(bi(), a.innerHTML); return r.join('|'); });
  run('P6', () => { document.open(); document.write('<div id=a>'); const a = document.getElementById('a'); const c = document.createElement('section'); document.body.appendChild(c); c.appendChild(a); document.write('<span id=s>x</span>'); const r = [bi(), c.innerHTML]; document.close(); r.push(bi(), c.innerHTML); return r.join('|'); });
  run('P7', () => { document.open(); document.write('<p id=a>1'); document.body.innerHTML = '<p id=z>9</p>'; const r = [bi()]; document.write('<div id=b>2</div>'); r.push(bi()); document.close(); r.push(bi()); return r.join('|'); });
  run('P8', () => { document.open(); document.write('<div id=a>'); document.getElementById('a').appendChild(document.createElement('i')); document.write('<b>x</b>'); const r = [bi()]; document.close(); r.push(bi()); return r.join('|'); });
  run('P9', () => { document.open(); document.write('<ul id=l><li id=a>1'); document.getElementById('a').textContent = 'changed'; document.write('<li id=b>2'); const r = [bi()]; document.close(); r.push(bi()); return r.join('|'); });
  run('P10', () => { document.open(); document.write('<div id=a><span id=s>1</span>'); const s = document.getElementById('s'); s.remove(); document.write('tail'); const r = [bi(), document.getElementById('a').innerHTML]; document.close(); r.push(bi()); return r.join('|'); });
  run('P11', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.insertBefore(document.createTextNode('pre'), a.firstChild); document.write('t2'); const r = [bi(), a.innerHTML]; document.close(); r.push(bi(), a.innerHTML); return r.join('|'); });
  run('P12', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.appendChild(document.createTextNode('post')); document.write('t2'); const r = [bi(), a.innerHTML]; document.close(); r.push(bi(), a.innerHTML); return r.join('|'); });
  run('P13', () => { document.open(); document.write('<p id=a>1</p>'); const a = document.getElementById('a'); a.setAttribute('title', 'x'); document.write('<p id=b>2'); const r = [bi(), a.title, a.isSameNode(document.getElementById('a'))]; document.close(); r.push(bi()); return r.join('|'); });
  run('P14', () => { document.open(); document.write('<p id=a>1'); document.getElementById('a').remove(); document.write('<p id=b>2'); const r = [bi()]; document.close(); r.push(bi()); return r.join('|'); });
  run('P15', () => { document.open(); document.write('<b id=a>1'); document.getElementById('a').textContent = ''; document.write('2</b><p id=p>x'); const r = [bi()]; document.close(); r.push(bi()); return r.join('|'); });
  run('P16', () => { document.open(); document.write('<p id=a>1'); const a = document.getElementById('a'); document.write('<p id=b>2'); a.textContent = 'changed'; document.write('<p id=c>3'); const r = [bi()]; document.close(); r.push(bi()); return r.join('|'); });
  run('P17', () => { document.open(); document.write('<table id=t><tr><td id=a>1'); document.getElementById('a').textContent = 'changed'; document.write('<td id=b>2'); const r = [bi()]; document.close(); r.push(bi()); return r.join('|'); });
  run('P18', () => { document.open(); document.write('<script>window.__q=1<\/script><p id=a>1'); document.getElementById('a').textContent = 'changed'; document.write('<script>window.__q=2<\/script>'); const r = [bi(), window.__q]; document.close(); r.push(bi(), window.__q); return r.join('|'); });
  run('P19', () => { document.open(); document.write('<style id=a>p{}'); const a = document.getElementById('a'); a.remove(); document.write('i{}'); const r = [document.head.innerHTML, a.textContent, bi()]; document.close(); r.push(document.head.innerHTML, a.textContent, bi()); return r.join('|'); });
  run('P20', () => { document.open(); document.write('<p id=a>1'); const a = document.getElementById('a'); const t = a.firstChild; t.remove(); document.write('2'); const r = [bi(), a.innerHTML, t.data]; document.close(); r.push(bi()); return r.join('|'); });
  return out.join('\n');
})()
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&result),
            [
                "P1: <p id=\"a\">changed</p>|<p id=\"a\">changed</p><div id=\"b\">2</div>|<p id=\"a\">changed</p><div id=\"b\">2</div>",
                "P2: <p id=\"a\">changed</p>|<p id=\"a\">changed more</p>|changed more|<p id=\"a\">changed more</p>",
                "P3: <p id=\"a\">changed</p>|<p id=\"a\">changed more</p>|changed more|<p id=\"a\">changed more</p>",
                "P4: <p id=\"b\">2</p>|<p id=\"b\">2</p><div id=\"c\">3</div>|true|<p id=\"b\">2</p><div id=\"c\">3</div>",
                "P5: |<span id=\"s\">x</span>|false||<span id=\"s\">x</span>",
                "P6: <section><div id=\"a\"><span id=\"s\">x</span></div></section>|<div id=\"a\"><span id=\"s\">x</span></div>|<section><div id=\"a\"><span id=\"s\">x</span></div></section>|<div id=\"a\"><span id=\"s\">x</span></div>",
                "P7: <p id=\"z\">9</p>|<p id=\"z\">9</p><div id=\"b\">2</div>|<p id=\"z\">9</p><div id=\"b\">2</div>",
                "P8: <div id=\"a\"><i></i><b>x</b></div>|<div id=\"a\"><i></i><b>x</b></div>",
                "P9: <ul id=\"l\"><li id=\"a\">changed</li><li id=\"b\">2</li></ul>|<ul id=\"l\"><li id=\"a\">changed</li><li id=\"b\">2</li></ul>",
                "P10: <div id=\"a\">tail</div>|tail|<div id=\"a\">tail</div>",
                "P11: <div id=\"a\">pret1t2</div>|pret1t2|<div id=\"a\">pret1t2</div>|pret1t2",
                "P12: <div id=\"a\">t1postt2</div>|t1postt2|<div id=\"a\">t1postt2</div>|t1postt2",
                "P13: <p id=\"a\" title=\"x\">1</p><p id=\"b\">2</p>|x|true|<p id=\"a\" title=\"x\">1</p><p id=\"b\">2</p>",
                "P14: <p id=\"b\">2</p>|<p id=\"b\">2</p>",
                "P15: <b id=\"a\">2</b><p id=\"p\">x</p>|<b id=\"a\">2</b><p id=\"p\">x</p>",
                "P16: <p id=\"a\">changed</p><p id=\"b\">2</p><p id=\"c\">3</p>|<p id=\"a\">changed</p><p id=\"b\">2</p><p id=\"c\">3</p>",
                "P17: <table id=\"t\"><tbody><tr><td id=\"a\">changed</td><td id=\"b\">2</td></tr></tbody></table>|<table id=\"t\"><tbody><tr><td id=\"a\">changed</td><td id=\"b\">2</td></tr></tbody></table>",
                "P18: <p id=\"a\">changed<script>window.__q=2</script></p>|2|<p id=\"a\">changed<script>window.__q=2</script></p>|2",
                "P19: |p{}|NOBODY||p{}i{}|",
                "P20: <p id=\"a\">2</p>|2|1|<p id=\"a\">2</p>",
            ]
            .join("\n")
        );
        let mut rt = runtime("<!doctype html><html><head></head><body>start</body></html>");
        let result = rt
            .eval_script(
                r#"
(() => {
  const out = [];
  const run = (name, fn) => { try { out.push(name + ': ' + fn()); } catch (e) { out.push(name + ': THROWS ' + e.name); } };
  const kids = (el) => [...el.childNodes].map(n => n.nodeType === 3 ? '#' + n.data : n.nodeType === 8 ? '//' : '<' + n.nodeName.toLowerCase() + '>').join(' ');
  run('Q1', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.insertBefore(document.createTextNode('pre'), a.firstChild); document.write('t2'); const r = [kids(a)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q2', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.appendChild(document.createTextNode('post')); document.write('t2'); const r = [kids(a)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q3', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); document.write('t2'); const r = [kids(a)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q4', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.firstChild.data = 'changed'; document.write('t2'); const r = [kids(a), a.firstChild.data]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q5', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.textContent = 'changed'; const t = a.firstChild; document.write('t2'); const r = [kids(a), t.data, t.isSameNode(a.firstChild)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q6', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); const t = a.firstChild; t.remove(); a.appendChild(document.createElement('b')); document.write('t2'); const r = [kids(a), t.data]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q7', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); a.firstChild.remove(); document.write('t2'); const r = [kids(a)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q8', () => { document.open(); document.write('<div id=a>t1<!--c-->'); const a = document.getElementById('a'); document.write('t2'); const r = [kids(a)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q9', () => { document.open(); document.write('<div id=a><b id=b>t1</b>'); const a = document.getElementById('a'); document.write('t2'); const r = [kids(a)]; document.close(); r.push(kids(a)); return r.join('|'); });
  run('Q10', () => { document.open(); document.write('<div id=a>t1'); const a = document.getElementById('a'); const t = a.firstChild; document.write('t2'); const r = [kids(a), t.data]; document.close(); r.push(kids(a)); return r.join('|'); });
  return out.join('\n');
})()
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&result),
            [
                "Q1: #pre #t1t2|#pre #t1t2",
                "Q2: #t1 #postt2|#t1 #postt2",
                "Q3: #t1t2|#t1t2",
                "Q4: #changedt2|changedt2|#changedt2",
                "Q5: #changedt2|changedt2|true|#changedt2",
                "Q6: <b> #t2|t1|<b> #t2",
                "Q7: #t2|#t2",
                "Q8: #t1 // #t2|#t1 // #t2",
                "Q9: <b> #t2|<b> #t2",
                "Q10: #t1t2|t1t2|#t1t2",
            ]
            .join("\n")
        );
    }
    // CODEX182D-TESTS-END

    #[test]
    fn safe_prefix_cuts_incomplete_constructs() {
        let safe_prefix_len = |input: &str| scan_html(input, 0).0;
        assert_eq!(safe_prefix_len("<div"), 0);
        assert_eq!(safe_prefix_len("<div class=\"a"), 0);
        assert_eq!(safe_prefix_len("<div>"), 5);
        assert_eq!(safe_prefix_len("a <!-- x"), 2);
        assert_eq!(safe_prefix_len("a <!-- x -->"), 12);
        assert_eq!(safe_prefix_len("a &amp"), 2);
        assert_eq!(safe_prefix_len("a &amp;"), 7);
        assert_eq!(safe_prefix_len("a & b"), 5);
        for text in ["<script>x", "<style>x", "<textarea>x"] {
            assert_eq!(safe_prefix_len(text), text.len());
        }
        assert_eq!(safe_prefix_len("<script>x</sc"), "<script>x".len());
        assert_eq!(safe_prefix_len("<textarea>x&am"), "<textarea>x".len());
        assert_eq!(safe_prefix_len("x</div a = '>'"), 1);
        assert_eq!(safe_prefix_len("<script>x</script>"), 18);
        assert_eq!(safe_prefix_len("x</div"), 1);
        assert_eq!(safe_prefix_len("a < b"), 5);

        let (_, ends) = scan_html("x<script>a</script>y<script>b</script>", 0);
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
    fn initially_empty_script_runs_once_after_the_last_chunk() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<script id=s>");
        let id = rt.doc.get_element_by_id("s").expect("script is visible");
        write_markup(&mut rt, root, "window.n=(window.n||0)+1");
        write_markup(&mut rt, root, "</sCr");
        assert_eq!(rt.doc.text_content(id), "");
        let before = rt.eval_script("String(window.n)").unwrap();
        assert_eq!(rt.val_to_string(&before), "undefined");
        write_markup(&mut rt, root, "ipt>");
        assert_eq!(rt.doc.text_content(id), "window.n=(window.n||0)+1");
        write_markup(&mut rt, root, "<p>tail");
        close_document(&mut rt, root);
        assert_eq!(rt.doc.get_element_by_id("s"), Some(id));
        let result = rt.eval_script("String(window.n)").unwrap();
        assert_eq!(rt.val_to_string(&result), "1");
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
    fn reopened_head_writes_keep_eof_synthesized_body_out_of_prefix_like_chrome_159() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<title>one</title>");
        let v = rt.eval_script("(document.body === null) + '|' + document.documentElement.outerHTML").unwrap();
        assert_eq!(rt.val_to_string(&v), "true|<html><head><title>one</title></head></html>");
        write_markup(&mut rt, root, "<meta id=m>");
        let v = rt.eval_script("!!document.getElementById('m') + '|' + document.getElementById('m').parentNode.nodeName + '|' + document.documentElement.outerHTML").unwrap();
        assert_eq!(rt.val_to_string(&v), "true|HEAD|<html><head><title>one</title><meta id=\"m\"></head></html>");
        close_document(&mut rt, root);
        let v = rt.eval_script("document.readyState + '|' + document.documentElement.outerHTML").unwrap();
        assert_eq!(rt.val_to_string(&v), "complete|<html><head><title>one</title><meta id=\"m\"></head><body></body></html>");
    }

    #[test]
    fn doctype_only_write_keeps_before_html_stream_like_chrome_159() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<!doctype html>");
        let v = rt
            .eval_script(
                "[document.documentElement === null, document.head === null, document.body === null, document.readyState].join('|')",
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&v), "true|true|true|loading");
        write_markup(&mut rt, root, "<!--x--><p id=p>x</p>");
        let v = rt
            .eval_script(
                "[!!document.getElementById('p'), document.body === null, document.readyState].join('|')",
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&v), "true|false|loading");
        close_document(&mut rt, root);
        let v = rt
            .eval_script(
                "[document.body.innerHTML, document.documentElement.outerHTML, document.readyState, document.firstChild.nodeType, document.documentElement.previousSibling.nodeType].join('|')",
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&v),
            "<p id=\"p\">x</p>|<html><head></head><body><p id=\"p\">x</p></body></html>|complete|10|8"
        );
    }

    #[test]
    fn reopened_root_attributes_merge_without_overwriting_script_mutations_like_chrome_159() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<!doctype html>");
        write_markup(&mut rt, root, "<body class=theme><p>hello</p>");
        let v = rt.eval_script("document.body.className + '|' + document.documentElement.outerHTML").unwrap();
        assert_eq!(rt.val_to_string(&v), "theme|<html><head></head><body class=\"theme\"><p>hello</p></body></html>");
        let mut rt2 = runtime("");
        let root = rt2.doc.root();
        open_document(&mut rt2, root);
        write_markup(&mut rt2, root, "<!doctype html><html lang=ru>");
        write_markup(&mut rt2, root, "<head data-h=1></head>");
        write_markup(&mut rt2, root, "<body class=theme style='color: red' id=b>x");
        let v = rt2.eval_script("[document.documentElement.lang, document.head.getAttribute('data-h'), document.body.className, document.body.id, document.body.style.color].join('|')").unwrap();
        assert_eq!(rt2.val_to_string(&v), "ru|1|theme|b|red");
        open_document(&mut rt2, root);
        write_markup(&mut rt2, root, "<!doctype html><body class=initial>");
        let _ = rt2.eval_script("document.body.className = 'changed'; document.body.setAttribute('data-x', 'keep');");
        write_markup(&mut rt2, root, "<body class=second id=b data-x=over data-y=added>");
        let v = rt2.eval_script("[document.body.className, document.body.id, document.body.getAttribute('data-x'), document.body.getAttribute('data-y')].join('|')").unwrap();
        assert_eq!(rt2.val_to_string(&v), "changed|b|keep|added");
        open_document(&mut rt2, root);
        write_markup(&mut rt2, root, "<!doctype html><html lang=ru>");
        let _ = rt2.eval_script("document.documentElement.lang = 'de';");
        write_markup(&mut rt2, root, "<html lang=fr dir=rtl><body class=a>");
        let v = rt2.eval_script("[document.documentElement.lang, document.documentElement.dir, document.body.className].join('|')").unwrap();
        assert_eq!(rt2.val_to_string(&v), "de|rtl|a");
        close_document(&mut rt2, root);
    }

    #[test]
    fn reopened_root_attribute_removals_stay_removed_like_chrome_159() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(&mut rt, root, "<body class=theme><p>one</p>");
        let v = rt.eval_script("document.body.className").unwrap();
        assert_eq!(rt.val_to_string(&v), "theme");
        let _ = rt.eval_script("document.body.removeAttribute('class')");
        close_document(&mut rt, root);
        let v = rt.eval_script("document.body.className").unwrap();
        assert_eq!(rt.val_to_string(&v), "");

        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            "<!doctype html><html lang=ru><head data-h=1></head><body class=theme>",
        );
        let _ = rt.eval_script(
            "document.documentElement.removeAttribute('lang'); document.head.removeAttribute('data-h'); document.body.removeAttribute('class')",
        );
        close_document(&mut rt, root);
        let v = rt
            .eval_script(
                "[document.documentElement.lang, document.head.getAttribute('data-h'), document.body.className].join(',')",
            )
            .unwrap();
        assert_eq!(rt.val_to_string(&v), ",,");
    }

    #[test]
    fn stream_scanner_treats_noscript_as_raw_text_like_chrome_159() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            r#"<noscript><script>ignored</script></noscript><script>window.a=1; document.write("<p id=w>w</p>")</script><p id=tail>t</p>"#,
        );
        close_document(&mut rt, root);
        let v = rt
            .eval_script(
                "[document.body.innerHTML, window.a, [...document.body.querySelectorAll('*')].map(e=>e.id||e.tagName.toLowerCase()).join(','), document.querySelector('noscript').children.length, document.querySelectorAll('head script').length, document.readyState].join('|')",
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&v),
            "<p id=\"w\">w</p><p id=\"tail\">t</p>|1|w,tail|0|1|complete"
        );
    }

    #[test]
    fn close_called_by_stream_script_finishes_remaining_markup_like_chrome_159() {
        let mut rt = runtime("");
        let root = rt.doc.root();
        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            "<script>document.close()</script><p id=tail>tail</p>",
        );
        let v = rt
            .eval_script(
                "JSON.stringify({body:document.body.innerHTML, rs:document.readyState, tail:!!document.getElementById('tail')})",
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&v),
            r#"{"body":"<p id=\"tail\">tail</p>","rs":"complete","tail":true}"#
        );

        open_document(&mut rt, root);
        write_markup(
            &mut rt,
            root,
            r#"<script>window.log=[]; document.addEventListener("DOMContentLoaded",()=>log.push("dcl:"+document.readyState)); document.close(); log.push("after-close:"+document.readyState);</script><p id=tail>tail</p>"#,
        );
        let v = rt
            .eval_script("JSON.stringify({body:document.body.innerHTML, log:window.log, rs:document.readyState})")
            .unwrap();
        assert_eq!(
            rt.val_to_string(&v),
            r#"{"body":"<p id=\"tail\">tail</p>","log":["after-close:loading","dcl:interactive"],"rs":"complete"}"#
        );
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
