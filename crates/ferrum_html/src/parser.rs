//! Error-tolerant HTML5 Tree Builder supporting implicit `<html>`/`<head>`/`<body>`,
//! optional auto-closing tags, void elements, `<svg>` foreign content, and fragment parsing.

use crate::dom::{is_void_element, Document, ElementData, Namespace, NodeId, NodeKind};
use crate::foreign::{
    active_template_table_scope, auto_close_html, element_integration, html_start_tag_namespace,
    integration_point, is_leaf_element, is_special_element, start_tag_rule, table_context,
    template_table_end, template_table_start, ImpliedTable, IntegrationPoint, StartTagRule,
    TableContext, TemplateEndPlan, TemplateMode, TemplateStartPlan, FORMATTING_TAGS, MAX_DOM_DEPTH,
    TABLE_PARTS,
};
use crate::tokenizer::{tokenize_with_context, tokenize_with_script_offsets, HtmlToken};

const HEAD_ONLY_TAGS: &[&str] = &["base", "link", "meta", "title"];

/// Context element for HTML fragment parsing. The namespace alone cannot tell
/// an integration point apart from a plain foreign element, so the tag and
/// attributes travel with it.
#[derive(Clone, Copy)]
pub struct FragmentContext<'a> {
    pub namespace: Namespace,
    pub tag_name: &'a str,
    pub attrs: &'a [(String, String)],
}

impl<'a> FragmentContext<'a> {
    pub fn new(namespace: Namespace) -> Self {
        Self {
            namespace,
            tag_name: "",
            attrs: &[],
        }
    }

    pub fn element(el: &'a ElementData) -> Self {
        Self {
            namespace: el.namespace,
            tag_name: el.local_name(),
            attrs: &el.attributes,
        }
    }
}

pub fn parse_html(source: &str) -> Document {
    let mut doc=parse_inert_html(source);
    doc.materialize_declarative(doc.root());
    doc
}

pub fn parse_inert_html(source: &str) -> Document {
    let mut doc = Document::new();
    let root = doc.root();
    build_inert_html(&mut doc, root, source, true);
    doc
}

/// DOMParser creates a separate inert document in the calling arena. The
/// main tree is never used as a temporary parent, and moving any returned
/// node into it still goes through ordinary adoption and connection steps.
/// Its scripting is off: a `noscript` there keeps its markup (Chrome 159).
pub fn parse_inert_subdocument(doc: &mut Document, source: &str) -> NodeId {
    let root = doc.alloc_node(NodeKind::Document);
    build_inert_html(doc, root, source, false);
    doc.set_scripting_off(root);
    root
}

