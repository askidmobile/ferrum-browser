use super::*;
use crate::indexed::files::writable as files;
#[derive(Default)]
pub(super) struct State {
    streams: HashMap<ObjId, Stream>,
    controllers: HashMap<ObjId, ObjId>,
    writers: HashMap<ObjId, Writer>,
}
struct Writer {
    stream: Option<ObjId>,
    closed: ObjId,
    ready: ObjId,
}
struct Job {
    chunk: Option<JsVal>,
    weight: f64,
    result: ObjId,
}
struct Stream {
    controller: ObjId,
    signal: ObjId,
    writer: Option<ObjId>,
    sink: Option<ObjId>,
    write: Option<ObjId>,
    close: Option<ObjId>,
    abort: Option<ObjId>,
    size: Option<ObjId>,
    high: f64,
    weight: f64,
    started: bool,
    ended: bool,
    closing: bool,
    inflight: bool,
    backpressure: bool,
    queue: VecDeque<Job>,
    reason: Option<JsVal>,
    aborting: Option<(ObjId, JsVal, bool)>,
}
impl State {
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.streams.retain(|o, _| live[o.0]);
        self.writers.retain(|o, _| live[o.0]);
        self.controllers.retain(|o, _| live[o.0]);
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(s) = self.streams.get(&id) {
            visit(s.controller);
            visit(s.signal);
            for cb in [s.sink, s.writer, s.write, s.close, s.abort, s.size]
                .into_iter()
                .flatten()
            {
                visit(cb)
            }
            if let Some(reason) = &s.reason {
                mark(visit, reason)
            }
            if let Some((p, r, _)) = &s.aborting {
                visit(*p);
                mark(visit, r)
            }
            for job in &s.queue {
                visit(job.result);
                if let Some(v) = &job.chunk {
                    mark(visit, v)
                }
            }
        }
        if let Some(id) = self.controllers.get(&id) {
            visit(*id)
        }
        if let Some(w) = self.writers.get(&id) {
            visit(w.ready);
            visit(w.closed);
            if let Some(id) = w.stream {
                visit(id)
            }
        }
    }
}
impl Stream {
    fn clear(&mut self) {
        self.sink = None;
        self.write = None;
        self.close = None;
        self.abort = None;
        self.size = None
    }
    fn desired(&self) -> JsVal {
        if self.reason.is_some() {
            JsVal::Null
        } else if self.ended {
            JsVal::Number(0.)
        } else {
            JsVal::Number(self.high - self.weight)
        }
    }
}
fn create(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ResultVal {
    let v = arg(a, 0);
    let obj = if matches!(v, JsVal::Undefined) {
        None
    } else {
        Some(require(rt, v)?)
    };
    let strategy = Strategy::parse(rt, arg(a, 1))?;
    let abort = callback(rt, v, "abort")?;
    let close = callback(rt, v, "close")?;
    let start = callback(rt, v, "start")?;
    let kind = dict(rt, v, "type")?;
    let write = callback(rt, v, "write")?;
    if !matches!(kind, JsVal::Undefined) {
        return Err(rt.throw_str("RangeError: Unsupported sink type"));
    }
    let high = strategy.limit(rt, 1.)?;
    let (id, controller) = make(
        rt,
        obj,
        write,
        close,
        abort,
        Strategy {
            high: Some(high),
            ..strategy
        },
    );
    let v = call(rt, start, obj, &[JsVal::Object(controller)])?;
    await_result(rt, Ok(v), id, Step::SinkStart);
    Ok(JsVal::Object(id))
}
pub(super) fn make(
    rt: &mut JsRuntime,
    obj: Option<ObjId>,
    write: Option<ObjId>,
    close: Option<ObjId>,
    abort: Option<ObjId>,
    strategy: Strategy,
) -> (ObjId, ObjId) {
    let high = strategy.high.unwrap_or(1.);
    let controller = instance(rt, "WritableStreamDefaultController");
    let signal = events::signal(rt);
    let id = instance(rt, "WritableStream");
    let stream = Stream {
        controller,
        signal,
        sink: obj,
        write,
        close,
        abort,
        writer: None,
        size: strategy.size,
        high,
        weight: 0.,
        started: false,
        ended: false,
        closing: false,
        inflight: false,
        backpressure: high <= 0.,
        queue: VecDeque::new(),
        reason: None,
        aborting: None,
    };
    rt.streams.write.streams.insert(id, stream);
    rt.streams.write.controllers.insert(controller, id);
    (id, controller)
}
pub(super) fn reason(rt: &JsRuntime, id: ObjId, ended: bool) -> Option<JsVal> {
    let s = &rt.streams.write.streams[&id];
    if ended && !s.ended {
        None
    } else {
        s.reason.clone()
    }
}
fn is_file(rt: &JsRuntime, id: ObjId) -> bool {
    matches!(rt.heap[id.0].kind, ObjectKind::Indexed)
}
pub(super) fn locked(rt: &mut JsRuntime, id: ObjId) -> Option<bool> {
    if is_file(rt, id) {
        return files::prop(rt, JsVal::Object(id), "locked")
            .ok()
            .map(|v| v.to_bool());
    }
    rt.streams
        .write
        .streams
        .get(&id)
        .map(|s| s.writer.is_some())
}
fn stream_for(rt: &JsRuntime, w: ObjId) -> Option<&Stream> {
    let state = &rt.streams.write;
    state.streams.get(&state.writers.get(&w)?.stream?)
}
pub(super) fn outcome(rt: &JsRuntime, w: ObjId) -> Option<ResultVal> {
    let s = stream_for(rt, w)?;
    if s.ended {
        Some(s.reason.clone().map_or(Ok(JsVal::Undefined), Err))
    } else if s.closing {
        Some(Ok(JsVal::Undefined))
    } else {
        None
    }
}
pub(super) fn active(rt: &JsRuntime, w: ObjId) -> bool {
    stream_for(rt, w).is_none_or(|s| !s.ended && s.reason.is_none())
}
pub(super) fn close_pipe(rt: &mut JsRuntime, w: ObjId) -> ResultVal {
    match outcome(rt, w) {
        Some(Ok(_)) => Ok(JsVal::Object(fulfilled(rt))),
        Some(Err(e)) => Err(e),
        None => action(rt, JsVal::Object(w), &[], "close", true),
    }
}
pub(super) fn acquire(rt: &mut JsRuntime, id: ObjId) -> Result<ObjId, JsVal> {
    if is_file(rt, id) {
        let JsVal::Object(w) = files::acquire(rt, JsVal::Object(id), &[])? else {
            unreachable!()
        };
        return Ok(w);
    }
    let Some(stream) = rt.streams.write.streams.get(&id) else {
        return Err(illegal(rt));
    };
    if stream.writer.is_some() {
        return Err(illegal(rt));
    }
    let (ended, reason, waiting) = (
        stream.ended,
        stream.reason.clone(),
        stream.backpressure && !stream.closing,
    );
    let ready = if let Some(e) = reason.clone() {
        rejected(rt, e)
    } else if waiting && !ended {
        pending(rt)
    } else {
        fulfilled(rt)
    };
    let closed = if !ended {
        pending(rt)
    } else if let Some(e) = reason {
        rejected(rt, e)
    } else {
        fulfilled(rt)
    };
    let writer = instance(rt, "WritableStreamDefaultWriter");
    let state = &mut rt.streams.write;
    state.writers.insert(
        writer,
        Writer {
            stream: Some(id),
            closed,
            ready,
        },
    );
    state.streams.get_mut(&id).unwrap().writer = Some(writer);
    Ok(writer)
}
pub(super) fn prop(rt: &mut JsRuntime, t: JsVal, k: &str) -> ResultVal {
    let id = require(rt, &t)?;
    if is_file(rt, id) {
        return files::prop(rt, t, k);
    }
    let state = &rt.streams.write;
    if k == "locked" {
        return state
            .streams
            .get(&id)
            .map(|s| JsVal::Bool(s.writer.is_some()))
            .ok_or_else(|| illegal(rt));
    }
    let Some(w) = state.writers.get(&id) else {
        return Err(illegal(rt));
    };
    match k {
        "closed" => Ok(JsVal::Object(w.closed)),
        "ready" => Ok(JsVal::Object(w.ready)),
        _ => {
            if let Some(s) = w.stream {
                Ok(state.streams[&s].desired())
            } else {
                Err(illegal(rt))
            }
        }
    }
}
fn reject_or_replace(rt: &mut JsRuntime, p: ObjId, e: JsVal) -> ObjId {
    if matches!(
        rt.heap[p.0].kind,
        ObjectKind::Promise {
            state: PromiseState::Pending,
            ..
        }
    ) {
        settle(rt, p, Err(e));
        p
    } else {
        rejected(rt, e)
    }
}
pub(super) fn release(rt: &mut JsRuntime, o: ObjId) -> ResultVal {
    if is_file(rt, o) {
        return files::release(rt, JsVal::Object(o), &[]);
    }
    let state = &mut rt.streams.write;
    let Some(w) = state.writers.get_mut(&o) else {
        return Err(illegal(rt));
    };
    if let Some(id) = w.stream.take() {
        state.streams.get_mut(&id).unwrap().writer = None;
        let (ready, closed) = (w.ready, w.closed);
        let e = rt.throw_str("TypeError: Writer released");
        let ready = reject_or_replace(rt, ready, e.clone());
        let closed = reject_or_replace(rt, closed, e);
        let w = rt.streams.write.writers.get_mut(&o).unwrap();
        w.ready = ready;
        w.closed = closed;
    }
    Ok(JsVal::Undefined)
}
fn pressure(rt: &mut JsRuntime, id: ObjId) {
    let state = &mut rt.streams.write;
    let s = state.streams.get_mut(&id).unwrap();
    if s.reason.is_some() || s.ended {
        return;
    }
    let waiting = !s.closing && s.high - s.weight <= 0.;
    if waiting == s.backpressure {
        return;
    }
    s.backpressure = waiting;
    if let Some(w) = s.writer {
        if waiting {
            let ready = pending(rt);
            rt.streams.write.writers.get_mut(&w).unwrap().ready = ready;
        } else {
            let p = state.writers[&w].ready;
            settle(rt, p, Ok(JsVal::Undefined))
        }
    }
}
pub(super) fn start_error(rt: &mut JsRuntime, id: ObjId, reason: JsVal) {
    let state = &mut rt.streams.write;
    let s = state.streams.get_mut(&id).unwrap();
    if s.ended || s.reason.is_some() {
        return;
    }
    s.reason = Some(reason.clone());
    if let Some(w) = s.writer {
        let ready = state.writers[&w].ready;
        let p = reject_or_replace(rt, ready, reason);
        rt.streams.write.writers.get_mut(&w).unwrap().ready = p;
    }
    advance(rt, id)
}
fn finish_error(rt: &mut JsRuntime, id: ObjId) {
    let state = &mut rt.streams.write;
    let s = state.streams.get_mut(&id).unwrap();
    let Some(reason) = s.reason.clone() else {
        return;
    };
    let queue = std::mem::take(&mut s.queue);
    let closed = s.writer.map(|o| state.writers[&o].closed);
    let abort = s.aborting.take();
    s.clear();
    for job in queue {
        settle(rt, job.result, Err(reason.clone()))
    }
    if let Some((p, _, _)) = abort {
        settle(rt, p, Err(reason.clone()))
    }
    if let Some(p) = closed {
        settle(rt, p, Err(reason))
    }
}
fn advance(rt: &mut JsRuntime, id: ObjId) {
    let Some(s) = rt.streams.write.streams.get_mut(&id) else {
        return;
    };
    if s.ended || s.inflight || !s.started {
        return;
    }
    if let Some(reason) = s.reason.clone() {
        s.ended = true;
        let (a, target) = (s.abort, s.sink);
        let action = s
            .aborting
            .as_ref()
            .and_then(|(_, r, was)| (!*was).then_some(r.clone()));
        let mut canceled = Vec::new();
        while s.queue.front().is_some_and(|j| j.chunk.is_some()) {
            canceled.push(s.queue.pop_front().unwrap().result)
        }
        for p in canceled {
            settle(rt, p, Err(reason.clone()))
        }
        if let Some(why) = action {
            if let Some(&task) = rt.streams.transforms.writables.get(&id) {
                let p = transform::finish(rt, task, transform::Action::Abort(why));
                return react_to(rt, p, id, Step::Abort);
            }
            let r = call(rt, a, target, &[why]);
            await_result(rt, r, id, Step::Abort);
        } else {
            finish_error(rt, id)
        }
        return;
    }
    let Some(job) = s.queue.front() else { return };
    s.inflight = true;
    let (target, ctrl, write, close) = (s.sink, s.controller, s.write, s.close);
    let data = job.chunk.clone();
    if let Some(&task) = rt.streams.transforms.writables.get(&id) {
        if let Some(value) = data {
            let p = transform::write(rt, task, value);
            return react_to(rt, p, id, Step::Write);
        }
        s.clear();
        let p = transform::finish(rt, task, transform::Action::Close);
        return react_to(rt, p, id, Step::Close);
    }
    if let Some(value) = data {
        let r = call(rt, write, target, &[value, JsVal::Object(ctrl)]);
        await_result(rt, r, id, Step::Write)
    } else {
        s.clear();
        let r = call(rt, close, target, &[]);
        await_result(rt, r, id, Step::Close)
    }
}
pub(super) fn react(rt: &mut JsRuntime, id: ObjId, step: Step, r: ResultVal) {
    let state = &mut rt.streams.write;
    let Some(s) = state.streams.get_mut(&id) else {
        return;
    };
    match step {
        Step::SinkStart => {
            s.started = true;
            if let Err(e) = r {
                start_error(rt, id, e)
            }
        }
        Step::Abort => {
            if let Some((p, _, _)) = s.aborting.take() {
                settle(rt, p, r.map(|_| JsVal::Undefined))
            }
            finish_error(rt, id);
            return;
        }
        Step::Write | Step::Close => {
            let Some(job) = s.queue.pop_front() else {
                return;
            };
            s.inflight = false;
            s.weight = (s.weight - job.weight).max(0.);
            let closed = job.chunk.is_none();
            match r {
                Ok(_) if closed => {
                    s.ended = true;
                    s.reason = None;
                    let abort = s.aborting.take();
                    let closed = s.writer.map(|o| state.writers[&o].closed);
                    for p in [Some(job.result), abort.map(|a| a.0), closed]
                        .into_iter()
                        .flatten()
                    {
                        settle(rt, p, Ok(JsVal::Undefined))
                    }
                    return;
                }
                Ok(_) => {
                    settle(rt, job.result, Ok(JsVal::Undefined));
                    pressure(rt, id)
                }
                Err(reason) => {
                    let cancel = if closed { s.aborting.take() } else { None };
                    settle(rt, job.result, Err(reason.clone()));
                    if let Some((p, _, _)) = cancel {
                        settle(rt, p, Err(reason.clone()))
                    }
                    start_error(rt, id, reason)
                }
            }
        }
        _ => return,
    }
    advance(rt, id);
}
fn abort(rt: &mut JsRuntime, id: ObjId, reason: JsVal) -> ResultVal {
    let s = &rt.streams.write.streams[&id];
    if s.ended {
        return Ok(JsVal::Object(fulfilled(rt)));
    }
    let signal = s.signal;
    events::abort(rt, signal, reason.clone());
    let s = &rt.streams.write.streams[&id];
    if s.ended {
        return Ok(JsVal::Object(fulfilled(rt)));
    }
    if let Some((p, _, _)) = s.aborting {
        return Ok(JsVal::Object(p));
    }
    let was = s.reason.is_some();
    let p = pending(rt);
    rt.streams.write.streams.get_mut(&id).unwrap().aborting = Some((p, reason.clone(), was));
    if !was {
        start_error(rt, id, reason)
    }
    Ok(JsVal::Object(p))
}
pub(super) fn action(
    rt: &mut JsRuntime,
    t: JsVal,
    args: &[JsVal],
    k: &str,
    writer: bool,
) -> ResultVal {
    let id = require(rt, &t)?;
    if is_file(rt, id) {
        let r = files::write(rt, t, args, k, writer);
        let p = pending(rt);
        settle(rt, p, r);
        return Ok(JsVal::Object(p));
    }
    let state = &rt.streams.write;
    let stream = if writer {
        let Some(o) = state.writers.get(&id).and_then(|w| w.stream) else {
            return Err(illegal(rt));
        };
        o
    } else {
        id
    };
    let Some(s) = state.streams.get(&stream) else {
        return Err(illegal(rt));
    };
    if s.writer != writer.then_some(id) {
        return Err(illegal(rt));
    }
    if k == "abort" {
        return abort(rt, stream, arg(args, 0).clone());
    }
    let chunk = (k == "write").then(|| arg(args, 0).clone());
    let algo = s.size;
    let weight = if let Some(v) = &chunk {
        match size(rt, algo, v) {
            Ok(n) => n,
            Err(e) => {
                start_error(rt, stream, e);
                1.
            }
        }
    } else {
        0.
    };
    let s = &rt.streams.write.streams[&stream];
    if s.writer != writer.then_some(id) {
        return Err(illegal(rt));
    }
    if let Some(e) = s.reason.clone()
        && chunk.is_some()
    {
        return Err(e);
    }
    if s.ended || s.closing {
        return Err(rt.throw_str("TypeError: Stream is closed or closing"));
    }
    if !weight.is_finite() || weight < 0. || s.queue.len() >= LIMIT {
        let e = rt.throw_str("RangeError: Invalid stream queue size");
        start_error(rt, stream, e.clone());
        return Err(e);
    }
    let result = pending(rt);
    let s = rt.streams.write.streams.get_mut(&stream).unwrap();
    s.closing = chunk.is_none();
    s.weight += weight;
    s.queue.push_back(Job {
        chunk,
        weight,
        result,
    });
    pressure(rt, stream);
    advance(rt, stream);
    Ok(JsVal::Object(result))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let p = interface(rt, "WritableStream", create);
    let w = interface(rt, "WritableStreamDefaultWriter", |rt, _, a| {
        let id = require(rt, arg(a, 0))?;
        acquire(rt, id).map(JsVal::Object)
    });
    let c = interface(rt, "WritableStreamDefaultController", no_new);
    rt.native_getter(c, "signal", "get signal", |rt, t, _| {
        let c = require(rt, &t)?;
        let state = &rt.streams.write;
        let Some(o) = state.controllers.get(&c) else {
            return Err(illegal(rt));
        };
        Ok(JsVal::Object(state.streams[o].signal))
    });
    rt.set_native_method(c, "error", |rt, t, a| {
        let c = require(rt, &t)?;
        let Some(&id) = rt.streams.write.controllers.get(&c) else {
            return Err(illegal(rt));
        };
        start_error(rt, id, arg(a, 0).clone());
        Ok(JsVal::Undefined)
    });
    rt.native_getter(p, "locked", "get locked", |rt, t, _| prop(rt, t, "locked"));
    rt.native_getter(w, "ready", "get ready", |rt, t, _| {
        let r = prop(rt, t, "ready");
        promise_method(rt, r)
    });
    rt.native_getter(w, "closed", "get closed", |rt, t, _| {
        let r = prop(rt, t, "closed");
        promise_method(rt, r)
    });
    rt.native_getter(w, "desiredSize", "get desiredSize", |rt, t, _| {
        prop(rt, t, "desiredSize")
    });
    rt.set_native_method(p, "getWriter", |rt, t, _| {
        let id = require(rt, &t)?;
        acquire(rt, id).map(JsVal::Object)
    });
    rt.set_native_method(w, "releaseLock", |rt, t, _| {
        let id = require(rt, &t)?;
        release(rt, id)
    });
    macro_rules! ops{
        ($proto:expr,$writer:literal,$($k:literal),+)=>{$(
            rt.set_native_method($proto,$k,|rt,t,a|{
                let r=action(rt,t,a,$k,$writer);
                promise_method(rt,r)
            });
        )+};
    }
    ops!(p, false, "abort", "close");
    ops!(w, true, "write", "abort", "close");
    idl::finish(rt, "WritableStream", None, 0, "", "");
    idl::finish(rt, "WritableStreamDefaultWriter", None, 1, "", "");
    idl::finish(rt, "WritableStreamDefaultController", None, 0, "", "");
}
