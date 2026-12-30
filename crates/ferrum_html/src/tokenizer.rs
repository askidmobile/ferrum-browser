//! HTML5 streaming tokenizer handling start/end tags, attributes, comments, doctypes,
//! CDATA, and raw text elements (`<script>`, `<style>`, `<textarea>`, `<title>`).

use std::borrow::Cow;

use crate::dom::{is_void_element, Namespace};
use crate::entities::decode_entities;
use crate::foreign::{
    active_template_table_scope, html_start_tag_namespace, integration_point, is_leaf_element,
    start_tag_rule, table_context, template_table_end, template_table_start, IntegrationPoint,
    StartTagRule, TemplateMode, TABLE_PARTS, MAX_DOM_DEPTH,
};
use crate::parser::FragmentContext;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlToken {
    Doctype(Box<crate::dom::DoctypeData>),
    StartTag {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    EndTag(String),
    Text(String),
    Comment(String),
    /// `<?target data>`: Chrome 159 creates a ProcessingInstruction node for
    /// a target of ASCII letters, digits, `-` and `_` (starting with a letter
    /// or `_`), except the reserved `xml` and `xml-stylesheet`; anything else
    /// and an unfinished tag at EOF stay a bogus comment or are dropped.
    ProcessingInstruction { target: String, data: String },
}

pub(crate) fn raw_text_element(name: &str) -> bool {
    matches!(name, "script" | "style" | "xmp" | "noembed" | "noframes" | "iframe")
}

/// HTML whitespace of the tokenizer: space, tab, LF, FF, CR.
fn is_html_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
}

fn comment_data(raw: &str) -> String {
    if raw.contains('\0') {
        raw.replace('\0', "\u{FFFD}")
    } else {
        raw.to_owned()
    }
}

/// Open elements, innermost last, mirroring the stack of the tree builders so
/// that namespace-dependent tokenization sees the same current node: an end
/// tag that closes an HTML ancestor (`<div><svg></div>`) leaves foreign
/// content in both. Index 0 is a sentinel that input never pops: the
/// document's `html`/`body` or the fragment's context element.
struct OpenElement<'a> {
    /// `None` for the sentinel. Lower-case names borrow the input.
    name: Option<Cow<'a, str>>,
    ns: Namespace,
    integration: IntegrationPoint,
    /// Identity of an HTML `form` for the form element pointer; 0 otherwise.
    form_id: u32,
}

fn current_start_tag_rule(
    stack: &[OpenElement],
    name: &str,
    attrs: &[(String, String)],
) -> StartTagRule {
    match stack.last() {
        Some(top) => start_tag_rule(top.ns, top.integration, name, attrs),
        None => StartTagRule::Html,
    }
}

/// True when the adjusted current node is outside the HTML namespace: a
/// `<![CDATA[` section is allowed only there.
fn in_foreign_context(stack: &[OpenElement]) -> bool {
    stack.last().is_some_and(|top| top.ns != Namespace::Html)
}

/// Whether the template at `index` still takes table parts: "in template"
/// turns into "in body" at its first start tag that neither "in head" nor a
/// table part handles (Chrome 159). The context template of a fragment has
/// the first slot of `template_modes`, like in the tree builders.
fn template_takes_parts(
    stack: &[OpenElement],
    index: usize,
    template_modes: &[TemplateMode],
    context_template: bool,
) -> bool {
    let ordinal = usize::from(context_template)
        + stack[..=index]
            .iter()
            .filter(|open| open.ns == Namespace::Html && open.name.as_deref() == Some("template"))
            .count();
    template_modes
        .get(ordinal.wrapping_sub(1))
        .copied()
        .unwrap_or(TemplateMode::InTemplate)
        .takes_table_parts()
}

fn push_implied_element<'a>(stack: &mut Vec<OpenElement<'a>>, tag: &'static str) {
    stack.push(OpenElement {
        name: Some(Cow::Borrowed(tag)),
        ns: Namespace::Html,
        integration: IntegrationPoint::None,
        form_id: 0,
    });
}

/// True when an HTML `template` is open: a foreign element of that name is
/// not a template element.
fn has_open_template(stack: &[OpenElement]) -> bool {
    stack
        .iter()
        .any(|open| open.ns == Namespace::Html && open.name.as_deref() == Some("template"))
}

/// "In frameset": the current node is an HTML `frameset`, or the context
/// element of a fragment is one.
fn in_frameset(stack: &[OpenElement], context_tag: &str) -> bool {
    stack.last().is_some_and(|top| {
        (top.name.is_none() && context_tag == "frameset")
            || (top.ns == Namespace::Html && top.name.as_deref() == Some("frameset"))
    })
}

/// A table start tag ignored by the fragment builder in a table context
/// (no open table part, foreign element, select or template above it).
fn fragment_context_ignores_table(stack: &[OpenElement], context_tag: &str) -> bool {
    if !matches!(
        context_tag,
        "table" | "tbody" | "thead" | "tfoot" | "tr" | "colgroup"
    ) {
        return false;
    }
    !stack.iter().skip(1).any(|open| {
        open.ns != Namespace::Html
            || matches!(
                open.name.as_deref(),
                Some(
                    "select"
                        | "template"
                        | "table"
                        | "tbody"
                        | "thead"
                        | "tfoot"
                        | "tr"
                        | "td"
                        | "th"
                )
            )
    })
}

