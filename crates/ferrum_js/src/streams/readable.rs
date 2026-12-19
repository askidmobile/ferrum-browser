use super::*;
pub(crate) mod bytes;
pub(super) mod iterator;
pub(super) mod tee;
pub(super) fn disturb(rt: &mut JsRuntime, id: ObjId) {
    rt.streams.read.streams.get_mut(&id).unwrap().disturbed = true;
}

#[derive(Default)]
pub(super) struct State {
    streams: HashMap<ObjId, Stream>,
    iter: iterator::Iterators,
    tees: tee::Tees,
    binary: bytes::State,
    controllers: HashMap<ObjId, ObjId>,
    readers: HashMap<ObjId, Reader>,
}
struct Reader {
    stream: Option<ObjId>,
    closed: ObjId,
    byob: bool,
    internal: bool,
    requests: VecDeque<ObjId>,
}
pub(super) struct Stream {
    source: Option<ObjId>,
    pull: Option<ObjId>,
    cancel: Option<ObjId>,
    strategy: Strategy,
    controller: ObjId,
    reader: Option<ObjId>,
    started: bool,
    pulling: bool,
    again: bool,
    close_requested: bool,
    ended: bool,
    reason: Option<JsVal>,
    bytes: bool,
    queue: VecDeque<(JsVal, f64)>,
    weight: f64,
    disturbed: bool,
}
impl State {
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.iter.sweep(live);
        self.tees.sweep(live);
        self.binary.sweep(live);
        self.streams.retain(|o, _| live[o.0]);
        self.controllers.retain(|o, _| live[o.0]);
        self.readers.retain(|o, _| live[o.0]);
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        self.iter.edges(id, visit);
        self.tees.edges(id, visit);
        self.binary.edges(id, visit);
        if let Some(s) = self.streams.get(&id) {
            visit(s.controller);
            for x in [s.source, s.pull, s.cancel, s.strategy.size, s.reader]
                .into_iter()
                .flatten()
            {
                visit(x)
            }
            if let Some(v) = &s.reason {
                mark(visit, v)
            }
            for (v, _) in &s.queue {
                mark(visit, v)
            }
        }
        if let Some(stream) = self.controllers.get(&id) {
            visit(*stream)
        }
        if let Some(r) = self.readers.get(&id) {
            visit(r.closed);
            if let Some(s) = r.stream {
                visit(s)
            }
            for &p in &r.requests {
                visit(p)
            }
        }
    }
}
impl Stream {
    fn desired(&self) -> f64 {
        if self.ended {
            0.
        } else {
            self.strategy.high.unwrap_or(1.) - self.weight
        }
    }
    fn clear(&mut self) {
        self.source = None;
        self.pull = None;
        self.cancel = None;
        self.strategy.size = None;
    }
    fn open(&self) -> bool {
        !self.close_requested && !self.ended
    }
}
fn create(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ResultVal {
    let src = arg(a, 0);
    let obj = if matches!(src, JsVal::Undefined) {
        None
    } else {
        Some(require(rt, src)?)
    };
    let mut strategy = Strategy::parse(rt, arg(a, 1))?;
    let auto = dict(rt, src, "autoAllocateChunkSize")?;
    let auto = if matches!(auto, JsVal::Undefined) {
        None
    } else {
        let n = rt.number_checked(&auto)?.trunc();
        if !(0.0..18446744073709551616.).contains(&n) {
            return Err(illegal(rt));
        }
        Some(n)
    };
    let cancel = callback(rt, src, "cancel")?;
    let pull = callback(rt, src, "pull")?;
    let start = callback(rt, src, "start")?;
    let ty = dict(rt, src, "type")?;
    let bytes = !matches!(ty, JsVal::Undefined);
    if bytes {
        if &*rt.checked_text(&ty)? != "bytes" {
            return Err(illegal(rt));
        }
        if strategy.size.is_some() {
            return Err(rt.throw_str("RangeError: Byte stream size algorithm"));
        }
    }
    strategy.high = Some(strategy.limit(rt, if bytes { 0. } else { 1. })?);
    if bytes && auto == Some(0.) {
        return Err(illegal(rt));
    }
    let (id, controller) = make(rt, obj, pull, cancel, strategy, bytes);
    if bytes {
        rt.streams.read.binary.queues.get_mut(&id).unwrap().auto = auto.map(|n| n as usize);
    }
    let r = call(rt, start, obj, &[JsVal::Object(controller)])?;
    await_result(rt, Ok(r), id, Step::SourceStart);
    Ok(JsVal::Object(id))
}
pub(super) fn make(
    rt: &mut JsRuntime,
    obj: Option<ObjId>,
    pull: Option<ObjId>,
    cancel: Option<ObjId>,
    strategy: Strategy,
    bytes: bool,
) -> (ObjId, ObjId) {
    let controller = instance(
        rt,
        if bytes {
            "ReadableByteStreamController"
        } else {
            "ReadableStreamDefaultController"
        },
    );
    let id = instance(rt, "ReadableStream");
    let stream = Stream {
        source: obj,
        pull,
        cancel,
        strategy,
        controller,
        reader: None,
        started: false,
        pulling: false,
        again: false,
        close_requested: false,
        ended: false,
        reason: None,
        bytes,
        queue: VecDeque::new(),
        weight: 0.,
        disturbed: false,
    };
    if bytes {
        rt.streams.read.binary.queues.entry(id).or_default();
    }
    rt.streams.read.streams.insert(id, stream);
    rt.streams.read.controllers.insert(controller, id);
    (id, controller)
}
pub(super) fn demand(rt: &JsRuntime, id: ObjId) -> bool {
    let state = &rt.streams.read;
    let s = &state.streams[&id];
    s.open()
        && (s.desired() > 0.
            || s.reader
                .is_some_and(|o| !state.readers[&o].requests.is_empty()))
}
pub(super) fn reason(rt: &JsRuntime, id: ObjId) -> Option<JsVal> {
    rt.streams.read.streams[&id].reason.clone()
}
pub(super) fn desired(rt: &JsRuntime, id: ObjId) -> JsVal {
    let s = &rt.streams.read.streams[&id];
    if s.reason.is_some() {
        JsVal::Null
    } else {
        JsVal::Number(s.desired())
    }
}
pub(super) fn can_enqueue(rt: &JsRuntime, id: ObjId) -> bool {
    rt.streams.read.streams[&id].open()
}
pub(super) fn finish(rt: &mut JsRuntime, id: ObjId) {
    let s = rt.streams.read.streams.get_mut(&id).unwrap();
    if s.open() {
        s.close_requested = true;
        if s.queue.is_empty() {
            close(rt, id)
        }
    }
}
pub(super) fn react(rt: &mut JsRuntime, id: ObjId, step: Step, r: ResultVal) {
    if let Err(reason) = r {
        error(rt, id, reason);
        return;
    }
    let Some(stream) = rt.streams.read.streams.get_mut(&id) else {
        return;
    };
    if matches!(step, Step::SourceStart) {
        stream.started = true
    } else {
        stream.pulling = false;
        if !std::mem::take(&mut stream.again) {
            return;
        }
    }
    pull(rt, id)
}
fn pull(rt: &mut JsRuntime, id: ObjId) {
    let state = &mut rt.streams.read;
    let Some(s) = state.streams.get_mut(&id) else {
        return;
    };
    if !s.open()
        || !s.started
        || s.desired() <= 0.
            && !s
                .reader
                .is_some_and(|o| !state.readers[&o].requests.is_empty())
    {
        return;
    }
    if s.pulling {
        s.again = true;
        return;
    }
    if let Some(&(task, branch)) = state.tees.branches.get(&id) {
        return tee::pull(rt, task, branch);
    }
    s.pulling = true;
    if s.bytes && state.binary.queues[&id].data.is_some() {
        return bytes::supply(rt, id);
    }
    let (source, f, c) = (s.source, s.pull, s.controller);
    if let Some(it) = state.iter.sources.get(&id).cloned() {
        return iterator::pull(rt, id, it);
    }
    if let Some(&task) = rt.streams.transforms.readables.get(&id) {
        let p = transform::pull(rt, task);
        return react_to(rt, p, id, Step::Pull);
    }
    let r = call(rt, f, source, &[JsVal::Object(c)]);
    await_result(rt, r, id, Step::Pull);
}
fn close(rt: &mut JsRuntime, id: ObjId) {
    let state = &mut rt.streams.read;
    let Some(s) = state.streams.get_mut(&id) else {
        return;
    };
    if s.ended {
        return;
    }
    s.ended = true;
    s.clear();
    let keep = s.bytes && !state.binary.queues[&id].empty();
    let Some(id) = s.reader else { return };
    let reader = state.readers.get_mut(&id).unwrap();
    let (closed, pending) = (reader.closed, std::mem::take(&mut reader.requests));
    if reader.byob && keep {
        reader.requests = pending;
        settle(rt, closed, Ok(JsVal::Undefined));
        return;
    }
    settle(rt, closed, Ok(JsVal::Undefined));
    for p in pending {
        let v = pair(rt, id, JsVal::Undefined, true);
        settle(rt, p, Ok(v))
    }
}
pub(super) fn error(rt: &mut JsRuntime, id: ObjId, reason: JsVal) {
    let state = &mut rt.streams.read;
    let Some(s) = state.streams.get_mut(&id) else {
        return;
    };
    if s.ended {
        return;
    }
    s.ended = true;
    s.clear();
    if s.bytes {
        state.binary.clear(id)
    }
    s.reason = Some(reason.clone());
    s.queue.clear();
    s.weight = 0.;
    let Some(id) = s.reader else { return };
    let reader = state.readers.get_mut(&id).unwrap();
    let (closed, pending) = (reader.closed, std::mem::take(&mut reader.requests));
    settle(rt, closed, Err(reason.clone()));
    for p in pending {
        settle(rt, p, Err(reason.clone()))
    }
}
pub(super) fn enqueue(rt: &mut JsRuntime, id: ObjId, chunk: JsVal) -> ResultVal {
    let state = &mut rt.streams.read;
    let s = &state.streams[&id];
    if !s.open() {
        return Err(illegal(rt));
    }
    if s.bytes {
        return bytes::enqueue(rt, id, chunk);
    }
    if let Some(p) = s
        .reader
        .and_then(|oid| state.readers.get_mut(&oid)?.requests.pop_front())
    {
        let reader = s.reader.unwrap();
        let v = pair(rt, reader, chunk, false);
        settle(rt, p, Ok(v));
    } else {
        let algo = s.strategy.size;
        let weight = match size(rt, algo, &chunk) {
            Ok(n) if n >= 0. && n.is_finite() => n,
            r => {
                let e = r
                    .err()
                    .unwrap_or_else(|| rt.throw_str("RangeError: Invalid chunk size"));
                error(rt, id, e.clone());
                return Err(e);
            }
        };
        let s = rt.streams.read.streams.get_mut(&id).unwrap();
        // A size callback can close, cancel or error this stream.
        if s.ended {
            return Ok(JsVal::Undefined);
        }
        if s.queue.len() >= LIMIT {
            let e = rt.throw_str("RangeError: Stream queue limit");
            error(rt, id, e.clone());
            return Err(e);
        }
        s.weight += weight;
        s.queue.push_back((chunk, weight));
    }
    pull(rt, id);
    Ok(JsVal::Undefined)
}
fn control(rt: &mut JsRuntime, t: JsVal, a: &[JsVal], k: &str, bytes: bool) -> ResultVal {
    let c = require(rt, &t)?;
    let Some(id) = rt.streams.read.controllers.get(&c).copied() else {
        return Err(illegal(rt));
    };
    let s = rt.streams.read.streams.get_mut(&id).unwrap();
    if s.bytes != bytes {
        return Err(illegal(rt));
    }
    match k {
        "desiredSize" => {
            return Ok(if s.reason.is_some() {
                JsVal::Null
            } else {
                JsVal::Number(s.desired())
            });
        }
        "error" => error(rt, id, arg(a, 0).clone()),
        "close" => {
            if !s.open() {
                return Err(illegal(rt));
            }
            if bytes {
                return bytes::request_close(rt, id);
            }
            s.close_requested = true;
            if s.queue.is_empty() {
                close(rt, id)
            }
        }
        _ => return enqueue(rt, id, arg(a, 0).clone()),
    }
    Ok(JsVal::Undefined)
}
pub(super) fn locked(rt: &JsRuntime, id: ObjId) -> Option<bool> {
    rt.streams.read.streams.get(&id).map(|s| s.reader.is_some())
}
pub(super) fn acquire(rt: &mut JsRuntime, id: ObjId) -> Result<ObjId, JsVal> {
    acquire_mode(rt, id, false)
}
fn acquire_mode(rt: &mut JsRuntime, id: ObjId, byob: bool) -> Result<ObjId, JsVal> {
    if locked(rt, id) != Some(false) || byob && !rt.streams.read.streams[&id].bytes {
        return Err(illegal(rt));
    }
    let stream = &rt.streams.read.streams[&id];
    let closed = if let Some(e) = stream.reason.clone() {
        rejected(rt, e)
    } else if stream.ended {
        fulfilled(rt)
    } else {
        pending(rt)
    };
    let reader = instance(
        rt,
        if byob {
            "ReadableStreamBYOBReader"
        } else {
            "ReadableStreamDefaultReader"
        },
    );
    let s = &mut rt.streams.read;
    s.readers.insert(
        reader,
        Reader {
            stream: Some(id),
            closed,
            byob,
            internal: false,
            requests: VecDeque::new(),
        },
    );
    s.streams.get_mut(&id).unwrap().reader = Some(reader);
    Ok(reader)
}
// Pipe and tee use internal read requests. Their results must never pass
// through a page's Object.prototype.then or a user-supplied setter.
pub(super) fn acquire_internal(rt: &mut JsRuntime, id: ObjId) -> Result<ObjId, JsVal> {
    let reader = acquire(rt, id)?;
    if let Some(r) = rt.streams.read.readers.get_mut(&reader) {
        r.internal = true;
    }
    Ok(reader)
}
fn pair(rt: &mut JsRuntime, reader: ObjId, v: JsVal, done: bool) -> JsVal {
    if rt.streams.read.readers[&reader].internal {
        let o = rt.alloc_obj(None, ObjectKind::Ordinary);
        rt.set_prop_raw(o, "value", v);
        rt.set_prop_raw(o, "done", JsVal::Bool(done));
        JsVal::Object(o)
    } else {
        let realm = rt.heap.get(reader.0).map_or(rt.realms.current, |o| o.realm);
        rt.with_realm(realm, |rt| result_object(rt, v, done))
    }
}
pub(super) fn outcome(rt: &JsRuntime, r: ObjId) -> Option<ResultVal> {
    let p = closed(rt, r)?;
    match &rt.heap[p.0].kind {
        ObjectKind::Promise(pr) => match &pr.state {
            PromiseState::Fulfilled(_) => Some(Ok(JsVal::Undefined)),
            PromiseState::Rejected(e) => Some(Err(e.clone())),
            PromiseState::Pending => None,
        },
        _ => None,
    }
}
pub(super) fn active(rt: &JsRuntime, r: ObjId) -> bool {
    outcome(rt, r).is_none()
}
pub(super) fn closed(rt: &JsRuntime, id: ObjId) -> Option<ObjId> {
    rt.streams.read.readers.get(&id).map(|r| r.closed)
}
pub(super) fn read(rt: &mut JsRuntime, o: ObjId) -> ResultVal {
    let state = &mut rt.streams.read;
    let Some(id) = state.readers.get(&o).and_then(|r| r.stream) else {
        return Err(illegal(rt));
    };
    let s = state.streams.get_mut(&id).unwrap();
    s.disturbed = true;
    if let Some(reason) = s.reason.clone() {
        return Err(reason);
    }
    if s.bytes {
        return bytes::read_default(rt, id, o);
    }
    let data = if let Some((value, sz)) = s.queue.pop_front() {
        s.weight = (s.weight - sz).max(0.);
        if s.close_requested && s.queue.is_empty() {
            close(rt, id)
        } else {
            pull(rt, id)
        }
        pair(rt, o, value, false)
    } else if s.ended {
        pair(rt, o, JsVal::Undefined, true)
    } else {
        if state.readers[&o].requests.len() >= LIMIT {
            return Err(illegal(rt));
        }
        let p = pending(rt);
        rt.streams
            .read
            .readers
            .get_mut(&o)
            .unwrap()
            .requests
            .push_back(p);
        pull(rt, id);
        return Ok(JsVal::Object(p));
    };
    let p = pending(rt);
    settle(rt, p, Ok(data));
    Ok(JsVal::Object(p))
}
pub(super) fn release(rt: &mut JsRuntime, o: ObjId) -> ResultVal {
    let state = &mut rt.streams.read;
    let Some(reader) = state.readers.get_mut(&o) else {
        return Err(illegal(rt));
    };
    if let Some(id) = reader.stream.take() {
        let s = state.streams.get_mut(&id).unwrap();
        s.reader = None;
        if s.bytes {
            state.binary.release(id)
        }
        let (ended, closed, reads) = (s.ended, reader.closed, std::mem::take(&mut reader.requests));
        let reason = rt.throw_str("TypeError: Reader released");
        if ended {
            let p = rejected(rt, reason.clone());
            rt.streams.read.readers.get_mut(&o).unwrap().closed = p;
        } else {
            settle(rt, closed, Err(reason.clone()))
        }
        if !reads.is_empty() {
            let e = rt.throw_str("TypeError: Reader released with pending reads");
            for p in reads {
                settle(rt, p, Err(e.clone()))
            }
        }
    }
    Ok(JsVal::Undefined)
}
pub(super) fn cancel(rt: &mut JsRuntime, id: ObjId, reason: JsVal, reader: bool) -> ResultVal {
    let state = &mut rt.streams.read;
    let id = if reader {
        let Some(o) = state.readers.get(&id).and_then(|r| r.stream) else {
            return Err(illegal(rt));
        };
        o
    } else {
        id
    };
    let Some(s) = state.streams.get_mut(&id) else {
        return Err(illegal(rt));
    };
    if !reader && s.reader.is_some() {
        return Err(illegal(rt));
    }
    s.disturbed = true;
    if let Some(reason) = s.reason.clone() {
        return Err(reason);
    }
    if s.ended {
        return Ok(JsVal::Object(fulfilled(rt)));
    }
    let (src, cb) = (s.source, s.cancel);
    if s.bytes {
        state.binary.clear(id)
    }
    s.queue.clear();
    s.weight = 0.;
    close(rt, id);
    if let Some(&(task, branch)) = rt.streams.read.tees.branches.get(&id) {
        return tee::cancel_branch(rt, task, branch, reason);
    }
    if let Some(src) = rt.streams.read.iter.sources.remove(&id) {
        return iterator::cancel(rt, src, reason);
    }
    let p = if let Some(&task) = rt.streams.transforms.readables.get(&id) {
        transform::finish(rt, task, transform::Action::Cancel(reason))
    } else {
        let r = call(rt, cb, src, &[reason]);
        as_promise(rt, r)
    };
    let result = pending(rt);
    react_to(rt, p, result, Step::Cancel);
    Ok(JsVal::Object(result))
}
fn branded(rt: &mut JsRuntime, t: &JsVal, byob: bool) -> Result<ObjId, JsVal> {
    let o = require(rt, t)?;
    if rt
        .streams
        .read
        .readers
        .get(&o)
        .is_some_and(|r| r.byob == byob)
    {
        Ok(o)
    } else {
        Err(illegal(rt))
    }
}
pub(super) fn install(rt: &mut JsRuntime) {
    let p = interface(rt, "ReadableStream", create);
    iterator::install(rt, p);
    let r = interface(rt, "ReadableStreamDefaultReader", |rt, _, a| {
        let o = require(rt, arg(a, 0))?;
        acquire(rt, o).map(JsVal::Object)
    });
    rt.native_getter(p, "locked", "get locked", |rt, t, _| {
        let id = require(rt, &t)?;
        locked(rt, id).map(JsVal::Bool).ok_or_else(|| illegal(rt))
    });
    rt.native_getter(r, "closed", "get closed", |rt, t, _| {
        let r = if let JsVal::Object(o) = t
            && rt.streams.read.readers.get(&o).is_some_and(|r| !r.byob)
            && let Some(p) = closed(rt, o)
        {
            Ok(JsVal::Object(p))
        } else {
            Err(illegal(rt))
        };
        promise_method(rt, r)
    });
    rt.set_native_method(p, "getReader", |rt, t, a| {
        let id = require(rt, &t)?;
        let mode = dict(rt, arg(a, 0), "mode")?;
        if !matches!(mode, JsVal::Undefined) {
            if &*rt.checked_text(&mode)? != "byob" {
                return Err(illegal(rt));
            }
            return acquire_mode(rt, id, true).map(JsVal::Object);
        }
        acquire(rt, id).map(JsVal::Object)
    });
    rt.set_native_method(p, "cancel", |rt, t, a| {
        let r = require(rt, &t).and_then(|id| cancel(rt, id, arg(a, 0).clone(), false));
        promise_method(rt, r)
    });
    rt.set_native_method(r, "cancel", |rt, t, a| {
        let r = branded(rt, &t, false).and_then(|id| cancel(rt, id, arg(a, 0).clone(), true));
        promise_method(rt, r)
    });
    rt.set_native_method(r, "read", |rt, t, _| {
        let r = branded(rt, &t, false).and_then(|id| read(rt, id));
        promise_method(rt, r)
    });
    rt.set_native_method(r, "releaseLock", |rt, t, _| {
        let id = branded(rt, &t, false)?;
        release(rt, id)
    });
    rt.set_native_method(p, "tee", tee::start);
    macro_rules! controller {
        ($name:literal,$bytes:literal) => {{
            let q = interface(rt, $name, no_new);
            rt.native_getter(q, "desiredSize", "get desiredSize", |rt, t, a| {
                control(rt, t, a, "desiredSize", $bytes)
            });
            rt.set_native_method(q, "close", |rt, t, a| control(rt, t, a, "close", $bytes));
            rt.set_native_method(q, "enqueue", |rt, t, a| {
                control(rt, t, a, "enqueue", $bytes)
            });
            rt.set_native_method(q, "error", |rt, t, a| control(rt, t, a, "error", $bytes));
            idl::finish(rt, $name, None, 0, if $bytes { "enqueue" } else { "" }, "");
        }};
    }
    controller!("ReadableStreamDefaultController", false);
    controller!("ReadableByteStreamController", true);
    bytes::install(rt);
    idl::finish(rt, "ReadableStreamDefaultReader", None, 1, "", "");
}
