//! Web IDL inheritance for the interfaces exposed by this DOM.
use crate::{JsRuntime, JsVal, ObjId, value::ObjectKind, web_apis::wrap_dom_node};
use ferrum_html::{Namespace, NodeId, NodeKind};

const HTML: &[(&str, &str)] = &[
    ("a", "HTMLAnchorElement"),
    ("area", "HTMLAreaElement"),
    ("audio", "HTMLAudioElement"),
    ("base", "HTMLBaseElement"),
    ("body", "HTMLBodyElement"),
    ("br", "HTMLBRElement"),
    ("button", "HTMLButtonElement"),
    ("canvas", "HTMLCanvasElement"),
    ("datalist", "HTMLDataListElement"),
    ("details", "HTMLDetailsElement"),
    ("div", "HTMLDivElement"),
    ("dialog", "HTMLDialogElement"),
    ("fieldset", "HTMLFieldSetElement"),
    ("form", "HTMLFormElement"),
    ("head", "HTMLHeadElement"),
    ("html", "HTMLHtmlElement"),
    ("iframe", "HTMLIFrameElement"),
    ("img", "HTMLImageElement"),
    ("input", "HTMLInputElement"),
    ("label", "HTMLLabelElement"),
    ("li", "HTMLLIElement"),
    ("link", "HTMLLinkElement"),
    ("meta", "HTMLMetaElement"),
    ("object", "HTMLObjectElement"),
    ("ol", "HTMLOListElement"),
    ("option", "HTMLOptionElement"),
    ("p", "HTMLParagraphElement"),
    ("picture", "HTMLPictureElement"),
    ("script", "HTMLScriptElement"),
    ("select", "HTMLSelectElement"),
    ("source", "HTMLSourceElement"),
    ("slot", "HTMLSlotElement"),
    ("span", "HTMLSpanElement"),
    ("style", "HTMLStyleElement"),
    ("table", "HTMLTableElement"),
    ("template", "HTMLTemplateElement"),
    ("textarea", "HTMLTextAreaElement"),
    ("title", "HTMLTitleElement"),
    ("ul", "HTMLUListElement"),
    ("video", "HTMLVideoElement"),
];
pub(crate) fn known_element(tag: &str) -> bool {
    HTML.iter().any(|(name, _)| *name == tag)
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
        "Text" => rt.alloc_native_fn(name, |rt, _, args| {
            let data = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let node = rt.doc.create_text(&data);
            rt.doc.nodes[node.0].owner_doc = rt.current_doc_root();
            Ok(wrap_dom_node(rt, node))
        }),
        "Comment" => rt.alloc_native_fn(name, |rt, _, args| {
            let data = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let node = rt.doc.create_comment(&data);
            rt.doc.nodes[node.0].owner_doc = rt.current_doc_root();
            Ok(wrap_dom_node(rt, node))
        }),
        "DocumentFragment" => rt.alloc_native_fn(name, |rt, _, _| {
            let node = rt.doc.create_fragment();
            rt.doc.nodes[node.0].owner_doc = rt.current_doc_root();
            Ok(wrap_dom_node(rt, node))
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
    if let Some(&perf) = rt.dom_interfaces.get("Performance") {
        rt.heap[perf.0].proto = Some(target);
        if let Some(JsVal::Object(perf_ctor)) =
            rt.heap[perf.0].props.get("constructor").map(|s| s.value.clone())
            && let Some(JsVal::Object(et_ctor)) =
                rt.heap[target.0].props.get("constructor").map(|s| s.value.clone())
        {
            rt.heap[perf_ctor.0].proto = Some(et_ctor);
        }
    }
    target
}

pub(crate) fn install(rt: &mut JsRuntime, node_ctor: ObjId) {
    let target = event_target(rt);
    crate::media_query::install_screen(rt);
    let node = rt.dom_proto;
    rt.heap[node.0].proto = Some(target);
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
    let style = interface(rt, "StyleSheet", rt.object_proto);
    let css_sheet = interface(rt, "CSSStyleSheet", style);
    rt.set_native_method(css_sheet, "insertRule", crate::web_apis::stylesheet_insert_rule);
    rt.set_native_method(css_sheet, "deleteRule", crate::web_apis::stylesheet_delete_rule);
    rt.set_native_method(css_sheet, "replaceSync", crate::web_apis::stylesheet_replace_sync);
    rt.set_native_method(css_sheet, "replace", crate::web_apis::stylesheet_replace);
    let element = interface(rt, "Element", node);
    let html = interface(rt, "HTMLElement", element);
    let media = interface(rt, "HTMLMediaElement", html);
    for &(tag, name) in HTML {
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
        ] {
            let id = rt.dom_interfaces[name];
            rt.heap[id.0].put("value", slot.clone());
        }
    }
    if let Some(slot) = rt.heap[node.0].props.remove("checked") {
        let input = rt.dom_interfaces["HTMLInputElement"];
        rt.heap[input.0].put("checked", slot);
    }
    interface(rt, "SVGElement", element);
    let document = interface(rt, "Document", node);
    interface(rt, "HTMLDocument", document);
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
    rt.set_native_method(dialog_proto, "showModal", |rt, this, _| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        rt.doc.set_attribute(id, "open", "");
        rt.doc.show_modal_dialog(id);
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dialog_proto, "show", |rt, this, _| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        rt.doc.set_attribute(id, "open", "");
        rt.dom_mutated = true;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(dialog_proto, "close", |rt, this, args| {
        let Some(id) = crate::web_apis::unwrap_dom_node(rt, &this) else {
            return Err(rt.throw_str("TypeError: expected HTMLDialogElement"));
        };
        let was_open = rt.doc.get_attribute(id, "open").is_some();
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
        if was_open {
            crate::web_apis::dispatch_dom_event(
                rt,
                Some(id),
                crate::web_apis::DomEventInit {
                    event_type: String::from("close"),
                    bubbles: false,
                    cancelable: false,
                    ..Default::default()
                },
            );
        }
        Ok(JsVal::Undefined)
    });
    let character = interface(rt, "CharacterData", node);
    let text = interface(rt, "Text", character);
    interface(rt, "CDATASection", text);
    interface(rt, "ProcessingInstruction", character);
    interface(rt, "Comment", character);
    interface(rt, "DocumentType", node);
    let window = interface(rt, "Window", target);
    rt.heap[rt.global_obj.0].proto = Some(window);
    descriptors(rt);
    let cur_realm = rt.realms.current;
    for (&id, &obj) in &rt.dom_wrappers {
        if rt.heap[obj.0].realm == cur_realm {
            rt.heap[obj.0].proto = Some(prototype_for(rt, id));
        }
    }
    let prototypes: Vec<_> = rt.dom_interfaces.values().copied().collect();
    for proto in prototypes {
        rt.heap[proto.0].dom_proto = true;
    }
}

pub(crate) fn prototype_for(rt: &JsRuntime, node: NodeId) -> ObjId {
    let name = match &rt.doc.nodes[node.0].kind {
        NodeKind::Document => "HTMLDocument",
        NodeKind::DocumentFragment if rt.doc.shadow(node).is_some() => "ShadowRoot",
        NodeKind::DocumentFragment => "DocumentFragment",
        NodeKind::Text(_) => "Text",
        NodeKind::Comment(_) => "Comment",
        NodeKind::Doctype { .. } => "DocumentType",
        NodeKind::Element(el) if el.namespace == Namespace::Svg => "SVGElement",
        NodeKind::Element(el) => HTML
            .iter()
            .find(|(tag, _)| *tag == el.tag_name)
            .map_or("HTMLElement", |p| p.1),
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
    mutable!(html, "innerText", "style", "hidden");
    read!(doc, "all", "hidden", "visibilityState");
    read!(html, "dataset");
    mutable!(char_data, "data");
    for p in [el, doc, fragment] {
        read!(
            p,
            "children",
            "childElementCount",
            "firstElementChild",
            "lastElementChild"
        );
        for k in [
            "append",
            "prepend",
            "replaceChildren",
            "querySelector",
            "querySelectorAll",
        ] {
            if let Some(slot) = rt.heap[n.0].props.get(k).cloned() {
                rt.heap[p.0].put(k, slot);
            }
        }
    }
    for p in [el, char_data] {
        read!(p, "previousElementSibling", "nextElementSibling");
    }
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
        "matches",
        "closest",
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