fn build_inert_html(doc: &mut Document, root: NodeId, source: &str, scripting: bool) {
    // Input stream preprocessing: CRLF and lone CR become LF before
    // tokenizing. Script positions are measured in the same normalized text,
    // so their byte offsets and line/column numbers stay consistent.
    let normalized = crate::tokenizer::normalize_newlines(source);
    let source: &str = normalized.as_ref();
    // Keep offsets from the tokenizer: searching for script text is ambiguous
    // with repeated scripts, comments and escaped markup. Scan each byte once.
    let mut positions = std::collections::HashMap::new();
    let (mut offset, mut line, mut column) = (0, 1u32, 1u32);
    let (tokens, unterminated) = tokenize_with_script_offsets(source, Namespace::Html, scripting, |index, end| {
        for ch in source[offset..end].chars() {
            match ch {
                '\n' => {
                    line += 1;
                    column = 1;
                }
                _ => column += ch.len_utf16() as u32,
            }
        }
        offset = end;
        positions.insert(index, (line, column));
    });
    let html_id = doc.parsed_element("html", Namespace::Html, Vec::new());
    let head_id = doc.parsed_element("head", Namespace::Html, Vec::new());
    let body_id = doc.parsed_element("body", Namespace::Html, Vec::new());
    doc.append_child(html_id, head_id);
    doc.append_child(html_id, body_id);

    let mut open_stack: Vec<NodeId> = vec![html_id];
    let mut textareas = Vec::new();
    // "In body": the first line feed after a `<textarea>`, `<pre>` or
    // `<listing>` start tag is ignored (Chrome 159).
    let mut skip_lf = false;
    let mut in_head = true;
    // "In head noscript" of a document without scripting: the `noscript`
    // that "in head" opened, while it is the current node.
    let mut head_noscript: Option<NodeId> = None;
    // Chrome leaves "before head" at the first element or non-space text.
    let mut before_head = true;
    // Insertion mode of each open template: "in template" until its first
    // start tag that "in head" does not handle, then the table mode (or
    // "in body") that tag switches to.
    let mut template_modes: Vec<TemplateMode> = Vec::new();
    // The list of active formatting elements (WHATWG §13.2.4.3); markers
    // remember closed cells, captions, templates and applet/marquee/object.
    let mut active_formatting: Vec<AfeEntry> = Vec::new();
    let mut sink = Sink::default();
    // The form element pointer of the tree builder.
    let mut form_pointer: Option<NodeId> = None;
    // The frameset-ok flag: it falls at text other than HTML whitespace and at
    // the start tags `clears_frameset_ok` names; a `frameset` may then no
    // longer replace the body (Chrome 159).
    let mut frameset_ok = true;
    // Whether the body has opened: before it a `frameset` is always taken.
    let mut body_open = false;
    // "After frameset": the frameset that replaced the body is closed.
    let mut after_frameset = false;
    // "After frameset" after `</html>`: comments go into the document.
    let mut after_after_frameset = false;
    // "After body" (`</body>` seen) and "after after body" (`</html>` seen):
    // comments and processing instructions go to `html` and to the document.
    let mut after_body = false;
    let mut after_after_body = false;
    // Document-level nodes inserted after the `html` element is in place.
    let mut after_html_nodes: Vec<NodeId> = Vec::new();
    // "Initial": a DOCTYPE is taken only before any other token than
    // whitespace, comments and processing instructions (Chrome 159).
    let mut doctype_allowed = true;
    // "Before html": a comment still goes into the document, not into `html`.
    let mut before_html = true;

    for (index, tok) in tokens.into_iter().enumerate() {
        sync_afe_markers(&open_stack, &mut active_formatting);
        match tok {
            HtmlToken::Doctype(d) => {
                skip_lf = false;
                // Only the "initial" mode takes a DOCTYPE; everywhere else,
                // in frameset content and after closing it, it is ignored
                // (Chrome 159).
                if !doctype_allowed || top_is_frameset(doc, &open_stack) || after_frameset {
                    continue;
                }
                doctype_allowed = false;
                let dt = doc.alloc_node(crate::dom::NodeKind::Doctype(d));
                doc.append_child(root, dt);
            }
            HtmlToken::Comment(c) => {
                skip_lf = false;
                let cid = doc.alloc_node(NodeKind::Comment(c));
                // In foreign content a comment goes to the current node,
                // whatever the insertion mode is (Chrome 159).
                let (ns, integration) = current_adjusted(doc, &open_stack, None);
                let in_foreign_content = ns != Namespace::Html
                    && !matches!(integration, IntegrationPoint::Html | IntegrationPoint::MathText);
                if in_foreign_content {
                    let parent = *open_stack.last().unwrap_or(&body_id);
                    doc.append_from_parser(parent, cid);
                } else if after_after_frameset || after_after_body {
                    // Chrome 159: after `</html>` a comment is a child of the
                    // document, after `html`.
                    after_html_nodes.push(cid);
                } else if before_html {
                    // "Before html": a comment goes into the document.
                    doc.append_from_parser(root, cid);
                } else if after_body || after_frameset {
                    // "After body" and "after frameset": the last child of
                    // `html`.
                    doc.append_from_parser(html_id, cid);
                } else if open_stack.len() == 1 {
                    // Before the head or the body it keeps its place in front
                    // of the element still to come (Chrome 159).
                    let next = if before_head { head_id } else { body_id };
                    doc.insert_before(html_id, cid, Some(next));
                } else {
                    let parent = *open_stack.last().unwrap_or(&body_id);
                    doc.append_from_parser(parent, cid);
                }
            }
            HtmlToken::ProcessingInstruction { target, data } => {
                skip_lf = false;
                let id = doc.create_processing_instruction(&target, &data);
                let (ns, integration) = current_adjusted(doc, &open_stack, None);
                let in_foreign_content = ns != Namespace::Html
                    && !matches!(integration, IntegrationPoint::Html | IntegrationPoint::MathText);
                if in_foreign_content {
                    let parent = *open_stack.last().unwrap_or(&html_id);
                    doc.append_from_parser(parent, id);
                } else if before_html {
                    // "Initial"/"before html": a child of the document before
                    // `html` (Chrome 159).
                    doc.append_from_parser(root, id);
                } else if after_after_frameset || after_after_body {
                    after_html_nodes.push(id);
                } else if after_body || after_frameset {
                    doc.append_from_parser(html_id, id);
                } else if open_stack.len() == 1 {
                    // "Before head" and "after head": the current node is
                    // `html`, in front of the element still to come.
                    let next = if before_head { head_id } else { body_id };
                    doc.insert_before(html_id, id, Some(next));
                } else {
                    let parent = *open_stack.last().unwrap_or(&html_id);
                    doc.append_from_parser(parent, id);
                }
            }
            HtmlToken::Text(mut t) => {
                if std::mem::take(&mut skip_lf)
                    && let Some(rest) = t.strip_prefix('\n')
                {
                    t = rest.to_owned();
                }
                if t.is_empty() {
                    continue;
                }
                let started_in_colgroup = top_is_colgroup(doc, &open_stack);
                // "In head noscript": leading whitespace stays in the noscript,
                // the rest closes it and goes on "in head" (Chrome 159).
                let t = if let Some(noscript) = head_noscript
                    && open_stack.last() == Some(&noscript)
                {
                    let rest = t.trim_start_matches(|c: char| c.is_ascii_whitespace());
                    let spaces = &t[..t.len() - rest.len()];
                    if !spaces.is_empty() {
                        let tid = doc.alloc_node(NodeKind::Text(spaces.to_owned()));
                        doc.append_from_parser(noscript, tid);
                    }
                    if rest.is_empty() {
                        continue;
                    }
                    open_stack.pop();
                    head_noscript = None;
                    rest.to_owned()
                } else {
                    t
                };
                if t.trim_ascii().is_empty() && open_stack.len() <= 1 && !after_frameset {
                    // "Before head" drops whitespace; "after head" keeps it in
                    // `html`, in front of the body still to come (Chrome 159).
                    if !before_head {
                        let tid = doc.alloc_node(NodeKind::Text(t));
                        doc.insert_before(html_id, tid, Some(body_id));
                    }
                    continue;
                }
                before_head = false;
                before_html = false;
                // Text other than HTML whitespace leaves the "initial",
                // "after body" and "after after body" modes for "in body"
                // (Chrome 159).
                if !t.trim_ascii().is_empty() {
                    doctype_allowed = false;
                    after_body = false;
                    after_after_body = false;
                }
                // "In frameset" and "after frameset" insert whitespace only;
                // a `noframes` after the frameset is raw text as usual.
                if top_is_frameset(doc, &open_stack) || (after_frameset && open_stack.len() == 1) {
                    let spaces: String = t.chars().filter(|c| c.is_ascii_whitespace()).collect();
                    if !spaces.is_empty() {
                        let parent = *open_stack.last().unwrap_or(&body_id);
                        let tid = doc.alloc_node(NodeKind::Text(spaces));
                        doc.append_from_parser(parent, tid);
                    }
                    continue;
                }
                // The first content closes an implied head too, and "before
                // head" drops the whitespace in front of it (Chrome 159).
                let t = if !t.trim_ascii().is_empty() && in_head && open_stack.len() == 1 {
                    in_head = false;
                    t.trim_start_matches(|c: char| c.is_ascii_whitespace())
                        .to_owned()
                } else {
                    t
                };
                // "After head": the HTML whitespace in front of the first text
                // stays in `html`, in front of the body (Chrome 159).
                let t = if !in_head && open_stack.len() == 1 {
                    let rest = t.trim_start_matches(|c: char| c.is_ascii_whitespace());
                    let spaces = &t[..t.len() - rest.len()];
                    if !spaces.is_empty() {
                        let tid = doc.alloc_node(NodeKind::Text(spaces.to_owned()));
                        doc.insert_before(html_id, tid, Some(body_id));
                        rest.to_owned()
                    } else {
                        t
                    }
                } else {
                    t
                };
                // "in column group" inside a template: whitespace stays; any
                // other text closes an open column group and continues in
                // "in table", while a template without a column group drops
                // it (Chrome 159, `<template><col>x` and `codex12`).
                let in_template_colgroup = {
                    let entry = |index: usize| open_tag(doc, &open_stack, index);
                    active_template_table_scope(
                        open_stack.len(),
                        &entry,
                        &template_modes,
                        false,
                    )
                    .is_some_and(|(_, mode)| mode == TemplateMode::InColumnGroup)
                };
                if in_template_colgroup && !is_html_whitespace_text(&t) {
                    if top_is_colgroup(doc, &open_stack) {
                        open_stack.pop();
                        if let Some(slot) = template_modes.last_mut() {
                            *slot = TemplateMode::InTable;
                        }
                    } else {
                        let spaces = leading_html_whitespace(&t);
                        if !spaces.is_empty() {
                            let parent = *open_stack.last().unwrap_or(&body_id);
                            let tid = doc.alloc_node(NodeKind::Text(spaces.to_owned()));
                            sink.append(doc, parent, tid);
                        }
                        continue;
                    }
                }
                // "in column group": anything but whitespace leaves it.
                if !t.trim().is_empty() && top_is_colgroup(doc, &open_stack) {
                    open_stack.pop();
                }
                if in_head && open_stack.last().copied() == Some(head_id) && !t.trim().is_empty() {
                    pop_if_top(&mut open_stack, head_id);
                    in_head = false;
                }
                if !in_head && open_stack.len() == 1 {
                    open_stack.push(body_id);
                    body_open = true;
                }
                // Text other than HTML whitespace lets the frameset-ok flag
                // fall, unless it is the raw text of an element or lies inside
                // template contents (Chrome 159).
                let in_template = open_stack.iter().any(|&id| doc.template_contents(id).is_some());
                let raw_parent = current_raw_text_parent(doc, &open_stack, scripting);
                if !t.trim_ascii().is_empty() && !in_template && !raw_parent {
                    frameset_ok = false;
                }
                let target_table = is_table_target(doc, &open_stack);
                let legacy_colgroup = started_in_colgroup && target_table;
                let (current_ns, current_integration) =
                    current_adjusted(doc, &open_stack, None);
                let in_foreign = current_ns != Namespace::Html
                    && !matches!(
                        current_integration,
                        IntegrationPoint::Html | IntegrationPoint::MathText
                    );
                if in_foreign || legacy_colgroup || raw_parent {
                    let parent = *open_stack.last().unwrap_or(&body_id);
                    let tid = doc.alloc_node(NodeKind::Text(t));
                    sink.append(doc, parent, tid);
                } else if target_table && !is_html_whitespace_text(&t) {
                    // Non-space text in "in table" is foster parented; the
                    // active formatting elements reconstruct first (also
                    // foster parented), so the text lands inside the clone.
                    reconstruct_active_formatting(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut active_formatting,
                        true,
                    );
                    let tid = doc.alloc_node(NodeKind::Text(t));
                    if is_table_target(doc, &open_stack) {
                        insert_node_with_foster(doc, &mut sink, &open_stack, tid, true);
                    } else {
                        let parent = *open_stack.last().unwrap_or(&body_id);
                        sink.append(doc, parent, tid);
                    }
                } else {
                    if !target_table {
                        reconstruct_active_formatting(
                            doc,
                            &mut sink,
                            &mut open_stack,
                            &mut active_formatting,
                            false,
                        );
                    }
                    let tid = doc.alloc_node(NodeKind::Text(t));
                    let parent = *open_stack.last().unwrap_or(&body_id);
                    sink.append(doc, parent, tid);
                }
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            } => {
                let started_in_colgroup = top_is_colgroup(doc, &open_stack);
                skip_lf = false;
                // Any start tag creates the `html` element ("before html")
                // and leaves the "initial" mode.
                before_html = false;
                doctype_allowed = false;
                if let Some(mode) = template_modes.last_mut() {
                    *mode = (*mode).after_in_template_start(
                        &name,
                        IN_HEAD_START_TAGS.contains(&name.as_str()),
                    );
                }
                let in_template = open_stack.iter().rev().any(|&id| doc.template_contents(id).is_some());
                if in_template && matches!(name.as_str(),"html" | "head" | "body"){continue;}
                let frameset_now = top_is_frameset(doc, &open_stack);
                // "In frameset" takes `frame`, `frameset` and `noframes` besides
                // the `html` tag; "after frameset" only `noframes` (Chrome 159).
                if frameset_now
                    && !matches!(name.as_str(), "html" | "frameset" | "frame" | "noframes")
                {
                    continue;
                }
                if after_frameset && !matches!(name.as_str(), "html" | "noframes") {
                    continue;
                }
                // "In head noscript" of a document without scripting: the
                // head tags go into the noscript, `head` and `noscript` are
                // dropped, anything else closes it and goes on "in head"
                // (Chrome 159).
                if let Some(noscript) = head_noscript
                    && open_stack.last() == Some(&noscript)
                    && !matches!(
                        name.as_str(),
                        "html" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "style"
                    )
                {
                    if matches!(name.as_str(), "head" | "noscript") {
                        continue;
                    }
                    open_stack.pop();
                    head_noscript = None;
                }
                if matches!(name.as_str(), "head" | "body") {
                    // Both break out of foreign content before "in body"
                    // ignores the one and merges the other (Chrome 159).
                    let (current_ns, current_integration) = current_adjusted(doc, &open_stack, None);
                    if current_ns != Namespace::Html && !current_integration.stops_breakout() {
                        pop_foreign_boundary(doc, &mut open_stack, 1);
                    }
                }
                if name == "html" {
                    copy_missing_attrs(doc, html_id, attrs);
                    continue;
                }
                // "After body"/"after after body": any other start tag goes
                // back to "in body" (Chrome 159).
                after_body = false;
                after_after_body = false;
                if after_frameset {
                    // "After frameset": `noframes` follows the "in head" rules.
                    let parent = *open_stack.last().unwrap_or(&html_id);
                    let el = doc.parsed_element("noframes", Namespace::Html, attrs);
                    doc.append_from_parser(parent, el);
                    open_stack.push(el);
                    continue;
                }
                if name == "head" {
                    // "before head": only the first content creates the head.
                    if before_head {
                        copy_missing_attrs(doc, head_id, attrs);
                        if !open_stack.contains(&head_id) {
                            open_stack.push(head_id);
                            in_head = true;
                        }
                        before_head = false;
                    }
                    continue;
                }
                if name == "body" {
                    // A later `<body>` only adds its missing attributes and
                    // never moves the current node (Chrome 159).
                    copy_missing_attrs(doc, body_id, attrs);
                    frameset_ok = false;
                    if !open_stack.contains(&body_id) {
                        while open_stack.len() > 1 {
                            open_stack.pop();
                        }
                        open_stack.push(body_id);
                        in_head = false;
                        body_open = true;
                    }
                    // A `<body>` before any head content leaves "before head".
                    before_head = false;
                    continue;
                }
                before_head = false;

                let (current_ns, current_integration) = current_adjusted(doc, &open_stack, None);
                let mut rule =
                    start_tag_rule(current_ns, current_integration, &name, &attrs);
                if rule == StartTagRule::Breakout {
                    pop_foreign_boundary(doc, &mut open_stack, 1);
                    rule = StartTagRule::Html;
                }

                let mut plan_handled = false;
                if rule == StartTagRule::Html {
                    // The frameset-ok flag falls at the start tags the HTML
                    // rules name and at a `template` in the body; tokens inside
                    // template contents leave it (Chrome 159).
                    if !in_template
                        && (crate::foreign::clears_frameset_ok(&name, &attrs)
                            || (name == "template" && body_open))
                    {
                        frameset_ok = false;
                    }
                    // Before the body opens a `frameset` is always taken; after
                    // it the `frameset` replaces the body only while the
                    // frameset-ok flag stands, and never inside a template. A
                    // `frame` needs a frameset (Chrome 159: `<body><frame>x</frame>y`
                    // gives `xy`).
                    if name == "frameset" && !frameset_now {
                        let second = open_stack.get(1).copied();
                        let before_body = second.is_none() || second == Some(head_id);
                        if !in_template && (before_body || (second == Some(body_id) && frameset_ok)) {
                            open_stack.truncate(1);
                            in_head = false;
                            doc.detach(body_id);
                            let frameset = doc.create_element("frameset", Namespace::Html, attrs);
                            doc.append_child(html_id, frameset);
                            open_stack.push(frameset);
                        }
                        continue;
                    }
                    if name == "frame" && !frameset_now {
                        continue;
                    }
                    if !in_template && in_head {
                        let allowed_in_head = HEAD_ONLY_TAGS.contains(&name.as_str())
                            || matches!(
                                name.as_str(),
                                "basefont" | "bgsound" | "style" | "script" | "noscript" | "noframes" | "template"
                            );
                        if allowed_in_head {
                            if !open_stack.contains(&head_id) {
                                open_stack.push(head_id);
                            }
                        } else {
                            pop_to_node(&mut open_stack, head_id);
                            in_head = false;
                            if !open_stack.contains(&body_id) {
                                open_stack.push(body_id);
                                body_open = true;
                            }
                        }
                    } else if !in_template && !frameset_now && !open_stack.contains(&body_id) {
                        // "After head": the tags that "in head" takes go back
                        // into the head and keep the frameset-ok flag; anything
                        // else, including `noscript`, starts the body (Chrome 159).
                        let head_tag = HEAD_ONLY_TAGS.contains(&name.as_str())
                            || matches!(
                                name.as_str(),
                                "basefont" | "bgsound" | "noframes" | "script" | "style" | "template" | "title"
                            );
                        if head_tag {
                            let el = doc.create_element(&name, Namespace::Html, attrs);
                            if name == "script"
                                && let Some(&pos) = positions.get(&index)
                            {
                                doc.script_positions.insert(el, pos);
                            }
                            doc.append_child(head_id, el);
                            if unterminated == Some(index)
                                && let Some(fields) = doc.as_element_mut(el)
                            {
                                fields.raw_text_unterminated = true;
                            }
                            // An HTML element ignores the self-closing
                            // flag, and a template opens its modes.
                            if !is_leaf_element(Namespace::Html, &name, self_closing) {
                                open_stack.push(el);
                                if name == "template" {
                                    template_modes.push(TemplateMode::InTemplate);
                                    push_afe_marker(&mut active_formatting, el);
                                }
                            }
                            continue;
                        }
                        open_stack.push(body_id);
                        body_open = true;
                    }

                    // Table parts inside a template follow its insertion mode
                    // (in table / table body / row / cell / caption / column
                    // group), including implied `colgroup`, `tbody` and `tr`.
                    if let Some(plan) = template_start_plan(
                        doc,
                        &open_stack,
                        &template_modes,
                        false,
                        &name,
                    ) {
                        apply_template_start_plan(
                            doc,
                            &mut sink,
                            &mut open_stack,
                            &mut template_modes,
                            plan,
                        );
                        sync_afe_markers(&open_stack, &mut active_formatting);
                        if plan.ignore {
                            continue;
                        }
                        plan_handled = plan.handled;
                    }
                    let table = table_context(
                        1,
                        open_stack.len(),
                        |index| table_entry(doc, &open_stack, index, false, &template_modes),
                        None,
                    );
                    if !plan_handled {
                        // A table part without a table is ignored after the head
                        // has given way to the body: `<td><title>t` puts the title
                        // in the body, and `<td><template>` clears frameset-ok
                        // (Chrome 159).
                        if TABLE_PARTS.contains(&name.as_str()) && !table.takes(&name) {
                            continue;
                        }

                        // "In body": a nested `form` is ignored unless a template
                        // is open, before any implied end tag.
                        if name == "form" && form_pointer.is_some() && !in_template {
                            continue;
                        }
                        // The start tags that look for an open `select`.
                        if select_start_tag(doc, &mut open_stack, &name, false) {
                            continue;
                        }
                        apply_auto_close_rules(
                            doc,
                            &mut sink,
                            &mut open_stack,
                            &name,
                            table,
                        );
                        sync_afe_markers(&open_stack, &mut active_formatting);
                    }
                }

                let elem_ns = if rule == StartTagRule::Html {
                    html_start_tag_namespace(&name)
                } else {
                    current_ns
                };

                if rule == StartTagRule::Html
                    && !plan_handled
                    && reconstructs_before_start(&name)
                    && !(name == "input"
                        && is_hidden_input(&attrs)
                        && is_table_target(doc, &open_stack))
                {
                    let foster = is_table_target(doc, &open_stack) && !started_in_colgroup;
                    reconstruct_active_formatting(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut active_formatting,
                        foster,
                    );
                }
                let formatting_attrs = (rule == StartTagRule::Html
                    && elem_ns == Namespace::Html
                    && is_formatting_tag(&name))
                .then(|| attrs.clone());
                let foster = rule == StartTagRule::Html
                    && !plan_handled
                    && !started_in_colgroup
                    && html_element_fosters(&name, &attrs);
                let parent = *open_stack.last().unwrap_or(&body_id);
                let el_id = doc.parsed_element(&name, elem_ns, attrs);
                // Inside a template the form element pointer does not move.
                if name == "form" && rule == StartTagRule::Html && !in_template {
                    form_pointer = Some(el_id);
                }
                // SVG scripts use the data state, not the HTML script-data
                // tokenizer. Only an explicit end tag can prepare one.
                let svg_script = elem_ns == Namespace::Svg && name == "script" && !self_closing;
                if (unterminated == Some(index) || svg_script)
                    && let Some(fields) = doc.as_element_mut(el_id)
                {
                    fields.raw_text_unterminated = true;
                }
                if name == "script" && let Some(&pos) = positions.get(&index) {
                    doc.script_positions.insert(el_id, pos);
                }
                insert_node_with_foster(doc, &mut sink, &open_stack, el_id, foster);
                skip_lf = elem_ns == Namespace::Html
                    && matches!(name.as_str(), "textarea" | "pre" | "listing");
                if name == "textarea" && !in_template {
                    textareas.push(el_id);
                }

                let is_leaf = is_leaf_element(elem_ns, &name, self_closing);
                if !is_leaf && open_stack.len() < MAX_DOM_DEPTH {
                    open_stack.push(el_id);
                    if elem_ns == Namespace::Html {
                        if let Some(attrs) = formatting_attrs.as_ref() {
                            push_active_formatting(
                                &mut active_formatting,
                                el_id,
                                &name,
                                attrs,
                            );
                        }
                        if name == "template" {
                            template_modes.push(TemplateMode::InTemplate);
                        }
                        if matches!(
                            name.as_str(),
                            "td" | "th" | "caption" | "template" | "applet" | "marquee" | "object"
                        ) {
                            push_afe_marker(&mut active_formatting, el_id);
                        }
                        // "In head" without scripting opens "in head noscript"; with
                        // scripting on the noscript is raw text and stays as it is.
                        if name == "noscript" && parent == head_id && !scripting {
                            head_noscript = Some(el_id);
                        }
                    }
                }
            }
            HtmlToken::EndTag(name) => {
                skip_lf = false;
                doctype_allowed = false;
                // "In frameset" ignores every end tag but `</frameset>`,
                // "after frameset" every one but `</noframes>` (Chrome 159).
                if top_is_frameset(doc, &open_stack) && name != "frameset" {
                    continue;
                }
                if after_frameset {
                    if name == "html" && !after_after_frameset {
                        // `</html>` leaves "after frameset" for "after after
                        // frameset": comments go into the document.
                        after_after_frameset = true;
                    }
                    if name != "noframes" {
                        continue;
                    }
                }
                // "After body"/"after after body": `</html>` reaches "after
                // after body", any other end tag is reprocessed "in body"
                // (Chrome 159).
                if after_body || after_after_body {
                    if name == "html" {
                        after_body = false;
                        after_after_body = true;
                        continue;
                    }
                    after_body = false;
                    after_after_body = false;
                }
                // "In head noscript": `</noscript>` closes it, `</br>` closes
                // it and goes on, any other end tag is dropped (Chrome 159).
                if let Some(noscript) = head_noscript
                    && open_stack.last() == Some(&noscript)
                {
                    if name == "noscript" {
                        head_noscript = None;
                    } else if name != "br" {
                        continue;
                    } else {
                        open_stack.pop();
                        head_noscript = None;
                    }
                }
                if name == "frameset" {
                    let closed = close_matching_tag(doc, &mut open_stack, &name, 1);
                    if closed.is_some() && open_stack.len() == 1 {
                        after_frameset = true;
                    }
                    continue;
                }
                if name == "head" && !open_stack.iter().any(|&id|doc.template_contents(id).is_some()) {
                    pop_to_node(&mut open_stack, head_id);
                    in_head = false;
                    continue;
                }
                if name == "body" {
                    // "In body": `</body>` leaves for "after body" while the
                    // body is in scope and no template is open (Chrome 159).
                    if body_in_scope(doc, &open_stack, body_id) {
                        after_body = true;
                    }
                    continue;
                }
                if name == "html" {
                    if open_stack.iter().any(|&id| doc.template_contents(id).is_some()) {
                        // "In template": `</html>` is ignored.
                        continue;
                    }
                    if !open_stack.contains(&body_id) {
                        // Before the body opens, `</html>` creates it first
                        // (Chrome 159: `</frameset></html>` gives an empty body).
                        pop_to_node(&mut open_stack, head_id);
                        in_head = false;
                        before_head = false;
                        open_stack.push(body_id);
                        body_open = true;
                    } else if !body_in_scope(doc, &open_stack, body_id) {
                        // A scope boundary (`object`, `table`, `select`, a cell,
                        // an integration point…) keeps the body out of scope:
                        // the end tag is ignored (Chrome 159).
                        continue;
                    }
                    after_body = false;
                    after_after_body = true;
                    before_html = false;
                    continue;
                }
                if matches!(name.as_str(), "br" | "p") {
                    pop_foreign_for_end_tag(doc, &mut open_stack);
                }
                let fresh = in_fresh_template(doc, &open_stack, &template_modes, false);
                // "In foreign content": an end tag closes the foreign element
                // of that name, whatever the name means in HTML (Chrome 159).
                // `</br>` leaves foreign content first and acts as a `<br>`.
                if is_void_element(&name)
                    && name != "br"
                    && current_adjusted(doc, &open_stack, None).0 != Namespace::Html
                {
                    let _ = close_matching_tag(doc, &mut open_stack, &name, 1);
                    continue;
                }
                if is_void_element(&name) {
                    // `</br>` acts as a `<br>` start tag (Chrome 159).
                    if name == "br" && !fresh {
                        // Before the body, like any start tag but the head ones,
                        // it leaves the head and creates the body first
                        // (Chrome 159: `</br>x`, `<head></br>x`, `<head></head></br>x`).
                        if open_stack.len() == 1 || open_stack.last() == Some(&head_id) {
                            pop_to_node(&mut open_stack, head_id);
                            in_head = false;
                            before_head = false;
                            open_stack.push(body_id);
                            body_open = true;
                        }
                        // A synthetic `br` start tag clears frameset-ok like a
                        // real one, unless it is template contents.
                        let in_template =
                            open_stack.iter().any(|&id| doc.template_contents(id).is_some());
                        if !in_template {
                            frameset_ok = false;
                        }
                        let br = doc.create_element("br", Namespace::Html, Vec::new());
                        insert_node_with_foster(
                            doc,
                            &mut sink,
                            &open_stack,
                            br,
                            true,
                        );
                    }
                    continue;
                }
                if name == "form" && !fresh {
                    // "In foreign content": `</form>` closes its foreign element.
                    if close_foreign_end_tag(doc, &mut open_stack, &name) {
                        continue;
                    }
                    // With a template open, `</form>` is the generic walk.
                    if template_is_open(doc, &open_stack) {
                        let _ = close_matching_tag(doc, &mut open_stack, &name, 1);
                    } else if let Some(form) = form_pointer.take() {
                        remove_form_from_stack(doc, &mut open_stack, form);
                    }
                    continue;
                }
                if is_formatting_tag(&name) && !fresh {
                    if close_foreign_end_tag(doc, &mut open_stack, &name) {
                        continue;
                    }
                    if let AdoptionResult::Handled = adoption_agency(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut active_formatting,
                        &name,
                    ) {
                        continue;
                    }
                }
                if let Some(plan) = template_end_plan(
                    doc,
                    &open_stack,
                    &template_modes,
                    false,
                    &name,
                ) && plan.handled
                {
                    open_stack.truncate(plan.len);
                    if let Some(mode) = template_modes.last_mut() {
                        *mode = plan.mode;
                    }
                    sync_afe_markers(&open_stack, &mut active_formatting);
                    continue;
                }
                let closed = close_matching_tag(doc, &mut open_stack, &name, 1);
                if let Some(matched) = closed
                    && doc.template_contents(matched).is_some()
                {
                    // "Close the template": its insertion mode goes with it.
                    template_modes.pop();
                }
                sync_afe_markers(&open_stack, &mut active_formatting);
                // "In body": without a `p` in button scope, `</p>` inserts `<p></p>`.
                // Before body parsing (or in the initial template mode) the
                // stray end tag is ignored (Chrome 159).
                if name == "p"
                    && closed.is_none()
                    && !fresh
                    && (body_open
                        || template_modes
                            .last()
                            .is_some_and(|mode| *mode != TemplateMode::InTemplate))
                {
                    let p = doc.create_element("p", Namespace::Html, Vec::new());
                    insert_node_with_foster(
                        doc,
                        &mut sink,
                        &open_stack,
                        p,
                        true,
                    );
                }
                if name == "script"
                    && let Some(matched) = closed
                    && let Some(el) = doc.as_element_mut(matched)
                    && el.namespace == Namespace::Svg
                    && el.tag_name == "script"
                {
                    el.raw_text_unterminated = false;
                }
            }
        }
    }

    // Set the owner document once for the complete subtree and initialize
    // only the textareas encountered in this parse, not every arena node.
    doc.append_child(root, html_id);
    // Comments and processing instructions after `</html>` are children of
    // the document, in order, after `html` (Chrome 159).
    for id in after_html_nodes {
        doc.append_child(root, id);
    }
    for nid in textareas {
        let txt = doc.text_content(nid);
        if let Some(el) = doc.as_element_mut(nid) {
            el.input_value = txt;
        }
    }
    if root == doc.root() {
        doc.parsed_body_opened = body_open;
        doc.parsed_html_opened = !before_html || body_open;
    }
}

