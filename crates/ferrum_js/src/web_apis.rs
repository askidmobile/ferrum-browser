//! Complete Browser Web APIs for `ferrum_js`:
//! - `window`, `document`, Live DOM Elements, `style`, `classList`, Bubbling Events
//! - `console`, `performance`, Timers (`setTimeout`/`setInterval`), `requestAnimationFrame`
//! - `fetch` (`text()`, `json()`, `arrayBuffer()`), `localStorage`, `sessionStorage`
//! - HTML5 `<canvas>` 2D Context (`Canvas2dContext`) & `toDataURL("image/png")`
//! - WebGL 1.0 & WebGL 2.0 3D Programmable Shader Context (`WebGlContext`)
//! - `WebAssembly` (`Module`, `Instance`, `Memory`, `Table`, `Global`, `instantiate`, `compile`)

pub(crate) mod audio;
pub(crate) mod bitmap;
pub(crate) mod clipboard;
pub(crate) mod gamepad;
pub(crate) mod idl;
pub(crate) mod media_session;
pub(crate) mod selectors;
pub(crate) mod codecs;

use crate::value::*;
use crate::collections::{self as lists, Source};
use crate::vm::JsRuntime;
use ferrum_css::values::{parse_color, CssColor};

use ferrum_html::{CanvasSurface, Namespace, NodeId, NodeKind};
use ferrum_image::RgbaImage;
use ferrum_net::{base64, HttpRequest};
use ferrum_render::{Canvas2dContext, PaintStyle};
use ferrum_webgl::{GlslVal, WebGlContext, ALL_WEBGL_CONSTANTS};

pub fn install_web_apis(rt: &mut JsRuntime) {
    crate::validity::install_css_pattern_validator();
    install_console_and_timers(rt);
    crate::streams::install(rt);
    crate::trusted::install(rt);
    if rt.workers.dedicated() {
        let (ctor,proto)=crate::errors::install_dom(rt);
        attach_dom_exception_constants(rt,ctor);
        attach_dom_exception_constants(rt,proto);
        crate::interfaces::event_target(rt);
        crate::events::install_window(rt);
        crate::events::install(rt);
        crate::clipboard_events::install(rt);
        codecs::install(rt);
        install_navigator(rt);
        rt.set_global_fn("fetch", crate::requests::fetch);
        rt.set_global_fn("reportError", report_error);
        crate::url_api::install(rt);
        crate::pairs::install(rt);
        crate::blob::install(rt);
        crate::body::install(rt);
        crate::media::install_urls(rt);
        install_intl_and_crypto(rt);
        crate::indexed::install(rt);
        crate::channels::install(rt);
        crate::realtime::install(rt);
        crate::file_reader::install(rt);
        crate::xhr::install(rt);
        crate::vm::wasm::install(rt);
        crate::workers::install(rt);
        return;
    }
    install_window_and_storage_and_fetch(rt);
    install_dom_and_document(rt);
    crate::images::install(rt);
    crate::events::install(rt);
    crate::clipboard_events::install(rt);
    codecs::install(rt);
    audio::install(rt);
    crate::media_query::install(rt);
    crate::media::install(rt);
    for (ctor_name, iface_name) in [
        ("Image", "HTMLImageElement"),
        ("Audio", "HTMLAudioElement"),
        ("Option", "HTMLOptionElement"),
    ] {
        let global = JsVal::Object(rt.global_obj);
        if let (Ok(JsVal::Object(ctor)), Some(&proto)) = (
            rt.get_prop(&global, ctor_name),
            rt.dom_interfaces.get(iface_name),
        ) {
            rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        }
    }
    crate::fullscreen::install(rt);
    crate::workers::install(rt);
    crate::indexed::install(rt);
    crate::channels::install(rt);
    crate::realtime::install(rt);
    crate::animations::install(rt);
    crate::view_transition::install(rt);
    crate::file_reader::install(rt);
    crate::xhr::install(rt);
    install_canvas2d_prototype(rt);
    install_webgl_prototype(rt);
    crate::vm::wasm::install(rt);
    crate::xpath::install(rt);
}

/// Shared implementation of `HTMLInputElement.prototype.stepUp/stepDown`.
fn input_step_method(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    down: bool,
) -> Result<JsVal, JsVal> {
    let method = if down { "stepDown" } else { "stepUp" };
    let nid = input_idl_receiver(rt, &this)
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
    let n = args.first().map(|v| v.to_i32()).unwrap_or(1);
    if let Some(result) =
        crate::frames::live::method(rt, nid, method, &[JsVal::Number(f64::from(n))])
    {
        return result;
    }
    let kind = rt
        .doc
        .as_element(nid)
        .map(|el| el.input_kind())
        .unwrap_or(ferrum_html::InputKind::Other);
    if matches!(kind, ferrum_html::InputKind::Range) {
        let (spec, cur) = {
            let el = rt.doc.as_element(nid).unwrap();
            (el.range_spec(), el.range_value())
        };
        let Some(step) = spec.step else {
            return Err(crate::errors::dom(
                rt,
                "InvalidStateError",
                &format!(
                    "Failed to execute '{method}' on 'HTMLInputElement': This form element does not have an allowed value step."
                ),
                Some(11),
            ));
        };
        let delta = if down { -(f64::from(n)) } else { f64::from(n) };
        let next = spec.format(spec.step_by(cur, delta * step));
        if let Some(el) = rt.doc.as_element_mut(nid) {
            el.assign_value(next);
        }
        rt.doc.mark_tree_mutated(nid);
        rt.dom_mutated = true;
        return Ok(JsVal::Undefined);
    }
    let delta = i64::from(n);
    let delta = if down { -delta } else { delta };
    let result = match rt.doc.as_element_mut(nid) {
        Some(el) => el.step_input_value(delta, false),
        None => Err(ferrum_html::StepError::NotSteppable),
    };
    match result {
        Ok(_) => {
            rt.doc.mark_tree_mutated(nid);
            rt.dom_mutated = true;
        }
        Err(ferrum_html::StepError::NotSteppable) => {
            return Err(crate::errors::dom(
                rt,
                "InvalidStateError",
                &format!(
                    "Failed to execute '{method}' on 'HTMLInputElement': This form element is not steppable."
                ),
                Some(11),
            ));
        }
        Err(ferrum_html::StepError::NoStep) => {
            return Err(crate::errors::dom(
                rt,
                "InvalidStateError",
                &format!(
                    "Failed to execute '{method}' on 'HTMLInputElement': This form element does not have an allowed value step."
                ),
                Some(11),
            ));
        }
    }
    Ok(JsVal::Undefined)
}

fn input_idl_receiver(rt: &JsRuntime, this: &JsVal) -> Option<NodeId> {
    unwrap_dom_node(rt, this)
        .filter(|&n| rt.doc.as_element(n).is_some_and(|e| e.tag_name == "input"))
}

/// `valueAsDate` / `valueAsNumber` accessors and `stepUp` / `stepDown`
/// operations on `HTMLInputElement.prototype` (Chrome 159 measurements).
fn install_input_idl(rt: &mut JsRuntime) {
    let Some(&proto) = rt.dom_interfaces.get("HTMLInputElement") else {
        return;
    };
    let date_get = rt.alloc_native_fn("get valueAsDate", |rt, this, _| {
        let nid = input_idl_receiver(rt, &this)
            .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
        get_dom_node_prop(rt, nid, "valueAsDate").unwrap_or(Ok(JsVal::Null))
    });
    let date_set = rt.alloc_native_fn("set valueAsDate", |rt, this, args| {
        let nid = input_idl_receiver(rt, &this)
            .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
        set_dom_node_prop(
            rt,
            nid,
            "valueAsDate",
            args.first().cloned().unwrap_or(JsVal::Undefined),
        )?;
        Ok(JsVal::Undefined)
    });
    rt.heap[proto.0].accessor("valueAsDate", date_get, true, true);
    rt.heap[proto.0].accessor("valueAsDate", date_set, false, true);
    let num_get = rt.alloc_native_fn("get valueAsNumber", |rt, this, _| {
        let nid = input_idl_receiver(rt, &this)
            .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
        get_dom_node_prop(rt, nid, "valueAsNumber").unwrap_or(Ok(JsVal::Number(f64::NAN)))
    });
    let num_set = rt.alloc_native_fn("set valueAsNumber", |rt, this, args| {
        let nid = input_idl_receiver(rt, &this)
            .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))?;
        set_dom_node_prop(
            rt,
            nid,
            "valueAsNumber",
            args.first().cloned().unwrap_or(JsVal::Undefined),
        )?;
        Ok(JsVal::Undefined)
    });
    rt.heap[proto.0].accessor("valueAsNumber", num_get, true, true);
    rt.heap[proto.0].accessor("valueAsNumber", num_set, false, true);
    rt.set_native_method(proto, "stepUp", |rt, this, args| {
        input_step_method(rt, this, args, false)
    });
    rt.set_native_method(proto, "stepDown", |rt, this, args| {
        input_step_method(rt, this, args, true)
    });
}

/// `self.reportError(e)` (WHATWG HTML): runs "report an exception" so the
/// error reaches `error` listeners and, unless canceled, the console.
fn report_error(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(error) = args.first().cloned() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'reportError': 1 argument required, but only 0 present.",
        ));
    };
    rt.report_exception(error);
    Ok(JsVal::Undefined)
}

fn window_open_features_flags(features: &str) -> (bool, bool) {
    let mut noopener = false;
    let mut noreferrer = false;
    for raw in features.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let (name, val) = match token.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (token, None),
        };
        let enabled = !val.is_some_and(|v| {
            v == "0" || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("false")
        });
        if enabled {
            if name.eq_ignore_ascii_case("noreferrer") {
                noreferrer = true;
                noopener = true;
            } else if name.eq_ignore_ascii_case("noopener") {
                noopener = true;
            }
        }
    }
    (noopener, noreferrer)
}

fn anchor_referrer_policy(
    doc: &ferrum_html::Document,
    aid: NodeId,
) -> Option<ferrum_net::ReferrerPolicy> {
    let el = doc.as_element(aid)?;
    if el.get_attr("rel").is_some_and(|v| {
        v.split_ascii_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case("noreferrer"))
    }) {
        Some(ferrum_net::ReferrerPolicy::NoReferrer)
    } else {
        el.get_attr("referrerpolicy")
            .and_then(ferrum_net::ReferrerPolicy::parse)
    }
}

fn resolve_open_target_url(base_url: &ferrum_net::Url, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .as_bytes()
            .get(..11)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
        || trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed.eq_ignore_ascii_case("about:srcdoc")
    {
        return trimmed.to_owned();
    }
    base_url
        .join(trimmed)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| trimmed.to_owned())
}

fn popup_handle_is_closed(rt: &JsRuntime, win_id: ObjId) -> bool {
    matches!(rt.get_hidden(win_id, "@@opened_closed"), Some(JsVal::Bool(true)))
}

fn popup_handle_id(rt: &JsRuntime, win_id: ObjId) -> Option<u64> {
    match rt.get_hidden(win_id, "@@opened_popup_id") {
        Some(JsVal::Number(n)) if n.is_finite() && n >= 1.0 => Some(n as u64),
        _ => None,
    }
}

pub(crate) fn effective_creator_origin(rt: &mut JsRuntime, caller_realm: u16) -> Option<String> {
    if crate::realms::effective_popup_sandbox(rt, caller_realm)
        .is_some_and(|sb| !sb.allow_same_origin)
    {
        return None;
    }
    let origin = rt.with_realm(caller_realm, |rt| crate::frames::origin_string(rt));
    (!origin.is_empty() && origin != "null").then_some(origin)
}

fn navigate_opened_location(rt: &mut JsRuntime, loc_id: ObjId, raw: &str, replace: bool) {
    let Some(JsVal::Object(win_id)) = rt.get_hidden(loc_id, "@@opened_win") else {
        return;
    };
    if popup_handle_is_closed(rt, win_id) {
        return;
    }
    let Some(popup_id) = popup_handle_id(rt, win_id) else {
        return;
    };
    let caller_realm = rt.realms.caller;
    if !crate::realms::sandbox_allows_popup(rt, caller_realm) {
        return;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .as_bytes()
            .get(..11)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
    {
        return;
    }
    let (base, caller_doc_url) = rt.with_realm(caller_realm, |rt| {
        (rt.document_base_url.clone(), rt.base_url.clone())
    });
    let resolved = if trimmed.eq_ignore_ascii_case("about:blank") {
        Some(ferrum_net::Url::parse("about:blank").expect("about:blank is valid"))
    } else {
        base.join(trimmed).ok().filter(|url| {
            matches!(url.scheme.as_str(), "http" | "https")
                && base.allows_navigation_to(url)
                && caller_doc_url.allows_navigation_to(url)
        })
    };
    if let Some(url) = resolved {
        let initiator_url = matches!(caller_doc_url.scheme.as_str(), "http" | "https")
            .then_some(caller_doc_url);
        let is_blank = url.scheme == "about" && url.opaque.as_deref() == Some("blank");
        let creator_origin = is_blank
            .then(|| effective_creator_origin(rt, caller_realm))
            .flatten();
        let creator_base_url = (is_blank
            && creator_origin.is_some()
            && matches!(base.scheme.as_str(), "http" | "https"))
        .then_some(base);
        if !matches!(
            rt.get_hidden(loc_id, "@@opened_cross_origin"),
            Some(JsVal::Bool(true))
        ) {
            rt.set_hidden(loc_id, "@@opened_href", JsVal::str(url.to_string()));
        }
        let seq = crate::popup::alloc_popup_seq();
        let _ = crate::popup::enqueue_popup_op(
            &mut rt.pending_popup_ops,
            seq,
            crate::PopupOp::Navigate(
                popup_id,
                url,
                replace,
                initiator_url,
                None,
                creator_base_url,
                creator_origin,
            ),
            64,
        );
    }
}

fn prepare_cross_tab_message(
    rt: &mut JsRuntime,
    args: &[JsVal],
) -> Result<(Vec<u8>, String, String), JsVal> {
    if args.is_empty() {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    }
    let caller_realm = rt.realms.caller;
    let sender = if crate::realms::effective_popup_sandbox(rt, caller_realm)
        .is_some_and(|sb| !sb.allow_same_origin)
    {
        String::from("null")
    } else {
        rt.with_realm(caller_realm, |rt| crate::frames::origin_string(rt))
    };
    let has_third = args.get(2).is_some_and(|v| !matches!(v, JsVal::Undefined));
    let (target, transfer_arg, transfer_is_seq) = if !has_third
        && matches!(
            args.get(1),
            None | Some(JsVal::Undefined | JsVal::Null | JsVal::Object(_))
        ) {
        if let Some(opts @ JsVal::Object(_)) = args.get(1) {
            let target = match rt.get_prop(opts, "targetOrigin")? {
                JsVal::Undefined => "/".into(),
                v => rt.val_to_string(&v),
            };
            (target, Some(opts), false)
        } else {
            ("/".into(), None, false)
        }
    } else {
        let target = rt.val_to_string(&args[1]);
        let t_arg = match args.get(2) {
            None | Some(JsVal::Undefined) => None,
            Some(v @ JsVal::Object(_)) => {
                if matches!(
                    rt.get_prop(v, "@@iterator")?,
                    JsVal::Null | JsVal::Undefined
                ) {
                    return Err(rt.throw_str("TypeError: expected transfer sequence"));
                }
                Some(v)
            }
            Some(_) => return Err(rt.throw_str("TypeError: expected transfer sequence")),
        };
        (target, t_arg, true)
    };
    let target_origin = match target.as_str() {
        "*" => String::from("*"),
        "/" => {
            if sender == "null" {
                String::new()
            } else {
                sender.clone()
            }
        }
        _ => {
            let parsed = ferrum_net::Url::parse(&target)
                .map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))?;
            let wo = parsed.web_origin();
            if wo == "null" { String::new() } else { wo }
        }
    };
    let (data, transfers) = crate::structured::prepare(
        rt,
        &args[0],
        transfer_arg,
        transfer_is_seq,
        crate::MAX_POPUP_MESSAGE_BYTES,
    )?;
    // Cross-tab MessagePort transfer is not supported across isolated tab
    // processes; reject before committing so caller ports are never detached.
    if !transfers.ports.is_empty() {
        return Err(throw_dom_exception(rt, 25, "DataCloneError"));
    }
    let payload = data
        .to_packet()
        .map_err(|_| throw_dom_exception(rt, 25, "DataCloneError"))?;
    let _ = crate::structured::commit_transfer(rt, transfers);
    Ok((payload, sender, target_origin))
}

fn popup_post_message(rt: &mut JsRuntime, win_id: ObjId, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let caller_realm = rt.realms.caller;
    let (payload, sender, target_origin) = prepare_cross_tab_message(rt, args)?;
    if !popup_handle_is_closed(rt, win_id)
        && let Some(popup_id) = popup_handle_id(rt, win_id)
        && rt.pending_popup_ops.len() < 64
    {
        let caller_identity = rt.realms.realm_identity(caller_realm);
        let is_opening_realm = caller_identity.is_some()
            && rt.popup_realms.get(&popup_id).copied() == caller_identity;
        let sender_realm = if is_opening_realm {
            None
        } else {
            Some(caller_identity.unwrap_or((u16::MAX, u64::MAX)))
        };
        let seq = crate::popup::alloc_popup_seq();
        let _ = crate::popup::enqueue_popup_op(
            &mut rt.pending_popup_ops,
            seq,
            crate::PopupOp::PostMessage(
                popup_id,
                sender_realm,
                payload,
                sender,
                target_origin,
            ),
            64,
        );
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn opener_reply_proxy(
    rt: &mut JsRuntime,
    opener_tab_id: u32,
    opener_nav_gen: u64,
    popup_id: u64,
    reply_realm: Option<(u16, u64)>,
) -> ObjId {
    let key = (opener_tab_id, opener_nav_gen, popup_id, reply_realm);
    if let Some(&existing) = rt.opener_reply_handles.get(&key)
        && rt.heap.get(existing.0).is_some_and(|o| o.alive)
    {
        return existing;
    }
    let proxy = rt.alloc_plain_obj();
    rt.set_hidden(proxy, "@@reply_tab_id", JsVal::Number(opener_tab_id as f64));
    rt.set_hidden(proxy, "@@reply_nav_gen", JsVal::Number(opener_nav_gen as f64));
    rt.set_hidden(proxy, "@@reply_popup_id", JsVal::Number(popup_id as f64));
    if let Some((realm, gen_id)) = reply_realm {
        rt.set_hidden(proxy, "@@reply_realm", JsVal::Number(realm as f64));
        rt.set_hidden(proxy, "@@reply_realm_gen", JsVal::Number(gen_id as f64));
    }
    rt.set_hidden(proxy, "@@reply_closed", JsVal::Bool(false));
    rt.set_prop_raw(proxy, "window", JsVal::Object(proxy));
    rt.set_prop_raw(proxy, "self", JsVal::Object(proxy));
    let closed_get = rt.alloc_native_fn("get closed", |rt, this, _| {
        if let JsVal::Object(id) = this {
            return Ok(JsVal::Bool(matches!(
                rt.get_hidden(id, "@@reply_closed"),
                Some(JsVal::Bool(true))
            )));
        }
        Ok(JsVal::Bool(true))
    });
    rt.heap[proxy.0].accessor("closed", closed_get, true, true);
    rt.set_native_method(proxy, "postMessage", |rt, this, args| {
        let JsVal::Object(id) = this else {
            return Err(rt.throw_str("TypeError: invalid window receiver"));
        };
        let (payload, sender, target_origin) = prepare_cross_tab_message(rt, args)?;
        if !matches!(rt.get_hidden(id, "@@reply_closed"), Some(JsVal::Bool(true)))
            && let (
                Some(JsVal::Number(tab_id)),
                Some(JsVal::Number(nav_gen)),
                Some(JsVal::Number(popup_id)),
            ) = (
                rt.get_hidden(id, "@@reply_tab_id"),
                rt.get_hidden(id, "@@reply_nav_gen"),
                rt.get_hidden(id, "@@reply_popup_id"),
            )
            && rt.pending_popup_ops.len() < 64
        {
            let reply_realm = match (
                rt.get_hidden(id, "@@reply_realm"),
                rt.get_hidden(id, "@@reply_realm_gen"),
            ) {
                (Some(JsVal::Number(r)), Some(JsVal::Number(g)))
                    if r.is_finite() && r >= 0.0 && g.is_finite() && g >= 0.0 =>
                {
                    Some((r as u16, g as u64))
                }
                _ => None,
            };
            let seq = crate::popup::alloc_popup_seq();
            let _ = crate::popup::enqueue_popup_op(
                &mut rt.pending_popup_ops,
                seq,
                crate::PopupOp::ReplyMessage(
                    tab_id as u32,
                    nav_gen as u64,
                    popup_id as u64,
                    reply_realm,
                    payload,
                    sender,
                    target_origin,
                ),
                64,
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.opener_reply_handles.insert(key, proxy);
    proxy
}

pub(crate) fn rebind_popup_window_handle(
    rt: &mut JsRuntime,
    popup_id: u64,
    realm: u16,
) -> ObjId {
    let initial_url = ferrum_net::Url::parse("about:blank").expect("about:blank is valid");
    let global = rt.global_obj;
    let win = make_opened_window_handle(rt, popup_id, initial_url, global, realm);
    if let Some((url, origin)) = rt.popup_locations.get(&popup_id).cloned() {
        rt.mark_popup_navigated(popup_id, &url, &origin);
    }
    if let Some(&closable) = rt.popup_closables.get(&popup_id) {
        let _ = rt.mark_popup_closable(popup_id, closable);
    }
    win
}

fn read_opened_location_href(rt: &mut JsRuntime, loc_id: ObjId) -> Result<String, JsVal> {
    if matches!(
        rt.get_hidden(loc_id, "@@opened_cross_origin"),
        Some(JsVal::Bool(true))
    ) {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    }
    if let Some(JsVal::Str(origin)) = rt.get_hidden(loc_id, "@@opened_origin") {
        let origin_str = origin.to_string();
        let caller_origin = effective_creator_origin(rt, rt.realms.caller);
        if origin_str == "null" || caller_origin.as_deref() != Some(origin_str.as_str()) {
            return Err(throw_dom_exception(rt, 18, "SecurityError"));
        }
    }
    if let Some(JsVal::Str(href)) = rt.get_hidden(loc_id, "@@opened_href") {
        return Ok(href.to_string());
    }
    Ok(String::from("about:blank"))
}

fn make_opened_window_handle(
    rt: &mut JsRuntime,
    popup_id: u64,
    initial_url: ferrum_net::Url,
    opener: ObjId,
    realm: u16,
) -> ObjId {
    let win = rt.alloc_plain_obj();
    let loc = rt.alloc_plain_obj();
    rt.set_hidden(loc, "@@opened_href", JsVal::str(initial_url.to_string()));
    rt.set_hidden(loc, "@@opened_cross_origin", JsVal::Bool(false));
    rt.set_hidden(loc, "@@opened_win", JsVal::Object(win));

    let href_get = rt.alloc_native_fn("get href", |rt, this, _| {
        let JsVal::Object(id) = this else {
            return Ok(JsVal::str("about:blank"));
        };
        Ok(JsVal::str(read_opened_location_href(rt, id)?))
    });
    let href_set = rt.alloc_native_fn("set href", |rt, this, args| {
        if let JsVal::Object(id) = this
            && let Some(arg) = args.first()
        {
            let raw = rt.val_to_string(arg);
            navigate_opened_location(rt, id, &raw, false);
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[loc.0].accessor("href", href_get, true, true);
    rt.heap[loc.0].accessor("href", href_set, false, true);
    for &(prop, getter_name) in &[
        ("origin", "get origin"),
        ("protocol", "get protocol"),
        ("host", "get host"),
        ("hostname", "get hostname"),
        ("port", "get port"),
        ("pathname", "get pathname"),
        ("search", "get search"),
        ("hash", "get hash"),
    ] {
        let getter = match prop {
            "origin" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str("null"));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .map(|u| u.web_origin())
                    .unwrap_or_else(|_| String::from("null"));
                Ok(JsVal::str(out))
            }),
            "protocol" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str("about:"));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .map(|u| format!("{}:", u.scheme))
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
            "host" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str(""));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .map(|u| match u.port {
                        Some(p) => format!("{}:{p}", u.host),
                        None => u.host,
                    })
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
            "hostname" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str(""));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .map(|u| u.host)
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
            "port" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str(""));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .ok()
                    .and_then(|u| u.port.map(|p| p.to_string()))
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
            "pathname" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str("blank"));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .map(|u| u.opaque.unwrap_or(u.path))
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
            "search" => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str(""));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .ok()
                    .and_then(|u| u.query.filter(|q| !q.is_empty()).map(|q| format!("?{q}")))
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
            _ => rt.alloc_native_fn(getter_name, |rt, this, _| {
                let JsVal::Object(id) = this else {
                    return Ok(JsVal::str(""));
                };
                let href = read_opened_location_href(rt, id)?;
                let out = ferrum_net::Url::parse(&href)
                    .ok()
                    .and_then(|u| {
                        u.fragment
                            .filter(|f| !f.is_empty())
                            .map(|f| format!("#{f}"))
                    })
                    .unwrap_or_default();
                Ok(JsVal::str(out))
            }),
        };
        rt.heap[loc.0].accessor(prop, getter, true, true);
    }
    rt.set_native_method(loc, "assign", |rt, this, args| {
        if let JsVal::Object(id) = this
            && let Some(arg) = args.first()
        {
            let raw = rt.val_to_string(arg);
            navigate_opened_location(rt, id, &raw, false);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(loc, "replace", |rt, this, args| {
        if let JsVal::Object(id) = this
            && let Some(arg) = args.first()
        {
            let raw = rt.val_to_string(arg);
            navigate_opened_location(rt, id, &raw, true);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(loc, "toString", |rt, this, _| {
        let JsVal::Object(id) = this else {
            return Ok(JsVal::str("about:blank"));
        };
        Ok(JsVal::str(read_opened_location_href(rt, id)?))
    });

    rt.set_hidden(win, "@@opened_loc", JsVal::Object(loc));
    rt.set_hidden(win, "@@opened_popup_id", JsVal::Number(popup_id as f64));
    rt.set_hidden(win, "@@opened_closed", JsVal::Bool(false));
    rt.set_hidden(win, "@@opened_closable", JsVal::Bool(true));
    let closed_get = rt.alloc_native_fn("get closed", |rt, this, _| {
        if let JsVal::Object(id) = this {
            return Ok(JsVal::Bool(popup_handle_is_closed(rt, id)));
        }
        Ok(JsVal::Bool(true))
    });
    rt.heap[win.0].accessor("closed", closed_get, true, true);
    rt.set_prop_raw(win, "opener", JsVal::Object(opener));
    rt.set_prop_raw(win, "window", JsVal::Object(win));
    rt.set_prop_raw(win, "self", JsVal::Object(win));
    let loc_get = rt.alloc_native_fn("get location", |rt, this, _| {
        if let JsVal::Object(id) = this
            && let Some(v) = rt.get_hidden(id, "@@opened_loc")
        {
            return Ok(v);
        }
        Ok(JsVal::Undefined)
    });
    let loc_set = rt.alloc_native_fn("set location", |rt, this, args| {
        if let JsVal::Object(id) = this
            && let Some(JsVal::Object(loc_id)) = rt.get_hidden(id, "@@opened_loc")
            && let Some(arg) = args.first()
        {
            let raw = rt.val_to_string(arg);
            navigate_opened_location(rt, loc_id, &raw, false);
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[win.0].accessor("location", loc_get, true, true);
    rt.heap[win.0].accessor("location", loc_set, false, true);
    rt.set_native_method(win, "focus", |rt, this, _| {
        if let JsVal::Object(id) = this
            && !popup_handle_is_closed(rt, id)
            && let Some(popup_id) = popup_handle_id(rt, id)
        {
            let seq = crate::popup::alloc_popup_seq();
            let _ = crate::popup::enqueue_popup_op(
                &mut rt.pending_popup_ops,
                seq,
                crate::PopupOp::Focus(popup_id),
                64,
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(win, "blur", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(win, "postMessage", |rt, this, args| {
        let JsVal::Object(id) = this else {
            return Err(rt.throw_str("TypeError: invalid window receiver"));
        };
        popup_post_message(rt, id, args)
    });
    rt.set_native_method(win, "close", |rt, this, _| {
        if let JsVal::Object(id) = this
            && !popup_handle_is_closed(rt, id)
            && !matches!(
                rt.get_hidden(id, "@@opened_closable"),
                Some(JsVal::Bool(false))
            )
            && let Some(popup_id) = popup_handle_id(rt, id)
            && crate::popup::enqueue_popup_op(
                &mut rt.pending_popup_ops,
                crate::popup::alloc_popup_seq(),
                crate::PopupOp::Close(popup_id),
                64,
            )
        {
            rt.mark_popup_closed_optimistic(popup_id);
        }
        Ok(JsVal::Undefined)
    });
    rt.popup_handles.insert(popup_id, win);
    if let Some(identity) = rt.realms.realm_identity(realm) {
        rt.popup_realms.insert(popup_id, identity);
    }
    win
}

/// `window.open(url, target, features)` (WHATWG HTML §7.2.2).
fn window_open(rt: &mut JsRuntime, _this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let raw_url = match args.first() {
        None | Some(JsVal::Undefined) => String::new(),
        Some(v) => rt.val_to_string(v),
    };
    let raw_target = match args.get(1) {
        None | Some(JsVal::Undefined) => String::from("_blank"),
        Some(v) => rt.val_to_string(v),
    };
    let features = match args.get(2) {
        None | Some(JsVal::Undefined) => String::new(),
        Some(v) => rt.val_to_string(v),
    };
    let target = raw_target.trim();
    let target = if target.is_empty() { "_blank" } else { target };
    let (noopener, noreferrer) = window_open_features_flags(&features);
    // Per HTML §7.2.2 (`window.open` + `noopener`/`noreferrer`), non-reserved
    // target names must open a fresh auxiliary browsing context (`_blank`)
    // rather than reusing/navigating an existing named frame or popup.
    let target = if noopener
        && !target.eq_ignore_ascii_case("_self")
        && !target.eq_ignore_ascii_case("_top")
        && !target.eq_ignore_ascii_case("_parent")
    {
        "_blank"
    } else {
        target
    };
    let referrer_policy = noreferrer.then_some(ferrum_net::ReferrerPolicy::NoReferrer);
    let caller_realm = rt.realms.current;
    let caller_global = rt.global_obj;
    let user_activation = rt.fullscreen.transient();
    let base_url = rt
        .realms
        .document_base_url_for(caller_realm, &rt.document_base_url)
        .clone();
    let caller_doc_url = rt.base_url.clone();
    let resolved_for_frame = resolve_open_target_url(&base_url, &raw_url);

    let is_self_name = !target.eq_ignore_ascii_case("_blank")
        && !target.eq_ignore_ascii_case("_top")
        && !target.eq_ignore_ascii_case("_parent")
        && crate::frames::window_name_for_realm(rt, caller_realm).as_deref() == Some(target);
    if target.eq_ignore_ascii_case("_self") || is_self_name {
        if !raw_url.trim().is_empty() {
            let _ = crate::realms::navigate_location_with_referrer(
                rt,
                caller_realm,
                resolved_for_frame,
                false,
                user_activation,
                referrer_policy,
            );
        }
        return Ok(if noopener {
            JsVal::Null
        } else {
            JsVal::Object(caller_global)
        });
    }
    let is_top_name = !target.eq_ignore_ascii_case("_blank")
        && !target.eq_ignore_ascii_case("_parent")
        && if rt.frames.depth == 0 {
            crate::frames::window_name_for_realm(rt, 0).as_deref() == Some(target)
        } else {
            !rt.frames.opaque && rt.frames.top_window_name.as_deref() == Some(target)
        };
    if target.eq_ignore_ascii_case("_top") || is_top_name {
        if caller_realm != 0 && !crate::realms::sandbox_allows_top_nav(rt, caller_realm, user_activation) {
            return Ok(JsVal::Null);
        }
        if !raw_url.trim().is_empty() {
            if rt.frames.depth > 0 {
                if let Ok(url) = ferrum_net::Url::parse_web(&resolved_for_frame, Some(&base_url))
                    && !url.scheme.eq_ignore_ascii_case("javascript")
                    && rt.frames.nav_outbox.len() < 64
                {
                    let is_blank =
                        url.scheme == "about" && url.opaque.as_deref() == Some("blank");
                    let creator_origin = is_blank
                        .then(|| effective_creator_origin(rt, caller_realm))
                        .flatten();
                    let creator_base_url = (is_blank
                        && creator_origin.is_some()
                        && matches!(base_url.scheme.as_str(), "http" | "https"))
                    .then(|| base_url.clone());
                    rt.frames.nav_outbox.push_back(crate::frames::RemoteNav {
                        to: crate::frames::Endpoint::Top,
                        url,
                        replace: false,
                        referrer_policy,
                        creator_base_url,
                        creator_origin,
                        user_activation,
                    });
                }
            } else {
                let _ = crate::realms::navigate_location_with_referrer(
                    rt,
                    0,
                    resolved_for_frame,
                    false,
                    user_activation,
                    referrer_policy,
                );
            }
        }
        return Ok(if noopener {
            JsVal::Null
        } else {
            rt.get_prop(&JsVal::Object(caller_global), "top")
                .unwrap_or(JsVal::Null)
        });
    }
    let is_parent_name = !target.eq_ignore_ascii_case("_blank")
        && !target.eq_ignore_ascii_case("_self")
        && !target.eq_ignore_ascii_case("_top")
        && rt.frames.depth > 1
        && !rt.frames.opaque
        && rt.frames.same_origin_parent
        && rt.frames.parent_window_name.as_deref() == Some(target);
    if target.eq_ignore_ascii_case("_parent") || is_parent_name {
        if caller_realm == 0 && rt.frames.depth > 0 {
            if !raw_url.trim().is_empty()
                && let Ok(url) = ferrum_net::Url::parse_web(&resolved_for_frame, Some(&base_url))
                && !url.scheme.eq_ignore_ascii_case("javascript")
                && rt.frames.nav_outbox.len() < 64
            {
                let is_blank = url.scheme == "about" && url.opaque.as_deref() == Some("blank");
                let creator_origin = is_blank
                    .then(|| effective_creator_origin(rt, caller_realm))
                    .flatten();
                let creator_base_url = (is_blank
                    && creator_origin.is_some()
                    && matches!(base_url.scheme.as_str(), "http" | "https"))
                .then(|| base_url.clone());
                rt.frames.nav_outbox.push_back(crate::frames::RemoteNav {
                    to: crate::frames::Endpoint::Parent,
                    url,
                    replace: false,
                    referrer_policy,
                    creator_base_url,
                    creator_origin,
                    user_activation,
                });
            }
            return Ok(if noopener {
                JsVal::Null
            } else {
                rt.get_prop(&JsVal::Object(caller_global), "parent")
                    .unwrap_or(JsVal::Null)
            });
        }
        let parent_realm = if caller_realm == 0 {
            0
        } else {
            rt.realms
                .meta(caller_realm)
                .and_then(|m| m.parent_realm)
                .unwrap_or(0)
        };
        if parent_realm == 0
            && caller_realm != 0
            && !crate::realms::sandbox_allows_top_nav(rt, caller_realm, user_activation)
        {
            return Ok(JsVal::Null);
        }
        if !raw_url.trim().is_empty() {
            let _ = crate::realms::navigate_location_with_referrer(
                rt,
                parent_realm,
                resolved_for_frame,
                false,
                user_activation,
                referrer_policy,
            );
        }
        return Ok(if noopener {
            JsVal::Null
        } else {
            rt.get_prop(&JsVal::Object(caller_global), "parent")
                .unwrap_or(JsVal::Null)
        });
    }

    // Resolve existing named embedded `<iframe>` browsing contexts before popup
    // restrictions or creating a new auxiliary tab.
    if !target.eq_ignore_ascii_case("_blank")
        && let Some(frame_nid) = crate::realms::find_named_iframe_from_realm(rt, caller_realm, target)
    {
        if !raw_url.trim().is_empty() {
            let _ = crate::realms::navigate_iframe_node(
                rt,
                frame_nid,
                resolved_for_frame,
                &base_url,
                false,
                user_activation,
                referrer_policy,
            );
        }
        return Ok(if noopener {
            JsVal::Null
        } else {
            iframe_content_window(rt, frame_nid)
        });
    }
    if !target.eq_ignore_ascii_case("_blank") && rt.frames.depth > 0 {
        fn find_remote_named(
            entries: &[crate::frames::FrameEntry],
            name: &str,
        ) -> Option<crate::frames::Endpoint> {
            for e in entries {
                if e.name == name {
                    return Some(match e.target {
                        crate::frames::ChildTarget::SelfWindow => crate::frames::Endpoint::Local,
                        crate::frames::ChildTarget::ParentWindow => crate::frames::Endpoint::Parent,
                        crate::frames::ChildTarget::Sibling(id) => crate::frames::Endpoint::Sibling(id),
                        crate::frames::ChildTarget::TopChild(id) => crate::frames::Endpoint::TopChild(id),
                        crate::frames::ChildTarget::RemotePath(p) => {
                            crate::frames::Endpoint::RemotePath(p)
                        }
                    });
                }
                if let Some(ep) = find_remote_named(&e.children, name) {
                    return Some(ep);
                }
            }
            None
        }
        if let Some(ep) = find_remote_named(&rt.frames.parent_frames, target)
            .or_else(|| find_remote_named(&rt.frames.top_frames, target))
        {
            if !raw_url.trim().is_empty()
                && let Ok(url) = ferrum_net::Url::parse_web(&resolved_for_frame, Some(&base_url))
                && !url.scheme.eq_ignore_ascii_case("javascript")
                && rt.frames.nav_outbox.len() < 64
            {
                let is_blank = url.scheme == "about" && url.opaque.as_deref() == Some("blank");
                let creator_origin = is_blank
                    .then(|| effective_creator_origin(rt, caller_realm))
                    .flatten();
                let creator_base_url = (is_blank
                    && creator_origin.is_some()
                    && matches!(base_url.scheme.as_str(), "http" | "https"))
                .then(|| base_url.clone());
                rt.frames.nav_outbox.push_back(crate::frames::RemoteNav {
                    to: ep,
                    url,
                    replace: false,
                    referrer_policy,
                    creator_base_url,
                    creator_origin,
                    user_activation,
                });
            }
            return Ok(if noopener {
                JsVal::Null
            } else {
                crate::frames::proxy(rt, ep)
            });
        }
    }

    let trimmed = raw_url.trim();
    let initiator_url = matches!(caller_doc_url.scheme.as_str(), "http" | "https")
        .then_some(caller_doc_url);

    // Reuse an existing still-open named popup tab opened by this browsing context.
    if !target.eq_ignore_ascii_case("_blank")
        && let Some(&existing_id) = rt.named_popups.get(target)
        && let Some(&existing_win) = rt.popup_handles.get(&existing_id)
        && !popup_handle_is_closed(rt, existing_win)
    {
        if !trimmed.is_empty()
            && !trimmed
                .as_bytes()
                .get(..11)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
        {
            let resolved = if trimmed.eq_ignore_ascii_case("about:blank") {
                Some(ferrum_net::Url::parse("about:blank").expect("about:blank is valid"))
            } else {
                base_url.join(trimmed).ok().filter(|u| {
                    matches!(u.scheme.as_str(), "http" | "https")
                        && base_url.allows_navigation_to(u)
                        && rt.base_url.allows_navigation_to(u)
                })
            };
            if let Some(resolved) = resolved {
                let is_blank =
                    resolved.scheme == "about" && resolved.opaque.as_deref() == Some("blank");
                let creator_origin = is_blank
                    .then(|| effective_creator_origin(rt, caller_realm))
                    .flatten();
                let creator_base_url = (is_blank
                    && creator_origin.is_some()
                    && matches!(base_url.scheme.as_str(), "http" | "https"))
                .then(|| base_url.clone());
                if let Some(JsVal::Object(loc_id)) = rt.get_hidden(existing_win, "@@opened_loc")
                    && !matches!(
                        rt.get_hidden(loc_id, "@@opened_cross_origin"),
                        Some(JsVal::Bool(true))
                    )
                {
                    rt.set_hidden(loc_id, "@@opened_href", JsVal::str(resolved.to_string()));
                }
                let seq = crate::popup::alloc_popup_seq();
                let _ = crate::popup::enqueue_popup_op(
                    &mut rt.pending_popup_ops,
                    seq,
                    crate::PopupOp::Navigate(
                        existing_id,
                        resolved,
                        false,
                        initiator_url,
                        referrer_policy,
                        creator_base_url,
                        creator_origin,
                    ),
                    64,
                );
            }
        }
        return Ok(if noopener {
            JsVal::Null
        } else {
            JsVal::Object(existing_win)
        });
    }

    // Host-known sibling/group named targets can be reused without requiring
    // fresh transient user activation; creating a brand-new context still
    // requires sandbox `allow-popups` and transient user activation.
    let host_known_target = !target.eq_ignore_ascii_case("_blank")
        && !noopener
        && rt.host_named_windows.contains_key(target);
    if !host_known_target && !crate::realms::sandbox_allows_popup(rt, caller_realm) {
        return Ok(JsVal::Null);
    }
    if !user_activation && !host_known_target {
        return Ok(JsVal::Null);
    }
    let navigate_if_reused = !trimmed.is_empty();
    let resolved = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        ferrum_net::Url::parse("about:blank").expect("about:blank is valid")
    } else if trimmed
        .as_bytes()
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
    {
        return Ok(JsVal::Null);
    } else {
        let Ok(url) = base_url.join(trimmed) else {
            return Ok(JsVal::Null);
        };
        if !matches!(url.scheme.as_str(), "http" | "https")
            || !base_url.allows_navigation_to(&url)
            || !rt.base_url.allows_navigation_to(&url)
        {
            return Ok(JsVal::Null);
        }
        url
    };
    if rt.pending_open_tabs.len() >= 8 {
        return Ok(JsVal::Null);
    }
    let popup_id = if noopener {
        None
    } else {
        Some(crate::popup::alloc_popup_id())
    };
    let window_name = (!target.eq_ignore_ascii_case("_blank")).then(|| target.to_owned());
    let sandbox = crate::realms::inherited_sandbox_for_popup(rt, caller_realm);
    let allow_create = user_activation && crate::realms::sandbox_allows_popup(rt, caller_realm);
    if !host_known_target {
        rt.fullscreen.consume_transient();
    }
    let is_blank = resolved.scheme == "about" && resolved.opaque.as_deref() == Some("blank");
    let creator_origin = effective_creator_origin(rt, caller_realm);
    let creator_base_url = (is_blank
        && creator_origin.is_some()
        && matches!(base_url.scheme.as_str(), "http" | "https"))
    .then(|| base_url.clone());
    let session_storage_snapshot = if allow_create
        && popup_id.is_some()
        && sandbox.is_none_or(|sb| sb.allow_same_origin)
        && creator_origin.is_some()
        && let Some(storage_url) = crate::storage::storage_origin_url(rt)
    {
        Some((storage_url.origin(), rt.snapshot_session_entries()))
    } else {
        None
    };
    let target_closable = if target.eq_ignore_ascii_case("_blank") {
        true
    } else {
        rt.host_named_windows.get(target).copied().unwrap_or(true)
    };
    let open = crate::OpenTabRequest {
        url: resolved.clone(),
        initiator_url,
        referrer_policy,
        popup_id,
        window_name,
        sandbox,
        allow_create,
        navigate_if_reused,
        creator_base_url,
        creator_origin,
        session_storage_snapshot,
        seq: crate::popup::alloc_popup_seq(),
    };
    rt.pending_open_tabs.push_back((open, false));
    match popup_id {
        None => Ok(JsVal::Null),
        Some(id) => {
            let win = make_opened_window_handle(
                rt,
                id,
                resolved,
                caller_global,
                caller_realm,
            );
            if !target_closable {
                rt.set_hidden(win, "@@opened_closable", JsVal::Bool(false));
            }
            if !target.eq_ignore_ascii_case("_blank") {
                rt.named_popups.insert(target.to_owned(), id);
            }
            Ok(JsVal::Object(win))
        }
    }
}

pub(crate) fn focus_dom_node(rt: &mut JsRuntime, nid: NodeId) {
    if rt.doc.as_element(nid).is_some_and(|el| {
        matches!(el.tag_name.as_str(), "input" | "textarea") && !el.selection_initialized
    }) && let Some(el) = rt.doc.as_element_mut(nid)
    {
        // Chrome 159: focusing a text control initializes its selection
        // (and ends the fresh type=text setRangeText quirk).
        el.selection_initialized = true;
    }
    if rt.focused_node == Some(nid) {
        return;
    }
    crate::content_editable::reset_composition(rt);
    let prev = rt.focused_node;
    let old_chain = prev
        .map(|p| crate::realms::focused_child_realm_chain(rt, p))
        .unwrap_or_default();
    let new_chain = crate::realms::focused_child_realm_chain(rt, nid);
    let common = old_chain
        .iter()
        .zip(new_chain.iter())
        .take_while(|(a, b)| a == b)
        .count();
    rt.focused_node = Some(nid);
    rt.focus_changed = true;
    rt.dom_mutated = true;
    rt.view.invalidate_interaction_styles();
    if let Some(p) = prev {
        rt.doc.mark_tree_mutated(p);
    }
    rt.doc.mark_tree_mutated(nid);
    rt.doc.mark_dirty();
    if let Some(p) = prev {
        let p_realm = crate::realms::active_realm_for_node(rt, p).unwrap_or(rt.realms.current);
        rt.with_realm(p_realm, |rt| {
            let _ = dispatch_dom_event(
                rt,
                Some(p),
                DomEventInit {
                    event_type: String::from("blur"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                rt,
                Some(p),
                DomEventInit {
                    event_type: String::from("focusout"),
                    bubbles: true,
                    ..Default::default()
                },
            );
        });
    }
    for &r in old_chain[common..].iter().rev() {
        if rt.focused_node != Some(nid) {
            break;
        }
        crate::realms::dispatch_window_focus_blur(rt, r, "blur");
    }
    for &r in &new_chain[common..] {
        if rt.focused_node != Some(nid) {
            break;
        }
        crate::realms::dispatch_window_focus_blur(rt, r, "focus");
    }
    if rt.focused_node == Some(nid) {
        let n_realm = crate::realms::active_realm_for_node(rt, nid).unwrap_or(rt.realms.current);
        rt.with_realm(n_realm, |rt| {
            let _ = dispatch_dom_event(
                rt,
                Some(nid),
                DomEventInit {
                    event_type: String::from("focus"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            if rt.focused_node == Some(nid) {
                let _ = dispatch_dom_event(
                    rt,
                    Some(nid),
                    DomEventInit {
                        event_type: String::from("focusin"),
                        bubbles: true,
                        ..Default::default()
                    },
                );
            }
        });
    }
    if rt.focused_node == Some(nid) && crate::content_editable::is_editing_host(rt, nid) {
        crate::content_editable::ensure_caret_in_host(rt, nid);
    }
}

pub(crate) fn blur_dom_node(rt: &mut JsRuntime, nid: NodeId) {
    let owner_doc = rt.doc.nodes[nid.0].owner_doc;
    let matching_focused = rt.focused_node.filter(|&cur| {
        cur == nid || crate::realms::focused_node_for_root(rt, owner_doc) == Some(nid)
    });
    if let Some(cur) = matching_focused {
        crate::content_editable::reset_composition(rt);
        let old_chain = crate::realms::focused_child_realm_chain(rt, cur);
        rt.focused_node = None;
        rt.focus_changed = true;
        rt.dom_mutated = true;
        rt.view.invalidate_interaction_styles();
        rt.doc.mark_tree_mutated(cur);
        rt.doc.mark_dirty();
        let cur_realm = crate::realms::active_realm_for_node(rt, cur).unwrap_or(rt.realms.current);
        rt.with_realm(cur_realm, |rt| {
            let _ = dispatch_dom_event(
                rt,
                Some(cur),
                DomEventInit {
                    event_type: String::from("blur"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                rt,
                Some(cur),
                DomEventInit {
                    event_type: String::from("focusout"),
                    bubbles: true,
                    ..Default::default()
                },
            );
        });
        if rt.focused_node.is_none() {
            for &r in old_chain.iter().rev() {
                if rt.focused_node.is_some() {
                    break;
                }
                crate::realms::dispatch_window_focus_blur(rt, r, "blur");
            }
        }
    }
}

// ============================================================================
// 1. Console, Performance, Timers & `requestAnimationFrame`
// ============================================================================

fn install_console_and_timers(rt: &mut JsRuntime) {
    let console = rt.alloc_plain_obj();
    rt.set_native_method(console, "log", |rt, _, args| {
        push_console(rt, LogLevel::Log, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "info", |rt, _, args| {
        push_console(rt, LogLevel::Info, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "warn", |rt, _, args| {
        push_console(rt, LogLevel::Warn, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "error", |rt, _, args| {
        push_console(rt, LogLevel::Error, args);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "clear", |rt, _, _| {
        rt.console.clear();
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "assert", |rt, _, args| {
        let ok = args.first().map(JsVal::to_bool).unwrap_or(false);
        if !ok {
            let tail = args.get(1..).unwrap_or(&[]);
            let text = if tail.is_empty() {
                String::from("Assertion failed")
            } else {
                let parts: Vec<String> = tail.iter().map(|v| rt.format_console_val(v, 0)).collect();
                format!("Assertion failed: {}", parts.join(" "))
            };
            rt.push_console_entry(ConsoleEntry {
                level: LogLevel::Error,
                text,
            });
        }
        Ok(JsVal::Undefined)
    });
    for name in ["debug", "trace", "dir", "dirxml", "table"] {
        rt.set_native_method(console, name, |rt, _, args| {
            push_console(rt, LogLevel::Log, args);
            Ok(JsVal::Undefined)
        });
    }
    for name in ["group", "groupCollapsed"] {
        rt.set_native_method(console, name, |rt, _, args| {
            if !args.is_empty() {
                push_console(rt, LogLevel::Info, args);
            }
            Ok(JsVal::Undefined)
        });
    }
    for name in ["groupEnd", "timeStamp", "profile", "profileEnd"] {
        rt.set_native_method(console, name, |_, _, _| Ok(JsVal::Undefined));
    }
    rt.set_native_method(console, "count", |rt, _, args| {
        let label = match args.first() {
            None | Some(JsVal::Undefined) => String::from("default"),
            Some(v) => rt.val_to_string(v),
        };
        let count = if let Some(n) = rt.console_counts.get_mut(&label) {
            *n += 1;
            *n
        } else if rt.console_counts.len() < crate::vm::MAX_CONSOLE_ENTRIES {
            rt.console_counts.insert(label.clone(), 1);
            1
        } else {
            1
        };
        rt.push_console_entry(ConsoleEntry {
            level: LogLevel::Log,
            text: format!("{label}: {count}"),
        });
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "countReset", |rt, _, args| {
        let label = match args.first() {
            None | Some(JsVal::Undefined) => String::from("default"),
            Some(v) => rt.val_to_string(v),
        };
        rt.console_counts.remove(&label);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "time", |rt, _, args| {
        let label = match args.first() {
            None | Some(JsVal::Undefined) => String::from("default"),
            Some(v) => rt.val_to_string(v),
        };
        let now = rt.now_ms();
        if rt.console_timers.contains_key(&label)
            || rt.console_timers.len() < crate::vm::MAX_CONSOLE_ENTRIES
        {
            rt.console_timers.entry(label).or_insert(now);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "timeLog", |rt, _, args| {
        let label = match args.first() {
            None | Some(JsVal::Undefined) => String::from("default"),
            Some(v) => rt.val_to_string(v),
        };
        if let Some(&start) = rt.console_timers.get(&label) {
            let elapsed = (rt.now_ms() - start).max(0.0);
            let tail = args.get(1..).unwrap_or(&[]);
            let text = if tail.is_empty() {
                format!("{label}: {elapsed:.2}ms")
            } else {
                let parts: Vec<String> = tail.iter().map(|v| rt.format_console_val(v, 0)).collect();
                format!("{label}: {elapsed:.2}ms {}", parts.join(" "))
            };
            rt.push_console_entry(ConsoleEntry {
                level: LogLevel::Log,
                text,
            });
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(console, "timeEnd", |rt, _, args| {
        let label = match args.first() {
            None | Some(JsVal::Undefined) => String::from("default"),
            Some(v) => rt.val_to_string(v),
        };
        if let Some(start) = rt.console_timers.remove(&label) {
            let elapsed = (rt.now_ms() - start).max(0.0);
            rt.push_console_entry(ConsoleEntry {
                level: LogLevel::Log,
                text: format!("{label}: {elapsed:.2}ms"),
            });
        }
        Ok(JsVal::Undefined)
    });
    rt.set_global("console", JsVal::Object(console));

    crate::performance::install(rt);
    if rt.workers.dedicated() {
        rt.install_timers();
        return;
    }

    // `window.screen` (CSSOM View)
    let (sw, sh, saw, sah) = rt.screen_size;
    let scr = rt.alloc_plain_obj();
    rt.set_prop_raw(scr, "width", JsVal::Number(sw as f64));
    rt.set_prop_raw(scr, "height", JsVal::Number(sh as f64));
    rt.set_prop_raw(scr, "availWidth", JsVal::Number(saw as f64));
    rt.set_prop_raw(scr, "availHeight", JsVal::Number(sah as f64));
    rt.set_prop_raw(scr, "availLeft", JsVal::Number(0.0));
    rt.set_prop_raw(scr, "availTop", JsVal::Number(0.0));
    rt.set_prop_raw(scr, "colorDepth", JsVal::Number(24.0));
    rt.set_prop_raw(scr, "pixelDepth", JsVal::Number(24.0));
    // `Screen.prototype` / `screen.orientation` (a `ScreenOrientation :
    // EventTarget`) are wired in `interfaces::install` once `EventTarget`
    // exists; see `media_query::install_screen`.
    rt.set_global("screen", JsVal::Object(scr));

    // `window.CSS` (`CSS.supports`, `CSS.escape`)
    let css_ns = rt.alloc_plain_obj();
    rt.set_native_method(css_ns, "supports", |rt, _, args| {
        let supported = if args.len() >= 2 {
            let prop = rt.val_to_string(&args[0]);
            let val = rt.val_to_string(&args[1]);
            css_supports_prop_val(&prop, &val)
        } else if let Some(first) = args.first() {
            let cond = rt.val_to_string(first);
            ferrum_css::eval_supports_single_arg(&cond)
        } else {
            false
        };
        Ok(JsVal::Bool(supported))
    });
    rt.set_native_method(css_ns, "escape", |rt, _, args| {
        let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let mut out = String::with_capacity(s.len());
        for (i, ch) in s.chars().enumerate() {
            if i == 0 && ch.is_ascii_digit() {
                out.push_str(&format!("\\3{} ", ch));
            } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || !ch.is_ascii() {
                out.push(ch);
            } else {
                out.push('\\');
                out.push(ch);
            }
        }
        Ok(JsVal::str(out))
    });
    rt.set_global("CSS", JsVal::Object(css_ns));

    // HTML5 `Image(width, height)` constructor
    let img_ctor = rt.alloc_native_fn("Image", |rt, _, args| {
        let nid = rt.doc.create_element("img", Namespace::Html, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = rt.current_doc_root();
        if let Some(w) = args.first()
            && !w.is_nullish()
        {
            let ws = rt.val_to_string(w);
            rt.doc.set_attribute(nid, "width", &ws);
        }
        if let Some(h) = args.get(1)
            && !h.is_nullish()
        {
            let hs = rt.val_to_string(h);
            rt.doc.set_attribute(nid, "height", &hs);
        }
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_global("Image", JsVal::Object(img_ctor));

    // HTML5 `Audio(src)` & `Option(text, value)` constructors
    let audio_ctor = rt.alloc_native_fn("Audio", |rt, _, args| {
        let nid = rt.doc.create_element("audio", Namespace::Html, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = rt.current_doc_root();
        if let Some(src) = args.first()
            && !src.is_nullish()
        {
            let s = rt.val_to_string(src);
            rt.doc.set_attribute(nid, "src", &s);
        }
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_global("Audio", JsVal::Object(audio_ctor));

    let opt_ctor = rt.alloc_native_fn("Option", |rt, _, args| {
        let doc_root = rt.current_doc_root();
        let nid = rt.doc.create_element("option", Namespace::Html, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = doc_root;
        if let Some(text) = args.first()
            && !text.is_nullish()
        {
            let t = rt.val_to_string(text);
            let tid = rt.doc.create_text(&t);
            rt.doc.nodes[tid.0].owner_doc = doc_root;
            rt.doc.append_child(nid, tid);
        }
        if let Some(val) = args.get(1)
            && !val.is_nullish()
        {
            let v = rt.val_to_string(val);
            rt.doc.set_attribute(nid, "value", &v);
        }
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_global("Option", JsVal::Object(opt_ctor));

    rt.install_timers();
}

fn push_console(rt: &mut JsRuntime, level: LogLevel, args: &[JsVal]) {
    let parts: Vec<String> = args.iter().map(|v| rt.format_console_val(v, 0)).collect();
    rt.push_console_entry(ConsoleEntry {
        level,
        text: parts.join(" "),
    });
}

/// CSS properties exposed as WebIDL attributes on CSSStyleDeclaration.
/// Chromium returns an empty string for recognised names even when unset.
const CSS_PROPERTIES: &[&str] = &[
    "accent-color", "additive-symbols", "align-content", "align-items",
    "align-self", "alignment-baseline", "all", "anchor-name",
    "anchor-scope", "animation", "animation-composition", "animation-delay",
    "animation-direction", "animation-duration", "animation-fill-mode", "animation-iteration-count",
    "animation-name", "animation-play-state", "animation-range", "animation-range-end",
    "animation-range-start", "animation-timeline", "animation-timing-function", "animation-trigger",
    "app-region", "appearance", "ascent-override", "aspect-ratio",
    "backdrop-filter", "backface-visibility", "background", "background-attachment",
    "background-blend-mode", "background-clip", "background-color", "background-image",
    "background-origin", "background-position", "background-position-x", "background-position-y",
    "background-repeat", "background-size", "base-palette", "baseline-shift",
    "baseline-source", "block-size", "border", "border-block",
    "border-block-color", "border-block-end", "border-block-end-color", "border-block-end-style",
    "border-block-end-width", "border-block-start", "border-block-start-color", "border-block-start-style",
    "border-block-start-width", "border-block-style", "border-block-width", "border-bottom",
    "border-bottom-color", "border-bottom-left-radius", "border-bottom-right-radius", "border-bottom-style",
    "border-bottom-width", "border-collapse", "border-color", "border-end-end-radius",
    "border-end-start-radius", "border-image", "border-image-outset", "border-image-repeat",
    "border-image-slice", "border-image-source", "border-image-width", "border-inline",
    "border-inline-color", "border-inline-end", "border-inline-end-color", "border-inline-end-style",
    "border-inline-end-width", "border-inline-start", "border-inline-start-color", "border-inline-start-style",
    "border-inline-start-width", "border-inline-style", "border-inline-width", "border-left",
    "border-left-color", "border-left-style", "border-left-width", "border-radius",
    "border-right", "border-right-color", "border-right-style", "border-right-width",
    "border-shape", "border-spacing", "border-start-end-radius", "border-start-start-radius",
    "border-style", "border-top", "border-top-color", "border-top-left-radius",
    "border-top-right-radius", "border-top-style", "border-top-width", "border-width",
    "bottom", "box-decoration-break", "box-shadow", "box-sizing",
    "break-after", "break-before", "break-inside", "buffered-rendering",
    "caption-side", "caret-animation", "caret-color", "caret-shape",
    "clear", "clip", "clip-path", "clip-rule",
    "color", "color-interpolation", "color-interpolation-filters", "color-rendering",
    "color-scheme", "column-count", "column-fill", "column-gap",
    "column-height", "column-rule", "column-rule-break", "column-rule-color",
    "column-rule-inset", "column-rule-inset-cap", "column-rule-inset-cap-end", "column-rule-inset-cap-start",
    "column-rule-inset-end", "column-rule-inset-junction", "column-rule-inset-junction-end", "column-rule-inset-junction-start",
    "column-rule-inset-start", "column-rule-style", "column-rule-visibility-items", "column-rule-width",
    "column-span", "column-width", "column-wrap", "columns",
    "contain", "contain-intrinsic-block-size", "contain-intrinsic-height", "contain-intrinsic-inline-size",
    "contain-intrinsic-size", "contain-intrinsic-width", "container", "container-name",
    "container-type", "content", "content-visibility", "corner-block-end-shape",
    "corner-block-start-shape", "corner-bottom-left-shape", "corner-bottom-right-shape", "corner-bottom-shape",
    "corner-end-end-shape", "corner-end-start-shape", "corner-inline-end-shape", "corner-inline-start-shape",
    "corner-left-shape", "corner-right-shape", "corner-shape", "corner-start-end-shape",
    "corner-start-start-shape", "corner-top-left-shape", "corner-top-right-shape", "corner-top-shape",
    "counter-increment", "counter-reset", "counter-set", "cursor",
    "cx", "cy", "d", "descent-override",
    "direction", "display", "dominant-baseline", "dynamic-range-limit",
    "empty-cells", "fallback", "field-sizing", "fill",
    "fill-opacity", "fill-rule", "filter", "flex",
    "flex-basis", "flex-direction", "flex-flow", "flex-grow",
    "flex-line-count", "flex-shrink", "flex-wrap", "float",
    "flood-color", "flood-opacity", "font", "font-display",
    "font-family", "font-feature-settings", "font-kerning", "font-language-override",
    "font-optical-sizing", "font-palette", "font-size", "font-size-adjust",
    "font-stretch", "font-style", "font-synthesis", "font-synthesis-small-caps",
    "font-synthesis-style", "font-synthesis-weight", "font-variant", "font-variant-alternates",
    "font-variant-caps", "font-variant-east-asian", "font-variant-emoji", "font-variant-ligatures",
    "font-variant-numeric", "font-variant-position", "font-variation-settings", "font-weight",
    "forced-color-adjust", "frame-sizing", "gap", "grid",
    "grid-area", "grid-auto-columns", "grid-auto-flow", "grid-auto-rows",
    "grid-column", "grid-column-end", "grid-column-gap", "grid-column-start",
    "grid-gap", "grid-row", "grid-row-end", "grid-row-gap",
    "grid-row-start", "grid-template", "grid-template-areas", "grid-template-columns",
    "grid-template-rows", "height", "hyphenate-character", "hyphenate-limit-chars",
    "hyphens", "image-orientation", "image-rendering", "inherits",
    "initial-letter", "initial-value", "inline-size", "inset",
    "inset-block", "inset-block-end", "inset-block-start", "inset-inline",
    "inset-inline-end", "inset-inline-start", "interactivity", "interest-delay",
    "interest-delay-end", "interest-delay-start", "interpolate-size", "isolation",
    "justify-content", "justify-items", "justify-self", "left",
    "letter-spacing", "lighting-color", "line-break", "line-clamp", "line-gap-override",
    "line-height", "list-style", "list-style-image", "list-style-position",
    "list-style-type", "margin", "margin-block", "margin-block-end",
    "margin-block-start", "margin-bottom", "margin-inline", "margin-inline-end",
    "margin-inline-start", "margin-left", "margin-right", "margin-top",
    "margin-trim", "marker", "marker-end", "marker-mid",
    "marker-start", "mask", "mask-clip", "mask-composite",
    "mask-image", "mask-mode", "mask-origin", "mask-position",
    "mask-repeat", "mask-size", "mask-type", "math-depth",
    "math-shift", "math-style", "max-block-size", "max-height",
    "max-inline-size", "max-size", "max-width", "min-block-size", "min-height",
    "min-inline-size", "min-width", "mix-blend-mode", "navigation",
    "negative", "object-fit", "object-position", "object-view-box",
    "offset", "offset-anchor", "offset-distance", "offset-path",
    "offset-position", "offset-rotate", "opacity", "order",
    "orphans", "outline", "outline-color", "outline-offset",
    "outline-style", "outline-width", "overflow", "overflow-anchor",
    "overflow-block", "overflow-clip-margin", "overflow-inline", "overflow-wrap",
    "overflow-x", "overflow-y", "overlay", "override-colors",
    "overscroll-behavior", "overscroll-behavior-block", "overscroll-behavior-inline", "overscroll-behavior-x",
    "overscroll-behavior-y", "pad", "padding", "padding-block",
    "padding-block-end", "padding-block-start", "padding-bottom", "padding-inline",
    "padding-inline-end", "padding-inline-start", "padding-left", "padding-right",
    "padding-top", "page", "page-break-after", "page-break-before",
    "page-break-inside", "page-margin-safety", "page-orientation", "paint-order",
    "perspective", "perspective-origin", "place-content", "place-items",
    "place-self", "pointer-events", "position", "position-anchor",
    "position-area", "position-try", "position-try-fallbacks", "position-try-order",
    "position-visibility", "prefix", "print-color-adjust", "quotes",
    "r", "range", "reading-flow", "reading-order",
    "resize", "result", "right", "rotate",
    "row-gap", "row-rule", "row-rule-break", "row-rule-color",
    "row-rule-inset", "row-rule-inset-cap", "row-rule-inset-cap-end", "row-rule-inset-cap-start",
    "row-rule-inset-end", "row-rule-inset-junction", "row-rule-inset-junction-end", "row-rule-inset-junction-start",
    "row-rule-inset-start", "row-rule-style", "row-rule-visibility-items", "row-rule-width",
    "ruby-align", "ruby-overhang", "ruby-position", "rule",
    "rule-break", "rule-color", "rule-inset", "rule-inset-cap",
    "rule-inset-end", "rule-inset-junction", "rule-inset-start", "rule-overlap",
    "rule-style", "rule-visibility-items", "rule-width", "rx",
    "ry", "scale", "scroll-axis-lock", "scroll-behavior",
    "scroll-initial-target", "scroll-margin", "scroll-margin-block", "scroll-margin-block-end",
    "scroll-margin-block-start", "scroll-margin-bottom", "scroll-margin-inline", "scroll-margin-inline-end",
    "scroll-margin-inline-start", "scroll-margin-left", "scroll-margin-right", "scroll-margin-top",
    "scroll-marker-group", "scroll-padding", "scroll-padding-block", "scroll-padding-block-end",
    "scroll-padding-block-start", "scroll-padding-bottom", "scroll-padding-inline", "scroll-padding-inline-end",
    "scroll-padding-inline-start", "scroll-padding-left", "scroll-padding-right", "scroll-padding-top",
    "scroll-snap-align", "scroll-snap-stop", "scroll-snap-type", "scroll-target-group",
    "scroll-timeline", "scroll-timeline-axis", "scroll-timeline-name", "scrollbar-color",
    "scrollbar-gutter", "scrollbar-width", "shape-image-threshold", "shape-margin",
    "shape-outside", "shape-rendering", "size", "size-adjust",
    "speak", "speak-as", "src", "stop-color",
    "stop-opacity", "stroke", "stroke-dasharray", "stroke-dashoffset",
    "stroke-linecap", "stroke-linejoin", "stroke-miterlimit", "stroke-opacity",
    "stroke-width", "suffix", "symbols", "syntax",
    "system", "tab-size", "table-layout", "text-align",
    "text-align-last", "text-anchor", "text-autospace", "text-box",
    "text-box-edge", "text-box-trim", "text-combine-upright", "text-decoration",
    "text-decoration-color", "text-decoration-inset", "text-decoration-line", "text-decoration-skip-ink",
    "text-decoration-style", "text-decoration-thickness", "text-emphasis", "text-emphasis-color",
    "text-emphasis-position", "text-emphasis-style", "text-fit", "text-indent",
    "text-justify", "text-orientation", "text-overflow", "text-rendering",
    "text-shadow", "text-size-adjust", "text-spacing-trim", "text-transform",
    "text-underline-offset", "text-underline-position", "text-wrap", "text-wrap-mode",
    "text-wrap-style", "timeline-scope", "timeline-trigger", "timeline-trigger-activation-range",
    "timeline-trigger-activation-range-end", "timeline-trigger-activation-range-start", "timeline-trigger-active-range", "timeline-trigger-active-range-end",
    "timeline-trigger-active-range-start", "timeline-trigger-name", "timeline-trigger-source", "top",
    "touch-action", "transform", "transform-box", "transform-origin",
    "transform-style", "transition", "transition-behavior", "transition-delay",
    "transition-duration", "transition-property", "transition-timing-function", "translate",
    "trigger-scope", "types", "unicode-bidi", "unicode-range",
    "user-select", "vector-effect", "vertical-align", "view-timeline",
    "view-timeline-axis", "view-timeline-inset", "view-timeline-name", "view-transition-class",
    "view-transition-group", "view-transition-name", "view-transition-scope", "visibility",
    "webkit-align-content", "webkit-align-items", "webkit-align-self", "webkit-animation",
    "webkit-animation-delay", "webkit-animation-direction", "webkit-animation-duration", "webkit-animation-fill-mode",
    "webkit-animation-iteration-count", "webkit-animation-name", "webkit-animation-play-state", "webkit-animation-timing-function",
    "webkit-app-region", "webkit-appearance", "webkit-backface-visibility", "webkit-background-clip",
    "webkit-background-origin", "webkit-background-size", "webkit-border-after", "webkit-border-after-color",
    "webkit-border-after-style", "webkit-border-after-width", "webkit-border-before", "webkit-border-before-color",
    "webkit-border-before-style", "webkit-border-before-width", "webkit-border-bottom-left-radius", "webkit-border-bottom-right-radius",
    "webkit-border-end", "webkit-border-end-color", "webkit-border-end-style", "webkit-border-end-width",
    "webkit-border-horizontal-spacing", "webkit-border-image", "webkit-border-radius", "webkit-border-start",
    "webkit-border-start-color", "webkit-border-start-style", "webkit-border-start-width", "webkit-border-top-left-radius",
    "webkit-border-top-right-radius", "webkit-border-vertical-spacing", "webkit-box-align", "webkit-box-decoration-break",
    "webkit-box-direction", "webkit-box-flex", "webkit-box-ordinal-group", "webkit-box-orient",
    "webkit-box-pack", "webkit-box-reflect", "webkit-box-shadow", "webkit-box-sizing",
    "webkit-clip-path", "webkit-column-break-after", "webkit-column-break-before", "webkit-column-break-inside",
    "webkit-column-count", "webkit-column-gap", "webkit-column-rule", "webkit-column-rule-color",
    "webkit-column-rule-style", "webkit-column-rule-width", "webkit-column-span", "webkit-column-width",
    "webkit-columns", "webkit-filter", "webkit-flex", "webkit-flex-basis",
    "webkit-flex-direction", "webkit-flex-flow", "webkit-flex-grow", "webkit-flex-shrink",
    "webkit-flex-wrap", "webkit-font-feature-settings", "webkit-font-smoothing", "webkit-hyphenate-character",
    "webkit-justify-content", "webkit-line-break", "webkit-line-clamp", "webkit-locale",
    "webkit-logical-height", "webkit-logical-width", "webkit-margin-after", "webkit-margin-before",
    "webkit-margin-end", "webkit-margin-start", "webkit-mask", "webkit-mask-box-image",
    "webkit-mask-box-image-outset", "webkit-mask-box-image-repeat", "webkit-mask-box-image-slice", "webkit-mask-box-image-source",
    "webkit-mask-box-image-width", "webkit-mask-clip", "webkit-mask-composite", "webkit-mask-image",
    "webkit-mask-origin", "webkit-mask-position", "webkit-mask-position-x", "webkit-mask-position-y",
    "webkit-mask-repeat", "webkit-mask-size", "webkit-max-logical-height", "webkit-max-logical-width",
    "webkit-min-logical-height", "webkit-min-logical-width", "webkit-opacity", "webkit-order",
    "webkit-padding-after", "webkit-padding-before", "webkit-padding-end", "webkit-padding-start",
    "webkit-perspective", "webkit-perspective-origin", "webkit-perspective-origin-x", "webkit-perspective-origin-y",
    "webkit-print-color-adjust", "webkit-rtl-ordering", "webkit-ruby-position", "webkit-shape-image-threshold",
    "webkit-shape-margin", "webkit-shape-outside", "webkit-tap-highlight-color", "webkit-text-combine",
    "webkit-text-decorations-in-effect", "webkit-text-emphasis", "webkit-text-emphasis-color", "webkit-text-emphasis-position",
    "webkit-text-emphasis-style", "webkit-text-fill-color", "webkit-text-orientation", "webkit-text-security",
    "webkit-text-size-adjust", "webkit-text-stroke", "webkit-text-stroke-color", "webkit-text-stroke-width",
    "webkit-transform", "webkit-transform-origin", "webkit-transform-origin-x", "webkit-transform-origin-y",
    "webkit-transform-origin-z", "webkit-transform-style", "webkit-transition", "webkit-transition-delay",
    "webkit-transition-duration", "webkit-transition-property", "webkit-transition-timing-function", "webkit-user-drag",
    "webkit-user-modify", "webkit-user-select", "webkit-writing-mode", "white-space",
    "white-space-collapse", "widows", "width", "will-change",
    "window-drag", "word-break", "word-spacing", "word-wrap",
    "writing-mode", "x", "y", "z-index",
    "zoom",
];

/// Recognised CSS property names exposed as CSSStyleDeclaration attributes.
pub fn is_css_property_name(prop: &str) -> bool {
    let raw = prop.trim();
    if raw.is_empty() {
        return false;
    }
    let p = camel_to_kebab(raw).to_ascii_lowercase();
    if p.starts_with("--") {
        return true;
    }
    let p = p.strip_prefix('-').unwrap_or(&p);
    CSS_PROPERTIES.binary_search(&p).is_ok() || p == "line-clamp" || p == "moz-appearance"
}

/// Honest `CSS.supports(property, value)` check against Ferrum's CSS engine.
pub fn is_supported_css_prop(prop: &str) -> bool {
    ferrum_css::is_supported_css_property(prop)
}

fn css_supports_prop_val(prop: &str, val: &str) -> bool {
    ferrum_css::eval_supports_declaration(prop, val)
}

// ============================================================================
// 2. Window, Location, Navigator, Storage & Fetch
// ============================================================================

fn ua_brand(rt: &mut JsRuntime, brand: &str, version: &str) -> JsVal {
    let b = rt.alloc_plain_obj();
    rt.set_prop_raw(b, "brand", JsVal::str(brand));
    rt.set_prop_raw(b, "version", JsVal::str(version));
    JsVal::Object(b)
}

fn event_target_stub(rt: &mut JsRuntime, obj: ObjId) {
    rt.set_native_method(obj, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(obj, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(obj, "dispatchEvent", |_, _, _| Ok(JsVal::Bool(true)));
}

fn resolved(rt: &mut JsRuntime, value: JsVal) -> JsVal {
    JsVal::Object(rt.create_promise(PromiseState::Fulfilled(value)))
}
fn native_getter_enum(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &str,
    name: &'static str,
    f: crate::value::NativeFn,
) {
    let getter = rt.alloc_native_fn(name, f);
    rt.heap[getter.0].constructible = false;
    rt.heap[proto.0].accessor(key, getter, true, true);
}
fn ua_brands_array(rt: &mut JsRuntime) -> ObjId {
    let b1 = ua_brand(rt, "Not.A/Brand", "99");
    let b2 = ua_brand(rt, "Ferrum", ferrum_net::http::FERRUM_MAJOR_VERSION);
    rt.alloc_array(vec![b1, b2])
}

pub(crate) fn uadata_realm(rt: &JsRuntime, this: &JsVal) -> Option<u16> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.dom_interface_in_realm(realm, "@nav.userAgentData") == Some(id)).then_some(realm)
}

fn uadata_brand(rt: &JsRuntime, this: &JsVal) -> bool {
    uadata_realm(rt, this).is_some()
}

/// Navigator-owned platform singletons (`Navigator`, `PluginArray`,
/// `MimeTypeArray`, `Permissions`, ...) registered in their owning realm.
/// None of them is `[Serializable]` (HTML §2.7.3), so the structured clone
/// algorithm must reject them with `DataCloneError` even though they expose
/// no own enumerable properties.
const NAVIGATOR_PLATFORM_KEYS: &[&str] = &[
    "@nav.navigator",
    "@nav.userAgentData",
    "@nav.plugins",
    "@nav.mimeTypes",
    "@nav.permissions",
    "@nav.userActivation",
    "@nav.mediaCapabilities",
    "@nav.mediaSession",
    "@nav.connection",
    "@nav.locks",
    "@nav.keyboard",
    "@nav.credentials",
    "@nav.clipboard",
    "@nav.wakeLock",
];

pub(crate) fn is_navigator_platform_object(rt: &JsRuntime, id: ObjId) -> bool {
    if rt.gamepads.owns(id) {
        return true;
    }
    let Some(obj) = rt.heap.get(id.0) else {
        return false;
    };
    if !matches!(obj.kind, ObjectKind::Ordinary) {
        return false;
    }
    let realm = obj.realm;
    if NAVIGATOR_PLATFORM_KEYS
        .iter()
        .any(|key| rt.dom_interface_in_realm(realm, key) == Some(id))
    {
        return true;
    }
    rt.realms
        .indexed_buckets_for(realm, rt.indexed.bucket_handles())
        .is_some_and(|handles| handles[1] == Some(id) || handles[2] == Some(id))
}

fn uadata_high_entropy(rt: &mut JsRuntime, this: &JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if !uadata_brand(rt, this) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    let Some(hints_arg) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': 1 argument required, but only 0 present.",
        ));
    };
    if !matches!(hints_arg, JsVal::Object(_)) {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': parameter 1 is not an iterable object.",
        ));
    }
    let hints = rt.collect_iterated_with(hints_arg, |rt, item| {
        rt.checked_text(&item).map(|s| s.to_string())
    })?;
    let brands = ua_brands_array(rt);
    let o = rt.alloc_plain_obj();
    // Low-entropy values are always included per UA-CH §4.1.
    rt.set_prop_raw(o, "brands", JsVal::Object(brands));
    rt.set_prop_raw(o, "mobile", JsVal::Bool(false));
    rt.set_prop_raw(o, "platform", JsVal::str("Windows"));
    for hint in hints {
        match hint.as_str() {
            "architecture" if !rt.heap[o.0].props.contains_key("architecture") => {
                rt.set_prop_raw(o, "architecture", JsVal::str("x86"));
            }
            "bitness" if !rt.heap[o.0].props.contains_key("bitness") => {
                rt.set_prop_raw(o, "bitness", JsVal::str("64"));
            }
            "formFactors" if !rt.heap[o.0].props.contains_key("formFactors") => {
                let forms = rt.alloc_array(vec![JsVal::str("Desktop")]);
                rt.set_prop_raw(o, "formFactors", JsVal::Object(forms));
            }
            "fullVersionList" if !rt.heap[o.0].props.contains_key("fullVersionList") => {
                let f1 = ua_brand(rt, "Not.A/Brand", "99.0.0.0");
                let f2 = ua_brand(rt, "Ferrum", ferrum_net::http::FERRUM_VERSION);
                let full = rt.alloc_array(vec![f1, f2]);
                rt.set_prop_raw(o, "fullVersionList", JsVal::Object(full));
            }
            "model" if !rt.heap[o.0].props.contains_key("model") => {
                rt.set_prop_raw(o, "model", JsVal::str(""));
            }
            "platformVersion" if !rt.heap[o.0].props.contains_key("platformVersion") => {
                rt.set_prop_raw(o, "platformVersion", JsVal::str("19.0.0"));
            }
            "uaFullVersion" if !rt.heap[o.0].props.contains_key("uaFullVersion") => {
                rt.set_prop_raw(
                    o,
                    "uaFullVersion",
                    JsVal::str(ferrum_net::http::FERRUM_VERSION),
                );
            }
            "wow64" if !rt.heap[o.0].props.contains_key("wow64") => {
                rt.set_prop_raw(o, "wow64", JsVal::Bool(false));
            }
            _ => {}
        }
    }
    Ok(JsVal::Object(o))
}

pub(crate) fn navigator_realm(rt: &JsRuntime, this: &JsVal) -> Option<u16> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.dom_interface_in_realm(realm, "@nav.navigator") == Some(id)).then_some(realm)
}

fn navigator_brand(rt: &JsRuntime, this: &JsVal) -> bool {
    navigator_realm(rt, this).is_some()
}

fn plugin_array_realm(rt: &JsRuntime, this: &JsVal) -> Option<u16> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.dom_interface_in_realm(realm, "@nav.plugins") == Some(id)).then_some(realm)
}

fn mime_type_array_realm(rt: &JsRuntime, this: &JsVal) -> Option<u16> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.dom_interface_in_realm(realm, "@nav.mimeTypes") == Some(id)).then_some(realm)
}

macro_rules! navigator_slot_getter {
    ($rt:expr, $proto:expr, $prop:literal, $getter_name:literal, $slot_key:literal) => {
        native_getter_enum($rt, $proto, $prop, $getter_name, |rt, this, _| {
            let Some(recv_realm) = navigator_realm(rt, &this) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            match rt.dom_interface_in_realm(recv_realm, $slot_key) {
                Some(id) => Ok(JsVal::Object(id)),
                None => Err(rt.throw_str("TypeError: Illegal invocation")),
            }
        });
    };
}

fn navigator_languages_array(rt: &mut JsRuntime) -> ObjId {
    let default_pair = ["en-US", "en"];
    let effective_len = if rt.languages.is_empty() {
        default_pair.len()
    } else {
        rt.languages.len()
    };
    if let Some(id) = rt.navigator_languages_obj
        && let ObjectKind::Array(items) = &rt.heap[id.0].kind
        && items.len() == effective_len
        && (if rt.languages.is_empty() {
            items
                .iter()
                .zip(default_pair)
                .all(|(val, lang)| matches!(val, JsVal::Str(s) if &*s == lang))
        } else {
            items
                .iter()
                .zip(&rt.languages)
                .all(|(val, lang)| matches!(val, JsVal::Str(s) if &*s == lang.as_str()))
        })
    {
        return id;
    }
    let items: Vec<JsVal> = if rt.languages.is_empty() {
        default_pair.into_iter().map(JsVal::str).collect()
    } else {
        rt.languages.iter().map(JsVal::str).collect()
    };
    let arr = rt.alloc_array(items);
    let obj = &mut rt.heap[arr.0];
    obj.extensible = false;
    obj.sealed_elements = true;
    obj.frozen_elements = true;
    obj.length_readonly = true;
    rt.navigator_languages_obj = Some(arr);
    arr
}

fn install_navigator(rt: &mut JsRuntime) {
    let class = if rt.workers.dedicated() { "WorkerNavigator" } else { "Navigator" };
    let (_, proto) = crate::channels::interface(rt, class,
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")), false);
    let (_, permissions_proto) = crate::channels::interface(rt, "Permissions",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")), false);
    let permissions = rt.alloc_obj(Some(permissions_proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert("@nav.permissions", permissions);
    rt.set_native_method(permissions_proto, "query", |rt, _this, args| {
        // Unsupported device APIs cannot request permission. WebIDL conversion
        // errors also reject the promise, including a throwing name getter.
        let descriptor = args.first().unwrap_or(&JsVal::Undefined);
        let name = rt.get_prop(descriptor, "name").and_then(|name| {
            if matches!(name, JsVal::Undefined) {
                return Err(rt.throw_str("TypeError: Missing permission name"));
            }
            rt.checked_text(&name)
        });
        let error = match name {
            Err(err) => Some(err),
            Ok(name) if matches!(&*name,
                "geolocation" | "gamepad" | "bluetooth" | "usb" | "serial" |
                "xr" | "xr-spatial-tracking" | "gpu" | "webgpu"
            ) => Some(rt.throw_str("TypeError: Unsupported device permission")),
            _ => None,
        };
        if let Some(err) = error {
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        }
        let o = rt.alloc_plain_obj();
        rt.set_prop_raw(o, "state", JsVal::str("prompt"));
        rt.set_prop_raw(o, "onchange", JsVal::Null);
        event_target_stub(rt, o);
        Ok(resolved(rt, JsVal::Object(o)))
    });
    let nav = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert("@nav.navigator", nav);
    native_getter_enum(rt, proto, "userAgent", "get userAgent", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str(&rt.http_client.user_agent.clone()))
    });
    native_getter_enum(rt, proto, "language", "get language", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str(rt.default_locale()))
    });
    native_getter_enum(rt, proto, "languages", "get languages", |rt, this, _| {
        let Some(recv_realm) = navigator_realm(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let arr = rt.with_realm(recv_realm, navigator_languages_array);
        Ok(JsVal::Object(arr))
    });
    native_getter_enum(rt, proto, "platform", "get platform", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str("Win32"))
    });
    native_getter_enum(rt, proto, "vendor", "get vendor", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str(""))
    });
    native_getter_enum(rt, proto, "vendorSub", "get vendorSub", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str(""))
    });
    native_getter_enum(rt, proto, "appName", "get appName", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str("Netscape"))
    });
    native_getter_enum(rt, proto, "appVersion", "get appVersion", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        let ver = rt
            .http_client
            .user_agent
            .strip_prefix("Mozilla/")
            .unwrap_or(&rt.http_client.user_agent)
            .to_owned();
        Ok(JsVal::str(&ver))
    });
    native_getter_enum(rt, proto, "product", "get product", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str("Gecko"))
    });
    native_getter_enum(
        rt,
        proto,
        "maxTouchPoints",
        "get maxTouchPoints",
        |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Number(0.0))
        },
    );
    // Device Memory: `[SecureContext]` on both Navigator and WorkerNavigator.
    let secure = crate::webcrypto::is_secure_context(rt);
    let window = !rt.workers.dedicated();
    if secure {
        native_getter_enum(
            rt,
            proto,
            "deviceMemory",
            "get deviceMemory",
            |rt, this, _| {
                if !navigator_brand(rt, &this) {
                    return Err(rt.throw_str("TypeError: Illegal invocation"));
                }
                Ok(JsVal::Number(32.0))
            },
        );
    }
    native_getter_enum(
        rt,
        proto,
        "hardwareConcurrency",
        "get hardwareConcurrency",
        |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            let cores = std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(16) as f64;
            Ok(JsVal::Number(cores))
        },
    );
    native_getter_enum(
        rt,
        proto,
        "cookieEnabled",
        "get cookieEnabled",
        |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Bool(true))
        },
    );
    native_getter_enum(rt, proto, "onLine", "get onLine", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Bool(true))
    });
    native_getter_enum(
        rt,
        proto,
        "appCodeName",
        "get appCodeName",
        |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::str("Mozilla"))
        },
    );
    native_getter_enum(rt, proto, "productSub", "get productSub", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::str("20030107"))
    });
    native_getter_enum(rt, proto, "webdriver", "get webdriver", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Bool(false))
    });
    native_getter_enum(rt, proto, "doNotTrack", "get doNotTrack", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Null)
    });
    native_getter_enum(
        rt,
        proto,
        "pdfViewerEnabled",
        "get pdfViewerEnabled",
        |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Bool(false))
        },
    );
    native_getter_enum(
        rt,
        proto,
        "globalPrivacyControl",
        "get globalPrivacyControl",
        |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Bool(false))
        },
    );
    if crate::webcrypto::is_secure_context(rt) {
        let (_, uad_proto) = crate::channels::interface(
            rt,
            "NavigatorUAData",
            |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
            false,
        );
        let uad = rt.alloc_obj(Some(uad_proto), ObjectKind::Ordinary);
        rt.dom_interfaces.insert("@nav.userAgentData", uad);
        let brands = ua_brands_array(rt);
        {
            let obj = &mut rt.heap[brands.0];
            obj.extensible = false;
            obj.sealed_elements = true;
            obj.frozen_elements = true;
            obj.length_readonly = true;
        }
        rt.dom_interfaces.insert("@nav.uaBrands", brands);
        native_getter_enum(rt, uad_proto, "brands", "get brands", |rt, this, _| {
            let Some(recv_realm) = uadata_realm(rt, &this) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            match rt.dom_interface_in_realm(recv_realm, "@nav.uaBrands") {
                Some(id) => Ok(JsVal::Object(id)),
                None => Err(rt.throw_str("TypeError: Illegal invocation")),
            }
        });
        native_getter_enum(rt, uad_proto, "mobile", "get mobile", |rt, this, _| {
            if !uadata_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Bool(false))
        });
        native_getter_enum(rt, uad_proto, "platform", "get platform", |rt, this, _| {
            if !uadata_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::str("Windows"))
        });
        rt.set_native_method(uad_proto, "getHighEntropyValues", |rt, this, args| {
            match uadata_high_entropy(rt, &this, args) {
                Ok(val) => Ok(resolved(rt, val)),
                Err(err) => Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err)))),
            }
        });
        rt.set_native_method(uad_proto, "toJSON", |rt, this, _| {
            if !uadata_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            let o = rt.alloc_plain_obj();
            let brands = ua_brands_array(rt);
            rt.set_prop_raw(o, "brands", JsVal::Object(brands));
            rt.set_prop_raw(o, "mobile", JsVal::Bool(false));
            rt.set_prop_raw(o, "platform", JsVal::str("Windows"));
            Ok(JsVal::Object(o))
        });
        idl::finish(rt, "NavigatorUAData", None, 0, "getHighEntropyValues", "");
        navigator_slot_getter!(rt, proto, "userAgentData", "get userAgentData", "@nav.userAgentData");
    }
    if !rt.workers.dedicated() {
        for empty_iface in ["Plugin", "MimeType"] {
            crate::channels::interface(
                rt,
                empty_iface,
                |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
                false,
            );
            idl::finish(rt, empty_iface, None, 0, "", "");
        }
        let (_, mime_proto) = crate::channels::interface(
            rt,
            "MimeTypeArray",
            |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
            false,
        );
        native_getter_enum(rt, mime_proto, "length", "get length", |rt, this, _| {
            if mime_type_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Number(0.0))
        });
        rt.set_native_method(mime_proto, "item", |rt, this, args| {
            if mime_type_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'item' on 'MimeTypeArray': 1 argument required, but only 0 present.",
                ));
            };
            let _ = rt.number_checked(arg0)?;
            Ok(JsVal::Null)
        });
        rt.set_native_method(mime_proto, "namedItem", |rt, this, args| {
            if mime_type_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'namedItem' on 'MimeTypeArray': 1 argument required, but only 0 present.",
                ));
            };
            let _ = rt.checked_text(arg0)?;
            Ok(JsVal::Null)
        });
        rt.set_hidden(mime_proto, "@@iterator", JsVal::Object(rt.array_values));
        idl::finish(rt, "MimeTypeArray", None, 0, "item namedItem", "");
        let mime_arr = rt.alloc_obj(Some(mime_proto), ObjectKind::Ordinary);
        rt.dom_interfaces.insert("@nav.mimeTypes", mime_arr);
        navigator_slot_getter!(rt, proto, "mimeTypes", "get mimeTypes", "@nav.mimeTypes");

        let (_, plug_proto) = crate::channels::interface(
            rt,
            "PluginArray",
            |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
            false,
        );
        native_getter_enum(rt, plug_proto, "length", "get length", |rt, this, _| {
            if plugin_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Number(0.0))
        });
        rt.set_native_method(plug_proto, "item", |rt, this, args| {
            if plugin_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'item' on 'PluginArray': 1 argument required, but only 0 present.",
                ));
            };
            let _ = rt.number_checked(arg0)?;
            Ok(JsVal::Null)
        });
        rt.set_native_method(plug_proto, "namedItem", |rt, this, args| {
            if plugin_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'namedItem' on 'PluginArray': 1 argument required, but only 0 present.",
                ));
            };
            let _ = rt.checked_text(arg0)?;
            Ok(JsVal::Null)
        });
        rt.set_native_method(plug_proto, "refresh", |rt, this, _| {
            if plugin_array_realm(rt, &this).is_none() {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Undefined)
        });
        rt.set_hidden(plug_proto, "@@iterator", JsVal::Object(rt.array_values));
        idl::finish(rt, "PluginArray", None, 0, "item namedItem", "");
        let plug_arr = rt.alloc_obj(Some(plug_proto), ObjectKind::Ordinary);
        rt.dom_interfaces.insert("@nav.plugins", plug_arr);
        navigator_slot_getter!(rt, proto, "plugins", "get plugins", "@nav.plugins");
    }
    let conn = rt.alloc_plain_obj();
    rt.set_prop_raw(conn, "effectiveType", JsVal::str("4g"));
    rt.set_prop_raw(conn, "rtt", JsVal::Number(100.0));
    rt.set_prop_raw(conn, "downlink", JsVal::Number(10.0));
    rt.set_prop_raw(conn, "saveData", JsVal::Bool(false));
    rt.set_prop_raw(conn, "type", JsVal::str("wifi"));
    event_target_stub(rt, conn);
    rt.dom_interfaces.insert("@nav.connection", conn);
    navigator_slot_getter!(rt, proto, "connection", "get connection", "@nav.connection");
    media_session::install_media_capabilities(rt, proto);
    if !rt.workers.dedicated() {
        media_session::install_media_session(rt, proto);
    }
    navigator_slot_getter!(rt, proto, "permissions", "get permissions", "@nav.permissions");
    // Web Locks is `[SecureContext]` (Window + Worker).
    if secure {
        install_navigator_secure_members(rt, proto);
    }
    // `[Exposed=Window]` only.
    if window {
        install_navigator_window_members(rt, proto, secure);
        rt.set_native_method(proto, "sendBeacon", |rt, this, args| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            crate::requests::beacon(rt, this, args)
        });
        rt.set_native_method(proto, "javaEnabled", |rt, this, _| {
            if !navigator_brand(rt, &this) {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            }
            Ok(JsVal::Bool(false))
        });
        crate::fullscreen::activation(rt, proto);
        idl::finish(rt, class, None, 0, "sendBeacon vibrate", "");
    } else {
        idl::finish(rt, class, None, 0, "", "");
    }
    rt.set_global("navigator", JsVal::Object(nav));
    if window {
        rt.set_global("clientInformation", JsVal::Object(nav));
    }
}

/// `[SecureContext]` members shared by `Navigator` and `WorkerNavigator`.
fn install_navigator_secure_members(rt: &mut JsRuntime, proto: ObjId) {
    let locks = rt.alloc_plain_obj();
    rt.set_native_method(locks, "request", |rt, _, args| {
        let name = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let mode = args
            .get(1)
            .and_then(|v| rt.get_prop(v, "mode").ok())
            .map(|v| rt.val_to_string(&v))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("exclusive"));
        let lock = rt.alloc_plain_obj();
        rt.set_prop_raw(lock, "name", JsVal::str(&name));
        rt.set_prop_raw(lock, "mode", JsVal::str(&mode));
        Ok(resolved(rt, JsVal::Object(lock)))
    });
    rt.set_native_method(locks, "query", |rt, _, _| {
        let held = rt.alloc_array(vec![]);
        let pending = rt.alloc_array(vec![]);
        let o = rt.alloc_plain_obj();
        rt.set_prop_raw(o, "held", JsVal::Object(held));
        rt.set_prop_raw(o, "pending", JsVal::Object(pending));
        Ok(resolved(rt, JsVal::Object(o)))
    });
    rt.dom_interfaces.insert("@nav.locks", locks);
    navigator_slot_getter!(rt, proto, "locks", "get locks", "@nav.locks");
}

/// `[Exposed=Window]` members; those also marked `[SecureContext]` are only
/// installed in secure contexts.
fn install_navigator_window_members(rt: &mut JsRuntime, proto: ObjId, secure: bool) {
    rt.set_native_method(proto, "vibrate", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Bool(false))
    });
    if !secure {
        return;
    }
    let keyboard = rt.alloc_plain_obj();
    rt.set_native_method(keyboard, "getLayoutMap", |rt, _, _| { let obj = rt.alloc_plain_obj(); Ok(resolved(rt, JsVal::Object(obj))) });
    rt.set_native_method(keyboard, "lock", |rt, _, _| Ok(resolved(rt, JsVal::Undefined)));
    rt.set_native_method(keyboard, "unlock", |_, _, _| Ok(JsVal::Undefined));
    rt.dom_interfaces.insert("@nav.keyboard", keyboard);
    navigator_slot_getter!(rt, proto, "keyboard", "get keyboard", "@nav.keyboard");
    let creds = rt.alloc_plain_obj();
    rt.set_native_method(creds, "get", |rt, _, _| Ok(resolved(rt, JsVal::Null)));
    rt.set_native_method(creds, "store", |rt, _, _| Ok(resolved(rt, JsVal::Undefined)));
    rt.set_native_method(creds, "create", |rt, _, _| Ok(resolved(rt, JsVal::Null)));
    rt.set_native_method(creds, "preventSilentAccess", |rt, _, _| Ok(resolved(rt, JsVal::Undefined)));
    rt.dom_interfaces.insert("@nav.credentials", creds);
    navigator_slot_getter!(rt, proto, "credentials", "get credentials", "@nav.credentials");
    clipboard::install(rt);
    navigator_slot_getter!(rt, proto, "clipboard", "get clipboard", "@nav.clipboard");
    let wake = rt.alloc_plain_obj();
    rt.set_native_method(wake, "request", |rt, _, _| {
        let lock = rt.alloc_plain_obj();
        let f = rt.alloc_native_fn("release", |rt, _, _| Ok(resolved(rt, JsVal::Undefined)));
        rt.set_prop_raw(lock, "release", JsVal::Object(f));
        Ok(resolved(rt, JsVal::Object(lock)))
    });
    rt.dom_interfaces.insert("@nav.wakeLock", wake);
    navigator_slot_getter!(rt, proto, "wakeLock", "get wakeLock", "@nav.wakeLock");
    rt.set_native_method(proto, "share", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        }
        Ok(resolved(rt, JsVal::Undefined))
    });
    rt.set_native_method(proto, "canShare", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        Ok(JsVal::Bool(false))
    });
    rt.set_native_method(proto, "getBattery", |rt, this, _| {
        if !navigator_brand(rt, &this) {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        }
        let b = rt.alloc_plain_obj();
        rt.set_prop_raw(b, "charging", JsVal::Bool(true));
        rt.set_prop_raw(b, "chargingTime", JsVal::Number(0.0));
        rt.set_prop_raw(b, "dischargingTime", JsVal::Number(f64::INFINITY));
        rt.set_prop_raw(b, "level", JsVal::Number(1.0));
        event_target_stub(rt, b);
        Ok(resolved(rt, JsVal::Object(b)))
    });
}

fn install_window_and_storage_and_fetch(rt: &mut JsRuntime) {
    rt.set_global("devicePixelRatio", JsVal::Number(1.0));
    let win_ref = JsVal::Object(rt.global_obj);
    rt.set_global("parent", win_ref.clone());
    rt.set_global("top", win_ref.clone());
    rt.set_global("frames", win_ref);
    rt.set_global("name", JsVal::str(""));
    rt.set_global("status", JsVal::str(""));
    rt.set_global("closed", JsVal::Bool(false));
    rt.set_global("opener", JsVal::Null);
    let g = rt.global_obj;
    let len_get = rt.alloc_native_fn("get length", |rt, this, _| {
        let win = match this {
            JsVal::Object(id) if rt.realms.realm_for_global(id).is_some() => id,
            _ => rt.global_obj,
        };
        Ok(JsVal::Number(crate::realms::window_frame_count(rt, win) as f64))
    });
    let len_set = rt.alloc_native_fn("set length", |rt, this, args| {
        let val = args.first().cloned().unwrap_or(JsVal::Undefined);
        let target = match this {
            JsVal::Object(id) => id,
            _ => rt.global_obj,
        };
        rt.set_prop_raw(target, "length", val.clone());
        if let Some(env) = rt.realms.global_env_for_obj(target)
            && !rt.envs[env.0].bindings.get("length").is_some_and(|b| b.lexical)
        {
            rt.envs[env.0].bindings.insert(
                JsString::from("length"),
                crate::value::EnvEntry {
                    val,
                    is_const: false,
                    uninitialized: false,
                    lexical: false,
                    deletable: false,
                    readonly_silent: false,
                },
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[len_get.0].constructible = false;
    rt.heap[len_set.0].constructible = false;
    rt.heap[g.0].accessor("length", len_get, true, true);
    rt.heap[g.0].accessor("length", len_set, false, true);
    let vv = rt.alloc_plain_obj();
    rt.native_getter(vv, "width", "get width", |rt, _, _| Ok(JsVal::Number(rt.viewport_size.0 as f64)));
    rt.native_getter(vv, "height", "get height", |rt, _, _| Ok(JsVal::Number(rt.viewport_size.1 as f64)));
    rt.set_prop_raw(vv, "scale", JsVal::Number(1.0));
    rt.set_prop_raw(vv, "offsetLeft", JsVal::Number(0.0));
    rt.set_prop_raw(vv, "offsetTop", JsVal::Number(0.0));
    rt.set_prop_raw(vv, "pageLeft", JsVal::Number(0.0));
    rt.set_prop_raw(vv, "pageTop", JsVal::Number(0.0));
    rt.set_prop_raw(vv, "onresize", JsVal::Null);
    rt.set_prop_raw(vv, "onscroll", JsVal::Null);
    event_target_stub(rt, vv);
    rt.visual_viewport = Some(vv);
    rt.set_global("visualViewport", JsVal::Object(vv));
    let scheduler = rt.alloc_plain_obj();
    rt.set_native_method(scheduler, "yield", |rt, _, _| Ok(resolved(rt, JsVal::Undefined)));
    rt.set_native_method(scheduler, "postTask", |rt, _, _args| Ok(resolved(rt, JsVal::Undefined)));
    rt.set_global("scheduler", JsVal::Object(scheduler));
    rt.set_global_fn("reportError", report_error);
    let speech = rt.alloc_plain_obj();
    rt.set_prop_raw(speech, "speaking", JsVal::Bool(false));
    rt.set_prop_raw(speech, "pending", JsVal::Bool(false));
    rt.set_prop_raw(speech, "paused", JsVal::Bool(false));
    rt.set_native_method(speech, "speak", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(speech, "cancel", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(speech, "pause", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(speech, "resume", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(speech, "getVoices", |rt, _, _| Ok(JsVal::Object(rt.alloc_array(vec![]))));
    event_target_stub(rt, speech);
    rt.set_global("speechSynthesis", JsVal::Object(speech));
    crate::frames::install(rt);

    let svg_len = rt.alloc_plain_obj();
    for (k, v) in [
        ("SVG_LENGTHTYPE_UNKNOWN", 0.0),
        ("SVG_LENGTHTYPE_NUMBER", 1.0),
        ("SVG_LENGTHTYPE_PERCENTAGE", 2.0),
        ("SVG_LENGTHTYPE_EMS", 3.0),
        ("SVG_LENGTHTYPE_EXS", 4.0),
        ("SVG_LENGTHTYPE_PX", 5.0),
        ("SVG_LENGTHTYPE_CM", 6.0),
        ("SVG_LENGTHTYPE_MM", 7.0),
        ("SVG_LENGTHTYPE_IN", 8.0),
        ("SVG_LENGTHTYPE_PT", 9.0),
        ("SVG_LENGTHTYPE_PC", 10.0),
    ] {
        rt.set_prop_raw(svg_len, k, JsVal::Number(v));
    }
    rt.set_global("SVGLength", JsVal::Object(svg_len));

    install_navigator(rt);
    let loc = rt.alloc_plain_obj();
    rt.heap[loc.0].invalidate_shape();
    rt.location = loc;
    if let Some(doc_url) = rt.realms.current_doc_url().map(str::to_owned) {
        let (without_hash, hash) = match doc_url.split_once('#') {
            Some((b, f)) => (b, format!("#{f}")),
            None => (doc_url.as_str(), String::new()),
        };
        let (base_part, search) = match without_hash.split_once('?') {
            Some((b, q)) => (b, format!("?{q}")),
            None => (without_hash, String::new()),
        };
        let pathname = base_part.strip_prefix("about:").unwrap_or(base_part);
        rt.set_prop_raw(loc, "href", JsVal::str(&doc_url));
        rt.set_prop_raw(loc, "origin", JsVal::str("null"));
        rt.set_prop_raw(loc, "protocol", JsVal::str("about:"));
        rt.set_prop_raw(loc, "host", JsVal::str(""));
        rt.set_prop_raw(loc, "hostname", JsVal::str(""));
        rt.set_prop_raw(loc, "pathname", JsVal::str(pathname));
        rt.set_prop_raw(loc, "search", JsVal::str(search));
        rt.set_prop_raw(loc, "hash", JsVal::str(hash));
        rt.set_prop_raw(loc, "port", JsVal::str(""));
        rt.set_native_method(loc, "toString", |rt, this, _| rt.get_prop(&this, "href"));
        rt.set_native_method(loc, "assign", |rt, this, args| {
            let realm = match this {
                JsVal::Object(o) => rt.realms.realm_for_location(o).unwrap_or(rt.realms.current),
                _ => rt.realms.current,
            };
            if let Some(u) = args.first() {
                let raw = rt.checked_text(u)?.to_string();
                crate::realms::navigate_location(rt, realm, raw, false)?;
            }
            Ok(JsVal::Undefined)
        });
        rt.set_native_method(loc, "replace", |rt, this, args| {
            let realm = match this {
                JsVal::Object(o) => rt.realms.realm_for_location(o).unwrap_or(rt.realms.current),
                _ => rt.realms.current,
            };
            if let Some(u) = args.first() {
                let raw = rt.checked_text(u)?.to_string();
                crate::realms::navigate_location(rt, realm, raw, true)?;
            }
            Ok(JsVal::Undefined)
        });
        rt.set_native_method(loc, "reload", |rt, this, _| {
            let realm = match this {
                JsVal::Object(o) => rt.realms.realm_for_location(o).unwrap_or(rt.realms.current),
                _ => rt.realms.current,
            };
            crate::realms::reload_location(rt, realm)?;
            Ok(JsVal::Undefined)
        });
    } else {
        let url_str = rt.base_url.to_string();
        let origin_str = rt.base_url.origin();
        let proto_str = format!("{}:", rt.base_url.scheme);
        let host_str = rt.base_url.host_header();
        let hostname_str = rt.base_url.host.clone();
        let path_str = rt.base_url.path.clone();
        let search_str = rt
            .base_url
            .query
            .as_ref()
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        let hash_str = rt
            .base_url
            .fragment
            .as_ref()
            .map(|f| format!("#{f}"))
            .unwrap_or_default();

        rt.set_prop_raw(loc, "href", JsVal::str(url_str));
        rt.set_prop_raw(loc, "origin", JsVal::str(origin_str));
        rt.set_prop_raw(loc, "protocol", JsVal::str(proto_str));
        rt.set_prop_raw(loc, "host", JsVal::str(host_str));
        rt.set_prop_raw(loc, "hostname", JsVal::str(hostname_str));
        rt.set_prop_raw(loc, "pathname", JsVal::str(path_str));
        rt.set_prop_raw(loc, "search", JsVal::str(search_str));
        rt.set_prop_raw(loc, "hash", JsVal::str(hash_str));
        let port = rt
            .base_url
            .port
            .filter(|_| rt.base_url.host_header() != rt.base_url.host)
            .map(|v| v.to_string())
            .unwrap_or_default();
        rt.set_prop_raw(loc, "port", JsVal::str(port));
        rt.set_native_method(loc, "toString", |rt, this, _| rt.get_prop(&this, "href"));
        rt.set_native_method(loc, "assign", |rt, _, args| {
            if let Some(u) = args.first() {
                let raw = rt.checked_text(u)?.to_string();
                crate::realms::navigate_location(rt, 0, raw, false)?;
            }
            Ok(JsVal::Undefined)
        });
        rt.set_native_method(loc, "replace", |rt, _, args| {
            if let Some(u) = args.first() {
                let raw = rt.checked_text(u)?.to_string();
                crate::realms::navigate_location(rt, 0, raw, true)?;
            }
            Ok(JsVal::Undefined)
        });
        rt.set_native_method(loc, "reload", |rt, _, _| {
            rt.pending_reload = true;
            Ok(JsVal::Undefined)
        });
    }
    rt.set_global("location", JsVal::Object(loc));
    // History events are supported even before a listener is assigned.
    // Routers use property presence to select native fragment navigation.
    rt.set_global("onhashchange", JsVal::Null);
    rt.set_global("onpopstate", JsVal::Null);

    crate::storage::install(rt);

    rt.set_global_fn("alert", |rt, _, args| {
        let msg = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        rt.alerts.push(msg.clone());
        rt.push_console_entry(ConsoleEntry {
            level: LogLevel::Info,
            text: format!("[alert] {msg}"),
        });
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("open", window_open);
    crate::view::install_window(rt);
    crate::events::install_window(rt);
    rt.set_global_fn("fetch", crate::requests::fetch);

    // Modern Web APIs for real-world websites (`URL`, `URLSearchParams`, `Event`, `CustomEvent`, `crypto`, `matchMedia`, `history`, Observers)
    install_modern_web_platform_apis(rt);
}

fn install_intl_and_crypto(rt: &mut JsRuntime) {
    let intl = rt.alloc_plain_obj();
    crate::intl::install(rt,intl);
    rt.set_global("Intl", JsVal::Object(intl));

    crate::webcrypto::install(rt);
}

fn install_modern_web_platform_apis(rt: &mut JsRuntime) {
    crate::url_api::install(rt);
    crate::pairs::install(rt);

    crate::blob::install(rt);

    crate::body::install(rt);

    // `DOMParser` & `XMLSerializer`
    let dp_ctor = rt.alloc_native_fn("DOMParser", |rt, _, _| {
        let o = rt.alloc_plain_obj();
        rt.set_native_method(o, "parseFromString", |rt, _, args| {
            let value = args
                .first()
                .ok_or_else(|| rt.throw_str("TypeError: expected markup"))?;
            let src = crate::trusted::html(rt, value, "DOMParser parseFromString")?;
            let mime = match args.get(1) {
                Some(v) => rt.checked_text(v)?.to_string(),
                None => return Err(rt.throw_str("TypeError: 2 arguments required")),
            };
            let is_xml = match mime.as_str() {
                "text/html" => false,
                "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml" => true,
                _ => {
                    return Err(rt.throw_str("TypeError: Unsupported DOMParser MIME type"));
                }
            };
            let doc_url = rt.base_url.to_string();
            let sub_doc = if is_xml {
                let d = rt.doc.alloc_node(NodeKind::Document);
                rt.doc.set_doc_meta(
                    d,
                    &mime,
                    &doc_url,
                    false,
                    ferrum_html::DocWrapperKind::PlainDocument,
                );
                match ferrum_html::parse_xml_strict(src.as_bytes()) {
                    Ok(parsed) => {
                        for child in parsed.children(parsed.root()) {
                            let imp = rt.doc.import_subtree(&parsed, child);
                            rt.doc.set_subtree_owner_doc(imp, d);
                            rt.doc.append_child(d, imp);
                        }
                    }
                    Err(err_msg) => {
                        let pe = rt.doc.create_element_ns(
                            Some("http://www.mozilla.org/newlayout/xml/parsererror.xml"),
                            "parsererror",
                            Vec::new(),
                        );
                        let tn = rt.doc.create_text(&err_msg);
                        rt.doc.append_child(pe, tn);
                        rt.doc.set_subtree_owner_doc(pe, d);
                        rt.doc.append_child(d, pe);
                    }
                }
                d
            } else {
                let d = ferrum_html::parser::parse_inert_subdocument(&mut rt.doc, &src);
                rt.doc.set_doc_meta(
                    d,
                    &mime,
                    "about:blank",
                    true,
                    ferrum_html::DocWrapperKind::HtmlDocument,
                );
                d
            };
            Ok(wrap_sub_document(rt, sub_doc))
        });
        Ok(JsVal::Object(o))
    });
    let dp_p = rt.alloc_plain_obj();
    rt.set_prop_raw(dp_ctor, "prototype", JsVal::Object(dp_p));
    rt.set_global("DOMParser", JsVal::Object(dp_ctor));

    let xs_ctor = rt.alloc_native_fn("XMLSerializer", |rt, _, _| {
        let o = rt.alloc_plain_obj();
        rt.set_native_method(o, "serializeToString", |rt, _, args| {
            let Some(nid) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
                return Ok(JsVal::str(String::new()));
            };
            let s = rt.doc.xml_outer_html(nid);
            Ok(JsVal::str(s))
        });
        Ok(JsVal::Object(o))
    });
    let xs_p = rt.alloc_plain_obj();
    rt.set_prop_raw(xs_ctor, "prototype", JsVal::Object(xs_p));
    rt.set_global("XMLSerializer", JsVal::Object(xs_ctor));

    // `DOMRect`, `Range`, `Storage`, `History`, `Intl`
    crate::geometry::install(rt);

    crate::dom_traversal_range::install_range(rt);
    let history = rt.alloc_native_fn("History", |rt, _, _| Ok(JsVal::Object(rt.alloc_plain_obj())));
    let proto = rt.alloc_plain_obj();
    rt.set_prop_raw(history, "prototype", JsVal::Object(proto));
    rt.set_global("History", JsVal::Object(history));

    install_intl_and_crypto(rt);
    crate::history::install(rt);

    crate::mutations::install(rt);
    crate::observers::install(rt);
}

// ============================================================================
// 3. Live DOM (`document`, `Element`, `Node`, `style`, `classList`, `Events`)
// ============================================================================

pub fn wrap_dom_node(rt: &mut JsRuntime, node_id: NodeId) -> JsVal {
    if let Some(&cached) = rt.dom_wrappers.get(&node_id) {
        return JsVal::Object(cached);
    }
    let owner = rt.doc.nodes[node_id.0].owner_doc;
    let target_realm = rt
        .realms
        .realm_for_doc(owner)
        .unwrap_or(rt.realms.current);
    rt.with_realm(target_realm, |rt| {
        let proto = crate::interfaces::prototype_for(rt, node_id);
        let oid = rt.alloc_obj(Some(proto), ObjectKind::DomNode(node_id));
        rt.dom_wrappers.insert(node_id, oid);
        JsVal::Object(oid)
    })
}

pub(crate) fn unwrap_dom_node(rt: &JsRuntime, val: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(oid) = val
        && let ObjectKind::DomNode(nid) = rt.heap[oid.0].kind
        && rt.doc.contains(nid)
    {
        Some(nid)
    } else {
        None
    }
}

fn install_dom_and_document(rt: &mut JsRuntime) {
    let dp = rt.dom_proto;

    // Element / Node prototype methods
    rt.set_native_method(dp, "getAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let name = rt.checked_text(arg0)?.to_string();
        crate::frames::live::refresh(rt, nid);
        Ok(rt
            .doc
            .get_attribute_dom(nid, &name)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(dp, "setAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        if let Some(result) = crate::frames::live::method(rt, nid, "setAttribute", args) {
            return result;
        }
        let name = rt.checked_text(&args[0])?.to_string();
        if !crate::attributes::is_valid_attr_local_name(&name) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let val = crate::trusted::attribute(rt, nid, &name, &args[1])?;
        crate::attributes::set(rt, nid, &name, &val);
        if name.eq_ignore_ascii_case("async") && is_html_script(rt, nid) {
            rt.force_async_scripts.remove(&nid);
        }
        rt.image_attr_changed(nid, &name);
        crate::media::attr_changed(rt, nid, &name);
        rt.dom_mutated = true;
        if name.eq_ignore_ascii_case("src") || name.eq_ignore_ascii_case("href") {
            prepare_created_script(rt, nid);
        }
        crate::realms::on_iframe_attr_changed(rt, nid, &name);
        if let Some(tag) = rt.doc.as_element(nid).map(|e| e.tag_name.as_str())
            && ((tag == "iframe" && name.eq_ignore_ascii_case("src"))
                || (tag == "object" && name.eq_ignore_ascii_case("data")))
            && is_connected_to_main_doc(&rt.doc, nid)
        {
            queue_frame_load(rt, nid, &val, true);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "removeAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        if let Some(result) = crate::frames::live::method(rt, nid, "removeAttribute", args) {
            return result;
        }
        let name = rt.checked_text(arg0)?.to_string();
        crate::attributes::remove(rt, nid, &name);
        rt.image_attr_changed(nid, &name);
        crate::media::attr_changed(rt, nid, &name);
        crate::realms::on_iframe_attr_changed(rt, nid, &name);
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let name = rt.checked_text(arg0)?.to_string();
        crate::frames::live::refresh(rt, nid);
        Ok(JsVal::Bool(rt.doc.get_attribute_dom(nid, &name).is_some()))
    });
    // Namespace-aware DOM attribute APIs
    rt.set_native_method(dp, "setAttributeNS", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 3 {
            return Err(rt.throw_str("TypeError: 3 arguments required"));
        }
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.checked_text(v)?.to_string();
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let qname = rt.checked_text(&args[1])?.to_string();
        let (_, local) =
            crate::attributes::validate_and_extract_attr_qname(rt, ns_opt.as_deref(), &qname)?;
        let val = crate::trusted::attribute(rt, nid, local, &args[2])?;
        let ns_is_null = ns_opt.is_none();
        let was_open = rt.doc.get_attribute(nid, "open").is_some();
        rt.doc
            .set_attribute_ns(nid, ns_opt.as_deref(), &qname, &val);
        if ns_is_null {
            crate::forms::details_open_changed(rt, nid, local, was_open);
        }
        rt.image_attr_changed(nid, &qname);
        if ns_is_null && local == "async" && is_html_script(rt, nid) {
            rt.force_async_scripts.remove(&nid);
        }
        if local == "src" || local == "href" {
            prepare_created_script(rt, nid);
        }
        if ns_is_null {
            crate::realms::on_iframe_attr_changed(rt, nid, local);
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "getAttributeNS", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.checked_text(v)?.to_string();
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let local = rt.checked_text(&args[1])?.to_string();
        crate::frames::live::refresh(rt, nid);
        Ok(rt
            .doc
            .get_attribute_ns(nid, ns_opt.as_deref(), &local)
            .map(JsVal::str)
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(dp, "removeAttributeNS", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.checked_text(v)?.to_string();
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let local = rt.checked_text(&args[1])?.to_string();
        let ns_is_null = ns_opt.is_none();
        let had_attr = rt.doc.has_attribute_ns(nid, ns_opt.as_deref(), &local);
        crate::attributes::remove_ns(rt, nid, ns_opt.as_deref(), &local);
        // Keep the script-side image selection in sync with DOM attribute
        // removal regardless of the attribute namespace.
        if had_attr {
            rt.image_attr_changed(nid, &local);
        }
        if ns_is_null {
            crate::realms::on_iframe_attr_changed(rt, nid, &local);
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasAttributeNS", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.checked_text(v)?.to_string();
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let local = rt.checked_text(&args[1])?.to_string();
        crate::frames::live::refresh(rt, nid);
        Ok(JsVal::Bool(
            rt.doc.has_attribute_ns(nid, ns_opt.as_deref(), &local),
        ))
    });
    // HTML Living Standard GlobalEventHandlers (`"oninput" in document === true` for React 19!)
    for ev_prop in [
        "oninput",
        "onbeforeinput",
        "onchange",
        "onclick",
        "ondblclick",
        "onkeydown",
        "onkeyup",
        "onkeypress",
        "onfocus",
        "onblur",
        "onfocusin",
        "onfocusout",
        "onmousedown",
        "onmouseup",
        "onmousemove",
        "onmouseenter",
        "onmouseleave",
        "onmouseover",
        "onmouseout",
        "onpointerdown",
        "onpointerup",
        "onpointermove",
        "onpointerover",
        "onpointerout",
        "onpointerenter",
        "onpointerleave",
        "onpointercancel",
        "onsubmit",
        "onreset",
        "onscroll",
        "onwheel",
        "onresize",
        "onload",
        "onerror",
        "onpaste",
        "oncopy",
        "oncut",
        "onselect",
        "onselectionchange",
        "oncontextmenu",
        "ondrag",
        "ondragstart",
        "ondragend",
        "ondragover",
        "ondragenter",
        "ondragleave",
        "ondrop",
        "onanimationstart",
        "onanimationend",
        "ontransitionend",
        "oncompositionstart",
        "oncompositionupdate",
        "oncompositionend",
    ] {
        rt.set_prop_raw(dp, ev_prop, JsVal::Null);
        rt.set_prop_raw(rt.global_obj, ev_prop, JsVal::Null);
    }
    for win_ev_prop in [
        "onmessage",
        "onmessageerror",
        "onpopstate",
        "onhashchange",
        "onstorage",
        "onunhandledrejection",
        "onrejectionhandled",
        "ononline",
        "onoffline",
        "onpagehide",
        "onpageshow",
        "onbeforeunload",
        "onunload",
    ] {
        rt.set_prop_raw(rt.global_obj, win_ev_prop, JsVal::Null);
    }
    rt.set_native_method(dp, "toggleAttribute", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this).filter(|&n| rt.doc.as_element(n).is_some())
        else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let name = rt.checked_text(arg0)?.to_string();
        if !crate::attributes::is_valid_attr_local_name(&name) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let exists = rt.doc.get_attribute_dom(nid, &name).is_some();
        let should_add = match args.get(1) {
            Some(v) if !matches!(v, JsVal::Undefined) => v.to_bool(),
            _ => !exists,
        };
        if should_add {
            if !exists {
                crate::attributes::set(rt, nid, &name, "");
                if name.eq_ignore_ascii_case("async") && is_html_script(rt, nid) {
                    rt.force_async_scripts.remove(&nid);
                }
                rt.dom_mutated = true;
            }
            Ok(JsVal::Bool(true))
        } else {
            if exists {
                crate::attributes::remove(rt, nid, &name);
                rt.dom_mutated = true;
            }
            Ok(JsVal::Bool(false))
        }
    });
    crate::children::install(rt);
    rt.set_native_method(dp, "cloneNode", |rt, this, args| {
        if let JsVal::Object(o) = this
            && let ObjectKind::Attribute(attr) = &rt.heap[o.0].kind
        {
            let mut copy = (**attr).clone();
            copy.value = crate::attributes::live_attr_value(rt, &copy);
            copy.owner_element = None;
            let proto = rt.dom_interfaces["Attr"];
            return Ok(JsVal::Object(
                rt.alloc_obj(Some(proto), ObjectKind::Attribute(Box::new(copy))),
            ));
        }
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let deep = args.first().map(JsVal::to_bool).unwrap_or(false);
        if rt.doc.shadow(nid).is_some() {
            return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
        }
        let cloned = clone_with_script_state(rt, nid, deep);
        let owner = rt.doc.nodes[cloned.0].owner_doc;
        if owner == rt.doc.root() {
            rt.with_realm(0, |rt| crate::components::upgrade_tree(rt, cloned));
        } else if let Some(realm) = rt.realms.active_realm_for_doc(owner) {
            rt.with_realm(realm, |rt| crate::components::upgrade_tree(rt, cloned));
        }
        Ok(wrap_dom_node(rt, cloned))
    });
    rt.set_native_method(dp, "isSameNode", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        match args.first() {
            None | Some(JsVal::Undefined) | Some(JsVal::Null) => Ok(JsVal::Bool(false)),
            Some(arg) => match unwrap_dom_node(rt, arg) {
                Some(other) => Ok(JsVal::Bool(nid == other)),
                None => Err(rt.throw_str(
                    "TypeError: Failed to execute 'isSameNode' on 'Node': parameter 1 is not of type 'Node'.",
                )),
            },
        }
    });
    rt.set_native_method(dp, "isEqualNode", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        match args.first() {
            None | Some(JsVal::Undefined) | Some(JsVal::Null) => Ok(JsVal::Bool(false)),
            Some(arg) => match unwrap_dom_node(rt, arg) {
                Some(other) => Ok(JsVal::Bool(rt.doc.is_equal_node(nid, other))),
                None => Err(rt.throw_str(
                    "TypeError: Failed to execute 'isEqualNode' on 'Node': parameter 1 is not of type 'Node'.",
                )),
            },
        }
    });
    rt.set_native_method(dp, "compareDocumentPosition", |rt, this, args| {
        let Some(a) = unwrap_dom_node(rt, &this) else { return Err(rt.throw_str("TypeError: Invalid node")); };
        let Some(b) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else { return Err(rt.throw_str("TypeError: Expected node")); };
        let position = if a == b {
            0
        } else {
            let mut left = rt.doc.ancestors(a);
            let mut right = rt.doc.ancestors(b);
            if right.contains(&a) {
                4 | 16
            } else if left.contains(&b) {
                2 | 8
            } else {
                left.reverse();
                right.reverse();
                left.push(a);
                right.push(b);
                let common = left.iter().zip(&right).take_while(|(x,y)| x == y).count();
                if common == 0 {
                    1 | 32 | if a.0 < b.0 { 4 } else { 2 }
                } else {
                    let siblings = rt.doc.children(left[common - 1]);
                    if siblings.iter().find(|&&id| id == left[common] || id == right[common]) == Some(&left[common]) {4} else {2}
                }
            }
        };
        Ok(JsVal::Number(position as f64))
    });
    rt.set_native_method(dp, "getBoundingClientRect", |rt, this, _| {
        let (x, y, w, h) = unwrap_dom_node(rt, &this)
            .and_then(|nid| element_rect(rt, nid))
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        let vx = x as f64;
        let vy = y as f64;
        let wf = w as f64;
        let hf = h as f64;
        Ok(crate::geometry::rect(rt, [vx, vy, wf, hf]))
    });
    rt.set_native_method(dp, "getClientRects", |rt, this, _| {
        let mut items = Vec::new();
        if let Some((x,y,w,h)) = unwrap_dom_node(rt, &this).and_then(|n| element_rect(rt, n)) {
            items.push(crate::geometry::rect(rt, [
                x as f64, y as f64, w as f64, h as f64
            ]));
        }
        Ok(crate::dom_traversal_range::rect_list(rt, items))
    });
    crate::events::methods(rt, dp);
    rt.set_native_method(dp, "focus", |rt, this, _| {
        let Some(mut nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        if crate::focus::is_actually_disabled(&rt.doc, nid) {
            return Ok(JsVal::Undefined);
        }
        if let Some(result) = crate::frames::live::method(rt, nid, "focus", &[]) {
            return result;
        }
        if !crate::realms::is_connected_in_active_doc(rt, nid) {
            return Ok(JsVal::Undefined);
        }
        // Focusability depends on the computed style, so a panel revealed by
        // an inline style in the same task can be focused right away, like in
        // Chrome 159 (`panel.style.display = 'block'; input.focus()`).
        rt.flush_element_style(nid);
        // Focusing a shadow host whose root delegates focus runs the
        // focusing steps for the host: an already-focused area inside its
        // shadow tree stays focused, otherwise the focus delegate is used.
        // With no focusable descendant the host is not focusable itself and
        // the call does nothing, even when it has a tabindex attribute.
        if crate::focus::is_delegating_host(&rt.doc, nid).is_some() {
            let Some(delegate) = crate::focus::focus_delegate(
                rt,
                nid,
                crate::focus::FocusTrigger::Other,
            ) else {
                return Ok(JsVal::Undefined);
            };
            if rt.focused_node == Some(delegate) {
                return Ok(JsVal::Undefined);
            }
            nid = delegate;
        }
        // The HTML focusing steps ignore elements that are not focusable
        // areas; in particular a `tabindex` attribute that failed integer
        // parsing suppresses default focusability.
        if !crate::focus::is_focusable_area(rt, nid) {
            return Ok(JsVal::Undefined);
        }
        focus_dom_node(rt, nid);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "blur", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        if let Some(result) = crate::frames::live::method(rt, nid, "blur", &[]) {
            return result;
        }
        blur_dom_node(rt, nid);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasChildNodes", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        Ok(JsVal::Bool(rt.doc.nodes[nid.0].first_child.is_some()))
    });
    rt.set_native_method(dp, "click", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let owner_doc = rt.doc.nodes[nid.0].owner_doc;
        let active_realm = if owner_doc == rt.doc.root() {
            Some(0)
        } else {
            rt.realms.active_realm_for_doc(owner_doc)
        };
        let Some(target_realm) = active_realm else {
            // Activation and navigation belong to the child. An inactive
            // copy may notify local listeners but never activate a form or
            // link in the embedding page.
            if !crate::forms::disabled(&rt.doc, nid) {
                if let Some(result) = crate::frames::live::method(rt, nid, "click", &[]) {
                    return result;
                }
                dispatch_dom_event(
                    rt,
                    Some(nid),
                    DomEventInit {
                        event_type: "click".into(),
                        bubbles: true,
                        cancelable: true,
                        synthetic: true,
                        ..Default::default()
                    },
                );
            }
            return Ok(JsVal::Undefined);
        };
        rt.with_realm(target_realm, |rt| {
            let prevented = crate::forms::click(
                rt,
                nid,
                DomEventInit {
                    synthetic: true,
                    ..Default::default()
                },
            );
            if prevented {
                return;
            }
            let own_interactive = rt.doc.as_element(nid).is_some_and(|e| {
                matches!(
                    e.tag_name.as_str(),
                    "button" | "input" | "select" | "textarea" | "label" | "summary"
                )
            });
            let anchor = if own_interactive {
                None
            } else {
                std::iter::once(nid)
                    .chain(crate::forms::composed_ancestors(&rt.doc, nid))
                    .find_map(|cand| {
                        if rt.doc.nodes[cand.0].owner_doc != owner_doc {
                            return None;
                        }
                        let el = rt.doc.as_element(cand)?;
                        if el.tag_name == "a" && !crate::forms::disabled(&rt.doc, cand) {
                            let href = el
                                .get_attr("href")
                                .or_else(|| el.get_attr("xlink:href"))?
                                .to_owned();
                            Some((cand, href))
                        } else {
                            None
                        }
                    })
            };
            // HTML "Following hyperlinks" allows a detached HTML <a> to
            // navigate. The owning document must still be active after
            // dispatch, since a click handler can detach an entire frame.
            if let Some((aid, url)) = anchor
                && (owner_doc == rt.doc.root()
                    || rt.realms.active_realm_for_doc(owner_doc) == Some(target_realm))
                && (rt.doc.as_element(aid).is_some_and(|el| {
                    el.namespace_uri.as_deref() == Some(ferrum_html::dom::HTML_NAMESPACE_URI)
                }) || rt.doc.composed_root(aid) == owner_doc)
            {
                let target = rt.doc.get_attribute(aid, "target").unwrap_or_default();
                let target = target.trim();
                let ref_pol = anchor_referrer_policy(&rt.doc, aid);
                let node_base = rt.node_base_url(aid).clone();
                let resolved_str = resolve_open_target_url(&node_base, &url);
                let (has_noopener, has_explicit_opener) = rt
                    .doc
                    .get_attribute(aid, "rel")
                    .map(|v| {
                        let mut noopener = false;
                        let mut opener = false;
                        for tok in v.split_ascii_whitespace() {
                            if tok.eq_ignore_ascii_case("noopener")
                                || tok.eq_ignore_ascii_case("noreferrer")
                            {
                                noopener = true;
                            } else if tok.eq_ignore_ascii_case("opener") {
                                opener = true;
                            }
                        }
                        (noopener, opener)
                    })
                    .unwrap_or((false, false));
                let is_self_name = !has_noopener
                    && !target.is_empty()
                    && !target.eq_ignore_ascii_case("_blank")
                    && !target.eq_ignore_ascii_case("_top")
                    && !target.eq_ignore_ascii_case("_parent")
                    && crate::frames::window_name_for_realm(rt, target_realm).as_deref()
                        == Some(target);
                let is_top_name = !has_noopener
                    && !target.is_empty()
                    && !is_self_name
                    && !target.eq_ignore_ascii_case("_blank")
                    && !target.eq_ignore_ascii_case("_self")
                    && !target.eq_ignore_ascii_case("_parent")
                    && if rt.frames.depth == 0 {
                        crate::frames::window_name_for_realm(rt, 0).as_deref() == Some(target)
                    } else {
                        !rt.frames.opaque && rt.frames.top_window_name.as_deref() == Some(target)
                    };
                let is_named_iframe = !target.is_empty()
                    && !is_self_name
                    && !is_top_name
                    && !target.eq_ignore_ascii_case("_blank")
                    && !target.eq_ignore_ascii_case("_self")
                    && !target.eq_ignore_ascii_case("_top")
                    && !target.eq_ignore_ascii_case("_parent");
                if is_named_iframe
                    && !has_noopener
                    && let Some(frame_nid) =
                        crate::realms::find_named_iframe_from_realm(rt, target_realm, target)
                {
                    let _ = crate::realms::navigate_iframe_node(
                        rt,
                        frame_nid,
                        resolved_str,
                        &node_base,
                        false,
                        rt.fullscreen.transient(),
                        ref_pol,
                    );
                } else {
                    let opens_new_tab = target.eq_ignore_ascii_case("_blank") || is_named_iframe;
                    if opens_new_tab {
                        let host_known_target = is_named_iframe
                            && !has_noopener
                            && (rt.named_popups.contains_key(target)
                                || rt.host_named_windows.contains_key(target));
                        let can_create = rt.fullscreen.transient()
                            && crate::realms::sandbox_allows_popup(rt, target_realm);
                        if (can_create || host_known_target)
                            && let Ok(resolved) = node_base.join(url.trim())
                            && matches!(resolved.scheme.as_str(), "http" | "https")
                            && rt.base_url.allows_navigation_to(&resolved)
                            && rt.pending_open_tabs.len() < 8
                        {
                            let initiator_url = matches!(rt.base_url.scheme.as_str(), "http" | "https")
                                .then(|| rt.base_url.clone());
                            let window_name = (is_named_iframe && !has_noopener)
                                .then(|| target.to_owned());
                            let needs_opener =
                                window_name.is_some() || (has_explicit_opener && !has_noopener);
                            let popup_id = needs_opener.then(|| {
                                let id = crate::popup::alloc_popup_id();
                                if let Some(identity) = rt.realms.realm_identity(target_realm) {
                                    rt.popup_realms.insert(id, identity);
                                }
                                id
                            });
                            let sandbox =
                                crate::realms::inherited_sandbox_for_popup(rt, target_realm);
                            if !host_known_target {
                                rt.fullscreen.consume_transient();
                            }
                            let creator_origin = effective_creator_origin(rt, target_realm);
                            let session_storage_snapshot = if can_create
                                && popup_id.is_some()
                                && sandbox.is_none_or(|sb| sb.allow_same_origin)
                                && creator_origin.is_some()
                                && let Some(storage_url) = crate::storage::storage_origin_url(rt)
                            {
                                Some((storage_url.origin(), rt.snapshot_session_entries()))
                            } else {
                                None
                            };
                            let open = crate::OpenTabRequest {
                                url: resolved,
                                initiator_url,
                                referrer_policy: ref_pol,
                                popup_id,
                                window_name,
                                sandbox,
                                allow_create: can_create,
                                navigate_if_reused: true,
                                creator_base_url: None,
                                creator_origin,
                                session_storage_snapshot,
                                seq: crate::popup::alloc_popup_seq(),
                            };
                            let focus = can_create && target.eq_ignore_ascii_case("_blank");
                            rt.pending_open_tabs.push_back((open, focus));
                        }
                    } else if target_realm == 0 {
                        if rt.frames.depth > 0
                            && (target.eq_ignore_ascii_case("_top")
                                || is_top_name
                                || target.eq_ignore_ascii_case("_parent"))
                        {
                            let ep = if target.eq_ignore_ascii_case("_parent") {
                                crate::frames::Endpoint::Parent
                            } else {
                                crate::frames::Endpoint::Top
                            };
                            if let Ok(nav_url) =
                                ferrum_net::Url::parse_web(&resolved_str, Some(&node_base))
                                && !nav_url.scheme.eq_ignore_ascii_case("javascript")
                                && rt.frames.nav_outbox.len() < 64
                            {
                                rt.frames.nav_outbox.push_back(crate::frames::RemoteNav {
                                    to: ep,
                                    url: nav_url,
                                    replace: false,
                                    referrer_policy: ref_pol,
                                    creator_base_url: None,
                                    creator_origin: None,
                                    user_activation: rt.fullscreen.transient(),
                                });
                            }
                        } else {
                            let _ = crate::realms::navigate_location_with_referrer(
                                rt,
                                0,
                                resolved_str,
                                false,
                                rt.fullscreen.transient(),
                                ref_pol,
                            );
                        }
                    } else {
                        let nav_realm = if target.eq_ignore_ascii_case("_top") || is_top_name {
                            Some(0)
                        } else if target.eq_ignore_ascii_case("_parent") {
                            rt.realms.meta(target_realm).and_then(|m| m.parent_realm)
                        } else if target.is_empty()
                            || target.eq_ignore_ascii_case("_self")
                            || is_self_name
                        {
                            Some(target_realm)
                        } else {
                            None
                        };
                        if let Some(nr) = nav_realm {
                            let next = if nr == target_realm && url.trim().starts_with('#') {
                                url
                            } else {
                                resolved_str
                            };
                            let _ = crate::realms::navigate_location_with_referrer(
                                rt,
                                nr,
                                next,
                                false,
                                rt.fullscreen.transient(),
                                ref_pol,
                            );
                        }
                    }
                }
            }
        });
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "createCaption", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(existing) = direct_child_with_tag(&rt.doc, nid, "caption") {
            return Ok(wrap_dom_node(rt, existing));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let cap = rt.doc.create_element("caption", Namespace::Html, Vec::new());
        rt.doc.nodes[cap.0].owner_doc = owner;
        let first = rt.doc.nodes[nid.0].first_child;
        rt.doc.insert_before(nid, cap, first);
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, cap))
    });
    rt.set_native_method(dp, "deleteCaption", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this)
            && let Some(cap) = direct_child_with_tag(&rt.doc, nid, "caption")
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, cap);
            rt.doc.detach(cap);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "createTHead", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(existing) = direct_child_with_tag(&rt.doc, nid, "thead") {
            return Ok(wrap_dom_node(rt, existing));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let th = rt.doc.create_element("thead", Namespace::Html, Vec::new());
        rt.doc.nodes[th.0].owner_doc = owner;
        let insert_ref = rt.doc.element_children(nid).into_iter().find(|&c| {
            !matches!(
                rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                Some("caption" | "colgroup")
            )
        });
        rt.doc.insert_before(nid, th, insert_ref);
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, th))
    });
    rt.set_native_method(dp, "deleteTHead", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this)
            && let Some(th) = direct_child_with_tag(&rt.doc, nid, "thead")
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, th);
            rt.doc.detach(th);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "createTFoot", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        if let Some(existing) = direct_child_with_tag(&rt.doc, nid, "tfoot") {
            return Ok(wrap_dom_node(rt, existing));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let tf = rt.doc.create_element("tfoot", Namespace::Html, Vec::new());
        rt.doc.nodes[tf.0].owner_doc = owner;
        rt.doc.append_child(nid, tf);
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, tf))
    });
    rt.set_native_method(dp, "deleteTFoot", |rt, this, _| {
        if let Some(nid) = unwrap_dom_node(rt, &this)
            && let Some(tf) = direct_child_with_tag(&rt.doc, nid, "tfoot")
        {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, tf);
            rt.doc.detach(tf);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "insertRow", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let tag = rt
            .doc
            .as_element(nid)
            .map(|e| e.tag_name.clone())
            .unwrap_or_default();
        let owner = rt.doc.nodes[nid.0].owner_doc;
        if tag == "table" {
            let rows = collect_table_rows(&rt.doc, nid);
            if idx < -1 || idx > rows.len() as i64 {
                return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
            }
            let tr = rt.doc.create_element("tr", Namespace::Html, Vec::new());
            rt.doc.nodes[tr.0].owner_doc = owner;
            if rows.is_empty() {
                let tbodies: Vec<NodeId> = rt
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tbody"))
                    .collect();
                if let Some(&last_tb) = tbodies.last() {
                    rt.doc.append_child(last_tb, tr);
                } else {
                    let tb = rt.doc.create_element("tbody", Namespace::Html, Vec::new());
                    rt.doc.nodes[tb.0].owner_doc = owner;
                    rt.doc.append_child(nid, tb);
                    rt.doc.append_child(tb, tr);
                }
            } else if idx == -1 || idx as usize == rows.len() {
                let last_row = *rows.last().unwrap();
                let parent = rt.doc.nodes[last_row.0].parent.unwrap_or(nid);
                rt.doc.append_child(parent, tr);
            } else {
                let ref_row = rows[idx as usize];
                let parent = rt.doc.nodes[ref_row.0].parent.unwrap_or(nid);
                rt.doc.insert_before(parent, tr, Some(ref_row));
            }
            rt.dom_mutated = true;
            return Ok(wrap_dom_node(rt, tr));
        }
        // thead / tbody / tfoot
        let rows: Vec<NodeId> = rt
            .doc
            .element_children(nid)
            .into_iter()
            .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
            .collect();
        if idx < -1 || idx > rows.len() as i64 {
            return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
        }
        let tr = rt.doc.create_element("tr", Namespace::Html, Vec::new());
        rt.doc.nodes[tr.0].owner_doc = owner;
        if idx == -1 || idx as usize == rows.len() {
            rt.doc.append_child(nid, tr);
        } else {
            rt.doc.insert_before(nid, tr, Some(rows[idx as usize]));
        }
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, tr))
    });
    rt.set_native_method(dp, "deleteRow", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let tag = rt
            .doc
            .as_element(nid)
            .map(|e| e.tag_name.clone())
            .unwrap_or_default();
        let rows = if tag == "table" {
            collect_table_rows(&rt.doc, nid)
        } else {
            rt.doc
                .element_children(nid)
                .into_iter()
                .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
                .collect()
        };
        let target_idx = if idx == -1 {
            rows.len().checked_sub(1)
        } else if idx >= 0 && (idx as usize) < rows.len() {
            Some(idx as usize)
        } else {
            None
        };
        if let Some(ti) = target_idx {
            let row = rows[ti];
            crate::dom_traversal_range::notify_dom_pre_remove(rt, row);
            rt.doc.detach(row);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "insertCell", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let cells: Vec<NodeId> = rt
            .doc
            .element_children(nid)
            .into_iter()
            .filter(|&c| {
                matches!(
                    rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                    Some("td" | "th")
                )
            })
            .collect();
        if idx < -1 || idx > cells.len() as i64 {
            return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
        }
        let owner = rt.doc.nodes[nid.0].owner_doc;
        let td = rt.doc.create_element("td", Namespace::Html, Vec::new());
        rt.doc.nodes[td.0].owner_doc = owner;
        if idx == -1 || idx as usize == cells.len() {
            rt.doc.append_child(nid, td);
        } else {
            rt.doc.insert_before(nid, td, Some(cells[idx as usize]));
        }
        rt.dom_mutated = true;
        Ok(wrap_dom_node(rt, td))
    });
    rt.set_native_method(dp, "deleteCell", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let idx = args.first().map(JsVal::to_i32).unwrap_or(-1) as i64;
        let cells: Vec<NodeId> = rt
            .doc
            .element_children(nid)
            .into_iter()
            .filter(|&c| {
                matches!(
                    rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                    Some("td" | "th")
                )
            })
            .collect();
        let target_idx = if idx == -1 {
            cells.len().checked_sub(1)
        } else if idx >= 0 && (idx as usize) < cells.len() {
            Some(idx as usize)
        } else {
            None
        };
        if let Some(ti) = target_idx {
            let cell = cells[ti];
            crate::dom_traversal_range::notify_dom_pre_remove(rt, cell);
            rt.doc.detach(cell);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Undefined)
    });
    // HTMLSelectElement.add(element, before)
    rt.set_native_method(dp, "add", |rt, this, args| {
        let Some(select_nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let Some(opt_nid) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Ok(JsVal::Undefined);
        };
        let before_nid = match args.get(1) {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(JsVal::Number(n)) => {
                let opts = collect_select_options(&rt.doc, select_nid);
                if *n >= 0.0 {
                    opts.get(*n as usize).copied()
                } else {
                    None
                }
            }
            Some(v) => unwrap_dom_node(rt, v),
        };
        crate::dom_traversal_range::notify_dom_pre_remove(rt, opt_nid);
        rt.doc.insert_before(select_nid, opt_nid, before_nid);
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    // SVG DOM methods (`getSVGDocument`, `getNumberOfChars`)
    rt.set_native_method(dp, "getSVGDocument", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let doc_val = iframe_content_document(rt, nid);
        let Some(sub_id) = unwrap_dom_node(rt, &doc_val) else {
            return Ok(JsVal::Null);
        };
        let is_svg = rt.doc.element_children(sub_id).into_iter().any(|c| {
            rt.doc.as_element(c).is_some_and(|e| {
                e.tag_name == "svg"
                    || e.namespace == Namespace::Svg
                    || e.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
            })
        });
        if is_svg {
            return Ok(doc_val);
        }
        Ok(JsVal::Null)
    });
    rt.set_native_method(dp, "getNumberOfChars", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        if let Some(positions) = svg_text_char_positions(rt, nid) {
            return Ok(JsVal::Number(positions.len() as f64));
        }
        let n = JsString::utf16_len_str(&rt.doc.text_content(nid));
        Ok(JsVal::Number(n as f64))
    });
    rt.set_native_method(dp, "getStartPositionOfChar", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'getStartPositionOfChar': 1 argument required",
            ));
        };
        let raw_idx = rt.number_checked(arg0)?;
        let Some(positions) = svg_text_char_positions(rt, nid) else {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        };
        if !raw_idx.is_finite() || raw_idx < 0.0 || (raw_idx as usize) >= positions.len() {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        }
        let (x, y) = positions[raw_idx as usize];
        Ok(crate::geometry::point(rt, x as f64, y as f64))
    });
    rt.set_native_method(dp, "getRootNode", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else { return Ok(this); };
        let composed=matches!(args.first(), Some(v@JsVal::Object(_)) if rt.get_prop(v,"composed")?.to_bool());
        let root=if composed{rt.doc.composed_root(nid)}else{rt.doc.tree_root(nid)};
        Ok(wrap_dom_node(rt,root))
    });
    rt.set_native_method(dp, "contains", |rt, this, args| {
        let Some(this_nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let Some(other_nid) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
            return Ok(JsVal::Bool(false));
        };
        if this_nid == other_nid {
            return Ok(JsVal::Bool(true));
        }
        let mut cur = rt.doc.nodes[other_nid.0].parent;
        while let Some(p) = cur {
            if p == this_nid {
                return Ok(JsVal::Bool(true));
            }
            cur = rt.doc.nodes[p.0].parent;
        }
        Ok(JsVal::Bool(false))
    });
    // Prototype `value` / `checked` accessors so React's `Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')` works
    let val_getter = rt.alloc_native_fn("get value", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        get_dom_node_prop(rt, nid, "value").unwrap_or(Ok(JsVal::Undefined))
    });
    let val_setter = rt.alloc_native_fn("set value", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let v = args.first().cloned().unwrap_or(JsVal::Undefined);
            let _ = set_dom_node_prop(rt, nid, "value", v)?;
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[dp.0].accessor("value", val_getter, true, true);
    rt.heap[dp.0].accessor("value", val_setter, false, true);
    let chk_getter = rt.alloc_native_fn("get checked", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        get_dom_node_prop(rt, nid, "checked").unwrap_or(Ok(JsVal::Bool(false)))
    });
    let chk_setter = rt.alloc_native_fn("set checked", |rt, this, args| {
        if let Some(nid) = unwrap_dom_node(rt, &this) {
            let v = args.first().cloned().unwrap_or(JsVal::Bool(false));
            let _ = set_dom_node_prop(rt, nid, "checked", v)?;
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[dp.0].accessor("checked", chk_getter, true, true);
    rt.heap[dp.0].accessor("checked", chk_setter, false, true);
    crate::view::install_elements(rt, dp);
    rt.set_native_method(dp, "setPointerCapture", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let Some(pid) = args.first().map(|v| v.to_i32()) else {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'setPointerCapture' on 'Element': 1 argument required",
            ));
        };
        let Some(&buttons_active) = rt.events.pointer_capture.active_pointers.get(&pid) else {
            return Err(throw_dom_exception(rt, 8, "NotFoundError"));
        };
        if !crate::realms::is_connected_in_active_doc(rt, nid) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        if !buttons_active {
            return Ok(JsVal::Undefined);
        }
        rt.events.pointer_capture.pending.insert(pid, nid);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "releasePointerCapture", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let Some(pid) = args.first().map(|v| v.to_i32()) else {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'releasePointerCapture' on 'Element': 1 argument required",
            ));
        };
        if !rt.events.pointer_capture.active_pointers.contains_key(&pid) {
            return Err(throw_dom_exception(rt, 8, "NotFoundError"));
        }
        if rt.events.pointer_capture.pending.get(&pid) == Some(&nid) {
            rt.events.pointer_capture.pending.remove(&pid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dp, "hasPointerCapture", |rt, this, args| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Ok(JsVal::Bool(false));
        };
        let Some(pid) = args.first().map(|v| v.to_i32()) else {
            return Ok(JsVal::Bool(false));
        };
        let has = rt.events.pointer_capture.pending.get(&pid) == Some(&nid)
            && crate::realms::is_connected_in_active_doc(rt, nid);
        Ok(JsVal::Bool(has))
    });
    // Standard DOM `Node` type constants on prototype & standard DOM interface constructors
    let node_consts = [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
        ("DOCUMENT_POSITION_DISCONNECTED", 1.0),
        ("DOCUMENT_POSITION_PRECEDING", 2.0),
        ("DOCUMENT_POSITION_FOLLOWING", 4.0),
        ("DOCUMENT_POSITION_CONTAINS", 8.0),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16.0),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32.0),
    ];
    let node_global = rt.alloc_native_fn("Node", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(node_global, "prototype", JsVal::Object(dp));
    for (k, v) in node_consts {
        rt.set_prop_raw(dp, k, JsVal::Number(v));
        rt.set_prop_raw(node_global, k, JsVal::Number(v));
    }
    rt.set_global("Node", JsVal::Object(node_global));

    crate::interfaces::install(rt, node_global);
    install_input_idl(rt);
    crate::character_data::install(rt);
    crate::selection::install(rt);
    crate::editing::install(rt);
    crate::components::install(rt);
    crate::view::install_document(rt);
    crate::forms::install(rt);
    crate::attributes::install(rt);
    lists::install(rt);
    crate::element_maps::install(rt);
    crate::declarations::install(rt);
    crate::typed_om::install(rt);

    // Standard `DOMException` constants
    let (dom_ex_ctor, dom_ex_proto) = crate::errors::install_dom(rt);
    attach_dom_exception_constants(rt, dom_ex_ctor);
    attach_dom_exception_constants(rt, dom_ex_proto);

    bitmap::install(rt);

    // `document` object wrapping this realm's Document root (`NodeId(0)` for main realm).
    let doc_root = rt.current_doc_root();
    if rt.doc.doc_url(doc_root).is_none() {
        let path_low = rt.base_url.path.to_ascii_lowercase();
        let doc_ct = if path_low.ends_with(".svg") {
            "image/svg+xml"
        } else if path_low.ends_with(".xhtml") {
            "application/xhtml+xml"
        } else if path_low.ends_with(".xml") {
            "application/xml"
        } else {
            "text/html"
        };
        let is_html = doc_ct == "text/html";
        let wk = if is_html {
            ferrum_html::DocWrapperKind::HtmlDocument
        } else {
            ferrum_html::DocWrapperKind::XmlDocument
        };
        rt.doc
            .set_doc_meta(doc_root, doc_ct, rt.base_url.to_string(), is_html, wk);
    }
    let JsVal::Object(doc_obj) = wrap_dom_node(rt, doc_root) else {
        unreachable!()
    };
    let doc_proto = Some(crate::interfaces::prototype_for(rt, doc_root));
    rt.heap[doc_obj.0].set_proto(doc_proto);
    rt.set_prop_raw(doc_obj, "readyState", JsVal::str("complete"));
    rt.set_prop_raw(doc_obj, "defaultCharset", JsVal::str("UTF-8"));
    rt.set_prop_raw(doc_obj, "referrer", JsVal::str(""));
    let doc_host = rt.base_url.host.clone();
    rt.set_prop_raw(doc_obj, "domain", JsVal::str(&doc_host));
    let fonts = rt.alloc_plain_obj();
    rt.set_prop_raw(fonts, "status", JsVal::str("loaded"));
    rt.set_prop_raw(fonts, "size", JsVal::Number(0.0));
    rt.set_native_method(fonts, "check", |_, _, _| Ok(JsVal::Bool(true)));
    rt.set_native_method(fonts, "load", |rt, _, _| {
        let arr = rt.alloc_array(vec![]);
        Ok(resolved(rt, JsVal::Object(arr)))
    });
    rt.set_native_method(fonts, "add", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(fonts, "delete", |_, _, _| Ok(JsVal::Bool(false)));
    rt.set_native_method(fonts, "clear", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(fonts, "forEach", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(fonts, "entries", |rt, _, _| Ok(JsVal::Object(rt.alloc_array(vec![]))));
    rt.set_native_method(fonts, "keys", |rt, _, _| Ok(JsVal::Object(rt.alloc_array(vec![]))));
    rt.set_native_method(fonts, "values", |rt, _, _| Ok(JsVal::Object(rt.alloc_array(vec![]))));
    event_target_stub(rt, fonts);
    let fonts_ready = rt.create_promise(PromiseState::Fulfilled(JsVal::Object(fonts)));
    rt.set_prop_raw(fonts, "ready", JsVal::Object(fonts_ready));
    rt.set_prop_raw(doc_obj, "fonts", JsVal::Object(fonts));
    // W3C Selection API (`window.getSelection()` / `Document.prototype.getSelection()`)
    let get_sel_fn = rt.alloc_native_fn("getSelection", crate::selection::window_get_selection);
    rt.set_global("getSelection", JsVal::Object(get_sel_fn));

    // Global `NodeFilter` constants
    let nf = rt.alloc_plain_obj();
    for (k, v) in [
        ("FILTER_ACCEPT", 1.0),
        ("FILTER_REJECT", 2.0),
        ("FILTER_SKIP", 3.0),
        ("SHOW_ALL", 0xFFFF_FFFFu32 as f64),
        ("SHOW_ELEMENT", 0x01 as f64),
        ("SHOW_ATTRIBUTE", 0x02 as f64),
        ("SHOW_TEXT", 0x04 as f64),
        ("SHOW_CDATA_SECTION", 0x08 as f64),
        ("SHOW_ENTITY_REFERENCE", 0x10 as f64),
        ("SHOW_ENTITY", 0x20 as f64),
        ("SHOW_PROCESSING_INSTRUCTION", 0x40 as f64),
        ("SHOW_COMMENT", 0x80 as f64),
        ("SHOW_DOCUMENT", 0x100 as f64),
        ("SHOW_DOCUMENT_TYPE", 0x200 as f64),
        ("SHOW_DOCUMENT_FRAGMENT", 0x400 as f64),
    ] {
        rt.set_prop_raw(nf, k, JsVal::Number(v));
    }
    rt.set_global("NodeFilter", JsVal::Object(nf));

    let impl_obj = create_dom_implementation(rt, doc_root);
    rt.set_hidden(doc_obj, "@@impl", JsVal::Object(impl_obj));

    rt.set_global("document", JsVal::Object(doc_obj));
}

fn write_insert_target(rt: &JsRuntime, sid: NodeId) -> Option<(NodeId, Option<NodeId>)> {
    let anchor = rt
        .write_cursors
        .get(&sid)
        .copied()
        .filter(|&c| rt.doc.nodes.get(c.0).and_then(|n| n.parent).is_some())
        .unwrap_or(sid);
    rt.doc
        .nodes
        .get(anchor.0)
        .and_then(|n| n.parent.map(|p| (p, n.next_sibling)))
}

fn advance_write_cursor(rt: &mut JsRuntime, sid: NodeId, last: NodeId) {
    let prev = rt.write_cursors.insert(sid, last);
    let to_advance = prev.unwrap_or(sid);
    for (&k, v) in &mut rt.write_cursors {
        if k != sid && *v == to_advance {
            *v = last;
        }
    }
}

pub(crate) fn is_blocking_written_classic_script(rt: &JsRuntime, nid: NodeId) -> bool {
    if !rt.scripting_enabled || !is_html_script(rt, nid) {
        return false;
    }
    if rt.doc.ancestors(nid).iter().any(|&a| {
        rt.doc
            .as_element(a)
            .is_some_and(|e| matches!(e.tag_name.as_str(), "noscript" | "template"))
    }) {
        return false;
    }
    let Some(el) = rt.doc.as_element(nid) else {
        return false;
    };
    let has_src = el.get_attr("src").is_some();
    if el.get_attr("nomodule").is_some()
        || (has_src && (el.get_attr("async").is_some() || el.get_attr("defer").is_some()))
    {
        return false;
    }
    classify_script_element(el) == ScriptBlockKind::Classic
}

pub(crate) fn run_inline_written_script(rt: &mut JsRuntime, target_realm: u16, nid: NodeId) {
    let code = rt.doc.child_text_content(nid);
    if code.is_empty() {
        rt.created_scripts.insert(nid);
        return;
    }
    rt.record_script_prepared(nid);
    let nonce = rt.doc.get_attribute(nid, "nonce");
    rt.with_realm(target_realm, |rt| {
        if !rt.script_can_execute_in_current_doc(nid) {
            return;
        }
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
        let saved = rt.push_current_script(Some(nid));
        let _ = rt.eval_script(&code);
        rt.pop_current_script(saved);
        rt.clear_write_cursor(nid);
    });
}

/// Parses markup written by `document.write()` from a parser script in the
/// context of the element the nodes are inserted into, so table parts stay
/// rows and cells where the script runs inside a table (Chrome 159).
fn write_markup_fragment(
    rt: &JsRuntime,
    html: &str,
    insert_target: Option<(NodeId, Option<NodeId>)>,
) -> ferrum_html::Document {
    let context_el = insert_target.and_then(|(parent, _)| rt.doc.as_element(parent).cloned());
    let context = match &context_el {
        Some(el) => ferrum_html::FragmentContext::element(el),
        None => ferrum_html::FragmentContext::new(Namespace::Html),
    };
    ferrum_html::parse_fragment_with_context(html, context)
}

pub(crate) fn insert_child_write(rt: &mut JsRuntime, doc_nid: NodeId, sid: NodeId, html: &str) {
    if html.is_empty() {
        return;
    }
    let insert_target = write_insert_target(rt, sid);
    let frag = write_markup_fragment(rt, html, insert_target);
    let mut inserted = Vec::new();
    for c in frag.children(frag.root()) {
        let imp = rt.doc.import_subtree(&frag, c);
        rt.doc.set_subtree_owner_doc(imp, doc_nid);
        if let Some((parent, after_ref)) = insert_target {
            rt.doc.insert_before(parent, imp, after_ref);
        } else {
            rt.doc.append_child(doc_nid, imp);
        }
        inserted.push(imp);
    }
    if let Some(&last) = inserted.last() {
        advance_write_cursor(rt, sid, last);
    }
    let realm_opt = rt.realms.active_realm_for_doc(doc_nid);
    let mut child_queued: Vec<(NodeId, bool)> = Vec::new();
    let mut blocking_seen =
        realm_opt.is_some_and(|r| crate::realms::child_has_blocking_parser_script(rt, r));
    for imp in inserted {
        let mut blocking_scripts = Vec::new();
        for nid in std::iter::once(imp).chain(rt.doc.descendant_ids(imp)) {
            if !is_script_element(rt, nid) {
                continue;
            }
            if is_blocking_written_classic_script(rt, nid) {
                blocking_scripts.push(nid);
            } else {
                rt.created_scripts.insert(nid);
            }
        }
        if let Some(realm) = realm_opt {
            rt.with_realm(realm, |rt| crate::components::upgrade_tree(rt, imp));
        }
        process_connected_nodes(rt, imp);
        if let Some(realm) = realm_opt
            && rt.realms.scripts_allowed(realm)
        {
            for nid in blocking_scripts {
                if let Some(raw_src) = rt.doc.get_attribute(nid, "src") {
                    rt.record_script_prepared(nid);
                    if raw_src.trim().is_empty() {
                        if blocking_seen
                            || crate::realms::child_has_blocking_parser_script(rt, realm)
                        {
                            blocking_seen = true;
                            child_queued.push((nid, true));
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
                        blocking_seen = true;
                        child_queued.push((nid, true));
                    }
                } else if blocking_seen
                    || crate::realms::child_has_blocking_parser_script(rt, realm)
                {
                    if rt.doc.child_text_content(nid).is_empty() {
                        rt.created_scripts.insert(nid);
                    } else {
                        rt.record_script_prepared(nid);
                        blocking_seen = true;
                        child_queued.push((nid, false));
                    }
                } else {
                    run_inline_written_script(rt, realm, nid);
                }
            }
        }
    }
    if let Some(realm) = realm_opt
        && !child_queued.is_empty()
        && rt.realms.scripts_allowed(realm)
    {
        crate::realms::queue_child_written_scripts(rt, realm, child_queued);
    }
    rt.dom_mutated = true;
}

/// True while the root document still holds nothing but comments, whitespace
/// and an empty `html`/`head`/`body` skeleton: the parser's "initial" state.
/// Ferrum materializes that skeleton for `about:blank` (Chrome has no
/// elements there until the first token), so the skeleton is accepted.
fn root_document_is_initial(rt: &JsRuntime, root: NodeId) -> bool {
    fn bare(rt: &JsRuntime, id: NodeId, depth: u32) -> bool {
        match &rt.doc.nodes[id.0].kind {
            NodeKind::Comment(_) => true,
            NodeKind::Text(text) => text.trim().is_empty(),
            NodeKind::Element(data) => {
                depth < 3
                    && matches!(data.tag_name.as_str(), "html" | "head" | "body")
                    && data.attributes.is_empty()
                    && rt.doc.children(id).iter().all(|&c| bare(rt, c, depth + 1))
            }
            _ => false,
        }
    }
    rt.doc.children(root).iter().all(|&c| bare(rt, c, 0))
}

pub(crate) fn insert_main_write(rt: &mut JsRuntime, html: &str) {
    if html.is_empty() {
        return;
    }
    // `parse_fragment` ignores DOCTYPE tokens, but `document.write()` on a
    // root blank document must let a leading DOCTYPE switch compat mode to
    // standards (Chrome model). Parse the full document once to detect it.
    let leading_doctype = crate::document_write::leading_doctype_from_html(html);
    // A written DOCTYPE is honoured only while the parser is still in its
    // "initial" state, or as the first write of a new stream on a document
    // that is not being parsed (Chrome then reopens the document
    // implicitly). A DOCTYPE written by a parser script into a document that
    // already has content, or after an earlier unclosed write, is ignored
    // (Chrome 159: `<body><script>document.write('<!doctype html>')` on a
    // no-doctype page keeps `BackCompat`). Checked before the fragment below
    // is inserted.
    let root = rt.doc.root();
    let parser_script = rt
        .current_script
        .is_some_and(|sid| rt.doc.nodes[sid.0].owner_doc == root);
    let accepts_doctype = leading_doctype.is_some() && {
        let has_doctype = rt
            .doc
            .children(root)
            .iter()
            .any(|&c| matches!(rt.doc.nodes[c.0].kind, NodeKind::Doctype(_)));
        !has_doctype
            && (root_document_is_initial(rt, root)
                || (!parser_script && !rt.doc.is_write_stream_open(root)))
    };
    let active_sid = rt.current_script;
    let insert_target = active_sid.and_then(|sid| write_insert_target(rt, sid));
    let frag = write_markup_fragment(rt, html, insert_target);
    let mut inserted = Vec::new();
    for c in frag.children(frag.root()) {
        let imp = rt.doc.import_subtree(&frag, c);
        if let Some((parent, after_ref)) = insert_target {
            rt.doc.insert_before(parent, imp, after_ref);
        } else {
            let target = rt.doc.body().unwrap_or_else(|| rt.doc.root());
            rt.doc.append_child(target, imp);
        }
        inserted.push(imp);
    }
    if let (Some(sid), Some(&last)) = (active_sid, inserted.last()) {
        advance_write_cursor(rt, sid, last);
    }
    if let (Some(dt), true) = (leading_doctype, accepts_doctype) {
        let dt_id = rt.doc.alloc_node(NodeKind::Doctype(Box::new(dt)));
        rt.doc.nodes[dt_id.0].owner_doc = root;
        let first = rt.doc.children(root).into_iter().next();
        rt.doc.insert_before(root, dt_id, first);
    }
    // A write outside the parser opens an implicit stream: later writes of
    // the same stream can no longer bring a DOCTYPE, exactly as in Chrome.
    if !parser_script {
        rt.doc.set_write_stream_open(root, true);
    }
    activate_written_root_nodes(rt, inserted);
    rt.dom_mutated = true;
}

/// Connects nodes written into the root document: custom-element upgrades,
/// connection callbacks and the scripts they carry. External and deferred
/// inline scripts are queued as parser-inserted; an inline script runs at
/// once when nothing is queued ahead of it. Used by `document.write()` and by
/// `document.close()` on a reopened root document.
pub(crate) fn activate_written_root_nodes(rt: &mut JsRuntime, inserted: Vec<NodeId>) {
    for imp in inserted {
        let mut blocking_scripts = Vec::new();
        for nid in std::iter::once(imp).chain(rt.doc.descendant_ids(imp)) {
            if !is_script_element(rt, nid) {
                continue;
            }
            if is_blocking_written_classic_script(rt, nid) {
                blocking_scripts.push(nid);
            } else {
                rt.created_scripts.insert(nid);
            }
        }
        crate::components::upgrade_tree(rt, imp);
        process_connected_nodes(rt, imp);
        for nid in blocking_scripts {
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
                    continue;
                }
                if let Ok(url) = rt.document_base_url.join(src) {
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
                        continue;
                    }
                    if rt.written_scripts.len() < 128 {
                        let req =
                            rt.element_request(nid, url, ferrum_net::ResourceKind::Script, true);
                        rt.written_scripts
                            .push_back(crate::vm::PendingWrittenScript::External {
                                node: nid,
                                request: req,
                            });
                    }
                } else {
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
            } else if !rt.written_scripts.is_empty() {
                let code = rt.doc.child_text_content(nid);
                if code.is_empty() {
                    rt.created_scripts.insert(nid);
                    continue;
                }
                rt.record_script_prepared(nid);
                let nonce = rt.doc.get_attribute(nid, "nonce");
                let Ok(code) = crate::trusted::prepare(rt, nid, code) else {
                    continue;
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
                    continue;
                }
                if rt.written_scripts.len() < 128 {
                    rt.written_scripts
                        .push_back(crate::vm::PendingWrittenScript::Inline { node: nid, code });
                }
            } else {
                run_inline_written_script(rt, 0, nid);
            }
        }
    }
}

fn require_document_this(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    unwrap_dom_node(rt, this)
        .filter(|&id| matches!(rt.doc.nodes[id.0].kind, NodeKind::Document))
        .ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))
}

pub(crate) fn install_document_prototype_methods(
    rt: &mut JsRuntime,
    doc_proto: ObjId,
    el_proto: ObjId,
) {
    rt.set_native_method(doc_proto, "getSelection", crate::selection::document_get_selection);
    rt.set_native_method(doc_proto, "getElementById", selectors::get_by_id);
    rt.set_native_method(doc_proto, "getElementsByName", |rt, this, args| {
        let root = require_document_this(rt, &this)?;
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let name = rt.checked_text(arg0)?.to_string();
        Ok(lists::create(rt, root, Source::Name(name)))
    });
    for proto in [doc_proto, el_proto] {
        rt.set_native_method(proto, "getElementsByTagName", |rt, this, args| {
            let Some(root) = unwrap_dom_node(rt, &this).filter(|&id| {
                matches!(
                    rt.doc.nodes[id.0].kind,
                    NodeKind::Document | NodeKind::Element(_)
                )
            }) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str("TypeError: 1 argument required"));
            };
            let tag = rt.checked_text(arg0)?.to_string();
            Ok(lists::create(rt, root, Source::Tag(tag)))
        });
        rt.set_native_method(proto, "getElementsByTagNameNS", |rt, this, args| {
            let Some(root) = unwrap_dom_node(rt, &this).filter(|&id| {
                matches!(
                    rt.doc.nodes[id.0].kind,
                    NodeKind::Document | NodeKind::Element(_)
                )
            }) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            if args.len() < 2 {
                return Err(rt.throw_str("TypeError: 2 arguments required"));
            }
            let ns_opt = match args.first() {
                None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
                Some(v) => {
                    let s = rt.checked_text(v)?.to_string();
                    if s.is_empty() { None } else { Some(s) }
                }
            };
            let local = rt.checked_text(&args[1])?.to_string();
            Ok(lists::create(rt, root, Source::TagNs(ns_opt, local)))
        });
        rt.set_native_method(proto, "getElementsByClassName", |rt, this, args| {
            let Some(root) = unwrap_dom_node(rt, &this).filter(|&id| {
                matches!(
                    rt.doc.nodes[id.0].kind,
                    NodeKind::Document | NodeKind::Element(_)
                )
            }) else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            let Some(arg0) = args.first() else {
                return Err(rt.throw_str("TypeError: 1 argument required"));
            };
            let cls = rt.checked_text(arg0)?.to_string();
            Ok(lists::create(rt, root, Source::Class(cls)))
        });
    }
    rt.set_native_method(doc_proto, "createElement", |rt, this, args| {
        let owner = require_document_this(rt, &this)?;
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let raw_local = rt.checked_text(arg0)?;
        if !is_valid_element_local_name(&raw_local) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let is_html = rt.doc.is_html_doc(owner);
        let local: std::borrow::Cow<'_, str> = if is_html {
            std::borrow::Cow::Owned(raw_local.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(&raw_local)
        };
        let ns_uri = if is_html || rt.doc.doc_content_type(owner) == "application/xhtml+xml" {
            Some("http://www.w3.org/1999/xhtml")
        } else {
            None
        };
        let nid = rt.doc.create_element_local(ns_uri, &local, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = owner;
        if is_script_element(rt, nid) {
            rt.created_scripts.insert(nid);
            if is_html_script(rt, nid) {
                rt.force_async_scripts.insert(nid);
            }
        }
        crate::components::created(rt, nid, args.get(1))
    });
    rt.set_native_method(doc_proto, "createElementNS", |rt, this, args| {
        let owner = require_document_this(rt, &this)?;
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.checked_text(v)?.to_string();
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let qname = rt.checked_text(&args[1])?.to_string();
        validate_and_extract_element_qname(rt, ns_opt.as_deref(), &qname)?;
        let nid = rt.doc.create_element_ns(ns_opt.as_deref(), &qname, Vec::new());
        rt.doc.nodes[nid.0].owner_doc = owner;
        if is_script_element(rt, nid) {
            rt.created_scripts.insert(nid);
            if is_html_script(rt, nid) {
                rt.force_async_scripts.insert(nid);
            }
        }
        crate::components::created(rt, nid, args.get(2))
    });
    rt.set_native_method(doc_proto, "createTextNode", |rt, this, args| {
        let owner = require_document_this(rt, &this)?;
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let txt = rt.checked_text(arg0)?;
        let nid = rt.doc.create_text(&txt);
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_proto, "createComment", |rt, this, args| {
        let owner = require_document_this(rt, &this)?;
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let txt = rt.checked_text(arg0)?;
        let nid = rt.doc.create_comment(&txt);
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_proto, "createCDATASection", |rt, this, args| {
        let owner = require_document_this(rt, &this)?;
        let Some(arg0) = args.first() else {
            return Err(rt.throw_str("TypeError: 1 argument required"));
        };
        let data = rt.checked_text(arg0)?;
        if rt.doc.is_html_doc(owner) {
            return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
        }
        if data.contains("]]>") {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let nid = rt.doc.create_cdata_section(&data);
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_proto, "createProcessingInstruction", |rt, this, args| {
        let owner = require_document_this(rt, &this)?;
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let target = rt.checked_text(&args[0])?;
        let data = rt.checked_text(&args[1])?;
        if !is_valid_xml_name(&target) || data.contains("?>") {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let nid = rt.doc.create_processing_instruction(&target, &data);
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_proto, "createDocumentFragment", |rt, this, _| {
        let owner = require_document_this(rt, &this)?;
        let nid = rt.doc.create_fragment();
        rt.doc.nodes[nid.0].owner_doc = owner;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(doc_proto, "createNodeIterator", |rt, this, args| {
        let _ = require_document_this(rt, &this)?;
        crate::dom_traversal_range::create_node_iterator(rt, args)
    });
    rt.set_native_method(doc_proto, "createTreeWalker", |rt, this, args| {
        let _ = require_document_this(rt, &this)?;
        crate::dom_traversal_range::create_tree_walker(rt, args)
    });
    rt.set_native_method(doc_proto, "createRange", |rt, this, _| {
        let root = require_document_this(rt, &this)?;
        Ok(crate::dom_traversal_range::create_range(rt, root))
    });
    rt.set_native_method(doc_proto, "createEvent", |rt, this, args| {
        let _ = require_document_this(rt, &this)?;
        Ok(crate::events::legacy_event(rt, args))
    });
    rt.set_native_method(doc_proto, "hasFocus", |rt, this, _| {
        let doc_nid = require_document_this(rt, &this)?;
        let active = crate::realms::document_has_focus(rt, doc_nid);
        Ok(JsVal::Bool(active))
    });
    rt.set_native_method(doc_proto, "write", |rt, this, args| {
        let doc_nid = require_document_this(rt, &this)?;
        if !rt.doc.is_html_doc(doc_nid) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        let html = crate::trusted::document_write(rt, args, "Document write")?;
        crate::document_write::write_markup(rt, doc_nid, &html);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(doc_proto, "writeln", |rt, this, args| {
        let doc_nid = require_document_this(rt, &this)?;
        if !rt.doc.is_html_doc(doc_nid) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        let mut html = crate::trusted::document_write(rt, args, "Document writeln")?;
        html.push('\n');
        crate::document_write::write_markup(rt, doc_nid, &html);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(doc_proto, "open", |rt, this, _| {
        let doc_nid = require_document_this(rt, &this)?;
        if !rt.doc.is_html_doc(doc_nid) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        if crate::document_write::open_document(rt, doc_nid) {
            rt.dom_mutated = true;
        }
        Ok(this)
    });
    rt.set_native_method(doc_proto, "close", |rt, this, _| {
        let doc_nid = require_document_this(rt, &this)?;
        if !rt.doc.is_html_doc(doc_nid) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        crate::document_write::close_document(rt, doc_nid);
        Ok(JsVal::Undefined)
    });
}

fn create_dom_implementation(rt: &mut JsRuntime, assoc_doc: NodeId) -> ObjId {
    // Associate the implementation with its document's DOM wrapper rather than
    // a bare number so GC traces the edge `implementation -> document` and a
    // detached sub-document cannot be finalized while its implementation lives.
    let assoc_ref = wrap_dom_node(rt, assoc_doc);
    let impl_obj = rt.alloc_plain_obj();
    rt.set_hidden(impl_obj, "@@doc", assoc_ref);
    rt.set_native_method(impl_obj, "hasFeature", |_, _, _| Ok(JsVal::Bool(true)));
    rt.set_native_method(impl_obj, "createDocumentType", |rt, this, args| {
        if args.len() < 3 {
            return Err(rt.throw_str("TypeError: 3 arguments required"));
        }
        let owner_doc = match this {
            JsVal::Object(o) => rt
                .get_hidden(o, "@@doc")
                .and_then(|v| unwrap_dom_node(rt, &v))
                .filter(|&d| {
                    rt.doc.contains(d)
                        && matches!(rt.doc.nodes.get(d.0).map(|n| &n.kind), Some(NodeKind::Document))
                })
                .unwrap_or_else(|| rt.current_doc_root()),
            _ => return Err(rt.throw_str("TypeError: Illegal invocation")),
        };
        let qname = rt.checked_text(&args[0])?.to_string();
        let public_id = rt.checked_text(&args[1])?.to_string();
        let system_id = rt.checked_text(&args[2])?.to_string();
        if !is_valid_doctype_name(&qname) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        let nid = rt.doc.alloc_node(NodeKind::Doctype(Box::new(
            ferrum_html::DoctypeData {
                name: qname,
                public_id,
                system_id,
                force_quirks: false,
            },
        )));
        rt.doc.nodes[nid.0].owner_doc = owner_doc;
        Ok(wrap_dom_node(rt, nid))
    });
    rt.set_native_method(impl_obj, "createDocument", |rt, _, args| {
        if args.len() < 2 {
            return Err(rt.throw_str("TypeError: 2 arguments required"));
        }
        let ns_opt = match args.first() {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(v) => {
                let s = rt.checked_text(v)?.to_string();
                if s.is_empty() { None } else { Some(s) }
            }
        };
        let qname = match args.get(1) {
            None | Some(JsVal::Null) => String::new(),
            Some(v) => rt.checked_text(v)?.to_string(),
        };
        let dt_nid = match args.get(2) {
            None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
            Some(dt_val) => match unwrap_dom_node(rt, dt_val) {
                Some(id) if matches!(rt.doc.nodes[id.0].kind, NodeKind::Doctype(_)) => Some(id),
                _ => return Err(rt.throw_str("TypeError: parameter 3 is not of type 'DocumentType'")),
            },
        };
        if !qname.is_empty() {
            validate_and_extract_element_qname(rt, ns_opt.as_deref(), &qname)?;
        }
        let content_type = match ns_opt.as_deref() {
            Some("http://www.w3.org/1999/xhtml") => "application/xhtml+xml",
            Some("http://www.w3.org/2000/svg") => "image/svg+xml",
            _ => "application/xml",
        };
        let sub_doc = rt.doc.alloc_node(NodeKind::Document);
        rt.doc.set_doc_meta(
            sub_doc,
            content_type,
            "about:blank",
            false,
            ferrum_html::DocWrapperKind::XmlDocument,
        );
        if let Some(dt_id) = dt_nid {
            if rt.doc.nodes[dt_id.0].parent.is_some() {
                crate::dom_traversal_range::notify_dom_pre_remove(rt, dt_id);
                rt.doc.detach(dt_id);
            }
            rt.doc.nodes[dt_id.0].owner_doc = sub_doc;
            rt.doc.append_child(sub_doc, dt_id);
        }
        if !qname.is_empty() {
            let root_el = rt.doc.create_element_ns(ns_opt.as_deref(), &qname, Vec::new());
            rt.doc.nodes[root_el.0].owner_doc = sub_doc;
            rt.doc.append_child(sub_doc, root_el);
        }
        Ok(wrap_sub_document(rt, sub_doc))
    });
    rt.set_native_method(impl_obj, "createHTMLDocument", |rt, _, args| {
        let title_opt = match args.first() {
            None | Some(JsVal::Undefined) => None,
            Some(v) => Some(rt.checked_text(v)?.to_string()),
        };
        let sub_doc = create_html_implementation_doc(rt, title_opt.as_deref());
        Ok(wrap_sub_document(rt, sub_doc))
    });
    impl_obj
}

fn create_html_implementation_doc(rt: &mut JsRuntime, title: Option<&str>) -> NodeId {
    let sub_doc = rt.doc.alloc_node(NodeKind::Document);
    rt.doc.set_doc_meta(
        sub_doc,
        "text/html",
        "about:blank",
        true,
        ferrum_html::DocWrapperKind::HtmlDocument,
    );
    let dt = rt.doc.alloc_node(NodeKind::Doctype(Box::new(
        ferrum_html::DoctypeData {
            name: String::from("html"),
            ..Default::default()
        },
    )));
    let html = rt.doc.create_element("html", Namespace::Html, Vec::new());
    let head = rt.doc.create_element("head", Namespace::Html, Vec::new());
    if let Some(t) = title {
        let t_el = rt.doc.create_element("title", Namespace::Html, Vec::new());
        let tn = rt.doc.create_text(t);
        rt.doc.append_child(t_el, tn);
        rt.doc.append_child(head, t_el);
    }
    let body = rt.doc.create_element("body", Namespace::Html, Vec::new());
    rt.doc.append_child(html, head);
    rt.doc.append_child(html, body);
    rt.doc.append_child(sub_doc, dt);
    rt.doc.append_child(sub_doc, html);
    rt.doc.set_subtree_owner_doc(sub_doc, sub_doc);
    // No browsing context: scripting is off, as in Chrome.
    rt.doc.set_scripting_off(sub_doc);
    sub_doc
}

/// WHATWG DOM §4.5 `valid element local name`.
pub(crate) fn is_valid_element_local_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        chars.all(|c| !matches!(c, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | '>'))
    } else if first == ':' || first == '_' || (first as u32) >= 0x80 {
        chars.all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_') || (c as u32) >= 0x80
        })
    } else {
        false
    }
}

/// WHATWG DOM §4.5 `valid doctype name`.
pub(crate) fn is_valid_doctype_name(name: &str) -> bool {
    name.chars()
        .all(|c| !matches!(c, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '>'))
}

fn is_xml_name_start_char(c: char) -> bool {
    let u = c as u32;
    c == ':'
        || c == '_'
        || c.is_ascii_alphabetic()
        || (0xC0..=0xD6).contains(&u)
        || (0xD8..=0xF6).contains(&u)
        || (0xF8..=0x2FF).contains(&u)
        || (0x370..=0x37D).contains(&u)
        || (0x37F..=0x1FFF).contains(&u)
        || (0x200C..=0x200D).contains(&u)
        || (0x2070..=0x218F).contains(&u)
        || (0x2C00..=0x2FEF).contains(&u)
        || (0x3001..=0xD7FF).contains(&u)
        || (0xF900..=0xFDCF).contains(&u)
        || (0xFDF0..=0xFFFD).contains(&u)
        || (0x10000..=0xEFFFF).contains(&u)
}

fn is_xml_name_char(c: char) -> bool {
    let u = c as u32;
    is_xml_name_start_char(c)
        || c == '-'
        || c == '.'
        || c.is_ascii_digit()
        || u == 0xB7
        || (0x0300..=0x036F).contains(&u)
        || (0x203F..=0x2040).contains(&u)
}

/// XML 1.0 Fifth Edition `Name` production (used for `ProcessingInstruction` target).
pub(crate) fn is_valid_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_xml_name_start_char(first) && chars.all(is_xml_name_char)
}

/// WHATWG DOM §4.5 `validate and extract` for element qualified names.
pub(crate) fn validate_and_extract_element_qname<'a>(
    rt: &mut JsRuntime,
    ns_uri: Option<&str>,
    qname: &'a str,
) -> Result<(Option<&'a str>, &'a str), JsVal> {
    let (prefix, local) = if let Some((p, l)) = qname.split_once(':') {
        if !crate::attributes::is_valid_ns_prefix(p) || !is_valid_element_local_name(l) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        (Some(p), l)
    } else {
        if !is_valid_element_local_name(qname) {
            return Err(throw_dom_exception(rt, 5, "INVALID_CHARACTER_ERR"));
        }
        (None, qname)
    };
    if ns_uri.is_none() && prefix.is_some() {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if prefix == Some("xml") && ns_uri != Some("http://www.w3.org/XML/1998/namespace") {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if (qname == "xmlns" || prefix == Some("xmlns"))
        && ns_uri != Some("http://www.w3.org/2000/xmlns/")
    {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    if ns_uri == Some("http://www.w3.org/2000/xmlns/")
        && qname != "xmlns"
        && prefix != Some("xmlns")
    {
        return Err(throw_dom_exception(rt, 14, "NAMESPACE_ERR"));
    }
    Ok((prefix, local))
}

fn attach_dom_exception_constants(rt: &mut JsRuntime, obj: ObjId) {
    for (cname, cval) in [
        ("INDEX_SIZE_ERR", 1.0),
        ("DOMSTRING_SIZE_ERR", 2.0),
        ("HIERARCHY_REQUEST_ERR", 3.0),
        ("WRONG_DOCUMENT_ERR", 4.0),
        ("INVALID_CHARACTER_ERR", 5.0),
        ("NO_DATA_ALLOWED_ERR", 6.0),
        ("NO_MODIFICATION_ALLOWED_ERR", 7.0),
        ("NOT_FOUND_ERR", 8.0),
        ("NOT_SUPPORTED_ERR", 9.0),
        ("INUSE_ATTRIBUTE_ERR", 10.0),
        ("INVALID_STATE_ERR", 11.0),
        ("SYNTAX_ERR", 12.0),
        ("INVALID_MODIFICATION_ERR", 13.0),
        ("NAMESPACE_ERR", 14.0),
        ("INVALID_ACCESS_ERR", 15.0),
        ("VALIDATION_ERR", 16.0),
        ("TYPE_MISMATCH_ERR", 17.0),
        ("SECURITY_ERR", 18.0),
        ("NETWORK_ERR", 19.0),
        ("ABORT_ERR", 20.0),
        ("URL_MISMATCH_ERR", 21.0),
        ("QUOTA_EXCEEDED_ERR", 22.0),
        ("TIMEOUT_ERR", 23.0),
        ("DATA_CLONE_ERR", 25.0),
        ("BAD_BOUNDARYPOINTS_ERR", 1.0),
        ("INVALID_NODE_TYPE_ERR", 24.0),
    ] {
        rt.set_prop_raw(obj, cname, JsVal::Number(cval));
    }
}

pub(crate) fn throw_dom_exception(rt: &mut JsRuntime, code: u16, name: &str) -> JsVal {
    crate::errors::dom(rt, name, name, Some(code))
}

/// Clears checkedness of the currently checked peer radios in the same
/// group/form owner and marks only those actually cleared peers dirty, matching
/// Chrome 159 (Blink `RadioButtonGroup::UpdateCheckedState`): already-unchecked
/// clean peers stay clean so subsequent `defaultChecked` writes still apply.
fn clear_radio_group_peers(rt: &mut JsRuntime, nid: NodeId, radio_name: &str) {
    if radio_name.is_empty() {
        return;
    }
    // Scope radio group to its form owner within the same tree (document/shadow/detached subtree).
    let form_owner = crate::forms::owner(&rt.doc, nid);
    let root_scope = rt.doc.tree_root(nid);
    let peers: Vec<NodeId> = rt
        .doc
        .descendants(root_scope)
        .into_iter()
        .filter(|&other| {
            if other == nid {
                return false;
            }
            let Some(oel) = rt.doc.as_element(other) else {
                return false;
            };
            if oel.tag_name != "input"
                || !oel
                    .get_attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                || oel.get_attr("name") != Some(radio_name)
            {
                return false;
            }
            crate::forms::owner(&rt.doc, other) == form_owner
        })
        .collect();
    for peer in peers {
        let mut cleared = false;
        if let Some(pel) = rt.doc.as_element_mut(peer)
            && pel.checked
        {
            pel.checked = false;
            pel.dirty_checked = true;
            cleared = true;
        }
        if cleared {
            rt.doc.mark_tree_mutated(peer);
        }
    }
}

pub(crate) fn set_input_checked_state(rt: &mut JsRuntime, nid: NodeId, checked: bool) {
    let (is_radio, radio_name) = match rt.doc.as_element(nid) {
        Some(el) => (
            el.tag_name == "input"
                && el
                    .get_attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("radio")),
            el.get_attr("name").unwrap_or("").to_owned(),
        ),
        None => return,
    };
    if let Some(el) = rt.doc.as_element_mut(nid) {
        el.checked = checked;
        el.dirty_checked = true;
    }
    rt.doc.mark_tree_mutated(nid);
    if is_radio && checked {
        clear_radio_group_peers(rt, nid, &radio_name);
    }
}

pub(crate) fn compute_element_style_for_js(
    rt: &mut JsRuntime,
    nid: NodeId,
) -> Option<ferrum_css::ComputedStyle> {
    if let Some(style) = rt.view.styles.get(&nid) {
        return Some(style.clone());
    }
    let owner = rt.doc.nodes.get(nid.0)?.owner_doc;
    if owner != rt.doc.root() && rt.realms.connected_realm_for_node(&rt.doc, nid).is_some() {
        rt.flush_element_layout(nid);
        if let Some(style) = rt.view.styles.get(&nid) {
            return Some(style.clone());
        }
    }
    if owner == rt.doc.root() {
        if rt.doc.composed_root(nid) != rt.doc.root() {
            return None;
        }
        let focused = rt.focused_node_in_main_realm();
        rt.view.sources.interaction.focused = focused;
        if !rt.pending_layout() && rt.view.cascade.has_viewport() {
            let key = (rt.doc.visual_generation, focused);
            if rt.view.fallback_key != Some(key) {
                rt.view.fallback_styles.clear();
                rt.view.fallback_key = Some(key);
            }
            if let Some(cached) = rt.view.fallback_styles.get(&nid) {
                return Some(cached.clone());
            }
            let computed = rt.view.cascade.compute_one_with_current(
                &rt.doc,
                nid,
                &rt.view.sources.interaction,
                &rt.view.styles,
            );
            if let Some(ref st) = computed
                && rt.view.fallback_styles.len() < 512
            {
                rt.view.fallback_styles.insert(nid, st.clone());
            }
            return computed;
        }
        let vp = ferrum_css::MediaViewport {
            width: rt.viewport_size.0.max(120.),
            height: rt.viewport_size.1.max(120.),
            dark_mode: rt.dark_mode,
            reduced_motion: rt.reduced_motion,
        };
        let sheets =
            rt.view
                .sources
                .collect_at(&rt.doc, rt.scripting_enabled, rt.csp.as_ref(), vp);
        let empty = std::collections::HashMap::new();
        return rt.view.cascade.compute_one(
            &rt.doc,
            nid,
            &sheets,
            vp,
            &rt.view.sources.interaction,
            &empty,
        );
    }
    let mut owner_root = nid;
    while let Some(p) = rt.doc.nodes[owner_root.0].parent {
        owner_root = p;
    }
    let mut sheets = Vec::new();
    for id in rt.doc.descendants(owner_root) {
        if rt
            .doc
            .ancestors(id)
            .into_iter()
            .any(|a| rt.doc.as_element(a).is_some_and(|ae| matches!(ae.tag_name.as_str(), "noscript" | "template")))
        {
            continue;
        }
        if let Some(el) = rt.doc.as_element(id)
            && el.tag_name == "style"
        {
            let css = rt.doc.text_content(id);
            if !css.trim().is_empty() {
                sheets.push(ferrum_css::parse_stylesheet(&css));
            }
        }
    }
    for (style_nid, scope) in rt.doc.adopted_stylesheets_in(owner_root) {
        let css = rt.doc.text_content(style_nid);
        if !css.trim().is_empty() {
            let mut sheet = ferrum_css::parse_stylesheet(&css);
            sheet.scope = scope;
            sheets.push(sheet);
        }
    }
    if let Some(child_realm) = rt.realms.active_realm_for_doc(owner_root) {
        for (_, ext) in rt.realms.external_stylesheets_for(child_realm) {
            sheets.push(ext.as_ref().clone());
        }
    }
    let (mut vp_w, mut vp_h) = (rt.viewport_size.0, rt.viewport_size.1);
    if owner_root != rt.doc.root()
        && let Some((&iframe_nid, _)) = rt
            .iframe_docs
            .iter()
            .find(|&(_, &doc_id)| doc_id == owner_root)
    {
        if let Some(ist) = rt.view.styles.get(&iframe_nid) {
            vp_w = ist.width.resolve(rt.viewport_size.0).unwrap_or(300.0);
            vp_h = ist.height.resolve(rt.viewport_size.1).unwrap_or(150.0);
        } else {
            let mut main_sheets = Vec::new();
            for id in rt.doc.descendants(rt.doc.root()) {
                if let Some(el) = rt.doc.as_element(id)
                    && el.tag_name == "style"
                {
                    let css = rt.doc.text_content(id);
                    if !css.trim().is_empty() {
                        main_sheets.push(ferrum_css::parse_stylesheet(&css));
                    }
                }
            }
            let main_vp = ferrum_css::MediaViewport {
                width: rt.viewport_size.0,
                height: rt.viewport_size.1,
                dark_mode: rt.dark_mode,
                reduced_motion: rt.reduced_motion,
            };
            if let Some(ist) = ferrum_css::style::compute_element_style_from_root(
                &rt.doc,
                rt.doc.root(),
                iframe_nid,
                &main_sheets,
                main_vp,
                &ferrum_css::InteractionState::default(),
            ) {
                vp_w = ist.width.resolve(rt.viewport_size.0).unwrap_or(300.0);
                vp_h = ist.height.resolve(rt.viewport_size.1).unwrap_or(150.0);
            }
        }
    }
    let vp = ferrum_css::MediaViewport {
        width: vp_w,
        height: vp_h,
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    };
    ferrum_css::style::compute_element_style_from_root(
        &rt.doc,
        owner_root,
        nid,
        &sheets,
        vp,
        &ferrum_css::InteractionState::default(),
    )
}

fn svg_text_char_positions(rt: &mut JsRuntime, nid: NodeId) -> Option<Vec<(f32, f32)>> {
    let mut svg_root: Option<NodeId> = None;
    let mut cur = Some(nid);
    for _ in 0..64 {
        let Some(id) = cur else { break };
        if let Some(el) = rt.doc.as_element(id)
            && el.namespace == Namespace::Svg
            && el.tag_name == "svg"
        {
            svg_root = Some(id);
        }
        cur = rt.doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    let svg_root = svg_root?;
    if rt.pending_layout() || !rt.view.styles.contains_key(&svg_root) {
        rt.flush_element_layout(svg_root);
    }
    let vp = rt
        .node_bounds
        .get(&svg_root)
        .map(|r| (r.2, r.3))
        .filter(|&(w, h)| w > 0.0 && h > 0.0)
        .unwrap_or(rt.viewport_size);
    if rt.view.styles.contains_key(&svg_root) {
        return ferrum_image::svg::InlineSvg::new(&rt.doc, &rt.view.styles)
            .with_sprites(Some(&rt.view.svg_sprites))
            .text_char_positions(nid, vp);
    }
    let media_vp = ferrum_css::MediaViewport {
        width: rt.viewport_size.0.max(120.),
        height: rt.viewport_size.1.max(120.),
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    };
    let sheets = rt
        .view
        .sources
        .collect_at(&rt.doc, rt.scripting_enabled, rt.csp.as_ref(), media_vp);
    let owned_sheets: Vec<ferrum_css::Stylesheet> =
        sheets.iter().map(|s| s.as_ref().clone()).collect();
    let fresh = ferrum_css::compute_styles(
        &rt.doc,
        &owned_sheets,
        media_vp,
        &rt.view.sources.interaction,
    );
    ferrum_image::svg::InlineSvg::new(&rt.doc, &fresh)
        .with_sprites(Some(&rt.view.svg_sprites))
        .text_char_positions(nid, vp)
}

fn create_svg_animated_length(rt: &mut JsRuntime, val: f64) -> JsVal {
    let base = rt.alloc_plain_obj();
    rt.set_prop_raw(base, "value", JsVal::Number(val));
    rt.set_prop_raw(base, "valueInSpecifiedUnits", JsVal::Number(val));
    rt.set_prop_raw(base, "unitType", JsVal::Number(1.0));
    let anim = rt.alloc_plain_obj();
    rt.set_prop_raw(anim, "value", JsVal::Number(val));
    rt.set_prop_raw(anim, "valueInSpecifiedUnits", JsVal::Number(val));
    rt.set_prop_raw(anim, "unitType", JsVal::Number(1.0));
    let wrap = rt.alloc_plain_obj();
    rt.set_prop_raw(wrap, "baseVal", JsVal::Object(base));
    rt.set_prop_raw(wrap, "animVal", JsVal::Object(anim));
    JsVal::Object(wrap)
}

fn push_css_rule_block(blocks: &mut Vec<String>, seg: &str) {
    if seg.is_empty() {
        return;
    }
    if seg.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("@property"))
        && ferrum_css::parser::parse_property_rule_text(seg).is_none()
    {
        return;
    }
    blocks.push(seg.to_owned());
}

fn split_css_rule_blocks(css: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let bytes = css.as_bytes();
    let mut i = 0;
    let mut start = 0;
    let mut depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'\\' => {
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'"' | b'\'' => in_str = Some(b),
            b'(' | b'[' => paren_depth += 1,
            b')' | b']' => paren_depth = paren_depth.saturating_sub(1),
            b'{' if paren_depth == 0 => depth += 1,
            b'}' if paren_depth == 0 => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        let seg = css[start..=i].trim();
                        push_css_rule_block(&mut blocks, seg);
                        start = i + 1;
                    }
                }
            }
            b';' if depth == 0 && paren_depth == 0 => {
                let seg = css[start..=i].trim();
                push_css_rule_block(&mut blocks, seg);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    blocks
}

pub(crate) fn stylesheet_node(rt: &mut JsRuntime, this: JsVal) -> Result<NodeId, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::CssStyleSheet(node) = rt.heap[id.0].kind
    {
        return Ok(node);
    }
    Err(rt.throw_str("TypeError: expected CSSStyleSheet"))
}

pub(crate) fn create_constructed_stylesheet(rt: &mut JsRuntime) -> JsVal {
    let style_nid = rt.doc.create_element("style", Namespace::Html, Vec::new());
    rt.doc.nodes[style_nid.0].owner_doc = rt.current_doc_root();
    let sh = rt.alloc_obj(
        Some(rt.dom_interfaces["CSSStyleSheet"]),
        ObjectKind::CssStyleSheet(style_nid),
    );
    rt.style_sheets.insert(style_nid, sh);
    rt.set_prop_raw(sh, "ownerNode", JsVal::Null);
    rt.set_prop_raw(sh, "href", JsVal::Null);
    let rule_list = rt.alloc_obj(Some(rt.object_proto), ObjectKind::CssRuleList(style_nid));
    rt.set_prop_raw(sh, "cssRules", JsVal::Object(rule_list));
    rt.set_prop_raw(sh, "rules", JsVal::Object(rule_list));
    JsVal::Object(sh)
}

pub(crate) fn create_stylesheet_obj_pub(rt: &mut JsRuntime, style_nid: NodeId) -> JsVal {
    create_stylesheet_obj(rt, style_nid)
}

pub(crate) fn stylesheet_insert_rule(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let snid = stylesheet_node(rt, this)?;
    let rule_txt = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
    let Some(canonical_rule) =
        ferrum_css::parser::validate_and_canonicalize_inserted_rule(&rule_txt)
    else {
        return Err(throw_dom_exception(rt, 12, "SyntaxError"));
    };
    let idx = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
    let cur = rt.doc.text_content(snid);
    let mut blocks = split_css_rule_blocks(&cur);
    if idx > blocks.len() {
        return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
    }
    if canonical_rule
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("@import"))
    {
        let valid_prefix = blocks[..idx].iter().all(|prev| {
            let stripped = ferrum_css::parser::strip_css_comments(prev);
            let p = stripped.trim().to_ascii_lowercase();
            p.is_empty()
                || (p.ends_with(';')
                    && (p.starts_with("@charset")
                        || p.starts_with("@import")
                        || p.starts_with("@layer")))
        });
        if !valid_prefix {
            return Err(throw_dom_exception(rt, 3, "HierarchyRequestError"));
        }
    }
    blocks.insert(idx, canonical_rule);
    crate::realms::detach_children(rt, snid);
    rt.doc.set_text_content(snid, &blocks.join("\n"));
    rt.doc.mark_dirty();
    rt.dom_mutated = true;
    Ok(JsVal::Number(idx as f64))
}

pub(crate) fn stylesheet_delete_rule(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let snid = stylesheet_node(rt, this)?;
    let idx = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
    let cur = rt.doc.text_content(snid);
    let mut blocks = split_css_rule_blocks(&cur);
    if idx >= blocks.len() {
        return Err(throw_dom_exception(rt, 1, "INDEX_SIZE_ERR"));
    }
    blocks.remove(idx);
    crate::realms::detach_children(rt, snid);
    rt.doc.set_text_content(snid, &blocks.join("\n"));
    rt.doc.mark_dirty();
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}

pub(crate) fn stylesheet_replace_sync(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let snid = stylesheet_node(rt, this)?;
    let css = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
    crate::realms::detach_children(rt, snid);
    rt.doc.set_text_content(snid, &css);
    rt.doc.mark_dirty();
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}

pub(crate) fn stylesheet_replace(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    stylesheet_replace_sync(rt, this.clone(), args)?;
    let promise = rt.create_promise(PromiseState::Fulfilled(this));
    Ok(JsVal::Object(promise))
}

fn create_stylesheet_obj(rt: &mut JsRuntime, style_nid: NodeId) -> JsVal {
    if let Some(&sh) = rt.style_sheets.get(&style_nid) {
        return JsVal::Object(sh);
    }
    let sh = rt.alloc_obj(Some(rt.dom_interfaces["CSSStyleSheet"]), ObjectKind::CssStyleSheet(style_nid));
    rt.style_sheets.insert(style_nid, sh);
    let owner_val = wrap_dom_node(rt, style_nid);
    rt.set_prop_raw(sh, "ownerNode", owner_val);
    let href_val = match rt.doc.as_element(style_nid) {
        Some(el) if el.tag_name == "link" => el
            .get_attr("href")
            .map(JsVal::str)
            .unwrap_or(JsVal::Null),
        _ => JsVal::Null,
    };
    rt.set_prop_raw(sh, "href", href_val);
    let rule_list = rt.alloc_obj(Some(rt.object_proto), ObjectKind::CssRuleList(style_nid));
    rt.set_prop_raw(sh, "cssRules", JsVal::Object(rule_list));
    rt.set_prop_raw(sh, "rules", JsVal::Object(rule_list));
    rt.set_native_method(sh, "insertRule", stylesheet_insert_rule);
    rt.set_native_method(sh, "deleteRule", stylesheet_delete_rule);
    rt.set_native_method(sh, "replaceSync", stylesheet_replace_sync);
    rt.set_native_method(sh, "replace", stylesheet_replace);
    JsVal::Object(sh)
}

pub fn get_css_rule_list_prop(rt: &mut JsRuntime, style_nid: NodeId, key: &str) -> JsVal {
    let cur = rt.doc.text_content(style_nid);
    let blocks = split_css_rule_blocks(&cur);
    if key == "length" {
        return JsVal::Number(blocks.len() as f64);
    }
    if let Ok(idx) = key.parse::<usize>() {
        if let Some(txt) = blocks.get(idx) {
            let trimmed = txt.trim();
            if let Some(pr) = ferrum_css::parser::parse_property_rule_text(trimmed) {
                let rule_obj = rt.alloc_obj(
                    Some(rt.dom_interfaces["CSSPropertyRule"]),
                    ObjectKind::Ordinary,
                );
                rt.set_prop_raw(rule_obj, "name", JsVal::str(&pr.name));
                rt.set_prop_raw(rule_obj, "syntax", JsVal::str(&pr.syntax));
                rt.set_prop_raw(rule_obj, "inherits", JsVal::Bool(pr.inherits));
                rt.set_prop_raw(
                    rule_obj,
                    "initialValue",
                    pr.initial_value
                        .as_deref()
                        .map(JsVal::str)
                        .unwrap_or(JsVal::Null),
                );
                rt.set_prop_raw(rule_obj, "cssText", JsVal::str(&pr.css_text));
                rt.set_prop_raw(rule_obj, "type", JsVal::Number(0.0));
                return JsVal::Object(rule_obj);
            }
            let proto = if trimmed.starts_with('@') { "CSSRule" } else { "CSSStyleRule" };
            let rule_obj = rt.alloc_obj(Some(rt.dom_interfaces[proto]), ObjectKind::Ordinary);
            if proto == "CSSStyleRule" && let Some((selector, _)) = trimmed.split_once('{') {
                rt.set_prop_raw(rule_obj, "selectorText", JsVal::str(selector.trim()));
                rt.set_prop_raw(rule_obj, "type", JsVal::Number(1.0));
                rt.set_prop_raw(rule_obj, "cssText", JsVal::str(trimmed));
                return JsVal::Object(rule_obj);
            }
            if trimmed
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("@import"))
                && let Some(no_semi) = trimmed.strip_suffix(';')
            {
                let clean_hdr = ferrum_css::parser::strip_css_comments(no_semi);
                if let Some(imp) = ferrum_css::ImportRule::parse(&clean_hdr) {
                    rt.set_prop_raw(rule_obj, "type", JsVal::Number(3.0));
                    rt.set_prop_raw(rule_obj, "href", JsVal::str(&imp.url));
                    let layer_val = match &imp.layer {
                        Some(name) => JsVal::str(name),
                        None => JsVal::Null,
                    };
                    rt.set_prop_raw(rule_obj, "layerName", layer_val);
                    let sup_val = match &imp.supports {
                        Some(sup) => JsVal::str(sup),
                        None => JsVal::Null,
                    };
                    rt.set_prop_raw(rule_obj, "supportsText", sup_val);
                    let media_items = imp.media_items();
                    let media_obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
                    rt.set_prop_raw(media_obj, "length", JsVal::Number(media_items.len() as f64));
                    rt.set_prop_raw(
                        media_obj,
                        "mediaText",
                        JsVal::str(imp.media.as_deref().unwrap_or("")),
                    );
                    for (mi, item) in media_items.iter().enumerate() {
                        rt.set_prop_raw(media_obj, &mi.to_string(), JsVal::str(item));
                    }
                    rt.set_prop_raw(rule_obj, "media", JsVal::Object(media_obj));
                    rt.set_prop_raw(rule_obj, "cssText", JsVal::str(&imp.css_text()));
                    return JsVal::Object(rule_obj);
                }
            }
            rt.set_prop_raw(rule_obj, "cssText", JsVal::str(txt));
            return JsVal::Object(rule_obj);
        }
        return JsVal::Undefined;
    }
    JsVal::Undefined
}

fn connected_document(doc: &ferrum_html::Document, node: NodeId) -> Option<NodeId> {
    let node=doc.composed_root(node);
    matches!(doc.nodes[node.0].kind, NodeKind::Document).then_some(node)
}

pub(crate) fn is_connected_to_main_doc(doc: &ferrum_html::Document, nid: NodeId) -> bool {
    doc.composed_root(nid)==doc.root()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptBlockKind {
    Classic,
    Module,
    ImportMap,
    DataBlock,
}

pub fn is_js_mime_essence_exact(essence: &str) -> bool {
    matches!(
        essence.to_ascii_lowercase().as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

#[inline]
fn trim_html_whitespace(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
}

/// HTML §4.12.1.1 Step 8: determines a `<script>` element's type strictly from `type` and `language`.
pub fn classify_script_element(el: &ferrum_html::ElementData) -> ScriptBlockKind {
    if let Some(raw_type) = el.get_attr("type") {
        if raw_type.is_empty() {
            return ScriptBlockKind::Classic;
        }
        let trimmed = trim_html_whitespace(raw_type);
        if trimmed.eq_ignore_ascii_case("module") {
            return ScriptBlockKind::Module;
        }
        if trimmed.eq_ignore_ascii_case("importmap") {
            return ScriptBlockKind::ImportMap;
        }
        if is_js_mime_essence_exact(trimmed) {
            return ScriptBlockKind::Classic;
        }
        return ScriptBlockKind::DataBlock;
    }
    if el.namespace == Namespace::Svg
        || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
    {
        return ScriptBlockKind::Classic;
    }
    if let Some(raw_lang) = el.get_attr("language") {
        if raw_lang.is_empty() {
            return ScriptBlockKind::Classic;
        }
        let candidate = format!("text/{raw_lang}");
        if is_js_mime_essence_exact(&candidate) {
            return ScriptBlockKind::Classic;
        }
        return ScriptBlockKind::DataBlock;
    }
    ScriptBlockKind::Classic
}

pub fn script_source_attr(el: &ferrum_html::ElementData) -> Option<&str> {
    if el.namespace == Namespace::Svg
        || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
    {
        el.find_attr_ns(None, "href")
            .or_else(|| el.find_attr_ns(Some("http://www.w3.org/1999/xlink"), "href"))
            .map(|i| el.attributes[i].1.as_str())
            .or_else(|| el.get_attr("src"))
    } else {
        el.get_attr("src")
    }
}

fn is_html_script(rt: &JsRuntime, nid: NodeId) -> bool {
    rt.doc.as_element(nid).is_some_and(|el| {
        el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
            && el.local_name() == "script"
    })
}

fn is_script_element(rt: &JsRuntime, nid: NodeId) -> bool {
    rt.doc.as_element(nid).is_some_and(is_script_tag)
}

/// Both cloneNode and importNode copy the script's "already started" state.
/// Use the actual clone pairs: ordinary descendants omit template contents.
pub(crate) fn clone_with_script_state(rt: &mut JsRuntime, source: NodeId, deep: bool) -> NodeId {
    let mut pairs = Vec::new();
    let cloned = rt.doc.clone_node_with_pairs(source, deep, &mut pairs);
    for (src, dst) in pairs {
        if !is_script_element(rt, dst) {
            continue;
        }
        if rt.created_scripts.contains(&src) {
            rt.created_scripts.insert(dst);
        }
        if is_html_script(rt, dst)
            && (rt.force_async_scripts.contains(&src) || rt.doc.get_attribute(dst, "async").is_none())
        {
            rt.force_async_scripts.insert(dst);
        }
    }
    cloned
}

fn is_script_tag(el: &ferrum_html::ElementData) -> bool {
    el.local_name() == "script"
        && matches!(
            el.namespace_uri.as_deref(),
            Some("http://www.w3.org/1999/xhtml" | "http://www.w3.org/2000/svg")
        )
}

/// Scripts in a document parser's template contents have not started.
/// Register them before any page script can clone or move the fragment.
/// Fragment parsing for innerHTML does not use this path.
pub fn parsed_template_scripts(doc: &ferrum_html::Document, template: NodeId) -> Vec<NodeId> {
    let mut scripts = Vec::new();
    let mut templates = vec![template];
    while let Some(host) = templates.pop() {
        if let Some(content) = doc.template_contents(host) {
            for id in doc.descendant_ids(content) {
                let Some(el) = doc.as_element(id) else { continue };
                if is_script_tag(el) && !el.raw_text_unterminated {
                    scripts.push(id);
                } else if el.tag_name == "template" {
                    templates.push(id);
                }
            }
        }
    }
    scripts
}

fn script_is_async(rt: &JsRuntime, nid: NodeId) -> bool {
    rt.force_async_scripts.contains(&nid) || rt.doc.get_attribute(nid, "async").is_some()
}

// DOM-created scripts and contextual fragments run on connection. An
// innerHTML fragment is inert. Mark a script before any reentrant move.
pub(crate) fn prepare_created_script(rt: &mut JsRuntime, nid: NodeId) {
    if !rt.scripting_enabled || !rt.created_scripts.contains(&nid) || !is_script_element(rt, nid) {
        return;
    }
    let was_parser_inserted = rt.script_parser_docs.get(&nid).copied();
    rt.clear_script_parser_doc(nid);
    if was_parser_inserted.is_some() && rt.doc.get_attribute(nid, "async").is_none() {
        rt.force_async_scripts.insert(nid);
    }
    // HTML §4.12.1.1 Step 5: if no `src` and `child text content` is `""`, bail BEFORE `already_started`!
    let (has_src, src_attr, block_kind, has_nomodule, is_html_sc) = {
        let Some(el) = rt.doc.as_element(nid) else {
            return;
        };
        let src = script_source_attr(el).map(str::to_owned);
        (
            src.is_some(),
            src,
            classify_script_element(el),
            el.get_attr("nomodule").is_some(),
            el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml"),
        )
    };
    let code = if has_src {
        String::new()
    } else {
        rt.doc.child_text_content(nid)
    };
    if !has_src && code.is_empty() {
        if let Some(pdoc) = was_parser_inserted {
            rt.record_script_parser_doc(nid, pdoc);
        }
        return;
    }
    let Some(target_realm) = crate::realms::connected_active_realm(rt, nid) else {
        return;
    };
    if !rt.realms.scripts_allowed(target_realm) {
        return;
    }
    if rt.doc.ancestors(nid).iter().any(|&a| {
        rt.doc
            .as_element(a)
            .is_some_and(|e| matches!(e.tag_name.as_str(), "noscript" | "template"))
    }) {
        return;
    }
    match block_kind {
        ScriptBlockKind::DataBlock | ScriptBlockKind::ImportMap => return,
        ScriptBlockKind::Module => {
            let base = rt.with_realm(target_realm, |rt| rt.document_base_url.clone());
            rt.created_scripts.remove(&nid);
            rt.record_script_prepared(nid);
            if let Some(raw_src) = src_attr {
                let trimmed = trim_html_whitespace(&raw_src);
                if trimmed.is_empty() {
                    rt.with_realm(target_realm, |rt| {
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
                    return;
                }
                match base.join(trimmed) {
                    Ok(url) => {
                        let queued = rt.with_realm(target_realm, |rt| {
                            rt.queue_module_inner(nid, Some(url), "", false, false)
                        });
                        if queued && target_realm != 0 {
                            rt.realms.track_async_script(target_realm, nid);
                        }
                    }
                    Err(_) => {
                        rt.with_realm(target_realm, |rt| {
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
                }
            } else {
                let queued = rt.with_realm(target_realm, |rt| {
                    let Ok(code) = crate::trusted::prepare(rt, nid, code) else {
                        return false;
                    };
                    rt.queue_module_inner(nid, None, &code, false, false)
                });
                if queued && target_realm != 0 {
                    rt.realms.track_async_script(target_realm, nid);
                }
            }
        }
        ScriptBlockKind::Classic => {
            if target_realm != 0
                && has_src
                && (!rt.frames.host_managed || !rt.realms.scripts_allowed(target_realm))
            {
                return;
            }
            rt.created_scripts.remove(&nid);
            rt.record_script_prepared(nid);
            if is_html_sc && has_nomodule {
                return;
            }
            if let Some(raw_src) = src_attr {
                let src = trim_html_whitespace(&raw_src);
                if src.is_empty() {
                    rt.with_realm(target_realm, |rt| {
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
                    return;
                }
                let base = rt.with_realm(target_realm, |rt| rt.document_base_url.clone());
                match base.join(src) {
                    Ok(url) => {
                        if rt.pending_scripts.len() < 128 {
                            let ordered = !script_is_async(rt, nid);
                            let req = rt.with_realm(target_realm, |rt| {
                                rt.element_request(nid, url, ferrum_net::ResourceKind::Script, false)
                            });
                            if target_realm != 0 {
                                rt.realms.track_async_script(target_realm, nid);
                            }
                            rt.pending_scripts.push(crate::vm::PendingDynamicScript {
                                node: nid,
                                request: req,
                                ordered,
                            });
                        }
                    }
                    Err(_) => {
                        rt.with_realm(target_realm, |rt| {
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
                }
            } else {
                let nonce = rt.doc.get_attribute(nid, "nonce");
                rt.with_realm(target_realm, |rt| {
                    if !rt.script_can_execute_in_current_doc(nid) {
                        return;
                    }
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
                                text: String::from(
                                    "Blocked inline script by Content-Security-Policy",
                                ),
                            });
                        }
                        return;
                    }
                    let saved = rt.push_current_script(Some(nid));
                    let _ = rt.eval_script(&code);
                    rt.pop_current_script(saved);
                    rt.clear_write_cursor(nid);
                });
            }
        }
    }
}

pub(crate) fn process_connected_nodes(rt: &mut JsRuntime, root_inserted: NodeId) {
    process_connected_batch(rt, &[root_inserted]);
}

/// The insertion step precedes every post-connection script in the batch.
pub(crate) fn process_connected_batch(rt: &mut JsRuntime, roots: &[NodeId]) {
    let Some((&first, remaining)) = roots.split_first() else { return };
    let Some(realm) = crate::realms::connected_active_realm(rt, first) else { return };
    rt.register_autofocus(realm, roots);
    process_connected_root(rt, first, realm);
    for &root in remaining {
        // A preceding script may already have moved a later sibling.
        if let Some(target) = crate::realms::connected_active_realm(rt, root) {
            process_connected_root(rt, root, target);
        }
    }
}

fn process_connected_root(rt: &mut JsRuntime, root_inserted: NodeId, target_realm: u16) {
    let object_url = |doc: &ferrum_html::Document, id| {
        let el = doc.as_element(id).filter(|e| e.tag_name == "object")?;
        let url = el.get_attr("data").filter(|s| !s.trim().is_empty())?;
        Some((id, url.to_owned()))
    };
    for id in rt.doc.including_shadow(root_inserted) {
        if rt.doc.as_element(id).is_some_and(|e| e.tag_name == "iframe")
            && let Some(frame_parent_realm) = crate::realms::connected_active_realm(rt, id)
        {
            crate::realms::connect_dynamic_iframe(rt, id, frame_parent_realm);
        }
    }
    let all: Vec<NodeId> = std::iter::once(root_inserted)
        .chain(rt.doc.descendant_ids(root_inserted))
        .collect();
    let mut to_queue = Vec::new();
    if !rt.created_scripts.is_empty()
        && let Some(parent) = rt.doc.nodes[root_inserted.0].parent
    {
        prepare_created_script(rt, parent);
    }
    for id in all {
        if rt.doc.as_element(id).is_some_and(|e| e.tag_name == "iframe") {
            continue;
        }
        if target_realm != 0
            && rt
                .doc
                .as_element(id)
                .is_some_and(|e| e.namespace == Namespace::Html && e.tag_name == "base")
        {
            crate::realms::update_child_base_url(rt, target_realm);
        }
        if target_realm != 0
            && let Some(content) = rt.doc.as_element(id).and_then(|e| {
                (e.namespace == Namespace::Html
                    && e.tag_name == "meta"
                    && e.get_attr("http-equiv")
                        .is_some_and(|v| v.eq_ignore_ascii_case("content-security-policy")))
                .then(|| e.get_attr("content").map(str::to_owned))
                .flatten()
            })
            && rt
                .doc
                .nodes
                .get(id.0)
                .and_then(|n| n.parent)
                .and_then(|p| rt.doc.as_element(p))
                .is_some_and(|p| p.tag_name == "head")
        {
            crate::realms::add_child_meta_csp(rt, target_realm, &content);
        }
        if !rt.created_scripts.is_empty() {
            prepare_created_script(rt, id);
        }
        if target_realm == 0
            && let Some(item) = object_url(&rt.doc, id)
        {
            to_queue.push(item);
        }
    }
    for (nid, raw_url) in to_queue {
        queue_frame_load(rt, nid, &raw_url, false);
    }
}

fn queue_frame_load(rt: &mut JsRuntime, frame_nid: NodeId, raw_url: &str, force: bool) {
    // Iframes are complete child browsing contexts owned by the tab.
    // Only same-origin object documents are accessible through this API.
    if rt.doc.as_element(frame_nid).is_none_or(|e| e.tag_name != "object") {
        return;
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("about:")
        || trimmed.starts_with("javascript:")
        || trimmed.starts_with("data:")
    {
        return;
    }
    let Ok(resolved) = rt.document_base_url.join(trimmed) else {
        return;
    };
    if !matches!(resolved.scheme.as_str(), "http" | "https") {
        return;
    }
    rt.iframe_docs.remove(&frame_nid);
    if !rt.base_url.same_origin(&resolved) || rt.pending_frame_count >= 32 {
        rt.loaded_frame_urls.remove(&frame_nid);
        return;
    }
    let url_str = resolved.to_string();
    if !force && rt.loaded_frame_urls.get(&frame_nid) == Some(&url_str) {
        return;
    }
    rt.loaded_frame_urls.insert(frame_nid, url_str.clone());
    rt.pending_frame_count += 1;

    let http = rt.http_client.clone();
    let tx = rt.frame_tx.clone();
    let waker = rt.requests.net_waker.clone();
    let base = rt.base_url.clone();
    let policy = ferrum_net::EmbedPolicy {
        ancestors: vec![base.clone()], parent_policy: rt.csp.clone(), object:true,
    };
    let mut req = HttpRequest::subresource_get(resolved, &base);
    req.embedding = Some(policy.clone());
    req.same_origin_only = true;
    let started = std::time::Instant::now();
    let transfer = crate::requests::Transfer::with_id_and_kind(
        crate::requests::next_net_request_id(),
        &req,
        crate::requests::TransferKind::Iframe,
        crate::requests::TransferState::Pending,
        started,
    );
    rt.in_flight_frames.insert(transfer.id, transfer.clone());
    rt.frame_activity_gen = rt.frame_activity_gen.wrapping_add(1);
    ferrum_net::dispatch_http(
        move || {
            let response = http.send(req)?;
            if !policy.check_response(&response) {
                return Err("SecurityError: object embedding blocked".into());
            }
            Ok(response)
        },
        move |resp| {
            let finished = transfer.finish(&resp, started);
            let msg = match resp {
                Ok(r) => {
                    let ct = r
                        .header("content-type")
                        .unwrap_or("")
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    crate::vm::FrameLoadResult {
                        frame_nid,
                        url: url_str,
                        status: r.status,
                        content_type: ct,
                        body: r.body,
                        transfer: Some(finished),
                    }
                }
                Err(_) => crate::vm::FrameLoadResult {
                    frame_nid,
                    url: url_str,
                    status: 0,
                    content_type: String::new(),
                    body: Vec::new(),
                    transfer: Some(finished),
                },
            };
            let _ = tx.send(msg);
            if let Some(wake) = &waker {
                wake();
            }
        },
    );
}

pub fn drain_completed_frame_loads(rt: &mut JsRuntime) -> bool {
    let mut completed = Vec::new();
    while let Ok(res) = rt.frame_rx.try_recv() {
        rt.pending_frame_count = rt.pending_frame_count.saturating_sub(1);
        if let Some(t) = &res.transfer {
            if rt.in_flight_frames.remove(&t.id).is_some() {
                rt.transfers.push(t.clone());
                rt.frame_activity_gen = rt.frame_activity_gen.wrapping_add(1);
            } else {
                continue;
            }
        }
        completed.push(res);
    }
    if completed.is_empty() {
        return false;
    }
    for res in completed {
        let frame_nid = res.frame_nid;
        if !rt.doc.contains(frame_nid)
            || rt.loaded_frame_urls.get(&frame_nid) != Some(&res.url)
            || !is_connected_to_main_doc(&rt.doc, frame_nid)
        {
            continue;
        }
        let is_object = rt
            .doc
            .as_element(frame_nid)
            .map(|e| e.tag_name.as_str())
            == Some("object");

        let is_xml = matches!(
            res.content_type.as_str(),
            "image/svg+xml" | "application/xml" | "text/xml" | "application/xhtml+xml"
        ) || res.content_type.ends_with("+xml");


        if (200..300).contains(&res.status) {
            if is_xml {
                match ferrum_html::parse_xml_strict(&res.body) {
                    Ok(parsed) => {
                        let sub_doc = rt.doc.alloc_node(NodeKind::Document);
                        rt.doc.set_doc_meta(
                            sub_doc,
                            &res.content_type,
                            &res.url,
                            false,
                            ferrum_html::DocWrapperKind::XmlDocument,
                        );
                        for child in parsed.children(parsed.root()) {
                            let imp = rt.doc.import_subtree(&parsed, child);
                            rt.doc.set_subtree_owner_doc(imp, sub_doc);
                            rt.doc.append_child(sub_doc, imp);
                        }
                        rt.iframe_docs.insert(frame_nid, sub_doc);
                    }
                    Err(err_msg) => {
                        // Well-formedness error: expose `<parsererror>` document (never `<root>` or `<script>`)
                        let sub_doc = rt.doc.alloc_node(NodeKind::Document);
                        rt.doc.set_doc_meta(
                            sub_doc,
                            &res.content_type,
                            &res.url,
                            false,
                            ferrum_html::DocWrapperKind::XmlDocument,
                        );
                        let pe = rt
                            .doc
                            .create_element_ns(None, "parsererror", Vec::new());
                        let tn = rt.doc.create_text(&err_msg);
                        rt.doc.append_child(pe, tn);
                        rt.doc.append_child(sub_doc, pe);
                        rt.doc.set_subtree_owner_doc(sub_doc, sub_doc);
                        rt.iframe_docs.insert(frame_nid, sub_doc);
                    }
                }
            } else if res.content_type == "text/html" {
                let html = String::from_utf8_lossy(&res.body);
                let parsed = ferrum_html::parse_html(&html);
                let sub_doc = rt.doc.alloc_node(NodeKind::Document);
                rt.doc.set_doc_meta(
                    sub_doc,
                    "text/html",
                    &res.url,
                    true,
                    ferrum_html::DocWrapperKind::HtmlDocument,
                );
                for child in parsed.children(parsed.root()) {
                    let imp = rt.doc.import_subtree(&parsed, child);
                    rt.doc.set_subtree_owner_doc(imp, sub_doc);
                    rt.doc.append_child(sub_doc, imp);
                }
                rt.iframe_docs.insert(frame_nid, sub_doc);
            }
            // Note: `image/*` and `text/plain` MUST NOT be parsed as HTML or execute scripts (Acid3 tests 14 & 15)
        }

        // A child document must never run in the embedding page's global scope.
        // Fire `<iframe onload="...">` / `iframe.onload` / `<object>.onload`
        let should_fire_load = !is_object || (200..300).contains(&res.status);
        if should_fire_load {
            let _ = dispatch_dom_event(
                rt,
                Some(frame_nid),
                DomEventInit {
                    event_type: String::from("load"),
                    bubbles: false,
                    cancelable: false,
                    ..Default::default()
                },
            );
        }
        rt.dom_mutated = true;
    }
    true
}

fn direct_child_with_tag(doc: &ferrum_html::Document, parent: NodeId, tag: &str) -> Option<NodeId> {
    doc.element_children(parent)
        .into_iter()
        .find(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some(tag))
}

fn collect_table_rows(doc: &ferrum_html::Document, table: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    let kids = doc.element_children(table);
    for &c in &kids {
        if doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("thead") {
            for gc in doc.element_children(c) {
                if doc.as_element(gc).map(|e| e.tag_name.as_str()) == Some("tr") {
                    rows.push(gc);
                }
            }
        }
    }
    for &c in &kids {
        match doc.as_element(c).map(|e| e.tag_name.as_str()) {
            Some("tr") => rows.push(c),
            Some("tbody") => {
                for gc in doc.element_children(c) {
                    if doc.as_element(gc).map(|e| e.tag_name.as_str()) == Some("tr") {
                        rows.push(gc);
                    }
                }
            }
            _ => {}
        }
    }
    for &c in &kids {
        if doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tfoot") {
            for gc in doc.element_children(c) {
                if doc.as_element(gc).map(|e| e.tag_name.as_str()) == Some("tr") {
                    rows.push(gc);
                }
            }
        }
    }
    rows
}

pub(crate) fn collect_form_controls(doc: &ferrum_html::Document, form: NodeId) -> Vec<NodeId> {
    crate::forms::controls(doc, form).into_iter().filter(|&id| !doc.as_element(id).is_some_and(|e|
        e.tag_name == "input" && e.get_attr("type").is_some_and(|v| v.eq_ignore_ascii_case("image"))
    )).collect()
}

use crate::forms::options as collect_select_options;

pub(crate) fn iframe_content_window(rt: &mut JsRuntime, nid: NodeId) -> JsVal {
    let Some(parent_realm) = crate::realms::connected_active_realm(rt, nid) else {
        return JsVal::Null;
    };
    match crate::realms::ensure_blank_iframe(rt, nid, parent_realm) {
        crate::realms::BlankOutcome::Realm(r) => rt
            .realms
            .meta(r)
            .map(|m| JsVal::Object(m.global_obj))
            .unwrap_or(JsVal::Null),
        crate::realms::BlankOutcome::DepthBlocked => JsVal::Null,
        crate::realms::BlankOutcome::NotInHeap => {
            crate::frames::proxy(rt, crate::frames::Endpoint::Child(nid))
        }
    }
}

fn iframe_content_document(rt: &mut JsRuntime, nid: NodeId) -> JsVal {
    let Some(parent_realm) = crate::realms::connected_active_realm(rt, nid) else {
        return JsVal::Null;
    };
    let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str());
    if tag == Some("iframe") {
        if rt.frames.restricted.contains(&nid) || crate::realms::is_restricted_iframe(rt, nid) {
            return JsVal::Null;
        }
        match crate::realms::ensure_blank_iframe(rt, nid, parent_realm) {
            crate::realms::BlankOutcome::Realm(r) => {
                return rt
                    .realms
                    .meta(r)
                    .map(|m| JsVal::Object(m.document_obj))
                    .unwrap_or(JsVal::Null);
            }
            crate::realms::BlankOutcome::DepthBlocked => return JsVal::Null,
            crate::realms::BlankOutcome::NotInHeap => {
                let Some(&sub_id) = rt.iframe_docs.get(&nid) else {
                    return JsVal::Null;
                };
                return wrap_sub_document(rt, sub_id);
            }
        }
    }
    if matches!(tag, Some("object" | "embed"))
        && parent_realm == 0
        && !rt.frames.restricted.contains(&nid)
        && let Some(&sub_id) = rt.iframe_docs.get(&nid)
    {
        return wrap_sub_document(rt, sub_id);
    }
    JsVal::Null
}

pub(crate) fn create_blank_html_subdoc(rt: &mut JsRuntime, title: &str) -> NodeId {
    let sub_doc = rt.doc.alloc_node(NodeKind::Document);
    let html = rt.doc.create_element("html", Namespace::Html, Vec::new());
    let head = rt.doc.create_element("head", Namespace::Html, Vec::new());
    let t_el = rt.doc.create_element("title", Namespace::Html, Vec::new());
    if !title.is_empty() {
        let tn = rt.doc.create_text(title);
        rt.doc.append_child(t_el, tn);
    }
    let body = rt.doc.create_element("body", Namespace::Html, Vec::new());
    rt.doc.append_child(head, t_el);
    rt.doc.append_child(html, head);
    rt.doc.append_child(html, body);
    rt.doc.append_child(sub_doc, html);
    rt.doc.set_subtree_owner_doc(sub_doc, sub_doc);
    sub_doc
}

pub(crate) fn document_compat_mode(
    doc: &ferrum_html::Document,
    doc_root: NodeId,
    content_type: &str,
) -> &'static str {
    doc.compat_mode(doc_root, content_type).as_str()
}

pub(crate) fn wrap_constructed_document(rt: &mut JsRuntime, doc_id: NodeId) -> JsVal {
    wrap_dom_node(rt, doc_id)
}

pub(crate) fn wrap_sub_document(rt: &mut JsRuntime, doc_id: NodeId) -> JsVal {
    if rt.doc.doc_url(doc_id).is_none() {
        rt.doc.set_doc_meta(
            doc_id,
            "text/html",
            "about:blank",
            true,
            ferrum_html::DocWrapperKind::HtmlDocument,
        );
    }
    let JsVal::Object(obj) = wrap_dom_node(rt, doc_id) else {
        return JsVal::Null;
    };
    let target_realm = rt
        .realms
        .realm_for_doc(doc_id)
        .unwrap_or(rt.realms.current);
    rt.with_realm(target_realm, |rt| {
        let proto = Some(crate::interfaces::prototype_for(rt, doc_id));
        rt.heap[obj.0].set_proto(proto);
    });
    JsVal::Object(obj)
}

impl JsRuntime {
    // Capture the policy, nonce and integrity attributes before a script can
    // change the element or move it between documents.
    pub fn element_request(&self,nid:NodeId,url:ferrum_net::Url,kind:ferrum_net::ResourceKind,
        parser_inserted:bool)->HttpRequest {
        let mut req=HttpRequest::subresource_get(url,&self.base_url);
        let mut policy=ferrum_net::ResourcePolicy::new(kind,self.csp.clone());
        policy.parser_inserted=parser_inserted;
        if let Some(el)=self.doc.as_element(nid){
            policy.nonce=el.get_attr("nonce").map(str::to_owned);
            policy.cors=el.get_attr("crossorigin").map(|value|if value.eq_ignore_ascii_case("use-credentials"){
                ferrum_net::Credentials::Include
            }else{ferrum_net::Credentials::SameOrigin});
            req.integrity=el.get_attr("integrity").unwrap_or_default().to_owned();
            req.referrer_policy=el.get_attr("referrerpolicy").and_then(ferrum_net::ReferrerPolicy::parse);
        }
        req.no_cors = policy.cors.is_none()
            && matches!(
                kind,
                ferrum_net::ResourceKind::Script
                    | ferrum_net::ResourceKind::Style
                    | ferrum_net::ResourceKind::Image
            );
        req.resource=Some(policy);
        req
    }
}

fn reflected_attribute(rt:&JsRuntime,nid:NodeId,key:&str)->Option<&'static str>{
    let tag=rt.doc.as_element(nid)?.tag_name.as_str();
    match key {
        "align" => Some("align"),
        "hrefTranslate" if tag=="a" => Some("hreftranslate"),
        "slot" => Some("slot"),
        "name" if tag=="slot"=>Some("name"),
        "integrity" if matches!(tag,"link"|"script") => Some("integrity"),
        "crossOrigin" if matches!(tag,"link"|"script"|"img"|"video"|"audio") => Some("crossorigin"),
        "hreflang" if matches!(tag,"link"|"a"|"area") => Some("hreflang"),
        "rel" if matches!(tag,"link"|"a"|"area"|"form") => Some("rel"),
        "as" if tag=="link" => Some("as"),
        "target" if matches!(tag,"a"|"area"|"form"|"base") => Some("target"),
        "media" if matches!(tag,"link"|"style"|"source") => Some("media"),
        "charset" if matches!(tag,"script"|"a"|"link") => Some("charset"),
        "referrerPolicy" if matches!(tag,"a"|"area"|"img"|"iframe"|"link"|"script") => Some("referrerpolicy"),
        "srcdoc" if tag=="iframe"=>Some("srcdoc"),
        "allow" if tag=="iframe"=>Some("allow"),
        "srcset" if matches!(tag,"img"|"source") => Some("srcset"),
        "sizes" if matches!(tag,"img"|"source"|"link") => Some("sizes"),
        "loading" if matches!(tag,"img"|"iframe") => Some("loading"),
        "decoding" if tag=="img" => Some("decoding"),
        "fetchPriority" if matches!(tag,"img"|"script"|"link") => Some("fetchpriority"),
        "pattern" if tag=="input" => Some("pattern"),
        "min" if tag=="input" => Some("min"),
        "max" if tag=="input" => Some("max"),
        "step" if tag=="input" => Some("step"),
        "accessKey" => Some("accesskey"),
        "lang" => Some("lang"),
        "dir" => Some("dir"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Selection API for HTMLInputElement / HTMLTextAreaElement.
// Measured in Chrome 159 (target/agent-tools/chrome-compare/form-idl-debt):
// text/search/url/tel/password and textarea support selection; all other
// input types return null from the getters and throw InvalidStateError from
// setSelectionRange/setRangeText/selection* setters; select() is a no-op.
// ---------------------------------------------------------------------------

fn selection_info(rt: &JsRuntime, nid: NodeId) -> Option<(bool, bool, String)> {
    let el = rt.doc.as_element(nid)?;
    let is_textarea = el.tag_name == "textarea";
    if !is_textarea && el.tag_name != "input" {
        return None;
    }
    let ty = if is_textarea {
        String::new()
    } else {
        crate::forms::sanitize_input_type(el.get_attr("type").as_deref())
    };
    let supported = is_textarea
        || matches!(
            ty.as_str(),
            "text" | "search" | "url" | "tel" | "password"
        );
    Some((is_textarea, supported, ty))
}

fn selection_interface(is_textarea: bool) -> &'static str {
    if is_textarea {
        "HTMLTextAreaElement"
    } else {
        "HTMLInputElement"
    }
}

fn unsupported_selection_error(
    rt: &mut JsRuntime,
    is_textarea: bool,
    ty: &str,
    action: &str,
    property: bool,
) -> JsVal {
    let iface = selection_interface(is_textarea);
    let what = if property {
        format!("Failed to set the '{action}' property")
    } else {
        format!("Failed to execute '{action}'")
    };
    rt.throw_str(format!(
        "InvalidStateError: {what} on '{iface}': The input element's type ('{ty}') does not support selection."
    ))
}

fn dom_selection_utf16(el: &ferrum_html::ElementData) -> (usize, usize, bool) {
    // Chrome 159: an uninitialized selection (`selection == None`) stays at
    // 0..0 forward even after assigning an unchanged `value` (`dirty_value`);
    // changing `value` explicitly moves `el.selection` to `Some((end, end))`.
    if el.selection.is_none() {
        return (0, 0, false);
    }
    let (start, end) = el.selection_utf16();
    let (anchor, caret) = el.selection_ends();
    let backward = anchor > caret || (anchor == caret && el.selection_backward);
    (start, end, backward)
}

fn selection_snapshot(el: &ferrum_html::ElementData) -> ((usize, usize), bool) {
    let (start, end, backward) = dom_selection_utf16(el);
    ((start, end), backward)
}

fn apply_selection(
    el: &mut ferrum_html::ElementData,
    start: usize,
    end: usize,
    backward: bool,
) {
    el.set_selection_utf16(start, end, backward);
    el.selection_backward = backward;
    el.selection_initialized = true;
}

pub(crate) fn selection_set_range(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(nid) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let Some((is_textarea, supported, ty)) = selection_info(rt, nid) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let iface = selection_interface(is_textarea);
    if args.len() < 2 {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'setSelectionRange' on '{iface}': 2 arguments required, but only {} present.",
            args.len()
        )));
    }
    if !supported {
        return Err(unsupported_selection_error(
            rt,
            is_textarea,
            &ty,
            "setSelectionRange",
            false,
        ));
    }
    if let Some(result) = crate::frames::live::method(rt, nid, "setSelectionRange", args) {
        return result;
    }
    let start_num = rt.number_checked(&args[0])?;
    let end_num = rt.number_checked(&args[1])?;
    let start = JsVal::Number(start_num).to_u32() as usize;
    let end = JsVal::Number(end_num).to_u32() as usize;
    let backward = match args.get(2) {
        None | Some(JsVal::Undefined) => false,
        Some(v) => rt.val_to_string(v) == "backward",
    };
    let coerced = [
        JsVal::Number(start as f64),
        JsVal::Number(end as f64),
        JsVal::str(if backward { "backward" } else { "forward" }),
    ];
    if let Some(result) = crate::frames::live::method(rt, nid, "setSelectionRange", &coerced) {
        return result;
    }
    let len = rt
        .doc
        .as_element(nid)
        .map(|el| JsString::utf16_len_str(&el.input_value))
        .unwrap_or(0);
    let mut start = start.min(len);
    let end = end.min(len);
    if start > end {
        start = end;
    }
    let mut changed = false;
    if let Some(el) = rt.doc.as_element_mut(nid) {
        let before = selection_snapshot(el);
        apply_selection(el, start, end, backward);
        changed = selection_snapshot(el) != before;
    }
    if changed {
        rt.queue_select_event(nid);
    }
    rt.doc.mark_tree_mutated(nid);
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}

pub(crate) fn selection_select(
    rt: &mut JsRuntime,
    this: JsVal,
    _args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(nid) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let Some((_, supported, _)) = selection_info(rt, nid) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if supported {
        if let Some(result) = crate::frames::live::method(rt, nid, "select", &[]) {
            return result;
        }
        let len = rt
            .doc
            .as_element(nid)
            .map(|el| JsString::utf16_len_str(&el.input_value))
            .unwrap_or(0);
        let mut changed = false;
        if let Some(el) = rt.doc.as_element_mut(nid) {
            let before = selection_snapshot(el);
            apply_selection(el, 0, len, false);
            changed = selection_snapshot(el) != before;
        }
        if changed {
            rt.queue_select_event(nid);
        }
        rt.doc.mark_tree_mutated(nid);
        rt.dom_mutated = true;
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn selection_set_range_text(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some(nid) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let Some((is_textarea, supported, ty)) = selection_info(rt, nid) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let iface = selection_interface(is_textarea);
    if args.is_empty() {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'setRangeText' on '{iface}': 1 argument required, but only 0 present."
        )));
    }
    if args.len() == 2 {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'setRangeText' on '{iface}': Overload resolution failed."
        )));
    }
    if let Some(result) = crate::frames::live::method(rt, nid, "setRangeText", args) {
        return result;
    }
    let repl = rt.val_to_string(&args[0]);
    let mode = if args.len() >= 4 {
        let raw = match &args[3] {
            JsVal::Undefined => String::from("preserve"),
            v => rt.val_to_string(v),
        };
        if !matches!(raw.as_str(), "select" | "start" | "end" | "preserve") {
            return Err(rt.throw_str(format!(
                "TypeError: Failed to execute 'setRangeText' on '{iface}': The provided value '{raw}' is not a valid enum value of type SelectionMode."
            )));
        }
        raw
    } else {
        String::from("preserve")
    };
    let explicit = if args.len() >= 3 {
        let s = JsVal::Number(rt.number_checked(&args[1])?).to_u32();
        let e = JsVal::Number(rt.number_checked(&args[2])?).to_u32();
        Some((s, e))
    } else {
        None
    };
    if !supported {
        return Err(unsupported_selection_error(
            rt,
            is_textarea,
            &ty,
            "setRangeText",
            false,
        ));
    }
    let coerced: Vec<JsVal> = match explicit {
        Some((s, e)) => vec![
            JsVal::str(repl.clone()),
            JsVal::Number(s as f64),
            JsVal::Number(e as f64),
            JsVal::str(mode.clone()),
        ],
        None => vec![JsVal::str(repl.clone())],
    };
    if let Some(result) = crate::frames::live::method(rt, nid, "setRangeText", &coerced) {
        return result;
    }
    let focused_here = rt.focused_node == Some(nid);
    let (len, old_start, old_end, fresh_text) = {
        let el = rt.doc.as_element(nid).unwrap();
        let (s, e, _) = dom_selection_utf16(el);
        // Chrome 159 quirk: on a fresh `<input type=text>` whose selection
        // was never initialized (no focus, setSelectionRange, select or value
        // setter) setRangeText replaces the whole value even when explicit
        // start/end are passed. start > end still throws IndexSizeError and
        // explicit start/end are still validated before this fallback.
        let fresh_text = !is_textarea
            && ty == "text"
            && el.selection.is_none()
            && !el.dirty_value
            && !el.selection_initialized
            && !focused_here;
        (JsString::utf16_len_str(&el.input_value), s, e, fresh_text)
    };
    let (start_u16, end_u16) = match explicit {
        Some((s, e)) => {
            if s > e {
                return Err(rt.throw_str(format!(
                    "IndexSizeError: Failed to execute 'setRangeText' on '{iface}': The provided start value ({s}) is larger than the provided end value ({e})."
                )));
            }
            if fresh_text {
                (0, len)
            } else {
                (s as usize, e as usize)
            }
        }
        None if fresh_text => (0, len),
        None => (old_start, old_end),
    };
    let start = start_u16.min(len);
    let end = end_u16.min(len);
    let repl_len = JsString::utf16_len_str(&repl);
    let after = start + repl_len;
    let adjust = |offset: usize, inside: usize| -> usize {
        if offset > end {
            after + (offset - end)
        } else if offset > start {
            inside
        } else {
            offset
        }
    };
    let (sel_start, sel_end) = match mode.as_str() {
        "select" => (start, after),
        "start" => (start, start),
        "end" => (after, after),
        _ => (adjust(old_start, start), adjust(old_end, after)),
    };
    let (start_byte, end_byte) = {
        let el = rt.doc.as_element(nid).unwrap();
        (el.utf16_to_byte(start), el.utf16_to_byte(end))
    };
    let was_empty = rt
        .doc
        .as_element(nid)
        .map(|el| el.input_value.is_empty())
        .unwrap_or(true);
    let mut changed = false;
    if let Some(el) = rt.doc.as_element_mut(nid) {
        let before = selection_snapshot(el);
        el.replace_range(start_byte..end_byte, &repl);
        apply_selection(el, sel_start, sel_end, false);
        changed = selection_snapshot(el) != before;
    }
    if changed {
        rt.queue_select_event(nid);
    }
    let now_empty = rt
        .doc
        .as_element(nid)
        .map(|el| el.input_value.is_empty())
        .unwrap_or(true);
    if was_empty != now_empty
        && rt
            .doc
            .as_element(nid)
            .is_some_and(|el| el.get_attr("placeholder").is_some())
    {
        rt.view.invalidate();
    }
    rt.doc.mark_tree_mutated(nid);
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}

fn element_rect(rt: &mut JsRuntime, node: NodeId) -> Option<(f32, f32, f32, f32)> {
    if let Some(rect) = crate::frames::live::rect(rt, node) {
        return Some(rect);
    }
    rt.flush_element_layout(node);
    crate::view::rect(rt, node)
}

/// Fast side-effect-free check for tag-appropriate synthetic DOM IDL properties
/// not defined on JS prototype objects, used by `in` and WHATWG HTML §8.1.7.1
/// `with` scopes on `Document`, `HTMLFormElement`, and `Element`.
pub(crate) fn has_dom_node_prop(rt: &JsRuntime, nid: NodeId, key: &str) -> bool {
    if key.is_empty() || key.starts_with("@@") {
        return false;
    }
    match &rt.doc.nodes[nid.0].kind {
        NodeKind::Document => matches!(
            key,
            "hidden"
                | "visibilityState"
                | "location"
                | "currentScript"
                | "documentElement"
                | "scrollingElement"
                | "body"
                | "activeElement"
                | "head"
                | "title"
                | "forms"
                | "scripts"
                | "images"
                | "all"
                | "links"
                | "styleSheets"
                | "cookie"
                | "URL"
                | "documentURI"
        ),
        NodeKind::Element(el) => {
            if key == "tabIndex" {
                return true;
            }
            if reflected_attribute(rt, nid, key).is_some() {
                return true;
            }
            let tag = el.tag_name.as_str();
            if tag == "form" {
                if matches!(
                    key,
                    "elements" | "length" | "action" | "method" | "noValidate" | "name" | "target"
                ) {
                    return true;
                }
                if crate::forms::has_named_control(&rt.doc, nid, key) {
                    return true;
                }
            }
            match key {
                "title" | "lang" | "dir" | "hidden" | "style" | "dataset" | "nonce" => {
                    el.namespace == Namespace::Html
                }
                "value" => matches!(
                    tag,
                    "input" | "textarea" | "select" | "option" | "button" | "li" | "meter" | "progress" | "param" | "data" | "output"
                ),
                "defaultValue" => matches!(tag, "input" | "textarea" | "output"),
                "checked" | "files" | "valueAsNumber" | "valueAsDate" | "defaultChecked" | "indeterminate" => {
                    tag == "input"
                }
                "labels" => matches!(
                    tag,
                    "input" | "select" | "button" | "textarea" | "meter" | "output" | "progress"
                ),
                "control" => tag == "label",
                "position" => tag == "progress",
                "max" => matches!(tag, "progress" | "meter"),
                "min" | "low" | "high" | "optimum" => tag == "meter",
                "disabled" => matches!(
                    tag,
                    "button" | "fieldset" | "input" | "optgroup" | "option" | "select" | "textarea" | "link" | "style"
                ),
                "readOnly" | "required" | "placeholder" | "maxLength" | "minLength"
                | "selectionStart" | "selectionEnd" | "selectionDirection" => {
                    matches!(tag, "input" | "textarea")
                }
                "textLength" => tag == "textarea",
                "multiple" => matches!(tag, "input" | "select"),
                "options" => matches!(tag, "select" | "datalist"),
                "selectedIndex" | "selectedOptions" => tag == "select",
                "selected" | "defaultSelected" => tag == "option",
                "form" => matches!(
                    tag,
                    "input" | "select" | "button" | "textarea" | "fieldset" | "object" | "output" | "label"
                ),
                "formNoValidate" => matches!(tag, "input" | "button"),
                "type" => matches!(
                    tag,
                    "a" | "button" | "embed" | "input" | "link" | "object" | "ol" | "script" | "source" | "style" | "ul" | "output"
                ),
                "name" => matches!(
                    tag,
                    "a" | "button" | "fieldset" | "form" | "iframe" | "input" | "map" | "meta" | "object" | "output" | "param" | "select" | "slot" | "textarea"
                ),
                "href" => matches!(tag, "a" | "area" | "base" | "link"),
                "src" => matches!(
                    tag,
                    "audio" | "embed" | "iframe" | "img" | "input" | "script" | "source" | "track" | "video"
                ),
                "contentWindow" | "contentDocument" | "allowFullscreen" => tag == "iframe",
                "htmlFor" => matches!(tag, "label" | "output"),
                "httpEquiv" => tag == "meta",
                "alt" => matches!(tag, "area" | "img" | "input"),
                "sheet" => matches!(tag, "style" | "link"),
                "content" => tag == "template",
                "caption" | "tHead" | "tFoot" | "tBodies" => tag == "table",
                "rows" => matches!(tag, "table" | "thead" | "tbody" | "tfoot"),
                "cells" | "rowIndex" | "sectionRowIndex" => tag == "tr",
                "length" => matches!(tag, "form" | "select"),
                "validity" | "willValidate" | "validationMessage" => matches!(
                    tag,
                    "input" | "select" | "textarea" | "button" | "fieldset" | "object" | "output"
                ),
                _ => false,
            }
        }
        NodeKind::Text(_) | NodeKind::Comment(_) => matches!(key, "data" | "length"),
        NodeKind::Doctype(_) => matches!(key, "name" | "publicId" | "systemId" | "internalSubset"),
        NodeKind::DocumentFragment => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentEditableState {
    Inherit,
    True,
    PlaintextOnly,
    False,
}

fn contenteditable_state(rt: &JsRuntime, nid: NodeId) -> ContentEditableState {
    let Some(el) = rt
        .doc
        .as_element(nid)
        .filter(|el| el.namespace == Namespace::Html)
    else {
        return ContentEditableState::Inherit;
    };
    match el.get_attr("contenteditable") {
        None => ContentEditableState::Inherit,
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => ContentEditableState::True,
        Some(v) if v.eq_ignore_ascii_case("plaintext-only") => {
            ContentEditableState::PlaintextOnly
        }
        Some(v) if v.eq_ignore_ascii_case("false") => ContentEditableState::False,
        Some(_) => ContentEditableState::Inherit,
    }
}

/// `HTMLElement.isContentEditable`: design mode of the element's document
/// makes every connected element editable (shadow trees included, as in
/// Chrome); otherwise the nearest `contenteditable` attribute with a
/// true/false state decides, including across detached parent chains.
pub(crate) fn is_content_editable(rt: &JsRuntime, nid: NodeId) -> bool {
    let mut root = Some(nid);
    let mut doc = None;
    while let Some(id) = root {
        if matches!(rt.doc.nodes[id.0].kind, NodeKind::Document) {
            doc = Some(id);
            break;
        }
        root = rt.doc.flat_parent(id);
    }
    if doc.is_some_and(|d| rt.design_mode_docs.get(&d).copied().unwrap_or(false)) {
        return true;
    }
    is_content_editable_by_attribute(rt, nid)
}

/// Editability the editing commands rely on: the `contenteditable` chain of
/// the flat tree, plus `designMode` for the nodes of the document's own tree.
/// Chrome keeps design mode out of shadow trees: an explicit editor inside a
/// shadow root stays the editing host of its content while the document is
/// in design mode, and plain shadow content is not editable there (only
/// `isContentEditable` reports it as editable).
pub(crate) fn is_editable_content(rt: &JsRuntime, nid: NodeId) -> bool {
    let root = rt.doc.tree_root(nid);
    if matches!(rt.doc.nodes.get(root.0).map(|n| &n.kind), Some(NodeKind::Document))
        && rt.design_mode_docs.get(&root).copied().unwrap_or(false)
    {
        return true;
    }
    is_content_editable_by_attribute(rt, nid)
}

/// The `contenteditable` chain of the flat tree: the nearest attribute with a
/// true/false state decides, including across detached parent chains.
fn is_content_editable_by_attribute(rt: &JsRuntime, nid: NodeId) -> bool {
    let mut cur = Some(nid);
    while let Some(id) = cur {
        if rt.doc.as_element(id).is_some() {
            match contenteditable_state(rt, id) {
                ContentEditableState::True | ContentEditableState::PlaintextOnly => return true,
                ContentEditableState::False => return false,
                ContentEditableState::Inherit => {}
            }
        }
        cur = rt.doc.flat_parent(id);
    }
    false
}

/// SVG DOM legacy interfaces: `SVGSVGElement.prototype.createSVGRect()` and
/// `SVGRect.prototype.{x,y,width,height}` (IDL float, mutable, defaults 0).
pub(crate) fn install_svg_rect_interface(rt: &mut JsRuntime, svg_root: ObjId, svg_rect: ObjId) {
    macro_rules! rect_accessor {
        ($key:literal, $slot:literal, $get_name:literal, $set_name:literal) => {{
            let get = rt.alloc_native_fn($get_name, |rt, this, _| {
                let JsVal::Object(oid) = this else {
                    return Err(rt.throw_str("TypeError: Illegal invocation"));
                };
                if rt.get_hidden(oid, "@@svg_rect").is_none() {
                    return Err(rt.throw_str("TypeError: Illegal invocation"));
                }
                Ok(rt.get_hidden(oid, $slot).unwrap_or(JsVal::Number(0.0)))
            });
            let set = rt.alloc_native_fn($set_name, |rt, this, args| {
                let JsVal::Object(oid) = this else {
                    return Err(rt.throw_str("TypeError: Illegal invocation"));
                };
                if rt.get_hidden(oid, "@@svg_rect").is_none() {
                    return Err(rt.throw_str("TypeError: Illegal invocation"));
                }
                let raw = args.first().cloned().unwrap_or(JsVal::Undefined);
                let value = rt.number_checked(&raw)? as f32;
                if !value.is_finite() {
                    return Err(rt.throw_str(format!(
                        "TypeError: Failed to set the '{}' property on 'SVGRect': The provided float value is non-finite.",
                        $key
                    )));
                }
                rt.set_hidden(oid, $slot, JsVal::Number(f64::from(value)));
                Ok(JsVal::Undefined)
            });
            rt.heap[svg_rect.0].accessor($key, get, true, true);
            rt.heap[svg_rect.0].accessor($key, set, false, true);
        }};
    }
    rect_accessor!("x", "@@svg_rect_x", "get x", "set x");
    rect_accessor!("y", "@@svg_rect_y", "get y", "set y");
    rect_accessor!("width", "@@svg_rect_width", "get width", "set width");
    rect_accessor!("height", "@@svg_rect_height", "get height", "set height");
    rt.set_native_method(svg_root, "createSVGRect", |rt, this, _| {
        let Some(nid) = unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        };
        let is_svg_root = rt.doc.as_element(nid).is_some_and(|el| {
            el.local_name() == "svg"
                && (el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg"))
        });
        if !is_svg_root {
            return Err(rt.throw_str("TypeError: Illegal invocation"));
        }
        let proto = rt.dom_interfaces["SVGRect"];
        let obj = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
        rt.set_hidden(obj, "@@svg_rect", JsVal::Bool(true));
        Ok(JsVal::Object(obj))
    });
}

pub fn get_dom_node_prop(
    rt: &mut JsRuntime,
    nid: NodeId,
    key: &str,
) -> Option<Result<JsVal, JsVal>> {
    if key == "type" {
        let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str());
        if tag == Some("output") {
            return Some(Ok(JsVal::str("output")));
        }
        if matches!(tag, Some("progress" | "meter")) {
            return None;
        }
    }
    if matches!(key, "name" | "disabled")
        && rt
            .doc
            .as_element(nid)
            .is_some_and(|e| matches!(e.tag_name.as_str(), "progress" | "meter"))
    {
        return None;
    }
    if key == "tabIndex" && rt.doc.as_element(nid).is_some() {
        return Some(Ok(JsVal::Number(
            crate::focus::tab_index_property(&rt.doc, nid) as f64,
        )));
    }
    if key == "contentEditable"
        && rt
            .doc
            .as_element(nid)
            .is_some_and(|el| el.namespace == Namespace::Html)
    {
        let value = match contenteditable_state(rt, nid) {
            ContentEditableState::True => "true",
            ContentEditableState::PlaintextOnly => "plaintext-only",
            ContentEditableState::False => "false",
            ContentEditableState::Inherit => "inherit",
        };
        return Some(Ok(JsVal::str(value)));
    }
    if key == "isContentEditable"
        && rt
            .doc
            .as_element(nid)
            .is_some_and(|el| el.namespace == Namespace::Html)
    {
        return Some(Ok(JsVal::Bool(is_content_editable(rt, nid))));
    }
    if key == "designMode" && matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) {
        let on = rt.design_mode_docs.get(&nid).copied().unwrap_or(false);
        return Some(Ok(JsVal::str(if on { "on" } else { "off" })));
    }
    if key == "nodeType" {
        let kind = match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(_) => 1.,
            NodeKind::Text(_) => {
                if rt.doc.is_cdata(nid) {
                    4.
                } else {
                    3.
                }
            }
            NodeKind::Comment(_) => {
                if rt.doc.pi_target(nid).is_some() {
                    7.
                } else {
                    8.
                }
            }
            NodeKind::Document => 9.,
            NodeKind::DocumentFragment => 11.,
            NodeKind::Doctype(_) => 10.,
        };
        return Some(Ok(JsVal::Number(kind)));
    }
    if let Some(result) = crate::frames::live::read(rt, nid, key) {
        return Some(result);
    }
    if key == "content" && let Some(fragment) = rt.doc.template_contents(nid) {
        return Some(Ok(wrap_dom_node(rt, fragment)));
    }
    if key == "baseURI" {
        return Some(Ok(JsVal::str(rt.node_base_url(nid).to_string())));
    }
    if matches!(key, "URL" | "documentURI") && matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document)
    {
        if nid == rt.doc.root() {
            return Some(Ok(JsVal::str(rt.base_url.to_string())));
        }
        if let Some(url) = rt.realms.doc_url(nid) {
            return Some(Ok(JsVal::str(url)));
        }
        let u = rt.doc.doc_url(nid).unwrap_or("about:blank");
        return Some(Ok(JsVal::str(u)));
    }
    if let Some(value) = crate::url_api::link_get(rt, nid, key) { return Some(Ok(value)); }
    if let Some(value) = crate::images::get(rt,nid,key) {return Some(Ok(value));}
    if let Some(value) = crate::media::get(rt,nid,key) {return Some(Ok(value));}
    if let Some(value) = crate::view::get(rt, nid, key) { return Some(Ok(value)); }
    if let Some(value) = crate::validity::get(rt, nid, key) { return Some(Ok(value)); }
    if key == "hidden" && let Some(el) = rt.doc.as_element(nid)
        && el.namespace == Namespace::Html {
        return Some(Ok(match el.get_attr("hidden") {
            Some(v) if v.eq_ignore_ascii_case("until-found") => JsVal::str("until-found"),
            v => JsVal::Bool(v.is_some()),
        }));
    }
    // Named form controls override inherited properties, including "lang".
    if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "form")
        && let Some(control) = crate::forms::named_control(rt, nid, key)
    {
        return Some(Ok(control));
    }
    if let Some(attr) = reflected_attribute(rt, nid, key) {
        return Some(Ok(JsVal::str(rt.doc.get_attribute(nid, attr).unwrap_or_default())));
    }
    if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) {
        let doc_el = rt
            .doc
            .element_children(nid)
            .into_iter()
            .next();
        match key {
            "hidden" => {
                let connected = nid == rt.doc.root() || rt.realms.is_connected_doc(nid);
                return Some(Ok(JsVal::Bool(!connected || !rt.page_visible)));
            }
            "visibilityState" => {
                let visible = (nid == rt.doc.root() || rt.realms.is_connected_doc(nid))
                    && rt.page_visible;
                return Some(Ok(JsVal::str(if visible {"visible"} else {"hidden"})));
            }
            "location" => {
                if let Some(loc) = rt.realms.location_for_doc(nid) {
                    return Some(Ok(JsVal::Object(loc)));
                }
                if let Some(loc) = crate::frames::location_proxy_for_doc(rt, nid) {
                    return Some(Ok(loc));
                }
                return Some(Ok(JsVal::Null));
            }
            "currentScript" => {
                let cur = rt.doc_current_scripts.get(&nid).copied();
                return Some(Ok(cur.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)));
            }
            "doctype" => {
                let dt = rt
                    .doc
                    .child_ids(nid)
                    .find(|&c| matches!(rt.doc.nodes[c.0].kind, NodeKind::Doctype(_)));
                return Some(Ok(dt.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)));
            }
            "rootElement" => {
                let svg_root = doc_el.filter(|&id| {
                    rt.doc.as_element(id).is_some_and(|el| {
                        el.local_name() == "svg"
                            && el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
                    })
                });
                return Some(Ok(svg_root
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "contentType" => {
                return Some(Ok(JsVal::str(rt.doc.doc_content_type(nid))));
            }
            "compatMode" => {
                let ct = rt.doc.doc_content_type(nid);
                return Some(Ok(JsVal::str(document_compat_mode(&rt.doc, nid, ct))));
            }
            "characterSet" | "charset" | "inputEncoding" => {
                return Some(Ok(JsVal::str("UTF-8")));
            }
            "defaultView" => {
                if nid == rt.doc.root() {
                    let g = if rt.realms.current == 0 {
                        rt.global_obj
                    } else {
                        let mg = rt.realms.main_global_obj();
                        if mg.0 == 0 { rt.global_obj } else { mg }
                    };
                    return Some(Ok(JsVal::Object(g)));
                }
                if let Some(w) = rt.realms.window_for_doc(nid) {
                    return Some(Ok(JsVal::Object(w)));
                }
                if !rt.doc.inert_owner(nid)
                    && let Some((&fid, _)) = rt
                        .iframe_docs
                        .iter()
                        .find(|&(&fid, &d)| d == nid && is_connected_to_main_doc(&rt.doc, fid))
                {
                    if rt.doc.as_element(fid).is_some_and(|e| e.tag_name == "iframe") {
                        return Some(Ok(crate::frames::proxy(
                            rt,
                            crate::frames::Endpoint::Child(fid),
                        )));
                    } else {
                        let g = if rt.realms.current == 0 {
                            rt.global_obj
                        } else {
                            rt.realms.main_global_obj()
                        };
                        return Some(Ok(JsVal::Object(g)));
                    }
                }
                return Some(Ok(JsVal::Null));
            }
            "implementation" => {
                let JsVal::Object(doc_wrapper) = wrap_dom_node(rt, nid) else {
                    return Some(Ok(JsVal::Null));
                };
                if let Some(existing) = rt.get_hidden(doc_wrapper, "@@impl") {
                    return Some(Ok(existing));
                }
                let target_realm = rt
                    .realms
                    .realm_for_doc(nid)
                    .unwrap_or(rt.realms.current);
                let impl_obj =
                    rt.with_realm(target_realm, |rt| create_dom_implementation(rt, nid));
                rt.set_hidden(doc_wrapper, "@@impl", JsVal::Object(impl_obj));
                return Some(Ok(JsVal::Object(impl_obj)));
            }
            "documentElement" | "scrollingElement" => {
                return Some(Ok(doc_el
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "body" => {
                let b = doc_el
                    .filter(|&de| {
                        rt.doc.as_element(de).is_some_and(|e| {
                            e.local_name() == "html"
                                && e.namespace_uri.as_deref()
                                    == Some("http://www.w3.org/1999/xhtml")
                        })
                    })
                    .and_then(|de| {
                        rt.doc.element_children(de).into_iter().find(|&c| {
                            rt.doc.as_element(c).is_some_and(|e| {
                                e.namespace_uri.as_deref()
                                    == Some("http://www.w3.org/1999/xhtml")
                                    && matches!(e.local_name(), "body" | "frameset")
                            })
                        })
                    });
                return Some(Ok(b
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "activeElement" => {
                if let Some(id) = crate::frames::live::focused(rt, nid) {
                    return Some(Ok(wrap_dom_node(rt, id)));
                }
                let active = crate::realms::focused_node_for_root(rt, nid).or_else(|| {
                    doc_el.and_then(|de| {
                        rt.doc.element_children(de).into_iter().find(|&c| {
                            rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("body")
                        })
                    })
                });
                return Some(Ok(active
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "head" => {
                let h = doc_el
                    .filter(|&de| {
                        rt.doc.as_element(de).is_some_and(|e| {
                            e.local_name() == "html"
                                && e.namespace_uri.as_deref()
                                    == Some("http://www.w3.org/1999/xhtml")
                        })
                    })
                    .and_then(|de| {
                        rt.doc.element_children(de).into_iter().find(|&c| {
                            rt.doc.as_element(c).is_some_and(|e| {
                                e.namespace_uri.as_deref()
                                    == Some("http://www.w3.org/1999/xhtml")
                                    && e.local_name() == "head"
                            })
                        })
                    });
                return Some(Ok(h
                    .map(|id| wrap_dom_node(rt, id))
                    .unwrap_or(JsVal::Null)));
            }
            "title" => {
                let text = rt.doc.document_title(nid).unwrap_or_default();
                return Some(Ok(JsVal::str(text)));
            }
            "forms" => return Some(Ok(lists::cached(rt, nid, "forms", Source::Tag("form".into())))),
            "scripts" => return Some(Ok(lists::cached(rt, nid, "scripts", Source::Tag("script".into())))),
            "images" => return Some(Ok(lists::cached(rt, nid, "images", Source::Tag("img".into())))),
            "all" => return Some(Ok(lists::cached(rt, nid, "all", Source::All))),
            "links" => return Some(Ok(lists::cached(rt, nid, "links", Source::Links))),
            "styleSheets" => {
                let style_nodes: Vec<NodeId> = rt
                    .doc
                    .descendants(nid)
                    .into_iter()
                    .filter(|&c| {
                        rt.doc.as_element(c).is_some_and(|e| {
                            e.tag_name == "style"
                                || (e.tag_name == "link"
                                    && e.get_attr("rel")
                                        .is_some_and(|r| r.eq_ignore_ascii_case("stylesheet")))
                        })
                    })
                    .collect();
                let mut sheets = Vec::with_capacity(style_nodes.len());
                for snid in style_nodes {
                    sheets.push(create_stylesheet_obj(rt, snid));
                }
                return Some(Ok(JsVal::Object(rt.alloc_array(sheets))));
            }
            "cookie" => {
                // RFC 6265: strictly hide `HttpOnly` cookies from JavaScript!
                // Active same-origin in-heap child documents inherit the creator's cookie URL;
                // detached/document-less documents return empty string.
                if nid == rt.doc.root() || rt.realms.active_realm_for_doc(nid).is_some() {
                    let c = rt.http_client.cookies.cookie_header_for_js(&rt.base_url);
                    return Some(Ok(JsVal::str(c)));
                }
                return Some(Ok(JsVal::str("")));
            }
            _ => {}
        }
    }

    match key {
        "sheet" if rt.doc.as_element(nid).is_some_and(|e| matches!(e.tag_name.as_str(), "style" | "link")) => {
            let linked = rt.doc.as_element(nid).is_some_and(|e| {
                e.tag_name == "style" || e.get_attr("rel").is_some_and(|r| r.eq_ignore_ascii_case("stylesheet"))
            });
            if linked && connected_document(&rt.doc, nid).is_some() {
                Some(Ok(create_stylesheet_obj(rt, nid)))
            } else {
                Some(Ok(JsVal::Null))
            }
        }
        "attributes" if rt.doc.as_element(nid).is_some() =>
            Some(Ok(crate::attributes::map(rt, nid))),
        "isConnected" => Some(Ok(JsVal::Bool(connected_document(&rt.doc, nid).is_some()))),
        "ownerDocument" => {
            if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) {
                return Some(Ok(JsVal::Null));
            }
            let od = rt.doc.nodes[nid.0].owner_doc;
            if od == rt.doc.root() {
                Some(Ok(JsVal::Object(rt.realms.main_doc_obj())))
            } else if let Some(doc_obj) = rt.realms.doc_obj_for_root(od) {
                Some(Ok(JsVal::Object(doc_obj)))
            } else {
                Some(Ok(wrap_sub_document(rt, od)))
            }
        }
        "tagName" | "nodeName" => {
            if key == "tagName" && rt.doc.as_element(nid).is_none() {
                return None;
            }
            let name = match &rt.doc.nodes[nid.0].kind {
                NodeKind::Element(el) => {
                    let owner_doc = rt.doc.nodes[nid.0].owner_doc;
                    if el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                        && rt.doc.is_html_doc(owner_doc)
                    {
                        el.qualified_name.to_ascii_uppercase()
                    } else {
                        el.qualified_name.clone()
                    }
                }
                NodeKind::Text(_) => {
                    if rt.doc.is_cdata(nid) {
                        String::from("#cdata-section")
                    } else {
                        String::from("#text")
                    }
                }
                NodeKind::Comment(_) => {
                    if let Some(target) = rt.doc.pi_target(nid) {
                        target.to_owned()
                    } else {
                        String::from("#comment")
                    }
                }
                NodeKind::Document => String::from("#document"),
                NodeKind::DocumentFragment => String::from("#document-fragment"),
                NodeKind::Doctype(dt) => dt.name.clone(),
            };
            Some(Ok(JsVal::str(name)))
        }
        "target" if rt.doc.pi_target(nid).is_some() => {
            Some(Ok(JsVal::str(rt.doc.pi_target(nid).unwrap_or_default())))
        }
        "prefix" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(el) => Some(Ok(el
                .prefix()
                .map(JsVal::str)
                .unwrap_or(JsVal::Null))),
            _ => Some(Ok(JsVal::Null)),
        },
        "localName" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(el) => Some(Ok(JsVal::str(el.local_name()))),
            _ => Some(Ok(JsVal::Null)),
        },
        "namespaceURI" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Element(el) => Some(Ok(el
                .namespace_uri
                .as_deref()
                .map(JsVal::str)
                .unwrap_or(JsVal::Null))),
            _ => Some(Ok(JsVal::Null)),
        },
        "publicId" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype(dt) => Some(Ok(JsVal::str(dt.public_id.clone()))),
            _ => None,
        },
        "systemId" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype(dt) => Some(Ok(JsVal::str(dt.system_id.clone()))),
            _ => None,
        },
        "internalSubset" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype(_) => Some(Ok(JsVal::Null)),
            _ => None,
        },
        "id" => Some(Ok(JsVal::str(
            rt.doc
                .as_element(nid)
                .and_then(|e| e.id.clone())
                .unwrap_or_default(),
        ))),
        "className" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, "class").unwrap_or_default(),
        ))),
        "text"
            if rt
                .doc
                .as_element(nid)
                .is_some_and(|el| matches!(el.tag_name.as_str(), "script" | "option" | "a")) =>
        {
            let is_sc = rt
                .doc
                .as_element(nid)
                .is_some_and(|el| el.tag_name == "script");
            let s = if is_sc {
                rt.doc.child_text_content(nid)
            } else {
                rt.doc.text_content(nid)
            };
            Some(Ok(JsVal::str(s)))
        }
        "async" if is_html_script(rt, nid) => Some(Ok(JsVal::Bool(script_is_async(rt, nid)))),
        "defer" if is_html_script(rt, nid) => Some(Ok(JsVal::Bool(rt.doc.get_attribute(nid, "defer").is_some()))),
        "noModule" if is_html_script(rt, nid) => Some(Ok(JsVal::Bool(rt.doc.get_attribute(nid, "nomodule").is_some()))),
        "nonce" => Some(Ok(JsVal::str(rt.doc.get_attribute(nid, "nonce").unwrap_or_default()))),
        "textContent" | "innerText" => {
            if key == "textContent"
                && matches!(
                    rt.doc.nodes[nid.0].kind,
                    NodeKind::Document | NodeKind::Doctype(_)
                )
            {
                return Some(Ok(JsVal::Null));
            }
            Some(Ok(JsVal::str(rt.doc.text_content(nid))))
        }
        "data" | "nodeValue" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Text(t) | NodeKind::Comment(t) => Some(Ok(JsVal::str(t.clone()))),
            NodeKind::Element(el) if key == "data" && el.tag_name == "object" => {
                let raw = el.get_attr("data").unwrap_or("");
                if raw.is_empty() {
                    Some(Ok(JsVal::str("")))
                } else {
                    let resolved = rt
                        .base_url
                        .join(raw)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| raw.to_owned());
                    Some(Ok(JsVal::str(resolved)))
                }
            }
            _ if key == "nodeValue" => Some(Ok(JsVal::Null)),
            _ => None, // data on ordinary elements is a script property.
        },
        "length" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Text(t) | NodeKind::Comment(t) => {
                Some(Ok(JsVal::Number(JsString::utf16_len_str(t) as f64)))
            }
            NodeKind::Element(el) if el.tag_name == "form" => {
                let n = collect_form_controls(&rt.doc, nid).len();
                Some(Ok(JsVal::Number(n as f64)))
            }
            NodeKind::Element(el) if el.tag_name == "select" => {
                let n = collect_select_options(&rt.doc, nid).len();
                Some(Ok(JsVal::Number(n as f64)))
            }
            _ => None,
        },
        "caption" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                return Some(Ok(direct_child_with_tag(&rt.doc, nid, "caption")
                    .map(|c| wrap_dom_node(rt, c))
                    .unwrap_or(JsVal::Null)));
            }
            None
        }
        "tHead" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                return Some(Ok(direct_child_with_tag(&rt.doc, nid, "thead")
                    .map(|c| wrap_dom_node(rt, c))
                    .unwrap_or(JsVal::Null)));
            }
            None
        }
        "tFoot" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                return Some(Ok(direct_child_with_tag(&rt.doc, nid, "tfoot")
                    .map(|c| wrap_dom_node(rt, c))
                    .unwrap_or(JsVal::Null)));
            }
            None
        }
        "tBodies" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let bodies: Vec<JsVal> = rt
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tbody"))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|c| wrap_dom_node(rt, c))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(bodies))));
            }
            None
        }
        "rows" => {
            let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str());
            match tag {
                Some("table") => {
                    let rows: Vec<JsVal> = collect_table_rows(&rt.doc, nid)
                        .into_iter()
                        .map(|r| wrap_dom_node(rt, r))
                        .collect();
                    Some(Ok(JsVal::Object(rt.alloc_array(rows))))
                }
                Some("thead" | "tbody" | "tfoot") => {
                    let rows: Vec<JsVal> = rt
                        .doc
                        .element_children(nid)
                        .into_iter()
                        .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|r| wrap_dom_node(rt, r))
                        .collect();
                    Some(Ok(JsVal::Object(rt.alloc_array(rows))))
                }
                _ => None,
            }
        }
        "cells" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("tr") {
                let cells: Vec<JsVal> = rt
                    .doc
                    .element_children(nid)
                    .into_iter()
                    .filter(|&c| {
                        matches!(
                            rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                            Some("td" | "th")
                        )
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|c| wrap_dom_node(rt, c))
                    .collect();
                return Some(Ok(JsVal::Object(rt.alloc_array(cells))));
            }
            None
        }
        "rowIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("tr") {
                let parent = rt.doc.nodes[nid.0].parent;
                let table_opt = parent.and_then(|p| {
                    let ptag = rt.doc.as_element(p).map(|e| e.tag_name.as_str());
                    if ptag == Some("table") {
                        Some(p)
                    } else if matches!(ptag, Some("thead" | "tbody" | "tfoot")) {
                        rt.doc.nodes[p.0].parent.filter(|&gp| {
                            rt.doc.as_element(gp).map(|e| e.tag_name.as_str()) == Some("table")
                        })
                    } else {
                        None
                    }
                });
                let idx = table_opt
                    .and_then(|t| collect_table_rows(&rt.doc, t).iter().position(|&r| r == nid))
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                return Some(Ok(JsVal::Number(idx)));
            }
            None
        }
        "sectionRowIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("tr") {
                let idx = rt.doc.nodes[nid.0]
                    .parent
                    .and_then(|p| {
                        rt.doc
                            .element_children(p)
                            .into_iter()
                            .filter(|&c| rt.doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("tr"))
                            .position(|r| r == nid)
                    })
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                return Some(Ok(JsVal::Number(idx)));
            }
            None
        }
        "files" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "input") =>
            Some(Ok(crate::blob::file_list(rt,nid))),
        "elements" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "form") =>
            Some(Ok(lists::cached(rt, nid, "elements", Source::Controls))),
        "options" if rt.doc.as_element(nid).is_some_and(|e| matches!(e.tag_name.as_str(), "select" | "datalist")) =>
            Some(Ok(lists::cached(rt, nid, "options", Source::Options))),
        "selectedOptions" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "select") =>
            Some(Ok(lists::cached(rt, nid, "selectedOptions", Source::Selected))),
        "selectedIndex" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("select") {
                let opts = collect_select_options(&rt.doc, nid);
                if opts.is_empty() {
                    return Some(Ok(JsVal::Number(-1.0)));
                }
                let selected = crate::forms::selected(&rt.doc, nid);
                let index = opts.iter().position(|id| selected.contains(id)).map_or(-1.0, |i| i as f64);
                return Some(Ok(JsVal::Number(index)));
            }
            None
        }
        "defaultSelected" => {
            if let Some(el) = rt.doc.as_element(nid)
                && el.tag_name == "option"
            {
                return Some(Ok(JsVal::Bool(
                    el.default_selected || el.get_attr("selected").is_some(),
                )));
            }
            None
        }
        "selected" => {
            if let Some(el) = rt.doc.as_element(nid)
                && el.tag_name == "option"
            {
                let selected = rt.doc.ancestors(nid).into_iter()
                    .find(|&p| rt.doc.as_element(p).is_some_and(|e| e.tag_name == "select"))
                    .map_or(el.selected, |p| crate::forms::selected(&rt.doc, p).contains(&nid));
                return Some(Ok(JsVal::Bool(selected)));
            }
            None
        }
        "innerHTML" => Some(Ok(JsVal::str(rt.doc.inner_html(nid)))),
        "outerHTML" => Some(Ok(JsVal::str(rt.doc.outer_html(nid)))),
        "selectionStart" | "selectionEnd" | "selectionDirection" => {
            let el = rt.doc.as_element(nid)?;
            if !matches!(el.tag_name.as_str(), "input" | "textarea") {
                return None;
            }
            if !selection_info(rt, nid).is_some_and(|(_, supported, _)| supported) {
                return Some(Ok(JsVal::Null));
            }
            let (start, end, backward) = dom_selection_utf16(el);
            Some(Ok(match key {
                "selectionStart" => JsVal::Number(start as f64),
                "selectionEnd" => JsVal::Number(end as f64),
                _ => JsVal::str(if backward { "backward" } else { "forward" }),
            }))
        }
        "textLength" => {
            let el = rt.doc.as_element(nid)?;
            if el.tag_name != "textarea" {
                return None;
            }
            Some(Ok(JsVal::Number(
                JsString::utf16_len_str(&el.input_value) as f64,
            )))
        }
        "defaultChecked" if rt
            .doc
            .as_element(nid)
            .is_some_and(|e| e.tag_name == "input") =>
        {
            Some(Ok(JsVal::Bool(
                rt.doc.get_attribute(nid, "checked").is_some(),
            )))
        }
        "indeterminate" if rt
            .doc
            .as_element(nid)
            .is_some_and(|e| e.tag_name == "input") =>
        {
            Some(Ok(JsVal::Bool(
                rt.doc.as_element(nid).is_some_and(|e| e.indeterminate),
            )))
        }
        "labels" if rt.doc.as_element(nid).is_some_and(|e| {
            matches!(
                e.tag_name.as_str(),
                "input" | "select" | "button" | "textarea" | "meter" | "output" | "progress"
            )
        }) =>
        {
            let hidden_input = rt.doc.as_element(nid).is_some_and(|e| {
                e.tag_name == "input" && crate::forms::control_kind(e) == "hidden"
            });
            if hidden_input {
                Some(Ok(JsVal::Null))
            } else {
                Some(Ok(lists::cached(rt, nid, "labels", Source::Labels)))
            }
        }
        "control" if rt
            .doc
            .as_element(nid)
            .is_some_and(|e| e.tag_name == "label") =>
        {
            Some(Ok(crate::forms::label_control(&rt.doc, nid)
                .map(|cid| wrap_dom_node(rt, cid))
                .unwrap_or(JsVal::Null)))
        }
        "readOnly" | "required" | "multiple" | "noValidate" | "formNoValidate" => Some(Ok(JsVal::Bool(rt.doc.get_attribute(nid, key).is_some()))),
        "maxLength" | "minLength" => Some(Ok(JsVal::Number(
            rt.doc.get_attribute(nid, key).and_then(|s| s.parse::<u32>().ok()).map_or(-1.0, f64::from)
        ))),
        "form" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "label") => {
            let form = crate::forms::label_control(&rt.doc, nid)
                .filter(|&cid| crate::forms::is_form_associated(&rt.doc, cid))
                .and_then(|cid| crate::forms::owner(&rt.doc, cid));
            Some(Ok(form.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)))
        }
        "form" if rt.doc.as_element(nid).is_some_and(|e| matches!(e.tag_name.as_str(), "input" | "select" | "button" | "textarea" | "fieldset" | "output")) =>
            Some(Ok(crate::forms::owner(&rt.doc, nid).map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null))),
        "value" => {
            let tag = rt.doc.as_element(nid).map(|e| e.tag_name.clone()).unwrap_or_default();
            Some(Ok(match tag.as_str() {
                "progress" => JsVal::Number(rt.doc.as_element(nid).unwrap().progress_value()),
                "meter" => JsVal::Number(rt.doc.as_element(nid).unwrap().meter_spec().value),
                "output" => JsVal::str(rt.doc.text_content(nid)),
                _ => JsVal::str(crate::forms::value(&rt.doc, nid)),
            }))
        }
        // `defaultValue` is the `value` attribute of an `input` and the raw
        // value of a `textarea` (Chrome 159, textarea_default_159.py).
        "defaultValue" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "textarea") => {
            Some(Ok(JsVal::str(rt.doc.textarea_raw_value(nid))))
        }
        "defaultValue" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "input") => {
            Some(Ok(JsVal::str(rt.doc.get_attribute(nid, "value").unwrap_or_default())))
        }
        "defaultValue" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "output") => {
            Some(Ok(JsVal::str(crate::forms::output_default_value(rt, nid))))
        }
        "position" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "progress") => {
            Some(Ok(JsVal::Number(rt.doc.as_element(nid).unwrap().progress_position())))
        }
        "max" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "progress") => {
            Some(Ok(JsVal::Number(rt.doc.as_element(nid).unwrap().progress_max())))
        }
        "min" | "max" | "low" | "high" | "optimum"
            if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "meter") =>
        {
            let spec = rt.doc.as_element(nid).unwrap().meter_spec();
            let value = match key {
                "min" => spec.min,
                "max" => spec.max,
                "low" => spec.low,
                "high" => spec.high,
                _ => spec.optimum,
            };
            Some(Ok(JsVal::Number(value)))
        }
        "valueAsNumber" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "input") => {
            let n = rt.doc.as_element(nid).map_or(f64::NAN, |el| el.value_as_number());
            Some(Ok(JsVal::Number(n)))
        }
        "valueAsDate" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "input") => {
            let ms = rt.doc.as_element(nid).and_then(|el| el.value_as_date_ms());
            Some(Ok(match ms {
                Some(ms) if ms.is_finite() => {
                    let proto = rt.dom_interfaces.get("Date").copied();
                    JsVal::Object(rt.alloc_obj(proto, ObjectKind::Date(ms)))
                }
                _ => JsVal::Null,
            }))
        }
        "checked" => Some(Ok(JsVal::Bool(
            rt.doc.as_element(nid).map(|e| e.checked).unwrap_or(false),
        ))),
        "disabled" => Some(Ok(JsVal::Bool(
            rt.doc.as_element(nid).map(|e| e.disabled).unwrap_or(false),
        ))),
        "contentWindow" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "iframe") => {
            Some(Ok(iframe_content_window(rt, nid)))
        }
        "contentDocument" => {
            Some(Ok(iframe_content_document(rt, nid)))
        }
        "allowFullscreen" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "iframe") => {
            Some(Ok(JsVal::Bool(rt.doc.get_attribute(nid, "allowfullscreen").is_some())))
        }
        "type" => {
            let tag = rt.doc.as_element(nid).map(|e| e.tag_name.as_str()).unwrap_or("");
            let raw = rt.doc.get_attribute(nid, "type");
            let val = match (tag, raw) {
                ("button", None) => String::from("submit"),
                ("button", Some(s)) => {
                    let low = s.to_ascii_lowercase();
                    match low.as_str() {
                        "button" | "reset" | "submit" => low,
                        _ => String::from("submit"),
                    }
                }
                ("input", None) => String::from("text"),
                ("input", Some(s)) => crate::forms::sanitize_input_type(Some(s.as_str())),
                (_, Some(s)) => s,
                (_, None) => String::new(),
            };
            Some(Ok(JsVal::str(val)))
        }
        "htmlFor" => {
            if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "output") {
                return Some(Ok(crate::element_maps::cached(rt, nid, "htmlFor")));
            }
            Some(Ok(JsVal::str(
                rt.doc.get_attribute(nid, "for").unwrap_or_default(),
            )))
        }
        "httpEquiv" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, "http-equiv").unwrap_or_default(),
        ))),
        "name" => match &rt.doc.nodes[nid.0].kind {
            NodeKind::Doctype(dt) => Some(Ok(JsVal::str(dt.name.clone()))),
            _ => Some(Ok(JsVal::str(
                rt.doc.get_attribute(nid, "name").unwrap_or_default(),
            ))),
        },
        "href" | "src" | "action" => {
            let raw = rt.doc.get_attribute(nid, key);
            let href = match raw {
                None if key != "action" => String::new(),
                _ => {
                    let value = raw.unwrap_or_default();
                    rt.node_base_url(nid).join(&value).map(|u| u.to_string()).unwrap_or(value)
                }
            };
            Some(Ok(JsVal::str(href)))
        }
        "method" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "form") => {
            let method = rt.doc.get_attribute(nid, key).unwrap_or_default().to_ascii_lowercase();
            Some(Ok(JsVal::str(match method.as_str() { "post" | "dialog" => method, _ => "get".into() })))
        }
        "placeholder" | "lang" | "title" | "dir" | "alt" | "rel" | "method" => Some(Ok(JsVal::str(
            rt.doc.get_attribute(nid, key).unwrap_or_default(),
        ))),
        "width" => {
            if let Some(el) = rt.doc.as_element(nid) {
                if el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
                {
                    let val = el
                        .get_attr("width")
                        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                        .unwrap_or(0.0);
                    return Some(Ok(create_svg_animated_length(rt, val)));
                }
                if el.tag_name == "canvas" {
                    return Some(Ok(JsVal::Number(canvas_dimensions(rt, nid).0 as f64)));
                }
            }
            let w = rt.node_bounds.get(&nid).map(|b| b.2).unwrap_or(0.0);
            Some(Ok(JsVal::Number(w as f64)))
        }
        "height" => {
            if let Some(el) = rt.doc.as_element(nid) {
                if el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg")
                {
                    let val = el
                        .get_attr("height")
                        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                        .unwrap_or(0.0);
                    return Some(Ok(create_svg_animated_length(rt, val)));
                }
                if el.tag_name == "canvas" {
                    return Some(Ok(JsVal::Number(canvas_dimensions(rt, nid).1 as f64)));
                }
            }
            let h = rt.node_bounds.get(&nid).map(|b| b.3).unwrap_or(0.0);
            Some(Ok(JsVal::Number(h as f64)))
        }
        "x" | "y" => {
            if let Some(el) = rt.doc.as_element(nid)
                && (el.namespace == Namespace::Svg
                    || el.namespace_uri.as_deref() == Some("http://www.w3.org/2000/svg"))
            {
                let val = el
                    .get_attr(key)
                    .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
                    .unwrap_or(0.0);
                return Some(Ok(create_svg_animated_length(rt, val)));
            }
            None
        }
        "childElementCount" => Some(Ok(JsVal::Number(rt.doc.element_children(nid).len() as f64))),
        "nextElementSibling" | "previousElementSibling" => {
            let next=|n:NodeId|if key=="nextElementSibling"{rt.doc.nodes[n.0].next_sibling}else{rt.doc.nodes[n.0].prev_sibling};
            let mut sibling=next(nid);
            while let Some(n)=sibling && rt.doc.as_element(n).is_none(){sibling=next(n);}
            Some(Ok(sibling.map(|n|wrap_dom_node(rt,n)).unwrap_or(JsVal::Null)))
        }
        "parentNode" | "parentElement" => Some(Ok(rt.doc.nodes[nid.0]
            .parent.filter(|&p|key=="parentNode" || rt.doc.as_element(p).is_some())
            .map(|p| wrap_dom_node(rt, p))
            .unwrap_or(JsVal::Null))),
        "firstChild" => Some(Ok(rt.doc.nodes[nid.0]
            .first_child
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "lastChild" => Some(Ok(rt.doc.nodes[nid.0]
            .last_child
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "nextSibling" => Some(Ok(rt.doc.nodes[nid.0]
            .next_sibling
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "previousSibling" => Some(Ok(rt.doc.nodes[nid.0]
            .prev_sibling
            .map(|c| wrap_dom_node(rt, c))
            .unwrap_or(JsVal::Null))),
        "firstElementChild" => {
            let c = rt.doc.child_ids(nid).find(|&id| rt.doc.as_element(id).is_some());
            Some(Ok(c.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)))
        }
        "lastElementChild" => {
            let mut c = rt.doc.nodes[nid.0].last_child;
            while let Some(id) = c && rt.doc.as_element(id).is_none() {
                c = rt.doc.nodes[id.0].prev_sibling;
            }
            Some(Ok(c.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null)))
        }
        "children" => Some(Ok(lists::cached(rt, nid, "children", Source::Children))),
        "childNodes" => Some(Ok(lists::cached(rt, nid, "childNodes", Source::ChildNodes))),
        "style" => Some(Ok(crate::element_maps::cached(rt,nid,"CSSStyleDeclaration"))),
        "classList" => Some(Ok(crate::element_maps::cached(rt,nid,"DOMTokenList"))),
        "dataset" => Some(Ok(crate::element_maps::cached(rt,nid,"DOMStringMap"))),
        _ => None,
    }
}

fn set_progress_number_prop(
    rt: &mut JsRuntime,
    nid: NodeId,
    key: &str,
    val: &JsVal,
) -> Result<bool, JsVal> {
    let n = rt.number_checked(val)?;
    if !n.is_finite() {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to set the '{key}' property on 'HTMLProgressElement': The provided double value is non-finite."
        )));
    }
    if key == "value" {
        let reflected = if n < 0.0 { 0.0 } else { n };
        rt.doc
            .set_attribute(nid, "value", &crate::vm::format_js_number(reflected));
    } else if n > 0.0 {
        rt.doc
            .set_attribute(nid, "max", &crate::vm::format_js_number(n));
    } else {
        rt.doc.remove_attribute(nid, "max");
    }
    rt.doc.mark_tree_mutated(nid);
    rt.dom_mutated = true;
    Ok(true)
}

fn set_meter_number_prop(
    rt: &mut JsRuntime,
    nid: NodeId,
    key: &str,
    val: &JsVal,
) -> Result<bool, JsVal> {
    let n = rt.number_checked(val)?;
    if !n.is_finite() {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to set the '{key}' property on 'HTMLMeterElement': The provided double value is non-finite."
        )));
    }
    rt.doc
        .set_attribute(nid, key, &crate::vm::format_js_number(n));
    rt.doc.mark_tree_mutated(nid);
    rt.dom_mutated = true;
    Ok(true)
}

pub fn set_dom_node_prop(
    rt: &mut JsRuntime,
    nid: NodeId,
    key: &str,
    val: JsVal,
) -> Result<bool, JsVal> {
    // Live iframe mirrors must forward assignments to the owning child
    // runtime before local control-specific setters run.
    if let Some(result) = crate::frames::live::write(rt, nid, key, &val) {
        return result;
    }
    if let Some(tag) = rt.doc.as_element(nid).map(|e| e.tag_name.clone()) {
        match (tag.as_str(), key) {
            ("output", "value") => {
                let s = rt.checked_text(&val)?.to_string();
                crate::forms::set_output_value(rt, nid, &s);
                return Ok(true);
            }
            ("output", "defaultValue") => {
                let s = rt.checked_text(&val)?.to_string();
                crate::forms::set_output_default_value(rt, nid, &s);
                return Ok(true);
            }
            ("progress", "value" | "max") => {
                return set_progress_number_prop(rt, nid, key, &val);
            }
            ("meter", "value" | "min" | "max" | "low" | "high" | "optimum") => {
                return set_meter_number_prop(rt, nid, key, &val);
            }
            ("progress" | "meter", "name" | "disabled") => return Ok(false),
            _ => {}
        }
    }
    if key == "tabIndex" && rt.doc.as_element(nid).is_some() {
        // Web IDL `long`: ToNumber (errors propagate), then the ECMAScript
        // modulo-2^32 conversion, so `el.tabIndex = 4294967295` stores `-1`.
        let number = rt.number_checked(&val)?;
        let long = JsVal::Number(number).to_i32();
        rt.doc.set_attribute(nid, "tabindex", &long.to_string());
        rt.dom_mutated = true;
        return Ok(true);
    }
    if key == "designMode" && matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) {
        let raw = rt.val_to_string(&val);
        if raw.eq_ignore_ascii_case("on") {
            rt.design_mode_docs.insert(nid, true);
        } else {
            rt.design_mode_docs.remove(&nid);
        }
        return Ok(true);
    }
    if key == "contentEditable"
        && rt
            .doc
            .as_element(nid)
            .is_some_and(|el| el.namespace == Namespace::Html)
    {
        let raw = rt.val_to_string(&val);
        if raw.eq_ignore_ascii_case("inherit") {
            rt.doc.remove_attribute(nid, "contenteditable");
        } else if raw.eq_ignore_ascii_case("true") {
            rt.doc.set_attribute(nid, "contenteditable", "true");
        } else if raw.eq_ignore_ascii_case("false") {
            rt.doc.set_attribute(nid, "contenteditable", "false");
        } else if raw.eq_ignore_ascii_case("plaintext-only") {
            rt.doc.set_attribute(nid, "contenteditable", "plaintext-only");
        } else {
            return Err(rt.throw_str(format!(
                "SyntaxError: Failed to set the 'contentEditable' property on 'HTMLElement': The value provided ('{raw}') is not one of 'true', 'false', 'plaintext-only', or 'inherit'."
            )));
        }
        rt.dom_mutated = true;
        return Ok(true);
    }
    if key == "classList" {
        crate::element_maps::set_value(rt,nid,&val);
        return Ok(true);
    }
    if key == "style" {
        set_dom_style_prop(rt,nid,"cssText",&val);
        return Ok(true);
    }
    if key=="files" && rt.doc.as_element(nid).is_some_and(|e| e.tag_name=="input") {
        crate::blob::assign_files(rt,nid,val)?;
        return Ok(true);
    }
    if crate::media::set(rt,nid,key,&val)? {return Ok(true);}
    if crate::url_api::link_set(rt, nid, key, &val) { return Ok(true); }
    if crate::view::set(rt, nid, key, &val) { return Ok(true); }
    if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) && key == "body" {
        let new_nid = if matches!(val, JsVal::Null) {
            None
        } else {
            let Some(cid) = unwrap_dom_node(rt, &val).filter(|&id| {
                rt.doc.as_element(id).is_some_and(|e| {
                    e.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                })
            }) else {
                return Err(rt.throw_str(
                    "TypeError: Failed to set the 'body' property on 'Document': The provided value is not of type 'HTMLElement'.",
                ));
            };
            Some(cid)
        };
        let Some(new_body) = new_nid.filter(|&id| {
            rt.doc
                .as_element(id)
                .is_some_and(|e| matches!(e.local_name(), "body" | "frameset"))
        }) else {
            return Err(throw_dom_exception(rt, 3, "HierarchyRequestError"));
        };
        let doc_el = rt.doc.element_children(nid).into_iter().next();
        let existing_body = doc_el
            .filter(|&de| {
                rt.doc.as_element(de).is_some_and(|e| {
                    e.local_name() == "html"
                        && e.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                })
            })
            .and_then(|de| {
                rt.doc.element_children(de).into_iter().find(|&c| {
                    rt.doc.as_element(c).is_some_and(|e| {
                        e.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                            && matches!(e.local_name(), "body" | "frameset")
                    })
                })
            });
        if existing_body == Some(new_body) {
            return Ok(true);
        }
        let Some(root_el) = doc_el else {
            return Err(throw_dom_exception(rt, 3, "HierarchyRequestError"));
        };
        if new_body == root_el || rt.doc.ancestors(root_el).contains(&new_body) {
            return Err(throw_dom_exception(rt, 3, "HierarchyRequestError"));
        }
        let prev_doc = rt.doc.nodes[new_body.0].owner_doc;
        if prev_doc != nid {
            crate::frames::live::adopt_out_of_mirror(rt, new_body, nid);
        } else {
            crate::frames::live::detach_in_mirror(rt, new_body);
        }
        if rt.doc.nodes[new_body.0].parent.is_some() {
            crate::dom_traversal_range::notify_dom_pre_remove(rt, new_body);
            rt.doc.detach(new_body);
        }
        if let Some(old_body) = existing_body {
            crate::frames::live::detach_in_mirror(rt, old_body);
            crate::dom_traversal_range::notify_dom_pre_remove(rt, old_body);
            crate::realms::detach_subtree(rt, old_body);
            let next_sib = rt.doc.nodes[old_body.0].next_sibling;
            rt.doc.detach(old_body);
            rt.doc.insert_before(root_el, new_body, next_sib);
        } else {
            rt.doc.append_child(root_el, new_body);
        }
        if prev_doc != nid {
            crate::attributes::adopt_subtree_attrs(rt, new_body, nid);
        }
        crate::frames::live::insert_into_mirror(rt, root_el, new_body, rt.doc.nodes[new_body.0].next_sibling);
        process_connected_nodes(rt, new_body);
        rt.dom_mutated = true;
        return Ok(true);
    }

    if nid == rt.doc.root() {
        match key {
            "location" => {
                let raw = rt.checked_text(&val)?.to_string();
                crate::realms::navigate_location(rt, 0, raw, false)?;
                return Ok(true);
            }
            "title" => {
                let s = rt.val_to_string(&val);
                rt.doc.set_title(&s);
                rt.dom_mutated = true;
                return Ok(true);
            }
            "cookie" => {
                let s = rt.val_to_string(&val);
                let _ = rt.http_client.cookies.store_from_js(&rt.base_url, &s);
                return Ok(true);
            }
            _ => {}
        }
    }

    if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Document) && nid != rt.doc.root() {
        if key == "location" {
            if let Some(realm) = rt.realms.active_realm_for_doc(nid) {
                let raw = rt.checked_text(&val)?.to_string();
                crate::realms::navigate_location(rt, realm, raw, false)?;
            } else if rt.frames.has_mirror(nid) {
                let raw = rt.checked_text(&val)?.to_string();
                if let Some(res) = crate::frames::navigate_mirrored_doc(rt, nid, raw) {
                    res?;
                }
            } else {
                return Err(rt.throw_str(
                    "TypeError: Cannot set properties of null (setting 'href')",
                ));
            }
            return Ok(true);
        }
        if key == "cookie" {
            if rt.realms.active_realm_for_doc(nid).is_some() {
                let s = rt.val_to_string(&val);
                let _ = rt.http_client.cookies.store_from_js(&rt.base_url, &s);
            }
            return Ok(true);
        }
        if key == "title" {
            let s = rt.val_to_string(&val);
            let title_el = rt
                .doc
                .descendant_ids(nid)
                .find(|&id| rt.doc.as_element(id).is_some_and(|e| e.tag_name == "title"));
            if let Some(title_el) = title_el {
                crate::realms::detach_children(rt, title_el);
                rt.doc.set_text_content(title_el, &s);
            } else {
                let head_el = rt
                    .doc
                    .descendant_ids(nid)
                    .find(|&id| rt.doc.as_element(id).is_some_and(|e| e.tag_name == "head"));
                if let Some(head_el) = head_el {
                    let title_el = rt.doc.create_element("title", Namespace::Html, Vec::new());
                    rt.doc.nodes[title_el.0].owner_doc = nid;
                    let tn = rt.doc.create_text(&s);
                    rt.doc.nodes[tn.0].owner_doc = nid;
                    rt.doc.append_child(title_el, tn);
                    rt.doc.append_child(head_el, title_el);
                }
            }
            rt.dom_mutated = true;
            return Ok(true);
        }
    }

    if let Some(attr) = reflected_attribute(rt, nid, key) {
        let s = crate::trusted::attribute(rt,nid,attr,&val)?;
        rt.doc.set_attribute(nid, attr, &s);
        rt.image_attr_changed(nid,attr);
        crate::realms::on_iframe_attr_changed(rt, nid, attr);
        rt.dom_mutated = true;
        return Ok(true);
    }
    if key == "hidden" && rt.doc.as_element(nid).is_some_and(|el| el.namespace == Namespace::Html) {
        if matches!(&val, JsVal::Str(v) if v.eq_ignore_ascii_case("until-found")) {
            rt.doc.set_attribute(nid, "hidden", "until-found");
        } else if val.to_bool() {
            rt.doc.set_attribute(nid, "hidden", "");
        } else {
            rt.doc.remove_attribute(nid, "hidden");
        }
        rt.dom_mutated = true;
        return Ok(true);
    }
    // Store on* handlers as own properties. They must not replace the list
    // of independent callbacks registered through addEventListener.
    match key {
        "id" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "id", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "className" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "class", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "textContent" | "innerText" | "text"
            if key != "text"
                || rt
                    .doc
                    .as_element(nid)
                    .is_some_and(|el| matches!(el.tag_name.as_str(), "script" | "option" | "a")) =>
        {
            if key == "textContent"
                && matches!(
                    rt.doc.nodes[nid.0].kind,
                    NodeKind::Document | NodeKind::Doctype(_)
                )
            {
                return Ok(true);
            }
            let s = crate::trusted::script_text(rt, nid, key, &val)?;
            if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Text(_) | NodeKind::Comment(_)) {
                let len = crate::dom_traversal_range::node_length(&rt.doc, nid);
                crate::character_data::replace_data_with_mirror(rt, nid, 0, len, &s)?;
                rt.dom_mutated = true;
                return Ok(true);
            }
            for c in rt.doc.children(nid) {
                crate::realms::detach_subtree(rt, c);
            }
            rt.doc.set_text_content(nid, &s);
            prepare_created_script(rt, nid);
            rt.dom_mutated = true;
            Ok(true)
        }
        "data" | "nodeValue" => {
            if !matches!(rt.doc.nodes[nid.0].kind,NodeKind::Text(_)|NodeKind::Comment(_))
                && !(key=="data" && rt.doc.as_element(nid).is_some_and(|el|el.tag_name=="object")){
                return Ok(key=="nodeValue");
            }
            let s = rt.val_to_string(&val);
            if matches!(rt.doc.nodes[nid.0].kind, NodeKind::Text(_) | NodeKind::Comment(_)) {
                let data = if (key == "nodeValue"
                    && matches!(val, JsVal::Null | JsVal::Undefined))
                    || (key == "data" && matches!(val, JsVal::Null))
                {
                    String::new()
                } else {
                    s
                };
                let len = crate::dom_traversal_range::node_length(&rt.doc, nid);
                crate::character_data::replace_data_with_mirror(rt, nid, 0, len, &data)?;
                rt.dom_mutated = true;
                return Ok(true);
            }
            match &mut rt.doc.nodes[nid.0].kind {
                NodeKind::Element(el) if key == "data" && el.tag_name == "object" => {
                    rt.doc.set_attribute(nid, "data", &s);
                    rt.dom_mutated = true;
                    if is_connected_to_main_doc(&rt.doc, nid) {
                        queue_frame_load(rt, nid, &s, true);
                    }
                }
                _ => {}
            }
            Ok(true)
        }
        "innerHTML" | "outerHTML" => {
            let sink=if key=="outerHTML"{"Element outerHTML"}else if rt.doc.shadow(nid).is_some(){"ShadowRoot innerHTML"}else{"Element innerHTML"};
            let input=if matches!(val,JsVal::Null){JsVal::str("")}else{val};
            let s=crate::trusted::html(rt,&input,sink)?;
            if key=="outerHTML" {
                crate::children::outer_html(rt,nid,&s)?;
            }else{
                for c in rt.doc.children(nid) {
                    crate::realms::detach_subtree(rt, c);
                }
                rt.doc.set_inner_html(nid, &s);
                prepare_created_script(rt,nid);
                if crate::realms::connected_active_realm(rt, nid).is_some() {
                    for c in rt.doc.children(nid) {
                        process_connected_nodes(rt, c);
                    }
                }
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "selectionStart" | "selectionEnd" | "selectionDirection" => {
            let Some((is_textarea, supported, ty)) = selection_info(rt, nid) else {
                return Ok(false);
            };
            if !supported {
                let iface = selection_interface(is_textarea);
                return Err(rt.throw_str(format!(
                    "InvalidStateError: Failed to set the '{key}' property on '{iface}': The input element's type ('{ty}') does not support selection."
                )));
            }
            let pos = if key == "selectionDirection" {
                0
            } else {
                JsVal::Number(rt.number_checked(&val)?).to_u32() as usize
            };
            let (start, end, backward) = rt
                .doc
                .as_element(nid)
                .map(dom_selection_utf16)
                .unwrap_or((0, 0, false));
            let new_backward = if key == "selectionDirection" {
                rt.val_to_string(&val) == "backward"
            } else {
                backward
            };
            let mut changed = false;
            if let Some(el) = rt.doc.as_element_mut(nid) {
                let before = selection_snapshot(el);
                match key {
                    "selectionStart" => apply_selection(el, pos, pos.max(end), backward),
                    "selectionEnd" => apply_selection(el, start.min(pos), pos, backward),
                    _ => apply_selection(el, start, end, new_backward),
                }
                changed = selection_snapshot(el) != before;
            }
            if changed {
                rt.queue_select_event(nid);
            }
            rt.doc.mark_tree_mutated(nid);
            rt.dom_mutated = true;
            Ok(true)
        }
        "async" if is_html_script(rt, nid) => {
            rt.force_async_scripts.remove(&nid);
            if val.to_bool() {
                rt.doc.set_attribute(nid, "async", "");
            } else {
                rt.doc.remove_attribute(nid, "async");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "defer" if is_html_script(rt, nid) => {
            if val.to_bool() {
                rt.doc.set_attribute(nid, "defer", "");
            } else {
                rt.doc.remove_attribute(nid, "defer");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "noModule" if is_html_script(rt, nid) => {
            if val.to_bool() {
                rt.doc.set_attribute(nid, "nomodule", "");
            } else {
                rt.doc.remove_attribute(nid, "nomodule");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "readOnly" | "required" | "multiple" | "noValidate" | "formNoValidate" => {
            let attr = key.to_ascii_lowercase();
            if val.to_bool() { rt.doc.set_attribute(nid, &attr, ""); }
            else { rt.doc.remove_attribute(nid, &attr); }
            rt.dom_mutated = true;
            Ok(true)
        }
        "maxLength" | "minLength" => {
            rt.doc.set_attribute(nid, &key.to_ascii_lowercase(), &val.to_i32().to_string());
            rt.dom_mutated = true;
            Ok(true)
        }
        "defaultValue" => {
            let tag = rt
                .doc
                .as_element(nid)
                .map(|e| e.tag_name.clone())
                .unwrap_or_default();
            match tag.as_str() {
                "input" => {
                    let s = rt.val_to_string(&val);
                    rt.doc.set_attribute(nid, "value", &s);
                    rt.doc.mark_tree_mutated(nid);
                    rt.dom_mutated = true;
                    Ok(true)
                }
                "textarea" => {
                    let s = rt.val_to_string(&val);
                    for c in rt.doc.children(nid) {
                        crate::realms::detach_subtree(rt, c);
                    }
                    rt.doc.set_text_content(nid, &s);
                    if let Some(el) = rt.doc.as_element_mut(nid)
                        && !el.dirty_value
                    {
                        el.selection = None;
                        el.selection_backward = false;
                    }
                    rt.doc.mark_tree_mutated(nid);
                    rt.dom_mutated = true;
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        "defaultChecked" => {
            let tag = rt
                .doc
                .as_element(nid)
                .map(|e| e.tag_name.clone())
                .unwrap_or_default();
            if tag == "input" {
                let b = val.to_bool();
                if b {
                    rt.doc.set_attribute(nid, "checked", "");
                } else {
                    rt.doc.remove_attribute(nid, "checked");
                }
                let mut radio_name = None;
                if let Some(el) = rt.doc.as_element_mut(nid) {
                    el.default_checked = b;
                    // Chrome 159: changing defaultChecked updates checkedness
                    // only while the dirty checkedness flag is unset; reset()
                    // restores checkedness from the (new) default.
                    if !el.dirty_checked {
                        el.checked = b;
                        // A clean radio made checked by defaultChecked must
                        // still clear the other radios of its group, while
                        // its own dirty_checked flag stays unset.
                        if b
                            && el.tag_name == "input"
                            && el
                                .get_attr("type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        {
                            let name = el.get_attr("name").unwrap_or("");
                            if !name.is_empty() {
                                radio_name = Some(name.to_owned());
                            }
                        }
                    }
                }
                rt.doc.mark_tree_mutated(nid);
                if let Some(name) = radio_name {
                    clear_radio_group_peers(rt, nid, &name);
                }
                rt.dom_mutated = true;
                Ok(true)
            } else {
                Ok(false)
            }
        }
        "indeterminate" => {
            let tag = rt
                .doc
                .as_element(nid)
                .map(|e| e.tag_name.clone())
                .unwrap_or_default();
            if tag == "input" {
                let b = val.to_bool();
                if let Some(el) = rt.doc.as_element_mut(nid) {
                    el.indeterminate = b;
                }
                rt.doc.mark_tree_mutated(nid);
                rt.dom_mutated = true;
                Ok(true)
            } else {
                Ok(false)
            }
        }
        "value" => {
            let s = if matches!(val, JsVal::Null) { String::new() } else { rt.val_to_string(&val) };
            if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "select") {
                let chosen = crate::forms::options(&rt.doc, nid).into_iter()
                    .find(|&o| crate::forms::value(&rt.doc, o) == s);
                crate::forms::select_option(&mut rt.doc, nid, chosen);
            } else if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "option") {
                rt.doc.set_attribute(nid, "value", &s);
            } else if let Some(el) = rt.doc.as_element_mut(nid) {
                if el.is_range_control() {
                    let spec = el.range_spec();
                    let parsed = s.trim().parse::<f64>().ok().filter(|v| v.is_finite());
                    let sanitized = spec.format(parsed.unwrap_or_else(|| spec.default_value()));
                    el.assign_value(sanitized);
                } else {
                    let sanitized = if matches!(
                        el.input_kind(),
                        ferrum_html::InputKind::Number | ferrum_html::InputKind::Temporal(_)
                    ) {
                        el.sanitize_proposed_value(&s)
                    } else {
                        s
                    };
                    if el.input_value.is_empty() != sanitized.is_empty() && el.get_attr("placeholder").is_some() {
                        rt.view.invalidate();
                    }
                    el.assign_value(sanitized);
                    el.selection_initialized = true;
                }
                rt.doc.mark_tree_mutated(nid);
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "valueAsNumber" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "input") => {
            let n = val.to_number();
            if n.is_infinite() {
                return Err(rt.throw_str(
                    "TypeError: Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite.",
                ));
            }
            let kind = rt
                .doc
                .as_element(nid)
                .map(|el| el.input_kind())
                .unwrap_or(ferrum_html::InputKind::Other);
            if !matches!(
                kind,
                ferrum_html::InputKind::Range
                    | ferrum_html::InputKind::Number
                    | ferrum_html::InputKind::Temporal(_)
            ) {
                return Err(crate::errors::dom(
                    rt,
                    "InvalidStateError",
                    "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values.",
                    Some(11),
                ));
            }
            if let Some(el) = rt.doc.as_element_mut(nid) {
                if matches!(kind, ferrum_html::InputKind::Range) {
                    let spec = el.range_spec();
                    let next = spec.format(if n.is_finite() { n } else { spec.default_value() });
                    el.assign_value(next);
                } else {
                    el.set_value_as_number(n);
                }
                rt.doc.mark_tree_mutated(nid);
                rt.dom_mutated = true;
            }
            Ok(true)
        }
        "valueAsDate" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "input") => {
            let date_ms: Option<f64> = if matches!(val, JsVal::Null | JsVal::Undefined) {
                None
            } else if let JsVal::Object(o) = &val {
                let ms = match &rt.heap[o.0].kind {
                    ObjectKind::Date(ms) => Some(*ms),
                    _ => None,
                };
                match ms {
                    Some(ms) => Some(ms),
                    None => {
                        return Err(rt.throw_str(
                            "TypeError: Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.",
                        ));
                    }
                }
            } else {
                return Err(rt.throw_str(
                    "TypeError: Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.",
                ));
            };
            if rt.doc.nodes[nid.0].owner_doc != rt.doc.root()
                && let Some(supported) = crate::frames::live::invoke(rt, nid, |inner, id| {
                    let ok = inner.doc.as_element(id).is_some_and(|el| {
                        matches!(
                            el.temporal_type(),
                            Some(
                                ferrum_html::TemporalKind::Date
                                    | ferrum_html::TemporalKind::Time
                                    | ferrum_html::TemporalKind::Month
                                    | ferrum_html::TemporalKind::Week
                            )
                        )
                    });
                    if ok && let Some(el) = inner.doc.as_element_mut(id) {
                        el.set_value_as_date_ms(date_ms);
                        inner.doc.mark_tree_mutated(id);
                        inner.dom_mutated = true;
                    }
                    ok
                })
            {
                if !supported {
                    return Err(crate::errors::dom(
                        rt,
                        "InvalidStateError",
                        "Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.",
                        Some(11),
                    ));
                }
                return Ok(true);
            }
            let supported = rt.doc.as_element(nid).is_some_and(|el| {
                matches!(
                    el.temporal_type(),
                    Some(
                        ferrum_html::TemporalKind::Date
                            | ferrum_html::TemporalKind::Time
                            | ferrum_html::TemporalKind::Month
                            | ferrum_html::TemporalKind::Week
                    )
                )
            });
            if !supported {
                return Err(crate::errors::dom(
                    rt,
                    "InvalidStateError",
                    "Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.",
                    Some(11),
                ));
            }
            if let Some(el) = rt.doc.as_element_mut(nid) {
                el.set_value_as_date_ms(date_ms);
                rt.doc.mark_tree_mutated(nid);
                rt.dom_mutated = true;
            }
            Ok(true)
        }
        "checked" => {
            let b = val.to_bool();
            set_input_checked_state(rt, nid, b);
            rt.dom_mutated = true;
            Ok(true)
        }
        "disabled" => {
            let b = val.to_bool();
            if b {
                rt.doc.set_attribute(nid, "disabled", "");
            } else {
                rt.doc.remove_attribute(nid, "disabled");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "allowFullscreen" if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "iframe") => {
            if val.to_bool() {
                rt.doc.set_attribute(nid, "allowfullscreen", "");
            } else {
                rt.doc.remove_attribute(nid, "allowfullscreen");
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "href" | "src" | "placeholder" | "type" | "name" | "lang" | "title" | "dir" | "alt"
        | "rel" | "action" | "method" | "nonce" => {
            let s = crate::trusted::attribute(rt,nid,key,&val)?;
            rt.doc.set_attribute(nid, key, &s);
            rt.dom_mutated = true;
            if key == "src" {
                prepare_created_script(rt, nid);
                rt.image_attr_changed(nid, key);
                crate::realms::on_iframe_attr_changed(rt, nid, "src");
            } else if key == "name" {
                crate::realms::on_iframe_attr_changed(rt, nid, "name");
            }
            if key == "src"
                && rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("iframe")
                && is_connected_to_main_doc(&rt.doc, nid)
            {
                queue_frame_load(rt, nid, &s, true);
            }
            Ok(true)
        }
        "htmlFor" => {
            let s = rt.checked_text(&val)?.to_string();
            rt.doc.set_attribute(nid, "for", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "httpEquiv" => {
            let s = rt.val_to_string(&val);
            rt.doc.set_attribute(nid, "http-equiv", &s);
            rt.dom_mutated = true;
            Ok(true)
        }
        "caption" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let cur = direct_child_with_tag(&rt.doc, nid, "caption");
                if val.is_nullish() {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                } else if let Some(new_cap) = unwrap_dom_node(rt, &val)
                    && cur != Some(new_cap)
                {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                    crate::dom_traversal_range::notify_dom_pre_remove(rt, new_cap);
                    let first = rt.doc.nodes[nid.0].first_child;
                    rt.doc.insert_before(nid, new_cap, first);
                    process_connected_nodes(rt, new_cap);
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "tHead" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let cur = direct_child_with_tag(&rt.doc, nid, "thead");
                if val.is_nullish() {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                } else if let Some(new_th) = unwrap_dom_node(rt, &val)
                    && cur != Some(new_th)
                {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                    crate::dom_traversal_range::notify_dom_pre_remove(rt, new_th);
                    let insert_ref = rt.doc.element_children(nid).into_iter().find(|&c| {
                        !matches!(
                            rt.doc.as_element(c).map(|e| e.tag_name.as_str()),
                            Some("caption" | "colgroup")
                        )
                    });
                    rt.doc.insert_before(nid, new_th, insert_ref);
                    process_connected_nodes(rt, new_th);
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "tFoot" => {
            if rt.doc.as_element(nid).map(|e| e.tag_name.as_str()) == Some("table") {
                let cur = direct_child_with_tag(&rt.doc, nid, "tfoot");
                if val.is_nullish() {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                } else if let Some(new_tf) = unwrap_dom_node(rt, &val)
                    && cur != Some(new_tf)
                {
                    if let Some(c) = cur {
                        crate::dom_traversal_range::notify_dom_pre_remove(rt, c);
                        rt.doc.detach(c);
                    }
                    crate::dom_traversal_range::notify_dom_pre_remove(rt, new_tf);
                    rt.doc.append_child(nid, new_tf);
                    process_connected_nodes(rt, new_tf);
                }
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "defaultSelected" => {
            let b = val.to_bool();
            if let Some(el) = rt.doc.as_element_mut(nid) {
                el.default_selected = b;
                el.selected = b;
            }
            if b {
                rt.doc.set_attribute(nid, "selected", "");
            } else {
                rt.doc.remove_attribute(nid, "selected");
            }
            // `remove_attribute` returns early when no `selected` attribute is
            // present, while `el.selected` above still changed. Mark the node
            // explicitly so `:checked`/style caches observe the form-state flip.
            rt.doc.mark_tree_mutated(nid);
            rt.dom_mutated = true;
            Ok(true)
        }
        "selected" => {
            let selected = val.to_bool();
            let parent = rt.doc.ancestors(nid).into_iter()
                .find(|&p| rt.doc.as_element(p).is_some_and(|e| e.tag_name == "select"));
            if selected && let Some(id) = parent && rt.doc.get_attribute(id, "multiple").is_none() {
                crate::forms::select_option(&mut rt.doc, id, Some(nid));
            } else if let Some(el) = rt.doc.as_element_mut(nid) {
                el.selected = selected;
                rt.doc.mark_tree_mutated(nid);
            }
            rt.dom_mutated = true;
            Ok(true)
        }
        "selectedIndex" => {
            if rt.doc.as_element(nid).is_some_and(|e| e.tag_name == "select") {
                let opts = collect_select_options(&rt.doc, nid);
                crate::forms::select_option(&mut rt.doc, nid, opts.get(val.to_i32() as usize).copied());
                rt.dom_mutated = true;
                return Ok(true);
            }
            Ok(false)
        }
        "width" | "height" => {
            let num = val.to_u32().min(4096);
            rt.doc.set_attribute(nid, key, &num.to_string());
            rt.reset_canvas_buffers();
            rt.dom_mutated = true;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn get_dom_style_prop(rt:&mut JsRuntime,nid:NodeId,key:&str) -> JsVal {
    let style=crate::element_maps::cached(rt,nid,"CSSStyleDeclaration");
    rt.get_prop(&style,key).unwrap_or(JsVal::Undefined)
}
pub fn set_dom_style_prop(rt:&mut JsRuntime,nid:NodeId,key:&str,val:&JsVal){
    crate::declarations::set(rt,nid,key,val);
}

#[derive(Debug, Clone, Default)]
pub struct DomEventInit {
    pub event_type: String,
    pub client_x: f32,
    pub client_y: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub button: i32,
    pub buttons: i32,
    pub delta_x: f32,
    pub delta_y: f32,
    pub delta_z: f32,
    pub delta_mode: u32,
    pub key: String,
    pub code: String,
    pub key_code: u32,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub bubbles: bool,
    pub cancelable: bool,
    pub repeat: bool,
    pub input_type: String,
    pub data: Option<String>,
    pub is_composing: bool,
    /// Optional `InputEvent.dataTransfer` (clipboard paste/cut payload).
    pub data_transfer: Option<ObjId>,
    pub submitter: Option<NodeId>,
    pub related_target: Option<NodeId>,
    pub movement: (f32, f32),
    pub synthetic: bool,
    /// The embedding document's policy allows this keyboard shortcut.
    /// The browser still independently authorizes the IPC request.
    pub allow_clipboard: bool,
    pub pointer_id: Option<i32>,
}

/// Dispatches a DOM event at `target` (or `window` if `target == None`), bubbling up
/// through ancestors -> `document` -> `window`. Returns `true` if `preventDefault()` was called.
pub fn dispatch_dom_event(
    rt: &mut JsRuntime,
    target: Option<NodeId>,
    init: DomEventInit,
) -> bool {
    if !rt.scripting_enabled { return false; }
    rt.begin_task();
    let ev_obj = crate::events::create(rt, &init.event_type, !init.synthetic);
    rt.set_prop_raw(ev_obj, "bubbles", JsVal::Bool(init.bubbles));
    rt.set_prop_raw(ev_obj, "cancelable", JsVal::Bool(init.cancelable));
    let kind = init.event_type.as_str();
    let boundary = matches!(kind, "mouseenter" | "mouseleave" | "pointerenter" | "pointerleave");
    rt.set_prop_raw(
        ev_obj,
        "composed",
        JsVal::Bool(!boundary && crate::events::composed_by_default(kind)),
    );
    if kind.starts_with("mouse")
        || kind.starts_with("pointer")
        || matches!(
            kind,
            "click"
                | "auxclick"
                | "contextmenu"
                | "dblclick"
                | "wheel"
                | "gotpointercapture"
                | "lostpointercapture"
        )
    {
        let related = init.related_target.map(|n| wrap_dom_node(rt, n)).unwrap_or(JsVal::Null);
        rt.set_prop_raw(ev_obj, "relatedTarget", related);
        rt.set_prop_raw(ev_obj, "view", JsVal::Object(rt.global_obj));
        rt.set_prop_raw(ev_obj, "x", JsVal::Number(init.client_x as f64));
        rt.set_prop_raw(ev_obj, "y", JsVal::Number(init.client_y as f64));
        rt.set_prop_raw(ev_obj, "movementX", JsVal::Number(init.movement.0 as f64));
        rt.set_prop_raw(ev_obj, "movementY", JsVal::Number(init.movement.1 as f64));
    }
    rt.set_prop_raw(ev_obj, "clientX", JsVal::Number(init.client_x as f64));
    rt.set_prop_raw(ev_obj, "clientY", JsVal::Number(init.client_y as f64));
    rt.set_prop_raw(ev_obj, "pageX", JsVal::Number((init.client_x + rt.scroll_pos.0) as f64));
    rt.set_prop_raw(ev_obj, "pageY", JsVal::Number((init.client_y + rt.scroll_pos.1) as f64));
    rt.set_prop_raw(ev_obj, "screenX", JsVal::Number(init.client_x as f64));
    rt.set_prop_raw(ev_obj, "screenY", JsVal::Number(init.client_y as f64));
    rt.set_prop_raw(ev_obj, "offsetX", JsVal::Number(init.offset_x as f64));
    rt.set_prop_raw(ev_obj, "offsetY", JsVal::Number(init.offset_y as f64));
    rt.set_prop_raw(ev_obj, "button", JsVal::Number(init.button as f64));
    rt.set_prop_raw(ev_obj, "buttons", JsVal::Number(init.buttons as f64));
    let detail = match kind {
        "click" | "auxclick" | "mousedown" | "mouseup" => 1.,
        "dblclick" => 2.,
        _ => 0.,
    };
    rt.set_prop_raw(ev_obj, "detail", JsVal::Number(detail));
    if kind.starts_with("pointer")
        || matches!(
            kind,
            "click" | "auxclick" | "contextmenu" | "gotpointercapture" | "lostpointercapture"
        )
    {
        let pid = init.pointer_id.unwrap_or(if init.synthetic { -1 } else { 1 });
        rt.set_prop_raw(ev_obj, "pointerId", JsVal::Number(pid as f64));
        rt.set_prop_raw(ev_obj, "pointerType", JsVal::str(if init.synthetic { "" } else { "mouse" }));
        rt.set_prop_raw(ev_obj, "isPrimary", JsVal::Bool(!init.synthetic));
        rt.set_prop_raw(ev_obj, "width", JsVal::Number(1.));
        rt.set_prop_raw(ev_obj, "height", JsVal::Number(1.));
        rt.set_prop_raw(ev_obj, "pressure", JsVal::Number(if init.buttons == 0 { 0. } else { 0.5 }));
        for name in ["tiltX", "tiltY", "twist", "tangentialPressure", "azimuthAngle"] {
            rt.set_prop_raw(ev_obj, name, JsVal::Number(0.));
        }
        rt.set_prop_raw(ev_obj, "altitudeAngle", JsVal::Number(std::f64::consts::FRAC_PI_2));
    }
    if kind == "wheel" {
        rt.set_prop_raw(ev_obj, "deltaX", JsVal::Number(init.delta_x as f64));
        rt.set_prop_raw(ev_obj, "deltaY", JsVal::Number(init.delta_y as f64));
        rt.set_prop_raw(ev_obj, "deltaZ", JsVal::Number(init.delta_z as f64));
        rt.set_prop_raw(ev_obj, "deltaMode", JsVal::Number(init.delta_mode as f64));
        let wd_x = (-init.delta_x as f64 * 120.0 / 64.0).round();
        let wd_y = (-init.delta_y as f64 * 120.0 / 64.0).round();
        let wd = if wd_y != 0.0 { wd_y } else { wd_x };
        rt.set_prop_raw(ev_obj, "wheelDeltaX", JsVal::Number(wd_x));
        rt.set_prop_raw(ev_obj, "wheelDeltaY", JsVal::Number(wd_y));
        rt.set_prop_raw(ev_obj, "wheelDelta", JsVal::Number(wd));
    } else if init.delta_y != 0.0 {
        rt.set_prop_raw(ev_obj, "deltaY", JsVal::Number(init.delta_y as f64));
    }
    rt.set_prop_raw(ev_obj, "key", JsVal::str(&init.key));
    rt.set_prop_raw(ev_obj, "repeat", JsVal::Bool(init.repeat));
    rt.set_prop_raw(ev_obj, "isComposing", JsVal::Bool(init.is_composing));
    if !init.input_type.is_empty() {
        rt.set_prop_raw(ev_obj, "inputType", JsVal::str(&init.input_type));
        rt.set_prop_raw(ev_obj, "data", init.data.map(JsVal::str).unwrap_or(JsVal::Null));
    } else if kind.starts_with("composition") {
        rt.set_prop_raw(
            ev_obj,
            "data",
            init.data.map(JsVal::str).unwrap_or_else(|| JsVal::str("")),
        );
    }
    if let Some(dt) = init.data_transfer {
        rt.set_prop_raw(ev_obj, "dataTransfer", JsVal::Object(dt));
    }
    if init.event_type == "submit" {
        let submitter = init.submitter.map(|id| wrap_dom_node(rt, id)).unwrap_or(JsVal::Null);
        rt.set_prop_raw(ev_obj, "submitter", submitter);
    }
    rt.set_prop_raw(ev_obj, "code", JsVal::str(&init.code));
    rt.set_prop_raw(ev_obj, "keyCode", JsVal::Number(init.key_code as f64));
    rt.set_prop_raw(ev_obj, "which", JsVal::Number(if init.key_code > 0 { init.key_code as f64 } else { (init.button + 1) as f64 }));
    rt.set_prop_raw(ev_obj, "ctrlKey", JsVal::Bool(init.ctrl_key));
    rt.set_prop_raw(ev_obj, "shiftKey", JsVal::Bool(init.shift_key));
    rt.set_prop_raw(ev_obj, "altKey", JsVal::Bool(init.alt_key));
    rt.set_prop_raw(ev_obj, "metaKey", JsVal::Bool(false));
    if init.allow_clipboard && !init.synthetic && kind == "keydown" && init.ctrl_key && !init.alt_key {
        clipboard::begin(rt, ev_obj, &init.key);
    }
    rt.with_canvas_batch(|rt| crate::events::dispatch_dom(rt, target, ev_obj))
}

// ============================================================================
// 4. HTML5 `<canvas>` 2D Rendering Context Bindings
// ============================================================================

fn canvas_dimensions(rt: &JsRuntime, nid: NodeId) -> (u32, u32) {
    if let Some(s) = rt.doc.canvas_surfaces.get(&nid) {
        return (s.width, s.height);
    }
    let w = rt
        .doc
        .get_attribute(nid, "width")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(300);
    let h = rt
        .doc
        .get_attribute(nid, "height")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(150);
    (w.clamp(1, 4096), h.clamp(1, 4096))
}

fn sync_canvas2d_to_dom(rt: &mut JsRuntime, nid: NodeId) {
    if let Some(c) = rt.canvas2d_map.get(&nid)
        && c.surface.width != 0 && c.surface.height != 0
    {
        rt.canvas_changed(nid);
    }
}

fn unwrap_c2d(rt: &JsRuntime, this: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(oid) = this
        && let ObjectKind::Canvas2D(nid) = rt.heap[oid.0].kind
    {
        Some(nid)
    } else {
        None
    }
}

pub fn get_canvas2d_prop(rt: &JsRuntime, nid: NodeId, key: &str) -> Option<JsVal> {
    let c2d = rt.canvas2d_map.get(&nid)?;
    match key {
        "lineWidth" => Some(JsVal::Number(c2d.state.line_width as f64)),
        "imageSmoothingEnabled" => Some(JsVal::Bool(c2d.state.image_smoothing)),
        "globalAlpha" => Some(JsVal::Number(c2d.state.global_alpha as f64)),
        "globalCompositeOperation" => Some(JsVal::str(c2d.composite_operation())),
        "textAlign" => Some(JsVal::str(&c2d.state.text_align)),
        "textBaseline" => Some(JsVal::str(c2d.state.text_baseline)),
        "font" => Some(JsVal::str(format!(
            "{}px {}",
            c2d.state.font_size, c2d.state.font_family
        ))),
        _ => None,
    }
}

pub fn set_canvas2d_prop(rt: &mut JsRuntime, nid: NodeId, key: &str, val: &JsVal) -> bool {
    match key {
        "fillStyle" | "strokeStyle" => {
            let paint = if let JsVal::Object(oid) = val
                && let ObjectKind::CanvasGradient(grad) = &rt.heap[oid.0].kind
            {
                (**grad).clone()
            } else {
                let s = rt.val_to_string(val);
                let c = parse_color(&s, CssColor::BLACK).unwrap_or(CssColor::BLACK);
                PaintStyle::Solid(c.to_rgba_array())
            };
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                if key == "fillStyle" {
                    c2d.state.fill_style = paint;
                } else {
                    c2d.state.stroke_style = paint;
                }
            }
            true
        }
        "lineWidth" => {
            let w = val.to_number() as f32;
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.state.line_width = w.max(0.1);
            }
            true
        }
        "globalAlpha" => {
            let a = val.to_number() as f32;
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid)
                && (0.0..=1.0).contains(&a)
            {
                c2d.state.global_alpha = a;
            }
            true
        }
        "imageSmoothingEnabled" => {
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.state.image_smoothing = val.to_bool();
            }
            true
        }
        "globalCompositeOperation" => {
            let name = rt.val_to_string(val);
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.set_composite_operation(&name);
            }
            true
        }
        "font" => {
            let s = rt.val_to_string(val);
            if let Some(c2d) = rt.canvas2d_map.get_mut(&nid) {
                c2d.set_font(&s);
            }
            true
        }
        "textAlign" => {
            let s = rt.val_to_string(val);
            if matches!(s.as_str(), "start" | "end" | "left" | "right" | "center")
                && let Some(c2d) = rt.canvas2d_map.get_mut(&nid)
            {
                c2d.state.text_align = s;
            }
            true
        }
        "textBaseline" => {
            let value = rt.val_to_string(val);
            if let Some(baseline) = ["top", "hanging", "middle", "alphabetic", "ideographic", "bottom"]
                .into_iter()
                .find(|&name| name == value)
                && let Some(c2d) = rt.canvas2d_map.get_mut(&nid)
            {
                c2d.state.text_baseline = baseline;
            }
            true
        }
        "lineCap" | "lineJoin" | "shadowColor" | "shadowBlur" => true,
        _ => false,
    }
}

fn canvas_fill_rule(rt: &mut JsRuntime, args: &[JsVal]) -> Result<bool, JsVal> {
    match args.first() {
        None | Some(JsVal::Undefined) => Ok(false),
        Some(value) => match &*rt.checked_text(value)? {
            "nonzero" => Ok(false),
            "evenodd" => Ok(true),
            _ => Err(rt.throw_str("TypeError: invalid canvas fill rule")),
        },
    }
}

fn install_canvas2d_prototype(rt: &mut JsRuntime) {
    let cp = rt.canvas2d_proto;
    rt.set_native_method(cp, "setLineDash", |rt, this, args| {
        let node = bitmap::canvas_id(rt, &this)?;
        let Some(values @ JsVal::Object(_)) = args.first() else {
            return Err(rt.throw_str("TypeError: expected a sequence of dash lengths"));
        };
        let values = rt.collect_iterated(values)?;
        let mut segments = Vec::with_capacity(values.len());
        for value in values {
            segments.push(rt.number_checked(&value)?);
        }
        if let Some(ctx) = rt.canvas2d_map.get_mut(&node) {
            ctx.set_line_dash(&segments);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "getLineDash", |rt, this, _| {
        let node = bitmap::canvas_id(rt, &this)?;
        let values = rt.canvas2d_map[&node]
            .get_line_dash()
            .into_iter()
            .map(JsVal::Number)
            .collect();
        Ok(JsVal::Object(rt.alloc_array(values)))
    });
    let get_offset = rt.alloc_native_fn("get lineDashOffset", |rt, this, _| {
        let node = bitmap::canvas_id(rt, &this)?;
        Ok(JsVal::Number(rt.canvas2d_map[&node].state.line_dash_offset))
    });
    let set_offset = rt.alloc_native_fn("set lineDashOffset", |rt, this, args| {
        let node = bitmap::canvas_id(rt, &this)?;
        let offset = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?;
        if let Some(ctx) = rt.canvas2d_map.get_mut(&node) {
            ctx.set_line_dash_offset(offset);
        }
        Ok(JsVal::Undefined)
    });
    rt.heap[cp.0].accessor("lineDashOffset", get_offset, true, true);
    rt.heap[cp.0].accessor("lineDashOffset", set_offset, false, true);
    rt.set_native_method(cp, "save", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.save();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "restore", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.restore();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "translate", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.translate(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "scale", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.scale(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "rotate", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.rotate(f_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "setTransform", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            if a.is_empty() {
                c.reset_transform();
            } else {
                c.set_transform(
                    f_arg(a, 0),
                    f_arg(a, 1),
                    f_arg(a, 2),
                    f_arg(a, 3),
                    f_arg(a, 4),
                    f_arg(a, 5),
                );
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "resetTransform", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.reset_transform();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "clearRect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.clear_rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "fillRect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.fill_rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "strokeRect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.stroke_rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "beginPath", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.begin_path();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "closePath", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.close_path();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "moveTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.move_to(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "lineTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.line_to(f_arg(a, 0), f_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "rect", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.rect(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "quadraticCurveTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.quadratic_curve_to(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "bezierCurveTo", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            c.bezier_curve_to(
                f_arg(a, 0),
                f_arg(a, 1),
                f_arg(a, 2),
                f_arg(a, 3),
                f_arg(a, 4),
                f_arg(a, 5),
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "arc", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this)
            && let Some(c) = rt.canvas2d_map.get_mut(&nid)
        {
            let ccw = a.get(5).map(JsVal::to_bool).unwrap_or(false);
            c.arc(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), f_arg(a, 4), ccw);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "ellipse", |rt, this, args| {
        let node = bitmap::canvas_id(rt, &this)?;
        if args.len() < 7 {
            return Err(rt.throw_str("TypeError: ellipse needs seven arguments"));
        }
        let mut values = [0.; 7];
        for (v, a) in values.iter_mut().zip(args) {
            *v = rt.number_checked(a)? as f32;
        }
        if values.iter().any(|v| !v.is_finite()) {
            return Ok(JsVal::Undefined);
        }
        let [cx, cy, rx, ry, angle, start, end] = values;
        if rx < 0. || ry < 0. {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        }
        if let Some(ctx) = rt.canvas2d_map.get_mut(&node) {
            ctx.ellipse((cx, cy), (rx, ry), angle, start, end, args.get(7).is_some_and(JsVal::to_bool));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "clip", |rt, this, args| {
        let node = bitmap::canvas_id(rt, &this)?;
        let even_odd = canvas_fill_rule(rt, args)?;
        if let Some(ctx) = rt.canvas2d_map.get_mut(&node) {
            ctx.clip(even_odd);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "fill", |rt, this, args| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            let even_odd = canvas_fill_rule(rt, args)?;
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.fill_with_rule(even_odd);
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "stroke", |rt, this, _| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                c.stroke();
            }
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "fillText", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            let txt = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let x = f_arg(a, 1);
            let y = f_arg(a, 2);
            let max_width = a.get(3)
                .filter(|v| !matches!(v, JsVal::Undefined))
                .map(|v| v.to_number() as f32);
            let canvas_realm = rt
                .realms
                .realm_for_doc(rt.doc.nodes[nid.0].owner_doc)
                .unwrap_or(rt.realms.current);
            rt.with_realm(canvas_realm, |rt| {
                if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                    c.fill_text_fitted(&mut rt.fonts, &txt, x, y, max_width);
                }
            });
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "strokeText", |rt, this, a| {
        if let Some(nid) = unwrap_c2d(rt, &this) {
            let txt = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let x = f_arg(a, 1);
            let y = f_arg(a, 2);
            let max_width = a.get(3).and_then(|v| {
                if matches!(v, JsVal::Undefined) {
                    None
                } else {
                    Some(v.to_number() as f32)
                }
            });
            let canvas_realm = rt
                .realms
                .realm_for_doc(rt.doc.nodes[nid.0].owner_doc)
                .unwrap_or(rt.realms.current);
            rt.with_realm(canvas_realm, |rt| {
                if let Some(c) = rt.canvas2d_map.get_mut(&nid) {
                    c.stroke_text(&mut rt.fonts, &txt, x, y, max_width);
                }
            });
            sync_canvas2d_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(cp, "measureText", |rt, this, a| {
        let txt = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        let w = if let Some(nid) = unwrap_c2d(rt, &this) {
            let canvas_realm = rt
                .realms
                .realm_for_doc(rt.doc.nodes[nid.0].owner_doc)
                .unwrap_or(rt.realms.current);
            rt.with_realm(canvas_realm, |rt| {
                if let Some(c) = rt.canvas2d_map.get(&nid) {
                    rt.fonts.measure_text(
                        &txt,
                        &c.state.font_family,
                        c.state.font_size,
                        c.state.font_weight,
                        c.state.font_italic,
                        0.0,
                    )
                } else {
                    0.0
                }
            })
        } else {
            0.0
        };
        let m = rt.alloc_plain_obj();
        rt.set_prop_raw(m, "width", JsVal::Number(w as f64));
        Ok(JsVal::Object(m))
    });
    rt.set_native_method(cp, "createLinearGradient", |rt, _, a| {
        let grad = PaintStyle::LinearGradient {
            x0: f_arg(a, 0),
            y0: f_arg(a, 1),
            x1: f_arg(a, 2),
            y1: f_arg(a, 3),
            stops: Vec::new(),
        };
        Ok(create_gradient_obj(rt, grad))
    });
    rt.set_native_method(cp, "createRadialGradient", |rt, _, a| {
        let grad = PaintStyle::RadialGradient {
            x0: f_arg(a, 0),
            y0: f_arg(a, 1),
            r0: f_arg(a, 2),
            x1: f_arg(a, 3),
            y1: f_arg(a, 4),
            r1: f_arg(a, 5),
            stops: Vec::new(),
        };
        Ok(create_gradient_obj(rt, grad))
    });

}

fn create_gradient_obj(rt: &mut JsRuntime, grad: PaintStyle) -> JsVal {
    let gid = rt.alloc_obj(Some(rt.object_proto), ObjectKind::CanvasGradient(Box::new(grad)));
    rt.set_native_method(gid, "addColorStop", |rt, this, a| {
        let offset = (f_arg(a, 0)).clamp(0.0, 1.0);
        let col_str = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        let col = parse_color(&col_str, CssColor::BLACK)
            .unwrap_or(CssColor::BLACK)
            .to_rgba_array();
        if let JsVal::Object(oid) = this
            && let ObjectKind::CanvasGradient(g) = &mut rt.heap[oid.0].kind
        {
            match &mut **g {
                PaintStyle::LinearGradient { stops, .. }
                | PaintStyle::RadialGradient { stops, .. } => {
                    stops.push((offset, col));
                    stops.sort_by(|x, y| x.0.total_cmp(&y.0));
                }
                _ => {}
            }
        }
        Ok(JsVal::Undefined)
    });
    JsVal::Object(gid)
}

// ============================================================================
// 5. WebGL 1.0 & WebGL 2.0 Programmable 3D Context Bindings
// ============================================================================

fn unwrap_gl(rt: &JsRuntime, this: &JsVal) -> Option<NodeId> {
    if let JsVal::Object(oid) = this
        && let ObjectKind::WebGL(nid) = rt.heap[oid.0].kind
    {
        Some(nid)
    } else {
        None
    }
}

fn unwrap_gl_res(rt: &JsRuntime, val: Option<&JsVal>) -> Option<u32> {
    if let Some(JsVal::Object(oid)) = val
        && let ObjectKind::WebGLResource { gl_id, .. } = rt.heap[oid.0].kind
    {
        Some(gl_id)
    } else {
        val.and_then(|v| {
            if matches!(v, JsVal::Number(_)) {
                Some(v.to_u32())
            } else {
                None
            }
        })
    }
}

fn wrap_gl_res(rt: &mut JsRuntime, kind: &'static str, gl_id: u32) -> JsVal {
    let oid = rt.alloc_obj(
        Some(rt.object_proto),
        ObjectKind::WebGLResource { kind, gl_id },
    );
    JsVal::Object(oid)
}

fn sync_webgl_to_dom(rt: &mut JsRuntime, nid: NodeId) {
    if let Some(gl) = rt.webgl_map.get(&nid) {
        if rt.doc.canvas_surfaces.get(&nid).is_some_and(|s| (s.width,s.height)!=(gl.width,gl.height)) {return;}
        rt.canvas_changed(nid);
    }
}

pub fn get_webgl_prop(rt: &JsRuntime, nid: NodeId, key: &str) -> Option<JsVal> {
    let gl = rt.webgl_map.get(&nid)?;
    match key {
        "drawingBufferWidth" => Some(JsVal::Number(gl.width as f64)),
        "drawingBufferHeight" => Some(JsVal::Number(gl.height as f64)),
        _ => None,
    }
}

fn install_webgl_prototype(rt: &mut JsRuntime) {
    let gp = rt.webgl_proto;

    // Attach all standard WebGL GL_* constants onto prototype AND global constructors
    let gl_ctor = rt.alloc_native_fn("WebGLRenderingContext", |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")));
    rt.set_prop_raw(gl_ctor, "prototype", JsVal::Object(gp));
    rt.set_hidden(gp, "constructor", JsVal::Object(gl_ctor));
    for &(cname, cval) in ALL_WEBGL_CONSTANTS {
        rt.set_prop_raw(gp, cname, JsVal::Number(cval as f64));
        rt.set_prop_raw(gl_ctor, cname, JsVal::Number(cval as f64));
    }
    rt.set_global("WebGLRenderingContext", JsVal::Object(gl_ctor));
    rt.set_global("WebGL2RenderingContext", JsVal::Object(gl_ctor));

    rt.set_native_method(gp, "getContextAttributes", |rt, _, _| {
        let attrs = rt.alloc_plain_obj();
        rt.set_prop_raw(attrs, "alpha", JsVal::Bool(true));
        rt.set_prop_raw(attrs, "depth", JsVal::Bool(true));
        rt.set_prop_raw(attrs, "stencil", JsVal::Bool(false));
        rt.set_prop_raw(attrs, "antialias", JsVal::Bool(true));
        Ok(JsVal::Object(attrs))
    });
    rt.set_native_method(gp, "getExtension", |rt, this, a| {
        let name = a.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
        match name.as_str() {
            "OES_element_index_uint" | "OES_standard_derivatives" | "OES_texture_float" => {
                Ok(JsVal::Object(rt.alloc_plain_obj()))
            }
            "OES_vertex_array_object" => {
                let ext = rt.alloc_plain_obj();
                rt.set_prop_raw(ext, "_gl", this);
                rt.set_native_method(ext, "createVertexArrayOES", |rt, t, _| {
                    let g = rt.get_prop(&t, "_gl")?;
                    let fn_v = rt.get_prop(&g, "createVertexArray")?;
                    if let JsVal::Object(fid) = fn_v {
                        rt.call_function(fid, g, &[])
                    } else {
                        Ok(JsVal::Null)
                    }
                });
                rt.set_native_method(ext, "bindVertexArrayOES", |rt, t, args| {
                    let g = rt.get_prop(&t, "_gl")?;
                    let fn_v = rt.get_prop(&g, "bindVertexArray")?;
                    if let JsVal::Object(fid) = fn_v {
                        rt.call_function(fid, g, args)
                    } else {
                        Ok(JsVal::Undefined)
                    }
                });
                Ok(JsVal::Object(ext))
            }
            "WEBGL_debug_renderer_info" => {
                let ext = rt.alloc_plain_obj();
                rt.set_prop_raw(ext, "UNMASKED_VENDOR_WEBGL", JsVal::Number(0x9245 as f64));
                rt.set_prop_raw(ext, "UNMASKED_RENDERER_WEBGL", JsVal::Number(0x9246 as f64));
                Ok(JsVal::Object(ext))
            }
            _ => Ok(JsVal::Null),
        }
    });
    rt.set_native_method(gp, "getSupportedExtensions", |rt, _, _| {
        let exts = vec![
            JsVal::str("OES_element_index_uint"),
            JsVal::str("OES_vertex_array_object"),
            JsVal::str("OES_texture_float"),
            JsVal::str("WEBGL_debug_renderer_info"),
        ];
        Ok(JsVal::Object(rt.alloc_array(exts)))
    });
    rt.set_native_method(gp, "getParameter", |rt, this, a| {
        let pname = u_arg(a, 0);
        let is_webgl2 = unwrap_gl(rt, &this).is_some_and(|nid| {
            rt.canvas_contexts
                .get(&nid)
                .is_some_and(|&(_, kind)| kind == "webgl2")
        });
        match pname {
            ferrum_webgl::VENDOR => Ok(JsVal::str("Ferrum")),
            ferrum_webgl::RENDERER => Ok(JsVal::str("Ferrum WebGL")),
            ferrum_webgl::VERSION => Ok(JsVal::str(if is_webgl2 {
                "WebGL 2.0 (Ferrum)"
            } else {
                "WebGL 1.0 (Ferrum)"
            })),
            ferrum_webgl::SHADING_LANGUAGE_VERSION => Ok(JsVal::str(if is_webgl2 {
                "WebGL GLSL ES 3.00 (Ferrum)"
            } else {
                "WebGL GLSL ES 1.0 (Ferrum)"
            })),
            0x9245 => Ok(JsVal::str("Ferrum")),
            0x9246 => Ok(JsVal::str("Ferrum Software Rasterizer")),
            ferrum_webgl::MAX_TEXTURE_SIZE => Ok(JsVal::Number(4096.0)),
            ferrum_webgl::MAX_VERTEX_ATTRIBS => Ok(JsVal::Number(16.0)),
            ferrum_webgl::MAX_TEXTURE_IMAGE_UNITS => Ok(JsVal::Number(32.0)),
            ferrum_webgl::VIEWPORT => {
                let vp = unwrap_gl(rt, &this)
                    .and_then(|n| rt.webgl_map.get(&n))
                    .map(|g| g.viewport)
                    .unwrap_or([0, 0, 300, 150]);
                let arr = vec![
                    JsVal::Number(vp[0] as f64),
                    JsVal::Number(vp[1] as f64),
                    JsVal::Number(vp[2] as f64),
                    JsVal::Number(vp[3] as f64),
                ];
                Ok(JsVal::Object(rt.alloc_array(arr)))
            }
            _ => Ok(JsVal::Number(0.0)),
        }
    });
    rt.set_native_method(gp, "getError", |rt, this, _| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let err = gl.last_error;
            gl.last_error = 0;
            return Ok(JsVal::Number(err as f64));
        }
        Ok(JsVal::Number(0.0))
    });

    // State & Clear
    rt.set_native_method(gp, "viewport", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.viewport(i_arg(a, 0), i_arg(a, 1), i_arg(a, 2), i_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "scissor", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.scissor(i_arg(a, 0), i_arg(a, 1), i_arg(a, 2), i_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "clearColor", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.clear_color(f_arg(a, 0), f_arg(a, 1), f_arg(a, 2), f_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "clearDepth", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.clear_depth(f_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "clearStencil", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "clear", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.clear(u_arg(a, 0));
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "enable", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.enable(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "disable", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.disable(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "depthFunc", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.depth_func = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "depthMask", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.depth_mask = a.first().map(JsVal::to_bool).unwrap_or(true);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "cullFace", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.cull_mode = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "frontFace", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.front_face = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "blendFunc", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let s = u_arg(a, 0);
            let d = u_arg(a, 1);
            gl.blend_src_rgb = s;
            gl.blend_dst_rgb = d;
            gl.blend_src_a = s;
            gl.blend_dst_a = d;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "blendFuncSeparate", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.blend_src_rgb = u_arg(a, 0);
            gl.blend_dst_rgb = u_arg(a, 1);
            gl.blend_src_a = u_arg(a, 2);
            gl.blend_dst_a = u_arg(a, 3);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "blendEquation", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.blend_eq = u_arg(a, 0);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "colorMask", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.color_mask = [
                a.first().map(JsVal::to_bool).unwrap_or(true),
                a.get(1).map(JsVal::to_bool).unwrap_or(true),
                a.get(2).map(JsVal::to_bool).unwrap_or(true),
                a.get(3).map(JsVal::to_bool).unwrap_or(true),
            ];
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "pixelStorei", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            match u_arg(a, 0) {
                ferrum_webgl::UNPACK_FLIP_Y_WEBGL => {
                    gl.unpack_flip_y = a.get(1).map(JsVal::to_bool).unwrap_or(false);
                }
                ferrum_webgl::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                    gl.unpack_premultiply_alpha = a.get(1).map(JsVal::to_bool).unwrap_or(false);
                }
                _ => {}
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "flush", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "finish", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "lineWidth", |_, _, _| Ok(JsVal::Undefined));

    // Buffers & VAOs
    rt.set_native_method(gp, "createBuffer", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let id = rt.webgl_map.get_mut(&nid).unwrap().create_buffer();
        Ok(wrap_gl_res(rt, "WebGLBuffer", id))
    });
    rt.set_native_method(gp, "deleteBuffer", |rt, this, a| {
        if let (Some(nid), Some(bid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.delete_buffer(bid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bindBuffer", |rt, this, a| {
        let target = u_arg(a, 0);
        let bid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_buffer(target, bid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bufferData", |rt, this, a| {
        let target = u_arg(a, 0);
        let bytes = match a.get(1) {
            Some(JsVal::Number(size)) => vec![0u8; (*size as usize).min(64 * 1024 * 1024)],
            Some(src) => rt.extract_buffer_source(src).unwrap_or_default(),
            None => Vec::new(),
        };
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.buffer_data(target, &bytes);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bufferSubData", |rt, this, a| {
        let target = u_arg(a, 0);
        let offset = u_arg(a, 1) as usize;
        let bytes = a
            .get(2)
            .and_then(|v| rt.extract_buffer_source(v))
            .unwrap_or_default();
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.buffer_sub_data(target, offset, &bytes);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "createVertexArray", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let id = rt.webgl_map.get_mut(&nid).unwrap().create_vertex_array();
        Ok(wrap_gl_res(rt, "WebGLVertexArrayObject", id))
    });
    rt.set_native_method(gp, "bindVertexArray", |rt, this, a| {
        let vid = unwrap_gl_res(rt, a.first());
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_vertex_array(vid);
        }
        Ok(JsVal::Undefined)
    });

    // Shaders & Programs
    rt.set_native_method(gp, "createShader", |rt, this, a| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let stype = u_arg(a, 0);
        match rt.webgl_map.get_mut(&nid).unwrap().create_shader(stype) {
            Some(id) => Ok(wrap_gl_res(rt, "WebGLShader", id)),
            None => Ok(JsVal::Null),
        }
    });
    rt.set_native_method(gp, "shaderSource", |rt, this, a| {
        let src = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.shader_source(sid, &src);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "compileShader", |rt, this, a| {
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let _ = gl.compile_shader(sid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "getShaderParameter", |rt, this, a| {
        let pname = u_arg(a, 1);
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(sh) = rt.webgl_map.get(&nid).and_then(|g| g.shaders.get(&sid))
            && pname == ferrum_webgl::COMPILE_STATUS
        {
            return Ok(JsVal::Bool(sh.compiled.is_some()));
        }
        Ok(JsVal::Bool(true))
    });
    rt.set_native_method(gp, "getShaderInfoLog", |rt, this, a| {
        if let (Some(nid), Some(sid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(sh) = rt.webgl_map.get(&nid).and_then(|g| g.shaders.get(&sid))
        {
            return Ok(JsVal::str(&sh.info_log));
        }
        Ok(JsVal::str(""))
    });
    rt.set_native_method(gp, "deleteShader", |_, _, _| Ok(JsVal::Undefined));

    rt.set_native_method(gp, "createProgram", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let pid = rt.webgl_map.get_mut(&nid).unwrap().create_program();
        Ok(wrap_gl_res(rt, "WebGLProgram", pid))
    });
    rt.set_native_method(gp, "attachShader", |rt, this, a| {
        if let (Some(nid), Some(pid), Some(sid)) = (
            unwrap_gl(rt, &this),
            unwrap_gl_res(rt, a.first()),
            unwrap_gl_res(rt, a.get(1)),
        ) && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.attach_shader(pid, sid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bindAttribLocation", |rt, this, a| {
        let idx = u_arg(a, 1);
        let name = a.get(2).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_attrib_location(pid, idx, &name);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "linkProgram", |rt, this, a| {
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let _ = gl.link_program(pid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "validateProgram", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "deleteProgram", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "getProgramParameter", |rt, this, a| {
        let pname = u_arg(a, 1);
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(p) = rt.webgl_map.get(&nid).and_then(|g| g.programs.get(&pid))
        {
            match pname {
                ferrum_webgl::LINK_STATUS | ferrum_webgl::VALIDATE_STATUS => {
                    return Ok(JsVal::Bool(p.linked));
                }
                ferrum_webgl::ACTIVE_UNIFORMS => {
                    return Ok(JsVal::Number(p.uniforms.len() as f64));
                }
                ferrum_webgl::ACTIVE_ATTRIBUTES => {
                    return Ok(JsVal::Number(p.attrib_locations.len() as f64));
                }
                _ => {}
            }
        }
        Ok(JsVal::Bool(true))
    });
    rt.set_native_method(gp, "getProgramInfoLog", |rt, this, a| {
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(p) = rt.webgl_map.get(&nid).and_then(|g| g.programs.get(&pid))
        {
            return Ok(JsVal::str(&p.info_log));
        }
        Ok(JsVal::str(""))
    });
    rt.set_native_method(gp, "useProgram", |rt, this, a| {
        let pid = unwrap_gl_res(rt, a.first());
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.use_program(pid);
        }
        Ok(JsVal::Undefined)
    });

    // Vertex Attributes
    rt.set_native_method(gp, "getAttribLocation", |rt, this, a| {
        let name = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get(&nid)
        {
            return Ok(JsVal::Number(gl.get_attrib_location(pid, &name) as f64));
        }
        Ok(JsVal::Number(-1.0))
    });
    rt.set_native_method(gp, "enableVertexAttribArray", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.enable_vertex_attrib_array(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "disableVertexAttribArray", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.disable_vertex_attrib_array(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttribPointer", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.vertex_attrib_pointer(
                u_arg(a, 0),
                i_arg(a, 1),
                u_arg(a, 2),
                a.get(3).map(JsVal::to_bool).unwrap_or(false),
                i_arg(a, 4),
                u_arg(a, 5) as usize,
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttribDivisor", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.vertex_attrib_divisor(u_arg(a, 0), u_arg(a, 1));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttrib3f", |rt, this, a| {
        let loc = u_arg(a, 0) as usize;
        if loc < 16
            && let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.generic_attribs[loc] = [f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), 1.0];
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "vertexAttrib4f", |rt, this, a| {
        let loc = u_arg(a, 0) as usize;
        if loc < 16
            && let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.generic_attribs[loc] = [f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), f_arg(a, 4)];
        }
        Ok(JsVal::Undefined)
    });

    // Uniforms
    rt.set_native_method(gp, "getUniformLocation", |rt, this, a| {
        let name = a.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
        if let (Some(nid), Some(pid)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get(&nid)
            && let Some(loc) = gl.get_uniform_location(pid, &name)
        {
            return Ok(wrap_gl_res(rt, "WebGLUniformLocation", loc));
        }
        Ok(JsVal::Null)
    });
    rt.set_native_method(gp, "uniform1f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Float(f_arg(a, 1)));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform1i", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Int(i_arg(a, 1)));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform2f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec2([f_arg(a, 1), f_arg(a, 2)]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform3f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec3([f_arg(a, 1), f_arg(a, 2), f_arg(a, 3)]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform4f", |rt, this, a| {
        if let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(
                loc,
                GlslVal::Vec4([f_arg(a, 1), f_arg(a, 2), f_arg(a, 3), f_arg(a, 4)]),
            );
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform2fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(1));
        if v.len() >= 2
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec2([v[0], v[1]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform3fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(1));
        if v.len() >= 3
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec3([v[0], v[1], v[2]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniform4fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(1));
        if v.len() >= 4
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Vec4([v[0], v[1], v[2], v[3]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniformMatrix2fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(2));
        if v.len() >= 4
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.set_uniform(loc, GlslVal::Mat2([v[0], v[1], v[2], v[3]]));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniformMatrix3fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(2));
        if v.len() >= 9
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let mut m = [0.0f32; 9];
            m.copy_from_slice(&v[..9]);
            gl.set_uniform(loc, GlslVal::Mat3(m));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "uniformMatrix4fv", |rt, this, a| {
        let v = extract_float_vec(rt, a.get(2));
        if v.len() >= 16
            && let (Some(nid), Some(loc)) = (unwrap_gl(rt, &this), unwrap_gl_res(rt, a.first()))
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            let mut m = [0.0f32; 16];
            m.copy_from_slice(&v[..16]);
            gl.set_uniform(loc, GlslVal::Mat4(m));
        }
        Ok(JsVal::Undefined)
    });

    // Textures & Framebuffers
    rt.set_native_method(gp, "createTexture", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let tid = rt.webgl_map.get_mut(&nid).unwrap().create_texture();
        Ok(wrap_gl_res(rt, "WebGLTexture", tid))
    });
    rt.set_native_method(gp, "deleteTexture", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "activeTexture", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.active_texture(u_arg(a, 0));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "bindTexture", |rt, this, a| {
        let target = u_arg(a, 0);
        let tid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_texture(target, tid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "texParameteri", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.tex_parameteri(u_arg(a, 0), u_arg(a, 1), u_arg(a, 2));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "generateMipmap", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(gp, "texImage2D", |rt, this, a| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        if a.len() >= 8 {
            // `texImage2D(target, level, internalformat, width, height, border, format, type, pixels)`
            let w = u_arg(a, 3);
            let h = u_arg(a, 4);
            let fmt = u_arg(a, 6);
            let pix = a.get(8).and_then(|v| rt.extract_buffer_source(v));
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.tex_image_2d(w, h, fmt, pix.as_deref());
            }
        } else if a.len() == 6 {
            // `texImage2D(target, level, internalformat, format, type, imageOrCanvasOrImageData)`
            let fmt = u_arg(a, 3);
            bitmap::upload(rt, nid, fmt, &a[5])?;
        }
        Ok(JsVal::Undefined)
    });

    rt.set_native_method(gp, "createFramebuffer", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let fid = rt.webgl_map.get_mut(&nid).unwrap().create_framebuffer();
        Ok(wrap_gl_res(rt, "WebGLFramebuffer", fid))
    });
    rt.set_native_method(gp, "bindFramebuffer", |rt, this, a| {
        let fid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_framebuffer(fid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "framebufferTexture2D", |rt, this, a| {
        let attachment = u_arg(a, 1);
        let tid = unwrap_gl_res(rt, a.get(3));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.framebuffer_texture_2d(attachment, tid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "createRenderbuffer", |rt, this, _| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Null);
        };
        let rbid = rt.webgl_map.get_mut(&nid).unwrap().create_renderbuffer();
        Ok(wrap_gl_res(rt, "WebGLRenderbuffer", rbid))
    });
    rt.set_native_method(gp, "bindRenderbuffer", |rt, this, a| {
        let rbid = unwrap_gl_res(rt, a.get(1));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.bind_renderbuffer(rbid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "renderbufferStorage", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.renderbuffer_storage(u_arg(a, 2), u_arg(a, 3));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "framebufferRenderbuffer", |rt, this, a| {
        let attachment = u_arg(a, 1);
        let rbid = unwrap_gl_res(rt, a.get(3));
        if let Some(nid) = unwrap_gl(rt, &this)
            && let Some(gl) = rt.webgl_map.get_mut(&nid)
        {
            gl.framebuffer_renderbuffer(attachment, rbid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "checkFramebufferStatus", |_, _, _| {
        Ok(JsVal::Number(ferrum_webgl::FRAMEBUFFER_COMPLETE as f64))
    });

    // Draw Calls & Readback
    rt.set_native_method(gp, "drawArrays", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_arrays(u_arg(a, 0), u_arg(a, 1) as usize, u_arg(a, 2) as usize);
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "drawArraysInstanced", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_arrays_instanced(
                    u_arg(a, 0),
                    u_arg(a, 1) as usize,
                    u_arg(a, 2) as usize,
                    u_arg(a, 3) as usize,
                );
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "drawElements", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_elements(
                    u_arg(a, 0),
                    u_arg(a, 1) as usize,
                    u_arg(a, 2),
                    u_arg(a, 3) as usize,
                );
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "drawElementsInstanced", |rt, this, a| {
        if let Some(nid) = unwrap_gl(rt, &this) {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.draw_elements_instanced(
                    u_arg(a, 0),
                    u_arg(a, 1) as usize,
                    u_arg(a, 2),
                    u_arg(a, 3) as usize,
                    u_arg(a, 4) as usize,
                );
            }
            sync_webgl_to_dom(rt, nid);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(gp, "readPixels", |rt, this, a| {
        let Some(nid) = unwrap_gl(rt, &this) else {
            return Ok(JsVal::Undefined);
        };
        let x = i_arg(a, 0);
        let y = i_arg(a, 1);
        let w = u_arg(a, 2);
        let h = u_arg(a, 3);
        if w as u64 * h as u64 > 4096 * 4096 {
            if let Some(gl) = rt.webgl_map.get_mut(&nid) {
                gl.last_error = ferrum_webgl::INVALID_VALUE;
            }
            return Ok(JsVal::Undefined);
        }
        let Some(pixels) = rt.webgl_map.get(&nid).map(|g| g.read_pixels(x, y, w, h)) else {
            return Ok(JsVal::Undefined);
        };
        if let Some(JsVal::Object(dst_oid)) = a.get(6)
            && let Some((kind,buffer,byte_offset,length))=rt.typed_info(*dst_oid)
        {
            let max_bytes = (length * kind.bytes_per_element()).min(pixels.len());
            rt.require_mutable(&buffer)?;
            buffer.write(byte_offset,&pixels[..max_bytes]);
        }
        Ok(JsVal::Undefined)
    });
}

fn extract_float_vec(rt: &mut JsRuntime, val: Option<&JsVal>) -> Vec<f32> {
    let Some(v) = val else {
        return Vec::new();
    };
    if let JsVal::Object(oid) = v
        && let Some((kind,buffer,byte_offset,length))=rt.typed_info(*oid)
    {
        if kind.is_big(){ return Vec::new(); }
        let b = buffer.borrow();
        return (0..length)
            .map(|i| kind.read_elem(&b, byte_offset, i) as f32)
            .collect();
    }
    rt.iterable_to_vec(v)
        .unwrap_or_default()
        .into_iter()
        .map(|x| x.to_number() as f32)
        .collect()
}

#[inline]
fn f_arg(a: &[JsVal], idx: usize) -> f32 {
    a.get(idx).map(JsVal::to_number).unwrap_or(0.0) as f32
}

#[inline]
fn i_arg(a: &[JsVal], idx: usize) -> i32 {
    a.get(idx).map(JsVal::to_i32).unwrap_or(0)
}

#[inline]
fn u_arg(a: &[JsVal], idx: usize) -> u32 {
    a.get(idx).map(JsVal::to_u32).unwrap_or(0)
}

pub(crate) fn camel_to_kebab(s: &str) -> String {
    if s == "cssFloat" {
        return String::from("float");
    }
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod script_idl_tests {
    use crate::JsRuntime;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    fn runtime(html: &str) -> JsRuntime {
        JsRuntime::new(
            parse_html(html),
            Url::parse("https://example.test/app/").unwrap(),
            HttpClient::new(),
        )
    }

    fn eval_str(rt: &mut JsRuntime, code: &str) -> String {
        let v = rt.eval_script(code).unwrap_or_else(|e| panic!("eval failed: {e}"));
        rt.val_to_string(&v)
    }

    #[test]
    fn create_document_type_uses_the_associated_document_node() {
        let mut rt = runtime("<!doctype html><html><body></body></html>");
        let main_dt = rt
            .eval_script("document.implementation.createDocumentType('html', '', '')")
            .unwrap();
        let main_dt_id = crate::web_apis::unwrap_dom_node(&rt, &main_dt).unwrap();
        assert!(matches!(
            rt.doc.nodes.get(main_dt_id.0).map(|n| &n.kind),
            Some(ferrum_html::NodeKind::Doctype(_))
        ));
        let main_owner = rt.doc.nodes[main_dt_id.0].owner_doc;
        assert_eq!(main_owner, rt.doc.root());
        assert!(matches!(
            rt.doc.nodes.get(main_owner.0).map(|n| &n.kind),
            Some(ferrum_html::NodeKind::Document)
        ));

        rt.eval_script(
            "globalThis.__sub = document.implementation.createHTMLDocument('sub'); \
             globalThis.__subImpl = __sub.implementation;",
        )
        .unwrap();
        let sub_dt = rt
            .eval_script("__subImpl.createDocumentType('html', '', '')")
            .unwrap();
        let sub_dt_id = crate::web_apis::unwrap_dom_node(&rt, &sub_dt).unwrap();
        let sub_owner = rt.doc.nodes[sub_dt_id.0].owner_doc;
        assert_ne!(sub_owner, rt.doc.root());
        assert!(matches!(
            rt.doc.nodes.get(sub_owner.0).map(|n| &n.kind),
            Some(ferrum_html::NodeKind::Document)
        ));
        assert_eq!(
            eval_str(&mut rt, "String(__subImpl !== document.implementation)"),
            "true"
        );
        assert_eq!(
            eval_str(
                &mut rt,
                "String(__subImpl.createDocumentType('html', '', '').ownerDocument === __sub)"
            ),
            "true"
        );
    }

    #[test]
    fn html_script_element_force_async_and_boolean_reflections() {
        let mut rt = runtime(
            "<!doctype html><html><head>\
             <script id='p1' src='/a.js'></script>\
             <script id='p2' async src='/b.js'></script>\
             <script id='p3' defer nomodule src='/c.js'></script>\
             </head><body><div id='d'></div></body></html>",
        );

        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const out = [];
                // Prototype accessors exist on HTMLScriptElement.prototype
                const descA = Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'async');
                const descD = Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'defer');
                const descN = Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'noModule');
                out.push(typeof descA.get, typeof descA.set, typeof descD.get, typeof descD.set, typeof descN.get, typeof descN.set);

                // Parser-inserted scripts start with force_async = false
                const p1 = document.getElementById('p1');
                const p2 = document.getElementById('p2');
                const p3 = document.getElementById('p3');
                out.push(p1.async, p1.defer, p1.noModule);
                out.push(p2.async, p2.hasAttribute('async'));
                p2.removeAttribute('async');
                out.push(p2.async);
                out.push(p3.async, p3.defer, p3.noModule);

                // Dynamically created script starts with force_async = true, no content attribute
                const s1 = document.createElement('script');
                out.push(s1.async, s1.hasAttribute('async'));
                // Removing absent async attribute must NOT clear force_async
                s1.removeAttribute('async');
                out.push(s1.async);
                s1.toggleAttribute('async', false);
                out.push(s1.async);
                // Setting async = false clears force_async and removes attribute
                s1.async = false;
                out.push(s1.async, s1.hasAttribute('async'));
                // Setting async = true sets async="" content attribute
                s1.async = true;
                out.push(s1.async, s1.hasAttribute('async'), s1.getAttribute('async') === '');
                // Now removing async yields false because force_async was cleared
                s1.removeAttribute('async');
                out.push(s1.async);

                // setAttribute('async', ...) also clears force_async
                const s2 = document.createElement('script');
                s2.setAttribute('async', 'async');
                out.push(s2.async, s2.hasAttribute('async'));
                s2.removeAttribute('async');
                out.push(s2.async);

                // toggleAttribute('async') adds attribute and clears force_async
                const s3 = document.createElement('script');
                out.push(s3.toggleAttribute('async'), s3.async);
                s3.removeAttribute('async');
                out.push(s3.async);

                // setAttributeNS(null, 'async', '') clears force_async, non-null NS does not
                const s4 = document.createElement('script');
                s4.setAttributeNS('urn:other', 'async', '');
                s4.removeAttribute('async');
                out.push(s4.async);
                s4.setAttributeNS(null, 'async', '');
                s4.removeAttribute('async');
                out.push(s4.async);

                // defer & noModule boolean reflection
                const s5 = document.createElement('script');
                out.push(s5.defer, s5.hasAttribute('defer'));
                s5.defer = true;
                out.push(s5.defer, s5.getAttribute('defer') === '');
                s5.defer = false;
                out.push(s5.defer, s5.hasAttribute('defer'));
                s5.noModule = true;
                out.push(s5.noModule, s5.hasAttribute('nomodule'));
                s5.noModule = false;
                out.push(s5.noModule, s5.hasAttribute('nomodule'));

                // cloneNode of a non-async parser script has force_async = true
                const cloned = p1.cloneNode(false);
                out.push(cloned.async, cloned.hasAttribute('async'));

                // Non-script element does not reflect async/defer attributes
                const div = document.getElementById('d');
                div.async = true;
                out.push(div.hasAttribute('async'), div.async);

                out.join(',');
                "#,
            ),
            "function,function,function,function,function,function,\
             false,false,false,\
             true,true,\
             false,\
             false,true,true,\
             true,false,\
             true,\
             true,\
             false,false,\
             true,true,true,\
             false,\
             true,true,\
             false,\
             true,true,\
             false,\
             true,\
             false,\
             false,false,\
             true,true,\
             false,false,\
             true,true,\
             false,false,\
             true,false,\
             false,true"
        );
    }

    #[test]
    fn dynamic_external_script_records_ordered_flag_from_async_state() {
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        rt.eval_script(
            r#"
            // 1. Default dynamic script -> async === true -> ordered: false
            const a = document.createElement('script');
            a.src = '/default-async.js';
            document.head.appendChild(a);

            // 2. script.async = false before append -> ordered: true
            const b = document.createElement('script');
            b.async = false;
            b.defer = false;
            b.src = '/ordered-1.js';
            document.head.appendChild(b);

            // 3. Connected first, async = false, then src set -> ordered: true
            const c = document.createElement('script');
            document.head.appendChild(c);
            c.async = false;
            c.src = '/ordered-2.js';

            // 4. setAttribute('async', '') then removeAttribute('async') -> ordered: true
            const d = document.createElement('script');
            d.setAttribute('async', '');
            d.removeAttribute('async');
            d.src = '/ordered-3.js';
            document.head.appendChild(d);

            // 5. Explicit async = true -> ordered: false
            const e = document.createElement('script');
            e.async = false;
            e.async = true;
            e.src = '/explicit-async.js';
            document.head.appendChild(e);

            // Mutating .async after preparation must not retroactively change queued flag,
            // and reading .async on an inserted default script must still reflect force_async.
            b.async = true;
            window.__a_async_after = a.async;
            "#,
        )
        .unwrap();

        assert_eq!(eval_str(&mut rt, "window.__a_async_after"), "true");
        let queued: Vec<(String, bool)> = rt
            .pending_scripts
            .iter()
            .map(|p| (p.request.url.path.clone(), p.ordered))
            .collect();
        assert_eq!(
            queued,
            vec![
                ("/default-async.js".to_owned(), false),
                ("/ordered-1.js".to_owned(), true),
                ("/ordered-2.js".to_owned(), true),
                ("/ordered-3.js".to_owned(), true),
                ("/explicit-async.js".to_owned(), false),
            ]
        );
    }

    #[test]
    fn visual_editor_support_check_passes_feature_detection() {
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                window.VisualEditorSupportCheck=function(){return(
                  (function(){try{new Function('(a = 0) => a');return true;}catch(e){return false;}})()
                  && /./g.flags==='g'
                  && !!('contentEditable' in document.createElement('div'))
                  && !!document.createElementNS
                  && (function(){let doc;try{doc=new DOMParser().parseFromString('<body></body>','text/html');}catch(e){}
                      return doc instanceof HTMLDocument;}())
                  && !!(('classList' in document.createElement('_'))||('classList' in document.createElementNS('http://www.w3.org/2000/svg ','g')))
                  && !!('createSVGRect' in document.createElementNS('http://www.w3.org/2000/svg','svg')));
                };
                [
                    VisualEditorSupportCheck(),
                    'contentEditable' in HTMLElement.prototype,
                    'contentEditable' in Element.prototype,
                    'isContentEditable' in HTMLElement.prototype,
                    'designMode' in Document.prototype,
                    'createSVGRect' in SVGSVGElement.prototype,
                    'createSVGRect' in document.createElement('div'),
                ].join(',');
                "#,
            ),
            "true,true,false,true,true,true,false"
        );
    }

    // CODEX13-TESTS-START
    #[test]
    fn noscript_in_documents_without_scripting_follows_chrome_159() {
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const out = [];
                // createHTMLDocument() and DOMParser parse a `noscript` as markup.
                const made = document.implementation.createHTMLDocument('');
                for (const markup of [
                    '<body><noscript>\x00a</noscript>b',
                    '<body><noscript> <p>x</noscript>',
                    '<body><noscript><!--c--><p>x</noscript>',
                    '<body><noscript></noscript><p>x',
                    '<body><noscript><div><p>x</p></div></noscript>y',
                    '<body><noscript><li>a</li></noscript>',
                    '<body><noscript><link><div>x</div></noscript>y',
                    '<body><noscript><p id=fallback>fallback</p></noscript>',
                    '<body><noscript><plaintext>a</noscript>b',
                    '<body><noscript><script>1</script><p>x</noscript>',
                    '<body><noscript><svg><p>x</noscript>y',
                    '<body><noscript><table><tr><td>x</table></noscript>',
                    '<frameset><noscript><p>x</noscript>',
                    '<head></head><noscript><p>x</noscript>',
                    '<head></head><noscript><p>x</noscript><frameset><frame src=a>',
                    '<head><noscript> <link> </noscript></head>',
                    '<head><noscript><link rel=stylesheet></noscript></head><p>y',
                    '<head><noscript><link rel=stylesheet><p>x</noscript>y',
                    '<head><noscript><noscript><p>x</noscript></noscript>',
                    '<head><noscript><p>x</noscript></head><p>y',
                    '<head><noscript><title>t</title></noscript><title>u</title>',
                    '<noscript',
                    '<noscript> <p>x</noscript>',
                    '<noscript>&amp;</noscript>',
                    '<noscript></br><p>x',
                    '<noscript></head><p>x',
                    '<noscript><b>x</b></noscript>y',
                    '<noscript><body>x',
                    '<noscript><br>x</noscript>',
                    '<noscript><div></noscript><p>x',
                    '<noscript><frameset><frame src=a>',
                    '<noscript><html><p>x</noscript>',
                    '<noscript><image src=a>',
                    '<noscript><input><p>x</noscript>',
                    '<noscript><link><p>x</noscript><p>z',
                    '<noscript><meta charset=x><p>x</noscript>',
                    '<noscript><noframes><p>x</noframes></noscript>',
                    '<noscript><p>x</noscript>',
                    '<noscript><script></noscript><p>x',
                    '<noscript><style></noscript>x</style><p>y',
                    '<noscript><style>a</noscript>b',
                    '<noscript><svg><p>x</svg></noscript>y',
                    '<noscript><template><td>x</template></noscript>',
                    '<noscript><textarea>a</noscript>b',
                    '<noscript><textarea>a</noscript>b</textarea><p>c',
                    '<noscript>a <p>x</noscript>',
                    '<noscript>a</noscript',
                    '<template><noscript><p>x</noscript></template>',
                ]) {
                    made.body.innerHTML = markup;
                    out.push(made.body.innerHTML);
                }
                for (const markup of [
                    '<body><noscript><p id=fallback>fallback</p></noscript>',
                    '<noscript><p>x</noscript>',
                    '<head><noscript><link rel=stylesheet></noscript></head><p>y',
                    '<head><noscript><link rel=stylesheet><p>x</noscript>y',
                    '<head></head><noscript><p>x</noscript>',
                    '<noscript><style>a</noscript>b',
                    '<noscript>&amp;</noscript>',
                    '<noscript><b>x</b></noscript>y',
                    '<noscript>a</noscript',
                    '<noscript',
                    '<noscript><textarea>a</noscript>b',
                    '<template><noscript><p>x</noscript></template>',
                    '<body><noscript>\x00a</noscript>b',
                    '<body><noscript><link><div>x</div></noscript>y',
                    '<head><noscript><title>t</title></noscript><title>u</title>',
                    '<head><noscript><noscript><p>x</noscript></noscript>',
                    '<body><noscript><script>1</script><p>x</noscript>',
                    '<body><noscript><plaintext>a</noscript>b',
                    '<body><noscript><svg><p>x</noscript>y',
                    '<frameset><noscript><p>x</noscript>',
                    '<head></head><noscript><p>x</noscript><frameset><frame src=a>',
                    '<body><noscript></noscript><p>x',
                    '<body><noscript> <p>x</noscript>',
                    '<body><noscript><div><p>x</p></div></noscript>y',
                    '<body><noscript><li>a</li></noscript>',
                    '<body><noscript><!--c--><p>x</noscript>',
                    '<body><noscript><table><tr><td>x</table></noscript>',
                    '<noscript> <p>x</noscript>',
                    '<noscript>a <p>x</noscript>',
                    '<noscript><meta charset=x><p>x</noscript>',
                    '<noscript><noframes><p>x</noframes></noscript>',
                    '<noscript><br>x</noscript>',
                    '<noscript><body>x',
                    '<noscript><input><p>x</noscript>',
                    '<noscript><image src=a>',
                    '<noscript><template><td>x</template></noscript>',
                    '<noscript><frameset><frame src=a>',
                    '<noscript><html><p>x</noscript>',
                    '<noscript><div></noscript><p>x',
                    '<noscript></head><p>x',
                    '<noscript></br><p>x',
                    '<noscript><style></noscript>x</style><p>y',
                    '<noscript><link><p>x</noscript><p>z',
                    '<head><noscript><p>x</noscript></head><p>y',
                    '<head><noscript> <link> </noscript></head>',
                    '<noscript><textarea>a</noscript>b</textarea><p>c',
                    '<noscript><script></noscript><p>x',
                    '<noscript><svg><p>x</svg></noscript>y',
                ]) {
                    const parsed = new DOMParser().parseFromString(markup, 'text/html');
                    out.push(parsed.documentElement.outerHTML + '|' + (parsed.body ? parsed.body.outerHTML : 'NOBODY'));
                }
                const mark = '<noscript><p>x</noscript>y';
                const run = (name, d, setBody) => {
                    if (setBody) d.body.innerHTML = '<div id="a"><p>start</p><i>end</i></div>';
                    const body = d.body;
                    body.insertAdjacentHTML('beforeend', mark);
                    out.push(name + ' adj=' + body.innerHTML);
                    body.innerHTML = '<div id="a"><p>start</p><i>end</i></div>';
                    const a = d.getElementById('a');
                    const r = d.createRange();
                    r.selectNodeContents(a);
                    const f = r.createContextualFragment(mark);
                    out.push(name + ' ccf=' + f.firstChild.outerHTML + '|' + a.innerHTML);
                    a.insertAdjacentHTML('beforeend', mark);
                    out.push(name + ' adjdiv=' + a.innerHTML);
                    const t = d.createElement('template');
                    t.innerHTML = mark;
                    out.push(name + ' tpl=' + t.innerHTML);
                    const n = d.createElement('noscript');
                    n.innerHTML = '<b>x</b>';
                    out.push(name + ' ns=' + n.innerHTML + '|' + n.childNodes.length + '|' + n.firstChild.nodeType);
                    const o = d.createElement('div');
                    body.appendChild(o);
                    o.outerHTML = mark;
                    out.push(name + ' outer=' + body.innerHTML);
                    const h = d.createElement('div');
                    body.appendChild(h);
                    const s = h.attachShadow({mode: 'open'});
                    s.innerHTML = mark;
                    out.push(name + ' shadow=' + s.innerHTML);
                };
                run('inert', new DOMParser().parseFromString('<!doctype html><body><div id="a"><p>start</p><i>end</i></div>', 'text/html'), false);
                run('made', document.implementation.createHTMLDocument(''), true);
                run('live', document, true);
                out.push(document.body.innerHTML);
                out.join('\n');
                "#,
            ),
            [
            "<noscript>a</noscript>b",
            "<noscript> <p>x</p></noscript>",
            "<noscript><!--c--><p>x</p></noscript>",
            "<noscript></noscript><p>x</p>",
            "<noscript><div><p>x</p></div></noscript>y",
            "<noscript><li>a</li></noscript>",
            "<noscript><link><div>x</div></noscript>y",
            "<noscript><p id=\"fallback\">fallback</p></noscript>",
            "<noscript><plaintext>a</noscript>b</plaintext></noscript>",
            "<noscript><script>1</script><p>x</p></noscript>",
            "<noscript><svg></svg><p>xy</p></noscript>",
            "<noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript>",
            "<noscript><p>x</p></noscript>",
            "<noscript><p>x</p></noscript>",
            "<noscript><p>x</p></noscript>",
            "<noscript> <link> </noscript>",
            "<noscript><link rel=\"stylesheet\"></noscript><p>y</p>",
            "<noscript><link rel=\"stylesheet\"><p>xy</p></noscript>",
            "<noscript><noscript><p>x</p></noscript></noscript>",
            "<noscript><p>x</p><p>y</p></noscript>",
            "<noscript><title>t</title></noscript><title>u</title>",
            "",
            "<noscript> <p>x</p></noscript>",
            "<noscript>&amp;</noscript>",
            "<noscript><br><p>x</p></noscript>",
            "<noscript><p>x</p></noscript>",
            "<noscript><b>x</b></noscript>y",
            "<noscript>x</noscript>",
            "<noscript><br>x</noscript>",
            "<noscript><div><p>x</p></div></noscript>",
            "<noscript></noscript>",
            "<noscript><p>x</p></noscript>",
            "<noscript><img src=\"a\"></noscript>",
            "<noscript><input><p>x</p></noscript>",
            "<noscript><link><p>x</p><p>z</p></noscript>",
            "<noscript><meta charset=\"x\"><p>x</p></noscript>",
            "<noscript><noframes><p>x</noframes></noscript>",
            "<noscript><p>x</p></noscript>",
            "<noscript><script></noscript><p>x</script></noscript>",
            "<noscript><style></noscript>x</style><p>y</p></noscript>",
            "<noscript><style>a</noscript>b</style></noscript>",
            "<noscript><svg></svg><p>xy</p></noscript>",
            "<noscript><template><td>x</td></template></noscript>",
            "<noscript><textarea>a&lt;/noscript&gt;b</textarea></noscript>",
            "<noscript><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></noscript>",
            "<noscript>a <p>x</p></noscript>",
            "<noscript>a</noscript>",
            "<template><noscript><p>x</p></noscript></template>",
            "<html><head></head><body><noscript><p id=\"fallback\">fallback</p></noscript></body></html>|<body><noscript><p id=\"fallback\">fallback</p></noscript></body>",
            "<html><head><noscript></noscript></head><body><p>x</p></body></html>|<body><p>x</p></body>",
            "<html><head><noscript><link rel=\"stylesheet\"></noscript></head><body><p>y</p></body></html>|<body><p>y</p></body>",
            "<html><head><noscript><link rel=\"stylesheet\"></noscript></head><body><p>xy</p></body></html>|<body><p>xy</p></body>",
            "<html><head></head><body><noscript><p>x</p></noscript></body></html>|<body><noscript><p>x</p></noscript></body>",
            "<html><head><noscript><style>a</noscript>b</style></noscript></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><body>&amp;</body></html>|<body>&amp;</body>",
            "<html><head><noscript></noscript></head><body><b>x</b>y</body></html>|<body><b>x</b>y</body>",
            "<html><head><noscript></noscript></head><body>a</body></html>|<body>a</body>",
            "<html><head></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><body><textarea>a&lt;/noscript&gt;b</textarea></body></html>|<body><textarea>a&lt;/noscript&gt;b</textarea></body>",
            "<html><head><template><noscript><p>x</p></noscript></template></head><body></body></html>|<body></body>",
            "<html><head></head><body><noscript>a</noscript>b</body></html>|<body><noscript>a</noscript>b</body>",
            "<html><head></head><body><noscript><link><div>x</div></noscript>y</body></html>|<body><noscript><link><div>x</div></noscript>y</body>",
            "<html><head><noscript></noscript><title>t</title><title>u</title></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><body><p>x</p></body></html>|<body><p>x</p></body>",
            "<html><head></head><body><noscript><script>1</script><p>x</p></noscript></body></html>|<body><noscript><script>1</script><p>x</p></noscript></body>",
            "<html><head></head><body><noscript><plaintext>a</noscript>b</plaintext></noscript></body></html>|<body><noscript><plaintext>a</noscript>b</plaintext></noscript></body>",
            "<html><head></head><body><noscript><svg></svg><p>xy</p></noscript></body></html>|<body><noscript><svg></svg><p>xy</p></noscript></body>",
            "<html><head></head><frameset></frameset></html>|<frameset></frameset>",
            "<html><head></head><body><noscript><p>x</p></noscript></body></html>|<body><noscript><p>x</p></noscript></body>",
            "<html><head></head><body><noscript></noscript><p>x</p></body></html>|<body><noscript></noscript><p>x</p></body>",
            "<html><head></head><body><noscript> <p>x</p></noscript></body></html>|<body><noscript> <p>x</p></noscript></body>",
            "<html><head></head><body><noscript><div><p>x</p></div></noscript>y</body></html>|<body><noscript><div><p>x</p></div></noscript>y</body>",
            "<html><head></head><body><noscript><li>a</li></noscript></body></html>|<body><noscript><li>a</li></noscript></body>",
            "<html><head></head><body><noscript><!--c--><p>x</p></noscript></body></html>|<body><noscript><!--c--><p>x</p></noscript></body>",
            "<html><head></head><body><noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript></body></html>|<body><noscript><table><tbody><tr><td>x</td></tr></tbody></table></noscript></body>",
            "<html><head><noscript> </noscript></head><body><p>x</p></body></html>|<body><p>x</p></body>",
            "<html><head><noscript></noscript></head><body>a <p>x</p></body></html>|<body>a <p>x</p></body>",
            "<html><head><noscript><meta charset=\"x\"></noscript></head><body><p>x</p></body></html>|<body><p>x</p></body>",
            "<html><head><noscript><noframes><p>x</noframes></noscript></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><body><br>x</body></html>|<body><br>x</body>",
            "<html><head><noscript></noscript></head><body>x</body></html>|<body>x</body>",
            "<html><head><noscript></noscript></head><body><input><p>x</p></body></html>|<body><input><p>x</p></body>",
            "<html><head><noscript></noscript></head><body><img src=\"a\"></body></html>|<body><img src=\"a\"></body>",
            "<html><head><noscript></noscript><template><td>x</td></template></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><frameset><frame src=\"a\"></frameset></html>|<frameset><frame src=\"a\"></frameset>",
            "<html><head><noscript></noscript></head><body><p>x</p></body></html>|<body><p>x</p></body>",
            "<html><head><noscript></noscript></head><body><div><p>x</p></div></body></html>|<body><div><p>x</p></div></body>",
            "<html><head><noscript></noscript></head><body><p>x</p></body></html>|<body><p>x</p></body>",
            "<html><head><noscript></noscript></head><body><br><p>x</p></body></html>|<body><br><p>x</p></body>",
            "<html><head><noscript><style></noscript>x</style></noscript></head><body><p>y</p></body></html>|<body><p>y</p></body>",
            "<html><head><noscript><link></noscript></head><body><p>x</p><p>z</p></body></html>|<body><p>x</p><p>z</p></body>",
            "<html><head><noscript></noscript></head><body><p>x</p><p>y</p></body></html>|<body><p>x</p><p>y</p></body>",
            "<html><head><noscript> <link> </noscript></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><body><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></body></html>|<body><textarea>a&lt;/noscript&gt;b</textarea><p>c</p></body>",
            "<html><head><noscript></noscript><script></noscript><p>x</script></head><body></body></html>|<body></body>",
            "<html><head><noscript></noscript></head><body><svg></svg><p>xy</p></body></html>|<body><svg></svg><p>xy</p></body>",
            "inert adj=<div id=\"a\"><p>start</p><i>end</i></div><noscript><p>xy</p></noscript>",
            "inert ccf=<noscript><p>xy</p></noscript>|<p>start</p><i>end</i>",
            "inert adjdiv=<p>start</p><i>end</i><noscript><p>xy</p></noscript>",
            "inert tpl=<noscript><p>xy</p></noscript>",
            "inert ns=<b>x</b>|1|1",
            "inert outer=<div id=\"a\"><p>start</p><i>end</i><noscript><p>xy</p></noscript></div><noscript><p>xy</p></noscript>",
            "inert shadow=<noscript><p>xy</p></noscript>",
            "made adj=<div id=\"a\"><p>start</p><i>end</i></div><noscript><p>xy</p></noscript>",
            "made ccf=<noscript><p>xy</p></noscript>|<p>start</p><i>end</i>",
            "made adjdiv=<p>start</p><i>end</i><noscript><p>xy</p></noscript>",
            "made tpl=<noscript><p>xy</p></noscript>",
            "made ns=<b>x</b>|1|1",
            "made outer=<div id=\"a\"><p>start</p><i>end</i><noscript><p>xy</p></noscript></div><noscript><p>xy</p></noscript>",
            "made shadow=<noscript><p>xy</p></noscript>",
            "live adj=<div id=\"a\"><p>start</p><i>end</i></div><noscript><p>x</noscript>y",
            "live ccf=<noscript><p>x</noscript>|<p>start</p><i>end</i>",
            "live adjdiv=<p>start</p><i>end</i><noscript><p>x</noscript>y",
            "live tpl=<noscript><p>xy</p></noscript>",
            "live ns=<b>x</b>|1|3",
            "live outer=<div id=\"a\"><p>start</p><i>end</i><noscript><p>x</noscript>y</div><noscript><p>x</noscript>y",
            "live shadow=<noscript><p>x</noscript>y",
            "<div id=\"a\"><p>start</p><i>end</i><noscript><p>x</noscript>y</div><noscript><p>x</noscript>y<div></div>",
            ]
            .join("\n")
        );
    }
    // CODEX13-TESTS-END

    // CODEX14-TESTS-START
    #[test]
    fn template_contents_are_parsed_without_scripting_like_chrome_159() {
        let mut rt = runtime(
            "<!doctype html><html><head></head><body><template id=in><noscript></noscript><div></div></template></body></html>",
        );
        // Chrome 159 (codex14_159.py): scripting is off for the nodes of
        // template contents, so a `noscript` in them takes markup through
        // every path that parses a fragment; in the live document its
        // `innerHTML` is text.
        assert_eq!(
            eval_str(
                &mut rt,
                r#"

(()=>{
  const out = [];
  const show = (name, n) => out.push(name + '=' + [n.innerHTML, n.childNodes.length, n.firstChild ? n.firstChild.nodeType : 'none', n.textContent].join('|'));
  const t = document.createElement('template');
  t.innerHTML = '<noscript></noscript>';
  const n = t.content.firstChild;
  n.innerHTML = '<b>x</b>';
  show('detached-template-noscript-innerHTML', n);
  out.push('template-innerHTML=' + t.innerHTML);
  const n2 = t.content.appendChild(document.createElement('noscript'));
  n2.innerHTML = '<b>y</b>';
  show('template-appended-noscript-innerHTML', n2);
  const inDoc = document.getElementById('in');
  const n3 = inDoc.content.firstChild;
  n3.innerHTML = '<b>z</b>';
  show('document-template-noscript-innerHTML', n3);
  out.push('document-template-innerHTML=' + inDoc.innerHTML);
  const d = inDoc.content.querySelector('div');
  d.insertAdjacentHTML('beforeend', '<noscript><b>x</b></noscript>');
  out.push('adjdiv-in-template=' + d.innerHTML);
  const r = document.createRange();
  r.selectNodeContents(inDoc.content);
  const f = r.createContextualFragment('<noscript><b>x</b></noscript>');
  out.push('ccf-in-template=' + f.firstChild.innerHTML + '|' + f.firstChild.firstChild.nodeType);
  const outer = document.createElement('noscript');
  inDoc.content.appendChild(outer);
  outer.outerHTML = '<noscript><b>o</b></noscript>';
  out.push('outer-in-template=' + inDoc.content.lastChild.innerHTML + '|' + inDoc.content.lastChild.firstChild.nodeType);
  const t2 = document.createElement('template');
  t2.innerHTML = '<template><noscript></noscript></template>';
  const inner = t2.content.firstChild.content.firstChild;
  inner.innerHTML = '<b>n</b>';
  show('nested-template-noscript-innerHTML', inner);
  out.push('nested-template-innerHTML=' + t2.innerHTML);
  const live = document.createElement('noscript');
  live.innerHTML = '<b>x</b>';
  show('live-noscript-innerHTML', live);
  const pd = new DOMParser().parseFromString('<template><noscript></noscript></template>', 'text/html');
  const pn = pd.querySelector('template').content.firstChild;
  pn.innerHTML = '<b>p</b>';
  show('domparser-template-noscript-innerHTML', pn);
  const plain = document.createElement('template');
  plain.innerHTML = '<plaintext></plaintext>';
  const pl = plain.content.firstChild;
  pl.innerHTML = '<b>x</b>';
  out.push('plaintext-in-template=' + pl.innerHTML + '|' + pl.firstChild.nodeType);
  const st = document.createElement('template');
  st.innerHTML = '<style></style>';
  st.content.firstChild.innerHTML = '<b>x</b>';
  out.push('style-in-template=' + st.content.firstChild.innerHTML + '|' + st.content.firstChild.firstChild.nodeType);
  const host = document.createElement('div');
  inDoc.content.appendChild(host);
  const s = host.attachShadow({mode:'open'});
  s.innerHTML = '<noscript></noscript>';
  const sn = s.firstChild;
  sn.innerHTML = '<b>s</b>';
  show('shadow-in-template-noscript-innerHTML', sn);
  return out.join('\n');
})()
                "#,
            ),
            [
            "detached-template-noscript-innerHTML=<b>x</b>|1|1|x",
            "template-innerHTML=<noscript><b>x</b></noscript>",
            "template-appended-noscript-innerHTML=<b>y</b>|1|1|y",
            "document-template-noscript-innerHTML=<b>z</b>|1|1|z",
            "document-template-innerHTML=<noscript><b>z</b></noscript><div></div>",
            "adjdiv-in-template=<noscript><b>x</b></noscript>",
            "ccf-in-template=<b>x</b>|1",
            "outer-in-template=<b>o</b>|1",
            "nested-template-noscript-innerHTML=<b>n</b>|1|1|n",
            "nested-template-innerHTML=<template><noscript><b>n</b></noscript></template>",
            "live-noscript-innerHTML=<b>x</b>|1|3|<b>x</b>",
            "domparser-template-noscript-innerHTML=<b>p</b>|1|1|p",
            "plaintext-in-template=<b>x</b>|3",
            "style-in-template=<b>x</b>|3",
            "shadow-in-template-noscript-innerHTML=<b>s</b>|1|1|s",
            ]
            .join("\n")
        );
    }
    // CODEX14-TESTS-END



    // CODEX15-TESTS-START
    #[test]
    fn processing_instruction_dom_and_serialization_follow_chrome_159() {
        // Chrome 159 (codex15e_159.py): createProcessingInstruction nodes
        // serialize as `<?target data?>` with a space before empty data, in
        // HTML and XML serialization alike; target, data, nodeName, prefix and
        // localName are as measured.
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        let result = eval_str(
            &mut rt,
            r#"
(()=>{
      const c = document.createElement('div');
      const pi = document.createProcessingInstruction('a', '');
      const pi2 = document.createProcessingInstruction('b', 'x');
      c.appendChild(pi); c.appendChild(pi2);
      const xml = new DOMParser().parseFromString('<r/>', 'application/xml');
      const xpi = xml.createProcessingInstruction('a', '');
      const xpi2 = xml.createProcessingInstruction('b', 'x');
      xml.documentElement.appendChild(xpi); xml.documentElement.appendChild(xpi2);
      return [c.innerHTML, pi.nodeType, pi.target, pi.data, new XMLSerializer().serializeToString(xml),
              new XMLSerializer().serializeToString(pi), new XMLSerializer().serializeToString(c),
              pi.nodeName, pi.prefix, pi.localName, Object.prototype.toString.call(pi)].join(' || ');
    })()
            "#,
        );
        assert_eq!(result, "<?a ?><?b x?> || 7 || a ||  || <r><?a ?><?b x?></r> || <?a ?> || <div xmlns=\"http://www.w3.org/1999/xhtml\"><?a ?><?b x?></div> || a ||  ||  || [object ProcessingInstruction]");
    }
    // CODEX15-TESTS-END

    // CODEX15F-TESTS-START
    #[test]
    fn raw_text_inner_html_domparser_and_contextual_fragment_follow_chrome_159() {
        // Chrome 159 (codex15f_159.py): `innerHTML` of raw-text elements,
        // their `DOMParser` documents and `Range.createContextualFragment`
        // in a `textarea` follow the same RCDATA/RAWTEXT rules as the parser.
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        let result = eval_str(
            &mut rt,
            r#"
(() => {
  const out = [];
  const show = (ctx, m, c) => out.push(ctx + '|' + m + '|' + [c.childNodes.length, c.firstChild ? c.firstChild.nodeType : 'none', c.textContent, c.innerHTML].join('|'));
  for (const ctx of [
                    'textarea',
                    'title',
                    'style',
                    'xmp',
                    'script',
                    'plaintext',
                    'noscript',
  ]) {
    for (const m of [
                    '<?pi x>z',
                    '<b>x</b>',
                    'a&amp;b&lt;c&gt;d',
                    'a\x00b',
                    'a</textarea>b',
    ]) {
      const c = document.createElement(ctx);
      c.innerHTML = m;
      show(ctx, m, c);
    }
  }
  for (const m of [
                    '<?pi x>z',
                    'a\x00b',
                    'a&amp;b',
                    '</textarea>a',
                    '\na',
  ]) {
    const d = new DOMParser().parseFromString('<!doctype html>', 'text/html');
    const c = d.createElement('textarea');
    c.innerHTML = m;
    show('domparser', m, c);
  }
  for (const m of [
                    '<?pi x>z',
                    '<b>x</b>',
                    'a&amp;b',
  ]) {
    const c = document.createElement('textarea');
    const r = document.createRange();
    r.selectNodeContents(c);
    const f = r.createContextualFragment(m);
    out.push('ccf|' + m + '|' + [f.childNodes.length, f.firstChild ? f.firstChild.nodeType : 'none', f.textContent].join('|'));
  }
  return out.join('\n');
})()
            "#,
        );
        assert_eq!(
            result,
            [
            "textarea|<?pi x>z|1|3|<?pi x>z|&lt;?pi x&gt;z",
            "textarea|<b>x</b>|1|3|<b>x</b>|&lt;b&gt;x&lt;/b&gt;",
            "textarea|a&amp;b&lt;c&gt;d|1|3|a&b<c>d|a&amp;b&lt;c&gt;d",
            "textarea|a\u{0}b|1|3|ab|ab",
            "textarea|a</textarea>b|1|3|a</textarea>b|a&lt;/textarea&gt;b",
            "title|<?pi x>z|1|3|<?pi x>z|&lt;?pi x&gt;z",
            "title|<b>x</b>|1|3|<b>x</b>|&lt;b&gt;x&lt;/b&gt;",
            "title|a&amp;b&lt;c&gt;d|1|3|a&b<c>d|a&amp;b&lt;c&gt;d",
            "title|a\u{0}b|1|3|ab|ab",
            "title|a</textarea>b|1|3|a</textarea>b|a&lt;/textarea&gt;b",
            "style|<?pi x>z|1|3|<?pi x>z|<?pi x>z",
            "style|<b>x</b>|1|3|<b>x</b>|<b>x</b>",
            "style|a&amp;b&lt;c&gt;d|1|3|a&amp;b&lt;c&gt;d|a&amp;b&lt;c&gt;d",
            "style|a\u{0}b|1|3|a�b|a�b",
            "style|a</textarea>b|1|3|a</textarea>b|a</textarea>b",
            "xmp|<?pi x>z|1|3|<?pi x>z|<?pi x>z",
            "xmp|<b>x</b>|1|3|<b>x</b>|<b>x</b>",
            "xmp|a&amp;b&lt;c&gt;d|1|3|a&amp;b&lt;c&gt;d|a&amp;b&lt;c&gt;d",
            "xmp|a\u{0}b|1|3|a�b|a�b",
            "xmp|a</textarea>b|1|3|a</textarea>b|a</textarea>b",
            "script|<?pi x>z|1|3|<?pi x>z|<?pi x>z",
            "script|<b>x</b>|1|3|<b>x</b>|<b>x</b>",
            "script|a&amp;b&lt;c&gt;d|1|3|a&amp;b&lt;c&gt;d|a&amp;b&lt;c&gt;d",
            "script|a\u{0}b|1|3|a�b|a�b",
            "script|a</textarea>b|1|3|a</textarea>b|a</textarea>b",
            "plaintext|<?pi x>z|1|3|<?pi x>z|<?pi x>z",
            "plaintext|<b>x</b>|1|3|<b>x</b>|<b>x</b>",
            "plaintext|a&amp;b&lt;c&gt;d|1|3|a&amp;b&lt;c&gt;d|a&amp;b&lt;c&gt;d",
            "plaintext|a\u{0}b|1|3|a�b|a�b",
            "plaintext|a</textarea>b|1|3|a</textarea>b|a</textarea>b",
            "noscript|<?pi x>z|1|3|<?pi x>z|<?pi x>z",
            "noscript|<b>x</b>|1|3|<b>x</b>|<b>x</b>",
            "noscript|a&amp;b&lt;c&gt;d|1|3|a&amp;b&lt;c&gt;d|a&amp;b&lt;c&gt;d",
            "noscript|a\u{0}b|1|3|a�b|a�b",
            "noscript|a</textarea>b|1|3|a</textarea>b|a</textarea>b",
            "domparser|<?pi x>z|1|3|<?pi x>z|&lt;?pi x&gt;z",
            "domparser|a\u{0}b|1|3|ab|ab",
            "domparser|a&amp;b|1|3|a&b|a&amp;b",
            "domparser|</textarea>a|1|3|</textarea>a|&lt;/textarea&gt;a",
            "domparser|\na|1|3|\na|\na",
            "ccf|<?pi x>z|1|3|<?pi x>z",
            "ccf|<b>x</b>|1|3|<b>x</b>",
            "ccf|a&amp;b|1|3|a&b",
            ]
            .join("\n")
        );
    }
    // CODEX15F-TESTS-END

    // CODEX16-TESTS-START
    #[test]
    fn textarea_inner_html_syncs_value_and_selection_follow_chrome_159() {
        // Chrome 159 (codex16_159.py): assigning `innerHTML` of a textarea
        // replaces its text and, while the value is not dirty, makes that text
        // the value and resets the selection; a dirty value and its selection
        // stay as they are.
        let mut rt = runtime("<!doctype html><body><textarea id=t>old</textarea></body>");
        let result = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const t = document.getElementById('t');
      out.push('start=' + [t.value, t.textContent, t.selectionStart, t.selectionEnd].join('|'));
      t.innerHTML = 'new&amp;value';
      out.push('innerHTML=' + [t.value, t.textContent, t.innerHTML, t.selectionStart, t.selectionEnd].join('|'));
      t.selectionStart = 2; t.selectionEnd = 5;
      t.innerHTML = '<b>x</b>';
      out.push('afterSel=' + [t.value, t.textContent, t.innerHTML, t.selectionStart, t.selectionEnd].join('|'));
      const c = document.createElement('textarea');
      c.innerHTML = 'a&amp;b';
      out.push('created=' + [c.value, c.textContent, c.selectionStart, c.selectionEnd].join('|'));
      c.value = 'dirty';
      c.selectionStart = 1; c.selectionEnd = 3;
      c.innerHTML = 'other';
      out.push('dirty=' + [c.value, c.textContent, c.innerHTML, c.selectionStart, c.selectionEnd].join('|'));
      const d = document.createElement('textarea');
      d.innerHTML = 'one';
      d.value = 'one';
      d.selectionStart = 1; d.selectionEnd = 2;
      d.innerHTML = 'two';
      out.push('sameValue=' + [d.value, d.selectionStart, d.selectionEnd].join('|'));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(result, "start=old|old|0|0\ninnerHTML=new&value|new&value|new&amp;value|0|0\nafterSel=<b>x</b>|<b>x</b>|&lt;b&gt;x&lt;/b&gt;|0|0\ncreated=a&b|a&b|0|0\ndirty=dirty|other|other|1|3\nsameValue=one|1|2");
    }

    #[test]
    fn written_table_markup_keeps_insertion_context_like_chrome_159() {
        // Chrome 159 (codex16_159.py, codex16b_159.py): `document.write()`
        // from a script inside a table (or a child document) is parsed in the
        // context of the element the nodes go into, so rows, cells, columns
        // and captions are kept. Cases with a single write are checked; text
        // and flow content written into a table (foster parenting) and writes
        // that reopen a table part from a previous write stay out.
        fn first_script(doc: &ferrum_html::Document) -> ferrum_html::NodeId {
            let mut stack = vec![doc.root()];
            while let Some(id) = stack.pop() {
                if doc.as_element(id).is_some_and(|el| {
                    el.namespace == ferrum_html::Namespace::Html && el.tag_name == "script"
                }) {
                    return id;
                }
                stack.extend(doc.children(id));
            }
            panic!("no script element");
        }
        let cases = [
            ("<table><script>document.write('<tr><td>cell</td></tr>')</script></table>", "<tr><td>cell</td></tr>", "<table><script>document.write('<tr><td>cell</td></tr>')</script><tbody><tr><td>cell</td></tr></tbody></table>"),
            ("<table><tbody><script>document.write('<tr><td>c</td></tr>')</script></tbody></table>", "<tr><td>c</td></tr>", "<table><tbody><script>document.write('<tr><td>c</td></tr>')</script><tr><td>c</td></tr></tbody></table>"),
            ("<table><tr><script>document.write('<td>x</td>')</script></tr></table>", "<td>x</td>", "<table><tbody><tr><script>document.write('<td>x</td>')</script><td>x</td></tr></tbody></table>"),
            ("<table><tr><td><script>document.write('<b>x</b>')</script></td></tr></table>", "<b>x</b>", "<table><tbody><tr><td><script>document.write('<b>x</b>')</script><b>x</b></td></tr></tbody></table>"),
            ("<table><colgroup><script>document.write('<col>')</script></colgroup></table>", "<col>", "<table><colgroup></colgroup><script>document.write('<col>')</script><colgroup><col></colgroup></table>"),
            ("<table><caption><script>document.write('<b>x</b>')</script></caption></table>", "<b>x</b>", "<table><caption><script>document.write('<b>x</b>')</script><b>x</b></caption></table>"),
            ("<table><script>document.write('<td>c</td>')</script></table>", "<td>c</td>", "<table><script>document.write('<td>c</td>')</script><tbody><tr><td>c</td></tr></tbody></table>"),
            ("<table><tr><script>document.write('<td>a</td><td>b</td>')</script></tr></table>", "<td>a</td><td>b</td>", "<table><tbody><tr><script>document.write('<td>a</td><td>b</td>')</script><td>a</td><td>b</td></tr></tbody></table>"),
            ("<table><script>document.write('<tbody><tr><td>x</td></tr></tbody>')</script></table>", "<tbody><tr><td>x</td></tr></tbody>", "<table><script>document.write('<tbody><tr><td>x</td></tr></tbody>')</script><tbody><tr><td>x</td></tr></tbody></table>"),
            ("<div><script>document.write('<td>x</td>')</script></div>", "<td>x</td>", "<div><script>document.write('<td>x</td>')</script>x</div>"),
            ("<select><script>document.write('<option>x</option>')</script></select>", "<option>x</option>", "<select><script>document.write('<option>x</option>')</script><option>x</option></select>"),
            ("<table><script>document.write('<tr><td>a</td></tr>')</script>", "<tr><td>a</td></tr>", "<table><script>document.write('<tr><td>a</td></tr>')</script><tbody><tr><td>a</td></tr></tbody></table>"),
            ("<table><tbody><tr><td><table><script>document.write('<tr><td>in</td></tr>')</script></table></td></tr></tbody></table>", "<tr><td>in</td></tr>", "<table><tbody><tr><td><table><script>document.write('<tr><td>in</td></tr>')</script><tbody><tr><td>in</td></tr></tbody></table></td></tr></tbody></table>"),
            ("<table><script>document.write('<caption>c</caption>')</script></table>", "<caption>c</caption>", "<table><script>document.write('<caption>c</caption>')</script><caption>c</caption></table>"),
            ("<table><script>document.write('<colgroup><col></colgroup>')</script></table>", "<colgroup><col></colgroup>", "<table><script>document.write('<colgroup><col></colgroup>')</script><colgroup><col></colgroup></table>"),
            ("<table><script>document.write('<thead><tr><th>h</th></tr></thead>')</script></table>", "<thead><tr><th>h</th></tr></thead>", "<table><script>document.write('<thead><tr><th>h</th></tr></thead>')</script><thead><tr><th>h</th></tr></thead></table>"),
            ("<table><tr><td></td></tr><script>document.write('<tr><td>b</td></tr>')</script></table>", "<tr><td>b</td></tr>", "<table><tbody><tr><td></td></tr><script>document.write('<tr><td>b</td></tr>')</script><tr><td>b</td></tr></tbody></table>"),
            ("<table><tbody></tbody><script>document.write('<tr><td>c</td></tr>')</script></table>", "<tr><td>c</td></tr>", "<table><tbody></tbody><script>document.write('<tr><td>c</td></tr>')</script><tbody><tr><td>c</td></tr></tbody></table>"),
            ("<table><script>document.write('<template><tr><td>t</td></tr></template>')</script></table>", "<template><tr><td>t</td></tr></template>", "<table><script>document.write('<template><tr><td>t</td></tr></template>')</script><template><tr><td>t</td></tr></template></table>"),
            ("<table><script>document.write('<!--c--><tr><td>a</td></tr>')</script></table>", "<!--c--><tr><td>a</td></tr>", "<table><script>document.write('<!--c--><tr><td>a</td></tr>')</script><!--c--><tbody><tr><td>a</td></tr></tbody></table>"),
            ("<table><script>document.write('<col>')</script></table>", "<col>", "<table><script>document.write('<col>')</script><colgroup><col></colgroup></table>"),
            ("<table><script>document.write('<caption>c')</script></table>", "<caption>c", "<table><script>document.write('<caption>c')</script><caption>c</caption></table>"),
        ];
        for (page, written, expected) in cases {
            let html = format!("<!doctype html><body>{}", page);
            let mut rt = runtime(&html);
            let sid = first_script(&rt.doc);
            let saved = rt.push_current_script(Some(sid));
            super::insert_main_write(&mut rt, written);
            rt.pop_current_script(saved);
            let body = rt.doc.body().unwrap();
            let actual = rt.doc.inner_html(body);
            assert_eq!(actual, expected, "main write {page}");
        }
        for (page, written, expected) in cases {
            let html = format!("<!doctype html><body>{}", page);
            let mut rt = runtime(&html);
            let sid = first_script(&rt.doc);
            let doc_nid = rt.doc.root();
            super::insert_child_write(&mut rt, doc_nid, sid, written);
            let body = rt.doc.body().unwrap();
            let actual = rt.doc.inner_html(body);
            assert_eq!(actual, expected, "child write {page}");
        }
    }
    // CODEX16-TESTS-END

    // CODEX17-TESTS-START
    #[test]
    fn template_context_inbody_table_parts_follow_chrome_159() {
        // Chrome 159 (codex17_159.py): a fragment whose context is a
        // template parses table parts only while the template is still in its
        // initial mode; after a non-head start tag (`div`) the context is "in
        // body" and `td`/`tr`/`col` are ignored, so `<td><svg></td><script>`
        // keeps the script inside the SVG element and CDATA is text.
        let mut rt = runtime("<!doctype html><body></body>");
        for (script, expected) in [
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><td><svg></td><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><svg><script>x</script></svg>\",[[\"http://www.w3.org/2000/svg\",\"x\"]],[[\"http://www.w3.org/2000/svg\",1]]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><td><svg></svg></td><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><svg></svg><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[[\"http://www.w3.org/2000/svg\",0]]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><td></td><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><tr><td></td></tr><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><col><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><table><tr><td></td></tr></table><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><table><tbody><tr><td></td></tr></tbody></table><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><td><svg><desc></td><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><svg><desc><script><![CDATA[x]]></script></desc></svg>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[[\"http://www.w3.org/2000/svg\",1]]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<td><svg></td><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<td><svg></svg></td><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[[\"http://www.w3.org/2000/svg\",0]]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<div></div><td><svg></svg><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<div></div><svg></svg><script><![CDATA[x]]></script>\",[[\"http://www.w3.org/1999/xhtml\",\"<![CDATA[x]]>\"]],[[\"http://www.w3.org/2000/svg\",0]]]"),
            (r#"(()=>{const t=document.createElement('template');t.innerHTML="<body><td><svg></td><script><![CDATA[x]]></script>";const scripts=[...t.content.querySelectorAll('script')].map(s => [s.namespaceURI, s.textContent]);const svgs=[...t.content.querySelectorAll('svg')].map(s => [s.namespaceURI, s.children.length]);return JSON.stringify([t.innerHTML, scripts, svgs]);})()"#, "[\"<svg><script>x</script></svg>\",[[\"http://www.w3.org/2000/svg\",\"x\"]],[[\"http://www.w3.org/2000/svg\",1]]]"),
        ] {
            let actual = eval_str(&mut rt, script);
            assert_eq!(actual, expected, "{script}");
        }
    }

    #[test]
    fn cloned_inert_documents_keep_scripting_disabled_like_chrome_159() {
        // Chrome 159 (codex17_159.py): a deep clone of a DOMParser or
        // createHTMLDocument document stays scripting-disabled, so `noscript`
        // there parses as an element.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const d = document.implementation.createHTMLDocument('');
      const c = d.cloneNode(true);
      c.body.innerHTML = '<noscript><b>x</b></noscript>';
      out.push('impl=' + c.body.innerHTML + '|' + c.body.firstChild.childNodes.length + '|' + c.body.firstChild.firstChild.nodeType);
      const p = new DOMParser().parseFromString('<!doctype html><body></body>', 'text/html');
      const pc = p.cloneNode(true);
      pc.body.innerHTML = '<noscript><b>y</b></noscript>';
      out.push('domparser=' + pc.body.innerHTML + '|' + pc.body.firstChild.childNodes.length + '|' + pc.body.firstChild.firstChild.nodeType);
      c.body.innerHTML = '<noscript></noscript>';
      const n = c.body.firstChild;
      n.innerHTML = '<b>z</b>';
      out.push('nested=' + n.innerHTML + '|' + n.childNodes.length + '|' + n.firstChild.nodeType);
      const s = d.cloneNode(false);
      out.push('shallow=' + (s.body === null ? 'null' : 'hasbody'));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "impl=<noscript><b>x</b></noscript>|1|1\ndomparser=<noscript><b>y</b></noscript>|1|1\nnested=<b>z</b>|1|1\nshallow=null");
    }

    #[test]
    fn fragment_integration_points_use_case_sensitive_local_names_like_chrome_159() {
        // Chrome 159 (codex17_159.py): SVG foreignObject/desc/title and
        // MathML mi/mo/mn/ms/mtext/annotation-xml are integration points by
        // their exact local name; `FOREIGNOBJECT`, `MI` or `ANNOTATION-XML`
        // created with createElementNS are not. The encoding value stays
        // ASCII case-insensitive.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const SVG='http://www.w3.org/2000/svg';
      const MATH='http://www.w3.org/1998/Math/MathML';
      for (const name of ['foreignObject','FOREIGNOBJECT','foreignobject','desc','DESC','Desc','title','TITLE','Title']) {
        const e=document.createElementNS(SVG,name);
        e.innerHTML='<a>x</a>';
        const c=e.firstChild;
        out.push('svg:'+name+'='+(c ? c.namespaceURI+'|'+c.localName : 'none')+'|html='+e.innerHTML);
      }
      for (const name of ['mi','MI','mtext','MTEXT','desc']) {
        const e=document.createElementNS(MATH,name);
        e.innerHTML='<a>x</a>';
        const c=e.firstChild;
        out.push('math:'+name+'='+(c ? c.namespaceURI+'|'+c.localName : 'none'));
      }
      for (const [name, enc] of [['annotation-xml','text/html'],['annotation-xml','TEXT/HTML'],['ANNOTATION-XML','text/html'],['Annotation-Xml','text/html'],['annotation-xml','application/xhtml+xml'],['annotation-xml','APPLICATION/XHTML+XML']]) {
        const e=document.createElementNS(MATH,name); e.setAttribute('encoding', enc);
        e.innerHTML='<a>x</a>'; const c=e.firstChild;
        out.push('ann:'+name+':'+enc+'='+(c ? c.namespaceURI+'|'+c.localName : 'none'));
      }
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "svg:foreignObject=http://www.w3.org/1999/xhtml|a|html=<a>x</a>\nsvg:FOREIGNOBJECT=http://www.w3.org/2000/svg|a|html=<a>x</a>\nsvg:foreignobject=http://www.w3.org/2000/svg|a|html=<a>x</a>\nsvg:desc=http://www.w3.org/1999/xhtml|a|html=<a>x</a>\nsvg:DESC=http://www.w3.org/2000/svg|a|html=<a>x</a>\nsvg:Desc=http://www.w3.org/2000/svg|a|html=<a>x</a>\nsvg:title=http://www.w3.org/1999/xhtml|a|html=<a>x</a>\nsvg:TITLE=http://www.w3.org/2000/svg|a|html=<a>x</a>\nsvg:Title=http://www.w3.org/2000/svg|a|html=<a>x</a>\nmath:mi=http://www.w3.org/1999/xhtml|a\nmath:MI=http://www.w3.org/1998/Math/MathML|a\nmath:mtext=http://www.w3.org/1999/xhtml|a\nmath:MTEXT=http://www.w3.org/1998/Math/MathML|a\nmath:desc=http://www.w3.org/1998/Math/MathML|a\nann:annotation-xml:text/html=http://www.w3.org/1999/xhtml|a\nann:annotation-xml:TEXT/HTML=http://www.w3.org/1999/xhtml|a\nann:ANNOTATION-XML:text/html=http://www.w3.org/1998/Math/MathML|a\nann:Annotation-Xml:text/html=http://www.w3.org/1998/Math/MathML|a\nann:annotation-xml:application/xhtml+xml=http://www.w3.org/1999/xhtml|a\nann:annotation-xml:APPLICATION/XHTML+XML=http://www.w3.org/1999/xhtml|a");
    }
    // CODEX17-TESTS-END

    // CODEX18-TESTS-START
    #[test]
    fn xml_serializer_escaping_follows_chrome_159() {
        // Chrome 159 (codex18_159.py): XML serialization keeps U+00A0,
        // quotes in text and other characters literal, escapes only `& < >`
        // in text and `" & < >` in attributes, and XMLSerializer uses it
        // even for HTML elements (with the xmlns declaration).
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = (xml, mime) => new XMLSerializer().serializeToString(new DOMParser().parseFromString(xml, mime));
      const xmls = [
        ['x1', '<r>&#160;</r>', 'application/xml'],
        ['x2', '<r a="&#160;">x</r>', 'application/xml'],
        ['x3', '<r>&#xA0;&amp;&lt;&gt;&quot;&apos;</r>', 'application/xml'],
        ['x4', '<r a="&quot;&apos;&amp;&lt;&gt;&#160;">x</r>', 'application/xml'],
        ['x5', '<r>\u00a0</r>', 'application/xml'],
        ['x6', '<r a="\u00a0">x</r>', 'application/xml'],
        ['x7', '<r>&#169;&#x1F600;</r>', 'application/xml'],
        ['x8', '<r a="&#169;&#x1F600;">x</r>', 'application/xml'],
        ['x9', '<r>&lt;&gt;&amp;&quot;&apos;</r>', 'text/xml'],
      ];
      for (const [name, doc, mime] of xmls) {
        try { out.push(name + '=' + JSON.stringify(ser(doc, mime))); } catch (e) { out.push(name + '=ERR:' + e.name); }
      }
      const xd = new DOMParser().parseFromString('<r>&#160;</r>', 'application/xml');
      out.push('x1-outer=' + JSON.stringify(xd.documentElement.outerHTML));
      out.push('x1-text=' + JSON.stringify(xd.documentElement.textContent));
      const div = document.createElement('div');
      div.textContent = '\u00a0';
      div.setAttribute('a', '\u00a0&<>"');
      out.push('html-ser=' + JSON.stringify(new XMLSerializer().serializeToString(div)));
      out.push('html-inner=' + JSON.stringify(div.innerHTML));
      out.push('html-outer=' + JSON.stringify(div.outerHTML));
      const xmlWithNbsp = new DOMParser().parseFromString('<r a="&#160;">&#160;</r>', 'application/xml');
      const txt = xmlWithNbsp.createTextNode('\u00a0');
      xmlWithNbsp.documentElement.appendChild(txt);
      out.push('xml-nodes=' + JSON.stringify(new XMLSerializer().serializeToString(xmlWithNbsp)));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "x1=\"<r> </r>\"\nx2=\"<r a=\\\" \\\">x</r>\"\nx3=\"<r> &amp;&lt;&gt;\\\"'</r>\"\nx4=\"<r a=\\\"&quot;'&amp;&lt;&gt; \\\">x</r>\"\nx5=\"<r> </r>\"\nx6=\"<r a=\\\" \\\">x</r>\"\nx7=\"<r>©😀</r>\"\nx8=\"<r a=\\\"©😀\\\">x</r>\"\nx9=\"<r>&lt;&gt;&amp;\\\"'</r>\"\nx1-outer=\"<r> </r>\"\nx1-text=\" \"\nhtml-ser=\"<div xmlns=\\\"http://www.w3.org/1999/xhtml\\\" a=\\\" &amp;&lt;&gt;&quot;\\\"> </div>\"\nhtml-inner=\"&nbsp;\"\nhtml-outer=\"<div a=\\\"&nbsp;&amp;&lt;&gt;&quot;\\\">&nbsp;</div>\"\nxml-nodes=\"<r a=\\\" \\\">  </r>\"");
    }
    // CODEX18-TESTS-END

    // CODEX20-TESTS-START
    #[test]
    fn domparser_noscript_after_head_is_an_element_follows_chrome_159() {
        // Chrome 159 (codex20_159.py): a `DOMParser` document keeps
        // `noscript` after `</head>` as an element of the body.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{const d=new DOMParser().parseFromString('<!doctype html><head></head><noscript>x</noscript><p>p</p>','text/html');return JSON.stringify([d.documentElement.outerHTML, d.querySelector('noscript') ? 'EL' : 'NOEL']);})()
            "#,
        );
        assert_eq!(actual, "[\"<html><head></head><body><noscript>x</noscript><p>p</p></body></html>\",\"EL\"]");
    }

    #[test]
    fn xmlns_namespace_uri_is_escaped_follows_chrome_159() {
        // Chrome 159 (codex20_159.py): the default namespace declaration of
        // XMLSerializer escapes the namespace URI as an XML attribute value.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const uris = ['https://example.test/ns?a=1&b=2', 'urn:a&b', 'urn:a"b', 'urn:a<b', 'urn:a>b', "urn:a'b", 'urn:a&amp;b', 'urn:a b', 'urn:a\tb'];
      for (const uri of uris) {
        try {
          const e = document.createElementNS(uri, 'x');
          const s = new XMLSerializer().serializeToString(e);
          let parsed = 'usernames';
          out.push(JSON.stringify(uri) + ' => ' + JSON.stringify(s) + ' | ' + parsed);
        } catch (err) { out.push(JSON.stringify(uri) + ' => THROWS ' + err.name); }
      }
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "\"https://example.test/ns?a=1&b=2\" => \"<x xmlns=\\\"https://example.test/ns?a=1&amp;b=2\\\"/>\" | usernames\n\"urn:a&b\" => \"<x xmlns=\\\"urn:a&amp;b\\\"/>\" | usernames\n\"urn:a\\\"b\" => \"<x xmlns=\\\"urn:a&quot;b\\\"/>\" | usernames\n\"urn:a<b\" => \"<x xmlns=\\\"urn:a&lt;b\\\"/>\" | usernames\n\"urn:a>b\" => \"<x xmlns=\\\"urn:a&gt;b\\\"/>\" | usernames\n\"urn:a'b\" => \"<x xmlns=\\\"urn:a'b\\\"/>\" | usernames\n\"urn:a&amp;b\" => \"<x xmlns=\\\"urn:a&amp;amp;b\\\"/>\" | usernames\n\"urn:a b\" => \"<x xmlns=\\\"urn:a b\\\"/>\" | usernames\n\"urn:a\\tb\" => \"<x xmlns=\\\"urn:a&#9;b\\\"/>\" | usernames");
    }

    #[test]
    fn xml_serializer_empty_elements_follow_chrome_159() {
        // Chrome 159 (codex20d_159.py): an empty element outside the HTML
        // namespace serializes as `<x/>`; HTML void elements use ` />` and
        // other HTML elements keep an explicit end tag; a child node (even
        // an empty text node) disables self-closing.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = x => { try { return new XMLSerializer().serializeToString(x); } catch (e) { return 'ERR:' + e.name; } };
      const H = 'http://www.w3.org/1999/xhtml';
      const S = 'http://www.w3.org/2000/svg';
      for (const tag of ['div', 'br', 'img', 'script', 'span']) {
        const e = document.createElementNS(H, tag);
        out.push('html ' + tag + ' = ' + ser(e));
      }
      const brText = document.createElementNS(H, 'br');
      brText.appendChild(document.createTextNode('x'));
      out.push('html br text = ' + ser(brText));
      const divEmpty = document.createElementNS(H, 'div');
      divEmpty.appendChild(document.createTextNode(''));
      out.push('html div emptytext = ' + ser(divEmpty));
      const svg = document.createElementNS(S, 'svg');
      out.push('svg = ' + ser(svg));
      const svgTree = document.createElementNS(S, 'g');
      svgTree.appendChild(document.createElementNS(S, 'path'));
      out.push('svg tree = ' + ser(svgTree));
      const nullNs = document.createElementNS(null, 'x');
      out.push('null = ' + ser(nullNs));
      const urn = document.createElementNS('urn:a', 'x');
      out.push('urn = ' + ser(urn));
      const urnEmpty = document.createElementNS('urn:a', 'x');
      urnEmpty.appendChild(document.createTextNode(''));
      out.push('urn emptytext = ' + ser(urnEmpty));
      const xml = new DOMParser().parseFromString('<r><a/><b></b><c> </c><d><!--x--></d><e x="1"/></r>', 'application/xml');
      out.push('xml parsed = ' + ser(xml));
      const xmlHtml = new DOMParser().parseFromString('<r xmlns="http://www.w3.org/1999/xhtml"><br/></r>', 'application/xml');
      out.push('xml html = ' + ser(xmlHtml));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "html div = <div xmlns=\"http://www.w3.org/1999/xhtml\"></div>\nhtml br = <br xmlns=\"http://www.w3.org/1999/xhtml\" />\nhtml img = <img xmlns=\"http://www.w3.org/1999/xhtml\" />\nhtml script = <script xmlns=\"http://www.w3.org/1999/xhtml\"></script>\nhtml span = <span xmlns=\"http://www.w3.org/1999/xhtml\"></span>\nhtml br text = <br xmlns=\"http://www.w3.org/1999/xhtml\">x</br>\nhtml div emptytext = <div xmlns=\"http://www.w3.org/1999/xhtml\"></div>\nsvg = <svg xmlns=\"http://www.w3.org/2000/svg\"/>\nsvg tree = <g xmlns=\"http://www.w3.org/2000/svg\"><path/></g>\nnull = <x/>\nurn = <x xmlns=\"urn:a\"/>\nurn emptytext = <x xmlns=\"urn:a\"></x>\nxml parsed = <r><a/><b/><c> </c><d><!--x--></d><e x=\"1\"/></r>\nxml html = <r xmlns=\"http://www.w3.org/1999/xhtml\"><br /></r>");
    }

    #[test]
    fn xml_attribute_whitespace_is_escaped_follows_chrome_159() {
        // Chrome 159 (codex20e_159.py): tab, line feed and carriage return in
        // XML attribute values (including the xmlns declaration) are written
        // as character references.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = x => { try { return new XMLSerializer().serializeToString(x); } catch (e) { return 'ERR:' + e.name; } };
      const e = document.createElementNS('urn:a', 'x');
      e.setAttribute('a', 'p\tq\nr\rs');
      out.push('attr ws = ' + JSON.stringify(ser(e)));
      for (const uri of ['urn:a\nb', 'urn:a\rb']) {
        try {
          const n = document.createElementNS(uri, 'x');
          out.push(JSON.stringify(uri) + ' = ' + JSON.stringify(ser(n)));
        } catch (err) { out.push(JSON.stringify(uri) + ' => THROWS ' + err.name); }
      }
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "attr ws = \"<x xmlns=\\\"urn:a\\\" a=\\\"p&#9;q&#10;r&#13;s\\\"/>\"\n\"urn:a\\nb\" = \"<x xmlns=\\\"urn:a&#10;b\\\"/>\"\n\"urn:a\\rb\" = \"<x xmlns=\\\"urn:a&#13;b\\\"/>\"");
    }
    // CODEX20-TESTS-END

    // CODEX21-TESTS-START
    #[test]
    fn xml_serializer_namespace_declarations_follow_chrome_159() {
        // Chrome 159 (codex21_159.py): XMLSerializer emits default namespace
        // declarations on descendants when the namespace changes (including
        // xmlns="" for the null namespace) and reuses or declares prefixes.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = x => { try { return new XMLSerializer().serializeToString(x); } catch (e) { return 'ERR:' + (e && e.name); } };
      const H = 'http://www.w3.org/1999/xhtml';
      const S = 'http://www.w3.org/2000/svg';
      const M = 'http://www.w3.org/1998/Math/MathML';
      const mk = (uri, tag) => document.createElementNS(uri, tag);
      const tree = (root, ...kids) => { for (const k of kids) root.appendChild(k); return root; };
      const cases = [
        ['urn-null', tree(mk('urn:root', 'root'), mk(null, 'child'))],
        ['urn-same', tree(mk('urn:root', 'root'), mk('urn:root', 'child'))],
        ['urn-other', tree(mk('urn:root', 'root'), mk('urn:other', 'child'))],
        ['null-root-urn-child', tree(mk(null, 'root'), mk('urn:a', 'child'))],
        ['null-root-null-child', tree(mk(null, 'root'), mk(null, 'child'))],
        ['html-html', tree(mk(H, 'div'), mk(H, 'span'))],
        ['html-svg', tree(mk(H, 'div'), tree(mk(S, 'svg'), mk(S, 'path')))],
        ['html-math', tree(mk(H, 'div'), tree(mk(M, 'math'), mk(M, 'mi')))],
        ['svg-html', tree(mk(S, 'svg'), mk(H, 'div'))],
        ['svg-null', tree(mk(S, 'svg'), mk(null, 'x'))],
        ['urn-html', tree(mk('urn:a', 'root'), mk(H, 'div'))],
        ['urn-a-mid-null-leaf-urn', tree(mk('urn:a', 'root'), tree(mk('urn:a', 'mid'), mk(null, 'leaf')))],
        ['urn-a-null-mid-a-leaf', tree(mk('urn:a', 'root'), tree(mk(null, 'mid'), mk('urn:a', 'leaf')))],
        ['prefixed-root', mk('urn:a', 'p:x')],
        ['prefixed-child-same', tree(mk('urn:a', 'p:x'), mk('urn:a', 'p:y'))],
        ['prefixed-child-other', tree(mk('urn:a', 'p:x'), mk('urn:b', 'q:y'))],
        ['prefixed-child-null', tree(mk('urn:a', 'p:x'), mk(null, 'z'))],
        ['prefixed-child-unprefixed-same', tree(mk('urn:a', 'p:x'), mk('urn:a', 'y'))],
        ['unprefixed-child-prefixed-same', tree(mk('urn:a', 'x'), mk('urn:a', 'p:y'))],
        ['prefix-same-uri-mixed', tree(mk('urn:a', 'p:x'), mk('urn:a', 'q:y'))],
        ['html-svg-null', tree(mk(H, 'div'), tree(mk(S, 'svg'), mk(null, 'x')))],
        ['xml-doc', new DOMParser().parseFromString('<r xmlns="urn:a"><c xmlns=""/><d xmlns="urn:b"><e/></d><f/></r>', 'application/xml')],
        ['xml-doc-prefix', new DOMParser().parseFromString('<p:r xmlns:p="urn:a"><p:c/><x xmlns="urn:z"/></p:r>', 'application/xml')],
      ];
      for (const [name, node] of cases) {
        out.push(name + ' = ' + ser(node));
      }
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "urn-null = <root xmlns=\"urn:root\"><child xmlns=\"\"/></root>\nurn-same = <root xmlns=\"urn:root\"><child/></root>\nurn-other = <root xmlns=\"urn:root\"><child xmlns=\"urn:other\"/></root>\nnull-root-urn-child = <root><child xmlns=\"urn:a\"/></root>\nnull-root-null-child = <root><child/></root>\nhtml-html = <div xmlns=\"http://www.w3.org/1999/xhtml\"><span></span></div>\nhtml-svg = <div xmlns=\"http://www.w3.org/1999/xhtml\"><svg xmlns=\"http://www.w3.org/2000/svg\"><path/></svg></div>\nhtml-math = <div xmlns=\"http://www.w3.org/1999/xhtml\"><math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi/></math></div>\nsvg-html = <svg xmlns=\"http://www.w3.org/2000/svg\"><div xmlns=\"http://www.w3.org/1999/xhtml\"></div></svg>\nsvg-null = <svg xmlns=\"http://www.w3.org/2000/svg\"><x xmlns=\"\"/></svg>\nurn-html = <root xmlns=\"urn:a\"><div xmlns=\"http://www.w3.org/1999/xhtml\"></div></root>\nurn-a-mid-null-leaf-urn = <root xmlns=\"urn:a\"><mid><leaf xmlns=\"\"/></mid></root>\nurn-a-null-mid-a-leaf = <root xmlns=\"urn:a\"><mid xmlns=\"\"><leaf xmlns=\"urn:a\"/></mid></root>\nprefixed-root = <p:x xmlns:p=\"urn:a\"/>\nprefixed-child-same = <p:x xmlns:p=\"urn:a\"><p:y/></p:x>\nprefixed-child-other = <p:x xmlns:p=\"urn:a\"><q:y xmlns:q=\"urn:b\"/></p:x>\nprefixed-child-null = <p:x xmlns:p=\"urn:a\"><z/></p:x>\nprefixed-child-unprefixed-same = <p:x xmlns:p=\"urn:a\"><p:y/></p:x>\nunprefixed-child-prefixed-same = <x xmlns=\"urn:a\"><y/></x>\nprefix-same-uri-mixed = <p:x xmlns:p=\"urn:a\"><p:y/></p:x>\nhtml-svg-null = <div xmlns=\"http://www.w3.org/1999/xhtml\"><svg xmlns=\"http://www.w3.org/2000/svg\"><x xmlns=\"\"/></svg></div>\nxml-doc = <r xmlns=\"urn:a\"><c xmlns=\"\"/><d xmlns=\"urn:b\"><e/></d><f/></r>\nxml-doc-prefix = <p:r xmlns:p=\"urn:a\"><p:c/><x xmlns=\"urn:z\"/></p:r>");
    }

    #[test]
    fn xml_serializer_namespace_prefixes_follow_chrome_159() {
        // Chrome 159 (codex21b_159.py): prefix rebinding, generated nsN
        // prefixes next to literal xmlns:* attributes, and explicit XMLNS
        // declarations that suppress a duplicate declaration.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = x => { try { return new XMLSerializer().serializeToString(x); } catch (e) { return 'ERR:' + (e && e.name); } };
      const H = 'http://www.w3.org/1999/xhtml';
      const mk = (uri, tag) => document.createElementNS(uri, tag);
      const add = (p, ...kids) => { for (const k of kids) p.appendChild(k); return p; };
      const cases = [
        ['prefix-rebind', add(mk('urn:a', 'p:x'), add(mk('urn:b', 'p:y'), mk('urn:a', 'p:z')))],
        ['prefix-rebind-unprefixed-leaf', add(mk('urn:a', 'p:x'), add(mk('urn:b', 'p:y'), mk('urn:a', 'z')))],
        ['prefix-root-custom-child', add(mk('urn:a', 'p:x'), mk('urn:a', 'y'))],
        ['custom-root-prefixed-child', add(mk('urn:a', 'root'), mk('urn:a', 'p:y'))],
        ['null-root-prefixed-child', add(mk(null, 'root'), mk('urn:a', 'p:x'))],
        ['null-root-prefixed-child-null', add(mk(null, 'root'), mk('urn:a', 'p:x'))],
        ['prefix-attrs', (() => { const e = mk('urn:a', 'p:x'); e.setAttribute('b', '2'); e.setAttribute('a', '1'); return e; })()],
        ['prefix-child-attrs', add(mk('urn:a', 'p:x'), (() => { const c = mk('urn:b', 'q:y'); c.setAttribute('a', '1'); return c; })())],
        ['default-child-attrs', add(mk('urn:a', 'root'), (() => { const c = mk('urn:b', 'child'); c.setAttribute('a', '1'); return c; })())],
        ['null-child-attrs', add(mk('urn:a', 'root'), (() => { const c = mk(null, 'child'); c.setAttribute('a', '1'); return c; })())],
        ['explicit-prefix-attr', (() => { const e = mk('urn:a', 'p:x'); e.setAttribute('xmlns:p', 'urn:a'); return e; })()],
        ['explicit-default-attr-child', add(mk('urn:a', 'root'), (() => { const c = mk('urn:a', 'mid'); c.setAttribute('xmlns', 'urn:a'); return add(c, mk('urn:a', 'leaf')); })())],
        ['explicit-xmlns-prefix-child', add(mk('urn:a', 'p:x'), (() => { const c = mk('urn:b', 'q:y'); c.setAttribute('xmlns:q', 'urn:b'); return add(c, mk('urn:b', 'q:z')); })())],
        ['html-root-null-child', add(document.createElement('div'), mk(null, 'x'))],
        ['html-root-prefix-child', add(document.createElement('div'), mk('urn:a', 'p:x'))],
        ['same-uri-two-prefixes', add(mk('urn:a', 'p:x'), mk('urn:a', 'q:y'))],
        ['same-uri-two-prefixes-rebind', add(mk('urn:a', 'p:x'), add(mk('urn:b', 'q:y'), mk('urn:a', 'q:z')))],
        ['empty-uri-element', mk('', 'x')],
        ['empty-uri-child', add(mk('urn:a', 'root'), mk('', 'x'))],
      ];
      for (const [name, node] of cases) out.push(name + ' = ' + ser(node));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "prefix-rebind = <p:x xmlns:p=\"urn:a\"><p:y xmlns:p=\"urn:b\"><p:z xmlns:p=\"urn:a\"/></p:y></p:x>\nprefix-rebind-unprefixed-leaf = <p:x xmlns:p=\"urn:a\"><p:y xmlns:p=\"urn:b\"><z xmlns=\"urn:a\"/></p:y></p:x>\nprefix-root-custom-child = <p:x xmlns:p=\"urn:a\"><p:y/></p:x>\ncustom-root-prefixed-child = <root xmlns=\"urn:a\"><y/></root>\nnull-root-prefixed-child = <root><p:x xmlns:p=\"urn:a\"/></root>\nnull-root-prefixed-child-null = <root><p:x xmlns:p=\"urn:a\"/></root>\nprefix-attrs = <p:x xmlns:p=\"urn:a\" b=\"2\" a=\"1\"/>\nprefix-child-attrs = <p:x xmlns:p=\"urn:a\"><q:y xmlns:q=\"urn:b\" a=\"1\"/></p:x>\ndefault-child-attrs = <root xmlns=\"urn:a\"><child xmlns=\"urn:b\" a=\"1\"/></root>\nnull-child-attrs = <root xmlns=\"urn:a\"><child xmlns=\"\" a=\"1\"/></root>\nexplicit-prefix-attr = <ns1:x xmlns:ns1=\"urn:a\" xmlns:p=\"urn:a\"/>\nexplicit-default-attr-child = <root xmlns=\"urn:a\"><mid xmlns=\"urn:a\"><leaf/></mid></root>\nexplicit-xmlns-prefix-child = <p:x xmlns:p=\"urn:a\"><ns1:y xmlns:ns1=\"urn:b\" xmlns:q=\"urn:b\"><ns1:z/></ns1:y></p:x>\nhtml-root-null-child = <div xmlns=\"http://www.w3.org/1999/xhtml\"><x xmlns=\"\"/></div>\nhtml-root-prefix-child = <div xmlns=\"http://www.w3.org/1999/xhtml\"><p:x xmlns:p=\"urn:a\"/></div>\nsame-uri-two-prefixes = <p:x xmlns:p=\"urn:a\"><p:y/></p:x>\nsame-uri-two-prefixes-rebind = <p:x xmlns:p=\"urn:a\"><q:y xmlns:q=\"urn:b\"><p:z/></q:y></p:x>\nempty-uri-element = <x/>\nempty-uri-child = <root xmlns=\"urn:a\"><x xmlns=\"\"/></root>");
    }
    // CODEX21-TESTS-END

    // CODEX23-TESTS-START
    #[test]
    fn xml_serializer_explicit_xmlns_attributes_follow_chrome_159() {
        // Chrome 159 (codex23_159.py): a null-namespace xmlns attribute with
        // the element's own namespace is not duplicated, while one with a
        // different value is kept beside the generated declaration.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = x => { try { return new XMLSerializer().serializeToString(x); } catch (e) { return 'ERR:' + (e && e.name); } };
      const d = document.createElement('div');
      d.setAttribute('xmlns', 'urn:x');
      out.push('div-literal-urn = ' + ser(d));
      const d2 = document.createElement('div');
      d2.setAttribute('xmlns', 'http://www.w3.org/1999/xhtml');
      out.push('div-literal-html = ' + ser(d2));
      const d3 = document.createElement('div');
      d3.setAttribute('xmlns', 'urn:x');
      d3.appendChild(document.createElement('span'));
      out.push('div-literal-child = ' + ser(d3));
      const u = document.createElementNS('urn:a', 'x');
      u.setAttribute('xmlns', 'urn:a');
      out.push('urn-literal-same = ' + ser(u));
      const u2 = document.createElementNS('urn:a', 'x');
      u2.setAttribute('xmlns', 'urn:b');
      out.push('urn-literal-other = ' + ser(u2));
      const u3 = document.createElementNS('urn:a', 'x');
      u3.setAttribute('xmlns', 'urn:a');
      u3.appendChild(document.createElementNS(null, 'child'));
      out.push('urn-literal-child = ' + ser(u3));
      const xml = new DOMParser().parseFromString('<html xmlns="http://www.w3.org/1999/xhtml"><head/><body/></html>', 'application/xml');
      out.push('xml-html = ' + ser(xml.documentElement));
      const xml2 = new DOMParser().parseFromString('<r xmlns="urn:a"><c xmlns=""/></r>', 'application/xml');
      out.push('xml-urn = ' + ser(xml2.documentElement));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "div-literal-urn = <div xmlns=\"http://www.w3.org/1999/xhtml\" xmlns=\"urn:x\"></div>\ndiv-literal-html = <div xmlns=\"http://www.w3.org/1999/xhtml\"></div>\ndiv-literal-child = <div xmlns=\"http://www.w3.org/1999/xhtml\" xmlns=\"urn:x\"><span></span></div>\nurn-literal-same = <x xmlns=\"urn:a\"/>\nurn-literal-other = <x xmlns=\"urn:a\" xmlns=\"urn:b\"/>\nurn-literal-child = <x xmlns=\"urn:a\"><child xmlns=\"\"/></x>\nxml-html = <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body></body></html>\nxml-urn = <r xmlns=\"urn:a\"><c xmlns=\"\"/></r>");
    }

    #[test]
    fn xml_serializer_html_documents_with_xmlns_follow_chrome_159() {
        // Chrome 159 (codex23b_159.py): HTML documents with an explicit
        // xmlns attribute serialize as well-formed XML when the value is the
        // element's namespace.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const ser = x => { try { return new XMLSerializer().serializeToString(x); } catch (e) { return 'ERR:' + (e && e.name); } };
      const cases = [
        '<html xmlns="http://www.w3.org/1999/xhtml"><head></head><body></body></html>',
        '<html xmlns="urn:x"><head></head><body></body></html>',
        '<div xmlns="urn:x"></div>',
        '<div xmlns=""></div>',
        '<div xmlns="http://www.w3.org/1999/xhtml" a="1"></div>',
        '<svg xmlns="http://www.w3.org/2000/svg"><path></path></svg>',
        '<math xmlns="http://www.w3.org/1998/Math/MathML"><mi></mi></math>',
      ];
      for (const html of cases) {
        const d = new DOMParser().parseFromString(html, 'text/html');
        const first = d.body && d.body.firstElementChild;
        let line = ser(d) + ' | ' + ser(d.documentElement);
        if (first) line += ' | ' + ser(first);
        out.push(html + ' => ' + line);
      }
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "<html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body></body></html> => <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body></body></html>\n<html xmlns=\"urn:x\"><head></head><body></body></html> => <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns=\"urn:x\"><head></head><body></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns=\"urn:x\"><head></head><body></body></html>\n<div xmlns=\"urn:x\"></div> => <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><div xmlns=\"urn:x\"></div></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><div xmlns=\"urn:x\"></div></body></html> | <div xmlns=\"http://www.w3.org/1999/xhtml\" xmlns=\"urn:x\"></div>\n<div xmlns=\"\"></div> => <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><div xmlns=\"\"></div></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><div xmlns=\"\"></div></body></html> | <div xmlns=\"http://www.w3.org/1999/xhtml\" xmlns=\"\"></div>\n<div xmlns=\"http://www.w3.org/1999/xhtml\" a=\"1\"></div> => <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><div xmlns=\"http://www.w3.org/1999/xhtml\" a=\"1\"></div></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><div xmlns=\"http://www.w3.org/1999/xhtml\" a=\"1\"></div></body></html> | <div xmlns=\"http://www.w3.org/1999/xhtml\" a=\"1\"></div>\n<svg xmlns=\"http://www.w3.org/2000/svg\"><path></path></svg> => <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><svg xmlns=\"http://www.w3.org/2000/svg\"><path/></svg></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><svg xmlns=\"http://www.w3.org/2000/svg\"><path/></svg></body></html> | <svg xmlns=\"http://www.w3.org/2000/svg\"><path/></svg>\n<math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi></mi></math> => <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi/></math></body></html> | <html xmlns=\"http://www.w3.org/1999/xhtml\"><head></head><body><math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi/></math></body></html> | <math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi/></math>");
    }
    // CODEX23-TESTS-END

    // CODEX25-TESTS-START
    #[test]
    fn cloned_documents_disable_scripting_follow_chrome_159() {
        // Chrome 159 (codex25_159.py): cloning any document (including the
        // active page document) yields a detached document with scripting off,
        // so markup setters keep noscript fallback markup as elements.
        let mut rt = runtime("<!doctype html><body></body>");
        let actual = eval_str(
            &mut rt,
            r#"
(()=>{
      const out = [];
      const probe = (name, c) => {
        c.body.innerHTML = '<noscript><b>x</b></noscript>';
        out.push(name + '=' + JSON.stringify([c.querySelector('b') ? 'B' : 'NOB', c.body.innerHTML, c.body.textContent]));
      };
      probe('clone-true', document.cloneNode(true));
      const cf = document.cloneNode(false);
      const cb = cf.createElement('body');
      cf.appendChild(cb);
      cb.innerHTML = '<noscript><b>x</b></noscript>';
      out.push('clone-false=' + JSON.stringify([cb.querySelector('b') ? 'B' : 'NOB', cb.innerHTML, cb.textContent]));
      const htmlDoc = document.implementation.createHTMLDocument('t');
      probe('createHTML-clone', htmlDoc.cloneNode(true));
      const parsed = new DOMParser().parseFromString('<!doctype html><body></body>', 'text/html');
      probe('domparser-clone', parsed.cloneNode(true));
      const parsedXml = new DOMParser().parseFromString('<r/>', 'application/xml');
      const cx = parsedXml.cloneNode(true);
      out.push('xml-clone-nodeType=' + cx.nodeType + ' root=' + (cx.documentElement ? cx.documentElement.nodeName : 'null'));
      return out.join('\n');
    })()
            "#,
        );
        assert_eq!(actual, "clone-true=[\"B\",\"<noscript><b>x</b></noscript>\",\"x\"]\nclone-false=[\"B\",\"<noscript><b>x</b></noscript>\",\"x\"]\ncreateHTML-clone=[\"B\",\"<noscript><b>x</b></noscript>\",\"x\"]\ndomparser-clone=[\"B\",\"<noscript><b>x</b></noscript>\",\"x\"]\nxml-clone-nodeType=9 root=r");
    }
    // CODEX25-TESTS-END

    #[test]
    fn content_editable_and_is_content_editable_match_chrome_semantics() {
        let mut rt = runtime(
            "<!doctype html><html><head></head><body><div id='host'></div></body></html>",
        );
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const out = [];
                const descriptors = (proto, key) => {
                    const d = Object.getOwnPropertyDescriptor(proto, key);
                    return [typeof d.get, typeof d.set, d.enumerable, d.configurable].join(':');
                };
                out.push(descriptors(HTMLElement.prototype, 'contentEditable'));
                out.push(descriptors(HTMLElement.prototype, 'isContentEditable'));
                const cases = [undefined, '', 'true', 'TRUE', 'false', 'plaintext-only', 'inherit', 'bogus', ' true '];
                for (const value of cases) {
                    const div = document.createElement('div');
                    if (value !== undefined) div.setAttribute('contenteditable', value);
                    out.push([String(value), div.contentEditable, div.isContentEditable].join('|'));
                }
                const setter = document.createElement('div');
                setter.contentEditable = 'TRUE';
                out.push([setter.getAttribute('contenteditable'), setter.contentEditable, setter.isContentEditable].join('|'));
                setter.contentEditable = 'Plaintext-Only';
                out.push([setter.getAttribute('contenteditable'), setter.contentEditable].join('|'));
                setter.contentEditable = 'inherit';
                out.push([setter.hasAttribute('contenteditable'), setter.contentEditable, setter.isContentEditable].join('|'));
                setter.contentEditable = 'false';
                const before = setter.getAttribute('contenteditable');
                let err = '';
                try { setter.contentEditable = 'bogus'; } catch (e) { err = e.name; }
                out.push([err, setter.getAttribute('contenteditable') === before, setter.contentEditable].join('|'));
                let errEmpty = '';
                try { setter.contentEditable = ''; } catch (e) { errEmpty = e.name; }
                out.push([errEmpty, setter.getAttribute('contenteditable') === 'false'].join('|'));

                // Ancestor inheritance, explicit false, and re-enabled descendants.
                const root = document.createElement('div');
                root.contentEditable = 'true';
                const mid = document.createElement('div');
                mid.contentEditable = 'inherit';
                const off = document.createElement('div');
                off.contentEditable = 'false';
                const inner = document.createElement('span');
                inner.contentEditable = 'true';
                const leaf = document.createElement('span');
                mid.appendChild(off); off.appendChild(inner); inner.appendChild(leaf);
                root.appendChild(mid);
                document.getElementById('host').appendChild(root);
                out.push([root, mid, off, inner, leaf].map(e => e.isContentEditable).join(','));
                // contenteditable="" enables editing; invalid values inherit.
                const empty = document.createElement('div');
                empty.setAttribute('contenteditable', '');
                const badRoot = document.createElement('div');
                badRoot.setAttribute('contenteditable', 'bogus');
                const badChild = document.createElement('span');
                badRoot.appendChild(badChild);
                root.appendChild(empty);
                document.getElementById('host').appendChild(badRoot);
                out.push([empty.isContentEditable, badRoot.isContentEditable, badChild.isContentEditable].join(','));

                // Detached chains still inherit explicit contenteditable, but
                // inherit without an editable ancestor is false.
                const detached = document.createElement('div');
                detached.contentEditable = 'true';
                const detachedChild = document.createElement('span');
                detached.appendChild(detachedChild);
                const plainDetached = document.createElement('div');
                out.push([detached.isContentEditable, detachedChild.isContentEditable, plainDetached.isContentEditable].join(','));

                // Attribute reflection round-trips through serialization.
                const reflected = document.createElement('div');
                reflected.contentEditable = 'true';
                const html = reflected.outerHTML;
                reflected.contentEditable = 'false';
                out.push([html, reflected.outerHTML].join('|'));
                out.join('\n');
                "#,
            ),
            [
                "function:function:true:true",
                "function:undefined:true:true",
                "undefined|inherit|false",
                "|true|true",
                "true|true|true",
                "TRUE|true|true",
                "false|false|false",
                "plaintext-only|plaintext-only|true",
                "inherit|inherit|false",
                "bogus|inherit|false",
                " true |inherit|false",
                "true|true|true",
                "plaintext-only|plaintext-only",
                "false|inherit|false",
                "SyntaxError|true|false",
                "SyntaxError|true",
                "true,true,false,true,true",
                "true,false,false",
                "true,true,false",
                "<div contenteditable=\"true\"></div>|<div contenteditable=\"false\"></div>",
            ]
            .join("\n")
        );
    }

    #[test]
    fn document_design_mode_controls_is_content_editable_and_resets() {
        let mut rt = runtime(
            "<!doctype html><html><head></head><body><div id='d'></div></body></html>",
        );
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const out = [];
                const d = document.getElementById('d');
                out.push(document.designMode);
                out.push(d.isContentEditable);
                const detached = document.createElement('div');
                const explicitDetached = document.createElement('div');
                explicitDetached.contentEditable = 'true';
                document.designMode = 'ON';
                out.push(document.designMode, document.documentElement.isContentEditable,
                         d.isContentEditable, document.body.isContentEditable,
                         detached.isContentEditable, explicitDetached.isContentEditable);
                d.contentEditable = 'false';
                out.push(d.isContentEditable);
                document.designMode = 'off';
                out.push(document.designMode, d.isContentEditable, document.documentElement.isContentEditable);
                document.designMode = 'bogus';
                out.push(document.designMode);
                document.designMode = true;
                out.push(document.designMode);

                // Separate documents keep independent state.
                const other = document.implementation.createHTMLDocument('x');
                const otherDiv = other.createElement('div');
                out.push(other.designMode, other.body.isContentEditable, otherDiv.isContentEditable);
                other.designMode = 'on';
                out.push(other.designMode, other.body.isContentEditable, otherDiv.isContentEditable, document.designMode);
                other.designMode = 'off';
                out.push(other.body.isContentEditable);
                out.join('|');
                "#,
            ),
            "off|false|on|true|true|true|false|true|true|off|false|false|off|off|off|false|false|on|true|false|off|false"
        );
    }

    #[test]
    fn content_editable_inherits_through_slot_and_shadow_host() {
        let mut rt = runtime(
            "<!doctype html><html><head></head><body><div id='host'><span id='light'>ab</span></div></body></html>",
        );
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const out = [];
                const host = document.getElementById('host');
                const light = document.getElementById('light');
                const root = host.attachShadow({mode: 'open'});
                root.innerHTML = '<section id="wrap" contenteditable="true"><slot></slot></section>';
                const wrap = root.querySelector('#wrap');
                // The slotted light node inherits editable state through the
                // shadow wrapper (flat tree), while the host itself stays
                // non-editable.
                out.push([light.isContentEditable, wrap.isContentEditable, host.isContentEditable].join(','));
                // An explicit contenteditable="false" island inside the
                // slotted editor stops inheritance.
                const off = document.createElement('span');
                off.setAttribute('contenteditable', 'false');
                const offText = document.createTextNode('x');
                off.appendChild(offText);
                light.appendChild(off);
                out.push([off.isContentEditable, light.isContentEditable].join(','));
                // An unassigned light-DOM child of the shadow host is not
                // rendered, so it does not inherit through the slot.
                const stray = document.createElement('span');
                stray.setAttribute('slot', 'missing');
                stray.textContent = 'cd';
                host.appendChild(stray);
                out.push([stray.isContentEditable, stray.assignedSlot === null].join(','));
                out.join('|');
                "#,
            ),
            "true,true,false|false,true|false,true"
        );
    }

    #[test]
    fn svg_create_svg_rect_returns_mutable_svg_rect() {
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const out = [];
                const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                const g = document.createElementNS('http://www.w3.org/2000/svg', 'g');
                const htmlDiv = document.createElement('div');
                out.push([svg instanceof SVGSVGElement, svg instanceof SVGElement, g instanceof SVGElement,
                          g instanceof SVGSVGElement, 'createSVGRect' in svg, typeof svg.createSVGRect,
                          'createSVGRect' in g, 'createSVGRect' in htmlDiv].join(','));
                const r = svg.createSVGRect();
                out.push([r instanceof SVGRect, Object.prototype.toString.call(r),
                          Object.getPrototypeOf(r) === SVGRect.prototype, r.constructor === SVGRect,
                          [r.x, r.y, r.width, r.height].join(','), Object.keys(r).length, JSON.stringify(r)].join('|'));
                r.x = 10; r.y = 20; r.width = 30; r.height = 40;
                out.push([r.x, r.y, r.width, r.height].join(','));
                const fresh = svg.createSVGRect();
                out.push([fresh.x, fresh.y, fresh.width, fresh.height].join(','));
                r.x = 0.1;
                out.push(String(r.x));
                r.y = ' 3 ';
                r.width = { valueOf() { return 7; } };
                out.push([r.y, r.width].join(','));
                const errors = [];
                for (const key of ['x', 'y', 'width', 'height']) {
                    for (const bad of [NaN, Infinity, 'abc', undefined, Symbol('s')]) {
                        try { r[key] = bad; errors.push('ok'); } catch (e) { errors.push(e.name); }
                    }
                }
                out.push(errors.join(','));
                let protoErr = '';
                try { new SVGRect(); } catch (e) { protoErr = e.name; }
                let callErr = '';
                try { svg.createSVGRect.call(g); } catch (e) { callErr = e.name; }
                let getterErr = '';
                try { Object.getOwnPropertyDescriptor(SVGRect.prototype, 'x').get.call({}); } catch (e) { getterErr = e.name; }
                out.push([protoErr, callErr, getterErr].join(','));
                const desc = Object.getOwnPropertyDescriptor(SVGRect.prototype, 'x');
                out.push([typeof desc.get, typeof desc.set, desc.enumerable, desc.configurable].join(':'));
                out.push(desc.get ? ['x', 'y', 'width', 'height'].map(k => Object.getOwnPropertyDescriptor(SVGRect.prototype, k).enumerable).join(',') : '');
                out.join('\n');
                "#,
            ),
            [
                "true,true,true,false,true,function,false,false",
                "true|[object SVGRect]|true|true|0,0,0,0|0|{}",
                "10,20,30,40",
                "0,0,0,0",
                "0.10000000149011612",
                "3,7",
                "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
                "TypeError,TypeError,TypeError",
                "function:function:true:true",
                "true,true,true,true",
            ]
            .join("\n")
        );
    }

    #[test]
    fn contextual_fragment_scripts_initialize_force_async_and_queue_async_by_default() {
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const range = document.createRange();
                range.selectNodeContents(document.body);
                const frag = range.createContextualFragment(
                    '<script id="f1" src="/frag-default.js"></script>' +
                    '<script id="f2" async src="/frag-attr.js"></script>' +
                    '<script id="f3" src="/frag-ordered.js"></script>'
                );
                const f1 = frag.querySelector('#f1');
                const f2 = frag.querySelector('#f2');
                const f3 = frag.querySelector('#f3');
                const before = [
                    f1.async, f1.hasAttribute('async'),
                    f2.async, f2.hasAttribute('async'),
                    f3.async,
                ];
                // Removing absent async attribute on f1 preserves force_async = true.
                f1.removeAttribute('async');
                // f2 had async attribute in markup, so removing it yields async = false.
                f2.removeAttribute('async');
                // Explicitly setting async = false on f3 clears force_async -> ordered.
                f3.async = false;
                const after = [f1.async, f2.async, f3.async];
                document.body.appendChild(frag);
                before.concat(after).join(',');
                "#,
            ),
            "true,false,true,true,true,true,false,false"
        );

        let queued: Vec<(String, bool)> = rt
            .pending_scripts
            .iter()
            .map(|p| (p.request.url.path.clone(), p.ordered))
            .collect();
        assert_eq!(
            queued,
            vec![
                ("/frag-default.js".to_owned(), false),
                ("/frag-attr.js".to_owned(), true),
                ("/frag-ordered.js".to_owned(), true),
            ]
        );
    }

    #[test]
    fn timer_error_console_entry_includes_error_stack() {
        let mut rt = runtime("<!doctype html><html><head></head><body></body></html>");
        rt.eval_script(
            "setTimeout(() => { const missing = undefined; missing.trim(); }, 0);",
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.tick_timers_and_raf();
        let entry = rt
            .console
            .iter()
            .rev()
            .find(|e| e.text.starts_with("Timer Error:"))
            .expect("timer crash must be logged");
        assert!(entry.text.contains("TypeError"), "missing type: {}", entry.text);
        assert!(entry.text.contains("reading 'trim'"), "missing message: {}", entry.text);
        assert!(entry.text.contains("\n    at "), "missing stack frames: {}", entry.text);
    }
}
