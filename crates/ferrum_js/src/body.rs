//! Request and Response internal slots. A page cannot replace the actual
//! HTTP target, guard or payload via expando properties.
use crate::{
    JsRuntime, JsVal, ObjId, blob, byte_stream, events,
    pairs::{self, Guard},
    requests, streams,
    value::{NativeFn, ObjectKind},
};
use ferrum_net::{Credentials, HttpRequest, HttpResponse, RedirectMode, Url};
use std::rc::Rc;
type ResultVal = Result<JsVal, JsVal>;
pub(crate) mod cache;

#[derive(Clone)]
enum Kind {
    Request {
        req: HttpRequest,
        credentials: Credentials,
        signal: ObjId,
    },
    Response {
        status: u16,
        reason: String,
        url: String,
        redirected: bool,
        ty: &'static str,
    },
}
#[derive(Clone)]
pub struct Body {
    kind: Kind,
    headers: ObjId,
    stream: Option<ObjId>,
}
impl Body {
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        let signal = if let Kind::Request { signal, .. } = self.kind {
            Some(signal)
        } else {
            None
        };
        std::iter::once(self.headers)
            .chain(self.stream)
            .chain(signal)
    }
    pub(crate) fn name(&self) -> &'static str {
        if matches!(self.kind, Kind::Request { .. }) {
            "Request"
        } else {
            "Response"
        }
    }
    pub(crate) fn get(&self, rt: &JsRuntime, key: &str) -> Option<JsVal> {
        let v = match key {
            "headers" => JsVal::Object(self.headers),
            "body" => self.stream.map(JsVal::Object).unwrap_or(JsVal::Null),
            "bodyUsed" => JsVal::Bool(self.stream.is_some_and(|o| byte_stream::used(rt, o))),
            _ => match &self.kind {
                Kind::Request {
                    req,
                    credentials,
                    signal,
                } => match key {
                    "url" => JsVal::str(req.url.to_string()),
                    "method" => JsVal::str(&req.method),
                    "keepalive" => JsVal::Bool(req.keepalive),
                    "duplex" => JsVal::str("half"),
                    "signal" => JsVal::Object(*signal),
                    "credentials" => JsVal::str(match credentials {
                        Credentials::Omit => "omit",
                        Credentials::SameOrigin => "same-origin",
                        Credentials::Include => "include",
                    }),
                    "mode" => JsVal::str(if req.same_origin_only {
                        "same-origin"
                    } else if req.no_cors {
                        "no-cors"
                    } else {
                        "cors"
                    }),
                    "redirect" => JsVal::str(match req.redirect {
                        RedirectMode::Follow => "follow",
                        RedirectMode::Manual => "manual",
                        RedirectMode::Error => "error",
                    }),
                    "destination" => JsVal::str(""),
                    "isReloadNavigation" | "isHistoryNavigation" => JsVal::Bool(false),
                    "referrerPolicy" => JsVal::str(req.referrer_policy.map_or("", |p| p.as_str())),
                    "integrity" => JsVal::str(&req.integrity),
                    "cache" => JsVal::str(req.cache_mode.as_str()),
                    "referrer" => JsVal::str(
                        if req.referrer_policy == Some(ferrum_net::ReferrerPolicy::NoReferrer) {
                            ""
                        } else {
                            "about:client"
                        },
                    ),
                    _ => return None,
                },
                Kind::Response {
                    status,
                    reason,
                    url,
                    redirected,
                    ty,
                } => match key {
                    "ok" => JsVal::Bool((200..300).contains(status)),
                    "url" => JsVal::str(url),
                    "type" => JsVal::str(*ty),
                    "status" => JsVal::Number(f64::from(*status)),
                    "statusText" => JsVal::str(reason),
                    "redirected" => JsVal::Bool(*redirected),
                    _ => return None,
                },
            },
        };
        Some(v)
    }
    fn allocate(self, rt: &mut JsRuntime) -> JsVal {
        let proto = rt.dom_interfaces[self.name()];
        JsVal::Object(rt.alloc_obj(Some(proto), ObjectKind::Body(Box::new(self))))
    }
}
fn receiver(rt: &JsRuntime, this: &JsVal) -> Option<Body> {
    if let &JsVal::Object(o) = this
        && let ObjectKind::Body(b) = &rt.heap[o.0].kind
    {
        Some((**b).clone())
    } else {
        None
    }
}
fn header_list(rt: &JsRuntime, o: ObjId) -> Vec<(String, String)> {
    if let ObjectKind::Pairs(p) = &rt.heap[o.0].kind {
        p.string_pairs()
    } else {
        Vec::new()
    }
}
/// Use the Response's internal status, headers and stream. Expando
/// properties, including a forged ok or arrayBuffer, cannot change it.
pub(crate) fn wasm_stream(rt: &mut JsRuntime, response: &JsVal) -> Result<Option<ObjId>, JsVal> {
    let Some(body) = receiver(rt, response) else {
        return Err(rt.throw_str("TypeError: expected a WebAssembly Response"));
    };
    if !matches!(body.kind,Kind::Response{status:200..=299,ty,..} if !matches!(ty,"opaque"|"opaqueredirect"|"error"))
    {
        return Err(rt.throw_str("TypeError: invalid response for WebAssembly"));
    }
    let headers = header_list(rt, body.headers);
    let mut types = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if !types
        .next()
        .is_some_and(|(_, v)| v.trim().eq_ignore_ascii_case("application/wasm"))
        || types.next().is_some()
    {
        return Err(rt.throw_str("TypeError: expected application/wasm"));
    }
    Ok(body.stream)
}
fn clone_body(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let receiver_realm = match &this {
        JsVal::Object(o) => rt.heap[o.0].realm,
        _ => rt.realms.current,
    };
    let mut b = receiver(rt, &this)
        .ok_or_else(|| rt.throw_str("TypeError: Expected a Request or Response"))?;
    rt.with_realm(receiver_realm, |rt| {
        if let Some(id) = b.stream {
            if byte_stream::buffered(rt, id) {
                let data = byte_stream::data(rt, id, false)?;
                b.stream = Some(byte_stream::make(rt, data));
            } else {
                let (first, second) = streams::split(rt, id)?;
                if let JsVal::Object(o) = this
                    && let ObjectKind::Body(original) = &mut rt.heap[o.0].kind
                {
                    original.stream = Some(first)
                }
                b.stream = Some(second);
            }
        }
        if let Kind::Request { signal, .. } = &mut b.kind {
            *signal = events::follow_signal(rt, Some(*signal))?;
        }
        if let ObjectKind::Pairs(list) = &rt.heap[b.headers.0].kind {
            b.headers = pairs::new(rt, list.kind, list.list.clone());
        }
        Ok(b.allocate(rt))
    })
}
pub(crate) fn convert(rt: &mut JsRuntime, how: &str, mime: &str, data: Vec<u8>) -> ResultVal {
    Ok(match how {
        "text" => JsVal::str(blob::text(&data)),
        "json" => return crate::vm::json_parse_str(rt, &blob::text(&data)),
        "bytes" => blob::uint8(rt, data),
        "blob" => blob::Blob::new(data, mime).into_value(rt),
        "formData" => return crate::multipart::form_data(rt, mime, &data),
        _ => blob::buffer(rt, data),
    })
}
fn read(rt: &mut JsRuntime, this: JsVal, how: &'static str) -> ResultVal {
    let receiver_realm = match &this {
        JsVal::Object(o) => rt.heap[o.0].realm,
        _ => rt.realms.current,
    };
    let result = (|| {
        let b =
            receiver(rt, &this).ok_or_else(|| rt.throw_str("TypeError: Invalid body receiver"))?;
        let mime = header_list(rt, b.headers)
            .into_iter()
            .find_map(|(k, v)| (k == "content-type").then_some(v))
            .unwrap_or_default();
        let data = if let Some(id) = b.stream {
            if !byte_stream::buffered(rt, id) {
                return streams::consume(rt, id, streams::Target::Body(how, mime, receiver_realm));
            }
            Rc::unwrap_or_clone(byte_stream::data(rt, id, true)?)
        } else {
            Vec::new()
        };
        let data = if how == "json" {
            match crate::vm::async_json::submit(rt, receiver_realm, None, data) {
                Ok(promise) => return Ok(JsVal::Object(promise)),
                Err(bytes) => bytes,
            }
        } else { data };
        let result = rt.with_realm(receiver_realm, |rt| convert(rt, how, &mime, data));
        blob::promise(rt, result)
    })();
    match result {
        Ok(value) => Ok(value),
        Err(e) => blob::promise(rt, Err(e)),
    }
}
fn request(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let (mut req, credentials, source, supplied) = requests::prepare_fetch(rt, args, true)?;
    let signal = events::follow_signal(rt, source)?;
    let guard = if req.no_cors {
        Guard::NoCors
    } else {
        Guard::Request
    };
    let headers = pairs::headers(rt, &req.headers, guard);
    req.headers.clear();
    let stream = supplied.or_else(|| {
        req.body
            .take()
            .map(|bytes| byte_stream::make(rt, Rc::new(bytes)))
    });
    Ok(Body {
        kind: Kind::Request {
            req,
            credentials,
            signal,
        },
        headers,
        stream,
    }
    .allocate(rt))
}
pub(crate) fn request_input(
    rt: &JsRuntime,
    this: &JsVal,
) -> Option<(HttpRequest, Credentials, ObjId, Option<ObjId>)> {
    let b = receiver(rt, this)?;
    let Kind::Request {
        mut req,
        credentials,
        signal,
    } = b.kind
    else {
        return None;
    };
    req.headers = header_list(rt, b.headers);
    Some((req, credentials, signal, b.stream))
}
fn response(rt: &mut JsRuntime, body: &JsVal, init: Option<&JsVal>, json: bool) -> ResultVal {
    let mut status = 200;
    let mut reason = String::new();
    let mut list = Vec::new();
    if let Some(opts @ JsVal::Object(_)) = init {
        let n = rt.get_prop(opts, "status")?;
        if !matches!(n, JsVal::Undefined) {
            status = n.to_u32() as u16;
        }
        let text = rt.get_prop(opts, "statusText")?;
        if !matches!(text, JsVal::Undefined) {
            reason = rt.val_to_string(&text);
        }
        let h = rt.get_prop(opts, "headers")?;
        list = pairs::init_headers(rt, &h, Guard::Response)?;
    }
    if !(200..=599).contains(&status) {
        return Err(rt.throw_str("RangeError: Invalid response status"));
    }
    if !ferrum_net::is_valid_reason_phrase(&reason) || reason.chars().any(|c| c as u32 > 255) {
        return Err(rt.throw_str("TypeError: Invalid status text"));
    }
    let stream = if json || !body.is_nullish() {
        if matches!(status, 204 | 205 | 304) {
            return Err(rt.throw_str("TypeError: Body not allowed for this status"));
        }
        if !json && let Some(id) = streams::extract(rt, body)? {
            Some(id)
        } else {
            let (ty, data) = if json {
                let JsVal::Str(s) =
                    crate::vm::json_stringify(rt, JsVal::Undefined, std::slice::from_ref(body))?
                else {
                    return Err(rt.throw_str("TypeError: Value cannot be serialized to JSON"));
                };
                ("application/json".to_owned(), s.as_bytes().to_vec())
            } else {
                requests::encode_body(rt, body)?
            };
            if !ty.is_empty()
                && !list
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                list.push(("content-type".into(), ty));
            }
            Some(byte_stream::make(rt, Rc::new(data)))
        }
    } else {
        None
    };
    let headers = pairs::headers(rt, &list, Guard::Response);
    Ok(Body {
        kind: Kind::Response {
            status,
            reason,
            url: String::new(),
            redirected: false,
            ty: "default",
        },
        headers,
        stream,
    }
    .allocate(rt))
}
pub(crate) fn received(
    rt: &mut JsRuntime,
    mut resp: HttpResponse,
    initial: &str,
    method: &str,
    incoming: Option<ObjId>,
) -> JsVal {
    let status = resp.status;
    let headers = pairs::headers(rt, &resp.headers, Guard::Immutable);
    let ty = if status == 0 {
        if resp.reason == "opaqueredirect" {
            "opaqueredirect"
        } else {
            "opaque"
        }
    } else if rt.base_url.same_origin(&resp.final_url)
        || matches!(resp.final_url.scheme.as_str(), "data" | "blob")
    {
        "basic"
    } else {
        "cors"
    };
    resp.final_url.fragment = None;
    let url = if ty == "opaque" {
        String::new()
    } else {
        resp.final_url.to_string()
    };
    let redirected = status != 0 && initial.split('#').next().unwrap_or_default() != url;
    let reason = if status == 0 {
        String::new()
    } else {
        resp.reason
    };
    let stream = if matches!(status, 0 | 101 | 103 | 204 | 205 | 304) || method == "HEAD" {
        None
    } else {
        incoming.or_else(||Some(byte_stream::make(rt, Rc::new(resp.body))))
    };
    Body {
        kind: Kind::Response {
            status,
            reason,
            url,
            redirected,
            ty,
        },
        headers,
        stream,
    }
    .allocate(rt)
}
fn redirect(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: Missing URL"));
    };
    let value = rt.val_to_string(value);
    let url: Url = rt
        .document_base_url
        .join(&value)
        .map_err(|_| rt.throw_str("TypeError: Invalid redirect URL"))?;
    let status = args
        .get(1)
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map_or(302, |v| v.to_u32() as u16);
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(rt.throw_str("RangeError: Invalid redirect status"));
    }
    let headers = pairs::headers(
        rt,
        &[("location".into(), url.to_string())],
        Guard::Immutable,
    );
    Ok(Body {
        kind: Kind::Response {
            status,
            reason: String::new(),
            url: String::new(),
            redirected: false,
            ty: "default",
        },
        headers,
        stream: None,
    }
    .allocate(rt))
}
fn error(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultVal {
    let headers = pairs::headers(rt, &[], Guard::Immutable);
    Ok(Body {
        kind: Kind::Response {
            status: 0,
            reason: String::new(),
            url: String::new(),
            redirected: false,
            ty: "error",
        },
        headers,
        stream: None,
    }
    .allocate(rt))
}
fn interface(rt: &mut JsRuntime, name: &'static str, make: NativeFn) -> ObjId {
    let (ctor, proto) = crate::channels::interface(rt, name, make, false);
    macro_rules! attrs {
        ($brand:literal,$($prop:literal),+) => {$(
            rt.native_getter(proto,$prop,concat!("get ",$prop),|rt,t,_|{
                if let JsVal::Object(id)=t
                    &&let ObjectKind::Body(b)=&rt.heap[id.0].kind
                    && (b.name()==$brand||$brand=="Body")
                    &&let Some(v)=b.get(rt,$prop) {return Ok(v)}
                Err(rt.throw_str("TypeError: Invalid body receiver"))
            });
        )+}
    }
    attrs!("Body", "body", "bodyUsed", "headers", "url");
    if name == "Request" {
        attrs!(
            "Request",
            "method",
            "duplex",
            "keepalive",
            "signal",
            "credentials",
            "mode",
            "redirect",
            "destination",
            "referrer",
            "referrerPolicy",
            "cache",
            "integrity",
            "isReloadNavigation",
            "isHistoryNavigation"
        );
    } else {
        attrs!(
            "Response",
            "ok",
            "type",
            "status",
            "statusText",
            "redirected"
        );
    }
    rt.set_native_method(proto, "clone", clone_body);
    rt.set_native_method(proto, "text", |rt, this, _| read(rt, this, "text"));
    rt.set_native_method(proto, "json", |rt, this, _| read(rt, this, "json"));
    rt.set_native_method(proto, "formData", |rt, this, _| read(rt, this, "formData"));
    rt.set_native_method(proto, "blob", |rt, this, _| read(rt, this, "blob"));
    rt.set_native_method(proto, "bytes", |rt, this, _| read(rt, this, "bytes"));
    rt.set_native_method(proto, "arrayBuffer", |rt, this, _| {
        read(rt, this, "arrayBuffer")
    });
    crate::web_apis::idl::finish(rt, name, None, u8::from(name == "Request"), "", "");
    ctor
}
pub(crate) fn install(rt: &mut JsRuntime) {
    interface(rt, "Request", request);
    let ctor = interface(rt, "Response", |rt, _, args| {
        response(rt, args.first().unwrap_or(&JsVal::Null), args.get(1), false)
    });
    rt.set_native_method(ctor, "json", |rt, _, args| {
        response(
            rt,
            args.first().unwrap_or(&JsVal::Undefined),
            args.get(1),
            true,
        )
    });
    rt.set_native_method(ctor, "error", error);
    rt.set_native_method(ctor, "redirect", redirect);
}