/// Parses an HTML/SVG/MathML fragment with a namespace-only context.
pub fn parse_fragment(source: &str, context_ns: Namespace) -> Document {
    parse_fragment_with_context(source, FragmentContext::new(context_ns))
}

/// Parses a fragment with the full context element, so HTML integration
/// points behave the same as during document parsing.
pub fn parse_fragment_with_context(source: &str, context: FragmentContext<'_>) -> Document {
    parse_fragment_with_scripting(source, context, true)
}

/// The same with the parser's scripting flag: off for a node of a document
/// made by `DOMParser` or `createHTMLDocument`, where a `noscript` keeps its
/// markup (Chrome 159).
pub fn parse_fragment_with_scripting(
    source: &str,
    context: FragmentContext<'_>,
    scripting: bool,
) -> Document {
    let mut doc = Document::new();
    for child in fragment_roots(&mut doc, source, context, scripting) {
        doc.append_from_parser(doc.root(), child);
    }
    // Callers adopt these roots into another document, which re-queues their
    // images on connection. Dropping the transient queue here keeps fragment
    // parsing from filling a bounded queue on a document that is never painted.
    let _ = doc.take_pending_images();
    doc
}

/// Build detached branches in the destination arena. The document root
/// only serves as a stack sentinel. No partially parsed subtree becomes
/// connected or observable until the caller appends the completed roots.
pub(crate) fn fragment_roots(
    doc: &mut Document,
    source: &str,
    context: FragmentContext<'_>,
    scripting: bool,
) -> Vec<NodeId> {
    // Input stream preprocessing: CRLF and lone CR become LF before parsing,
    // both for raw-text fragment contexts and for the tokenizer.
    let normalized = crate::tokenizer::normalize_newlines(source);
    let source: &str = normalized.as_ref();
    // A raw-text context element starts the fragment tokenizer in its raw
    // state: `textarea`/`title` in RCDATA (entities decoded, NUL dropped),
    // `style`, `xmp`, `iframe`, `noembed`, `noframes`, `script`, `plaintext`
    // and `noscript` with scripting on in RAWTEXT (no entities, NUL becomes
    // U+FFFD). Tags stay text: the context element is not open to close.
    if context.namespace == Namespace::Html {
        let rcdata = match context.tag_name {
            "textarea" | "title" => Some(true),
            "style" | "xmp" | "iframe" | "noembed" | "noframes" | "script" | "plaintext" => {
                Some(false)
            }
            "noscript" if scripting => Some(false),
            _ => None,
        };
        if let Some(rcdata) = rcdata {
            let text = if rcdata {
                let without_nul: String = source.chars().filter(|&ch| ch != '\0').collect();
                crate::entities::decode_entities(&without_nul)
            } else {
                source.replace('\0', "\u{FFFD}")
            };
            if text.is_empty() {
                return Vec::new();
            }
            let tid = doc.create_text(&text);
            return vec![tid];
        }
    }
    let (tokens, _) = tokenize_with_context(source, context, false, scripting, |_, _| {});
    let mut sink = Sink {
        fragment: true,
        roots: Vec::new(),
    };
    let mut open_stack: Vec<NodeId> = vec![doc.root()];
    let context_template =
        context.namespace == Namespace::Html && context.tag_name == "template";
    let mut skip_lf = false;
    // A template context starts "in template".
    let mut template_modes: Vec<TemplateMode> = if context_template {
        vec![TemplateMode::InTemplate]
    } else {
        Vec::new()
    };
    let mut active_formatting: Vec<AfeEntry> = Vec::new();
    // The form element pointer of the tree builder.
    let mut form_pointer: Option<NodeId> = None;

    for tok in tokens {
        sync_afe_markers(&open_stack, &mut active_formatting);
        match tok {
            HtmlToken::Doctype(_) => {}
            HtmlToken::Comment(c) => {
                skip_lf = false;
                let cid = doc.alloc_node(NodeKind::Comment(c));
                let parent = *open_stack.last().unwrap();
                sink.append(doc, parent, cid);
            }
            HtmlToken::ProcessingInstruction { target, data } => {
                skip_lf = false;
                let id = doc.create_processing_instruction(&target, &data);
                let parent = *open_stack.last().unwrap();
                sink.append(doc, parent, id);
            }
            HtmlToken::Text(mut t) => {
                if std::mem::take(&mut skip_lf)
                    && let Some(rest) = t.strip_prefix('\n')
                {
                    t = rest.to_owned();
                }
                if t.is_empty() {
                    continue;
                }
                let started_in_colgroup = top_is_colgroup(doc, &open_stack);
                // "In frameset" inserts whitespace only (Chrome 159).
                if fragment_in_frameset(doc, &open_stack, context) {
                    let spaces: String = t.chars().filter(|c| c.is_ascii_whitespace()).collect();
                    if !spaces.is_empty() {
                        let tid = doc.alloc_node(NodeKind::Text(spaces));
                        sink.append(doc, *open_stack.last().unwrap(), tid);
                    }
                    continue;
                }
                // A fragment whose context is a `colgroup` takes only `col`
                // and whitespace; other text is dropped (Chrome 159).
                if open_stack.len() == 1
                    && context.namespace == Namespace::Html
                    && context.tag_name == "colgroup"
                    && !is_html_whitespace_text(&t)
                {
                    continue;
                }
                // "in column group" inside a template (Chrome 159): drop
                // non-space text when no column group is open.
                let in_template_colgroup = {
                    let entry = |index: usize| open_tag(doc, &open_stack, index);
                    active_template_table_scope(
                        open_stack.len(),
                        &entry,
                        &template_modes,
                        context_template,
                    )
                    .is_some_and(|(_, mode)| mode == TemplateMode::InColumnGroup)
                };
                if in_template_colgroup && !is_html_whitespace_text(&t) {
                    if top_is_colgroup(doc, &open_stack) {
                        open_stack.pop();
                        if let Some(slot) = template_modes.last_mut() {
                            *slot = TemplateMode::InTable;
                        }
                    } else {
                        let spaces = leading_html_whitespace(&t);
                        if !spaces.is_empty() {
                            let parent = *open_stack.last().unwrap();
                            let tid = doc.alloc_node(NodeKind::Text(spaces.to_owned()));
                            sink.append(doc, parent, tid);
                        }
                        continue;
                    }
                }
                // "in column group": anything but whitespace leaves it.
                if !t.trim().is_empty() && top_is_colgroup(doc, &open_stack) {
                    open_stack.pop();
                }
                let target_table = is_table_target(doc, &open_stack);
                let legacy_colgroup = started_in_colgroup && target_table;
                let (current_ns, current_integration) =
                    current_adjusted(doc, &open_stack, Some(context));
                let in_foreign = current_ns != Namespace::Html
                    && !matches!(
                        current_integration,
                        IntegrationPoint::Html | IntegrationPoint::MathText
                    );
                let raw_parent = current_raw_text_parent(doc, &open_stack, scripting);
                if in_foreign || legacy_colgroup || raw_parent {
                    let tid = doc.alloc_node(NodeKind::Text(t));
                    let parent = *open_stack.last().unwrap();
                    sink.append(doc, parent, tid);
                } else if target_table && !is_html_whitespace_text(&t) {
                    reconstruct_active_formatting(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut active_formatting,
                        true,
                    );
                    let tid = doc.alloc_node(NodeKind::Text(t));
                    if is_table_target(doc, &open_stack) {
                        insert_node_with_foster(doc, &mut sink, &open_stack, tid, true);
                    } else {
                        let parent = *open_stack.last().unwrap();
                        sink.append(doc, parent, tid);
                    }
                } else {
                    if !target_table {
                        reconstruct_active_formatting(
                            doc,
                            &mut sink,
                            &mut open_stack,
                            &mut active_formatting,
                            false,
                        );
                    }
                    let tid = doc.alloc_node(NodeKind::Text(t));
                    let parent = *open_stack.last().unwrap();
                    sink.append(doc, parent, tid);
                }
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            } => {
                let started_in_colgroup = top_is_colgroup(doc, &open_stack);
                skip_lf = false;
                if open_stack.len() == 1
                    && context.namespace == Namespace::Html
                    && context.tag_name == "colgroup"
                    && !matches!(name.as_str(), "col" | "template")
                {
                    continue;
                }
                if let Some(mode) = template_modes.last_mut() {
                    *mode = (*mode).after_in_template_start(
                        &name,
                        IN_HEAD_START_TAGS.contains(&name.as_str()),
                    );
                }
                let (adjusted_ns, adjusted_integration) =
                    current_adjusted(doc, &open_stack, Some(context));
                let mut rule =
                    start_tag_rule(adjusted_ns, adjusted_integration, &name, &attrs);
                if rule == StartTagRule::Breakout {
                    pop_foreign_boundary(doc, &mut open_stack, 1);
                    rule = StartTagRule::Html;
                }
                let mut plan_handled = false;
                if rule == StartTagRule::Html
                    && !matches!(name.as_str(), "html" | "head" | "body" | "frame" | "frameset")
                    && let Some(plan) = template_start_plan(
                        doc,
                        &open_stack,
                        &template_modes,
                        context_template,
                        &name,
                    )
                {
                    apply_template_start_plan(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut template_modes,
                        plan,
                    );
                    sync_afe_markers(&open_stack, &mut active_formatting);
                    if plan.ignore {
                        continue;
                    }
                    plan_handled = plan.handled;
                }
                let elem_ns = if rule == StartTagRule::Html {
                    // Chrome 159 ignores these in a fragment: `frame` and
                    // `frameset` need an open or context `frameset`, and in
                    // one nothing else is taken; a table part needs a table
                    // context above it or as the context element. A template
                    // context is one until its mode turns into "in body".
                    let html_context = (context.namespace == Namespace::Html).then_some(if context_template
                        && template_modes.first() == Some(&TemplateMode::InBody)
                    {
                        ""
                    } else {
                        context.tag_name
                    });
                    let table = table_context(
                        1,
                        open_stack.len(),
                        |index| {
                            table_entry(
                                doc,
                                &open_stack,
                                index,
                                context_template,
                                &template_modes,
                            )
                        },
                        html_context,
                    );
                    let frameset_now = fragment_in_frameset(doc, &open_stack, context);
                    if !plan_handled
                        && ((frameset_now
                            && !matches!(name.as_str(), "frameset" | "frame" | "noframes"))
                            || (!frameset_now
                                && matches!(
                                    name.as_str(),
                                    "html" | "head" | "body" | "frame" | "frameset"
                                ))
                            || (TABLE_PARTS.contains(&name.as_str()) && !table.takes(&name))
                            || (name == "table"
                                && matches!(
                                    table,
                                    TableContext::ContextTable
                                        | TableContext::ContextSection
                                        | TableContext::ContextRow
                                        | TableContext::ContextColgroup
                                )))
                    {
                        continue;
                    }
                    if !plan_handled {
                        // "In body": a nested `form` is ignored unless a template
                        // is open, before any implied end tag.
                        if name == "form"
                            && form_pointer.is_some()
                            && !template_is_open(doc, &open_stack)
                        {
                            continue;
                        }
                        // The start tags that look for an open `select`; a
                        // fragment of a `select` is "in" one for its own tag.
                        if select_start_tag(
                            doc,
                            &mut open_stack,
                            &name,
                            context.namespace == Namespace::Html && context.tag_name == "select",
                        ) {
                            continue;
                        }
                        apply_auto_close_rules(
                            doc,
                            &mut sink,
                            &mut open_stack,
                            &name,
                            table,
                        );
                        sync_afe_markers(&open_stack, &mut active_formatting);
                    }
                    html_start_tag_namespace(&name)
                } else {
                    adjusted_ns
                };
                if rule == StartTagRule::Html
                    && !plan_handled
                    && reconstructs_before_start(&name)
                    && !(name == "input"
                        && is_hidden_input(&attrs)
                        && is_table_target(doc, &open_stack))
                {
                    let foster = is_table_target(doc, &open_stack) && !started_in_colgroup;
                    reconstruct_active_formatting(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut active_formatting,
                        foster,
                    );
                }
                let formatting_attrs = (rule == StartTagRule::Html
                    && elem_ns == Namespace::Html
                    && is_formatting_tag(&name))
                .then(|| attrs.clone());
                let foster = rule == StartTagRule::Html
                    && !plan_handled
                    && !started_in_colgroup
                    && html_element_fosters(&name, &attrs);
                let el = doc.parsed_element(&name, elem_ns, attrs);
                // Inside a template the form element pointer does not move.
                if name == "form"
                    && rule == StartTagRule::Html
                    && !template_is_open(doc, &open_stack)
                {
                    form_pointer = Some(el);
                }
                insert_node_with_foster(doc, &mut sink, &open_stack, el, foster);
                skip_lf = elem_ns == Namespace::Html
                    && matches!(name.as_str(), "textarea" | "pre" | "listing");

                let is_leaf = is_leaf_element(elem_ns, &name, self_closing);
                if !is_leaf && open_stack.len() < MAX_DOM_DEPTH {
                    open_stack.push(el);
                    if elem_ns == Namespace::Html {
                        if let Some(attrs) = formatting_attrs.as_ref() {
                            push_active_formatting(
                                &mut active_formatting,
                                el,
                                &name,
                                attrs,
                            );
                        }
                        if name == "template" {
                            template_modes.push(TemplateMode::InTemplate);
                        }
                        if matches!(
                            name.as_str(),
                            "td" | "th" | "caption" | "template" | "applet" | "marquee" | "object"
                        ) {
                            push_afe_marker(&mut active_formatting, el);
                        }
                    }
                }
            }
            HtmlToken::EndTag(name) => {
                skip_lf = false;
                // "In frameset" ignores every end tag but `</frameset>` and
                // `</noframes>` (Chrome 159).
                if fragment_in_frameset(doc, &open_stack, context)
                    && !matches!(name.as_str(), "frameset" | "noframes")
                {
                    continue;
                }
                // The same end tag rules as the document builder (Chrome 159).
                if matches!(name.as_str(), "br" | "p") {
                    pop_foreign_for_end_tag(doc, &mut open_stack);
                }
                let fresh = in_fresh_template(
                    doc,
                    &open_stack,
                    &template_modes,
                    context_template,
                );
                // "In foreign content": an end tag closes the foreign element
                // of that name, whatever the name means in HTML (Chrome 159).
                // `</br>` leaves foreign content first and acts as a `<br>`.
                if is_void_element(&name)
                    && name != "br"
                    && current_adjusted(doc, &open_stack, Some(context)).0 != Namespace::Html
                {
                    let _ = close_matching_tag(doc, &mut open_stack, &name, 1);
                    continue;
                }
                if is_void_element(&name) {
                    if name == "br" && !fresh {
                        let br = doc.create_element("br", Namespace::Html, Vec::new());
                        insert_node_with_foster(doc, &mut sink, &open_stack, br, true);
                    }
                    continue;
                }
                if name == "form" && !fresh {
                    // "In foreign content": `</form>` closes its foreign element.
                    if close_foreign_end_tag(doc, &mut open_stack, &name) {
                        continue;
                    }
                    // With a template open, `</form>` is the generic walk.
                    if template_is_open(doc, &open_stack) {
                        let _ = close_matching_tag(doc, &mut open_stack, &name, 1);
                    } else if let Some(form) = form_pointer.take() {
                        remove_form_from_stack(doc, &mut open_stack, form);
                    }
                    continue;
                }
                if is_formatting_tag(&name) && !fresh {
                    if close_foreign_end_tag(doc, &mut open_stack, &name) {
                        continue;
                    }
                    if let AdoptionResult::Handled = adoption_agency(
                        doc,
                        &mut sink,
                        &mut open_stack,
                        &mut active_formatting,
                        &name,
                    ) {
                        continue;
                    }
                }
                if let Some(plan) = template_end_plan(
                    doc,
                    &open_stack,
                    &template_modes,
                    context_template,
                    &name,
                ) && plan.handled
                {
                    open_stack.truncate(plan.len);
                    if let Some(mode) = template_modes.last_mut() {
                        *mode = plan.mode;
                    }
                    sync_afe_markers(&open_stack, &mut active_formatting);
                    continue;
                }
                let closed = close_matching_tag(doc, &mut open_stack, &name, 1);
                if let Some(matched) = closed
                    && doc.template_contents(matched).is_some()
                {
                    // "Close the template": its insertion mode goes with it.
                    template_modes.pop();
                }
                sync_afe_markers(&open_stack, &mut active_formatting);
                if name == "p" && closed.is_none() && !fresh {
                    let p = doc.create_element("p", Namespace::Html, Vec::new());
                    insert_node_with_foster(doc, &mut sink, &open_stack, p, true);
                }
            }
        }
    }

    sink.roots
}