fn open_start_tag<'a>(
    stack: &mut Vec<OpenElement<'a>>,
    name: &str,
    raw: &'a str,
    attrs: &[(String, String)],
    self_closing: bool,
    context_tag: &str,
    document: bool,
    frameset_ok: &mut bool,
    body_open: &mut bool,
    after_frameset: &mut bool,
    form_pointer: &mut Option<u32>,
    next_form_id: &mut u32,
    template_modes: &mut Vec<TemplateMode>,
    head_closed: bool,
) {
    // "After frameset": a document whose frameset is closed takes no start
    // tag but `noframes` (`html` only merges its attributes).
    if *after_frameset && !matches!(name, "noframes" | "html") {
        return;
    }
    // "In template" ends at the first start tag that "in head" does not
    // handle, as in the tree builders.
    if let Some(mode) = template_modes.last_mut() {
        *mode = (*mode).after_in_template_start(
            name,
            crate::parser::IN_HEAD_START_TAGS.contains(&name),
        );
    }
    let mut rule = current_start_tag_rule(stack, name, attrs);
    if rule == StartTagRule::Breakout {
        while stack.last().is_some_and(|top| {
            top.name.is_some() && top.ns != Namespace::Html && !top.integration.stops_breakout()
        }) {
            stack.pop();
        }
        rule = StartTagRule::Html;
    }
    // Only start tags the HTML rules handle change the body and frameset-ok
    // state of a document (Chrome 159: a foreign `textarea` does not).
    if rule == StartTagRule::Html {
        let template_open = has_open_template(stack);
        // The body of a document opens at the first start tag that "in head"
        // does not handle outside a template, and at a `body` tag. A `noscript`
        // of the head is raw text and stays a head tag; after `</head>` it
        // starts the body (Chrome 159).
        let head_noscript = name == "noscript" && !head_closed;
        if document
            && !matches!(name, "html" | "head" | "frameset")
            && !head_noscript
            && !crate::parser::IN_HEAD_START_TAGS.contains(&name)
            && !template_open
        {
            *body_open = true;
        }
        // The frameset-ok flag falls at the start tags the HTML rules name, and
        // at a `template` in the body; tokens inside template contents leave it
        // (Chrome 159).
        if document
            && !template_open
            && (crate::foreign::clears_frameset_ok(name, attrs)
                || (name == "template" && *body_open))
        {
            *frameset_ok = false;
        }
    }
    // The document builder only merges `html`/`head`/`body` attributes and a
    // fragment drops the tags; none of them opens an element.
    if matches!(name, "html" | "head" | "body") {
        return;
    }
    // A fragment whose context is a `colgroup` takes only `col` and the
    // template head tag; everything else is dropped (Chrome 159).
    if !document
        && context_tag == "colgroup"
        && stack.len() == 1
        && !matches!(name, "col" | "template")
    {
        return;
    }
    if rule == StartTagRule::Html
        && !document
        && name == "table"
        && fragment_context_ignores_table(stack, context_tag)
    {
        return;
    }
    // "In body": a nested `form` is ignored unless a template is open, before
    // any implied end tag; the form element pointer stays with the open one.
    if rule == StartTagRule::Html
        && name == "form"
        && form_pointer.is_some()
        && !has_open_template(stack)
    {
        return;
    }
    // "In frameset" takes `frame`, `frameset` and `noframes`; anywhere else
    // a `frame` needs a frameset. A document takes a `frameset` before its
    // body opens, and after it only while the frameset-ok flag stands; a
    // template never does (Chrome 159).
    if rule == StartTagRule::Html {
        if in_frameset(stack, context_tag) {
            if !matches!(name, "frame" | "frameset" | "noframes") {
                return;
            }
            if name == "frameset" {
                *frameset_ok = false;
            }
        } else if name == "frame" {
            return;
        } else if name == "frameset" {
            if !document || !(*frameset_ok || !*body_open) || has_open_template(stack) {
                return;
            }
            // The tree builder drops every element the replaced body left
            // open, below the new frameset (Chrome 159).
            stack.truncate(1);
        }
    }
    // The `select` rules of the tree builders (Chrome 159): a fragment of
    // a `select` drops the tag, and with a `select` in scope `select` and
    // `input` close it while `hr`, `optgroup` and `option` close the implied
    // end tags above it.
    if rule == StartTagRule::Html {
        if name == "select" && !document && context_tag == "select" {
            return;
        }
        if matches!(name, "select" | "input" | "hr" | "optgroup" | "option")
            && let Some(index) = crate::foreign::open_select(open_entries(stack))
        {
            match name {
                "select" => {
                    stack.truncate(index);
                    return;
                }
                "input" => stack.truncate(index),
                "option" => generate_implied_end_tags(stack, Some("optgroup")),
                _ => generate_implied_end_tags(stack, None),
            }
        }
    }
    // Mirror the template table modes of the tree builders: close sections
    // and cells, imply `colgroup`/`tbody`/`tr`, and drop ignored table parts
    // before the ordinary stack logic sees the token (Chrome 159).
    let context_template = context_tag == "template";
    let mut template_handled = false;
    if rule == StartTagRule::Html {
        let plan = {
            let raw_entry = |index: usize| {
                stack.get(index).and_then(|open| {
                    open.name.as_deref().map(|name| (open.ns, name))
                })
            };
            active_template_table_scope(
                stack.len(),
                &raw_entry,
                template_modes.as_slice(),
                context_template,
            )
            .map(|(boundary, mode)| {
                template_table_start(name, boundary, stack.len(), mode, &raw_entry)
            })
        };
        if let Some(plan) = plan {
            stack.truncate(plan.len);
            if plan.implied.columns.is_some() {
                push_implied_element(stack, "colgroup");
            }
            if plan.implied.section.is_some() {
                push_implied_element(stack, "tbody");
            }
            if plan.implied.row {
                push_implied_element(stack, "tr");
            }
            if let Some(slot) = template_modes.last_mut() {
                *slot = plan.mode;
            }
            if plan.ignore {
                return;
            }
            template_handled = plan.handled;
        }
    }
    let ns = match rule {
        StartTagRule::Html => html_start_tag_namespace(name),
        StartTagRule::Foreign => match stack.last() {
            Some(top) => top.ns,
            None => return,
        },
        StartTagRule::Breakout => unreachable!(),
    };
    let entry = |index: usize| {
        stack.get(index).and_then(|open| {
            open.name.as_deref().map(|name| {
                // A template whose mode turned into "in body" is no table context.
                let name = if name == "template"
                    && open.ns == Namespace::Html
                    && !template_takes_parts(
                        stack,
                        index,
                        template_modes.as_slice(),
                        context_tag == "template",
                    )
                {
                    crate::foreign::TEMPLATE_IN_BODY
                } else {
                    name
                };
                (open.ns, name)
            })
        })
    };
    if rule == StartTagRule::Html && !template_handled {
        // Below index 1 sits the sentinel: the context of a fragment, nothing
        // that decides for a document. A template context stops being one
        // once its mode turns into "in body" (Chrome 159).
        let fallback_context = if context_tag == "template"
            && template_modes.first() == Some(&TemplateMode::InBody)
        {
            ""
        } else {
            context_tag
        };
        let table = table_context(1, stack.len(), entry, Some(fallback_context));
        // Mirror the tree builders: Chrome ignores a table part without a
        // table; it never opens an element.
        if TABLE_PARTS.contains(&name) && !table.takes(name) {
            return;
        }
        // Implied end tags and table parts of the tree builders: the same
        // elements have to stay open here as there. Auto-closure needs the
        // real element names, so a template is a boundary even after its
        // table-context lookup name changed (Chrome 159).
        let (len, implied) = crate::foreign::auto_close_html(
            name,
            1,
            stack.len(),
            |index| {
                stack.get(index).and_then(|open| {
                    open.name.as_deref().map(|name| (open.ns, name))
                })
            },
            table,
        );
        stack.truncate(len);
        for part in [
            (implied.columns.is_some(), "colgroup"),
            (implied.section.is_some(), "tbody"),
            (implied.row, "tr"),
        ] {
            if part.0 {
                push_implied_element(stack, part.1);
            }
        }
    }
    // A document's stack adds the implicit html and body elements the builder
    // keeps open (the tokenizer has one sentinel for them, Chrome 159).
    let depth = stack.len() + usize::from(document);
    if is_leaf_element(ns, name, self_closing) || depth >= MAX_DOM_DEPTH {
        return;
    }
    // The form element pointer moves to a new `form` outside a template, as
    // in the tree builders.
    let mut form_id = 0;
    if name == "form" && ns == Namespace::Html {
        form_id = *next_form_id;
        *next_form_id += 1;
        if !has_open_template(stack) {
            *form_pointer = Some(form_id);
        }
    }
    if name == "template" && ns == Namespace::Html {
        template_modes.push(TemplateMode::InTemplate);
    }
    stack.push(OpenElement {
        name: Some(if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(name.to_owned())
        } else {
            Cow::Borrowed(raw)
        }),
        ns,
        integration: if ns == Namespace::Svg {
            integration_point(ns, &crate::dom::canonical_svg_tag(name), attrs)
        } else {
            integration_point(ns, name, attrs)
        },
        form_id,
    });
}

