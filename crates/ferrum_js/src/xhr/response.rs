//! Lazy XHR response getters. An unread, growing text response need not be
//! decoded again on every progress event. A binary or document result has stable identity.
use super::*;
use crate::web_apis::{throw_dom_exception, wrap_sub_document};
use ferrum_html::NodeKind;
use ferrum_net::charset;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Response {
    pub status: u16,
    pub reason: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub mime: String,
    pub data: Vec<u8>,
    pub total: u64,
    pub reported: usize,
    pub last: Option<Instant>,
    pub value: Option<JsVal>,
    pub document: Option<JsVal>,
}

fn mime_essence(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn is_xml_mime(essence: &str) -> bool {
    essence == "text/xml" || essence == "application/xml" || essence.ends_with("+xml")
}

fn xml_decl_charset(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(256)];
    let ascii: String = head
        .iter()
        .map(|&b| if b < 0x80 { b as char } else { ' ' })
        .collect();
    let rest = ascii.trim_start().strip_prefix("<?xml")?;
    let decl = rest.split_once("?>")?.0;
    let (_, after_enc) = decl.split_once("encoding")?;
    let after_eq = after_enc.trim_start().strip_prefix('=')?.trim_start();
    let quote = after_eq.bytes().next().filter(|&b| b == b'"' || b == b'\'')? as char;
    let (enc, _) = after_eq[1..].split_once(quote)?;
    let enc = enc.trim();
    (!enc.is_empty()).then(|| format!("application/xml; charset={enc}"))
}

fn parse_document(rt: &mut JsRuntime, o: ObjId, allow_html: bool) -> JsVal {
    let x = &rt.requests.xhr[&o];
    if x.ready != 4 || x.response.status == 0 {
        return JsVal::Null;
    }
    if let Some(doc) = &x.response.document {
        return doc.clone();
    }
    let eff_mime = x
        .override_mime
        .as_deref()
        .unwrap_or(&x.response.mime)
        .to_owned();
    let essence = mime_essence(&eff_mime);
    let is_html = essence == "text/html";
    let is_xml = essence.is_empty() || is_xml_mime(&essence);
    if !is_xml && !(allow_html && is_html) {
        rt.requests.xhr.get_mut(&o).unwrap().response.document = Some(JsVal::Null);
        return JsVal::Null;
    }
    let raw_bytes = rt.requests.xhr[&o].response.data.clone();
    let orig_mime = rt.requests.xhr[&o].response.mime.clone();
    let resp_url = rt.requests.xhr[&o].response.url.clone();
    let doc_url = if resp_url.is_empty() {
        String::from("about:blank")
    } else {
        resp_url
    };
    let xml_hint = if is_xml {
        xml_decl_charset(&raw_bytes)
    } else {
        None
    };
    let text = if let Some(hint) = &xml_hint
        && !eff_mime.to_ascii_lowercase().contains("charset=")
        && !orig_mime.to_ascii_lowercase().contains("charset=")
    {
        charset::decode_response_text(&raw_bytes, hint, &orig_mime, false)
    } else {
        charset::decode_response_text(&raw_bytes, &eff_mime, &orig_mime, false)
    };
    let parsed = if is_xml {
        let Ok(xml_doc) = ferrum_html::parse_xml_strict(text.as_bytes()) else {
            rt.requests.xhr.get_mut(&o).unwrap().response.document = Some(JsVal::Null);
            return JsVal::Null;
        };
        xml_doc
    } else {
        ferrum_html::parser::parse_inert_html(&text)
    };
    let sub_doc = rt.doc.alloc_node(NodeKind::Document);
    let content_type = if essence.is_empty() {
        "application/xml"
    } else {
        essence.as_str()
    };
    rt.doc.set_doc_meta(
        sub_doc,
        content_type,
        &doc_url,
        !is_xml,
        if is_xml {
            ferrum_html::DocWrapperKind::PlainDocument
        } else {
            ferrum_html::DocWrapperKind::HtmlDocument
        },
    );
    for c in parsed.children(parsed.root()) {
        let imp = rt.doc.import_subtree(&parsed, c);
        rt.doc.set_subtree_owner_doc(imp, sub_doc);
        rt.doc.append_child(sub_doc, imp);
    }
    let wrapped = wrap_sub_document(rt, sub_doc);
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    x.response.document = Some(wrapped.clone());
    if x.response_type == "document" {
        x.response.data = Vec::new();
    }
    wrapped
}