/// Where parser-inserted nodes go: the DOM of the document, or the detached
/// roots of a fragment (`parse_fragment_with_scripting` attaches them later).
#[derive(Default)]
struct Sink {
    fragment: bool,
    roots: Vec<NodeId>,
}

impl Sink {
    fn append(&mut self, doc: &mut Document, parent: NodeId, child: NodeId) {
        if self.fragment && parent == doc.root() {
            self.roots.push(child);
        } else {
            doc.append_from_parser(parent, child);
        }
    }

    fn insert_before(&mut self, doc: &mut Document, parent: NodeId, child: NodeId, before: NodeId) {
        if self.fragment && parent == doc.root() {
            self.roots.retain(|&id| id != child);
            if let Some(index) = self.roots.iter().position(|&id| id == before) {
                self.roots.insert(index, child);
            } else {
                self.roots.push(child);
            }
        } else {
            let target = doc.content_target(parent);
            doc.insert_before(target, child, Some(before));
        }
    }

    fn detach(&mut self, doc: &mut Document, child: NodeId) {
        if self.fragment
            && let Some(index) = self.roots.iter().position(|&id| id == child)
        {
            self.roots.remove(index);
            return;
        }
        doc.detach(child);
    }

    fn roots_contains(&self, id: NodeId) -> bool {
        self.fragment && self.roots.contains(&id)
    }
}

