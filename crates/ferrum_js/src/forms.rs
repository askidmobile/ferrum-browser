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
        "number" => e.number_idl_value(),
        "date" | "time" | "datetime-local" | "month" | "week" if e.bad_input => {
            String::new()
        }
        "output" => doc.text_content(id),
        _ => e.input_value.clone(),
    }
}
/// Chrome 159: `HTMLOutputElement` keeps a default value snapshot in
/// `input_value` once `value` is set (`dirty_value`), while `value` and the
/// text content always stay synchronized.
pub(crate) fn output_default_value(rt: &JsRuntime, id: NodeId) -> String {
    match rt.doc.as_element(id) {
        Some(e) if e.dirty_value => e.input_value.clone(),
        _ => rt.doc.text_content(id),
    }
}

pub(crate) fn set_output_text(rt: &mut JsRuntime, id: NodeId, text: &str) {
    rt.doc.mutations.begin_children(id);
    while let Some(child) = rt.doc.nodes.get(id.0).and_then(|n| n.first_child) {
        if !rt.doc.contains(child) {
            rt.doc.clear_children(id);
            break;
        }
        crate::frames::live::detach_in_mirror(rt, child);
        crate::dom_traversal_range::notify_dom_pre_remove(rt, child);
        let before = rt.doc.nodes.get(id.0).and_then(|n| n.first_child);
        rt.doc.detach(child);
        if rt.doc.nodes.get(id.0).and_then(|n| n.first_child) == before {
            break;
        }
    }
    if !text.is_empty() {
        let tid = rt.doc.create_text(text);
        rt.doc.append_child(id, tid);
        crate::dom_traversal_range::notify_dom_post_insert(rt, id, 0);
    }
    rt.doc.end_children(id);
    rt.doc.mark_tree_mutated(id);
    rt.dom_mutated = true;
}

pub(crate) fn set_output_value(rt: &mut JsRuntime, id: NodeId, text: &str) {
    let dirty = rt
        .doc
        .as_element(id)
        .is_some_and(|e| e.dirty_value);
    if !dirty {
        let current = rt.doc.text_content(id);
        if let Some(e) = rt.doc.as_element_mut(id) {
            e.input_value = current;
            e.dirty_value = true;
        }
    }
    set_output_text(rt, id, text);
}

pub(crate) fn set_output_default_value(rt: &mut JsRuntime, id: NodeId, text: &str) {
    let dirty = rt
        .doc
        .as_element(id)
        .is_some_and(|e| e.dirty_value);
    if let Some(e) = rt.doc.as_element_mut(id) {
        e.input_value = text.to_owned();
    }
    if dirty {
        rt.dom_mutated = true;
    } else {
        set_output_text(rt, id, text);
    }
}

/// Labelable-element helper shared by `labels`: HTML form controls that can be
/// associated with a `<label>` (HTML §4.10.2). Used by output/progress/meter
/// now and ready to be reused by input/select/textarea/button.
/// HTML labelable elements: button, input (not hidden), meter, output,
/// progress, select and textarea (HTML §4.10.2, Chrome 159).
pub fn is_labelable(el: &ElementData) -> bool {
    match el.tag_name.as_str() {
        "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
        "input" => control_kind(el) != "hidden",
        _ => false,
    }
}

/// Chrome 159: each `<label>` has at most one labeled control. A label with a
/// `for` attribute resolves the first element with that id in its own tree
/// (document or shadow tree) and only associates if that element is
/// labelable; otherwise the first labelable descendant in tree order is its
/// control. Empty `for` matches nothing and suppresses implicit association.
pub fn label_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    let el = doc.as_element(label)?;
    if el.tag_name != "label" {
        return None;
    }
    let root = doc.tree_root(label);
    if let Some(target) = doc.get_attribute(label, "for") {
        if !is_document_or_shadow_root(doc, root) {
            return None;
        }
        let first = find_element_by_id_in_tree(doc, root, &target)?;
        return is_labelable(doc.as_element(first)?).then_some(first);
    }
    doc.descendants(label)
        .into_iter()
        .find(|&n| doc.as_element(n).is_some_and(is_labelable))
}

/// Chrome 159: labels resolve inside the control's own tree (document or
/// shadow tree), like form association, and are reported in tree order only
/// when the label's resolved control is this exact node.
/// Chrome 159: labels resolve inside the control's own TreeScope (Document or
/// ShadowRoot) and are reported in tree order only when the label's resolved
/// control is this exact node. Detached subtrees and DocumentFragments yield an
/// empty NodeList across all 7 labelable controls.
pub fn labels(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let Some(el) = doc.as_element(id) else {
        return Vec::new();
    };
    if !is_labelable(el) {
        return Vec::new();
    }
    let root = doc.tree_root(id);
    if !is_document_or_shadow_root(doc, root) {
        return Vec::new();
    }
    doc.descendants(root)
        .into_iter()
        .filter(|&n| {
            doc.as_element(n).is_some_and(|e| e.tag_name == "label")
                && label_control(doc, n) == Some(id)
        })
        .collect()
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
            bubbles: !matches!(kind, "invalid" | "toggle"),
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

/// Dispatches the synchronous `beforetoggle` event that precedes opening a
/// dialog (`show`/`showModal`). Chrome 159 marks it cancelable; returning
/// `false` means `preventDefault()` aborted the open.
pub fn dialog_before_show(rt: &mut JsRuntime, id: NodeId) -> bool {
    let ev = crate::events::create(rt, "beforetoggle", true);
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(false));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(true));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(false));
    crate::events::set_event_state(rt, ev, "closed", "open");
    !crate::events::dispatch_dom(rt, Some(id), ev)
}

/// Dispatches the synchronous, non-cancelable `beforetoggle` event that
/// precedes closing a dialog.
pub fn dialog_before_close(rt: &mut JsRuntime, id: NodeId) -> bool {
    let ev = crate::events::create(rt, "beforetoggle", true);
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(false));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(false));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(false));
    crate::events::set_event_state(rt, ev, "open", "closed");
    !crate::events::dispatch_dom(rt, Some(id), ev)
}