/// The open elements of `stack`, innermost first, up to the sentinel.
fn open_entries<'s, 'c>(
    stack: &'s [OpenElement<'c>],
) -> impl Iterator<Item = (usize, Namespace, &'s str)> + Clone {
    stack
        .iter()
        .enumerate()
        .rev()
        .map_while(|(index, entry)| Some((index, entry.ns, entry.name.as_deref()?)))
}

/// "Generate implied end tags" on the tokenizer's stack: the current node
/// leaves while it is one of the implied elements, except `except`.
fn generate_implied_end_tags(stack: &mut Vec<OpenElement>, except: Option<&str>) {
    while stack.last().is_some_and(|top| {
        top.ns == Namespace::Html
            && top
                .name
                .as_deref()
                .is_some_and(|name| {
                    crate::foreign::IMPLIED_END_TAGS.contains(&name) && Some(name) != except
                })
    }) {
        stack.pop();
    }
}

/// The stack side of the adoption agency: an HTML formatting end tag removes
/// its formatting element, drops the elements between it and the furthest
/// special block, re-inserts a clone after that block and runs again, so the
/// tokenizer sees the same open elements as the tree builders (Chrome 159).
fn close_formatting_end_tag(stack: &mut Vec<OpenElement<'_>>, name: &str) -> bool {
    let mut handled = false;
    for _ in 0..8 {
        let Some(pos) = crate::foreign::matching_end_tag(open_entries(stack), name) else {
            return handled;
        };
        handled = true;
        if stack[pos].ns != Namespace::Html || stack[pos].name.as_deref() != Some(name) {
            stack.truncate(pos);
            return true;
        }
        let Some(furthest) = (pos + 1..stack.len()).find(|&index| {
            let entry = &stack[index];
            crate::foreign::is_special_name(
                entry.ns,
                entry.name.as_deref().unwrap_or(""),
            )
        }) else {
            stack.truncate(pos);
            return true;
        };
        let mut rebuilt = Vec::with_capacity(stack.len() + 1);
        let mut furthest_new = 0usize;
        for (index, entry) in std::mem::take(stack).into_iter().enumerate() {
            if index == pos {
                continue;
            }
            if index > pos && index < furthest {
                let formatting = entry.ns == Namespace::Html
                    && entry
                        .name
                        .as_deref()
                        .is_some_and(|tag| crate::foreign::FORMATTING_TAGS.contains(&tag));
                if !formatting {
                    continue;
                }
            }
            rebuilt.push(entry);
            if index == furthest {
                furthest_new = rebuilt.len() - 1;
            }
        }
        rebuilt.insert(
            furthest_new + 1,
            OpenElement {
                name: Some(Cow::Owned(name.to_owned())),
                ns: Namespace::Html,
                integration: IntegrationPoint::None,
                form_id: 0,
            },
        );
        *stack = rebuilt;
    }
    handled
}

fn close_end_tag(
    stack: &mut Vec<OpenElement>,
    name: &str,
    form_pointer: &mut Option<u32>,
    template_modes: &mut Vec<TemplateMode>,
    template_context: bool,
    context_tag: &str,
    document: bool,
    frameset_ok: &mut bool,
    body_open: &mut bool,
    after_frameset: &mut bool,
    head_closed: &mut bool,
) {
    // "In frameset" ignores every end tag but `</frameset>` and `</noframes>`;
    // "after frameset" every one but `</noframes>`.
    if in_frameset(stack, context_tag) && !matches!(name, "frameset" | "noframes") {
        return;
    }
    if *after_frameset && name != "noframes" {
        return;
    }
    // "In template" ignores every end tag but `</template>`; with only the
    // sentinel left, the current node is the fragment's context element.
    if template_modes.last() == Some(&TemplateMode::InTemplate)
        && name != "template"
        && stack.last().is_some_and(|top| {
            top.name.as_deref() == Some("template") || (top.name.is_none() && template_context)
        })
    {
        return;
    }
    // After `</head>` a `noscript` starts the body, unlike one in the head
    // (Chrome 159). Foreign and template end tags do not close the head.
    if name == "head"
        && document
        && !has_open_template(stack)
        && !stack.last().is_some_and(|top| {
            top.ns != Namespace::Html
                && !matches!(top.integration, IntegrationPoint::Html | IntegrationPoint::MathText)
        })
    {
        *head_closed = true;
    }
    // `</html>` before any body element creates the empty implicit body in
    // the builder; the tokenizer opens it too (Chrome 159).
    if name == "html" && document && !has_open_template(stack) {
        *body_open = true;
    }
    // "In foreign content": `</br>` and `</p>` pop every foreign element up to
    // an integration point or HTML content and are reprocessed there (Chrome 159).
    if matches!(name, "br" | "p") {
        while stack.last().is_some_and(|top| {
            top.name.is_some()
                && top.ns != Namespace::Html
                && !matches!(top.integration, IntegrationPoint::Html | IntegrationPoint::MathText)
        }) {
            stack.pop();
        }
    }
    // The tree builders ignore end tags of void elements, but "in foreign
    // content" an end tag closes the foreign element of that name, whatever
    // the name means in HTML (Chrome 159).
    if is_void_element(name) {
        if name == "br" && document && !has_open_template(stack) {
            // `</br>` acts as a `br` start tag: in a document it opens the
            // body and clears frameset-ok (Chrome 159).
            *body_open = true;
            *frameset_ok = false;
        }
        if stack.last().is_some_and(|top| top.ns != Namespace::Html)
            && let Some(pos) = crate::foreign::matching_end_tag(open_entries(stack), name)
        {
            stack.truncate(pos);
        }
        return;
    }
    if name == "form" {
        // With a template open `</form>` is the generic walk and the pointer
        // stays; otherwise "in body" nulls the pointer and removes its
        // element from the stack, keeping what is open above it.
        // "In foreign content": `</form>` closes its foreign element, as in
        // the tree builders.
        if close_foreign_form(stack) {
            return;
        }
        if !has_open_template(stack) {
            let pointer = form_pointer.take();
            if let Some(index) = pointer.and_then(|id| stack.iter().rposition(|open| open.form_id == id))
                && crate::foreign::scope_contains(open_entries(stack), index)
            {
                // The builder generates implied end tags before removing the
                // form, so a paragraph above it leaves the stack too (Chrome 159).
                generate_implied_end_tags(stack, None);
                if let Some(pos) = pointer.and_then(|id| stack.iter().rposition(|open| open.form_id == id)) {
                    stack.remove(pos);
                }
            }
            return;
        }
    }
    if crate::foreign::FORMATTING_TAGS.contains(&name)
        && close_formatting_end_tag(stack, name)
    {
        return;
    }
    if !template_modes.is_empty() {
        let plan = {
            let raw_entry = |index: usize| {
                stack.get(index).and_then(|open| {
                    open.name.as_deref().map(|name| (open.ns, name))
                })
            };
            active_template_table_scope(
                stack.len(),
                &raw_entry,
                template_modes.as_slice(),
                template_context,
            )
            .map(|(boundary, mode)| {
                template_table_end(name, boundary, stack.len(), mode, &raw_entry)
            })
        };
        if let Some(plan) = plan
            && plan.handled
        {
            stack.truncate(plan.len);
            if let Some(slot) = template_modes.last_mut() {
                *slot = plan.mode;
            }
            return;
        }
    }
    let mut closed_frameset = false;
    if let Some(pos) = crate::foreign::matching_end_tag(open_entries(stack), name) {
        // "Close the template": the insertion mode of that template goes with it.
        if stack[pos].ns == Namespace::Html && stack[pos].name.as_deref() == Some("template") {
            template_modes.pop();
        }
        closed_frameset =
            stack[pos].ns == Namespace::Html && stack[pos].name.as_deref() == Some("frameset");
        stack.truncate(pos);
    }
    // The frameset that replaced the body is closed: "after frameset". An
    // unmatched `</frameset>` is ignored, as the builders ignore it (Chrome 159).
    if document && closed_frameset && stack.len() == 1 {
        *after_frameset = true;
    }
}