/// One entry of the list of active formatting elements: an HTML formatting
/// element or a scope marker (WHATWG §13.2.4.3).
enum AfeEntry {
    Marker(NodeId),
    Formatting {
        node: NodeId,
        tag: String,
        attrs: Vec<(String, String)>,
    },
}

fn same_attrs(a: &[(String, String)], b: &[(String, String)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(key, value)| b.iter().any(|(k, v)| k == key && v == value))
}

fn push_active_formatting(
    afe: &mut Vec<AfeEntry>,
    node: NodeId,
    tag: &str,
    attrs: &[(String, String)],
) {
    // Noah's Ark clause: at most three identical formatting elements after
    // the last marker.
    let mut matches = Vec::new();
    for (index, entry) in afe.iter().enumerate().rev() {
        match entry {
            AfeEntry::Marker(_) => break,
            AfeEntry::Formatting {
                tag: seen_tag,
                attrs: seen_attrs,
                ..
            } if seen_tag.as_str() == tag && same_attrs(seen_attrs, attrs) => matches.push(index),
            _ => {}
        }
    }
    if matches.len() >= 3
        && let Some(&index) = matches.last()
    {
        afe.remove(index);
    }
    afe.push(AfeEntry::Formatting {
        node,
        tag: tag.to_owned(),
        attrs: attrs.to_vec(),
    });
}