/// Dispatches the cancelable `cancel` event of `requestClose()`; returning
/// `false` means `preventDefault()` kept the dialog open.
pub fn dialog_cancel(rt: &mut JsRuntime, id: NodeId) -> bool {
    !dispatch_dom_event(
        rt,
        Some(id),
        DomEventInit {
            event_type: "cancel".into(),
            bubbles: false,
            cancelable: true,
            ..Default::default()
        },
    )
}

/// True while the dialog is already running its closing phase (`beforetoggle`
/// and attribute removal).
pub fn dialog_closing(rt: &JsRuntime, id: NodeId) -> bool {
    rt.events.closing_dialogs.contains(&id)
}

/// Marks a dialog as closing while its close `beforetoggle` runs, guarding
/// re-entrant closes.
pub fn begin_dialog_close(rt: &mut JsRuntime, id: NodeId) -> bool {
    rt.events.closing_dialogs.insert(id)
}

pub fn end_dialog_close(rt: &mut JsRuntime, id: NodeId) {
    rt.events.closing_dialogs.remove(&id);
}

/// Enters the cancel dispatch phase. A recursive request for the same dialog
/// is ignored and aborts the outer request after its cancel event (Chrome 159).
fn begin_dialog_cancel(rt: &mut JsRuntime, id: NodeId) -> bool {
    if !rt.events.canceling_dialogs.insert(id) {
        rt.events.cancel_reentered_dialogs.insert(id);
        return false;
    }
    rt.events.cancel_reentered_dialogs.remove(&id);
    true
}

/// Leaves the cancel dispatch phase; returns whether a nested request re-entered it.
fn end_dialog_cancel(rt: &mut JsRuntime, id: NodeId) -> bool {
    rt.events.canceling_dialogs.remove(&id);
    rt.events.cancel_reentered_dialogs.remove(&id)
}

/// Runs the cancelable cancel phase for a dialog. A cancel listener may close
/// the dialog explicitly; otherwise the dialog continues to the closing phase
/// only when cancel is not prevented, still open, and not re-entered.
pub fn request_dialog_cancel(rt: &mut JsRuntime, id: NodeId) -> bool {
    if dialog_closing(rt, id) || !begin_dialog_cancel(rt, id) {
        return false;
    }
    let allowed = dialog_cancel(rt, id);
    let reentered = end_dialog_cancel(rt, id);
    allowed && !reentered && rt.doc.get_attribute(id, "open").is_some()
}

/// Escape on the topmost open modal dialog of the active document: dispatches
/// `cancel` (cancelable) and, when not prevented, closes the dialog with
/// `beforetoggle` and queued `toggle`/`close`. Returns true when a dialog was
/// closed or consumed the key.
pub fn request_close_topmost_dialog(rt: &mut JsRuntime) -> bool {
    let active_doc = rt.current_doc_root();
    let Some(&id) = rt.doc.modal_dialogs.iter().rev().find(|&&id| {
        rt.doc
            .nodes
            .get(id.0)
            .is_some_and(|node| node.owner_doc == active_doc)
    }) else {
        return false;
    };
    if rt.doc.get_attribute(id, "open").is_none() {
        return false;
    }
    let realm = crate::realms::active_realm_for_node(rt, id).unwrap_or(rt.realms.current);
    rt.with_realm(realm, |rt| {
        if !request_dialog_cancel(rt, id) {
            return;
        }
        if !begin_dialog_close(rt, id) {
            return;
        }
        dialog_before_close(rt, id);
        rt.queue_toggle_event(id, "toggle", "open", "closed");
        if rt.doc.get_attribute(id, "open").is_none() {
            end_dialog_close(rt, id);
            return;
        }
        rt.doc.remove_attribute(id, "open");
        rt.doc.close_modal_dialog(id);
        rt.dom_mutated = true;
        rt.queue_toggle_event(id, "close", "open", "closed");
        end_dialog_close(rt, id);
    });
    true
}

