//! Pipe tasks use internal reader and writer operations, even if script
//! replaces public methods. The locks span every in-flight write.
use super::*;

pub(super) struct Pipe {
    reader: ObjId,
    writer: ObjId,
    promise: ObjId,
    signal: Option<ObjId>,
    prevent_close: bool,
    prevent_abort: bool,
    prevent_cancel: bool,
    shutting: bool,
    result: ResultVal,
    actions: usize,
    reading: bool,
    writes: usize,
    source_closed: bool,
    deferred: Option<Shutdown>,
}
impl Pipe {
    pub(super) fn edges(&self, visit: &mut dyn FnMut(ObjId)) {
        visit(self.reader);
        visit(self.writer);
        visit(self.promise);
        if let Some(s) = self.signal {
            visit(s)
        }
        if let Err(e) = &self.result {
            mark(visit, e)
        }
    }
}
enum Shutdown {
    Finished,
    Source(JsVal),
    Sink(JsVal),
    Aborted(JsVal),
}
fn end(rt: &mut JsRuntime, id: ObjId) {
    let Some(p) = rt.streams.pipes.remove(&id) else {
        return;
    };
    let _ = writable::release(rt, p.writer);
    let _ = readable::release(rt, p.reader);
    settle(rt, p.promise, p.result)
}
fn stop(rt: &mut JsRuntime, id: ObjId, why: Shutdown) {
    let Some(p) = rt.streams.pipes.get_mut(&id) else {
        return;
    };
    if p.shutting {
        return;
    }
    p.shutting = true;
    p.result = match why {
        Shutdown::Finished => Ok(JsVal::Undefined),
        Shutdown::Source(ref e) | Shutdown::Sink(ref e) | Shutdown::Aborted(ref e) => {
            Err(e.clone())
        }
    };
    let writer = p.writer;
    let wait = p.writes != 0 && !matches!(why, Shutdown::Sink(_));
    let defer = matches!(why, Shutdown::Aborted(_));
    p.deferred = Some(why);
    if wait && writable::active(rt, writer) {
        return;
    }
    if defer {
        let p = fulfilled(rt);
        react_to(rt, p, id, Step::PipeDrain);
    } else {
        drain(rt, id)
    }
}
// A shutdown action runs once, after all already-issued writes have
// completed, even when preventClose/preventAbort suppress an action.
fn drain(rt: &mut JsRuntime, id: ObjId) {
    let Some(p) = rt.streams.pipes.get_mut(&id) else {
        return;
    };
    let Some(why) = p.deferred.take() else { return };
    let (r, w) = (p.reader, p.writer);
    let (close, abort, cancel) = match why {
        Shutdown::Finished => (!p.prevent_close, false, false),
        Shutdown::Source(_) => (false, !p.prevent_abort, false),
        Shutdown::Sink(_) => (false, false, !p.prevent_cancel),
        Shutdown::Aborted(_) => (false, !p.prevent_abort, !p.prevent_cancel),
    };
    let signal = matches!(why, Shutdown::Aborted(_));
    let abort = abort && (!signal || writable::active(rt, w));
    let cancel = cancel && (!signal || readable::active(rt, r));
    let p = rt.streams.pipes.get_mut(&id).unwrap();
    p.actions = usize::from(close || abort) + usize::from(cancel);
    if p.actions == 0 {
        return end(rt, id);
    }
    let e = p.result.clone().err().unwrap_or(JsVal::Undefined);
    if close || abort {
        let task = if close {
            writable::close_pipe(rt, w)
        } else {
            writable::action(
                rt,
                JsVal::Object(w),
                std::slice::from_ref(&e),
                "abort",
                true,
            )
        };
        observe(rt, task, id, Step::PipeFinish)
    }
    if cancel {
        let task = readable::cancel(rt, r, e, true);
        observe(rt, task, id, Step::PipeFinish)
    }
}
fn observe(rt: &mut JsRuntime, result: ResultVal, id: ObjId, step: Step) {
    match result {
        Ok(JsVal::Object(p)) if matches!(rt.heap[p.0].kind, ObjectKind::Promise { .. }) => {
            react_to(rt, p, id, step)
        }
        other => await_result(rt, other, id, step),
    }
}
pub(super) fn aborted(rt: &mut JsRuntime, signal: ObjId, e: JsVal) {
    let ids: Vec<_> = rt
        .streams
        .pipes
        .iter()
        .filter(|(_, p)| p.signal == Some(signal) && !p.shutting)
        .map(|(&id, _)| id)
        .collect();
    for id in ids {
        stop(rt, id, Shutdown::Aborted(e.clone()))
    }
}
fn ready(rt: &mut JsRuntime, id: ObjId) {
    let w = rt.streams.pipes[&id].writer;
    let promise = writable::prop(rt, JsVal::Object(w), "ready");
    observe(rt, promise, id, Step::PipeReady)
}
fn read(rt: &mut JsRuntime, id: ObjId) {
    let p = rt.streams.pipes.get_mut(&id).unwrap();
    p.reading = true;
    let reader = p.reader;
    if let Some(r) = readable::outcome(rt, reader) {
        return stop(
            rt,
            id,
            match r {
                Ok(_) => Shutdown::Finished,
                Err(e) => Shutdown::Source(e),
            },
        );
    }
    let task = readable::read(rt, reader);
    observe(rt, task, id, Step::PipeRead)
}
pub(super) fn react(rt: &mut JsRuntime, id: ObjId, step: Step, result: ResultVal) {
    let Some(p) = rt.streams.pipes.get_mut(&id) else {
        return;
    };
    if matches!(step, Step::PipeWrite) {
        p.writes -= 1;
        if p.shutting {
            if p.writes == 0 {
                drain(rt, id)
            }
        } else if let Err(e) = result {
            stop(rt, id, Shutdown::Sink(e))
        }
        return;
    }
    if p.shutting {
        if matches!(step, Step::PipeDrain) {
            drain(rt, id)
        } else if matches!(step, Step::PipeFinish) {
            if result.is_err() {
                p.result = result;
                p.actions = 0
            } else {
                p.actions -= 1
            }
            if p.actions == 0 {
                end(rt, id)
            }
        }
        return;
    }
    match step {
        Step::PipeReady => match result {
            Ok(_) => read(rt, id),
            Err(e) => stop(rt, id, Shutdown::Sink(e)),
        },
        Step::PipeRead => {
            p.reading = false;
            let writer = p.writer;
            let Ok(v) = result else {
                stop(rt, id, Shutdown::Source(result.unwrap_err()));
                return;
            };
            let JsVal::Object(o) = v else {
                let e = illegal(rt);
                return stop(rt, id, Shutdown::Source(e));
            };
            let field = |name: &str| {
                rt.heap[o.0]
                    .props
                    .get(name)
                    .map_or(JsVal::Undefined, |v| v.value.clone())
            };
            if field("done").to_bool() {
                return stop(rt, id, Shutdown::Finished);
            }
            let value = field("value");
            p.writes += 1;
            let r = writable::action(rt, JsVal::Object(writer), &[value], "write", true);
            observe(rt, r, id, Step::PipeWrite);
            if let Some(p) = rt.streams.pipes.get(&id)
                && !p.shutting
            {
                if p.source_closed {
                    stop(rt, id, Shutdown::Finished)
                } else {
                    ready(rt, id)
                }
            }
        }
        Step::SourceClosed => match result {
            Ok(_) if p.reading => p.source_closed = true,
            Ok(_) => stop(rt, id, Shutdown::Finished),
            Err(e) => stop(rt, id, Shutdown::Source(e)),
        },
        Step::SinkClosed => {
            let e = result.err().unwrap_or_else(|| {
                rt.throw_str("TypeError: Destination closed before pipe completed")
            });
            stop(rt, id, Shutdown::Sink(e))
        }
        _ => {}
    }
}
fn start(rt: &mut JsRuntime, source: &JsVal, destination: &JsVal, options: &JsVal) -> ResultVal {
    let src = require(rt, source)?;
    let dest = require(rt, destination)?;
    if readable::locked(rt, src).is_none() || writable::locked(rt, dest).is_none() {
        return Err(illegal(rt));
    }
    let prevent_abort = dict(rt, options, "preventAbort")?.to_bool();
    let prevent_cancel = dict(rt, options, "preventCancel")?.to_bool();
    let prevent_close = dict(rt, options, "preventClose")?.to_bool();
    let signal = match dict(rt, options, "signal")? {
        JsVal::Undefined => None,
        JsVal::Object(o) if events::is_signal(rt, o) => Some(o),
        _ => return Err(illegal(rt)),
    };
    if readable::locked(rt, src) != Some(false)
        || writable::locked(rt, dest) != Some(false)
        || rt.streams.pipes.len() >= 1024
    {
        return Err(illegal(rt));
    }
    let reader = readable::acquire_internal(rt, src)?;
    let writer = match writable::acquire(rt, dest) {
        Ok(w) => w,
        Err(e) => {
            let _ = readable::release(rt, reader);
            return Err(e);
        }
    };
    readable::disturb(rt, src);
    let promise = pending(rt);
    let id = rt.alloc_obj(None, ObjectKind::Stream);
    rt.streams.pipes.insert(
        id,
        Pipe {
            reader,
            writer,
            promise,
            signal,
            prevent_abort,
            prevent_cancel,
            prevent_close,
            shutting: false,
            result: Ok(JsVal::Undefined),
            actions: 0,
            reading: false,
            writes: 0,
            source_closed: false,
            deferred: None,
        },
    );
    if let Some(e) = signal.and_then(|o| events::reason(rt, o)) {
        stop(rt, id, Shutdown::Aborted(e))
    } else if let Some(Err(e)) = readable::outcome(rt, reader) {
        stop(rt, id, Shutdown::Source(e))
    } else if let Some(Err(e)) = writable::outcome(rt, writer) {
        stop(rt, id, Shutdown::Sink(e))
    } else if readable::outcome(rt, reader).is_some() {
        stop(rt, id, Shutdown::Finished)
    } else if writable::outcome(rt, writer).is_some() {
        let e = rt.throw_str("TypeError: Destination closed before pipe completed");
        stop(rt, id, Shutdown::Sink(e))
    } else {
        if let Some(p) = readable::closed(rt, reader) {
            react_to(rt, p, id, Step::SourceClosed)
        }
        let task = writable::prop(rt, JsVal::Object(writer), "closed");
        observe(rt, task, id, Step::SinkClosed);
        ready(rt, id)
    }
    Ok(JsVal::Object(promise))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let p = rt.dom_interfaces["ReadableStream"];
    rt.set_native_method(p, "pipeTo", |rt, t, a| {
        let r = start(rt, &t, arg(a, 0), arg(a, 1));
        promise_method(rt, r)
    });
    rt.set_native_method(p, "pipeThrough", |rt, t, a| {
        let pair = arg(a, 0);
        let readable = dict(rt, pair, "readable")?;
        let id = require(rt, &readable)?;
        if readable::locked(rt, id).is_none() {
            return Err(illegal(rt));
        }
        let writable = dict(rt, pair, "writable")?;
        start(rt, &t, &writable, arg(a, 1))?;
        Ok(readable)
    });
    idl::finish(rt, "ReadableStream", None, 0, "pipeTo pipeThrough from", "");
}

pub(super) fn connect(rt: &mut JsRuntime, src: ObjId, dst: ObjId) -> ResultVal {
    start(
        rt,
        &JsVal::Object(src),
        &JsVal::Object(dst),
        &JsVal::Undefined,
    )
}
