use super::*;

fn request(rt: &mut JsRuntime, t: JsVal) -> ResultVal {
    let controller = require(rt, &t)?;
    let Some(&id) = rt.streams.read.controllers.get(&controller) else {
        return Err(illegal(rt));
    };
    let Some(q) = rt.streams.read.binary.queues.get(&id) else {
        return Err(illegal(rt));
    };
    if let Some(r) = q.request {
        return Ok(JsVal::Object(r));
    }
    let Some(d) = q.into.front() else {
        return Ok(JsVal::Null);
    };
    let span = d.remaining();
    if rt.buffer_limits(&span.buffer).detached {
        return Err(illegal(rt));
    }
    let JsVal::Object(v) = byte_view(rt, span) else {
        unreachable!()
    };
    let r = instance(rt, "ReadableStreamBYOBRequest");
    rt.streams.read.binary.requests.insert(r, Some((id, v)));
    queue_mut(rt, id).request = Some(r);
    Ok(JsVal::Object(r))
}
pub(super) fn respond_closed(rt: &mut JsRuntime, id: ObjId) {
    rt.streams.read.binary.invalidate(id);
    let pending = std::mem::take(&mut queue_mut(rt, id).into);
    let Some(r) = rt.streams.read.streams[&id].reader else {
        return;
    };
    for d in pending {
        if d.mode == Mode::Byob && rt.streams.read.streams[&id].reader == Some(r) {
            commit(rt, r, d, true)
        }
    }
}
fn respond(rt: &mut JsRuntime, t: JsVal, value: &JsVal, replace: bool) -> ResultVal {
    let req = require(rt, &t)?;
    let (n, new_view) = if replace {
        let (span, _) = view(rt, value)?;
        (span.len, Some(span))
    } else {
        (uint(rt, value)?, None)
    };
    let Some(&Some((id, _))) = rt.streams.read.binary.requests.get(&req) else {
        return Err(illegal(rt));
    };
    let ended = rt.streams.read.streams[&id].ended;
    let Some(d) = queue(rt, id).into.front() else {
        return Err(illegal(rt));
    };
    let b = if let Some(span) = new_view {
        if ended != (n == 0) {
            return Err(illegal(rt));
        }
        if span.start != d.span.start + d.filled || span.buffer.len() != d.capacity {
            return Err(range(rt));
        }
        span.buffer
    } else {
        if rt.buffer_limits(&d.span.buffer).detached || ended != (n == 0) {
            return Err(illegal(rt));
        }
        d.span.buffer.clone()
    };
    if n > d.span.len - d.filled {
        return Err(range(rt));
    }
    let buffer = transfer(rt, &b)?;
    accept(rt, id, buffer, n, ended)
}
pub(super) fn accept(
    rt: &mut JsRuntime,
    id: ObjId,
    buffer: Storage,
    n: usize,
    ended: bool,
) -> ResultVal {
    rt.streams.read.binary.invalidate(id);
    let q = queue_mut(rt, id);
    let d = q.into.front_mut().unwrap();
    d.span.buffer = buffer;
    d.filled += n;
    if ended {
        respond_closed(rt, id)
    } else {
        if d.mode == Mode::Released {
            let d = q.into.pop_front().unwrap();
            push(rt, id, copy(&d.span, 0, d.filled))?;
            // A new auto-allocated read can follow the released one. Use
            // its destination, leaving any excess in the byte queue.
            if queue(rt, id)
                .into
                .front()
                .is_some_and(|d| d.mode == Mode::Default)
                && let Some(r) = rt.streams.read.streams[&id].reader
            {
                fill_pending(rt, id, r);
            }
        } else if d.filled >= d.minimum {
            let mut d = q.into.pop_front().unwrap();
            let remainder = d.filled % d.width();
            if remainder > 0 {
                d.filled -= remainder;
                push(rt, id, copy(&d.span, d.filled, remainder))?;
            }
            if let Some(r) = rt.streams.read.streams[&id].reader {
                commit(rt, r, d, false)
            }
        }
        pump(rt, id)
    }
    Ok(JsVal::Undefined)
}
fn read(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ResultVal {
    let reader = branded(rt, &t, true)?;
    let v = arg(args, 0);
    require(rt, v)?;
    let min = dict(rt, arg(args, 1), "min")?;
    let min = if matches!(min, JsVal::Undefined) {
        1
    } else {
        uint(rt, &min)?
    };
    read_into(rt, reader, v, min)
}
pub(super) fn install(rt: &mut JsRuntime) {
    let p = rt.dom_interfaces["ReadableByteStreamController"];
    rt.native_getter(p, "byobRequest", "get byobRequest", |rt, t, _| {
        request(rt, t)
    });
    rt.heap[p.0]
        .props
        .get_mut("byobRequest")
        .unwrap()
        .enumerable = true;
    let b = interface(rt, "ReadableStreamBYOBReader", |rt, _, args| {
        let id = require(rt, arg(args, 0))?;
        acquire_mode(rt, id, true).map(JsVal::Object)
    });
    rt.native_getter(b, "closed", "get closed", |rt, t, _| {
        let r = branded(rt, &t, true).map(|o| JsVal::Object(rt.streams.read.readers[&o].closed));
        promise_method(rt, r)
    });
    rt.set_native_method(b, "read", |rt, t, a| {
        let r = read(rt, t, a);
        promise_method(rt, r)
    });
    rt.set_native_method(b, "cancel", |rt, t, a| {
        let r = branded(rt, &t, true).and_then(|id| cancel(rt, id, arg(a, 0).clone(), true));
        promise_method(rt, r)
    });
    rt.set_native_method(b, "releaseLock", |rt, t, _| {
        let id = branded(rt, &t, true)?;
        release(rt, id)
    });
    let q = interface(rt, "ReadableStreamBYOBRequest", no_new);
    rt.native_getter(q, "view", "get view", |rt, t, _| {
        let id = require(rt, &t)?;
        match rt.streams.read.binary.requests.get(&id) {
            Some(Some((_, v))) => Ok(JsVal::Object(*v)),
            Some(None) => Ok(JsVal::Null),
            None => Err(illegal(rt)),
        }
    });
    rt.set_native_method(q, "respond", |rt, t, a| respond(rt, t, arg(a, 0), false));
    rt.set_native_method(q, "respondWithNewView", |rt, t, a| {
        respond(rt, t, arg(a, 0), true)
    });
    idl::finish(rt, "ReadableStreamBYOBReader", None, 1, "read", "");
    idl::finish(
        rt,
        "ReadableStreamBYOBRequest",
        None,
        0,
        "respond respondWithNewView",
        "",
    );
}