/// Called after an attribute mutation so `<details>` that changed its `open`
/// state queues the asynchronous `toggle` task (Chrome 159). Other elements
/// and attributes are ignored.
pub fn details_open_changed(rt: &mut JsRuntime, id: NodeId, name: &str, was_open: bool) {
    if !name.eq_ignore_ascii_case("open") {
        return;
    }
    if !rt
        .doc
        .as_element(id)
        .is_some_and(|e| e.tag_name == "details")
    {
        return;
    }
    let open = rt.doc.get_attribute(id, "open").is_some();
    if open == was_open {
        return;
    }
    rt.queue_toggle_event(
        id,
        "toggle",
        if was_open { "open" } else { "closed" },
        if open { "open" } else { "closed" },
    );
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
        if rt
            .doc
            .as_element(n)
            .is_some_and(|e| e.tag_name == "output")
        {
            // Chrome 159: reset restores an <output> to its default value
            // (the snapshot taken before the first `value` assignment or the
            // current text content when never assigned), then clears the
            // dirty flag so later text changes track defaultValue again.
            let default = output_default_value(rt, n);
            set_output_text(rt, n, &default);
            if let Some(e) = rt.doc.as_element_mut(n) {
                e.input_value = default;
                e.dirty_value = false;
                e.selection = None;
            }
            continue;
        }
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
            e.clear_edit_state();
            e.sanitize_input_value();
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
    let path: Vec<NodeId> = std::iter::once(id)
        .chain(composed_ancestors(&rt.doc, id))
        .collect();
    let control = path.iter().enumerate().find_map(|(idx, &n)| {
        let el = rt.doc.as_element(n)?;
        match el.tag_name.as_str() {
            "button" | "select" | "input" | "textarea" | "summary" | "a" => Some(n),
            "label" => {
                // HTML §4.10.4 / Chrome 159: a <label> activates only when it
                // has a labeled control not already on the click path, preventing
                // recursion on passive labelables while letting ancestor
                // button/summary/a activate. Skip labels already forwarding to
                // break cross-label cycles without suppressing dispatch.
                if rt.active_label_clicks.contains(&n) {
                    return None;
                }
                let target = label_control(&rt.doc, n)?;
                if path[..=idx].contains(&target) {
                    None
                } else {
                    Some(n)
                }
            }
            _ => None,
        }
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
            if !rt.active_label_clicks.contains(&node)
                && let Some(other) = label_control(&rt.doc, node)
            {
                rt.active_label_clicks.push(node);
                click(rt, other, DomEventInit::default());
                if let Some(pos) = rt.active_label_clicks.iter().rposition(|&n| n == node) {
                    rt.active_label_clicks.remove(pos);
                }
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
                let was_open = rt.doc.get_attribute(parent, "open").is_some();
                if was_open {
                    rt.doc.remove_attribute(parent, "open");
                } else {
                    rt.doc.set_attribute(parent, "open", "");
                }
                rt.dom_mutated = true;
                // Chrome 159: toggling <details> from a summary click queues
                // the `toggle` task; the attribute change itself is synchronous.
                rt.queue_toggle_event(
                    parent,
                    "toggle",
                    if was_open { "open" } else { "closed" },
                    if was_open { "closed" } else { "open" },
                );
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
                if let Some(result) = crate::frames::live::method(
                    rt,
                    id,
                    "setCustomValidity",
                    &[JsVal::str(text.clone())],
                ) {
                    return result;
                }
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
            let Some(id) = unwrap_dom_node(rt, &this) else {
                return Ok(JsVal::Bool(true));
            };
            if let Some(result) = crate::frames::live::method(rt, id, "checkValidity", &[]) {
                return result;
            }
            Ok(JsVal::Bool(validate(rt, id, false)))
        });
        rt.set_native_method(proto, "reportValidity", |rt, this, _| {
            let Some(id) = unwrap_dom_node(rt, &this) else {
                return Ok(JsVal::Bool(true));
            };
            if let Some(result) = crate::frames::live::method(rt, id, "reportValidity", &[]) {
                return result;
            }
            Ok(JsVal::Bool(validate(rt, id, true)))
        });
    }
    let fieldset = rt.dom_interfaces["HTMLFieldSetElement"];
    rt.set_native_method(fieldset, "checkValidity", |rt, this, _| {
        let Some(id) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(true));
        };
        if let Some(result) = crate::frames::live::method(rt, id, "checkValidity", &[]) {
            return result;
        }
        Ok(JsVal::Bool(validate(rt, id, false)))
    });
    rt.set_native_method(fieldset, "reportValidity", |rt, this, _| {
        let Some(id) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(true));
        };
        if let Some(result) = crate::frames::live::method(rt, id, "reportValidity", &[]) {
            return result;
        }
        Ok(JsVal::Bool(validate(rt, id, true)))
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
        assert_eq!(label_control(&rt.doc, label), None);
        // Same-tree label[for] reaches the shadow checkbox.
        let (_, shadow_label) = shadow_ids(&rt, "mform", "label", "sl");
        let (_, shadow_cb) = shadow_ids(&rt, "mform", "input", "cb");
        assert_eq!(label_control(&rt.doc, shadow_label), Some(shadow_cb));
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
    fn passive_labelables_preserve_ancestor_activation_like_chrome_159() {
        // Live Chrome 159 probe: progress/meter/output have no activation
        // behavior of their own, so clicking them activates ancestor
        // button/summary controls; labels without an external target do not
        // swallow ancestor button activation or recurse on passive children.
        let mut rt = runtime(
            r#"<!doctype html><body>
            <form id="f1"><button type="submit" id="b1"><progress id="p1"></progress><meter id="m1"></meter><output id="o1">x</output></button></form>
            <details id="d1"><summary><progress id="sp"></progress><meter id="sm"></meter></summary>body</details>
            <form id="f2"><button type="submit"><label id="bl"><progress id="blp"></progress></label></button></form>
            <form id="f3"><button type="submit"><label id="l4"><output id="o4"><span id="s4">hi</span></output></label></button></form>
            <form id="f4"><button type="submit"><label id="el">hi</label></button></form>
            <form id="f5"><input type="checkbox" id="extcb"><button type="submit"><label id="fl" for="extcb">x</label></button></form>
            <form id="f6"><button type="submit"><progress id="p_in_btn"></progress></button></form><label id="lext" for="p_in_btn"></label>
            </body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  var out = [];
                  for (var id of ['p1', 'm1', 'o1']) {
                    var subs = 0;
                    var onSub = function(e){ e.preventDefault(); subs++; };
                    g('f1').addEventListener('submit', onSub);
                    g(id).click();
                    g('f1').removeEventListener('submit', onSub);
                    out.push(id + ':' + subs);
                  }
                  g('d1').open = false; g('sp').click(); out.push('sp:' + g('d1').open);
                  g('d1').open = false; g('sm').click(); out.push('sm:' + g('d1').open);
                  var s2 = 0, blLog = [];
                  g('f2').addEventListener('submit', function(e){ e.preventDefault(); s2++; });
                  g('bl').addEventListener('click', function(){ blLog.push('bl'); });
                  g('blp').addEventListener('click', function(){ blLog.push('blp'); });
                  g('blp').click();
                  out.push('f2:' + s2 + ':' + blLog.join(','));
                  var s3 = 0;
                  g('f3').addEventListener('submit', function(e){ e.preventDefault(); s3++; });
                  g('s4').click();
                  out.push('f3:' + s3);
                  var s4 = 0;
                  g('f4').addEventListener('submit', function(e){ e.preventDefault(); s4++; });
                  g('el').click();
                  out.push('f4:' + s4);
                  var s5 = 0;
                  g('f5').addEventListener('submit', function(e){ e.preventDefault(); s5++; });
                  g('fl').click();
                  out.push('f5:' + s5 + ':' + g('extcb').checked);
                  var s6 = 0;
                  g('f6').addEventListener('submit', function(e){ e.preventDefault(); s6++; });
                  g('lext').click();
                  out.push('f6:' + s6);
                  return out.join('|');
                })()"#,
            ),
            "p1:1|m1:1|o1:1|sp:true|sm:true|f2:1:blp,bl|f3:1|f4:1|f5:0:true|f6:1"
        );
    }

    #[test]
    fn unchanged_value_assignment_preserves_selection_like_chrome_159() {
        // Live Chrome 159 measurement: assigning the same value leaves an
        // uninitialized selection at 0..0 forward (and keeps an explicit
        // selection/direction intact); changing the value moves it to the end.
        let mut rt = runtime(
            r#"<!doctype html><body>
            <input id="i1" value="abc"><input id="i2" value="abc"><input id="i3" value="abc">
            <textarea id="t1">abc</textarea><textarea id="t2">abc</textarea><textarea id="t3">abc</textarea>
            </body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  function sel(e){ return e.selectionStart + ':' + e.selectionEnd + ':' + e.selectionDirection + ':' + e.value; }
                  var out = [];
                  var i1 = g('i1'); i1.value = i1.value; out.push(sel(i1));
                  i1.setRangeText('X'); out.push(sel(i1));
                  var i2 = g('i2'); i2.value = 'def'; out.push(sel(i2));
                  i2.setRangeText('X'); out.push(sel(i2));
                  var i3 = g('i3'); i3.setSelectionRange(1, 2, 'backward'); i3.value = 'abc'; out.push(sel(i3));
                  i3.setRangeText('X'); out.push(sel(i3));
                  var t1 = g('t1'); t1.value = t1.value; out.push(sel(t1));
                  t1.setRangeText('X'); out.push(sel(t1));
                  var t2 = g('t2'); t2.value = 'def'; out.push(sel(t2));
                  t2.setRangeText('X'); out.push(sel(t2));
                  var t3 = g('t3'); t3.setSelectionRange(1, 2, 'backward'); t3.value = 'abc'; out.push(sel(t3));
                  return out.join('|');
                })()"#,
            ),
            "0:0:forward:abc|0:0:forward:Xabc|3:3:forward:def|3:3:forward:defX|1:2:backward:abc|1:2:forward:aXc|\
0:0:forward:abc|0:0:forward:Xabc|3:3:forward:def|3:3:forward:defX|1:2:backward:abc"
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
    fn radio_group_clear_preserves_clean_unchecked_peers_like_chrome_159() {
        // Live Chrome 159 measurement: clearing a radio group dirties only the
        // peer that was actually checked; already-unchecked clean peers stay
        // clean so later `defaultChecked` assignments still take effect.
        let mut rt = runtime(
            r#"<!doctype html><body>
            <form id="f1"><input type="radio" name="g1" id="a1"><input type="radio" name="g1" id="b1"></form>
            <form id="f2"><input type="radio" name="g2" id="h1"><input type="radio" name="g2" id="h2"></form>
            <form id="f3"><input type="radio" name="g3" id="r1" checked><input type="radio" name="g3" id="r2"></form>
            </body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var g = function(id){ return document.getElementById(id); };
                  var out = [];
                  var a1 = g('a1'), b1 = g('b1');
                  a1.defaultChecked = true;
                  out.push([a1.checked, b1.checked].join(':'));
                  b1.defaultChecked = true;
                  out.push([a1.checked, b1.checked].join(':'));
                  a1.defaultChecked = false;
                  a1.defaultChecked = true;
                  out.push([a1.checked, b1.checked].join(':'));
                  var h1 = g('h1'), h2 = g('h2');
                  h1.checked = true;
                  h2.defaultChecked = true;
                  out.push([h1.checked, h2.checked].join(':'));
                  var r1 = g('r1'), r2 = g('r2');
                  r2.checked = true;
                  r1.defaultChecked = false;
                  r1.defaultChecked = true;
                  out.push([r1.checked, r2.checked].join(':'));
                  g('f3').reset();
                  out.push([r1.checked, r2.checked].join(':'));
                  return out.join('|');
                })()"#,
            ),
            "true:false|false:true|false:true|false:true|false:true|true:false"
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
    fn detached_label_tree_root_is_excluded_from_labels_like_chrome_159() {
        // Live Chrome 159 probe: across all 7 labelable controls, `label.control`
        // resolves in detached trees, while `element.labels` is populated only
        // inside a Document or ShadowRoot (TreeScope).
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
                  var wrap = document.createElement('div');
                  var l3 = document.createElement('label');
                  var i3 = document.createElement('input');
                  l3.appendChild(i3);
                  wrap.appendChild(l3);
                  out.push(l3.control === i3);
                  out.push(i3.labels.length);
                  var df = document.createDocumentFragment();
                  var l4 = document.createElement('label');
                  var i4 = document.createElement('input');
                  l4.appendChild(i4);
                  df.appendChild(l4);
                  out.push(l4.control === i4);
                  out.push(i4.labels.length);
                  var host = document.createElement('div');
                  var sr = host.attachShadow({mode:'open'});
                  sr.innerHTML = '<label><input id="a"></label><label for="b"></label><input id="b">';
                  out.push(sr.getElementById('a').labels.length);
                  out.push(sr.getElementById('b').labels.length);
                  var d2 = document.implementation.createHTMLDocument('x');
                  d2.body.innerHTML = '<label><input id="c"></label>';
                  out.push(d2.getElementById('c').labels.length);
                  return out.join(':');
                })()"#,
            ),
            "true:0:false:1:0:false:true:0:true:0:1:1:1"
        );
    }

    #[test]
    fn output_progress_meter_idl_matches_chrome_159() {
        // Probes: target/agent-tools/chrome-compare/output-progress-meter/
        // probe_idl.py, probe_idl2.py, probe_misc.py, probe_misc2.py,
        // probe_codex7.py (Chrome 159.0.8154.113).
        let mut rt = runtime(
            r#"<!doctype html><body>
            <label id="outer" for="so">outer</label>
            <form id="f">
              <output id="o" name="out" for="a b">hello</output>
              <label id="lo" for="o">L</label>
              <input id="inp" name="inp" value="orig">
            </form>
            <div id="host"></div></body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var f=document.getElementById('f'), o=document.getElementById('o');
                  var r=[];
                  r.push([o.value,o.defaultValue,o.type,o.form===f,o.htmlFor instanceof DOMTokenList,String(o.htmlFor),o.htmlFor.length,Array.from(o.labels).map(function(l){return l.id}).join('+')].join(','));
                  o.value='X';
                  r.push([o.value,o.defaultValue,o.textContent].join(','));
                  o.defaultValue='D';
                  r.push([o.value,o.defaultValue,o.textContent].join(','));
                  f.reset();
                  r.push([o.value,o.defaultValue,o.textContent].join(','));
                  o.appendChild(document.createTextNode('Y'));
                  r.push([o.value,o.defaultValue,o.textContent].join(','));
                  r.push(Array.from(new FormData(f).entries()).map(function(p){return p.join('=')}).join('&'));
                  o.htmlFor.add('c');
                  r.push([o.getAttribute('for'),String(o.htmlFor),o.htmlFor.contains('c'),o.htmlFor.length].join(','));
                  o.value=null;
                  r.push([o.value,o.defaultValue].join(','));
                  var c=document.createElement('output'); c.textContent='x';
                  c.value=undefined;
                  r.push([c.value,c.outerHTML].join(','));
                  return r.join('|');
                })()"#
            ),
            "hello,hello,output,true,true,a b,2,lo|X,hello,X|X,D,X|D,D,D|DY,DY,DY|inp=orig|a b c,a b c,true,3|null,DY|undefined,<output>undefined</output>"
        );

        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var r=[];
                  function mk(h){var d=document.createElement('div');d.innerHTML=h;document.body.appendChild(d);return d.firstElementChild;}
                  function probe(e){return [e.value,e.max,e.position,e.matches(':indeterminate')].join(',');}
                  r.push(probe(mk('<progress></progress>')));
                  r.push(probe(mk('<progress value="0.5"></progress>')));
                  r.push(probe(mk('<progress value="-1"></progress>')));
                  r.push(probe(mk('<progress value="5"></progress>')));
                  r.push(probe(mk('<progress max="0" value="0.5"></progress>')));
                  r.push(probe(mk('<progress value="abc"></progress>')));
                  r.push(probe(mk('<progress max="10" value="5"></progress>')));
                  r.push(probe(mk('<progress max="0.5" value="0.5"></progress>')));
                  var p=mk('<progress></progress>');
                  p.value=-1; r.push([p.value,p.getAttribute('value'),p.position].join(','));
                  p.value=2; r.push([p.value,p.getAttribute('value'),p.position].join(','));
                  p.value=0.3; r.push([p.value,p.getAttribute('value'),p.position].join(','));
                  p.max=0; r.push([p.max,String(p.getAttribute('max')),p.value,p.position].join(','));
                  p.max=0.5; r.push([p.max,p.getAttribute('max'),p.value,p.position].join(','));
                  p.value=0.25; r.push([p.value,p.position].join(','));
                  p.removeAttribute('value'); p.setAttribute('value','-0');
                  r.push([p.value,p.position,p.getAttribute('value'),p.matches(':indeterminate')].join(','));
                  try { p.value=NaN; r.push('noerr'); } catch(e){ r.push(e.name+':'+e.message); }
                  try { p.max=Infinity; r.push('noerr'); } catch(e){ r.push(e.name+':'+e.message); }
                  var p2=mk('<progress></progress>'); p2.value=null;
                  r.push([p2.value,p2.getAttribute('value')].join(','));
                  var p3=mk('<progress value="0.5" max="10"></progress>');
                  r.push([p3.value,p3.max,p3.position,p3.labels.length,'form' in p3,'name' in p3,'type' in p3].join(','));
                  return r.join('|');
                })()"#
            ),
            "0,1,-1,true|0.5,1,0.5,false|0,1,0,false|1,1,1,false|0.5,1,0.5,false|0,1,0,false|5,10,0.5,false|0.5,0.5,1,false|\
0,0,0|1,2,1|0.3,0.3,0.3|1,null,0.3,0.3|0.5,0.5,0.3,0.6|0.25,0.5|0,0,-0,false|\
TypeError:Failed to set the 'value' property on 'HTMLProgressElement': The provided double value is non-finite.|\
TypeError:Failed to set the 'max' property on 'HTMLProgressElement': The provided double value is non-finite.|\
0,0|0.5,10,0.05,0,false,false,false"
        );

        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var r=[];
                  function mk(h){var d=document.createElement('div');d.innerHTML=h;document.body.appendChild(d);return d.firstElementChild;}
                  function probe(e){return [e.value,e.min,e.max,e.low,e.high,e.optimum].join(',');}
                  var m=mk('<meter></meter>');
                  r.push([m.value,m.min,m.max,m.low,m.high,m.optimum,'form' in m,'position' in m,'name' in m,'type' in m].join(','));
                  r.push(probe(mk('<meter max="0" value="0.5"></meter>')));
                  r.push(probe(mk('<meter min="2" max="1" value="5"></meter>')));
                  r.push(probe(mk('<meter low="-1" value="0.5"></meter>')));
                  r.push(probe(mk('<meter low="5" value="0.5"></meter>')));
                  r.push(probe(mk('<meter high="-5" value="0.5"></meter>')));
                  r.push(probe(mk('<meter low="0.8" high="0.2" value="0.5"></meter>')));
                  r.push(probe(mk('<meter optimum="-5" value="0.5"></meter>')));
                  r.push(probe(mk('<meter optimum="5" value="0.5"></meter>')));
                  r.push(probe(mk('<meter min="-1" max="1" value="0"></meter>')));
                  r.push(probe(mk('<meter min="1" max="1" low="0" high="2" optimum="0" value="5"></meter>')));
                  r.push(probe(mk('<meter value="abc" min="abc" max="abc" low="abc" high="abc" optimum="abc"></meter>')));
                  r.push(probe(mk('<meter min="-1" max="1"></meter>')));
                  r.push(probe(mk('<meter min="-1" max="1" value="invalid"></meter>')));
                  r.push(probe(mk('<meter min="0.5" max="2"></meter>')));
                  r.push(probe(mk('<meter min="0.5" max="2" value="abc"></meter>')));
                  var e=mk('<meter></meter>');
                  e.value=0.7; r.push([e.value,e.getAttribute('value')].join(','));
                  e.value=-1; r.push([e.value,e.getAttribute('value')].join(','));
                  e.value=2; r.push([e.value,e.getAttribute('value')].join(','));
                  e.value=0.8; e.min=0.2; e.max=0.6; e.low=0.3; e.high=0.5; e.optimum=0.4;
                  r.push([e.value,e.min,e.max,e.low,e.high,e.optimum,e.getAttribute('value'),e.getAttribute('min'),e.getAttribute('max'),e.getAttribute('low'),e.getAttribute('high'),e.getAttribute('optimum')].join(','));
                  e.optimum=null; r.push([e.optimum,e.getAttribute('optimum')].join(','));
                  try { e.min=NaN; r.push('noerr'); } catch(err){ r.push(err.name+':'+err.message); }
                  try { e.value=Infinity; r.push('noerr'); } catch(err){ r.push(err.name+':'+err.message); }
                  return r.join('|');
                })()"#
            ),
            "0,0,1,0,1,0.5,false,false,false,false|0,0,0,0,0,0|2,2,2,2,2,2|0.5,0,1,0,1,0.5|0.5,0,1,1,1,0.5|\
0.5,0,1,0,0,0.5|0.5,0,1,0.8,0.8,0.5|0.5,0,1,0,1,0|0.5,0,1,0,1,1|0,-1,1,-1,1,0|1,1,1,1,1,1|0,0,1,0,1,0.5|\
0,-1,1,-1,1,0|0,-1,1,-1,1,0|0.5,0.5,2,0.5,2,1.25|0.5,0.5,2,0.5,2,1.25|\
0.7,0.7|0,-1|1,2|0.6,0.2,0.6,0.3,0.5,0.4,0.8,0.2,0.6,0.3,0.5,0.4|0.2,0|\
TypeError:Failed to set the 'min' property on 'HTMLMeterElement': The provided double value is non-finite.|\
TypeError:Failed to set the 'value' property on 'HTMLMeterElement': The provided double value is non-finite."
        );
    }

    #[test]
    fn numeric_idl_setters_coerce_js_values_matches_chrome_159() {
        // Chrome 159 (probe_codex7.py): WebIDL double conversion runs before
        // the finite check; object valueOf/toString hooks and exceptions work.
        let mut rt = runtime("<!doctype html><body><progress id=p></progress><meter id=m></meter></body>");
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var r=[], p=document.getElementById('p'), m=document.getElementById('m');
                  function set(o,k,v){ try{o[k]=v; return 'ok:'+o[k];}catch(e){return e.name+':'+e.message;} }
                  r.push(set(p,'value',new Number(0.5)));
                  r.push(set(p,'value',{valueOf:function(){return 0.25;}}));
                  r.push(set(p,'value',{toString:function(){return '0.3';}}));
                  r.push(set(p,'value',{valueOf:function(){throw new RangeError('boom');}}));
                  r.push(set(p,'value',NaN));
                  r.push(set(p,'value',undefined));
                  r.push(set(p,'value',null));
                  r.push(set(p,'max',new Number(2)));
                  r.push(set(p,'max',{valueOf:function(){throw new Error('maxboom');}}));
                  r.push(set(m,'value',new Number(0.5)));
                  r.push(set(m,'value',{valueOf:function(){return 0.25;}}));
                  r.push(set(m,'value',{valueOf:function(){throw new RangeError('mboom');}}));
                  r.push(set(m,'min',new Number(-1)));
                  r.push(set(m,'low',{valueOf:function(){return 0.2;}}));
                  r.push([m.value,m.min,m.low].join(','));
                  return r.join('|');
                })()"#
            ),
            "ok:0.5|ok:0.25|ok:0.3|RangeError:boom|\
TypeError:Failed to set the 'value' property on 'HTMLProgressElement': The provided double value is non-finite.|\
TypeError:Failed to set the 'value' property on 'HTMLProgressElement': The provided double value is non-finite.|\
ok:0|ok:2|Error:maxboom|ok:0.5|ok:0.25|RangeError:mboom|ok:-1|ok:0.2|0.25,-1,0.2"
        );
    }

    #[test]
    fn output_clone_clears_default_value_override_matches_chrome_159() {
        // Chrome 159 (probe_codex7.py): cloneNode does not copy the output
        // defaultValue override; a clone derives it from its own text.
        let mut rt = runtime("<!doctype html><body><form id=f></form><div id=c></div></body>");
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  function mk(){var d=document.createElement('output');document.getElementById('c').appendChild(d);return d;}
                  function st(e){return [e.value,e.defaultValue,e.textContent].join('/');}
                  var r=[];
                  var a=mk(); a.textContent='A'; a.value='B';
                  r.push(st(a),st(a.cloneNode(true)),st(a.cloneNode(false)));
                  var b=mk(); b.textContent='A'; b.value='B'; b.defaultValue='D';
                  r.push(st(b),st(b.cloneNode(true)),st(b.cloneNode(false)));
                  var f=document.getElementById('f');
                  var c=mk(); c.textContent='A'; c.value='B'; f.appendChild(c);
                  var dc=c.cloneNode(true); f.appendChild(dc);
                  dc.value='Z';
                  r.push(st(dc));
                  f.reset();
                  r.push(st(c),st(dc));
                  return r.join('|');
                })()"#
            ),
            "B/A/B|B/B/B|//|B/D/B|B/B/B|//|Z/B/Z|A/A/A|B/B/B"
        );
    }

    #[test]
    fn label_resolves_single_control_by_node_identity_matches_chrome_159() {
        // Chrome 159 (probe_codex7.py): implicit labels bind only the first
        // labelable descendant; explicit `for` resolves the first element with
        // that id and requires it to be labelable.
        let mut rt = runtime(
            r#"<!doctype html><body>
            <label id="l1"><input id="i1"><output id="o1">x</output></label>
            <label id="l2"><input id="i2"><output id="o2">x</output><input id="i3"></label>
            <label id="l3"><output id="o3">x</output><input id="i4"></label>
            <label id="l4" for="dup">d</label><output id="dup" class="dup1"></output><output id="dup" class="dup2"></output>
            <label id="l5" for="notlab">n</label><div id="notlab"></div><output id="notlab" class="nl2"></output>
            <label id="l6" for="o1">explicit</label>
            <label id="l7"><span><output id="o7"></output></span></label>
            <label id="l8"><span><meter id="m8"></meter></span><progress id="p8"></progress></label>
            <label id="l9" FOR="o1">upper</label>
            <label id="l10" for=""><output id="o10"></output></label>
            <label id="l11"><input id="i11" type="hidden"><output id="o11">y</output></label>
            </body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  function ids(e){return Array.from(e.labels).map(function(l){return l.id}).join('+');}
                  var q=function(s){return document.querySelectorAll(s)[0];};
                  return [
                    ids(document.getElementById('o1')), ids(document.getElementById('o2')),
                    ids(document.getElementById('o3')), ids(q('.dup1')), ids(q('.dup2')),
                    ids(q('.nl2')), ids(document.getElementById('o7')),
                    ids(document.getElementById('o11')), ids(document.getElementById('o10')),
                    ids(document.getElementById('p8')), ids(document.getElementById('m8'))
                  ].join('|');
                })()"#
            ),
            "l6+l9||l3|l4|||l7|l11|||l8"
        );
    }

    #[test]
    fn labels_resolve_inside_the_own_tree_for_output_progress_meter() {
        // Chrome 159 (probe_misc2.py): labels are same-tree only, like form
        // association; a light label[for] never reaches a shadow-tree control.
        let mut rt = runtime(
            r#"<!doctype html><body>
            <label id="outer" for="so">outer</label>
            <div id="host"></div></body>"#,
        );
        eval(
            &mut rt,
            r#"
            var host = document.getElementById('host'), sr = host.attachShadow({mode:'open'});
            sr.innerHTML = '<output id="so">x</output><label id="sl" for="so">s</label>' +
              '<progress id="sp"></progress><label id="spl" for="sp">p</label>' +
              '<meter id="sm"></meter><label id="sml" for="sm">m</label>' +
              '<label id="sw"><meter id="sm2"></meter></label>' +
              '<label id="sd1" for="sdup">d1</label><output id="sdup" class="s1"></output><output id="sdup" class="s2"></output>' +
              '<label id="sd2"><output id="so2">z</output><input id="si"></label>' +
              '<label id="sd3" for="outer">wrong-tree</label>';
            "#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"(function(){
                  var sr=document.getElementById('host').shadowRoot;
                  function ids(id){return Array.from(sr.getElementById(id).labels).map(function(l){return l.id}).join('+');}
                  function cls(c){return Array.from(sr.querySelector(c).labels).map(function(l){return l.id}).join('+');}
                  return [ids('so'),ids('sp'),ids('sm'),ids('sm2'),
                    cls('.s1'),cls('.s2'),ids('so2'),
                    sr.getElementById('so').labels instanceof NodeList,
                    Object.prototype.toString.call(sr.getElementById('sp').labels)].join(',');
                })()"#
            ),
            "sl,spl,sml,sw,sd1,,sd2,true,[object NodeList]"
        );
    }
}

