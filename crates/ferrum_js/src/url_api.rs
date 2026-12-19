//! URL, live search parameters, hyperlink components and ECMAScript URI
//! encoding. Each URL retains one URLSearchParams instance for its lifetime.
use crate::events::prototype;
use crate::pairs;
use crate::value::{JsString, JsVal, ObjId, ObjectKind};
use crate::vm::JsRuntime;
use crate::vm::as_text;
use ferrum_html::NodeId;
use ferrum_net::Url;

#[derive(Clone)]
pub struct WebUrl {
    pub(crate) parsed: Url,
    pub(crate) params: ObjId,
}
fn component(value: &Option<String>, prefix: char) -> String {
    value
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("{prefix}{s}"))
        .unwrap_or_default()
}
pub(crate) fn supported(name: &str) -> bool {
    matches!(
        name,
        "href"
            | "origin"
            | "protocol"
            | "hostname"
            | "host"
            | "port"
            | "pathname"
            | "search"
            | "hash"
            | "username"
            | "password"
    )
}
pub(crate) fn field(url: &Url, k: &str) -> JsVal {
    JsVal::str(match k {
        "href" => url.to_string(),
        "origin" => url.web_origin(),
        "username" => url.username().to_owned(),
        "password" => url.password().to_owned(),
        "protocol" => format!("{}:", url.scheme),
        "host" => url.host_header(),
        "hostname" => url.host.clone(),
        "port" if url.host_header() != url.host => {
            url.port.map(|p| p.to_string()).unwrap_or_default()
        }
        "pathname" => url.path.clone(),
        "search" => component(&url.query, '?'),
        "hash" => component(&url.fragment, '#'),
        _ => String::new(),
    })
}
pub(crate) fn get(url: &WebUrl, key: &str) -> Option<JsVal> {
    if key == "searchParams" {
        return Some(JsVal::Object(url.params));
    }
    supported(key).then(|| field(&url.parsed, key))
}
fn update(url: &mut Url, k: &str, s: &str) {
    url.set_component(k, s);
}
pub(crate) fn set(rt: &mut JsRuntime, o: ObjId, k: &str, v: &JsVal) -> Result<bool, JsVal> {
    if !supported(k) {
        return Ok(k == "searchParams");
    }
    let s = rt.val_to_string(v);
    let ObjectKind::WebUrl(url) = &mut rt.heap[o.0].kind else {
        return Ok(false);
    };
    if k == "href" {
        let Ok(parsed) = Url::parse_web(&s, None) else {
            return Err(rt.throw_str("TypeError: Invalid URL"));
        };
        url.parsed = parsed;
    }
    update(&mut url.parsed, k, &s);
    if matches!(k, "href" | "search") {
        let params = url.params;
        let raw = url.parsed.query.clone().unwrap_or_default();
        pairs::refresh_query(rt, params, &raw);
    }
    Ok(true)
}
pub(crate) fn location_target(rt: &mut JsRuntime, k: &str, v: &JsVal) -> Result<bool, JsVal> {
    if !supported(k) || k == "origin" {
        return Ok(false);
    }
    let s = rt.checked_text(v)?.to_string();
    let mut u = rt.base_url.clone();
    if k == "href" {
        crate::realms::navigate_location(rt, 0, s, false)?;
    } else {
        update(&mut u, k, &s);
        if k == "hash" {
            if u.fragment != rt.base_url.fragment {
                crate::realms::navigate_location_hash(rt, u)?;
            }
        } else if u != rt.base_url {
            crate::realms::navigate_location(rt, 0, u.to_string(), false)?;
        }
    }
    Ok(true)
}
fn hyperlink(rt: &JsRuntime, id: NodeId, k: &str) -> bool {
    k != "href"
        && supported(k)
        && rt
            .doc
            .as_element(id)
            .is_some_and(|e| matches!(e.tag_name.as_str(), "a" | "area"))
}
pub(crate) fn link_get(rt: &JsRuntime, id: NodeId, k: &str) -> Option<JsVal> {
    if !hyperlink(rt, id, k) {
        return None;
    }
    let base = rt.node_base_url(id);
    Some(
        rt.doc
            .get_attribute(id, "href")
            .and_then(|href| Url::parse_web(&href, Some(base)).ok())
            .map(|url| field(&url, k))
            .unwrap_or_else(|| JsVal::str(if k == "protocol" { ":" } else { "" })),
    )
}
pub(crate) fn link_set(rt: &mut JsRuntime, id: NodeId, k: &str, v: &JsVal) -> bool {
    if !hyperlink(rt, id, k) {
        return false;
    }
    let base = rt.node_base_url(id).clone();
    if let Some(href) = rt.doc.get_attribute(id, "href")
        && let Ok(mut url) = Url::parse_web(&href, Some(&base))
    {
        let value = rt.val_to_string(v);
        update(&mut url, k, &value);
        rt.doc.set_attribute(id, "href", &url.to_string());
        rt.dom_mutated = true;
    }
    true
}
fn parse(rt: &mut JsRuntime, args: &[JsVal]) -> Option<Url> {
    let text = rt.val_to_string(args.first()?);
    let base = match args.get(1) {
        Some(v) if !matches!(v, JsVal::Undefined) => {
            Some(Url::parse_web(&rt.val_to_string(v), None).ok()?)
        }
        _ => None,
    };
    Url::parse_web(&text, base.as_ref()).ok()
}
fn create(rt: &mut JsRuntime, parsed: Url) -> JsVal {
    let proto = prototype(rt, "URL").unwrap_or(rt.object_proto);
    let o = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    let params = pairs::linked_query(rt, o, parsed.query.as_deref().unwrap_or_default());
    rt.heap[o.0].kind = ObjectKind::WebUrl(Box::new(WebUrl { parsed, params }));
    JsVal::Object(o)
}
fn stringify(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::WebUrl(url) = &rt.heap[id.0].kind
    {
        Ok(JsVal::str(url.parsed.to_string()))
    } else {
        Err(rt.throw_str("TypeError: Illegal invocation"))
    }
}

