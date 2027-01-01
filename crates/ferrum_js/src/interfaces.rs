//! Web IDL inheritance for the interfaces exposed by this DOM.
use crate::{JsRuntime, JsVal, ObjId, value::ObjectKind, web_apis::wrap_dom_node};
use ferrum_html::{Namespace, NodeId, NodeKind};

const HTML: &[(&str, &str)] = &[
    ("a", "HTMLAnchorElement"),
    ("area", "HTMLAreaElement"),
    ("audio", "HTMLAudioElement"),
    ("base", "HTMLBaseElement"),
    ("blockquote", "HTMLQuoteElement"),
    ("body", "HTMLBodyElement"),
    ("br", "HTMLBRElement"),
    ("button", "HTMLButtonElement"),
    ("canvas", "HTMLCanvasElement"),
    ("caption", "HTMLTableCaptionElement"),
    ("col", "HTMLTableColElement"),
    ("colgroup", "HTMLTableColElement"),
    ("data", "HTMLDataElement"),
    ("datalist", "HTMLDataListElement"),
    ("del", "HTMLModElement"),
    ("details", "HTMLDetailsElement"),
    ("div", "HTMLDivElement"),
    ("dialog", "HTMLDialogElement"),
    ("dl", "HTMLDListElement"),
    ("embed", "HTMLEmbedElement"),
    ("fieldset", "HTMLFieldSetElement"),
    ("form", "HTMLFormElement"),
    ("frameset", "HTMLFrameSetElement"),
    ("h1", "HTMLHeadingElement"),
    ("h2", "HTMLHeadingElement"),
    ("h3", "HTMLHeadingElement"),
    ("h4", "HTMLHeadingElement"),
    ("h5", "HTMLHeadingElement"),
    ("h6", "HTMLHeadingElement"),
    ("head", "HTMLHeadElement"),
    ("hr", "HTMLHRElement"),
    ("html", "HTMLHtmlElement"),
    ("iframe", "HTMLIFrameElement"),
    ("img", "HTMLImageElement"),
    ("input", "HTMLInputElement"),
    ("ins", "HTMLModElement"),
    ("label", "HTMLLabelElement"),
    ("legend", "HTMLLegendElement"),
    ("li", "HTMLLIElement"),
    ("link", "HTMLLinkElement"),
    ("map", "HTMLMapElement"),
    ("menu", "HTMLMenuElement"),
    ("meta", "HTMLMetaElement"),
    ("meter", "HTMLMeterElement"),
    ("object", "HTMLObjectElement"),
    ("ol", "HTMLOListElement"),
    ("optgroup", "HTMLOptGroupElement"),
    ("option", "HTMLOptionElement"),
    ("output", "HTMLOutputElement"),
    ("p", "HTMLParagraphElement"),
    ("param", "HTMLParamElement"),
    ("picture", "HTMLPictureElement"),
    ("pre", "HTMLPreElement"),
    ("progress", "HTMLProgressElement"),
    ("q", "HTMLQuoteElement"),
    ("script", "HTMLScriptElement"),
    ("select", "HTMLSelectElement"),
    ("source", "HTMLSourceElement"),
    ("slot", "HTMLSlotElement"),
    ("span", "HTMLSpanElement"),
    ("style", "HTMLStyleElement"),
    ("table", "HTMLTableElement"),
    ("tbody", "HTMLTableSectionElement"),
    ("td", "HTMLTableCellElement"),
    ("template", "HTMLTemplateElement"),
    ("textarea", "HTMLTextAreaElement"),
    ("tfoot", "HTMLTableSectionElement"),
    ("th", "HTMLTableCellElement"),
    ("thead", "HTMLTableSectionElement"),
    ("time", "HTMLTimeElement"),
    ("title", "HTMLTitleElement"),
    ("tr", "HTMLTableRowElement"),
    ("track", "HTMLTrackElement"),
    ("ul", "HTMLUListElement"),
    ("video", "HTMLVideoElement"),
];

const PLAIN_HTML_TAGS: &[&str] = &[
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "cite",
    "code",
    "dd",
    "dfn",
    "dt",
    "em",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "i",
    "kbd",
    "main",
    "mark",
    "nav",
    "noscript",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "search",
    "section",
    "small",
    "strong",
    "sub",
    "summary",
    "sup",
    "u",
    "var",
    "wbr",
];