#[cfg(test)]
mod attr_mutation_and_dialog_cancel_tests {
    use super::*;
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

    #[test]
    fn details_toggle_updates_through_attr_and_named_node_map_mutations() {
        let mut rt = runtime(
            r#"<!doctype html><body><details id="d"><summary>S</summary>B</details></body>"#,
        );
        let cases = [
            (
                "d.open = true; d.removeAttributeNode(d.getAttributeNode('open'));",
                "closed",
                "closed",
            ),
            (
                "d.setAttribute('open', ''); d.attributes.removeNamedItem('open');",
                "closed",
                "closed",
            ),
            (
                "d.setAttribute('open', ''); d.attributes.removeNamedItemNS(null, 'open');",
                "closed",
                "closed",
            ),
            (
                "d.setAttributeNode(document.createAttribute('open'));",
                "closed",
                "open",
            ),
            (
                "d.setAttributeNodeNS(document.createAttribute('open'));",
                "closed",
                "open",
            ),
            (
                "d.attributes.setNamedItem(document.createAttribute('open'));",
                "closed",
                "open",
            ),
            (
                "d.attributes.setNamedItemNS(document.createAttribute('open'));",
                "closed",
                "open",
            ),
            (
                "d.open = true; d.removeAttributeNode(d.getAttributeNode('open')); d.setAttributeNode(document.createAttribute('open'));",
                "closed",
                "open",
            ),
        ];
        for (code, old_state, new_state) in cases {
            eval(
                &mut rt,
                "var d = document.getElementById('d'); if (d.hasAttribute('open')) d.removeAttribute('open');",
            );
            rt.events.pending_toggle.clear();
            eval(&mut rt, code);
            assert_eq!(rt.events.pending_toggle.len(), 1, "{code}");
            let (_, _, kind, old, new) = rt.events.pending_toggle[0];
            assert_eq!(
                (kind, old, new),
                ("toggle", old_state, new_state),
                "{code}"
            );
        }
    }