fn get(rt: &mut JsRuntime, this: JsVal, only_text: bool) -> Result<JsVal, JsVal> {
    let o = receiver(rt, this)?;
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    let ty = x.response_type.as_str();
    let text = matches!(ty, "" | "text");
    if only_text && !text {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    if ty == "document" {
        return Ok(parse_document(rt, o, true));
    }
    let r = &mut x.response;
    if text && (x.ready < 3 || r.status == 0) {
        return Ok(JsVal::str(""));
    }
    if !text && (x.ready != 4 || r.status == 0) {
        return Ok(JsVal::Null);
    }
    if let Some(value) = &r.value {
        return Ok(value.clone());
    }
    let mime = x.override_mime.as_deref().unwrap_or(&r.mime);
    let value = if text {
        let decoded = charset::decode_response_text(&r.data, mime, &r.mime, x.ready == 3);
        let ess = mime_essence(mime);
        let keep_for_xml = ty.is_empty() && (ess.is_empty() || is_xml_mime(&ess));
        if x.ready == 4 && !keep_for_xml {
            r.data = Vec::new();
        }
        JsVal::str(decoded)
    } else {
        let bytes = std::mem::take(&mut r.data);
        match ty {
            "arraybuffer" => crate::blob::buffer(rt, bytes),
            "blob" => {
                let blob = crate::blob::Blob::new(bytes, mime);
                blob.into_value(rt)
            }
            "json" => {
                let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                json_parse_str(rt, &String::from_utf8_lossy(bytes)).unwrap_or(JsVal::Null)
            }
            _ => JsVal::Null,
        }
    };
    rt.requests.xhr.get_mut(&o).unwrap().response.value = Some(value.clone());
    Ok(value)
}

fn set_type(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let o = receiver(rt, this)?;
    let value = rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
    if !matches!(
        &*value,
        "" | "text" | "json" | "document" | "arraybuffer" | "blob"
    ) || (&*value == "document" && rt.workers.dedicated())
    {
        return Ok(JsVal::Undefined);
    }
    let x = &rt.requests.xhr[&o];
    if x.ready >= 3 {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    if x.synchronous && !rt.workers.dedicated() {
        return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
    }
    rt.requests.xhr.get_mut(&o).unwrap().response_type = value.to_string();
    Ok(JsVal::Undefined)
}

fn state(rt: &mut JsRuntime, t: JsVal) -> Result<&State, JsVal> {
    let o = receiver(rt, t)?;
    Ok(&rt.requests.xhr[&o])
}

pub(super) fn install(rt: &mut JsRuntime, proto: ObjId) {
    rt.native_getter(proto, "readyState", "get readyState", |rt, t, _| {
        Ok(JsVal::Number(state(rt, t)?.ready.into()))
    });
    rt.native_getter(proto, "status", "get status", |rt, t, _| {
        Ok(JsVal::Number(state(rt, t)?.response.status.into()))
    });
    rt.native_getter(proto, "statusText", "get statusText", |rt, t, _| {
        Ok(JsVal::str(&state(rt, t)?.response.reason))
    });
    rt.native_getter(proto, "responseURL", "get responseURL", |rt, t, _| {
        Ok(JsVal::str(&state(rt, t)?.response.url))
    });
    rt.native_getter(proto, "responseType", "get responseType", |rt, t, _| {
        Ok(JsVal::str(&state(rt, t)?.response_type))
    });
    let set = rt.alloc_native_fn("set responseType", set_type);
    rt.heap[set.0].constructible = false;
    rt.heap[proto.0].accessor("responseType", set, false, false);
    rt.native_getter(proto, "responseText", "get responseText", |rt, t, _| {
        get(rt, t, true)
    });
    rt.native_getter(proto, "response", "get response", |rt, t, _| {
        get(rt, t, false)
    });
    rt.native_getter(proto, "responseXML", "get responseXML", |rt, t, _| {
        let o = receiver(rt, t)?;
        let ty = rt.requests.xhr[&o].response_type.as_str();
        if !matches!(ty, "" | "document") {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        let allow_html = ty == "document";
        Ok(parse_document(rt, o, allow_html))
    });
}
