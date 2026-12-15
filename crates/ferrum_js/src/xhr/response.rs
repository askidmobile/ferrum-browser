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

/// Basic XML well-formedness check: requires a single balanced root element
/// and properly terminated comments/PI/CDATA sections.
fn is_well_formed_xml(src: &str) -> bool {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<&str> = Vec::new();
    let mut root_count = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            if stack.is_empty()
                && bytes[start..i]
                    .iter()
                    .any(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            {
                return false;
            }
            continue;
        }
        if src[i..].starts_with("<!--") {
            let Some(end) = src[i + 4..].find("-->") else {
                return false;
            };
            i += 4 + end + 3;
            continue;
        }
        if src[i..].starts_with("<![CDATA[") {
            if stack.is_empty() {
                return false;
            }
            let Some(end) = src[i + 9..].find("]]>") else {
                return false;
            };
            i += 9 + end + 3;
            continue;
        }
        if src[i..].starts_with("<?") {
            let Some(end) = src[i + 2..].find("?>") else {
                return false;
            };
            i += 2 + end + 2;
            continue;
        }
        if src[i..].starts_with("<!DOCTYPE") || src[i..].starts_with("<!doctype") {
            let Some(end) = src[i + 9..].find('>') else {
                return false;
            };
            i += 9 + end + 1;
            continue;
        }
        if src[i..].starts_with("</") {
            let start = i + 2;
            let Some(rel_end) = src[start..].find('>') else {
                return false;
            };
            let name = src[start..start + rel_end].trim();
            if name.is_empty() || stack.pop() != Some(name) {
                return false;
            }
            i = start + rel_end + 1;
            continue;
        }
        // Start or self-closing tag
        let start = i + 1;
        let mut j = start;
        while j < bytes.len()
            && !matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')
        {
            j += 1;
        }
        let name = &src[start..j];
        if name.is_empty()
            || !name
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_' || *b == b':' || *b >= 0x80)
        {
            return false;
        }
        // Scan to closing '>' respecting quoted attribute values
        let mut quote = 0u8;
        let mut k = j;
        while k < bytes.len() {
            let b = bytes[k];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'"' || b == b'\'' {
                quote = b;
            } else if b == b'<' {
                return false;
            } else if b == b'>' {
                break;
            }
            k += 1;
        }
        if k >= bytes.len() || quote != 0 {
            return false;
        }
        let self_closing = k > start && bytes[k - 1] == b'/';
        if stack.is_empty() {
            root_count += 1;
            if root_count > 1 {
                return false;
            }
        }
        if !self_closing {
            stack.push(name);
        }
        i = k + 1;
    }
    root_count == 1 && stack.is_empty()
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
    if is_xml && !is_well_formed_xml(&text) {
        rt.requests.xhr.get_mut(&o).unwrap().response.document = Some(JsVal::Null);
        return JsVal::Null;
    }
    let parsed = ferrum_html::parser::parse_inert_html(&text);
    let sub_doc = rt.doc.alloc_node(NodeKind::Document);
    for c in parsed.children(parsed.root()) {
        let imp = rt.doc.import_subtree(&parsed, c);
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