/// `</form>` of "in foreign content": every foreign element up to a foreign
/// `form` goes; an HTML element in between leaves the tag to the HTML rules.
fn close_foreign_form(stack: &mut Vec<OpenElement>) -> bool {
    for index in (1..stack.len()).rev() {
        if stack[index].ns == Namespace::Html {
            return false;
        }
        if stack[index].name.as_deref() == Some("form") {
            stack.truncate(index);
            return true;
        }
    }
    false
}

/// Start and end tags share the attribute states. End tags discard attributes
/// without decoding them, but quoted `>` still cannot end the tag. EOF in any
/// state discards the whole tag. Return the next offset and the `/>` flag.
fn scan_tag_rest(
    input: &str,
    mut i: usize,
    mut attribute: impl FnMut(&str, &str),
) -> Option<(usize, bool)> {
    let bytes = input.as_bytes();
    loop {
        while bytes.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        match bytes[i] {
            b'>' => return Some((i + 1, false)),
            b'/' => {
                i += 1;
                if *bytes.get(i)? == b'>' {
                    return Some((i + 1, true));
                }
                continue;
            }
            _ => {}
        }

        let start = i;
        i += 1; // An initial `=` belongs to the attribute name.
        while !bytes.get(i)?.is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'/' | b'>') {
            i += 1;
        }
        let name = &input[start..i];
        while bytes.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        if bytes[i] != b'=' {
            attribute(name, "");
            continue;
        }
        i += 1;
        while bytes.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        let value = if let quote @ (b'"' | b'\'') = bytes[i] {
            i += 1;
            let start = i;
            i += bytes[i..].iter().position(|&b| b == quote)?;
            i += 1;
            &input[start..i - 1]
        } else {
            let start = i;
            while !bytes.get(i)?.is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            &input[start..i]
        };
        attribute(name, value);
    }
}

/// HTML input stream preprocessing (WHATWG HTML §13.2.3): a CRLF pair and a
/// lone CR become a single LF before tokenization. Callers that measure byte
/// offsets (script positions) must normalize the same way before slicing.
pub(crate) fn normalize_newlines(input: &str) -> Cow<'_, str> {
    if !input.contains('\r') {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push_str(&input[last..i]);
            out.push('\n');
            i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&input[last..]);
    Cow::Owned(out)
}

/// Byte offset immediately after the tag, given the input after its name.
/// The incremental document writer needs the same quoting rules as the parser.
pub fn tag_tail_len(tail: &str) -> Option<usize> {
    scan_tag_rest(tail, 0, |_, _| {}).map(|(end, _)| end)
}

/// The visible text length and (when complete) the end offset of the closing
/// tag, relative to the start of raw text. A split `</scr` is pending until
/// the next write; at real EOF it becomes text, preserving the original case.
pub fn raw_text_boundary(input: &str, tag: &str, eof: bool) -> (usize, Option<usize>) {
    for (pos, _) in input.match_indices('<') {
        let tail = &input.as_bytes()[pos + 1..];
        if !eof && tail.is_empty() {
            return (pos, None);
        }
        let Some(name) = tail.strip_prefix(b"/") else { continue };
        if name.len() <= tag.len() {
            if !eof && tag.as_bytes()[..name.len()].eq_ignore_ascii_case(name) {
                return (pos, None);
            }
            continue;
        }
        let after = name[tag.len()];
        if (after == b'>' || after == b'/' || after.is_ascii_whitespace())
            && name[..tag.len()].eq_ignore_ascii_case(tag.as_bytes())
        {
            let start = pos + 2 + tag.len();
            return (pos, tag_tail_len(&input[start..]).map(|len| start + len));
        }
    }
    let mut end = input.len();
    if !eof && matches!(tag, "title" | "textarea")
        && let Some(amp) = input.rfind('&')
        && input[amp + 1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'#')
    {
        end = amp;
    }
    (end, None)
}

pub fn tokenize_html(input: &str) -> Vec<HtmlToken> {
    tokenize_with_script_offsets(input, Namespace::Html, true, |_, _| {}).0
}

/// Only the last raw text element can be open at EOF. Return its start token
/// index directly instead of inferring it from the shape of the token stream.
pub(crate) fn tokenize_with_script_offsets(
    input: &str,
    context_ns: Namespace,
    scripting: bool,
    script: impl FnMut(usize, usize),
) -> (Vec<HtmlToken>, Option<usize>) {
    tokenize_with_context(input, FragmentContext::new(context_ns), true, scripting, script)
}

