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
}
