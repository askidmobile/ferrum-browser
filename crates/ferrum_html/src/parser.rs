//! Error-tolerant HTML5 Tree Builder supporting implicit `<html>`/`<head>`/`<body>`,
//! optional auto-closing tags, void elements, `<svg>` foreign content, and fragment parsing.

use crate::dom::{is_void_element, Document, Namespace, NodeId};
use crate::tokenizer::{tokenize_html, HtmlToken};

const P_CLOSERS: &[&str] = &[
    "address", "article", "aside", "blockquote", "details", "div", "dl", "fieldset",
    "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header",
    "hgroup", "hr", "main", "menu", "nav", "ol", "p", "pre", "section", "table", "ul",
];

const MAX_DOM_DEPTH: usize = 512;

const HEAD_ONLY_TAGS: &[&str] = &["base", "link", "meta", "title"];

pub fn parse_html(source: &str) -> Document {
    let mut doc=parse_inert_html(source);
    doc.materialize_declarative(doc.root());
    doc
}

pub fn parse_inert_html(source: &str) -> Document {
    let tokens = tokenize_html(source);
    let mut doc = Document::new();

    let html_id = doc.create_element("html", Namespace::Html, Vec::new());
    let head_id = doc.create_element("head", Namespace::Html, Vec::new());
    let body_id = doc.create_element("body", Namespace::Html, Vec::new());
    doc.append_child(doc.root(), html_id);
    doc.append_child(html_id, head_id);
    doc.append_child(html_id, body_id);

    let mut open_stack: Vec<NodeId> = vec![html_id];
    let mut in_head = true;
    let mut body_opened = false;

    for tok in tokens {
        match tok {
            HtmlToken::Doctype(d) => {
                let (name, public_id, system_id) = crate::dom::parse_doctype_raw(&d);
                let dt = doc.alloc_node(crate::dom::NodeKind::Doctype {
                    name,
                    public_id,
                    system_id,
                });
                doc.insert_before(doc.root(), dt, Some(html_id));
            }
            HtmlToken::Comment(c) => {
                let cid = doc.create_comment(&c);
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
                let tid = doc.create_text(&t);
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
                    copy_missing_attrs(&mut doc, html_id, attrs);
                    continue;
                }
                if name == "head" {
                    copy_missing_attrs(&mut doc, head_id, attrs);
                    if !body_opened && !open_stack.contains(&head_id) {
                        open_stack.push(head_id);
                        in_head = true;
                    }
                    continue;
                }
                if name == "body" {
                    copy_missing_attrs(&mut doc, body_id, attrs);
                    while open_stack.len() > 1 {
                        open_stack.pop();
                    }
                    open_stack.push(body_id);
                    in_head = false;
                    body_opened = true;
                    continue;
                }

                let current_ns = current_namespace(&doc, &open_stack, Namespace::Html);

                if current_ns == Namespace::Html {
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
                            if !is_void_element(&name) && !self_closing {
                                open_stack.push(el);
                            }
                            continue;
                        }
                        open_stack.push(body_id);
                        body_opened = true;
                    }

                    apply_auto_close_rules(&mut doc, &mut open_stack, &name);
                }

                let elem_ns = if name == "svg" || current_ns == Namespace::Svg {
                    Namespace::Svg
                } else {
                    Namespace::Html
                };

                let parent = *open_stack.last().unwrap_or(&body_id);
                let el_id = doc.create_element(&name, elem_ns, attrs);
                doc.append_from_parser(parent, el_id);

                let is_leaf = if elem_ns == Namespace::Html {
                    is_void_element(&name) || (self_closing && name == "svg")
                } else {
                    self_closing
                };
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
                close_matching_tag(&doc, &mut open_stack, &name, 1);
            }
        }
    }

    // Sync `<textarea>` initial `input_value` from parsed text child
    let all_nodes = doc.descendants(doc.root());
    for nid in all_nodes {
        let is_textarea = doc
            .as_element(nid)
            .map(|e| e.tag_name == "textarea")
            .unwrap_or(false);
        if is_textarea {
            let txt = doc.text_content(nid);
            if let Some(el) = doc.as_element_mut(nid) {
                el.input_value = txt;
            }
        }
    }

    doc
}

/// Parses an HTML/SVG fragment (used by `element.innerHTML = "..."`).
pub fn parse_fragment(source: &str, context_ns: Namespace) -> Document {
    let tokens = tokenize_html(source);
    let mut doc = Document::new();
    let mut open_stack: Vec<NodeId> = vec![doc.root()];

    for tok in tokens {
        match tok {
            HtmlToken::Doctype(_) => {}
            HtmlToken::Comment(c) => {
                let cid = doc.create_comment(&c);
                let parent = *open_stack.last().unwrap();
                doc.append_from_parser(parent, cid);
            }
            HtmlToken::Text(t) => {
                let tid = doc.create_text(&t);
                let parent = *open_stack.last().unwrap();
                doc.append_from_parser(parent, tid);
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            } => {
                let current_ns = current_namespace(&doc, &open_stack, context_ns);
                if current_ns == Namespace::Html {
                    apply_auto_close_rules(&mut doc, &mut open_stack, &name);
                }
                let elem_ns = if name == "svg" || current_ns == Namespace::Svg {
                    Namespace::Svg
                } else {
                    Namespace::Html
                };
                let parent = *open_stack.last().unwrap();
                let el = doc.create_element(&name, elem_ns, attrs);
                doc.append_from_parser(parent, el);

                let is_leaf = if elem_ns == Namespace::Html {
                    is_void_element(&name)
                } else {
                    self_closing
                };
                if !is_leaf && open_stack.len() < MAX_DOM_DEPTH {
                    open_stack.push(el);
                }
            }
            HtmlToken::EndTag(name) => {
                close_matching_tag(&doc, &mut open_stack, &name, 1);
            }
        }
    }

    doc
}

fn current_namespace(doc: &Document, stack: &[NodeId], default_ns: Namespace) -> Namespace {
    for &id in stack.iter().rev() {
        if let Some(el) = doc.as_element(id) {
            return el.namespace;
        }
    }
    default_ns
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

fn close_matching_tag(doc: &Document, stack: &mut Vec<NodeId>, tag: &str, min_depth: usize) {
    for idx in (min_depth..stack.len()).rev() {
        if let Some(el) = doc.as_element(stack[idx]) {
            if el.tag_name == tag {
                stack.truncate(idx);
                return;
            }
            // Don't cross table / html boundaries accidentally
            if matches!(el.tag_name.as_str(), "template" | "table" | "body" | "html") && tag != "template" {
                break;
            }
        }
    }
}

fn apply_auto_close_rules(doc: &mut Document, stack: &mut Vec<NodeId>, new_tag: &str) {
    if P_CLOSERS.contains(&new_tag) {
        for idx in (1..stack.len()).rev() {
            if doc.template_contents(stack[idx]).is_some() {break;}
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
            if doc.template_contents(stack[idx]).is_some() {break;}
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
            if doc.template_contents(stack[idx]).is_some() {break;}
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
            if doc.template_contents(stack[idx]).is_some() {break;}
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
            if doc.template_contents(stack[idx]).is_some() {break;}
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
            if doc.template_contents(stack[idx]).is_some() {break;}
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