const RESERVED: &[u8] = b";,/?:@&=+$#";
fn encode(rt: &mut JsRuntime, args: &[JsVal], full: bool) -> Result<JsVal, JsVal> {
    use std::fmt::Write;
    let s = as_text(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    if s.raw_units().is_some() {
        return Err(rt.throw_str("URIError: URI malformed"));
    }
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) || full && RESERVED.contains(&b) {
            out.push(b as char)
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        if out.len() > crate::value::MAX_CONCAT {
            return Err(rt.throw_str("RangeError: encoded URI exceeds size limit"));
        }
    }
    Ok(JsVal::str(out))
}
fn decode(rt: &mut JsRuntime, args: &[JsVal], full: bool) -> Result<JsVal, JsVal> {
    let s = as_text(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    if !s.contains('%') {
        return Ok(JsVal::Str(s));
    }
    let units = s.units().collect::<Vec<_>>();
    decode_units(&units, full)
        .map(JsVal::Str)
        .ok_or_else(|| rt.throw_str("URIError: URI malformed"))
}

/// Literal UTF-16 code units are copied exactly. Only contiguous escaped
/// octets go through the strict UTF-8 decoder.
fn decode_units(raw: &[u16], full: bool) -> Option<JsString> {
    let mut out = Vec::with_capacity(raw.len());
    let octet = |i: usize| {
        if *raw.get(i)? != 37 {
            return None;
        }
        let digit = |offset: usize| char::from_u32(*raw.get(offset)? as u32)?.to_digit(16);
        Some((digit(i + 1)? * 16 + digit(i + 2)?) as u8)
    };
    let mut i = 0;
    while i < raw.len() {
        if raw[i] != 37 {
            out.push(raw[i]);
            i += 1;
            continue;
        }
        let first = octet(i)?;
        if full && RESERVED.contains(&first) {
            out.extend_from_slice(&raw[i..i + 3]);
        } else if first.is_ascii() {
            out.push(first as u16)
        } else {
            let count = match first {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => return None,
            };
            let mut bytes = [first, 0, 0, 0];
            for byte in &mut bytes[1..count] {
                i += 3;
                *byte = octet(i)?;
            }
            out.extend(std::str::from_utf8(&bytes[..count]).ok()?.encode_utf16());
        }
        i += 3;
    }
    Some(JsString::from_units(&out))
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let proto = rt.alloc_plain_obj();
    let ctor = rt.alloc_native_fn("URL", |rt, _, args| {
        let url = parse(rt, args).ok_or_else(|| rt.throw_str("TypeError: Invalid URL"))?;
        Ok(create(rt, url))
    });
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("URL"));
    rt.dom_interfaces.insert("URL", proto);
    rt.set_native_method(proto, "toString", stringify);
    rt.set_native_method(proto, "toJSON", stringify);
    rt.set_native_method(ctor, "parse", |rt, _, args| {
        Ok(parse(rt, args)
            .map(|u| create(rt, u))
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(ctor, "canParse", |rt, _, args| {
        Ok(JsVal::Bool(parse(rt, args).is_some()))
    });
    rt.set_global("URL", JsVal::Object(ctor));
    crate::web_apis::idl::finish(rt, "URL", None, 1, "parse canParse", "");
}

// These are ECMAScript globals. Register them before the standard property
// descriptors are applied, independently of the URL Web API.
pub(crate) fn install_codecs(rt: &mut JsRuntime) {
    rt.set_global_fn("escape", legacy_escape);
    rt.set_global_fn("unescape", legacy_unescape);
    rt.set_global_fn("encodeURI", |rt, _, args| encode(rt, args, true));
    rt.set_global_fn("decodeURI", |rt, _, args| decode(rt, args, true));
    rt.set_global_fn("encodeURIComponent", |rt, _, args| encode(rt, args, false));
    rt.set_global_fn("decodeURIComponent", |rt, _, args| decode(rt, args, false));
}

// ECMA-262 Annex B legacy globals operate on UTF-16 code units, unlike
// encodeURIComponent, which percent-encodes UTF-8.
fn legacy_escape(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    use std::fmt::Write;
    let text = as_text(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    let mut out = String::with_capacity(text.len());
    for unit in text.units() {
        if unit < 128
            && ((unit as u8).is_ascii_alphanumeric() || b"@*_+-./".contains(&(unit as u8)))
        {
            out.push(unit as u8 as char);
        } else if unit < 256 {
            let _ = write!(out, "%{unit:02X}");
        } else {
            let _ = write!(out, "%u{unit:04X}");
        }
        if out.len() > 64 * 1024 * 1024 {
            return Err(rt.throw_str("RangeError: escaped string exceeds size limit"));
        }
    }
    Ok(JsVal::str(out))
}
fn legacy_unescape(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let text = as_text(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    if !text.contains('%') {
        return Ok(JsVal::Str(text));
    }
    let raw = text.units().collect::<Vec<_>>();
    let mut units = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == 37 {
            let (start, len) = if raw.get(i + 1) == Some(&(b'u' as u16)) {
                (i + 2, 4)
            } else {
                (i + 1, 2)
            };
            if let Some(digits) = raw.get(start..start + len)
                && let Some(n) = digits.iter().try_fold(0u16, |n, &c| {
                    Some((n << 4) + char::from_u32(c as u32)?.to_digit(16)? as u16)
                })
            {
                units.push(n);
                i = start + len;
                continue;
            }
        }
        units.push(raw[i]);
        i += 1;
    }
    Ok(JsVal::Str(JsString::from_units(&units)))
}