pub(crate) fn known_element(tag: &str) -> bool {
    HTML.iter().any(|(name, _)| *name == tag) || PLAIN_HTML_TAGS.contains(&tag)
}
fn interface(rt: &mut JsRuntime, name: &'static str, parent: ObjId) -> ObjId {
    let proto = rt.alloc_obj(Some(parent), ObjectKind::Ordinary);
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
    let ctor = match name {
        "EventTarget" => rt.alloc_native_fn(name, |rt, this, _| {
            if matches!(this, JsVal::Object(o) if o != rt.global_obj && rt.realms.realm_for_global(o).is_none()) {
                Ok(this)
            } else {
                Err(rt.throw_str("TypeError: EventTarget requires new"))
            }
        }),
        "Text" => rt.alloc_native_fn(name, |rt, this, args| {
            if !matches!(this, JsVal::Object(o) if o != rt.global_obj && rt.realms.realm_for_global(o).is_none()) {
                return Err(rt.throw_str("TypeError: Text requires new"));
            }
            let data = match args.first() {
                None | Some(JsVal::Undefined) => String::new(),
                Some(v) => rt.checked_text(v)?.to_string(),
            };
            let node = rt.doc.create_text(&data);
            rt.doc.nodes[node.0].owner_doc = rt.current_doc_root();
            Ok(wrap_dom_node(rt, node))
        }),
        "Comment" => rt.alloc_native_fn(name, |rt, this, args| {
            if !matches!(this, JsVal::Object(o) if o != rt.global_obj && rt.realms.realm_for_global(o).is_none()) {
                return Err(rt.throw_str("TypeError: Comment requires new"));
            }
            let data = match args.first() {
                None | Some(JsVal::Undefined) => String::new(),
                Some(v) => rt.checked_text(v)?.to_string(),
            };
            let node = rt.doc.create_comment(&data);
            rt.doc.nodes[node.0].owner_doc = rt.current_doc_root();
            Ok(wrap_dom_node(rt, node))
        }),
        "DocumentFragment" => rt.alloc_native_fn(name, |rt, this, _| {
            if !matches!(this, JsVal::Object(o) if o != rt.global_obj && rt.realms.realm_for_global(o).is_none()) {
                return Err(rt.throw_str("TypeError: DocumentFragment requires new"));
            }
            let node = rt.doc.create_fragment();
            rt.doc.nodes[node.0].owner_doc = rt.current_doc_root();
            Ok(wrap_dom_node(rt, node))
        }),
        "Document" => rt.alloc_native_fn(name, |rt, this, _| {
            if !matches!(this, JsVal::Object(o) if o != rt.global_obj && rt.realms.realm_for_global(o).is_none()) {
                return Err(rt.throw_str("TypeError: Document requires new"));
            }
            let sub_doc = rt.doc.alloc_node(NodeKind::Document);
            rt.doc.set_doc_meta(
                sub_doc,
                "application/xml",
                "about:blank",
                false,
                ferrum_html::DocWrapperKind::PlainDocument,
            );
            Ok(crate::web_apis::wrap_constructed_document(rt, sub_doc))
        }),
        "CSSStyleSheet" => rt.alloc_native_fn(name, |rt, _, _| {
            Ok(crate::web_apis::create_constructed_stylesheet(rt))
        }),
        n if n.starts_with("HTML") && n.ends_with("Element") => {
            rt.alloc_native_fn(name, crate::components::html_constructor)
        }
        _ => rt.alloc_native_fn(name, |rt, _, _| {
            Err(rt.throw_str("TypeError: Illegal constructor"))
        }),
    };
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_prop_raw(proto, "constructor", JsVal::Object(ctor));
    rt.set_global(name, JsVal::Object(ctor));
    rt.dom_interfaces.insert(name, proto);
    proto
}

