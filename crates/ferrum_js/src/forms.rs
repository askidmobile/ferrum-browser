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
    if doc.as_element(id).is_some_and(|e| e.disabled) {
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
pub(crate) fn control_kind(e: &ElementData) -> String {
    let ty = e.get_attr("type").unwrap_or("").to_ascii_lowercase();
    match e.tag_name.as_str() {
        "button" if !matches!(ty.as_str(), "button" | "reset") => "submit".into(),
        "input" | "button" => ty,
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
            opts.into_iter().find(|&n| !disabled(doc, n))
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

/// Escape on the topmost open modal dialog: dispatches `cancel` (cancelable)
/// and, when not prevented, closes the dialog with `beforetoggle` and queued
/// `toggle`/`close`. Returns true when a dialog was closed or consumed the key.
pub fn request_close_topmost_dialog(rt: &mut JsRuntime) -> bool {
    let Some(&id) = rt.doc.modal_dialogs.last() else {
        return false;
    };
    if rt.doc.get_attribute(id, "open").is_none() {
        return false;
    }
    let realm = crate::realms::active_realm_for_node(rt, id).unwrap_or(rt.realms.current);
    rt.with_realm(realm, |rt| {
        if !dialog_cancel(rt, id) {
            return;
        }
        dialog_before_close(rt, id);
        rt.doc.remove_attribute(id, "open");
        rt.doc.close_modal_dialog(id);
        rt.dom_mutated = true;
        rt.queue_toggle_event(id, "toggle", "open", "closed");
        rt.queue_toggle_event(id, "close", "open", "closed");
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
            e.input_value = value;
            e.dirty_value = false;
            e.user_edited = false;
            e.selection = None;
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

fn labelled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    let allowed = |id: NodeId| {
        doc.as_element(id).is_some_and(|e| {
            matches!(
                e.tag_name.as_str(),
                "input" | "select" | "button" | "textarea"
            ) && control_kind(e) != "hidden"
        })
    };
    if let Some(name) = doc.get_attribute(label, "for") {
        let root = doc.tree_root(label);
        if is_document_or_shadow_root(doc, root) {
            return find_element_by_id_in_tree(doc, root, &name).filter(|&i| allowed(i));
        }
        return None;
    }
    doc.descendants(label).into_iter().find(|&id| allowed(id))
}

/// Native activation, including label forwarding and undoing the pre-click
/// checked state when a listener cancels the event.
pub fn click(rt: &mut JsRuntime, id: NodeId, mut init: DomEventInit) -> bool {
    let control = std::iter::once(id).chain(rt.doc.ancestors(id)).find(|&n| {
        rt.doc.as_element(n).is_some_and(|e| {
            matches!(
                e.tag_name.as_str(),
                "label" | "button" | "select" | "input" | "textarea" | "summary" | "a"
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
    if toggled {
        set_input_checked_state(rt, node, !checked);
        rt.doc.mark_tree_mutated(node);
    }
    init.event_type = "click".into();
    init.bubbles = true;
    init.cancelable = true;
    if dispatch_dom_event(rt, Some(id), init) {
        if toggled {
            set_input_checked_state(rt, node, checked);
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
}