/// `document` tells a document from a fragment: only a document has the
/// frameset-ok flag, and only a fragment has a context element. `scripting`
/// is the parser's scripting flag: off in a `DOMParser` document, where a
/// `noscript` keeps its markup.
pub(crate) fn tokenize_with_context(
    input: &str,
    context: FragmentContext<'_>,
    document: bool,
    scripting: bool,
    mut script: impl FnMut(usize, usize),
) -> (Vec<HtmlToken>, Option<usize>) {
    // Preprocess the input stream before tokenizing; byte offsets passed to
    // `script` are offsets into this normalized text.
    let normalized = normalize_newlines(input);
    let input: &str = normalized.as_ref();
    let mut tokens = Vec::new();
    let mut frameset_ok = document;
    // Whether the body of a document has opened: before it a `frameset` is
    // always taken, whatever the flag says (Chrome 159).
    let mut body_open = false;
    // Whether `</head>` has been seen: an after-head `noscript` opens the body.
    let mut head_closed = false;
    let mut after_frameset = false;
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut raw_text_end_tag: Option<(usize, String)> = None;
    let mut form_pointer: Option<u32> = None;
    let mut next_form_id = 1u32;
    // A template context starts "in template", as in the fragment builder.
    let context_template =
        context.namespace == Namespace::Html && context.tag_name == "template";
    let mut template_modes: Vec<TemplateMode> = if context_template {
        vec![TemplateMode::InTemplate]
    } else {
        Vec::new()
    };
    let template_context = context_template;
    let mut foreign: Vec<OpenElement> = Vec::new();
    // The sentinel below every open element: the document's `html`/`body` or
    // the fragment's context element. It has no matching tag in the input.
    foreign.push(OpenElement {
        name: None,
        ns: context.namespace,
        integration: integration_point(context.namespace, context.tag_name, context.attrs),
        form_id: 0,
    });
    // Only an HTML fragment can have a table context of its own.
    let context_tag = if context.namespace == Namespace::Html {
        context.tag_name
    } else {
        ""
    };

    while i < bytes.len() {
        // Handle `<script>`, `<style>`, `<textarea>`, `<title>` raw text mode
        if let Some((_, raw_tag)) = &raw_text_end_tag {
            let (len, close_end) = raw_text_boundary(&input[i..], raw_tag, true);
            if len > 0 {
                let raw_slice = &input[i..i + len];
                let content = if raw_tag == "textarea" || raw_tag == "title" {
                    decode_entities(&raw_slice.replace('\0', "\u{FFFD}"))
                } else if raw_slice.contains('\0') {
                    raw_slice.replace('\0', "\u{FFFD}")
                } else {
                    raw_slice.to_owned()
                };
                tokens.push(HtmlToken::Text(content));
            }
            let Some(after) = close_end else { break };
            i += after;
            close_end_tag(
                &mut foreign,
                raw_tag,
                &mut form_pointer,
                &mut template_modes,
                template_context,
                context_tag,
                document,
                &mut frameset_ok,
                &mut body_open,
                &mut after_frameset,
                &mut head_closed,
            );
            tokens.push(HtmlToken::EndTag(raw_tag.clone()));
            raw_text_end_tag = None;
            continue;
        }

        if bytes[i] != b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            let mut decoded = decode_entities(&input[start..i]);
            if decoded.contains('\0') {
                // A NUL of HTML text is dropped; in foreign content it is the
                // replacement character (Chrome 159).
                if foreign.last().is_some_and(|top| {
                    top.ns != Namespace::Html
                        && !matches!(
                            top.integration,
                            IntegrationPoint::Html | IntegrationPoint::MathText
                        )
                }) {
                    decoded = decoded.replace('\0', "\u{FFFD}");
                } else {
                    decoded.retain(|ch| ch != '\0');
                }
            }
            if !decoded.is_empty() {
                // "in column group" inside a template: non-space text leaves
                // an open column group for "in table"; without a column
                // group the builders drop it (Chrome 159).
                if !decoded.chars().all(|ch| ch.is_ascii_whitespace()) {
                    let mode = {
                        let raw_entry = |index: usize| {
                            foreign.get(index).and_then(|open| {
                                open.name.as_deref().map(|name| (open.ns, name))
                            })
                        };
                        active_template_table_scope(
                            foreign.len(),
                            &raw_entry,
                            template_modes.as_slice(),
                            context_template,
                        )
                        .map(|(_, mode)| mode)
                    };
                    if mode == Some(TemplateMode::InColumnGroup)
                        && foreign.last().is_some_and(|top| {
                            top.ns == Namespace::Html && top.name.as_deref() == Some("colgroup")
                        })
                    {
                        foreign.pop();
                        if let Some(slot) = template_modes.last_mut() {
                            *slot = TemplateMode::InTable;
                        }
                    }
                }
                // "in column group": anything but whitespace leaves it, as in
                // the tree builders.
                if !decoded.trim().is_empty()
                    && foreign.last().is_some_and(|top| {
                        top.ns == Namespace::Html && top.name.as_deref() == Some("colgroup")
                    })
                {
                    foreign.pop();
                }
                // Text other than HTML whitespace starts the body of a
                // document and lets the frameset-ok flag fall; text inside
                // template contents does neither (Chrome 159).
                if document && !decoded.trim_ascii().is_empty() && !has_open_template(&foreign) {
                    frameset_ok = false;
                    body_open = true;
                }
                tokens.push(HtmlToken::Text(decoded));
            }
            continue;
        }

        // Comment `<!-- ... -->` (WHATWG HTML5 §13.2.5.43–§13.2.5.50)
        if input[i..].starts_with("<!--") {
            i += 4;
            if bytes.get(i) == Some(&b'>') {
                tokens.push(HtmlToken::Comment(String::new()));
                i += 1;
            } else if bytes[i..].starts_with(b"->") {
                tokens.push(HtmlToken::Comment(String::new()));
                i += 2;
            } else if let Some(end) = input[i..].find("-->") {
                tokens.push(HtmlToken::Comment(comment_data(&input[i..i + end])));
                i += end + 3;
            } else {
                tokens.push(HtmlToken::Comment(comment_data(&input[i..])));
                break;
            }
            continue;
        }

        // CDATA `<![CDATA[ ... ]]>`, only when the adjusted current node is
        // outside the HTML namespace. In HTML content the declaration is a
        // bogus comment whose data keeps the `[CDATA[` prefix (Chrome 159).
        if input[i..].starts_with("<![CDATA[") && in_foreign_context(&foreign) {
            i += 9;
            let (raw, next) = if let Some(end) = input[i..].find("]]>") {
                (&input[i..i + end], Some(i + end + 3))
            } else {
                (&input[i..], None)
            };
            // CDATA of foreign content is ordinary text for the document
            // state: non-whitespace text opens the body and clears
            // frameset-ok unless it lies inside template contents (Chrome 159).
            if document && !raw.trim_ascii().is_empty() && !has_open_template(&foreign) {
                frameset_ok = false;
                body_open = true;
            }
            tokens.push(HtmlToken::Text(raw.to_owned()));
            match next {
                Some(after) => {
                    i = after;
                    continue;
                }
                None => break,
            }
        }

        // Processing instruction `<?target data>`: Chrome 159 creates a
        // ProcessingInstruction node for a target of ASCII letters, digits,
        // `-` and `_` that starts with a letter or `_`, and turns everything
        // else into a bogus comment or drops an unfinished tag at EOF
        // (`kProcessingInstructionOpenState` … of the HTML tokenizer).
        if bytes[i..].starts_with(b"<?") {
            let open = i + 2;
            let first = bytes.get(open).copied();
            let target_start = first.is_some_and(|b| b == b'_' || b.is_ascii_alphabetic());
            if !target_start && first.is_none() {
                // EOF right after `<?`: the tag is dropped (Chrome 159).
                break;
            }
            if target_start {
                let mut j = open;
                while j < bytes.len()
                    && (bytes[j] == b'-' || bytes[j] == b'_' || bytes[j].is_ascii_alphanumeric())
                {
                    j += 1;
                }
                let target = &input[open..j];
                let reserved = target.eq_ignore_ascii_case("xml")
                    || target.eq_ignore_ascii_case("xml-stylesheet");
                let next = bytes.get(j).copied();
                let valid_next = next.is_some_and(|b| {
                    is_html_space(b) || b == b'>' || b == b'?'
                });
                if next.is_none() {
                    // EOF inside the target: the unfinished tag is dropped.
                    break;
                }
                if !reserved && valid_next {
                    let mut k = j;
                    while k < bytes.len() && is_html_space(bytes[k]) {
                        k += 1;
                    }
                    let mut data = String::new();
                    let mut end = None;
                    while k < bytes.len() {
                        let ch = input[k..].chars().next().unwrap();
                        if ch == '?' {
                            let after = k + 1;
                            if bytes.get(after) == Some(&b'>') {
                                end = Some(after + 1);
                                break;
                            }
                            data.push('?');
                            k = after;
                            continue;
                        }
                        if ch == '>' {
                            end = Some(k + 1);
                            break;
                        }
                        if ch == '\0' {
                            data.push('\u{FFFD}');
                        } else {
                            data.push(ch);
                        }
                        k += ch.len_utf8();
                    }
                    // EOF inside the instruction drops the unfinished tag.
                    let Some(end) = end else { break };
                    i = end;
                    tokens.push(HtmlToken::ProcessingInstruction {
                        target: target.to_owned(),
                        data,
                    });
                    continue;
                }
                if !reserved {
                    // An invalid character after the target: bogus comment.
                    let start = i + 1;
                    i = j;
                    while i < bytes.len() && bytes[i] != b'>' {
                        i += 1;
                    }
                    tokens.push(HtmlToken::Comment(comment_data(&input[start..i])));
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
            }
            // Bogus comment `?…` from the `?` to the next `>` (Chrome 159).
            let start = i + 1;
            i = open;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            tokens.push(HtmlToken::Comment(comment_data(&input[start..i])));
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Doctype `<!DOCTYPE ...>` or markup-declaration bogus comment `<!...>`
        // (WHATWG HTML5 §13.2.5.41 -> §13.2.5.42 / §13.2.5.52)
        if bytes[i..].starts_with(b"<!") {
            let is_doctype =
                bytes.len() - i >= 9 && bytes[i..i + 9].eq_ignore_ascii_case(b"<!doctype");
            i += 2;
            let start = i;
            while i < bytes.len() && bytes[i] != b'>' {
                i += 1;
            }
            if is_doctype {
                let body = &input[start + "doctype".len()..i];
                let dt = crate::dom::DoctypeData::from_html(body, i < bytes.len());
                tokens.push(HtmlToken::Doctype(Box::new(dt)));
            } else {
                tokens.push(HtmlToken::Comment(comment_data(&input[start..i])));
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Closing tag `</tag>`: its attributes are allowed and dropped.
        if i + 2 < bytes.len() && bytes[i + 1] == b'/' && bytes[i + 2].is_ascii_alphabetic() {
            i += 2;
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'/' | b'>')
            {
                i += 1;
            }
            let tag = input[start..i].to_ascii_lowercase();
            let Some((after, _)) = scan_tag_rest(input, i, |_, _| {}) else {
                // eof-in-tag: an end tag that never reaches `>` is dropped.
                break;
            };
            i = after;
            close_end_tag(
                &mut foreign,
                &tag,
                &mut form_pointer,
                &mut template_modes,
                template_context,
                context_tag,
                document,
                &mut frameset_ok,
                &mut body_open,
                &mut after_frameset,
                &mut head_closed,
            );
            tokens.push(HtmlToken::EndTag(tag));
            continue;
        }

        // Start tag `<tag attr="val">`
        if i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            let name_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            let raw = &input[name_start..i];
            let mut name = raw.to_ascii_lowercase();
            let mut attrs = Vec::new();
            let Some((after, self_closing)) = scan_tag_rest(input, i, |key, value| {
                // Attribute names are ASCII-lowercased and a repeated name keeps
                // its first occurrence (Chrome 159). A NUL of an attribute value
                // is the replacement character.
                let key = key.to_ascii_lowercase();
                if attrs.iter().any(|(seen, _)| seen == &key) {
                    return;
                }
                attrs.push((key, decode_entities(&value.replace('\0', "\u{FFFD}"))));
            }) else {
                break;
            };
            i = after;
            // "In body": an `image` start tag is an `img` with the same
            // attributes; foreign content keeps its own `image` (Chrome 159).
            let raw = if name == "image"
                && current_start_tag_rule(&foreign, &name, &attrs) != StartTagRule::Foreign
            {
                name = "img".to_owned();
                "img"
            } else {
                raw
            };
            // In HTML, a trailing slash does not close non-void elements.
            // "In frameset" ignores `script`, `style`, `title`, `textarea`,
            // `noscript` and `plaintext` like any other tag, so they never
            // switch to raw text there.
            let html_text = current_start_tag_rule(&foreign, &name, &attrs) != StartTagRule::Foreign
                && (name == "noframes" || !in_frameset(&foreign, context_tag))
                && !(after_frameset && name != "noframes");
            // `noscript` is raw text while scripting is on: everywhere but a
            // fragment whose context element is a template (Chrome 159).
            let enters_raw = html_text
                && (raw_text_element(&name)
                    || matches!(name.as_str(), "textarea" | "title")
                    || (name == "noscript" && scripting && (document || context_tag != "template")));
            open_start_tag(
                &mut foreign,
                &name,
                raw,
                &attrs,
                self_closing,
                context_tag,
                document,
                &mut frameset_ok,
                &mut body_open,
                &mut after_frameset,
                &mut form_pointer,
                &mut next_form_id,
                &mut template_modes,
                head_closed,
            );
            if enters_raw {
                raw_text_end_tag = Some((tokens.len(), name.clone()));
            }
            if name == "script" {
                script(tokens.len(), i);
            }
            // The "plaintext" state: the rest of the input is text and no tag
            // ever closes the element (Chrome 159).
            let plaintext = html_text && name == "plaintext";
            tokens.push(HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
            });
            if plaintext {
                if i < bytes.len() {
                    tokens.push(HtmlToken::Text(input[i..].replace('\0', "\u{FFFD}")));
                }
                break;
            }
            continue;
        }

        // Literal `<` not forming a valid tag (e.g. `2 < 5` in loose text)
        // is ordinary text for the document state: it opens the body and
        // clears frameset-ok outside template contents (Chrome 159).
        if document && !has_open_template(&foreign) {
            frameset_ok = false;
            body_open = true;
        }
        tokens.push(HtmlToken::Text(String::from("<")));
        i += 1;
    }

    (tokens, raw_text_end_tag.map(|(index, _)| index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_text_search_preserves_utf8_script_offsets_and_false_end_tags() {
        let input = "ю<script>π<η</scripture><</sCrIpT ><textarea>&amp;≤</textarea><script>終<";
        let mut offsets = Vec::new();
        let (tokens, unterminated) =
            tokenize_with_script_offsets(input, Namespace::Html, true, |token, byte| {
                offsets.push((token, byte))
            });
        assert_eq!(unterminated, Some(7));
        assert_eq!(offsets, [(1, input.find('π').unwrap()), (7, input.find('終').unwrap())]);
        assert_eq!(tokens[2], HtmlToken::Text("π<η</scripture><".into()));
        assert_eq!(tokens[3], HtmlToken::EndTag("script".into()));
        assert_eq!(tokens[5], HtmlToken::Text("&≤".into()));
        assert_eq!(tokens[8], HtmlToken::Text("終<".into()));
    }

    #[test]
    fn bogus_comments_emit_comment_tokens_per_html5() {
        // Lit child-part markers `<?lit$...$>` preserve leading `?`.
        assert_eq!(
            tokenize_html("<!--?lit$1$--><?lit$2$><div id=\"a\"></div>"),
            vec![
                HtmlToken::Comment("?lit$1$".into()),
                HtmlToken::Comment("?lit$2$".into()),
                HtmlToken::StartTag {
                    name: "div".into(),
                    attrs: vec![("id".into(), "a".into())],
                    self_closing: false,
                },
                HtmlToken::EndTag("div".into()),
            ]
        );

        // XML processing instruction, empty `<?>`, and NUL replacement.
        assert_eq!(
            tokenize_html("<?xml version=\"1.0\"?><?>"),
            vec![
                HtmlToken::Comment("?xml version=\"1.0\"?".into()),
                HtmlToken::Comment("?".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<?a\0b><!c\0d><!--e\0f-->"),
            vec![
                HtmlToken::Comment("?a\u{FFFD}b".into()),
                HtmlToken::Comment("c\u{FFFD}d".into()),
                HtmlToken::Comment("e\u{FFFD}f".into()),
            ]
        );

        // Non-DOCTYPE, non-comment `<!...>` declarations emit bogus comments.
        assert_eq!(
            tokenize_html("<!foo><!foo bar><!><!->"),
            vec![
                HtmlToken::Comment("foo".into()),
                HtmlToken::Comment("foo bar".into()),
                HtmlToken::Comment(String::new()),
                HtmlToken::Comment("-".into()),
            ]
        );

        // Unclosed bogus comments at EOF; an unfinished processing
        // instruction is dropped, as Chrome 159 does.
        assert_eq!(tokenize_html("<?abc"), Vec::<HtmlToken>::new());
        assert_eq!(tokenize_html("<?"), Vec::<HtmlToken>::new());
        assert_eq!(
            tokenize_html("<?a x>"),
            vec![HtmlToken::ProcessingInstruction {
                target: "a".into(),
                data: "x".into(),
            }]
        );
        assert_eq!(
            tokenize_html("<?pi?><??>"),
            vec![
                HtmlToken::ProcessingInstruction {
                    target: "pi".into(),
                    data: String::new(),
                },
                HtmlToken::Comment("??".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<!abc"),
            vec![HtmlToken::Comment("abc".into())]
        );
        assert_eq!(
            tokenize_html("<!"),
            vec![HtmlToken::Comment(String::new())]
        );
    }

    #[test]
    fn doctype_comments_cdata_and_raw_text_preserved() {
        assert_eq!(
            tokenize_html("<!DOCTYPE html><!-- normal --><!--><!---><p>hi</p>"),
            vec![
                HtmlToken::Doctype(Box::new(crate::dom::DoctypeData {
                    name: "html".into(),
                    ..Default::default()
                })),
                HtmlToken::Comment(" normal ".into()),
                HtmlToken::Comment(String::new()),
                HtmlToken::Comment(String::new()),
                HtmlToken::StartTag {
                    name: "p".into(),
                    attrs: vec![],
                    self_closing: false,
                },
                HtmlToken::Text("hi".into()),
                HtmlToken::EndTag("p".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<svg><![CDATA[a < b]]></svg>"),
            vec![
                HtmlToken::StartTag {
                    name: "svg".into(),
                    attrs: vec![],
                    self_closing: false,
                },
                HtmlToken::Text("a < b".into()),
                HtmlToken::EndTag("svg".into()),
            ]
        );
        assert_eq!(
            tokenize_html("<script>const m = \"<?lit$1$>\";</script>"),
            vec![
                HtmlToken::StartTag {
                    name: "script".into(),
                    attrs: vec![],
                    self_closing: false,
                },
                HtmlToken::Text("const m = \"<?lit$1$>\";".into()),
                HtmlToken::EndTag("script".into()),
            ]
        );
    }

    #[test]
    fn tags_unterminated_at_eof_are_dropped() {
        // Chrome 159 (truncated_probe.py): a start or end tag that never
        // reaches `>` is dropped from every tokenizer state, while text and
        // complete tags before it are kept.
        for input in [
            "<div class=\"x",
            "<div class=\"x\"",
            "<div class=x",
            "<div class",
            "<div ",
            "<div",
            "<div class=",
            "<div class=\"x\"/",
            "<div class=\"x\" x",
            "<div a=b=c",
            "<div a=\"b\"c=\"d\"",
            "<div a='b",
            "<div a=\"b\" ",
            "<div a=\"b\"/",
            "<div a=\"b\"/x",
            "<div a=\"&#x",
            "<div a=\"x\" b=",
            "<div\n",
            "<div/",
            "<div a=\"",
            "<div a='",
            "</div",
        ] {
            assert_eq!(tokenize_html(input), Vec::<HtmlToken>::new(), "{input:?}");
        }
        assert_eq!(
            tokenize_html("a<div class=\"x"),
            vec![HtmlToken::Text("a".into())]
        );
        assert_eq!(
            tokenize_html("<p>a</p"),
            vec![start("p", &[], false), HtmlToken::Text("a".into())]
        );
        assert_eq!(tokenize_html("<"), vec![HtmlToken::Text("<".into())]);
        assert_eq!(
            tokenize_html("</"),
            vec![HtmlToken::Text("<".into()), HtmlToken::Text("/".into())]
        );
        // An unterminated raw text element keeps its text and gets no end tag.
        assert_eq!(
            tokenize_html("<script>a<b"),
            vec![start("script", &[], false), HtmlToken::Text("a<b".into())]
        );
    }

    #[test]
    fn self_closing_flag_is_set_only_by_slash_gt() {
        // Chrome 159 (cdata_probe.py): `<div a='b'/x>` is a div with the
        // attributes `a` and `x`, `<div / class=a>` a div with `class`,
        // `<br/ >` a plain `br`; only `/>` sets the flag.
        assert_eq!(
            tokenize_html("<div a='b'/x>"),
            vec![start("div", &[("a", "b"), ("x", "")], false)]
        );
        assert_eq!(
            tokenize_html("<div / class=a>"),
            vec![start("div", &[("class", "a")], false)]
        );
        assert_eq!(tokenize_html("<br/ >"), vec![start("br", &[], false)]);
        assert_eq!(tokenize_html("<div/>"), vec![start("div", &[], true)]);
        assert_eq!(
            tokenize_html("<a href=/foo/>"),
            vec![start("a", &[("href", "/foo/")], false)]
        );
    }

    #[test]
    fn cdata_is_a_section_only_outside_the_html_namespace() {
        // Chrome 159 (cdata_probe.py): in HTML content `<![CDATA[` opens a
        // bogus comment whose data keeps the prefix; inside `<svg>`/`<math>`
        // it is a CDATA section, except below an HTML integration point.
        let comment = |data: &str| HtmlToken::Comment(data.into());
        let text = |data: &str| HtmlToken::Text(data.into());
        let end = |name: &str| HtmlToken::EndTag(name.into());
        assert_eq!(tokenize_html("<![CDATA[x]]>"), vec![comment("[CDATA[x]]")]);
        assert_eq!(tokenize_html("<![CDATA[x"), vec![comment("[CDATA[x")]);
        assert_eq!(
            tokenize_html("a<![CDATA[a < b]]>b"),
            vec![text("a"), comment("[CDATA[a < b]]"), text("b")]
        );
        assert_eq!(
            tokenize_html("<svg><![CDATA[a < b]]></svg>"),
            vec![start("svg", &[], false), text("a < b"), end("svg")]
        );
        assert_eq!(
            tokenize_html("<svg><![CDATA[<div>]]>"),
            vec![start("svg", &[], false), text("<div>")]
        );
        assert_eq!(
            tokenize_html("<svg><title><![CDATA[x]]></title></svg>"),
            vec![
                start("svg", &[], false),
                start("title", &[], false),
                text("x"),
                end("title"),
                end("svg"),
            ]
        );
        assert_eq!(
            tokenize_html("<math><mtext><![CDATA[x]]></mtext></math>"),
            vec![
                start("math", &[], false),
                start("mtext", &[], false),
                text("x"),
                end("mtext"),
                end("math"),
            ]
        );
        assert_eq!(
            tokenize_html("<math><annotation-xml encoding=text/html><div><![CDATA[x]]>"),
            vec![
                start("math", &[], false),
                start("annotation-xml", &[("encoding", "text/html")], false),
                start("div", &[], false),
                comment("[CDATA[x]]"),
            ]
        );
        assert_eq!(
            tokenize_html("<math><annotation-xml encoding=application/xml><x><![CDATA[x]]>"),
            vec![
                start("math", &[], false),
                start("annotation-xml", &[("encoding", "application/xml")], false),
                start("x", &[], false),
                text("x"),
            ]
        );
        // Breakout tags leave foreign content.
        assert_eq!(
            tokenize_html("<svg><g><div><![CDATA[x]]>"),
            vec![
                start("svg", &[], false),
                start("g", &[], false),
                start("div", &[], false),
                comment("[CDATA[x]]"),
            ]
        );
        // In HTML content `title` is still RCDATA.
        assert_eq!(
            tokenize_html("<title><![CDATA[x]]></title>"),
            vec![
                start("title", &[], false),
                text("<![CDATA[x]]>"),
                end("title")
            ]
        );
    }

    #[test]
    fn end_tag_rest_is_scanned_like_a_start_tag() {
        // Chrome 159 (raw_end_probe.py): the attributes of an end tag are
        // dropped, `>` inside a quoted value does not close it, `/` ends the
        // tag name, and an end tag cut before `>` is dropped — for raw text
        // elements too, which then never get their end tag.
        let end = |name: &str| HtmlToken::EndTag(name.into());
        let text = |data: &str| HtmlToken::Text(data.into());
        let div = vec![start("div", &[], false), text("x")];
        let cut = |tail: &str, rest: &str| {
            let mut expected = div.clone();
            expected.push(end("div"));
            if !rest.is_empty() {
                expected.push(text(rest));
            }
            assert_eq!(tokenize_html(&format!("<div>x{tail}")), expected, "{tail:?}");
        };
        cut("</div foo=bar>y", "y");
        cut("</div foo=\">\">y", "y");
        cut("</div foo='>'>y", "y");
        cut("</div foo=b>c>y", "c>y");
        cut("</div/>y", "y");
        cut("</div/ foo=\"b\">y", "y");
        cut("</div foo>", "");
        cut("</div a=\"x\"b=\"y\">z", "z");
        for tail in [
            "</div",
            "</div ",
            "</div a=",
            "</div a=\"b",
            "</div/",
            "</div a=\"b>",
            "</div a=\"b\"/",
        ] {
            assert_eq!(tokenize_html(&format!("<div>x{tail}")), div, "{tail:?}");
        }
        assert_eq!(
            tokenize_html("<p>a<b>c</b"),
            vec![start("p", &[], false), text("a"), start("b", &[], false), text("c")]
        );

        for tail in [
            "</script foo=\">\">",
            "</script foo = '>'>",
            "</script foo>",
            "</script foo=bar>",
            "</script/>",
        ] {
            assert_eq!(
                tokenize_html(&format!("<script>a{tail}b")),
                vec![start("script", &[], false), text("a"), end("script"), text("b")],
                "{tail:?}"
            );
        }
        for (tail, expected) in [
            ("", "a"),
            ("</scrip", "a</scrip"),
            ("</script", "a</script"),
            ("</SCRIPT", "a</SCRIPT"),
            ("</scriptx", "a</scriptx"),
            ("</script ", "a"),
            ("</script/", "a"),
            ("</script foo=\"bar\"", "a"),
            ("</script foo=\"bar\"/", "a"),
            ("</script foo = '>", "a"),
        ] {
            assert_eq!(
                tokenize_html(&format!("<script>a{tail}")),
                vec![start("script", &[], false), text(expected)],
                "{tail:?}"
            );
        }
        for tag in ["title", "textarea", "style"] {
            assert_eq!(
                tokenize_html(&format!("<{tag}>a</{tag}")),
                vec![start(tag, &[], false), text(&format!("a</{tag}"))]
            );
        }
    }

    fn start(name: &str, attrs: &[(&str, &str)], self_closing: bool) -> HtmlToken {
        HtmlToken::StartTag {
            name: name.into(),
            attrs: attrs
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
            self_closing,
        }
    }
}
