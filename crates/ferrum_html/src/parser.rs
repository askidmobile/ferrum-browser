//! Error-tolerant HTML5 Tree Builder supporting implicit `<html>`/`<head>`/`<body>`,
//! optional auto-closing tags, void elements, `<svg>` foreign content, and fragment parsing.

use crate::dom::{is_void_element, Document, ElementData, Namespace, NodeId, NodeKind};
use crate::foreign::{
    element_integration, html_start_tag_namespace, integration_point, is_leaf_element,
    start_tag_rule, IntegrationPoint, StartTagRule, MAX_DOM_DEPTH,
};
use crate::tokenizer::{tokenize_with_context, tokenize_with_script_offsets, HtmlToken};

const P_CLOSERS: &[&str] = &[
    "address", "article", "aside", "blockquote", "details", "div", "dl", "fieldset",
    "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header",
    "hgroup", "hr", "main", "menu", "nav", "ol", "p", "pre", "section", "table", "ul",
];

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
            tag_name: &el.tag_name,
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
    build_inert_html(&mut doc, root, source);
    doc
}

/// DOMParser creates a separate inert document in the calling arena. The
/// main tree is never used as a temporary parent, and moving any returned
/// node into it still goes through ordinary adoption and connection steps.
pub fn parse_inert_subdocument(doc: &mut Document, source: &str) -> NodeId {
    let root = doc.alloc_node(NodeKind::Document);
    build_inert_html(doc, root, source);
    root
}

