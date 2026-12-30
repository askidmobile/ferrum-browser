//! One submission path for native clicks, implicit Enter and scripted forms.
use crate::{
    DomEventInit, JsRuntime, JsVal, dispatch_dom_event,
    web_apis::{set_input_checked_state, unwrap_dom_node, wrap_dom_node},
};
use ferrum_html::{Document, ElementData, NodeId};
use ferrum_net::{HttpRequest, url::encode_form_component};

fn is_document_or_shadow_root(doc: &Document, id: NodeId) -> bool {
    matches!(doc.nodes[id.0].kind, ferrum_html::NodeKind::Document) || doc.shadow(id).is_some()
}

fn find_element_by_id_in_tree(doc: &Document, tree_root: NodeId, target_id: &str) -> Option<NodeId> {
    if target_id.is_empty() {
        return None;
    }
    if tree_root == doc.root() {
        return doc.get_element_by_id(target_id);
    }
    doc.descendants(tree_root).into_iter().find(|&n| {
        doc.as_element(n)
            .is_some_and(|e| e.id.as_deref() == Some(target_id))
    })
}

/// Flat-tree (composed) ancestors of `node`, nearest first: assigned slot,
/// shadow-tree elements, the shadow root's host, and so on. Exposed for the
/// layout hit-test path, which cannot depend on this crate.
pub fn composed_ancestors(doc: &Document, node: NodeId) -> Vec<NodeId> {
    doc.event_path(node, true)
}

/// Chrome-observed form association: a form-associated element belongs to the
/// form that owns it; this is the nearest `form` ancestor in its own tree
/// (raw parents) and the form attribute resolves only inside that tree.
/// Shadow trees do not inherit a form owner from their host (measured in
/// Chrome 159), so `owner`, `controls` and `disabled` deliberately walk raw
/// parent chains rather than the flat tree.

/// WHATWG HTML §4.10.18.3: only form-associated HTML elements have a form owner
/// for inline event handler lexical scope (§8.1.7.1).
pub(crate) fn is_form_associated(doc: &Document, id: NodeId) -> bool {
    doc.as_element(id).is_some_and(|el| {
        el.namespace == ferrum_html::Namespace::Html
            && matches!(
                el.tag_name.as_str(),
                "button" | "fieldset" | "input" | "img" | "object" | "output" | "select" | "textarea"
            )
    })
}