fn push_afe_marker(afe: &mut Vec<AfeEntry>, owner: NodeId) {
    afe.push(AfeEntry::Marker(owner));
}

/// Names of formatting elements whose end tags run the adoption agency.
fn is_formatting_tag(name: &str) -> bool {
    FORMATTING_TAGS.contains(&name)
}

fn afe_find_node(afe: &[AfeEntry], node: NodeId) -> Option<usize> {
    afe.iter().rposition(|entry| {
        matches!(entry, AfeEntry::Formatting { node: seen, .. } if *seen == node)
    })
}

fn afe_find_formatting(afe: &[AfeEntry], tag: &str) -> Option<usize> {
    for (index, entry) in afe.iter().enumerate().rev() {
        match entry {
            AfeEntry::Marker(_) => return None,
            AfeEntry::Formatting { tag: seen, .. } if seen.as_str() == tag => return Some(index),
            _ => {}
        }
    }
    None
}

/// "Clear the list of active formatting elements up to the last marker"
/// whenever the element that owns the innermost marker left the stack.
fn sync_afe_markers(stack: &[NodeId], afe: &mut Vec<AfeEntry>) {
    loop {
        let Some(position) = afe
            .iter()
            .rposition(|entry| matches!(entry, AfeEntry::Marker(_)))
        else {
            break;
        };
        let owner = match &afe[position] {
            AfeEntry::Marker(owner) => *owner,
            _ => unreachable!(),
        };
        if stack.contains(&owner) {
            break;
        }
        afe.truncate(position);
    }
}

fn is_html_whitespace_text(text: &str) -> bool {
    text.chars().all(|ch| ch.is_ascii_whitespace())
}

fn leading_html_whitespace(text: &str) -> &str {
    let end = text
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r'))
        .count();
    &text[..end]
}

fn is_html_table_tag(name: &str) -> bool {
    matches!(name, "table" | "tbody" | "tfoot" | "thead" | "tr")
}

fn is_table_target(doc: &Document, stack: &[NodeId]) -> bool {
    stack.last().is_some_and(|&id| is_table_target_node(doc, id))
}

fn is_table_target_node(doc: &Document, id: NodeId) -> bool {
    doc.as_element(id).is_some_and(|el| {
        el.namespace == Namespace::Html && is_html_table_tag(&el.tag_name)
    })
}

fn is_hidden_input(attrs: &[(String, String)]) -> bool {
    attrs
        .iter()
        .find(|(key, _)| key == "type")
        .is_some_and(|(_, value)| value.eq_ignore_ascii_case("hidden"))
}

/// Table modes insert only these tags at the current node: table parts are
/// placed by the auto-close rules, head-like tags stay in the table, and a
/// hidden `input` and a `form` are not fostered.
fn html_element_fosters(name: &str, attrs: &[(String, String)]) -> bool {
    !TABLE_PARTS.contains(&name)
        && !matches!(name, "style" | "script" | "template" | "form")
        && !(name == "input" && is_hidden_input(attrs))
}

/// Start tags that reconstruct the active formatting elements before they are
/// inserted (WHATWG §13.2.6.4.7); block tags such as `p` or `div` do not.
fn reconstructs_before_start(name: &str) -> bool {
    !matches!(
        name,
        "html"
            | "head"
            | "body"
            | "frameset"
            | "frame"
            | "base"
            | "basefont"
            | "bgsound"
            | "link"
            | "meta"
            | "title"
            | "noframes"
            | "style"
            | "script"
            | "template"
            | "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "header"
            | "hgroup"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "search"
            | "section"
            | "summary"
            | "ul"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "pre"
            | "listing"
            | "form"
            | "li"
            | "dd"
            | "dt"
            | "plaintext"
            | "table"
            | "hr"
            | "param"
            | "source"
            | "track"
            | "textarea"
            | "iframe"
            | "noembed"
            | "noscript"
            | "caption"
            | "col"
            | "colgroup"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ruby"
            | "rb"
            | "rt"
            | "rtc"
            | "rp"
    )
}

/// "Appropriate place for inserting a node" with foster parenting: before
/// the last table, inside the last template's contents when the template is
/// lower in the stack, or at the end of the stack's first element.
fn foster_location(
    doc: &Document,
    sink: &Sink,
    stack: &[NodeId],
) -> (NodeId, Option<NodeId>) {
    let mut last_template = None;
    let mut last_table = None;
    for (index, &id) in stack.iter().enumerate() {
        if let Some(el) = doc.as_element(id)
            && el.namespace == Namespace::Html
        {
            match el.tag_name.as_str() {
                "template" => last_template = Some((index, id)),
                "table" => last_table = Some((index, id)),
                _ => {}
            }
        }
    }
    if let Some((template_index, template)) = last_template
        && last_table.is_none_or(|(table_index, _)| template_index > table_index)
    {
        return (template, None);
    }
    match last_table {
        None => (stack.first().copied().unwrap_or_else(|| doc.root()), None),
        Some((_, table)) => {
            if let Some(parent) = doc.nodes[table.0].parent {
                (parent, Some(table))
            } else if sink.roots_contains(table) {
                (doc.root(), Some(table))
            } else {
                let index = stack.iter().position(|&id| id == table).unwrap_or(0);
                let previous = if index > 0 { stack[index - 1] } else { stack[0] };
                (previous, None)
            }
        }
    }
}

