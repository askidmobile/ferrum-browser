//! XMLHttpRequest state lives outside script-visible properties. A monotonically
//! increasing token prevents a late response from overwriting a reopened request.
mod attributes;
mod response;
use crate::events;
use crate::requests;
use crate::value::*;
use crate::vm::{JsRuntime, json_parse_str};
use ferrum_net::{
    Credentials, HttpRequest, HttpResponse, forbidden_request_header, is_valid_header_name,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct State {
    request: Option<HttpRequest>,
    synchronous: bool,
    id: u64,
    sending: bool,
    ready: u8,
    upload: Option<ObjId>,
    upload_pending: Option<usize>,
    timeout: u32,
    with_credentials: bool,
    response_type: String,
    response: response::Response,
    override_mime: Option<String>,
}

fn receiver(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(o) = this
        && rt.requests.xhr.contains_key(&o)
    {
        return Ok(o);
    }
    Err(rt.throw_str("TypeError: incompatible XMLHttpRequest receiver"))
}

impl State {
    pub(crate) fn edges(&self) -> impl Iterator<Item = ObjId> {
        let result = if let Some(JsVal::Object(o)) = &self.response.value {
            Some(*o)
        } else {
            None
        };
        let doc = if let Some(JsVal::Object(o)) = &self.response.document {
            Some(*o)
        } else {
            None
        };
        self.upload.into_iter().chain(result).chain(doc)
    }
    fn reset(&self, id: u64) -> Self {
        Self {
            id,
            upload: self.upload,
            timeout: self.timeout,
            with_credentials: self.with_credentials,
            response_type: self.response_type.clone(),
            override_mime: self.override_mime.clone(),
            ..Default::default()
        }
    }
}
fn emit_upload(rt: &mut JsRuntime, o: ObjId, id: u64, name: &str, loaded: usize, total: usize) {
    if current(rt, o, id)
        && let Some(upload) = rt.requests.xhr[&o].upload
    {
        emit(rt, upload, name, loaded, total as u64);
    }
}

pub(crate) fn uploaded(rt: &mut JsRuntime, o: ObjId, id: u64, n: usize) {
    if !current(rt, o, id) {
        return;
    }
    let Some(total) = rt.requests.xhr[&o].upload_pending else {
        return;
    };
    if n > total {
        return;
    }
    let final_chunk = n == total;
    if final_chunk {
        rt.requests.xhr.get_mut(&o).unwrap().upload_pending = None;
    }
    emit_upload(rt, o, id, "progress", n, total);
    if final_chunk {
        emit_upload(rt, o, id, "load", n, total);
        emit_upload(rt, o, id, "loadend", n, total);
    }
}

fn emit(rt: &mut JsRuntime, o: ObjId, name: &str, loaded: usize, total: u64) {
    let ev = events::progress(rt, name, loaded, total);
    events::dispatch(rt, o, ev);
}
fn clear_response(rt: &mut JsRuntime, o: ObjId) {
    rt.requests.xhr.get_mut(&o).unwrap().response = Default::default();
}
fn advance(rt: &mut JsRuntime, o: ObjId, state: u8) {
    rt.requests.xhr.get_mut(&o).unwrap().ready = state;
    let ev = events::create(rt, "readystatechange", true);
    events::dispatch(rt, o, ev);
}
fn current(rt: &JsRuntime, o: ObjId, id: u64) -> bool {
    rt.requests.xhr.get(&o).is_some_and(|x| x.id == id)
}

fn open(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let o = receiver(rt, this)?;
    let [m, u, ..] = args else {
        return Err(rt.throw_str("TypeError: method and URL required"));
    };
    let method = rt.checked_text(m)?.to_string();
    let upper = method.to_ascii_uppercase();
    let method = if matches!(
        upper.as_str(),
        "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT"
    ) {
        upper.clone()
    } else {
        method
    };
    if !is_valid_header_name(&method) {
        return Err(rt.throw_str("SyntaxError: invalid request method"));
    }
    if matches!(upper.as_str(), "CONNECT" | "TRACE" | "TRACK") {
        return Err(rt.throw_str("SecurityError: forbidden method"));
    }
    let raw = rt.checked_text(u)?.to_string();
    let mut url = rt
        .base_url
        .join(&raw)
        .map_err(|_| rt.throw_str("SyntaxError: invalid URL"))?;
    url.fragment = None;
    let synchronous = args
        .get(2)
        .is_some_and(|v| !matches!(v, JsVal::Undefined) && !v.to_bool());
    let mut req = HttpRequest::subresource_get(url, &rt.base_url);
    req.method = method;
    let x = &rt.requests.xhr[&o];
    if synchronous && !rt.workers.dedicated() && (!x.response_type.is_empty() || x.timeout != 0) {
        return Err(crate::web_apis::throw_dom_exception(
            rt,
            15,
            "InvalidAccessError",
        ));
    }
    let was_opened = x.ready == 1;
    let old = x.id;
    rt.requests.cancel(old, &mut rt.transfers);
    let id = rt.requests.next_id();
    let mut next = rt.requests.xhr[&o].reset(id);
    next.request = Some(req);
    next.synchronous = synchronous;
    rt.requests.xhr.insert(o, next);
    if was_opened {
        rt.requests.xhr.get_mut(&o).unwrap().ready = 1;
    } else {
        advance(rt, o, 1);
    }
    Ok(JsVal::Undefined)
}

fn send(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let o = receiver(rt, this.clone())?;
    let credentials = if rt.requests.xhr[&o].with_credentials {
        Credentials::Include
    } else {
        Credentials::SameOrigin
    };
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    let Some(mut req) = x.request.take() else {
        return Err(rt.throw_str("InvalidStateError: call open before send"));
    };
    let id = x.id;
    let sync = x.synchronous;
    x.sending = true;
    if !matches!(req.method.as_str(), "GET" | "HEAD")
        && let Some(body) = args.first()
    {
        if let Err(e) = attributes::set_body(rt, &mut req, body) {
            if current(rt, o, id)
                && let Some(x) = rt.requests.xhr.get_mut(&o)
            {
                x.sending = false;
                x.request = Some(req);
            }
            return Err(e);
        }
        if !current(rt, o, id) || !rt.requests.xhr[&o].sending {
            return Ok(JsVal::Undefined);
        }
    }
    if sync {
        let result = requests::sync(rt, req, credentials);
        if result.is_err() {
            let x = rt.requests.xhr.get_mut(&o).unwrap();
            x.sending = false;
            x.ready = 4;
            x.response = Default::default();
            return Err(crate::web_apis::throw_dom_exception(rt, 19, "NetworkError"));
        }
        finish(rt, o, id, result, false);
    } else {
        // The listener flag is captured once, before any loadstart handler
        // can attach late listeners or reopen the request.
        let upload = rt.requests.xhr[&o].upload;
        let size = req
            .body
            .as_ref()
            .map(Vec::len)
            .filter(|_| upload.is_some_and(|id| rt.events.observes_any(id)));
        rt.requests.xhr.get_mut(&o).unwrap().upload_pending = size;
        req.track_upload = size.is_some();
        emit(rt, o, "loadstart", 0, 0);
        if let Some(n) = size {
            emit_upload(rt, o, id, "loadstart", 0, n)
        }
        if current(rt, o, id) && rt.requests.xhr[&o].sending {
            let timeout = rt.requests.xhr[&o].timeout;
            if let Err(e) = requests::enqueue(
                rt,
                id,
                o,
                req,
                credentials,
                Some(timeout),
                None,
                requests::TransferKind::Xhr,
            ) {
                finish(rt, o, id, Err(e), false);
            }
        }
    }
    Ok(JsVal::Undefined)
}
fn fail(rt: &mut JsRuntime, o: ObjId, id: u64, kind: &str) {
    rt.requests.xhr.get_mut(&o).unwrap().sending = false;
    clear_response(rt, o);
    let pending = rt
        .requests
        .xhr
        .get_mut(&o)
        .unwrap()
        .upload_pending
        .take()
        .is_some();
    advance(rt, o, 4);
    if pending {
        emit_upload(rt, o, id, kind, 0, 0);
        emit_upload(rt, o, id, "loadend", 0, 0);
    }
    if current(rt, o, id) {
        emit(rt, o, kind, 0, 0);
    }
    if current(rt, o, id) {
        emit(rt, o, "loadend", 0, 0);
    }
}
pub(crate) fn headers(rt: &mut JsRuntime, o: ObjId, id: u64, resp: &mut HttpResponse) {
    if !current(rt, o, id) || !rt.requests.xhr[&o].sending {
        return;
    }
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    let r = &mut x.response;
    r.status = resp.status;
    r.reason = std::mem::take(&mut resp.reason);
    resp.final_url.fragment = None;
    r.url = resp.final_url.to_string();
    r.mime = resp.content_type().unwrap_or_default().to_owned();
    r.total = resp
        .header("content-length")
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    for (key, value) in std::mem::take(&mut resp.headers) {
        let k = key.to_ascii_lowercase();
        if let Some((_, v)) = r.headers.iter_mut().find(|(name, _)| *name == k) {
            v.push_str(", ");
            v.push_str(&value);
        } else {
            r.headers.push((k, value));
        }
    }
    r.headers.sort_by(|a, b| a.0.cmp(&b.0));
    if !x.synchronous {
        advance(rt, o, 2)
    }
}

pub(crate) fn append(rt: &mut JsRuntime, o: ObjId, id: u64, mut bytes: Vec<u8>) {
    if !current(rt, o, id) || !rt.requests.xhr[&o].sending || bytes.is_empty() {
        return;
    }
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    let r = &mut x.response;
    r.value = None;
    if r.data.is_empty() {
        r.data = bytes
    } else {
        r.data.append(&mut bytes)
    }
    if x.synchronous
        || r.last
            .is_some_and(|t| t.elapsed() < Duration::from_millis(50))
    {
        return;
    }
    r.last = Some(Instant::now());
    r.reported = r.data.len();
    let (size, total) = (r.reported, r.total);
    advance(rt, o, 3);
    if current(rt, o, id) {
        emit(rt, o, "progress", size, total)
    }
}

pub(crate) fn finish(
    rt: &mut JsRuntime,
    o: ObjId,
    id: u64,
    result: Result<HttpResponse, String>,
    timeout: bool,
) {
    if !current(rt, o, id) || !rt.requests.xhr[&o].sending {
        return;
    }
    let Ok(mut resp) = result else {
        fail(rt, o, id, if timeout { "timeout" } else { "error" });
        return;
    };
    if rt.requests.xhr[&o].ready < 2 {
        headers(rt, o, id, &mut resp);
        append(rt, o, id, resp.body);
    }
    if !current(rt, o, id) {
        return;
    }
    let x = &rt.requests.xhr[&o];
    let (size, total) = (x.response.data.len(), x.response.total);
    if !x.synchronous && (size == 0 || size != x.response.reported) {
        emit(rt, o, "progress", size, total);
        if !current(rt, o, id) {
            return;
        }
    }
    let x = rt.requests.xhr.get_mut(&o).unwrap();
    x.sending = false;
    // Finish an incomplete final code point using replacement semantics.
    x.response.value = None;
    x.response.document = None;
    advance(rt, o, 4);
    if current(rt, o, id) {
        emit(rt, o, "load", size, total)
    }
    if current(rt, o, id) {
        emit(rt, o, "loadend", size, total)
    }
}

pub(crate) fn abort_for_stop(rt: &mut JsRuntime, o: ObjId, expected_id: u64, realm: u16) {
    if !current(rt, o, expected_id) {
        rt.requests.cancel(expected_id, &mut rt.transfers);
        return;
    }
    let was_sending = rt.requests.xhr[&o].sending;
    rt.requests.cancel(expected_id, &mut rt.transfers);
    let next_id = rt.requests.next_id();
    if let Some(x) = rt.requests.xhr.get_mut(&o) {
        x.id = next_id;
        x.request = None;
        if !was_sending {
            x.ready = 0;
            return;
        }
    } else {
        return;
    }
    if realm == 0 || rt.realms.is_active(realm) {
        rt.with_realm(realm, |rt| {
            fail(rt, o, next_id, "abort");
            if current(rt, o, next_id) {
                clear_response(rt, o);
                if let Some(x) = rt.requests.xhr.get_mut(&o) {
                    x.ready = 0;
                }
            }
        });
        rt.drain_microtasks_reclaiming();
    } else if let Some(x) = rt.requests.xhr.get_mut(&o) {
        x.sending = false;
        x.upload_pending = None;
        x.response = Default::default();
        x.ready = 0;
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let (ctor, proto) = attributes::install(rt);
    response::install(rt, proto);
    rt.set_native_method(proto, "open", open);
    rt.set_native_method(proto, "send", send);
    rt.set_native_method(proto, "abort", |rt, this, _| {
        let o = receiver(rt, this)?;
        let x = &rt.requests.xhr[&o];
        if !x.sending && x.ready != 4 {
            return Ok(JsVal::Undefined);
        }
        let was_sending = x.sending;
        let old = x.id;
        rt.requests.cancel(old, &mut rt.transfers);
        let id = rt.requests.next_id();
        let x = rt.requests.xhr.get_mut(&o).unwrap();
        x.id = id;
        x.request = None;
        if was_sending {
            fail(rt, o, id, "abort");
        }
        if current(rt, o, id) {
            clear_response(rt, o);
            rt.requests.xhr.get_mut(&o).unwrap().ready = 0;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "setRequestHeader", |rt, this, args| {
        let o = receiver(rt, this)?;
        let [k, v, ..] = args else {
            return Err(rt.throw_str("TypeError: missing header"));
        };
        let k = rt.checked_text(k)?.to_string();
        let value = rt.checked_text(v)?;
        if k.chars().chain(value.chars()).any(|c| c as u32 > 255) {
            return Err(rt.throw_str("TypeError: Expected ByteString header"));
        }
        let v = value.trim_matches([' ', '\t', '\r', '\n']);
        if !is_valid_header_name(&k) || v.contains(['\r', '\n', '\x00']) {
            return Err(crate::web_apis::throw_dom_exception(rt, 12, "SyntaxError"));
        }
        let Some(req) = &mut rt.requests.xhr.get_mut(&o).unwrap().request else {
            return Err(rt.throw_str("InvalidStateError"));
        };
        if !forbidden_request_header(&k, v) {
            if let Some((_, s)) = req
                .headers
                .iter_mut()
                .find(|(n, _)| n.eq_ignore_ascii_case(&k))
            {
                s.push_str(", ");
                s.push_str(v);
            } else {
                req.headers.push((k, v.into()));
            }
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "overrideMimeType", |rt, this, args| {
        let o = receiver(rt, this)?;
        let Some(arg) = args.first() else {
            return Err(rt.throw_str("TypeError: expected a MIME type"));
        };
        let mime = rt.checked_text(arg)?;
        if rt.requests.xhr[&o].ready >= 3 {
            return Err(crate::web_apis::throw_dom_exception(
                rt,
                11,
                "InvalidStateError",
            ));
        }
        rt.requests.xhr.get_mut(&o).unwrap().override_mime = Some(mime.to_string());
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "getResponseHeader", |rt, this, args| {
        let o = receiver(rt, this)?;
        let Some(name) = args.first() else {
            return Err(rt.throw_str("TypeError: missing header name"));
        };
        let name = rt.checked_text(name)?;
        if name.chars().any(|c| c as u32 > 255) {
            return Err(rt.throw_str("TypeError: expected ByteString header name"));
        }
        Ok(rt.requests.xhr[&o]
            .response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&name))
            .map(|(_, v)| JsVal::str(v))
            .unwrap_or(JsVal::Null))
    });
    rt.set_native_method(proto, "getAllResponseHeaders", |rt, this, _| {
        let o = receiver(rt, this)?;
        Ok(JsVal::str(
            rt.requests.xhr[&o]
                .response
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}\r\n"))
                .collect::<String>(),
        ))
    });
    for (i, name) in ["UNSENT", "OPENED", "HEADERS_RECEIVED", "LOADING", "DONE"]
        .iter()
        .enumerate()
    {
        for obj in [proto, ctor] {
            rt.set_prop_raw(obj, name, JsVal::Number(i as f64));
            let slot = rt.heap[obj.0].props.get_mut(*name).unwrap();
            slot.writable = false;
            slot.configurable = false;
        }
    }
    crate::web_apis::idl::finish(
        rt,
        "XMLHttpRequest",
        Some("XMLHttpRequestEventTarget"),
        0,
        "getResponseHeader overrideMimeType",
        "open setRequestHeader",
    );
}