pub fn owner(doc: &Document, id: NodeId) -> Option<NodeId> {
    if let Some(form) = doc.as_element(id)?.get_attr("form") {
        let root = doc.tree_root(id);
        if is_document_or_shadow_root(doc, root) {
            return find_element_by_id_in_tree(doc, root, form)
                .filter(|&f| doc.as_element(f).is_some_and(|e| e.tag_name == "form"));
        }
        return None;
    }
    doc.ancestors(id)
        .into_iter()
        .find(|&f| doc.as_element(f).is_some_and(|e| e.tag_name == "form"))
}
pub fn disabled(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.as_element(id) else {
        return false;
    };
    // HTML "actually disabled" applies only to form controls; `disabled` on
    // an anchor/label or a fieldset ancestor around them has no effect. Every
    // input type is enableable, including `hidden` (Chrome 159 drops a
    // disabled hidden field from `FormData`).
    let enableable = match el.tag_name.as_str() {
        "button" | "select" | "textarea" | "optgroup" | "option" | "fieldset" | "input" => true,
        _ => false,
    };
    if !enableable {
        return false;
    }
    if el.disabled {
        return true;
    }
    let ancestors = doc.ancestors(id);
    for &parent in &ancestors {
        if let Some(e) = doc.as_element(parent)
            && e.disabled
        {
            if e.tag_name == "optgroup" {
                return true;
            }
            if e.tag_name == "select"
                && matches!(el.tag_name.as_str(), "option" | "optgroup")
            {
                return true;
            }
            if e.tag_name == "fieldset" {
                let legend = doc.children(parent).into_iter().find(|&child| {
                    doc.as_element(child)
                        .is_some_and(|e| e.tag_name == "legend")
                });
                if !legend.is_some_and(|child| ancestors.contains(&child)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether `option` is skipped by the default selection of its select: its
/// own `disabled` attribute or a disabled ancestor `optgroup` (at any depth
/// below the select — DOM built by script may put other elements between
/// them). The select's own disabled state does not count (Chrome 159 keeps
/// the first option selected in a disabled select, though the option matches
/// `:disabled`).
pub(crate) fn option_skipped_by_default_selection(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.as_element(id) else {
        return true;
    };
    if el.disabled {
        return true;
    }
    for parent in doc.ancestors(id) {
        let Some(e) = doc.as_element(parent) else {
            continue;
        };
        match e.tag_name.as_str() {
            "select" | "datalist" => break,
            "optgroup" if e.disabled => return true,
            _ => {}
        }
    }
    false
}
pub(crate) fn controls(doc: &Document, form: NodeId) -> Vec<NodeId> {
    let tree_root = doc.tree_root(form);
    let root = if is_document_or_shadow_root(doc, tree_root) {
        tree_root
    } else {
        form
    };
    doc.descendants(root)
        .into_iter()
        .filter(|&id| {
            doc.as_element(id).is_some_and(|e| {
                matches!(
                    e.tag_name.as_str(),
                    "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
                )
            }) && owner(doc, id) == Some(form)
        })
        .collect()
}
/// Input type sanitizer (HTML §4.10.5.1.2): unknown, empty or whitespace
/// values fall back to `text`, matching Chrome 159 (`input.type` and
/// `<input type=foo>` behaves as text). The content attribute is untouched.
pub(crate) fn sanitize_input_type(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::from("text");
    };
    let low = raw.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "hidden"
            | "text"
            | "search"
            | "tel"
            | "url"
            | "email"
            | "password"
            | "date"
            | "month"
            | "week"
            | "time"
            | "datetime-local"
            | "number"
            | "range"
            | "color"
            | "checkbox"
            | "radio"
            | "file"
            | "submit"
            | "image"
            | "reset"
            | "button"
    ) {
        low
    } else {
        String::from("text")
    }
}

pub(crate) fn control_kind(e: &ElementData) -> String {
    match e.tag_name.as_str() {
        "button" => {
            let ty = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
            if matches!(ty.as_str(), "button" | "reset" | "submit") {
                ty
            } else {
                String::from("submit")
            }
        }
        "input" => sanitize_input_type(e.get_attr("type").as_deref()),
        _ => e.tag_name.clone(),
    }
}
pub fn options(doc: &Document, id: NodeId) -> Vec<NodeId> {
    doc.descendants(id)
        .into_iter()
        .filter(|&n| doc.as_element(n).is_some_and(|e| e.tag_name == "option"))
        .collect()
}
pub fn selected(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let Some(el) = doc.as_element(id) else {
        return vec![];
    };
    let opts = options(doc, id);
    let selection: Vec<_> = opts
        .iter()
        .copied()
        .filter(|&n| doc.as_element(n).is_some_and(|e| e.selected))
        .collect();
    if el.get_attr("multiple").is_some() {
        return selection;
    }
    selection
        .last()
        .copied()
        .or_else(|| {
            if el.dirty_value {
                return None;
            }
            opts.into_iter()
                .find(|&n| !option_skipped_by_default_selection(doc, n))
        })
        .into_iter()
        .collect()
}
pub fn value(doc: &Document, id: NodeId) -> String {
    let Some(e) = doc.as_element(id) else {
        return String::new();
    };
    match control_kind(e).as_str() {
        "select" => selected(doc, id)
            .first()
            .map_or_else(String::new, |&o| value(doc, o)),
        "option" => e.get_attr("value").map(str::to_owned).unwrap_or_else(|| {
            doc.text_content(id)
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        }),
        "checkbox" | "radio" if e.get_attr("value").is_none() && !e.dirty_value => "on".into(),
        "range" => e.range_value_string(),
        _ => e.input_value.clone(),
    }
}
pub fn select_option(doc: &mut Document, id: NodeId, choice: Option<NodeId>) {
    let mut changed_options: Vec<NodeId> = Vec::new();
    for option in options(doc, id) {
        if let Some(e) = doc.as_element_mut(option) {
            let selected = Some(option) == choice;
            if e.selected != selected {
                e.selected = selected;
                changed_options.push(option);
            }
        }
    }
    if let Some(el) = doc.as_element_mut(id) {
        el.dirty_value = true;
    }
    for option in changed_options {
        doc.mark_tree_mutated(option);
    }
    doc.mark_tree_mutated(id);
}
pub(crate) fn has_named_control(doc: &Document, id: NodeId, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    controls(doc, id).into_iter().any(|c| {
        doc.as_element(c)
            .is_some_and(|e| e.get_attr("name") == Some(name) || e.get_attr("id") == Some(name))
    })
}

pub(crate) fn named_control(rt: &mut JsRuntime, id: NodeId, name: &str) -> Option<JsVal> {
    let nodes: Vec<_> = controls(&rt.doc, id)
        .into_iter()
        .filter(|&c| {
            rt.doc
                .as_element(c)
                .is_some_and(|e| e.get_attr("name") == Some(name) || e.get_attr("id") == Some(name))
        })
        .collect();
    if nodes.is_empty() {
        return None;
    }
    if nodes.len() == 1 {
        return Some(wrap_dom_node(rt, nodes[0]));
    }
    Some(crate::collections::create(
        rt,
        id,
        crate::collections::Source::NamedControls(name.into()),
    ))
}
fn emit(rt: &mut JsRuntime, id: NodeId, kind: &str, cancelable: bool) -> bool {
    dispatch_dom_event(
        rt,
        Some(id),
        DomEventInit {
            event_type: kind.into(),
            bubbles: kind != "invalid",
            cancelable,
            ..Default::default()
        },
    )
}
pub fn changed(rt: &mut JsRuntime, id: NodeId) {
    rt.dom_mutated = true;
    emit(rt, id, "input", false);
    emit(rt, id, "change", false);
}
fn validate(rt: &mut JsRuntime, id: NodeId, report: bool) -> bool {
    let ids = if rt
        .doc
        .as_element(id)
        .is_some_and(|el| el.tag_name == "form")
    {
        controls(&rt.doc, id)
    } else {
        vec![id]
    };
    let mut valid = true;
    let mut focus = None;
    for n in ids {
        if !crate::validity::is_valid(&rt.doc, n) {
            valid = false;
            if !emit(rt, n, "invalid", true) && focus.is_none() {
                focus = Some(n);
            }
        }
    }
    if report && let Some(n) = focus {
        let node = wrap_dom_node(rt, n);
        if let Ok(JsVal::Object(cb)) = rt.get_prop(&node, "focus") {
            let _ = rt.call_function(cb, node, &[]);
        }
    }
    valid
}

pub fn entries(doc: &Document, form: NodeId, submitter: Option<NodeId>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for id in controls(doc, form) {
        let Some(e) = doc.as_element(id) else {
            continue;
        };
        if disabled(doc, id)
            || doc.ancestors(id).into_iter().any(|p| {
                doc.as_element(p)
                    .is_some_and(|e| matches!(e.tag_name.as_str(), "datalist" | "template"))
            })
        {
            continue;
        }
        let kind = control_kind(e);
        let name = e.get_attr("name").unwrap_or("");
        if kind == "image" && submitter == Some(id) {
            let prefix = if name.is_empty() {
                String::new()
            } else {
                format!("{name}.")
            };
            for axis in ["x", "y"] {
                out.push((format!("{prefix}{axis}"), "0".into()));
            }
            continue;
        }
        if name.is_empty()
            || matches!(
                kind.as_str(),
                "reset" | "button" | "fieldset" | "object" | "output" | "image"
            )
            || (matches!(kind.as_str(), "checkbox" | "radio") && !e.checked)
            || (kind == "submit" && submitter != Some(id))
        {
            continue;
        }
        if kind == "select" {
            for opt in selected(doc, id) {
                if !disabled(doc, opt) {
                    out.push((name.into(), value(doc, opt)));
                }
            }
        } else {
            let v = if kind == "hidden" && name == "_charset_" {
                "UTF-8".into()
            } else {
                value(doc, id)
            };
            out.push((name.into(), v));
        }
    }
    out
}

pub(crate) fn line_endings(v: &str) -> String {
    v.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}
fn encode(v: &str) -> String {
    encode_form_component(&line_endings(v))
}
fn request(rt: &mut JsRuntime, form: NodeId, submitter: Option<NodeId>) -> Option<HttpRequest> {
    let data = crate::pairs::from_form(rt, form, submitter).ok()?;
    let crate::value::ObjectKind::Pairs(p) = &rt.heap[data.0].kind else {
        return None;
    };
    let fields = p.form_pairs(rt);
    let attr = |k: &str| {
        submitter
            .and_then(|n| rt.doc.get_attribute(n, &format!("form{k}")))
            .or_else(|| rt.doc.get_attribute(form, k))
            .unwrap_or_default()
    };
    let action = attr("action");
    let mut target = if action.trim().is_empty() {
        rt.base_url.clone()
    } else {
        rt.node_base_url(form).join(&action).ok()?
    };
    if !matches!(target.scheme.as_str(), "http" | "https") {
        return None;
    }
    if rt.csp.as_ref().is_some_and(|csp| {
        csp.has_directive("form-action")
            && !csp.allows_url("form-action", &rt.base_url, &target)
    }) {
        return None;
    }
    let encoded = || {
        fields
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    };
    let mut req = match attr("method").to_ascii_lowercase().as_str() {
        "post" => {
            let (ty, body) = match attr("enctype").to_ascii_lowercase().as_str() {
                "multipart/form-data" => crate::multipart::encode(rt, p).ok()?,
                "text/plain" => (
                    "text/plain".into(),
                    fields
                        .iter()
                        .map(|(k, v)| format!("{}={}\r\n", line_endings(k), line_endings(v)))
                        .collect::<String>()
                        .into_bytes(),
                ),
                _ => (
                    "application/x-www-form-urlencoded".into(),
                    encoded().into_bytes(),
                ),
            };
            HttpRequest::post(target, &ty, body)
        }
        "dialog" => return None,
        _ => {
            target.query = Some(encoded());
            HttpRequest::get(target)
        }
    };
    if rt.doc.get_attribute(form, "rel").is_some_and(|rel| {
        rel.split_ascii_whitespace()
            .any(|s| s.eq_ignore_ascii_case("noreferrer"))
    }) {
        req.referrer_policy = Some(ferrum_net::ReferrerPolicy::NoReferrer);
    }
    req.initiator_url = Some(rt.base_url.clone());
    Some(req)
}

pub fn submit(rt: &mut JsRuntime, form: NodeId, submitter: Option<NodeId>, fire: bool) {
    if rt.frames.forms_disabled {
        return;
    }
    if !rt
        .doc
        .as_element(form)
        .is_some_and(|e| e.tag_name == "form")
    {
        return;
    }
    let owner_doc = rt.doc.nodes[form.0].owner_doc;
    let form_realm = if owner_doc == rt.doc.root() {
        0
    } else if let Some(r) = rt.realms.active_realm_for_doc(owner_doc) {
        r
    } else {
        return;
    };
    if form_realm != 0 && !crate::realms::sandbox_allows_chain(rt, form_realm, "allow-forms") {
        return;
    }
    if fire {
        if rt.submitting.contains(&form) {
            return;
        }
        rt.submitting.push(form);
        let skip = rt.doc.get_attribute(form, "novalidate").is_some()
            || submitter.is_some_and(|n| rt.doc.get_attribute(n, "formnovalidate").is_some());
        let cancelled = rt.with_realm(form_realm, |rt| {
            (!skip && !validate(rt, form, true))
                || dispatch_dom_event(
                    rt,
                    Some(form),
                    DomEventInit {
                        event_type: "submit".into(),
                        submitter,
                        cancelable: true,
                        bubbles: true,
                        ..Default::default()
                    },
                )
        });
        rt.submitting.pop();
        if cancelled {
            return;
        }
        if form_realm != 0 && !rt.realms.is_active(form_realm) {
            return;
        }
    }
    let req = rt.with_realm(form_realm, |rt| request(rt, form, submitter));
    let Some(req) = req else {
        return;
    };
    if form_realm == 0 {
        rt.pending_form = Some(req);
        return;
    }
    let nav_target = submitter
        .and_then(|n| rt.doc.get_attribute(n, "formtarget"))
        .or_else(|| rt.doc.get_attribute(form, "target"))
        .unwrap_or_default();
    let nav_target = nav_target.trim();
    if nav_target.eq_ignore_ascii_case("_blank") {
        if crate::realms::sandbox_allows_popup(rt, form_realm)
            && matches!(req.url.scheme.as_str(), "http" | "https")
            && rt.pending_open_tabs.len() < 8
        {
            let open = crate::OpenTabRequest {
                url: req.url,
                initiator_url: req.initiator_url,
                referrer_policy: req.referrer_policy,
                popup_id: None,
                window_name: None,
                sandbox: crate::realms::inherited_sandbox_for_popup(rt, form_realm),
                allow_create: true,
                navigate_if_reused: true,
                creator_base_url: None,
                creator_origin: None,
                session_storage_snapshot: None,
                seq: crate::popup::alloc_popup_seq(),
            };
            rt.pending_open_tabs.push_back((open, false));
        }
        return;
    }
    if nav_target.eq_ignore_ascii_case("_top") {
        if crate::realms::sandbox_allows_top_nav(rt, form_realm, rt.fullscreen.transient()) {
            rt.pending_form = Some(req);
        }
        return;
    }
    if nav_target.eq_ignore_ascii_case("_parent") {
        let parent_realm = rt.realms.meta(form_realm).and_then(|m| m.parent_realm);
        match parent_realm {
            Some(0) => {
                if crate::realms::sandbox_allows_top_nav(rt, form_realm, rt.fullscreen.transient())
                {
                    rt.pending_form = Some(req);
                }
            }
            Some(pr) => {
                if let Some(parent_frame) = rt.realms.meta(pr).and_then(|m| m.frame_node) {
                    crate::realms::submit_form_in_frame(rt, parent_frame, req);
                }
            }
            None => {}
        }
        return;
    }
    if let Some(frame) = rt.realms.meta(form_realm).and_then(|m| m.frame_node) {
        crate::realms::submit_form_in_frame(rt, frame, req);
    }
}

fn reset(rt: &mut JsRuntime, form: NodeId) {
    if emit(rt, form, "reset", true) {
        return;
    }
    for n in controls(&rt.doc, form) {
        let value = if rt
            .doc
            .as_element(n)
            .is_some_and(|e| e.tag_name == "textarea")
        {
            rt.doc.text_content(n)
        } else {
            rt.doc.get_attribute(n, "value").unwrap_or_default()
        };
        let opts = if rt.doc.as_element(n).is_some_and(|e| e.tag_name == "select") {
            options(&rt.doc, n)
        } else {
            vec![]
        };
        if let Some(e) = rt.doc.as_element_mut(n) {
            let value_changed = e.input_value != value;
            e.input_value = value;
            e.dirty_value = false;
            e.user_edited = false;
            // Chrome 159: reset() keeps the selection only while the restored
            // default equals the current value; replacing the value moves the
            // caret to the end and resets the direction to forward
            // (form-debt-r4/probe2.py -> probe2.out).
            if value_changed
                && (e.tag_name == "textarea"
                    || matches!(
                        control_kind(e).as_str(),
                        "text" | "search" | "url" | "tel" | "password"
                    ))
            {
                let end = e.input_value.len();
                e.selection = Some((end, end));
                e.selection_backward = false;
            }
            // Chrome 159: reset() keeps the indeterminate flag.
            e.checked = e.default_checked;
            e.dirty_checked = false;
            e.sanitize_range_value();
        }
        for opt in opts {
            if let Some(e) = rt.doc.as_element_mut(opt) {
                e.selected = e.default_selected;
            }
        }
        rt.doc.mark_tree_mutated(n);
    }
    rt.view.invalidate();
    rt.dom_mutated = true;
}

pub fn implicit_submit(rt: &mut JsRuntime, form: NodeId) {
    if let Some(button) = controls(&rt.doc, form).into_iter().find(|&id| {
        rt.doc
            .as_element(id)
            .is_some_and(|e| matches!(control_kind(e).as_str(), "submit" | "image"))
    }) {
        click(rt, button, DomEventInit::default());
    } else {
        submit(rt, form, None, true);
    }
}

/// HTML labelable elements: button, input (not hidden), meter, output,
/// progress, select and textarea (Chrome 159 also links labels to
/// meter/output/progress, measured in `form-idl-debt/out-idl.txt`).
pub(crate) fn is_labelable(e: &ElementData) -> bool {
    match e.tag_name.as_str() {
        "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
        "input" => control_kind(e) != "hidden",
        _ => false,
    }
}

pub(crate) fn labelled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    let allowed = |id: NodeId| doc.as_element(id).is_some_and(is_labelable);
    if let Some(name) = doc.get_attribute(label, "for") {
        let root = doc.tree_root(label);
        if is_document_or_shadow_root(doc, root) {
            return find_element_by_id_in_tree(doc, root, &name).filter(|&i| allowed(i));
        }
        return None;
    }
    doc.descendants(label).into_iter().find(|&id| allowed(id))
}

/// Live label list of a labelable control, in tree order (Chrome 159:
/// `input.labels` is a SameObject live NodeList; hidden inputs return null
/// and are filtered by the caller).
pub(crate) fn labels(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let Some(el) = doc.as_element(id) else {
        return vec![];
    };
    if !is_labelable(el) {
        return vec![];
    }
    let root = doc.tree_root(id);
    std::iter::once(root)
        .chain(doc.descendants(root))
        .filter(|&n| {
            doc.as_element(n).is_some_and(|e| e.tag_name == "label")
                && labelled_control(doc, n) == Some(id)
        })
        .collect()
}

/// Native activation, including label forwarding and undoing the pre-click
/// checked state when a listener cancels the event.
///
/// The activation target follows the composed event path (DOM Standard
/// "dispatch", activation target): a slotted light-DOM node activates the
/// label/anchor/button/summary that receives it through a slot in a shadow
/// tree. Chrome 159 measurement: clicking slotted text in a shadow `<a>`
/// navigates, in a shadow `<label>` toggles its checkbox, and in a shadow
/// `<summary>` toggles `<details>`.
pub fn click(rt: &mut JsRuntime, id: NodeId, mut init: DomEventInit) -> bool {
    let control = std::iter::once(id)
        .chain(composed_ancestors(&rt.doc, id))
        .find(|&n| {
            rt.doc.as_element(n).is_some_and(|e| {
                matches!(
                    e.tag_name.as_str(),
                    "label" | "button" | "select" | "input" | "textarea" | "meter" | "output"
                        | "progress" | "summary" | "a"
                )
            })
        });
    let node = control.unwrap_or(id);
    if control.is_some() && disabled(&rt.doc, node) {
        return true;
    }
    let kind = rt
        .doc
        .as_element(node)
        .map(control_kind)
        .unwrap_or_default();
    let checked = rt.doc.as_element(node).is_some_and(|e| e.checked);
    let mut previous = None;
    if kind == "radio" && !checked {
        let name = rt.doc.get_attribute(node, "name");
        let form = owner(&rt.doc, node);
        let root = rt.doc.tree_root(node);
        previous = rt.doc.descendants(root).into_iter().find(|&n| {
            rt.doc.as_element(n).is_some_and(|e| {
                e.checked
                    && control_kind(e) == "radio"
                    && e.get_attr("name") == name.as_deref()
                    && owner(&rt.doc, n) == form
            })
        });
    }
    let toggled = kind == "checkbox" || (kind == "radio" && !checked);
    let previous_indeterminate = if kind == "checkbox" {
        rt.doc.as_element(node).is_some_and(|el| el.indeterminate)
    } else {
        false
    };
    if toggled {
        // Chrome 159: activating an indeterminate checkbox clears the
        // indeterminate flag; setting `checked` programmatically does not.
        if kind == "checkbox"
            && let Some(el) = rt.doc.as_element_mut(node)
        {
            el.indeterminate = false;
        }
        set_input_checked_state(rt, node, !checked);
        rt.doc.mark_tree_mutated(node);
    }
    init.event_type = "click".into();
    init.bubbles = true;
    init.cancelable = true;
    if dispatch_dom_event(rt, Some(id), init) {
        if toggled {
            set_input_checked_state(rt, node, checked);
            if kind == "checkbox"
                && let Some(el) = rt.doc.as_element_mut(node)
            {
                el.indeterminate = previous_indeterminate;
            }
        }
        if let Some(old) = previous {
            set_input_checked_state(rt, old, true);
        }
        return true;
    }
    if toggled {
        changed(rt, node);
    }
    match kind.as_str() {
        "label" => {
            if let Some(other) = labelled_control(&rt.doc, node) {
                click(rt, other, DomEventInit::default());
            }
        }
        "submit" | "image" => {
            if let Some(form) = owner(&rt.doc, node) {
                submit(rt, form, Some(node), true);
            }
        }
        "reset" => {
            if let Some(form) = owner(&rt.doc, node) {
                reset(rt, form);
            }
        }
        "summary" => {
            if let Some(parent) = rt.doc.nodes[node.0].parent
                && rt
                    .doc
                    .as_element(parent)
                    .is_some_and(|e| e.tag_name == "details")
            {
                if rt.doc.get_attribute(parent, "open").is_some() {
                    rt.doc.remove_attribute(parent, "open");
                } else {
                    rt.doc.set_attribute(parent, "open", "");
                }
                rt.dom_mutated = true;
                emit(rt, parent, "toggle", false);
            }
        }
        _ => {}
    }
    false
}

pub(crate) fn install(rt: &mut JsRuntime) {
    // Selection APIs live on HTMLInputElement / HTMLTextAreaElement only
    // (Chrome 159: `'select' in Element.prototype === false`).
    for name in ["HTMLInputElement", "HTMLTextAreaElement"] {
        let proto = rt.dom_interfaces[name];
        rt.set_native_method(proto, "setSelectionRange", |rt, this, args| {
            crate::web_apis::selection_set_range(rt, this, args)
        });
        rt.set_native_method(proto, "select", |rt, this, args| {
            crate::web_apis::selection_select(rt, this, args)
        });
        rt.set_native_method(proto, "setRangeText", |rt, this, args| {
            crate::web_apis::selection_set_range_text(rt, this, args)
        });
    }
    let form = rt.dom_interfaces["HTMLFormElement"];
    rt.set_native_method(form, "submit", |rt, this, _| {
        if let Some(id) = unwrap_dom_node(rt, &this) {
            submit(rt, id, None, false);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(form, "requestSubmit", |rt, this, args| {
        if let Some(id) = unwrap_dom_node(rt, &this) {
            let button = args.first().and_then(|v| unwrap_dom_node(rt, v));
            if args.first().is_some_and(|v| !v.is_nullish()) {
                let Some(n) = button else {
                    return Err(rt.throw_str("TypeError: expected a submit button"));
                };
                if !rt
                    .doc
                    .as_element(n)
                    .is_some_and(|e| matches!(control_kind(e).as_str(), "submit" | "image"))
                {
                    return Err(rt.throw_str("TypeError: expected a submit button"));
                }
                if owner(&rt.doc, n) != Some(id) {
                    return Err(rt.throw_str("NotFoundError: submitter belongs to another form"));
                }
            }
            submit(rt, id, button, true);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(form, "reset", |rt, this, _| {
        if let Some(id) = unwrap_dom_node(rt, &this) {
            reset(rt, id);
        }
        Ok(JsVal::Undefined)
    });
    for name in [
        "HTMLFormElement",
        "HTMLInputElement",
        "HTMLButtonElement",
        "HTMLSelectElement",
        "HTMLTextAreaElement",
        "HTMLOutputElement",
    ] {
        let proto = rt.dom_interfaces[name];
        if name != "HTMLFormElement" {
            rt.set_native_method(proto, "setCustomValidity", |rt, this, args| {
                let Some(id) = unwrap_dom_node(rt, &this) else {
                    return Err(rt.throw_str("TypeError: Invalid form control"));
                };
                let Some(value) = args.first() else {
                    return Err(rt.throw_str("TypeError: setCustomValidity requires a message"));
                };
                let text = rt.val_to_string(value);
                if let Some(el) = rt.doc.as_element_mut(id) {
                    el.custom_validity = text;
                }
                rt.doc.mark_tree_mutated(id);
                rt.doc.mark_style_mutated(id);
                rt.view.invalidate();
                rt.dom_mutated = true;
                Ok(JsVal::Undefined)
            });
        }
        rt.set_native_method(proto, "checkValidity", |rt, this, _| {
            Ok(JsVal::Bool(
                unwrap_dom_node(rt, &this).is_none_or(|id| validate(rt, id, false)),
            ))
        });
        rt.set_native_method(proto, "reportValidity", |rt, this, _| {
            Ok(JsVal::Bool(
                unwrap_dom_node(rt, &this).is_none_or(|id| validate(rt, id, true)),
            ))
        });
    }
    let fieldset = rt.dom_interfaces["HTMLFieldSetElement"];
    rt.set_native_method(fieldset, "checkValidity", |rt, this, _| {
        Ok(JsVal::Bool(
            unwrap_dom_node(rt, &this).is_none_or(|id| validate(rt, id, false)),
        ))
    });
    rt.set_native_method(fieldset, "reportValidity", |rt, this, _| {
        Ok(JsVal::Bool(
            unwrap_dom_node(rt, &this).is_none_or(|id| validate(rt, id, true)),
        ))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DomEventInit;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    fn runtime(markup: &str) -> JsRuntime {
        JsRuntime::new(
            parse_html(markup),
            Url::parse("https://example.org/page").unwrap(),
            HttpClient::new(),
        )
    }
    fn eval(rt: &mut JsRuntime, code: &str) -> String {
        match rt.eval_script(code) {
            Ok(v) => rt.val_to_string(&v),
            Err(e) => panic!("Unexpected JS error: {e:?} in {code}"),
        }
    }
    fn shadow_ids(rt: &JsRuntime, host_id: &str, tag: &str, id: &str) -> (NodeId, NodeId) {
        let host = rt.doc.get_element_by_id(host_id).expect("host");
        let root = rt.doc.shadow_root(host).expect("shadow root");
        let node = rt
            .doc
            .descendants(root)
            .into_iter()
            .find(|&n| {
                rt.doc.as_element(n).is_some_and(|e| {
                    e.tag_name == tag && e.id.as_deref() == Some(id)
                })
            })
            .unwrap_or_else(|| panic!("missing {tag}#{id} in shadow of {host_id}"));
        (host, node)
    }

    const SETUP: &str = r#"
        var f1 = document.getElementById('f1'), sr1 = f1.attachShadow({ mode: 'open' });
        sr1.innerHTML = '<input id="shadowInput" name="a" value="1" type="checkbox">';
        var fsh = document.getElementById('fsh'), sr2 = fsh.attachShadow({ mode: 'open' });
        sr2.innerHTML = '<input id="fsInput" name="c">';
        var sh = document.getElementById('slotHost'), sr3 = sh.attachShadow({ mode: 'open' });
        sr3.innerHTML = '<form id="slotForm"><slot></slot></form>';
        var mf = document.getElementById('mform'), sr = mf.attachShadow({ mode: 'open' });
        sr.innerHTML = '<form id="sf" action="/shadow" method="get">' +
          '<input id="req" name="req" required>' +
          '<input id="v" name="v" value="1">' +
          '<input id="ext" name="ext" value="2" form="sf">' +
          '<fieldset id="fs" disabled><legend><input id="inLeg" name="leg" value="l"></legend>' +
          '<input id="dis" name="dis" value="d">' +
          '<select id="sel" name="sel" disabled><option id="opt" value="o">o</option></select></fieldset>' +
          '<label id="sl" for="cb">V</label>' +
          '<input id="cb" name="cb" type="checkbox">' +
          '<button id="go" name="go" value="on">Go</button></form>' +
          '<input id="other" name="other" value="3">' +
          '<input id="otherForm" name="otherForm" value="4" form="otherF">' +
          '<form id="otherF"></form>';
        var mr = document.getElementById('mradio'), rsr = mr.attachShadow({ mode: 'open' });
        rsr.innerHTML = '<form id="rf"><input type="radio" name="r" id="r1" value="1" checked>' +
          '<input type="radio" name="r" id="r2" value="2"></form>';
    "#;

    #[test]
    fn same_tree_form_association_in_shadow_and_chrome_isolation() {
        // Chrome 159: form owner, form.elements, form=, label[for] and
        // fieldset/select :disabled resolve inside the element's own tree only.
        let mut rt = runtime(
            r#"<!doctype html><body>
            <form id="lightForm" action="/x"><my-field id="f1"></my-field></form>
            <fieldset id="lightFs" disabled><div id="fsh"></div></fieldset>
            <div id="slotHost"><input id="slottedInput" name="slotted" value="9"></div>
            <label id="lightLabel" for="shadowInput">Light label</label>
            <my-form id="mform"></my-form>
            <my-radio id="mradio"></my-radio></body>"#,
        );
        eval(&mut rt, SETUP);
        assert_eq!(
            eval(
                &mut rt,
                "[document.getElementById('f1').shadowRoot.getElementById('shadowInput').form === null, new FormData(document.getElementById('lightForm')).getAll('a').length, document.getElementById('lightForm').elements.length].join('|')"
            ),
            "true|0|0"
        );
        assert_eq!(
            eval(
                &mut rt,
                "[document.getElementById('fsh').shadowRoot.getElementById('fsInput').matches(':disabled'), document.getElementById('fsh').shadowRoot.getElementById('fsInput').willValidate].join('|')"
            ),
            "false|true"
        );
        assert_eq!(
            eval(
                &mut rt,
                "[document.getElementById('slottedInput').form === null, new FormData(document.getElementById('slotHost').shadowRoot.getElementById('slotForm')).getAll('slotted').length].join('|')"
            ),
            "true|0"
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var sr = document.getElementById('mform').shadowRoot;
                  var sf = sr.getElementById('sf'), v = sr.getElementById('v');
                  var req = sr.getElementById('req'), ext = sr.getElementById('ext');
                  var other = sr.getElementById('other'), otherForm = sr.getElementById('otherForm');
                  var dis = sr.getElementById('dis'), inLeg = sr.getElementById('inLeg');
                  var sel = sr.getElementById('sel'), opt = sr.getElementById('opt');
                  var out = [v.form === sf, ext.form === sf, other.form === null, otherForm.form === sr.getElementById('otherF')];
                  out.push(sf.elements.length, sf.elements[0] === req, Array.from(sf.elements).indexOf(v) >= 0);
                  out.push(String(new URLSearchParams(new FormData(sf))));
                  out.push(dis.matches(':disabled'), inLeg.matches(':disabled'), sel.matches(':disabled'), opt.matches(':disabled'));
                  out.push(req.willValidate, sf.checkValidity());
                  req.value = 'r';
                  var seen = 0;
                  sf.addEventListener('submit', function(e){ e.preventDefault(); seen++; });
                  sf.requestSubmit();
                  out.push(seen);
                  sf.reset();
                  out.push(v.value, req.value);
                  sr.getElementById('sl').click();
                  out.push(sr.getElementById('cb').checked);
                  return out.join('|');
                })()"#
            ),
            "true|true|true|true|9|true|true|req=&v=1&ext=2&leg=l|true|false|true|true|true|false|1|1||true"
        );
        // The light label never reaches into the shadow tree.
        let label = rt.doc.get_element_by_id("lightLabel").unwrap();
        assert_eq!(labelled_control(&rt.doc, label), None);
        // Same-tree label[for] reaches the shadow checkbox.
        let (_, shadow_label) = shadow_ids(&rt, "mform", "label", "sl");
        let (_, shadow_cb) = shadow_ids(&rt, "mform", "input", "cb");
        assert_eq!(labelled_control(&rt.doc, shadow_label), Some(shadow_cb));
    }

    #[test]
    fn click_activates_shadow_wrappers_through_the_composed_path() {
        let mut rt = runtime(
            r#"<!doctype html><body>
            <my-check id="mc"><span id="accept">Accept</span></my-check>
            <my-link id="lk"><span id="go">Go</span></my-link>
            <label id="lightLabel"><my-check id="mc2"></my-check> Accept</label></body>"#,
        );
        eval(
            &mut rt,
            r##"
            var mc = document.getElementById('mc'), sr = mc.attachShadow({ mode: 'open' });
            sr.innerHTML = '<label><input type="checkbox" id="cb"><slot></slot></label>';
            var lk = document.getElementById('lk'), lsr = lk.attachShadow({ mode: 'open' });
            lsr.innerHTML = '<a id="la" href="#done">x<slot></slot></a>';
            var mc2 = document.getElementById('mc2'), sr2 = mc2.attachShadow({ mode: 'open' });
            sr2.innerHTML = '<label><input type="checkbox" id="cb2"><slot></slot></label>';
            "##,
        );
        let accept = rt.doc.get_element_by_id("accept").unwrap();
        assert!(!click(&mut rt, accept, DomEventInit::default()));
        assert_eq!(
            eval(&mut rt, "document.getElementById('mc').shadowRoot.getElementById('cb').checked"),
            "true",
            "slotted text activates the shadow label's checkbox"
        );

        let go = rt.doc.get_element_by_id("go").unwrap();
        let link = std::iter::once(go)
            .chain(composed_ancestors(&rt.doc, go))
            .find_map(|n| {
                rt.doc
                    .as_element(n)
                    .filter(|e| e.tag_name == "a")
                    .map(|_| n)
            })
            .expect("shadow anchor in the composed chain");
        assert!(rt.doc.tree_root(link) != rt.doc.root());
        assert!(!click(&mut rt, go, DomEventInit::default()));

        // Chrome 159: `<label><my-check> Accept</label>` has no labelable
        // descendant, so clicking the wrapping light label does nothing.
        let light_label = rt.doc.get_element_by_id("lightLabel").unwrap();
        assert!(!click(&mut rt, light_label, DomEventInit::default()));
        assert_eq!(
            eval(&mut rt, "document.getElementById('mc2').shadowRoot.getElementById('cb2').checked"),
            "false"
        );
    }

    #[test]
    fn disabled_state_respects_enableable_tags_and_shadow_boundaries() {
        let mut rt = runtime(
            r##"<!doctype html><body>
            <a id="link" href="#x">link</a>
            <fieldset id="fs" disabled><a id="fslink" href="#x">in fieldset</a>
              <legend><input id="inLeg" name="leg"></legend>
              <input id="dis" name="d"><select id="sel" disabled><option id="opt" value="o">o</option><option id="optg" value="g" disabled>g</option></select>
              <fieldset id="inner"><input id="nested" name="n"></fieldset>
            </fieldset>
            <fieldset id="fs2" disabled><my-input id="host"></my-input></fieldset></body>"##,
        );
        eval(
            &mut rt,
            r#"
            var host = document.getElementById('host');
            var sr = host.attachShadow({ mode: 'open' });
            sr.innerHTML = '<fieldset id="sfs" disabled><input id="sdis" name="sd"><legend><input id="sleg" name="sl"></legend></fieldset>';
            "#,
        );
        let id = |rt: &JsRuntime, id: &str| {
            rt.doc
                .get_element_by_id(id)
                .unwrap_or_else(|| panic!("missing {id}"))
        };
        let link = id(&rt, "link");
        let fslink = id(&rt, "fslink");
        let dis = id(&rt, "dis");
        let in_leg = id(&rt, "inLeg");
        let sel = id(&rt, "sel");
        let opt = id(&rt, "opt");
        let optg = id(&rt, "optg");
        let inner = id(&rt, "inner");
        let nested = id(&rt, "nested");
        assert!(!disabled(&rt.doc, link), "disabled attribute on <a> has no effect");
        assert!(!disabled(&rt.doc, fslink), "a link inside a disabled fieldset is not disabled");
        assert!(disabled(&rt.doc, dis));
        assert!(!disabled(&rt.doc, in_leg), "the first legend child is exempt");
        assert!(disabled(&rt.doc, sel));
        assert!(disabled(&rt.doc, opt));
        assert!(disabled(&rt.doc, optg));
        assert!(disabled(&rt.doc, inner), "nested fieldset is disabled too");
        assert!(disabled(&rt.doc, nested));
        let (_, sdis) = shadow_ids(&rt, "host", "input", "sdis");
        let (_, sleg) = shadow_ids(&rt, "host", "input", "sleg");
        assert!(disabled(&rt.doc, sdis), "fieldset inside the same shadow tree disables shadow input");
        assert!(!disabled(&rt.doc, sleg));
        assert_eq!(
            eval(
                &mut rt,
                "[document.getElementById('host').shadowRoot.getElementById('sdis').matches(':disabled'), document.getElementById('host').shadowRoot.getElementById('sleg').matches(':disabled')].join('|')"
            ),
            "true|false"
        );
    }

    #[test]
    fn labels_and_label_control_match_chrome_159() {
        // Chrome 159 probe: target/agent-tools/chrome-compare/form-idl-debt/
        // probe_idl.py -> out-idl.txt (A labels, B label.control/label.form).
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="f">
              <label id="l1" for="i1">L1</label><input id="i1">
              <label id="l2">L2 <input id="i2"></label>
              <label id="l3" for="i1">L3</label>
            </form>
            <label id="l5" for="i1">L5 outside</label>
            <input id="i5" disabled><label id="l7" for="i5">L7</label>
            <label id="l8"><input id="i6" type="hidden"></label>
            <label id="l11"><input id="i7"><input id="i8"></label>
            <label id="l12"><label id="l13"><input id="i9"></label></label>
            <label id="l15" for="nonlabel">L15</label><div id="nonlabel"></div>
            <label id="l21" for="m1">L21</label><meter id="m1" value="0.5"></meter>
            <label id="l22" for="p1">L22</label><progress id="p1" value="0.5" max="1"></progress>
            <label id="l23" for="o1">L23</label><output id="o1">out</output>
            <input id="i11" type="hidden">
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  var ids = function(nl){ return Array.from(nl).map(function(e){ return e.id; }).join(','); };
                  var i1 = g('i1'), out = [];
                  out.push(ids(i1.labels));
                  out.push(i1.labels === i1.labels);
                  out.push(i1.labels instanceof NodeList);
                  out.push(g('i6').labels === null);
                  out.push(g('i11').labels === null);
                  out.push(ids(g('i2').labels));
                  out.push(g('l11').control.id);
                  out.push(ids(g('i8').labels));
                  out.push(g('l12').control.id);
                  out.push(g('l13').control.id);
                  out.push(g('l15').control === null);
                  out.push(g('l8').control === null);
                  out.push(g('l21').control.id);
                  out.push(g('l22').control.id);
                  out.push(g('l23').control.id);
                  out.push(g('l1').form.id);
                  out.push(g('l7').form === null);
                  out.push('labels' in HTMLInputElement.prototype);
                  out.push('labels' in HTMLMeterElement.prototype);
                  out.push('labels' in HTMLProgressElement.prototype);
                  out.push('labels' in HTMLOutputElement.prototype);
                  out.push('control' in HTMLLabelElement.prototype);
                  out.push('select' in Element.prototype);
                  out.push('setSelectionRange' in HTMLInputElement.prototype);
                  out.push('selectionStart' in HTMLTextAreaElement.prototype);
                  out.push('labels' in HTMLLabelElement.prototype);
                  return out.join('|');
                })()"#,
            ),
            "l1,l3,l5|true|true|true|true|l2|i7||i9|i9|true|true|m1|p1|o1|f|true|true|true|true|true|true|false|true|true|false"
        );
        // Live NodeList: adding/removing a label updates the same object.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var i1 = document.getElementById('i1');
                  var ids = function(){ return Array.from(i1.labels).map(function(e){ return e.id; }).join(','); };
                  var extra = document.createElement('label');
                  extra.id = 'lextra'; extra.htmlFor = 'i1';
                  document.body.appendChild(extra);
                  var added = ids();
                  extra.remove();
                  return added + '|' + ids();
                })()"#,
            ),
            "l1,l3,l5,lextra|l1,l3,l5"
        );
    }

    #[test]
    fn default_value_default_checked_and_type_sanitizer_match_chrome_159() {
        // Chrome 159 probe: form-idl-debt/probe_idl.py -> out-idl.txt
        // (C defaults, D indeterminate, E type sanitizer).
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="df">
              <input id="d1" value="init">
              <input id="d3" type="checkbox" checked>
              <input id="d5" value="attr0">
              <textarea id="ta2">hello</textarea>
              <textarea id="ta3"></textarea>
              <input id="dc1" type="checkbox">
              <input id="dc2" type="checkbox" checked>
              <input id="dc3" type="checkbox">
            </form>
            </body>"##,
        );
        // input defaultValue: attribute reflection, dirty value flag and reset.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var d1 = document.getElementById('d1'), out = [];
                  out.push(d1.value + ':' + d1.defaultValue);
                  d1.defaultValue = 'changed'; out.push(d1.value + ':' + d1.defaultValue);
                  d1.value = 'user'; out.push(d1.value + ':' + d1.defaultValue);
                  d1.defaultValue = 'attr2';
                  out.push(d1.value + ':' + d1.defaultValue + ':' + d1.getAttribute('value'));
                  document.getElementById('df').reset(); out.push(d1.value + ':' + d1.defaultValue);
                  d1.defaultValue = 'attr3'; out.push(d1.value + ':' + d1.defaultValue);
                  d1.value = 'user2'; d1.setAttribute('value', 'attr4');
                  out.push(d1.value + ':' + d1.defaultValue);
                  document.getElementById('df').reset(); out.push(d1.value + ':' + d1.defaultValue);
                  d1.removeAttribute('value'); out.push('[' + d1.value + ']:[' + d1.defaultValue + ']');
                  return out.join('|');
                })()"#,
            ),
            "init:init|changed:changed|user:changed|user:attr2:attr2|attr2:attr2|attr3:attr3|user2:attr4|attr4:attr4|[]:[]"
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  var d2 = document.createElement('input');
                  d2.defaultValue = null; out.push(d2.defaultValue);
                  d2.defaultValue = undefined; out.push(d2.defaultValue);
                  var d3 = document.getElementById('d3');
                  out.push(d3.value + ':' + d3.defaultValue + ':' + d3.defaultChecked);
                  d3.defaultChecked = false;
                  out.push(d3.checked + ':' + d3.defaultChecked + ':' + d3.hasAttribute('checked'));
                  d3.defaultChecked = true;
                  out.push(d3.checked + ':' + d3.defaultChecked + ':' + d3.hasAttribute('checked'));
                  return out.join('|');
                })()"#,
            ),
            "null|undefined|on::true|false:false:false|true:true:true"
        );
        // defaultChecked does not overwrite a dirty checkedness flag; reset clears it.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [], df = document.getElementById('df');
                  var c1 = document.getElementById('dc1');
                  c1.checked = true; c1.defaultChecked = false;
                  out.push(c1.checked + ':' + c1.defaultChecked + ':' + c1.hasAttribute('checked'));
                  df.reset(); out.push(c1.checked + ':' + c1.defaultChecked);
                  var c2 = document.getElementById('dc2');
                  c2.checked = false; c2.defaultChecked = true;
                  out.push(c2.checked + ':' + c2.defaultChecked);
                  df.reset(); out.push(c2.checked + ':' + c2.defaultChecked);
                  var c3 = document.getElementById('dc3');
                  c3.click(); c3.defaultChecked = false;
                  out.push(c3.checked + ':' + c3.defaultChecked);
                  df.reset(); out.push(c3.checked + ':' + c3.defaultChecked);
                  return out.join('|');
                })()"#,
            ),
            "true:false:false|false:false|false:true|true:true|true:false|false:false"
        );
        // Attribute changes while clean update value; dirty values survive; textarea defaultValue = textContent.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [], df = document.getElementById('df');
                  var d5 = document.getElementById('d5');
                  out.push(d5.value + ':' + d5.defaultValue);
                  d5.setAttribute('value', 'attr1'); out.push(d5.value + ':' + d5.defaultValue);
                  d5.value = 'u'; d5.setAttribute('value', 'attr2');
                  out.push(d5.value + ':' + d5.defaultValue);
                  var ta2 = document.getElementById('ta2');
                  out.push(ta2.value + ':' + ta2.defaultValue + ':' + ta2.textContent + ':' + ta2.childNodes.length);
                  ta2.defaultValue = 'world';
                  out.push(ta2.value + ':' + ta2.defaultValue + ':' + ta2.textContent + ':' + ta2.childNodes.length);
                  ta2.value = 'typed'; ta2.defaultValue = 'newdefault';
                  out.push(ta2.value + ':' + ta2.defaultValue + ':' + ta2.textContent);
                  df.reset(); out.push(ta2.value + ':' + ta2.defaultValue + ':' + ta2.textContent);
                  var ta3 = document.getElementById('ta3');
                  out.push('[' + ta3.value + ']:[' + ta3.defaultValue + ']');
                  ta3.defaultValue = 'abc';
                  out.push(ta3.value + ':' + ta3.defaultValue + ':' + ta3.textContent);
                  return out.join('|');
                })()"#,
            ),
            "attr0:attr0|attr1:attr1|u:attr2|hello:hello:hello:1|world:world:world:1|typed:newdefault:newdefault|newdefault:newdefault:newdefault|[]:[]|abc:abc:abc"
        );
        // input/button type sanitizer: raw attribute is kept, IDL value falls back.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  function mk(v){
                    var i = document.createElement('input');
                    if (v !== undefined) i.setAttribute('type', v);
                    return i.type + '/' + i.getAttribute('type');
                  }
                  out.push(mk(undefined)); out.push(mk('')); out.push(mk('foo'));
                  out.push(mk('TEXT')); out.push(mk('TeXt')); out.push(mk(' text '));
                  out.push(mk('checkbox')); out.push(mk('CHECKBOX'));
                  out.push(mk('datetime')); out.push(mk('datetime-local'));
                  out.push(mk(' checkbox ')); out.push(mk('DATE '));
                  var i = document.createElement('input');
                  i.type = 'foo'; out.push(i.type + '/' + i.getAttribute('type'));
                  i.type = 'TEXT'; out.push(i.type + '/' + i.getAttribute('type'));
                  i.type = 'checkbox'; out.push(i.type + '/' + i.getAttribute('type'));
                  i.type = ''; out.push(i.type + '/' + i.getAttribute('type'));
                  function bt(v){
                    var b = document.createElement('button');
                    if (v !== undefined) b.setAttribute('type', v);
                    return b.type + '/' + b.getAttribute('type');
                  }
                  out.push(bt(undefined)); out.push(bt('foo'));
                  out.push(bt('BUTTON')); out.push(bt('')); out.push(bt('reset'));
                  var b = document.createElement('button');
                  b.type = 'foo'; out.push(b.type + '/' + b.getAttribute('type'));
                  b.type = 'BUTTON'; out.push(b.type + '/' + b.getAttribute('type'));
                  return out.join('|');
                })()"#,
            ),
            "text/null|text/|text/foo|text/TEXT|text/TeXt|text/ text |checkbox/checkbox|checkbox/CHECKBOX|text/datetime|datetime-local/datetime-local|text/ checkbox |text/DATE |text/foo|text/TEXT|checkbox/checkbox|text/|submit/null|submit/foo|button/BUTTON|submit/|reset/reset|submit/foo|button/BUTTON"
        );
    }

    #[test]
    fn indeterminate_property_and_pseudo_class_match_chrome_159() {
        // Chrome 159 probes: form-idl-debt/probe_idl.py, probe_ind2.py,
        // probe_ind3.py -> out-idl.txt, out-ind2.txt, out-ind3.txt.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="indf">
              <input type="checkbox" id="ind1">
              <input type="checkbox" id="ind2" checked>
              <input type="checkbox" id="indc">
              <input type="radio" name="indfc" id="indcr">
            </form>
            <input type="radio" id="r1" name="g"><input type="radio" id="r2" name="g">
            <input type="radio" id="rn">
            <input type="radio" name="" id="e1"><input type="radio" name="" id="e2">
            <input type="radio" id="n1"><input type="radio" id="n2">
            <input type="text" id="indt" value="x">
            <progress id="indp"></progress>
            <progress id="indp2" value="0.5"></progress>
            <progress id="indp3" value=""></progress>
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  var out = [];
                  var c = g('ind1');
                  out.push(c.indeterminate + ':' + c.matches(':indeterminate') + ':' + c.checked);
                  c.indeterminate = true;
                  out.push(c.indeterminate + ':' + c.matches(':indeterminate') + ':' + c.checked + ':' + c.matches(':checked') + ':' + c.matches(':valid') + ':' + c.matches(':invalid'));
                  c.click();
                  out.push(c.indeterminate + ':' + c.matches(':indeterminate') + ':' + c.checked + ':' + c.matches(':checked'));
                  var c2 = g('indc'); c2.indeterminate = true;
                  g('indf').reset();
                  out.push(c2.indeterminate + ':' + c2.checked);
                  var c3 = g('ind2'); c3.indeterminate = true;
                  out.push(c3.checked + ':' + c3.matches(':checked') + ':' + c3.matches(':indeterminate'));
                  var r1 = g('r1'), r2 = g('r2');
                  out.push(r1.matches(':indeterminate') + ':' + r2.matches(':indeterminate'));
                  r1.checked = true;
                  out.push(r1.matches(':indeterminate') + ':' + r2.matches(':indeterminate'));
                  out.push(g('rn').matches(':indeterminate'));
                  var t = g('indt'); t.indeterminate = true;
                  out.push(t.indeterminate + ':' + t.matches(':indeterminate'));
                  out.push(g('indp').matches(':indeterminate') + ':' + g('indp2').matches(':indeterminate') + ':' + g('indp3').matches(':indeterminate'));
                  var e1 = g('e1'), e2 = g('e2');
                  out.push(e1.matches(':indeterminate') + ':' + e2.matches(':indeterminate'));
                  e1.checked = true;
                  out.push(e1.matches(':indeterminate') + ':' + e2.matches(':indeterminate'));
                  var n1 = g('n1'), n2 = g('n2');
                  n1.checked = true;
                  out.push(n1.matches(':indeterminate') + ':' + n2.matches(':indeterminate'));
                  return out.join('|');
                })()"#,
            ),
            "false:false:false|true:true:false:false:true:false|false:false:true:true|true:false|true:false:true|true:true|false:false|true|true:false|true:false:false|true:true|false:true|false:true"
        );
    }

    #[test]
    fn selection_api_types_methods_and_ranges_match_chrome_159() {
        // Chrome 159 probes: form-idl-debt/probe_selection*.py ->
        // out-selection.txt, out-selection2.txt, out-selection3.txt, out-selection4.txt.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="sf">
              <input id="t" value="hello">
              <textarea id="ta">hello</textarea>
              <input id="t2" value="hello">
            </form>
            </body>"##,
        );
        // Basic start/end/direction transitions on a text input.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var t = document.getElementById('t'), ta = document.getElementById('ta'), out = [];
                  function sel(){ return t.selectionStart + ':' + t.selectionEnd + ':' + t.selectionDirection; }
                  function err(fn){ try { fn(); return 'ok'; } catch(e){ return e.name; } }
                  out.push(sel());
                  out.push(String(t.textLength) + ':' + ta.textLength);
                  t.setSelectionRange(1, 3); out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); out.push(sel());
                  t.setSelectionRange(1, 3, 'forward'); out.push(sel());
                  t.setSelectionRange(1, 3, 'foo'); out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.setSelectionRange(1, 3, 'foo'); out.push(sel());
                  t.setSelectionRange(2, 2, 'backward'); out.push(sel());
                  t.setSelectionRange(3, 1); out.push(sel());
                  t.setSelectionRange(-2, 99); out.push(sel());
                  out.push(err(function(){ t.setSelectionRange(2); }));
                  out.push(err(function(){ t.setSelectionRange(); }));
                  t.select(); out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.setSelectionRange(4, 4); out.push(sel());
                  t.setSelectionRange(1, 3); t.selectionStart = 4; out.push(sel());
                  t.setSelectionRange(1, 3); t.selectionEnd = 0; out.push(sel());
                  t.setSelectionRange(1, 3); t.selectionEnd = 99; out.push(sel());
                  t.setSelectionRange(1, 3); t.selectionStart = -5; out.push(sel());
                  t.setSelectionRange(1, 3); t.selectionStart = null; out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.selectionStart = 1; out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.selectionEnd = 3; out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.selectionDirection = 'none'; out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.selectionDirection = 'forward'; out.push(sel());
                  t.setSelectionRange(1, 3, 'backward'); t.selectionDirection = 'foo'; out.push(sel());
                  return out.join('|');
                })()"#,
            ),
            "0:0:forward|undefined:5|1:3:forward|1:3:backward|1:3:forward|1:3:forward|1:3:forward|2:2:backward|1:1:forward|5:5:forward|TypeError|TypeError|0:5:forward|4:4:forward|4:4:forward|0:0:forward|1:5:forward|5:5:forward|0:3:forward|1:3:backward|1:3:backward|1:3:forward|1:3:forward|1:3:forward"
        );
        // Non-text input types return null and throw InvalidStateError;
        // textarea and the text-like input types support selection.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  function err(fn){ try { fn(); return 'ok'; } catch(e){ return e.name; } }
                  var bad = ['email','number','date','time','month','week','datetime-local','hidden','checkbox','radio','range','color','file','submit','image','reset','button'];
                  for (var i = 0; i < bad.length; i++) {
                    var e = document.createElement('input');
                    e.setAttribute('type', bad[i]); e.setAttribute('value', '123');
                    var r = [e.selectionStart === null, e.selectionEnd === null, e.selectionDirection === null].join('');
                    r += err(function(){ e.setSelectionRange(1, 2); });
                    r += err(function(){ e.setRangeText('X'); });
                    r += err(function(){ e.selectionStart = 2; });
                    r += err(function(){ e.selectionEnd = 2; });
                    r += err(function(){ e.selectionDirection = 'backward'; });
                    r += ':' + err(function(){ e.select(); }) + ':' + String(e.selectionStart);
                    out.push(bad[i] + '=' + r);
                  }
                  var good = ['text','search','url','tel','password'];
                  for (var i = 0; i < good.length; i++) {
                    var e = document.createElement('input');
                    e.setAttribute('type', good[i]); e.setAttribute('value', 'hello');
                    e.setSelectionRange(1, 3);
                    out.push(good[i] + '=' + e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection);
                  }
                  return out.join('|');
                })()"#,
            ),
            "email=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|number=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|date=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|time=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|month=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|week=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|datetime-local=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|hidden=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|checkbox=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|radio=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|range=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|color=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|file=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|submit=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|image=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|reset=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|button=truetruetrueInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateErrorInvalidStateError:ok:null|text=1:3:forward|search=1:3:forward|url=1:3:forward|tel=1:3:forward|password=1:3:forward"
        );
        // setRangeText modes, bounds, WebIDL unsigned conversion and UTF-16 offsets.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  function err(fn){ try { fn(); return 'ok'; } catch(e){ return e.name; } }
                  function sel(e){ return e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection; }
                  function mk(){ var e = document.createElement('input'); e.setAttribute('value', 'hello'); e.setSelectionRange(1, 3); return e; }
                  var e = mk(); e.setRangeText('XY'); out.push(e.value + ':' + sel(e));
                  e = document.createElement('input'); e.setAttribute('value', 'hello'); e.setSelectionRange(4, 4);
                  e.setRangeText('XY', 1, 3); out.push(e.value + ':' + sel(e));
                  var modes = ['select', 'start', 'end', 'preserve'];
                  for (var i = 0; i < modes.length; i++) {
                    e = mk(); e.setRangeText('XY', 1, 3, modes[i]);
                    out.push(modes[i] + '=' + e.value + ':' + sel(e));
                  }
                  e = mk(); out.push(err(function(){ e.setRangeText('X', 0, 1, 'foo'); }));
                  e = mk(); out.push(err(function(){ e.setRangeText('X', 3, 1); }));
                  e = document.createElement('input'); e.setAttribute('value', 'hello'); e.setSelectionRange(0, 0);
                  e.setRangeText('X', 10, 20); out.push(e.value + ':' + sel(e));
                  e = mk(); e.setRangeText('X', 2, 2); out.push(e.value + ':' + sel(e));
                  e = mk(); out.push(err(function(){ e.setRangeText(); }));
                  e = mk(); out.push(err(function(){ e.setRangeText('XY', 1); }));
                  e = document.createElement('input'); e.setAttribute('value', 'a' + String.fromCodePoint(0x1F600) + 'b');
                  e.setSelectionRange(1, 3);
                  out.push(e.selectionStart + ':' + e.selectionEnd);
                  e.setRangeText('X'); out.push(e.value);
                  var s = document.createElement('input'); s.setAttribute('type', 'search'); s.setAttribute('value', 'hello');
                  s.setRangeText('XY'); out.push(s.value + ':' + sel(s));
                  var ta = document.createElement('textarea'); ta.textContent = 'hello';
                  ta.setRangeText('XY'); out.push(ta.value + ':' + sel(ta));
                  var ta2 = document.createElement('textarea'); ta2.textContent = 'hello'; ta2.setSelectionRange(1, 3);
                  ta2.setRangeText('XY', 1, 3, 'end'); out.push(ta2.value + ':' + sel(ta2));
                  return out.join('|');
                })()"#,
            ),
            "hXYlo:1:3:forward|hXYlo:4:4:forward|select=hXYlo:1:3:forward|start=hXYlo:1:1:forward|end=hXYlo:3:3:forward|preserve=hXYlo:1:3:forward|TypeError|IndexSizeError|helloX:0:0:forward|heXllo:1:4:forward|TypeError|TypeError|1:3|aXb|XYhello:0:0:forward|XYhello:0:0:forward|hXYlo:3:3:forward"
        );
        // Selection survives reset/defaultValue/attribute changes; value setter moves it to the end.
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [], df = document.getElementById('sf');
                  function sel(e){ return e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection; }
                  var i = document.createElement('input'); i.setAttribute('value', 'hello'); df.appendChild(i);
                  i.setSelectionRange(1, 3, 'backward'); df.reset(); out.push(sel(i));
                  var j = document.createElement('input'); j.setAttribute('value', 'hello');
                  j.setSelectionRange(1, 3, 'backward'); j.defaultValue = 'world';
                  out.push(j.value + '/' + sel(j));
                  var k = document.createElement('input'); k.setAttribute('value', 'hello');
                  k.setSelectionRange(1, 3, 'backward'); k.setAttribute('value', 'other');
                  out.push(k.value + '/' + sel(k));
                  var t = document.getElementById('t2');
                  t.setSelectionRange(1, 3, 'backward'); t.value = 'hello'; out.push(sel(t));
                  t.value = 'hello2'; out.push(sel(t));
                  var ta2 = document.createElement('textarea'); ta2.textContent = 'hello';
                  ta2.setSelectionRange(1, 3, 'backward'); ta2.defaultValue = 'world';
                  out.push(ta2.value + '/' + sel(ta2));
                  return out.join('|');
                })()"#,
            ),
            "1:3:backward|world/1:3:backward|other/1:3:backward|1:3:backward|6:6:forward|world/0:0:forward"
        );
    }

    #[test]
    fn validity_barred_elements_and_radio_groups_match_chrome_159() {
        // Chrome 159 probes: form-idl-debt/probe_validity_css.py,
        // probe_validity2.py, probe_validity3.py -> out-validity*.txt.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="vf">
              <input id="req" required>
              <input id="disReq" required disabled>
              <input id="roReq" required readonly>
              <input id="hiddenReq" type="hidden" required>
              <input id="imageReq" type="image" required>
              <input id="submit" type="submit">
              <input id="button" type="button">
              <input id="cbRo" type="checkbox" required readonly>
              <input id="cbDis" type="checkbox" required disabled>
              <input id="radioNoname" type="radio" required>
              <input id="radioSolo" type="radio" required name="solo">
              <input id="radioG1" type="radio" required name="grp"><input id="radioG2" type="radio" name="grp">
              <input id="numberReq" type="number" required>
              <input id="numberOutDis" type="number" min="0" max="10" value="20" disabled>
              <input id="emailBad" type="email" value="bad">
              <input id="emailBadDis" type="email" value="bad" disabled>
              <input id="patternBad" required pattern="[a-z]+" value="123">
              <input id="patternGood" pattern="[a-z]+" value="abc">
              <select id="selReq" required><option value=""></option><option value="a">A</option></select>
              <select id="selDis" required disabled><option value=""></option></select>
              <textarea id="taReq" required></textarea>
              <textarea id="taDis" required disabled></textarea>
              <button id="btnReq" required></button>
              <output id="out" required>out</output>
              <input id="fileDis" type="file" required disabled>
              <input id="dlList" required list="dl">
              <datalist id="dl"><input id="dlChild" required></datalist>
              <fieldset disabled><input id="fsDis" required></fieldset>
            </form>
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  var ids = ['req','disReq','roReq','hiddenReq','imageReq','submit','button',
                    'cbRo','cbDis','radioNoname','radioSolo','radioG1','radioG2',
                    'numberReq','numberOutDis','emailBad','emailBadDis','patternBad',
                    'selReq','selDis','taReq','taDis','btnReq','out','fileDis',
                    'dlList','dlChild','fsDis'];
                  for (var i = 0; i < ids.length; i++) {
                    var e = document.getElementById(ids[i]), v = e.validity;
                    var row = [e.willValidate, v.valid, v.valueMissing, v.typeMismatch,
                      v.patternMismatch, v.rangeUnderflow, v.rangeOverflow, v.stepMismatch,
                      v.badInput, v.customError, e.checkValidity()];
                    out.push(ids[i] + '=' + row.map(String).join(','));
                  }
                  return out.join('|');
                })()"#,
            ),
            "req=true,false,true,false,false,false,false,false,false,false,false|disReq=false,true,false,false,false,false,false,false,false,false,true|roReq=false,true,false,false,false,false,false,false,false,false,true|hiddenReq=false,true,false,false,false,false,false,false,false,false,true|imageReq=false,true,false,false,false,false,false,false,false,false,true|submit=true,true,false,false,false,false,false,false,false,false,true|button=false,true,false,false,false,false,false,false,false,false,true|cbRo=false,false,true,false,false,false,false,false,false,false,true|cbDis=false,false,true,false,false,false,false,false,false,false,true|radioNoname=true,true,false,false,false,false,false,false,false,false,true|radioSolo=true,false,true,false,false,false,false,false,false,false,false|radioG1=true,false,true,false,false,false,false,false,false,false,false|radioG2=true,false,true,false,false,false,false,false,false,false,false|numberReq=true,false,true,false,false,false,false,false,false,false,false|numberOutDis=false,false,false,false,false,false,true,false,false,false,true|emailBad=true,false,false,true,false,false,false,false,false,false,false|emailBadDis=false,false,false,true,false,false,false,false,false,false,true|patternBad=true,false,false,false,true,false,false,false,false,false,false|selReq=true,false,true,false,false,false,false,false,false,false,false|selDis=false,false,true,false,false,false,false,false,false,false,true|taReq=true,false,true,false,false,false,false,false,false,false,false|taDis=false,true,false,false,false,false,false,false,false,false,true|btnReq=true,true,false,false,false,false,false,false,false,false,true|out=false,true,false,false,false,false,false,false,false,false,true|fileDis=false,false,true,false,false,false,false,false,false,false,true|dlList=true,false,true,false,false,false,false,false,false,false,false|dlChild=false,false,true,false,false,false,false,false,false,false,true|fsDis=false,true,false,false,false,false,false,false,false,false,true"
        );
        // CSS pattern validation uses the full ferrum_js regexp engine via
        // the callback installed by JsRuntime initialization.
        assert_eq!(
            eval(
                &mut rt,
                "[document.getElementById('patternBad').matches(':invalid'), document.getElementById('patternGood').matches(':valid'), document.getElementById('patternBad').matches(':valid'), document.getElementById('patternGood').matches(':invalid')].join('|')"
            ),
            "true|true|false|false"
        );
        // Barred controls: IDL validity and CSS :valid/:invalid agree with the
        // Chrome 159 measurements (barred inputs match neither pseudo-class
        // even when validity.valid is false or true).
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var ids = ['req','disReq','roReq','hiddenReq','imageReq','submit','button',
                    'cbRo','cbDis','radioNoname','numberOutDis','emailBadDis','selDis','taDis',
                    'dlChild','fsDis'];
                  return ids.map(function(id){
                    var e = document.getElementById(id);
                    return id + '=' + [e.willValidate, e.matches(':valid'), e.matches(':invalid'), e.validity.valid].join(',');
                  }).join('|');
                })()"#,
            ),
            "req=true,false,true,false|disReq=false,false,false,true|roReq=false,false,false,true|hiddenReq=false,false,false,true|imageReq=false,false,false,true|submit=true,true,false,true|button=false,false,false,true|cbRo=false,false,false,false|cbDis=false,false,false,false|radioNoname=true,true,false,true|numberOutDis=false,false,false,false|emailBadDis=false,false,false,false|selDis=false,false,false,false|taDis=false,false,false,true|dlChild=false,false,false,false|fsDis=false,false,false,true"
        );
    }

    #[test]
    fn set_range_text_fresh_text_input_matches_chrome_159() {
        // Chrome 159 probe: form-idl-debt/probe_min.py -> out-min.txt and
        // probe_selection2.py -> out-selection2.txt. A fresh input type=text
        // whose selection was never initialized replaces the whole value in
        // setRangeText even with explicit start/end; focus, setSelectionRange,
        // value setter and other text-like types behave normally.
        let mut rt = runtime("<!doctype html><body></body>");
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  function mk(type){
                    var e = document.createElement('input');
                    if (type !== undefined) e.setAttribute('type', type);
                    e.setAttribute('value', 'hello');
                    return e;
                  }
                  function sel(e){ return e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection; }
                  function err(fn){ try { fn(); return 'ok'; } catch(ex){ return ex.name; } }
                  var e = mk();
                  e.setRangeText('XY');
                  out.push(e.value + ':' + sel(e));
                  e = mk('text');
                  e.setRangeText('X', 0, 2, 'select');
                  out.push(e.value + ':' + sel(e));
                  e = mk();
                  e.setSelectionRange(0, 0);
                  e.setRangeText('X', 0, 2, 'select');
                  out.push(e.value + ':' + sel(e));
                  e = mk('text');
                  document.body.appendChild(e);
                  e.focus();
                  e.setRangeText('X', 0, 2, 'select');
                  out.push(e.value + ':' + sel(e));
                  e = mk();
                  e.value = 'hello';
                  e.setRangeText('X', 0, 2, 'select');
                  out.push(e.value + ':' + sel(e));
                  e = mk('search');
                  e.setRangeText('X', 0, 2, 'select');
                  out.push(e.value + ':' + sel(e));
                  e = mk('text');
                  out.push(err(function(){ e.setRangeText('X', 3, 1); }));
                  return out.join('|');
                })()"#,
            ),
            "XY:0:0:forward|X:0:1:forward|Xllo:0:1:forward|Xllo:0:1:forward|Xllo:0:1:forward|Xllo:0:1:forward|IndexSizeError"
        );
    }

    #[test]
    fn label_activation_forwards_to_meter_output_and_progress_without_recursion() {
        // Chrome 159 probe: target/agent-tools/chrome-compare/editing-probe/
        // form-debt-r3/label_probe.py -> probe.out. Clicking a label whose
        // labelled control is a meter, output or progress fires the label
        // click, then a bubbling click on the control; it must not forward
        // back to the ancestor label forever.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <label id="lm"><meter id="m" value="0.5"></meter></label>
            <label id="lo"><output id="o">out</output></label>
            <label id="lp"><progress id="p" value="0.5" max="1"></progress></label>
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  function trace(fn){
                    var seen = [];
                    var on = function(e){ seen.push(e.target.id); };
                    document.addEventListener('click', on);
                    fn();
                    document.removeEventListener('click', on);
                    return seen.join(',');
                  }
                  return [
                    trace(function(){ g('lm').click(); }),
                    trace(function(){ g('m').click(); }),
                    trace(function(){ g('lo').click(); }),
                    trace(function(){ g('o').click(); }),
                    trace(function(){ g('lp').click(); }),
                    trace(function(){ g('p').click(); })
                  ].join('|');
                })()"#,
            ),
            "lm,m|m|lo,o|o|lp,p|p"
        );
    }

    #[test]
    fn canceled_checkbox_click_restores_indeterminate_state() {
        // Chrome 159 probe: .../form-debt-r3/label_probe.py -> probe.out.
        // A canceled click restores both checkedness and indeterminate.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <input id="c" type="checkbox">
            <label id="lb"><input id="c2" type="checkbox"></label>
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  function cancel(id){
                    var e = document.getElementById(id);
                    e.addEventListener('click', function(ev){ ev.preventDefault(); });
                    e.indeterminate = true;
                    e.click();
                    return e.indeterminate + ':' + e.checked + ':' + e.matches(':indeterminate') + ':' + e.matches(':checked');
                  }
                  out.push(cancel('c'));
                  var c2 = document.getElementById('c2');
                  c2.indeterminate = true;
                  c2.addEventListener('click', function(ev){ ev.preventDefault(); });
                  document.getElementById('lb').click();
                  out.push(c2.indeterminate + ':' + c2.checked + ':' + c2.matches(':indeterminate'));
                  var c3 = document.createElement('input');
                  c3.type = 'checkbox';
                  document.body.appendChild(c3);
                  c3.indeterminate = true;
                  c3.click();
                  out.push(c3.indeterminate + ':' + c3.checked);
                  return out.join('|');
                })()"#,
            ),
            "true:false:true:false|true:false:true|false:true"
        );
    }

    #[test]
    fn attribute_value_change_remaps_utf16_selection_offsets() {
        // Chrome 159 probe: .../form-debt-r3/label_probe.py -> probe.out.
        // Clean value-attribute updates keep UTF-16 selection offsets (not
        // UTF-8 byte offsets), clamping to the new value length.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <input id="s" value="abcd">
            <input id="t" value="éx">
            <input id="u" value="abcd">
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  function sel(e){ return e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection; }
                  var s = document.getElementById('s');
                  s.setSelectionRange(2, 3, 'backward');
                  s.defaultValue = 'éabc';
                  out.push(s.value + '/' + sel(s));
                  var t = document.getElementById('t');
                  t.setSelectionRange(2, 2);
                  t.setAttribute('value', 'abcd');
                  out.push(t.value + '/' + sel(t));
                  var u = document.getElementById('u');
                  u.setSelectionRange(3, 4);
                  u.setAttribute('value', 'é');
                  out.push(u.value + '/' + sel(u));
                  return out.join('|');
                })()"#,
            ),
            "éabc/2:3:backward|abcd/2:2:forward|é/1:1:forward"
        );
    }

    #[test]
    fn default_checked_radio_group_exclusivity_matches_chrome_159() {
        // Chrome 159 probe: .../form-debt-r4/probe.py -> probe4.out.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="f">
              <input type="radio" name="g" id="a" checked>
              <input type="radio" name="g" id="b">
            </form>
            <form id="f2"><input type="radio" name="g" id="c" checked></form>
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  var a = g('a'), b = g('b'), c = g('c'), f = g('f');
                  var out = [];
                  function states(){ return [a.checked, b.checked, c.checked].join(':'); }
                  out.push(states());
                  out.push(a.defaultChecked + ':' + b.defaultChecked);
                  b.defaultChecked = true;
                  out.push(states());
                  out.push(a.defaultChecked + ':' + b.defaultChecked + ':' + b.hasAttribute('checked'));
                  var data = new FormData(f).getAll('g');
                  out.push(data.length + ':' + data.join(','));
                  b.defaultChecked = false;
                  out.push(states());
                  out.push(String(b.hasAttribute('checked')));
                  a.defaultChecked = false;
                  a.defaultChecked = true;
                  out.push([a.checked, b.checked].join(':'));
                  b.defaultChecked = true;
                  out.push(states());
                  return out.join('|');
                })()"#,
            ),
            "true:false:true|true:false|false:true:true|true:true:true|1:on|false:false:true|false|false:false|false:true:true"
        );
    }

    #[test]
    fn reset_selection_follows_value_change_like_chrome_159() {
        // Chrome 159 probes: .../form-debt-r4/probe2.py -> probe2.out,
        // probe3.py -> probe3.out. reset() keeps selection only when the
        // restored default equals the current value; a changed value moves
        // the caret to the end and resets the direction to forward.
        let mut rt = runtime(
            r##"<!doctype html><body>
            <form id="f1"><input id="i1" value="éabc"></form>
            <form id="f2"><input id="i2" value="éabc"></form>
            <form id="f3"><input id="i3" value="é"></form>
            <form id="f4"><textarea id="t1">éabc</textarea></form>
            </body>"##,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  function sel(e){ return e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection; }
                  var out = [];
                  var i1 = g('i1');
                  i1.setSelectionRange(2, 3, 'backward');
                  g('f1').reset();
                  out.push('clean=' + i1.value + '/' + sel(i1));
                  var i2 = g('i2');
                  i2.value = 'abcd';
                  i2.setSelectionRange(2, 3, 'backward');
                  g('f2').reset();
                  out.push('dirty=' + i2.value + '/' + sel(i2));
                  var i3 = g('i3');
                  i3.value = 'abcd';
                  i3.setSelectionRange(3, 4);
                  g('f3').reset();
                  out.push('clamp=' + i3.value + '/' + sel(i3));
                  var t1 = g('t1');
                  t1.value = 'abcd';
                  t1.setSelectionRange(2, 3, 'backward');
                  g('f4').reset();
                  out.push('ta=' + t1.value + '/' + sel(t1));
                  return out.join('|');
                })()"#,
            ),
            "clean=éabc/2:3:backward|dirty=éabc/4:4:forward|clamp=é/1:1:forward|ta=éabc/4:4:forward"
        );
    }

    #[test]
    fn detached_label_tree_root_is_included_in_labels() {
        let mut rt = runtime("<!doctype html><body></body>");
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var out = [];
                  var label = document.createElement('label');
                  label.innerHTML = '<input>';
                  var input = label.firstChild;
                  out.push(label.control === input);
                  out.push(input.labels.length);
                  out.push(Array.from(input.labels)[0] === label);
                  var l2 = document.createElement('label');
                  l2.innerHTML = '<input>';
                  document.body.appendChild(l2);
                  var i2 = l2.firstChild;
                  var list = i2.labels;
                  out.push(list.length);
                  l2.remove();
                  out.push(list.length);
                  out.push(Array.from(list)[0] === l2);
                  return out.join(':');
                })()"#,
            ),
            "true:1:true:1:1:true"
        );
    }
}