fn build_inert_html(doc: &mut Document, root: NodeId, source: &str) {
    // Keep offsets from the tokenizer: searching for script text is ambiguous
    // with repeated scripts, comments and escaped markup. Scan each byte once.
    let mut positions = std::collections::HashMap::new();
    let (mut offset, mut line, mut column) = (0, 1u32, 1u32);
    let (tokens, unterminated) = tokenize_with_script_offsets(source, Namespace::Html, |index, end| {
        let mut cr = false;
        for ch in source[offset..end].chars() {
            match ch {
                '\n' if cr => {}
                '\r' | '\n' => {
                    line += 1;
                    column = 1;
                }
                _ => column += ch.len_utf16() as u32,
            }
            cr = ch == '\r';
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
    let mut in_head = true;
    let mut body_opened = false;
    let mut initial = true;

    for (index, tok) in tokens.into_iter().enumerate() {
        // Only a leading declaration can set the document mode. Whitespace
        // and comments do not end the initial insertion mode.
        if initial {
            match &tok {
                HtmlToken::Comment(_) => {}
                HtmlToken::Text(t) if t.trim_ascii().is_empty() => continue,
                _ => {
                    initial = false;
                    if let HtmlToken::Doctype(data) = tok {
                        let dt = doc.alloc_node(NodeKind::Doctype(data));
                        doc.append_child(root, dt);
                        continue;
                    }
                }
            }
        }
        match tok {
            HtmlToken::Doctype(_) => continue,
            HtmlToken::Comment(c) => {
                let cid = doc.alloc_node(NodeKind::Comment(c));
                let parent = *open_stack.last().unwrap_or(&body_id);
                doc.append_from_parser(parent, cid);
            }
            HtmlToken::Text(t) => {
                if t.trim().is_empty() && open_stack.len() <= 1 {
                    continue;
                }
                if in_head && open_stack.last().copied() == Some(head_id) && !t.trim().is_empty() {
                    pop_if_top(&mut open_stack, head_id);
                    in_head = false;
                }
                if !in_head && open_stack.len() == 1 {
                    open_stack.push(body_id);
                    body_opened = true;
                }
                let parent = *open_stack.last().unwrap_or(&body_id);
                let tid = doc.alloc_node(NodeKind::Text(t));
                doc.append_from_parser(parent, tid);
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            } => {
                let in_template = open_stack.iter().rev().any(|&id| doc.template_contents(id).is_some());
                if in_template && matches!(name.as_str(),"html" | "head" | "body"){continue;}
                if name == "html" {
                    copy_missing_attrs(doc, html_id, attrs);
                    continue;
                }
                if name == "head" {
                    copy_missing_attrs(doc, head_id, attrs);
                    if !body_opened && !open_stack.contains(&head_id) {
                        open_stack.push(head_id);
                        in_head = true;
                    }
                    continue;
                }
                if name == "body" {
                    copy_missing_attrs(doc, body_id, attrs);
                    while open_stack.len() > 1 {
                        open_stack.pop();
                    }
                    open_stack.push(body_id);
                    in_head = false;
                    body_opened = true;
                    continue;
                }

                let (current_ns, current_integration) = current_adjusted(doc, &open_stack, None);
                let mut rule =
                    start_tag_rule(current_ns, current_integration, &name, &attrs);
                if rule == StartTagRule::Breakout {
                    pop_foreign_boundary(doc, &mut open_stack, 1);
                    rule = StartTagRule::Html;
                }

                if rule == StartTagRule::Html {
                    // "in body": a `frame` start tag outside a frameset is an
                    // ignored parse error (Chrome 159: `<body><frame>x</frame>y`
                    // gives `xy`).
                    if name == "frame"
                        && !open_stack.iter().rev().any(|&id| {
                            doc.as_element(id).is_some_and(|e| e.tag_name == "frameset")
                        })
                    {
                        continue;
                    }

                    if !in_template && in_head {
                        let allowed_in_head = HEAD_ONLY_TAGS.contains(&name.as_str())
                            || matches!(name.as_str(), "style" | "script" | "noscript" | "noframes" | "template");
                        if allowed_in_head {
                            if !open_stack.contains(&head_id) {
                                open_stack.push(head_id);
                            }
                        } else {
                            pop_to_node(&mut open_stack, head_id);
                            in_head = false;
                            if !open_stack.contains(&body_id) {
                                open_stack.push(body_id);
                            }
                            body_opened = true;
                        }
                    } else if !in_template && !open_stack.contains(&body_id) {
                        if HEAD_ONLY_TAGS.contains(&name.as_str()) {
                            let el = doc.create_element(&name, Namespace::Html, attrs);
                            doc.append_child(head_id, el);
                            if unterminated == Some(index)
                                && let Some(fields) = doc.as_element_mut(el)
                            {
                                fields.raw_text_unterminated = true;
                            }
                            if !is_void_element(&name) && !self_closing {
                                open_stack.push(el);
                            }
                            continue;
                        }
                        open_stack.push(body_id);
                        body_opened = true;
                    }

                    apply_auto_close_rules(doc, &mut open_stack, &name);
                }

                let elem_ns = if rule == StartTagRule::Html {
                    html_start_tag_namespace(&name)
                } else {
                    current_ns
                };

                let parent = *open_stack.last().unwrap_or(&body_id);
                let el_id = doc.parsed_element(&name, elem_ns, attrs);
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
                doc.append_from_parser(parent, el_id);
                if name == "textarea" && !in_template {
                    textareas.push(el_id);
                }

                let is_leaf = is_leaf_element(elem_ns, &name, self_closing);
                if !is_leaf && open_stack.len() < MAX_DOM_DEPTH {
                    open_stack.push(el_id);
                }
            }
            HtmlToken::EndTag(name) => {
                if name == "head" && !open_stack.iter().any(|&id|doc.template_contents(id).is_some()) {
                    pop_to_node(&mut open_stack, head_id);
                    in_head = false;
                    continue;
                }
                if name == "body" || name == "html" {
                    continue;
                }
                if is_void_element(&name) {
                    if name == "br" {
                        let parent = *open_stack.last().unwrap_or(&body_id);
                        let br = doc.create_element("br", Namespace::Html, Vec::new());
                        doc.append_from_parser(parent, br);
                    }
                    continue;
                }
                let closed = close_matching_tag(doc, &mut open_stack, &name, 1);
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
    for nid in textareas {
        let txt = doc.text_content(nid);
        if let Some(el) = doc.as_element_mut(nid) {
            el.input_value = txt;
        }
    }
}

/// Parses an HTML/SVG/MathML fragment with a namespace-only context.
pub fn parse_fragment(source: &str, context_ns: Namespace) -> Document {
    parse_fragment_with_context(source, FragmentContext::new(context_ns))
}

/// Parses a fragment with the full context element, so HTML integration
/// points behave the same as during document parsing.
pub fn parse_fragment_with_context(source: &str, context: FragmentContext<'_>) -> Document {
    let mut doc = Document::new();
    for child in fragment_roots(&mut doc, source, context) {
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
) -> Vec<NodeId> {
    let (tokens, _) = tokenize_with_context(source, context, |_, _| {});
    let mut roots = Vec::new();
    let mut open_stack: Vec<NodeId> = vec![doc.root()];
    let mut append = |doc: &mut Document, parent, child| {
        if parent == doc.root() {
            roots.push(child);
        } else {
            doc.append_from_parser(parent, child);
        }
    };

    for tok in tokens {
        match tok {
            HtmlToken::Doctype(_) => {}
            HtmlToken::Comment(c) => {
                let cid = doc.alloc_node(NodeKind::Comment(c));
                let parent = *open_stack.last().unwrap();
                append(doc, parent, cid);
            }
            HtmlToken::Text(t) => {
                let tid = doc.alloc_node(NodeKind::Text(t));
                let parent = *open_stack.last().unwrap();
                append(doc, parent, tid);
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            } => {
                let (adjusted_ns, adjusted_integration) =
                    current_adjusted(doc, &open_stack, Some(context));
                let mut rule =
                    start_tag_rule(adjusted_ns, adjusted_integration, &name, &attrs);
                if rule == StartTagRule::Breakout {
                    pop_foreign_boundary(doc, &mut open_stack, 1);
                    rule = StartTagRule::Html;
                }
                let elem_ns = if rule == StartTagRule::Html {
                    apply_auto_close_rules(doc, &mut open_stack, &name);
                    html_start_tag_namespace(&name)
                } else {
                    adjusted_ns
                };
                let parent = *open_stack.last().unwrap();
                let el = doc.parsed_element(&name, elem_ns, attrs);
                append(doc, parent, el);

                let is_leaf = is_leaf_element(elem_ns, &name, self_closing);
                if !is_leaf && open_stack.len() < MAX_DOM_DEPTH {
                    open_stack.push(el);
                }
            }
            HtmlToken::EndTag(name) => {
                let _ = close_matching_tag(doc, &mut open_stack, &name, 1);
            }
        }
    }

    roots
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

fn close_matching_tag(
    doc: &Document,
    stack: &mut Vec<NodeId>,
    tag: &str,
    min_depth: usize,
) -> Option<NodeId> {
    for idx in (min_depth..stack.len()).rev() {
        if let Some(el) = doc.as_element(stack[idx]) {
            if el.tag_name == tag {
                let matched = stack[idx];
                stack.truncate(idx);
                return Some(matched);
            }
            // Don't cross table / html boundaries accidentally
            if matches!(el.tag_name.as_str(), "template" | "table" | "body" | "html") && tag != "template" {
                break;
            }
        }
    }
    None
}

// HTML children at an integration point have their own scope: an implied
// end tag must not remove an ancestor outside the foreign subtree.
fn auto_close_boundary(doc: &Document, id: NodeId) -> bool {
    doc.as_element(id).is_none_or(|el| {
        el.namespace != Namespace::Html || el.tag_name == "template"
    })
}

fn apply_auto_close_rules(doc: &mut Document, stack: &mut Vec<NodeId>, new_tag: &str) {
    if P_CLOSERS.contains(&new_tag) {
        for idx in (1..stack.len()).rev() {
            if auto_close_boundary(doc, stack[idx]) {
                break;
            }
            if let Some(el) = doc.as_element(stack[idx]) {
                if el.tag_name == "p" {
                    stack.truncate(idx);
                    break;
                }
                if matches!(
                    el.tag_name.as_str(),
                    "div" | "section" | "article" | "td" | "th" | "li" | "blockquote" | "body"
                ) {
                    break;
                }
            }
        }
    }

    match new_tag {
        "li" => {
            for idx in (1..stack.len()).rev() {
                if auto_close_boundary(doc, stack[idx]) {
                    break;
                }
                if let Some(el) = doc.as_element(stack[idx]) {
                    if el.tag_name == "li" {
                        stack.truncate(idx);
                        break;
                    }
                    if matches!(el.tag_name.as_str(), "ul" | "ol" | "menu") {
                        break;
                    }
                }
            }
        }
        "dt" | "dd" => {
            for idx in (1..stack.len()).rev() {
                if auto_close_boundary(doc, stack[idx]) {
                    break;
                }
                if let Some(el) = doc.as_element(stack[idx]) {
                    if el.tag_name == "dt" || el.tag_name == "dd" {
                        stack.truncate(idx);
                        break;
                    }
                    if el.tag_name == "dl" {
                        break;
                    }
                }
            }
        }
        "option" => {
            if let Some(&top) = stack.last() {
                if doc.as_element(top).map(|e| e.tag_name.as_str()) == Some("option") {
                    stack.pop();
                }
            }
        }
        "tr" => {
            for idx in (1..stack.len()).rev() {
                if auto_close_boundary(doc, stack[idx]) {
                    break;
                }
                if let Some(el) = doc.as_element(stack[idx]) {
                    if matches!(el.tag_name.as_str(), "tr" | "td" | "th") {
                        stack.truncate(idx);
                    } else if matches!(
                        el.tag_name.as_str(),
                        "tbody" | "thead" | "tfoot" | "table"
                    ) {
                        if el.tag_name == "table" {
                            let tbody = doc.create_element("tbody", Namespace::Html, Vec::new());
                            doc.append_child(stack[idx], tbody);
                            stack.push(tbody);
                        }
                        break;
                    }
                }
            }
        }
        "td" | "th" => {
            for idx in (1..stack.len()).rev() {
                if auto_close_boundary(doc, stack[idx]) {
                    break;
                }
                if let Some(el) = doc.as_element(stack[idx]) {
                    if el.tag_name == "td" || el.tag_name == "th" {
                        stack.truncate(idx);
                    } else if el.tag_name == "tr" {
                        break;
                    } else if matches!(
                        el.tag_name.as_str(),
                        "tbody" | "thead" | "tfoot" | "table"
                    ) {
                        let parent_id = if el.tag_name == "table" {
                            let tb = doc.create_element("tbody", Namespace::Html, Vec::new());
                            doc.append_child(stack[idx], tb);
                            stack.push(tb);
                            tb
                        } else {
                            stack[idx]
                        };
                        let tr = doc.create_element("tr", Namespace::Html, Vec::new());
                        doc.append_child(parent_id, tr);
                        stack.push(tr);
                        break;
                    }
                }
            }
        }
        "thead" | "tbody" | "tfoot" => {
            for idx in (1..stack.len()).rev() {
                if auto_close_boundary(doc, stack[idx]) {
                    break;
                }
                if let Some(el) = doc.as_element(stack[idx]) {
                    if matches!(
                        el.tag_name.as_str(),
                        "tr" | "td" | "th" | "thead" | "tbody" | "tfoot"
                    ) {
                        stack.truncate(idx);
                    } else if el.tag_name == "table" {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}