fn insert_node_with_foster(
    doc: &mut Document,
    sink: &mut Sink,
    stack: &[NodeId],
    node: NodeId,
    foster: bool,
) {
    if foster && is_table_target(doc, stack) {
        let (parent, before) = foster_location(doc, sink, stack);
        match before {
            Some(reference) => sink.insert_before(doc, parent, node, reference),
            None => sink.append(doc, parent, node),
        }
    } else {
        let parent = stack.last().copied().unwrap_or_else(|| doc.root());
        sink.append(doc, parent, node);
    }
}

/// "Reconstruct the active formatting elements" (WHATWG §13.2.4.3).
fn reconstruct_active_formatting(
    doc: &mut Document,
    sink: &mut Sink,
    stack: &mut Vec<NodeId>,
    afe: &mut Vec<AfeEntry>,
    foster: bool,
) {
    let Some(last) = afe.last() else {
        return;
    };
    match last {
        AfeEntry::Marker(_) => return,
        AfeEntry::Formatting { node, .. } if stack.contains(node) => return,
        _ => {}
    }
    let mut start = afe.len() - 1;
    while start > 0 {
        let previous = start - 1;
        match &afe[previous] {
            AfeEntry::Marker(_) => break,
            AfeEntry::Formatting { node, .. } if stack.contains(node) => break,
            _ => start = previous,
        }
    }
    for index in start..afe.len() {
        let (tag, attrs) = match &afe[index] {
            AfeEntry::Formatting { tag, attrs, .. } => (tag.clone(), attrs.clone()),
            AfeEntry::Marker(_) => continue,
        };
        let node = doc.parsed_element(&tag, Namespace::Html, attrs);
        insert_node_with_foster(doc, sink, stack, node, foster);
        stack.push(node);
        if let AfeEntry::Formatting { node: slot, .. } = &mut afe[index] {
            *slot = node;
        }
    }
}

fn element_in_scope(doc: &Document, stack: &[NodeId], target: usize) -> bool {
    let open = (0..stack.len())
        .rev()
        .filter_map(|index| open_tag(doc, stack, index).map(|(ns, name)| (index, ns, name)));
    crate::foreign::scope_contains(open, target)
}

/// "The adoption agency algorithm" (WHATWG §13.2.6.4.7). Returns `Fallback`
/// when no formatting element of that name is active, so the caller keeps
/// its ordinary end-tag matching.
enum AdoptionResult {
    Handled,
    Fallback,
}

fn adoption_agency(
    doc: &mut Document,
    sink: &mut Sink,
    stack: &mut Vec<NodeId>,
    afe: &mut Vec<AfeEntry>,
    subject: &str,
) -> AdoptionResult {
    for _ in 0..8 {
        let Some(fe_position) = afe_find_formatting(afe, subject) else {
            return AdoptionResult::Fallback;
        };
        let fe_node = match &afe[fe_position] {
            AfeEntry::Formatting { node, .. } => *node,
            AfeEntry::Marker(_) => unreachable!(),
        };
        let Some(fe_index) = stack.iter().rposition(|&id| id == fe_node) else {
            afe.remove(fe_position);
            return AdoptionResult::Handled;
        };
        if !element_in_scope(doc, stack, fe_index) {
            return AdoptionResult::Handled;
        }
        let mut furthest_index = None;
        for index in fe_index + 1..stack.len() {
            if doc
                .as_element(stack[index])
                .is_some_and(is_special_element)
            {
                furthest_index = Some(index);
                break;
            }
        }
        let Some(furthest_index) = furthest_index else {
            stack.truncate(fe_index);
            if let Some(position) = afe_find_node(afe, fe_node) {
                afe.remove(position);
            }
            return AdoptionResult::Handled;
        };
        if fe_index == 0 {
            return AdoptionResult::Fallback;
        }
        let furthest_block = stack[furthest_index];
        let common_ancestor = stack[fe_index - 1];
        let mut bookmark = fe_position;
        let mut node_index = furthest_index;
        let mut last_node = furthest_block;
        let mut inner = 0usize;
        loop {
            if node_index == 0 {
                break;
            }
            node_index -= 1;
            let node = stack[node_index];
            if node == fe_node {
                break;
            }
            inner += 1;
            if inner > 3
                && let Some(position) = afe_find_node(afe, node)
            {
                afe.remove(position);
                if position < bookmark {
                    bookmark -= 1;
                }
            }
            let Some(position) = afe_find_node(afe, node) else {
                stack.remove(node_index);
                continue;
            };
            let (tag, attrs) = match &afe[position] {
                AfeEntry::Formatting { tag, attrs, .. } => (tag.clone(), attrs.clone()),
                AfeEntry::Marker(_) => unreachable!(),
            };
            let clone = doc.parsed_element(&tag, Namespace::Html, attrs);
            if last_node == furthest_block {
                bookmark = position + 1;
            }
            if let AfeEntry::Formatting { node: slot, .. } = &mut afe[position] {
                *slot = clone;
            }
            stack[node_index] = clone;
            sink.detach(doc, last_node);
            sink.append(doc, clone, last_node);
            last_node = clone;
        }
        sink.detach(doc, last_node);
        if is_table_target_node(doc, common_ancestor) {
            let (parent, before) = foster_location(doc, sink, stack);
            match before {
                Some(reference) => sink.insert_before(doc, parent, last_node, reference),
                None => sink.append(doc, parent, last_node),
            }
        } else {
            sink.append(doc, common_ancestor, last_node);
        }
        let Some(fe_position) = afe_find_node(afe, fe_node) else {
            return AdoptionResult::Handled;
        };
        let (fe_tag, fe_attrs) = match &afe[fe_position] {
            AfeEntry::Formatting { tag, attrs, .. } => (tag.clone(), attrs.clone()),
            AfeEntry::Marker(_) => unreachable!(),
        };
        let new_element = doc.parsed_element(&fe_tag, Namespace::Html, fe_attrs.clone());
        let content = doc.content_target(furthest_block);
        for child in doc.children(content) {
            sink.append(doc, new_element, child);
        }
        sink.append(doc, furthest_block, new_element);
        afe.remove(fe_position);
        if fe_position < bookmark {
            bookmark -= 1;
        }
        let insert_at = bookmark.min(afe.len());
        afe.insert(
            insert_at,
            AfeEntry::Formatting {
                node: new_element,
                tag: fe_tag,
                attrs: fe_attrs,
            },
        );
        if let Some(position) = stack.iter().rposition(|&id| id == fe_node) {
            stack.remove(position);
        }
        let insert_index = stack
            .iter()
            .position(|&id| id == furthest_block)
            .map_or(stack.len(), |index| index + 1);
        stack.insert(insert_index, new_element);
    }
    AdoptionResult::Handled
}

fn apply_implied_parts(
    doc: &mut Document,
    sink: &mut Sink,
    stack: &mut Vec<NodeId>,
    implied: ImpliedTable,
) {
    for (index, tag) in [
        (implied.columns, "colgroup"),
        (implied.section, "tbody"),
    ] {
        if let Some(index) = index {
            let el = doc.create_element(tag, Namespace::Html, Vec::new());
            let parent = stack
                .get(index)
                .copied()
                .unwrap_or_else(|| *stack.last().unwrap());
            sink.append(doc, parent, el);
            stack.push(el);
        }
    }
    if implied.row {
        let tr = doc.create_element("tr", Namespace::Html, Vec::new());
        let parent = *stack.last().unwrap();
        sink.append(doc, parent, tr);
        stack.push(tr);
    }
}

fn template_start_plan(
    doc: &Document,
    stack: &[NodeId],
    template_modes: &[TemplateMode],
    context_template: bool,
    name: &str,
) -> Option<TemplateStartPlan> {
    let (boundary, mode) = {
        let entry = |index: usize| open_tag(doc, stack, index);
        active_template_table_scope(stack.len(), &entry, template_modes, context_template)?
    };
    let entry = |index: usize| open_tag(doc, stack, index);
    Some(template_table_start(name, boundary, stack.len(), mode, &entry))
}

fn template_end_plan(
    doc: &Document,
    stack: &[NodeId],
    template_modes: &[TemplateMode],
    context_template: bool,
    name: &str,
) -> Option<TemplateEndPlan> {
    let (boundary, mode) = {
        let entry = |index: usize| open_tag(doc, stack, index);
        active_template_table_scope(stack.len(), &entry, template_modes, context_template)?
    };
    let entry = |index: usize| open_tag(doc, stack, index);
    Some(template_table_end(
        name,
        boundary,
        stack.len(),
        mode,
        &entry,
    ))
}

fn apply_template_start_plan(
    doc: &mut Document,
    sink: &mut Sink,
    stack: &mut Vec<NodeId>,
    template_modes: &mut [TemplateMode],
    plan: TemplateStartPlan,
) {
    stack.truncate(plan.len);
    apply_implied_parts(doc, sink, stack, plan.implied);
    if let Some(mode) = template_modes.last_mut() {
        *mode = plan.mode;
    }
}

fn current_raw_text_parent(doc: &Document, stack: &[NodeId], scripting: bool) -> bool {
    stack
        .last()
        .and_then(|&id| doc.as_element(id))
        .is_some_and(|el| {
            el.namespace == Namespace::Html
                && (crate::tokenizer::raw_text_element(&el.tag_name)
                    || matches!(el.tag_name.as_str(), "textarea" | "title" | "plaintext")
                    || (el.tag_name == "noscript" && scripting))
        })
}

fn current_adjusted(
    doc: &Document,
    stack: &[NodeId],
    context: Option<FragmentContext<'_>>,
) -> (Namespace, IntegrationPoint) {
    if let Some(el) = stack.last().and_then(|&id| doc.as_element(id)) {
        return (el.namespace, element_integration(el));
    }
    if let Some(ctx) = context {
        return (
            ctx.namespace,
            integration_point(ctx.namespace, ctx.tag_name, ctx.attrs),
        );
    }
    (Namespace::Html, IntegrationPoint::None)
}