pub(crate) fn event_target(rt: &mut JsRuntime) -> ObjId {
    let target = interface(rt, "EventTarget", rt.object_proto);
    crate::events::methods(rt, target);
    crate::profiler::install(rt, target);
    if let Some(&perf) = rt.dom_interfaces.get("Performance") {
        rt.heap[perf.0].set_proto(Some(target));
        if let Some(JsVal::Object(perf_ctor)) =
            rt.heap[perf.0].props.get("constructor").map(|s| s.value.clone())
            && let Some(JsVal::Object(et_ctor)) =
                rt.heap[target.0].props.get("constructor").map(|s| s.value.clone())
        {
            rt.heap[perf_ctor.0].set_proto(Some(et_ctor));
        }
    }
    target
}

pub(crate) fn install(rt: &mut JsRuntime, node_ctor: ObjId) {
    let target = event_target(rt);
    crate::media_query::install_screen(rt);
    let node = rt.dom_proto;
    rt.heap[node.0].set_proto(Some(target));
    rt.set_prop_raw(node, "constructor", JsVal::Object(node_ctor));
    interface(rt, "Attr", node);
    interface(rt, "NamedNodeMap", rt.object_proto);
    interface(rt, "ValidityState", rt.object_proto);
    interface(rt, "MutationRecord", rt.object_proto);
    let list = interface(rt, "NodeList", rt.object_proto);
    interface(rt, "RadioNodeList", list);
    interface(rt, "HTMLAllCollection", rt.object_proto);
    let coll = interface(rt, "HTMLCollection", rt.object_proto);
    interface(rt, "HTMLFormControlsCollection", coll);
    interface(rt, "HTMLOptionsCollection", coll);
    let rule = interface(rt, "CSSRule", rt.object_proto);
    interface(rt, "CSSStyleRule", rule);
    interface(rt, "CSSPropertyRule", rule);
    let style = interface(rt, "StyleSheet", rt.object_proto);
    let css_sheet = interface(rt, "CSSStyleSheet", style);
    rt.set_native_method(css_sheet, "insertRule", crate::web_apis::stylesheet_insert_rule);
    rt.set_native_method(css_sheet, "deleteRule", crate::web_apis::stylesheet_delete_rule);
    rt.set_native_method(css_sheet, "replaceSync", crate::web_apis::stylesheet_replace_sync);
    rt.set_native_method(css_sheet, "replace", crate::web_apis::stylesheet_replace);
    let element = interface(rt, "Element", node);
    let html = interface(rt, "HTMLElement", element);
    interface(rt, "HTMLUnknownElement", html);
    let media = interface(rt, "HTMLMediaElement", html);
    for &(tag, name) in HTML {
        if rt.dom_interfaces.contains_key(name) {
            continue;
        }
        interface(
            rt,
            name,
            if matches!(tag, "video" | "audio") {
                media
            } else {
                html
            },
        );
    }
    // WebIDL legacy factory functions share their interface prototype object.
    for (alias, iface) in [
        ("Image", "HTMLImageElement"),
        ("Audio", "HTMLAudioElement"),
        ("Option", "HTMLOptionElement"),
    ] {
        if let Some(JsVal::Object(ctor)) = rt.heap[rt.global_obj.0]
            .props
            .get(alias)
            .map(|s| s.value.clone())
            && let Some(&proto) = rt.dom_interfaces.get(iface)
        {
            rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        }
    }
    // The hyperlink stringifier must participate in ordinary ToPrimitive.
    // An own toString still takes precedence, and non-links keep their tag.
    for name in ["HTMLAnchorElement","HTMLAreaElement"] {
        let p=rt.dom_interfaces[name];
        rt.set_native_method(p,"toString",|rt,this,_|{
            let Some(id)=crate::web_apis::unwrap_dom_node(rt,&this)
                .filter(|&id|rt.doc.as_element(id).is_some_and(|el|matches!(el.tag_name.as_str(),"a"|"area")))
            else{return Err(rt.throw_str("TypeError: expected hyperlink element"));};
            let Some(raw)=rt.doc.get_attribute(id,"href") else{return Ok(JsVal::str(""))};
            let href=ferrum_net::Url::parse_web(&raw,Some(rt.node_base_url(id))).map(|u|u.to_string()).unwrap_or(raw);
            Ok(JsVal::str(href))
        });
    }
    // Libraries such as React take the getter and setter directly from the
    // interface prototype, then use them on the concrete control.
    if let Some(slot) = rt.heap[node.0].props.remove("value") {
        for name in [
            "HTMLInputElement",
            "HTMLTextAreaElement",
            "HTMLSelectElement",
            "HTMLOptionElement",
            "HTMLButtonElement",
            "HTMLOutputElement",
            "HTMLProgressElement",
            "HTMLMeterElement",
        ] {
            let id = rt.dom_interfaces[name];
            rt.heap[id.0].put("value", slot.clone());
        }
    }
    if let Some(slot) = rt.heap[node.0].props.remove("checked") {
        let input = rt.dom_interfaces["HTMLInputElement"];
        rt.heap[input.0].put("checked", slot);
    }
    let svg = interface(rt, "SVGElement", element);
    let svg_svg = interface(rt, "SVGSVGElement", svg);
    interface(rt, "MathMLElement", element);
    let svg_rect = interface(rt, "SVGRect", rt.object_proto);
    crate::web_apis::install_svg_rect_interface(rt, svg_svg, svg_rect);
    let document = interface(rt, "Document", node);
    interface(rt, "HTMLDocument", document);
    interface(rt, "XMLDocument", document);
    let fragment = interface(rt, "DocumentFragment", node);
    let shadow_root = interface(rt, "ShadowRoot", fragment);
    // Constructable stylesheets (`adoptedStyleSheets`) on Document and ShadowRoot.
    for target_proto in [document, shadow_root] {
        let getter = rt.alloc_native_fn("get adoptedStyleSheets", |rt, this, _| {
            let Some(root_id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
                return Err(rt.throw_str("TypeError: expected Document or ShadowRoot"));
            };
            let nodes = rt.doc.adopted_stylesheets(root_id).to_vec();
            let items: Vec<JsVal> = nodes
                .into_iter()
                .map(|snid| crate::web_apis::create_stylesheet_obj_pub(rt, snid))
                .collect();
            Ok(JsVal::Object(rt.alloc_array(items)))
        });
        let setter = rt.alloc_native_fn("set adoptedStyleSheets", |rt, this, args| {
            let Some(root_id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
                return Err(rt.throw_str("TypeError: expected Document or ShadowRoot"));
            };
            let list = args.first().cloned().unwrap_or(JsVal::Undefined);
            let items = rt.iterable_to_vec(&list)?;
            let mut snids = Vec::with_capacity(items.len());
            for item in items {
                snids.push(crate::web_apis::stylesheet_node(rt, item)?);
            }
            rt.doc.set_adopted_stylesheets(root_id, snids);
            rt.dom_mutated = true;
            Ok(JsVal::Undefined)
        });
        rt.heap[target_proto.0].accessor("adoptedStyleSheets", getter, true, true);
        rt.heap[target_proto.0].accessor("adoptedStyleSheets", setter, false, true);
    }
    // HTMLDialogElement.prototype.{open, returnValue, showModal, show, close}
    let dialog_proto = rt.dom_interfaces["HTMLDialogElement"];
    let open_get = rt.alloc_native_fn("get open", |rt, this, _| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        Ok(JsVal::Bool(rt.doc.get_attribute(id, "open").is_some()))
    });
    let open_set = rt.alloc_native_fn("set open", |rt, this, args| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        let open = args.first().is_some_and(JsVal::to_bool);
        if open {
            rt.doc.set_attribute(id, "open", "");
        } else {
            rt.doc.remove_attribute(id, "open");
            rt.doc.close_modal_dialog(id);
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.heap[dialog_proto.0].accessor("open", open_get, true, true);
    rt.heap[dialog_proto.0].accessor("open", open_set, false, true);
    let rv_get = rt.alloc_native_fn("get returnValue", |rt, this, _| {
        let JsVal::Object(oid) = this else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        if let Some(slot) = rt.heap[oid.0].props.get("__dialog_return_value") {
            return Ok(slot.value.clone());
        }
        Ok(JsVal::str(""))
    });
    let rv_set = rt.alloc_native_fn("set returnValue", |rt, this, args| {
        let JsVal::Object(oid) = this else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        let text = args
            .first()
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        rt.set_prop_raw(oid, "__dialog_return_value", JsVal::str(text));
        Ok(JsVal::Undefined)
    });
    rt.heap[dialog_proto.0].accessor("returnValue", rv_get, true, true);
    rt.heap[dialog_proto.0].accessor("returnValue", rv_set, false, true);
    // Dialog lifecycle events (Chrome 159):
    // show()/showModal()/requestClose(): `beforetoggle` (cancelable, synchronous)
    //   before the state change; a prevented beforetoggle aborts the action.
    // close(): `beforetoggle` (not cancelable) synchronously, then after the
    //   state change the `close` and `toggle` events are queued as tasks.
    // requestClose(): `cancel` (cancelable) synchronously first; when it is not
    //   prevented, `beforetoggle` (not cancelable) follows synchronously and
    //   `close`/`toggle` are queued.
    // The event is opened at the HTMLDialogElement.prototype methods below.
    rt.set_native_method(dialog_proto, "showModal", |rt, this, _| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        let was_open = rt.doc.get_attribute(id, "open").is_some();
        let was_modal = rt.doc.is_modal_dialog(id);
        if was_open && !was_modal {
            return Err(crate::web_apis::throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        if was_open && was_modal {
            return Ok(JsVal::Undefined);
        }
        if !crate::forms::dialog_before_show(rt, id) {
            return Ok(JsVal::Undefined);
        }
        // A beforetoggle listener may have opened the dialog via show() or
        // d.open = true; the outer showModal() must not promote it (Chrome 159).
        if rt.doc.get_attribute(id, "open").is_some() {
            return Ok(JsVal::Undefined);
        }
        rt.doc.set_attribute(id, "open", "");
        rt.doc.show_modal_dialog(id);
        rt.queue_toggle_event(id, "toggle", "closed", "open");
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dialog_proto, "show", |rt, this, _| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        let was_open = rt.doc.get_attribute(id, "open").is_some();
        let was_modal = rt.doc.is_modal_dialog(id);
        if was_open && was_modal {
            return Err(crate::web_apis::throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        if was_open {
            return Ok(JsVal::Undefined);
        }
        if !crate::forms::dialog_before_show(rt, id) {
            return Ok(JsVal::Undefined);
        }
        if rt.doc.get_attribute(id, "open").is_some() {
            return Ok(JsVal::Undefined);
        }
        rt.doc.set_attribute(id, "open", "");
        rt.queue_toggle_event(id, "toggle", "closed", "open");
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dialog_proto, "close", |rt, this, args| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        if rt.doc.get_attribute(id, "open").is_none() {
            return Ok(JsVal::Undefined);
        }
        if !crate::forms::begin_dialog_close(rt, id) {
            return Ok(JsVal::Undefined);
        }
        crate::forms::dialog_before_close(rt, id);
        // The toggle task is queued after the closing beforetoggle even if its
        // listener removed `open`; the remaining completion effects are skipped
        // when the dialog is no longer open (Chrome 159).
        rt.queue_toggle_event(id, "toggle", "open", "closed");
        if rt.doc.get_attribute(id, "open").is_none() {
            crate::forms::end_dialog_close(rt, id);
            return Ok(JsVal::Undefined);
        }
        rt.doc.remove_attribute(id, "open");
        rt.doc.close_modal_dialog(id);
        if let Some(rv) = args.first()
            && !matches!(rv, JsVal::Undefined)
            && let JsVal::Object(oid) = this
        {
            let text = rt.val_to_string(rv);
            rt.set_prop_raw(oid, "__dialog_return_value", JsVal::str(text));
        }
        rt.dom_mutated = true;
        rt.queue_toggle_event(id, "close", "open", "closed");
        crate::forms::end_dialog_close(rt, id);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dialog_proto, "requestClose", |rt, this, args| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        if rt.doc.get_attribute(id, "open").is_none() {
            return Ok(JsVal::Undefined);
        }
        if !crate::forms::request_dialog_cancel(rt, id) {
            return Ok(JsVal::Undefined);
        }
        if !crate::forms::begin_dialog_close(rt, id) {
            return Ok(JsVal::Undefined);
        }
        crate::forms::dialog_before_close(rt, id);
        rt.queue_toggle_event(id, "toggle", "open", "closed");
        if rt.doc.get_attribute(id, "open").is_none() {
            crate::forms::end_dialog_close(rt, id);
            return Ok(JsVal::Undefined);
        }
        rt.doc.remove_attribute(id, "open");
        rt.doc.close_modal_dialog(id);
        if let Some(rv) = args.first()
            && !matches!(rv, JsVal::Undefined)
            && let JsVal::Object(oid) = this
        {
            let text = rt.val_to_string(rv);
            rt.set_prop_raw(oid, "__dialog_return_value", JsVal::str(text));
        }
        rt.dom_mutated = true;
        rt.queue_toggle_event(id, "close", "open", "closed");
        crate::forms::end_dialog_close(rt, id);
        Ok(JsVal::Undefined)
    });
    // HTMLDetailsElement.prototype.{open} — reflects the `open` attribute and
    // queues the asynchronous `toggle` task when the state changes.
    let details_proto = rt.dom_interfaces["HTMLDetailsElement"];
    let details_open_get = rt.alloc_native_fn("get open", |rt, this, _| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDetailsElement"));
        };
        Ok(JsVal::Bool(rt.doc.get_attribute(id, "open").is_some()))
    });
    let details_open_set = rt.alloc_native_fn("set open", |rt, this, args| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDetailsElement"));
        };
        let open = args.first().is_some_and(JsVal::to_bool);
        let was_open = rt.doc.get_attribute(id, "open").is_some();
        if open {
            rt.doc.set_attribute(id, "open", "");
        } else {
            rt.doc.remove_attribute(id, "open");
        }
        if was_open != open {
            rt.queue_toggle_event(
                id,
                "toggle",
                if was_open { "open" } else { "closed" },
                if was_open { "closed" } else { "open" },
            );
        }
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.heap[details_proto.0].accessor("open", details_open_get, true, true);
    rt.heap[details_proto.0].accessor("open", details_open_set, false, true);
    let character = interface(rt, "CharacterData", node);
    let text = interface(rt, "Text", character);
    interface(rt, "CDATASection", text);
    interface(rt, "ProcessingInstruction", character);
    interface(rt, "Comment", character);
    interface(rt, "DocumentType", node);
    interface(rt, "Selection", rt.object_proto);
    let window = interface(rt, "Window", target);
    rt.heap[rt.global_obj.0].set_proto(Some(window));
    descriptors(rt);
    let cur_realm = rt.realms.current;
    for (&id, &obj) in &rt.dom_wrappers {
        if rt.heap[obj.0].realm == cur_realm {
            let proto = Some(prototype_for(rt, id));
            rt.heap[obj.0].set_proto(proto);
        }
    }
    let prototypes: Vec<_> = rt.dom_interfaces.values().copied().collect();
    for proto in prototypes {
        rt.heap[proto.0].dom_proto = true;
    }
}

pub(crate) fn prototype_for(rt: &JsRuntime, node: NodeId) -> ObjId {
    let name = match &rt.doc.nodes[node.0].kind {
        NodeKind::Document => match rt.doc.doc_wrapper_kind(node) {
            ferrum_html::DocWrapperKind::HtmlDocument => "HTMLDocument",
            ferrum_html::DocWrapperKind::XmlDocument => "XMLDocument",
            ferrum_html::DocWrapperKind::PlainDocument => "Document",
        },
        NodeKind::DocumentFragment if rt.doc.shadow(node).is_some() => "ShadowRoot",
        NodeKind::DocumentFragment => "DocumentFragment",
        NodeKind::Text(_) => {
            if rt.doc.is_cdata(node) {
                "CDATASection"
            } else {
                "Text"
            }
        }
        NodeKind::Comment(_) => {
            if rt.doc.pi_target(node).is_some() {
                "ProcessingInstruction"
            } else {
                "Comment"
            }
        }
        NodeKind::Doctype(_) => "DocumentType",
        NodeKind::Element(el) => match el.namespace_uri.as_deref() {
            Some("http://www.w3.org/2000/svg") => {
                if el.local_name() == "svg" {
                    "SVGSVGElement"
                } else {
                    "SVGElement"
                }
            }
            Some("http://www.w3.org/1998/Math/MathML") => "MathMLElement",
            Some("http://www.w3.org/1999/xhtml") => {
                let local = el.local_name();
                if let Some(&(_, iface)) = HTML.iter().find(|(tag, _)| *tag == local) {
                    iface
                } else if PLAIN_HTML_TAGS.contains(&local)
                    || ferrum_html::valid_custom_element_name(local)
                {
                    "HTMLElement"
                } else {
                    "HTMLUnknownElement"
                }
            }
            _ => {
                if el.namespace == Namespace::Svg {
                    if el.local_name() == "svg" {
                        "SVGSVGElement"
                    } else {
                        "SVGElement"
                    }
                } else if el.namespace == Namespace::MathMl {
                    "MathMLElement"
                } else {
                    "Element"
                }
            }
        },
    };
    rt.dom_interfaces.get(name).copied().unwrap_or(rt.dom_proto)
}

/// Libraries also call Web IDL operations through the prototype or its
/// property descriptor. Keep these paths tied to the same DOM functions
/// as ordinary property reads and writes.
fn descriptors(rt: &mut JsRuntime) {
    use crate::web_apis::{get_dom_node_prop, set_dom_node_prop, unwrap_dom_node};
    macro_rules! read {
        ($p:expr,$($k:literal),+)=>{$({
            let get=rt.alloc_native_fn(concat!("get ",$k),|rt,this,_|{
                let id=unwrap_dom_node(rt,&this).ok_or_else(||rt.throw_str("TypeError: expected Node"))?;
                get_dom_node_prop(rt,id,$k).unwrap_or(Ok(JsVal::Undefined))
            });
            rt.heap[$p.0].accessor($k,get,true,true);
        })+};
    }
    macro_rules! mutable {
        ($p:expr,$($k:literal),+)=>{{
            read!($p,$($k),+);
            $({
                let set=rt.alloc_native_fn(concat!("set ",$k),|rt,this,args|{
                    let id=unwrap_dom_node(rt,&this).ok_or_else(||rt.throw_str("TypeError: expected Node"))?;
                    set_dom_node_prop(rt,id,$k,args.first().cloned().unwrap_or(JsVal::Undefined))?;
                    Ok(JsVal::Undefined)
                });
                rt.heap[$p.0].accessor($k,set,false,true);
            })+
        }};
    }
    let n = rt.dom_proto;
    let el = rt.dom_interfaces["Element"];
    let html = rt.dom_interfaces["HTMLElement"];
    let doc = rt.dom_interfaces["Document"];
    let fragment = rt.dom_interfaces["DocumentFragment"];
    let char_data = rt.dom_interfaces["CharacterData"];
    let pi = rt.dom_interfaces["ProcessingInstruction"];
    let doctype = rt.dom_interfaces["DocumentType"];
    read!(
        n,
        "nodeType",
        "nodeName",
        "parentNode",
        "parentElement",
        "childNodes",
        "firstChild",
        "lastChild",
        "previousSibling",
        "nextSibling",
        "ownerDocument",
        "isConnected",
        "baseURI"
    );
    mutable!(n, "nodeValue", "textContent");
    read!(
        el,
        "attributes",
        "tagName",
        "localName",
        "namespaceURI",
        "prefix"
    );
    mutable!(el, "id", "className", "classList", "innerHTML", "outerHTML", "slot");
    let script=rt.dom_interfaces["HTMLScriptElement"];
    mutable!(script, "src", "text", "innerText", "textContent", "async", "defer", "noModule");
    let frame = rt.dom_interfaces["HTMLIFrameElement"];
    mutable!(frame, "srcdoc", "allow", "allowFullscreen");
    let output = rt.dom_interfaces["HTMLOutputElement"];
    mutable!(output, "defaultValue", "htmlFor", "name");
    read!(output, "form", "labels", "type");
    let progress = rt.dom_interfaces["HTMLProgressElement"];
    mutable!(progress, "max");
    read!(progress, "labels", "position");
    let meter = rt.dom_interfaces["HTMLMeterElement"];
    mutable!(meter, "min", "max", "low", "high", "optimum");
    read!(meter, "labels");
    mutable!(html, "innerText", "style", "hidden", "contentEditable");
    read!(html, "isContentEditable");
    // HTML form control IDL: keeps descriptors on the interfaces that own
    // them (Chrome 159: `'select' in Element.prototype === false`, selection
    // accessors only on HTMLInputElement/HTMLTextAreaElement).
    let input = rt.dom_interfaces["HTMLInputElement"];
    let textarea = rt.dom_interfaces["HTMLTextAreaElement"];
    let select = rt.dom_interfaces["HTMLSelectElement"];
    let button = rt.dom_interfaces["HTMLButtonElement"];
    let output = rt.dom_interfaces["HTMLOutputElement"];
    let label = rt.dom_interfaces["HTMLLabelElement"];
    mutable!(
        input,
        "defaultValue",
        "defaultChecked",
        "indeterminate",
        "type",
        "selectionStart",
        "selectionEnd",
        "selectionDirection"
    );
    read!(input, "labels", "form");
    mutable!(
        textarea,
        "defaultValue",
        "selectionStart",
        "selectionEnd",
        "selectionDirection"
    );
    read!(textarea, "labels", "textLength", "form");
    mutable!(button, "type");
    read!(button, "labels", "form");
    read!(select, "labels", "form");
    read!(label, "control", "form");
    let fieldset = rt.dom_interfaces["HTMLFieldSetElement"];
    read!(fieldset, "form");
    for p in [input, textarea, select, button, fieldset, output] {
        read!(p, "willValidate", "validity", "validationMessage");
    }
    read!(
        doc,
        "all",
        "hidden",
        "visibilityState",
        "doctype",
        "documentElement",
        "head",
        "scrollingElement",
        "activeElement",
        "currentScript",
        "rootElement",
        "contentType",
        "compatMode",
        "characterSet",
        "charset",
        "inputEncoding",
        "URL",
        "documentURI",
        "defaultView",
        "implementation",
        "forms",
        "scripts",
        "images",
        "links",
        "styleSheets"
    );
    mutable!(doc, "title", "cookie", "body", "location", "designMode");
    read!(html, "dataset");
    read!(char_data, "length");
    mutable!(char_data, "data");
    read!(pi, "target");
    read!(doctype, "name", "publicId", "systemId");
    crate::web_apis::selectors::install_interfaces(rt);
    crate::web_apis::install_document_prototype_methods(rt, doc, el);
    for p in [el, doc, fragment] {
        read!(
            p,
            "children",
            "childElementCount",
            "firstElementChild",
            "lastElementChild"
        );
        for k in ["append", "prepend", "replaceChildren"] {
            if let Some(slot) = rt.heap[n.0].props.get(k).cloned() {
                rt.heap[p.0].put(k, slot);
            }
        }
    }
    for p in [el, char_data] {
        read!(p, "previousElementSibling", "nextElementSibling");
    }
    // Attribute methods belong to Element. Leaving copies on Node makes
    // feature detection on Text and Comment succeed with an invalid receiver.
    for k in [
        "setAttribute",
        "getAttribute",
        "hasAttribute",
        "removeAttribute",
        "setAttributeNS",
        "getAttributeNS",
        "hasAttributeNS",
        "removeAttributeNS",
        "toggleAttribute",
    ] {
        if let Some(slot) = rt.heap[n.0].props.remove(k) {
            rt.heap[el.0].put(k, slot);
        }
    }
    for k in [
        "getBoundingClientRect",
        "getClientRects",
        "insertAdjacentElement",
        "insertAdjacentHTML",
        "insertAdjacentText",
        "getElementsByTagName",
        "getElementsByClassName",
        "getElementsByTagNameNS",
        "before",
        "after",
        "replaceWith",
        "remove",
    ] {
        if let Some(slot) = rt.heap[n.0].props.get(k).cloned() {
            rt.heap[el.0].put(k, slot);
        }
    }
    let media = rt.dom_interfaces["HTMLMediaElement"];
    read!(
        media,
        "duration",
        "paused",
        "readyState",
        "ended",
        "networkState",
        "buffered",
        "played",
        "seekable",
        "seeking",
        "currentSrc",
        "textTracks",
        "error"
    );
    mutable!(
        media,
        "src",
        "srcObject",
        "currentTime",
        "volume",
        "muted",
        "defaultMuted",
        "playbackRate",
        "defaultPlaybackRate",
        "autoplay",
        "controls",
        "loop",
        "preload"
    );
    let video = rt.dom_interfaces["HTMLVideoElement"];
    read!(video, "videoWidth", "videoHeight");
    mutable!(video, "poster", "playsInline");
}
