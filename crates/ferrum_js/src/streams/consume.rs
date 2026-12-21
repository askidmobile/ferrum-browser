//! Consumers of a user-provided body stream. These reads never invoke
//! patched JS reader methods, and no partial cache entry or upload escapes
//! when a later chunk errors. Network upload bytes are bounded by IPC.
use super::*;
use crate::{body, indexed, requests, value::TypedKind};
use ferrum_net::{Credentials, HttpRequest};
const MAX_BODY: usize = 64 * 1024 * 1024;
const MAX_TOTAL: usize = 128 * 1024 * 1024;
pub(crate) enum Target {
    Body(&'static str, String, u16),
    Wasm(Option<JsVal>),
    Upload(
        Box<HttpRequest>,
        Credentials,
        Option<ObjId>,
        ferrum_net::Url,
        Option<ferrum_net::CspPolicy>,
    ),
    Cache(ObjId, Box<(body::cache::Key, body::cache::Reply)>),
    Bytes(
        std::rc::Rc<std::cell::Cell<Option<Vec<u8>>>>,
        Option<ObjId>,
    ),
}
impl Target {
    fn signal(&self) -> Option<ObjId> {
        match self {
            Target::Upload(_, _, signal, _, _) | Target::Bytes(_, signal) => *signal,
            _ => None,
        }
    }
}
pub(super) struct Job {
    reader: ObjId,
    target: Target,
    promise: ObjId,
    data: Vec<u8>,
}
impl Job {
    pub(super) fn target_realm(&self) -> Option<u16> {
        match self.target {
            Target::Body(_, _, realm) if realm != 0 => Some(realm),
            _ => None,
        }
    }
    pub(super) fn edges(&self, visit: &mut dyn FnMut(ObjId)) {
        visit(self.reader);
        visit(self.promise);
        if let Some(s) = self.target.signal() {
            visit(s)
        }
        if let Target::Wasm(Some(JsVal::Object(id))) = &self.target {
            visit(*id)
        }
        if let Target::Cache(id, _) = &self.target {
            visit(*id)
        }
    }
    fn complete(self, rt: &mut JsRuntime) {
        let value = match self.target {
            Target::Wasm(imports) => crate::vm::wasm::finish_bytes(rt, &self.data, imports),
            Target::Body(mode, mime, realm) => {
                let data = if mode == "json" {
                    match crate::vm::async_json::submit(rt, realm, Some(self.promise), self.data) {
                        Ok(_) => return,
                        Err(bytes) => bytes,
                    }
                } else { self.data };
                rt.with_realm(realm, |rt| body::convert(rt, mode, &mime, data))
            }
            Target::Upload(mut req, credentials, signal, origin, csp) => {
                req.body = Some(self.data);
                let realm = rt.heap[self.promise.0].realm;
                let network = rt.with_realm(realm, |rt| {
                    requests::submit_with_snapshot(
                        rt,
                        Ok((*req, credentials, signal)),
                        Some((origin, csp)),
                    )
                });
                return react_to(rt, network, self.promise, Step::Upload);
            }
            Target::Cache(id, entry) => indexed::cache::put_bytes(rt, id, *entry, self.data),
            Target::Bytes(slot, _) => {
                slot.set(Some(self.data));
                Ok(JsVal::Undefined)
            }
        };
        settle(rt, self.promise, value)
    }
}
pub(crate) fn consume(rt: &mut JsRuntime, id: ObjId, target: Target) -> ResultVal {
    if rt.streams.consumers.len() >= 128 || byte_stream::used(rt, id) {
        return Err(illegal(rt));
    }
    let signal = target.signal();
    let reader = readable::acquire_internal(rt, id)?;
    let promise = pending(rt);
    let task = rt.alloc_obj(None, ObjectKind::Stream);
    rt.streams.consumers.insert(
        task,
        Job {
            reader,
            promise,
            target,
            data: Vec::new(),
        },
    );
    if let Some(e) = signal.and_then(|s| events::reason(rt, s)) {
        abort(rt, task, e)
    } else {
        next(rt, task)
    }
    Ok(JsVal::Object(promise))
}
fn next(rt: &mut JsRuntime, id: ObjId) {
    let reader = rt.streams.consumers[&id].reader;
    let result = readable::read(rt, reader);
    await_result(rt, result, id, Step::BodyChunk)
}
fn abort(rt: &mut JsRuntime, id: ObjId, e: JsVal) {
    if let Some(job) = rt.streams.consumers.remove(&id) {
        settle(rt, job.promise, Err(e.clone()));
        let _ = readable::cancel(rt, job.reader, e, true);
    }
}
pub(super) fn aborted(rt: &mut JsRuntime, signal: ObjId, e: JsVal) {
    let ids = rt
        .streams
        .consumers
        .iter()
        .filter(|(_, j)| j.target.signal() == Some(signal))
        .map(|(&o, _)| o)
        .collect::<Vec<_>>();
    for id in ids {
        abort(rt, id, e.clone())
    }
}
pub(super) fn react(rt: &mut JsRuntime, id: ObjId, result: ResultVal) {
    let Some(job) = rt.streams.consumers.get(&id) else {
        return;
    };
    let Ok(JsVal::Object(pair)) = result else {
        let e = result.err().unwrap_or_else(|| illegal(rt));
        return abort(rt, id, e);
    };
    if rt.heap[pair.0].props["done"].value.to_bool() {
        let job = rt.streams.consumers.remove(&id).unwrap();
        return job.complete(rt);
    }
    let data = match rt.heap[pair.0].props["value"].value {
        JsVal::Object(o) => rt.typed_info(o),
        _ => None,
    };
    let Some((TypedKind::Uint8, buffer, at, len)) = data else {
        let e = rt.throw_str("TypeError: Body stream did not supply a Uint8Array");
        return abort(rt, id, e);
    };
    if buffer.is_shared()
        || len > MAX_BODY.saturating_sub(job.data.len())
        || len
            + rt.streams
                .consumers
                .values()
                .map(|j| j.data.len())
                .sum::<usize>()
            > MAX_TOTAL
    {
        let e = rt.throw_str("TypeError: Invalid or oversized body stream");
        return abort(rt, id, e);
    }
    let job = rt.streams.consumers.get_mut(&id).unwrap();
    if job.data.try_reserve(len).is_err() {
        let e = rt.throw_str("RangeError: Cannot allocate body");
        return abort(rt, id, e);
    }
    job.data.extend_from_slice(&buffer.borrow()[at..at + len]);
    next(rt, id)
}