fn pop_foreign_boundary(doc: &Document, stack: &mut Vec<NodeId>, min_depth: usize) {
    while stack.len() > min_depth {
        let Some(el) = doc.as_element(stack[stack.len() - 1]) else {
            break;
        };
        if el.namespace == Namespace::Html || element_integration(el).stops_breakout() {
            break;
        }
        stack.pop();
    }
}

fn copy_missing_attrs(doc: &mut Document, target: NodeId, attrs: Vec<(String, String)>) {
    for (k, v) in attrs {
        if doc.get_attribute(target, &k).is_none() {
            doc.set_attribute(target, &k, &v);
        }
    }
}

/// Start tags that "in head" handles: they leave the "in template" mode.
pub(crate) const IN_HEAD_START_TAGS: &[&str] = &[
    "base", "basefont", "bgsound", "link", "meta", "noframes", "script", "style", "template",
    "title",
];

/// "In foreign content": `</br>` and `</p>` pop every MathML or SVG element
/// up to an integration point or HTML content and are reprocessed there
/// (Chrome 159).
fn pop_foreign_for_end_tag(doc: &Document, stack: &mut Vec<NodeId>) {
    while stack.last().and_then(|&id| doc.as_element(id)).is_some_and(|el| {
        el.namespace != Namespace::Html
            && !matches!(
                element_integration(el),
                IntegrationPoint::Html | IntegrationPoint::MathText
            )
    }) {
        stack.pop();
    }
}

/// "Generate implied end tags": the current node is popped while it is one of
/// the elements that an end tag may leave implied, except `except`.
fn generate_implied_end_tags(doc: &Document, stack: &mut Vec<NodeId>, except: Option<&str>) {
    while stack.last().and_then(|&id| doc.as_element(id)).is_some_and(|el| {
        el.namespace == Namespace::Html
            && crate::foreign::IMPLIED_END_TAGS.contains(&el.tag_name.as_str())
            && Some(el.tag_name.as_str()) != except
    }) {
        stack.pop();
    }
}

/// The start tags that look for an open `select` ("in body", Chrome 159): a
/// `select` closes it and is dropped, an `input` closes it and is inserted
/// where the select was, `hr`, `optgroup` and `option` close the implied end
/// tags above it. A fragment whose context element is a `select` drops a
/// `select` start tag. Returns true for a dropped token.
fn select_start_tag(
    doc: &Document,
    stack: &mut Vec<NodeId>,
    name: &str,
    context_select: bool,
) -> bool {
    if !matches!(name, "select" | "input" | "hr" | "optgroup" | "option") {
        return false;
    }
    let open = (1..stack.len())
        .rev()
        .filter_map(|index| open_tag(doc, stack, index).map(|(ns, tag)| (index, ns, tag)));
    let select = crate::foreign::open_select(open);
    match (name, select) {
        ("select", None) => context_select,
        (_, None) => false,
        ("select", Some(index)) => {
            stack.truncate(index);
            true
        }
        ("input", Some(index)) => {
            stack.truncate(index);
            false
        }
        ("option", Some(_)) => {
            generate_implied_end_tags(doc, stack, Some("optgroup"));
            false
        }
        (_, Some(_)) => {
            generate_implied_end_tags(doc, stack, None);
            false
        }
    }
}

/// "In frameset" of a document: the current node is an HTML `frameset`.
fn top_is_frameset(doc: &Document, stack: &[NodeId]) -> bool {
    stack.last().is_some_and(|&id| {
        doc.as_element(id)
            .is_some_and(|el| el.namespace == Namespace::Html && el.tag_name == "frameset")
    })
}

/// "In frameset" of a fragment: the current node is an HTML `frameset`, or
/// the context element is one and nothing is open.
fn fragment_in_frameset(doc: &Document, stack: &[NodeId], context: FragmentContext<'_>) -> bool {
    if stack.len() == 1 {
        return context.namespace == Namespace::Html && context.tag_name == "frameset";
    }
    top_is_frameset(doc, stack)
}

/// True when a template element is open.
fn template_is_open(doc: &Document, stack: &[NodeId]) -> bool {
    stack.iter().any(|&id| doc.template_contents(id).is_some())
}

/// "In foreign content": an end tag pops every foreign element up to its own
/// foreign element of that name; an HTML element in between hands the token
/// to the HTML rules instead (Chrome 159).
fn close_foreign_end_tag(doc: &Document, stack: &mut Vec<NodeId>, tag: &str) -> bool {
    for index in (1..stack.len()).rev() {
        match doc.as_element(stack[index]) {
            Some(el) if el.namespace != Namespace::Html => {
                if el.tag_name == tag {
                    stack.truncate(index);
                    return true;
                }
            }
            _ => return false,
        }
    }
    false
}

/// `</form>` of "in body" without a template on the stack: the form element
/// pointer's element leaves the stack; whatever is open above it stays open.
fn remove_form_from_stack(doc: &Document, stack: &mut Vec<NodeId>, form: NodeId) {
    let Some(index) = stack.iter().rposition(|&id| id == form) else {
        return;
    };
    let open = (1..stack.len())
        .rev()
        .filter_map(|i| open_tag(doc, stack, i).map(|(ns, name)| (i, ns, name)));
    if !crate::foreign::scope_contains(open, index) {
        return;
    }
    generate_implied_end_tags(doc, stack, None);
    if let Some(index) = stack.iter().rposition(|&id| id == form) {
        stack.remove(index);
    }
}

/// True while the tree builder is "in template": the mode of the current
/// template starts with its start tag and ends at the first start tag that
/// "in head" does not handle. Every end tag but `</template>` is ignored
/// there. A fragment whose context element is a template starts in the mode.
fn in_fresh_template(
    doc: &Document,
    stack: &[NodeId],
    template_modes: &[TemplateMode],
    context_template: bool,
) -> bool {
    if template_modes.last() != Some(&TemplateMode::InTemplate) {
        return false;
    }
    if stack.len() == 1 {
        // Only the sentinel is left: the current node is the context element.
        return context_template;
    }
    stack.last().is_some_and(|&id| doc.template_contents(id).is_some())
}

fn pop_if_top(stack: &mut Vec<NodeId>, id: NodeId) {
    if stack.last().copied() == Some(id) {
        stack.pop();
    }
}

fn pop_to_node(stack: &mut Vec<NodeId>, target: NodeId) {
    if let Some(pos) = stack.iter().rposition(|&x| x == target) {
        stack.truncate(pos);
    }
}

/// Whether `body_id` is in scope: no HTML scope marker above it on the stack
/// (`applet`, `caption`, `table`, cells, `object`, `marquee`, `template`,
/// `select`) and no MathML/SVG integration point (Chrome 159).
fn body_in_scope(doc: &Document, stack: &[NodeId], body_id: NodeId) -> bool {
    let Some(pos) = stack.iter().position(|&id| id == body_id) else {
        return false;
    };
    stack[pos + 1..].iter().all(|&id| {
        doc.as_element(id).map_or(true, |el| {
            if el.namespace != Namespace::Html {
                return !matches!(
                    element_integration(el),
                    IntegrationPoint::Html | IntegrationPoint::MathText | IntegrationPoint::SvgOnly
                );
            }
            !matches!(
                el.tag_name.as_str(),
                "applet" | "caption" | "table" | "td" | "th" | "marquee" | "object"
                    | "template" | "select"
            )
        })
    })
}

fn close_matching_tag(
    doc: &Document,
    stack: &mut Vec<NodeId>,
    tag: &str,
    min_depth: usize,
) -> Option<NodeId> {
    let open = (min_depth..stack.len()).rev().filter_map(|index| {
        let el = doc.as_element(stack[index])?;
        Some((index, el.namespace, el.tag_name.as_str()))
    });
    let index = crate::foreign::matching_end_tag(open, tag)?;
    let matched = stack[index];
    stack.truncate(index);
    Some(matched)
}

/// The open element at `index` for `table_context`: a template whose "in
/// template" mode turned into "in body" is the boundary of "in body", where
/// table parts are ignored (Chrome 159).
fn table_entry<'d>(
    doc: &'d Document,
    stack: &[NodeId],
    index: usize,
    context_template: bool,
    template_modes: &[TemplateMode],
) -> Option<(Namespace, &'d str)> {
    let (ns, name) = open_tag(doc, stack, index)?;
    if name == "template" && ns == Namespace::Html {
        // The context element is the first template of a template fragment.
        let mut ordinal = usize::from(context_template);
        for &id in &stack[1..=index] {
            if doc.template_contents(id).is_some() {
                ordinal += 1;
            }
        }
        if !template_modes
            .get(ordinal.wrapping_sub(1))
            .copied()
            .unwrap_or(TemplateMode::InTemplate)
            .takes_table_parts()
        {
            return Some((ns, crate::foreign::TEMPLATE_IN_BODY));
        }
    }
    Some((ns, name))
}

fn open_tag<'d>(
    doc: &'d Document,
    stack: &[NodeId],
    index: usize,
) -> Option<(Namespace, &'d str)> {
    doc.as_element(stack[index]).map(|el| (el.namespace, el.tag_name.as_str()))
}

fn top_is_colgroup(doc: &Document, stack: &[NodeId]) -> bool {
    stack.last().is_some_and(|&id| {
        doc.as_element(id)
            .is_some_and(|el| el.namespace == Namespace::Html && el.tag_name == "colgroup")
    })
}

/// Closes the elements an HTML start tag implies and inserts the table parts
/// it implies (`colgroup`, `tbody`, `tr`) through the active sink.
fn apply_auto_close_rules(
    doc: &mut Document,
    sink: &mut Sink,
    stack: &mut Vec<NodeId>,
    new_tag: &str,
    table: TableContext,
) {
    let (len, implied) =
        auto_close_html(new_tag, 1, stack.len(), |index| open_tag(doc, stack, index), table);
    stack.truncate(len);
    apply_implied_parts(doc, sink, stack, implied);
}