    #[test]
    fn dialog_cancel_guard_allows_listener_close_and_blocks_recursion_like_chrome_159() {
        let mut rt = runtime(
            r#"<!doctype html><body><dialog id="d">x</dialog><dialog id="e">y</dialog></body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"
                window.__log = [];
                const d = document.getElementById('d');
                for (const ty of ['beforetoggle', 'toggle', 'close', 'cancel'])
                  d.addEventListener(ty, e => __log.push(ty + ':' + e.oldState + '>' + e.newState));
                d.addEventListener('cancel', e => {
                  __log.push('cancel-listener');
                  d.close('cancelled');
                  __log.push('after-close:' + d.open + ':' + d.returnValue);
                  e.preventDefault();
                });
                d.show();
                __log.push('--rc--');
                d.requestClose('outer');
                __log.push('sync-end:' + d.open + ':' + d.returnValue);
                __log.join(' | ')
                "#,
            ),
            concat!(
                "beforetoggle:closed>open | --rc-- | cancel:undefined>undefined | cancel-listener ",
                "| beforetoggle:open>closed | after-close:false:cancelled | sync-end:false:cancelled"
            )
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"
                window.__log2 = [];
                const e = document.getElementById('e');
                for (const ty of ['beforetoggle', 'toggle', 'close', 'cancel'])
                  e.addEventListener(ty, ev => __log2.push(ty + ':' + ev.oldState + '>' + ev.newState));
                e.addEventListener('cancel', ev => {
                  __log2.push('cancel-listener');
                  if (!window.__inner) {
                    window.__inner = true;
                    e.requestClose('inner');
                    __log2.push('inner:' + e.open + ':' + e.returnValue);
                  }
                });
                e.show();
                __log2.push('--rc--');
                e.requestClose('outer');
                __log2.push('sync-end:' + e.open + ':' + e.returnValue);
                __log2.join(' | ')
                "#,
            ),
            concat!(
                "beforetoggle:closed>open | --rc-- | cancel:undefined>undefined | cancel-listener ",
                "| inner:true: | sync-end:true:"
            )
        );
    }

    #[test]
    fn cyclic_label_forwarding_stops_without_stack_overflow_like_chrome_159() {
        let mut rt = runtime(
            r#"<!doctype html><body>
                <label id="l1" for="b"><progress id="a"></progress></label>
                <label id="l2" for="a"><progress id="b"></progress></label>
                <label id="c1" for="cb"><progress id="ca"></progress></label>
                <label id="c2" for="cc"><progress id="cb"></progress></label>
                <input id="cc" type="checkbox">
            </body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"
                (() => {
                  const log = [];
                  for (const id of ['l1', 'l2', 'a', 'b']) {
                    document.getElementById(id).addEventListener('click', e => log.push(id + ':' + e.target.id));
                  }
                  document.getElementById('l1').click();
                  return log.join(',');
                })()
                "#,
            ),
            "l1:l1,b:b,l2:b,a:a,l1:a"
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"
                (() => {
                  const log = [];
                  for (const id of ['c1', 'c2', 'ca', 'cb', 'cc']) {
                    document.getElementById(id).addEventListener('click', e => log.push(id + ':' + e.target.id));
                  }
                  document.getElementById('c1').click();
                  return log.join(',') + '|' + document.getElementById('cc').checked;
                })()
                "#,
            ),
            "c1:c1,cb:cb,c2:cb,cc:cc|true"
        );
    }

    #[test]
    fn collapsed_selection_direction_change_queues_select_like_chrome_159() {
        let mut rt = runtime(
            r#"<!doctype html><body>
                <input id="inp" value="hello">
                <textarea id="ta">hello</textarea>
            </body>"#,
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"
                window.__sel = [];
                const inp = document.getElementById('inp');
                const ta = document.getElementById('ta');
                for (const el of [inp, ta]) {
                  el.addEventListener('select', () => {
                    window.__sel.push(el.id + ':' + el.selectionStart + ':' + el.selectionEnd + ':' + el.selectionDirection);
                  });
                }
                inp.setSelectionRange(1, 1, 'forward');
                ta.setSelectionRange(1, 1, 'forward');
                'ok'
                "#,
            ),
            "ok"
        );
        rt.flush_select_events();
        assert_eq!(
            eval(
                &mut rt,
                "(() => { const out = __sel.join(','); __sel = []; return out; })()"
            ),
            "inp:1:1:forward,ta:1:1:forward"
        );
        eval(
            &mut rt,
            "inp.setSelectionRange(1, 1, 'backward'); ta.setSelectionRange(1, 1, 'backward'); 'ok'",
        );
        rt.flush_select_events();
        assert_eq!(
            eval(
                &mut rt,
                "(() => { const out = __sel.join(','); __sel = []; return out; })()"
            ),
            "inp:1:1:backward,ta:1:1:backward"
        );
        eval(
            &mut rt,
            "inp.selectionDirection = 'forward'; ta.selectionDirection = 'forward'; 'ok'",
        );
        rt.flush_select_events();
        assert_eq!(
            eval(
                &mut rt,
                "(() => { const out = __sel.join(','); __sel = []; return out; })()"
            ),
            "inp:1:1:forward,ta:1:1:forward"
        );
        eval(
            &mut rt,
            "inp.setSelectionRange(1, 1, 'forward'); ta.setSelectionRange(1, 1, 'forward'); 'ok'",
        );
        rt.flush_select_events();
        assert_eq!(eval(&mut rt, "__sel.join(',')"), "");
    }

    #[test]
    fn label_form_requires_form_associated_control_like_chrome_159() {
        let mut rt = runtime(
            r#"<!doctype html><body>
              <form id="f1">
                <label id="l_empty"></label>
                <label id="l_progress"><progress id="p1"></progress></label>
                <label id="l_meter"><meter id="m1"></meter></label>
                <label id="l_output"><output id="o1"></output></label>
                <label id="l_input"><input id="i1"></label>
                <label id="l_select"><select id="s1"></select></label>
                <label id="l_button"><button id="b1"></button></label>
                <label id="l_textarea"><textarea id="t1"></textarea></label>
                <label id="l_for_progress" for="p1"></label>
                <label id="l_for_meter" for="m1"></label>
                <label id="l_for_output" for="o1"></label>
                <label id="l_for_ext_progress" for="p2"></label>
                <label id="l_for_ext_input" for="i2"></label>
              </form>
              <form id="f2">
                <progress id="p2"></progress>
                <input id="i2">
              </form>
              <progress id="p3" form="f1"></progress>
              <meter id="m3" form="f1"></meter>
              <output id="o3" form="f1"></output>
              <label id="l_p3" for="p3"></label>
              <label id="l_m3" for="m3"></label>
              <label id="l_o3" for="o3"></label>
            </body>"#,
        );
        let expected = [
            "l_empty:null:null",
            "l_progress:p1:null",
            "l_meter:m1:null",
            "l_output:o1:f1",
            "l_input:i1:f1",
            "l_select:s1:f1",
            "l_button:b1:f1",
            "l_textarea:t1:f1",
            "l_for_progress:p1:null",
            "l_for_meter:m1:null",
            "l_for_output:o1:f1",
            "l_for_ext_progress:p2:null",
            "l_for_ext_input:i2:f2",
            "l_p3:p3:null",
            "l_m3:m3:null",
            "l_o3:o3:f1",
        ]
        .join(",");
        assert_eq!(
            eval(
                &mut rt,
                r#"(() => {
                  const ids = [
                    'l_empty','l_progress','l_meter','l_output','l_input','l_select','l_button','l_textarea',
                    'l_for_progress','l_for_meter','l_for_output','l_for_ext_progress','l_for_ext_input',
                    'l_p3','l_m3','l_o3'
                  ];
                  return ids.map(id => {
                    const el = document.getElementById(id);
                    return id + ':' + (el.control ? el.control.id : 'null') + ':' + (el.form ? el.form.id : 'null');
                  }).join(',');
                })()"#,
            ),
            expected
        );
    }
}
