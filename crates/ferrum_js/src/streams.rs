//! Streams run in the VM's promise queue. No user-visible Promise methods
//! are called to observe a stream's internal progress.
use crate::{
    JsRuntime, JsVal, ObjId, events,
    value::{NativeFn, ObjectKind, PromiseState, ReactionTarget},
    web_apis::idl,
};
use std::collections::{HashMap, VecDeque};
mod consume;
pub(crate) use consume::{Target, consume};
mod pipe;
mod readable;
pub(crate) use readable::bytes as byte_stream;
mod transform;
mod writable;

type ResultVal = Result<JsVal, JsVal>;
const LIMIT: usize = 65536;
fn arg(a: &[JsVal], i: usize) -> &JsVal {
    a.get(i).unwrap_or(&JsVal::Undefined)
}
fn illegal(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: Invalid stream receiver or state")
}
fn require(rt: &mut JsRuntime, t: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = t {
        Ok(*id)
    } else {
        Err(illegal(rt))
    }
}
fn dict(rt: &mut JsRuntime, v: &JsVal, k: &str) -> ResultVal {
    if v.is_nullish() {
        return Ok(JsVal::Undefined);
    }
    require(rt, v)?;
    rt.get_prop(v, k)
}
fn callback(rt: &mut JsRuntime, v: &JsVal, k: &str) -> Result<Option<ObjId>, JsVal> {
    match dict(rt, v, k)? {
        JsVal::Undefined => Ok(None),
        JsVal::Object(id) if rt.is_callable(id) => Ok(Some(id)),
        _ => Err(rt.throw_str(&format!("TypeError: {k} must be callable"))),
    }
}
fn call(rt: &mut JsRuntime, f: Option<ObjId>, this: Option<ObjId>, a: &[JsVal]) -> ResultVal {
    match f {
        Some(cb) => rt.call_function(cb, this.map_or(JsVal::Undefined, JsVal::Object), a),
        None => Ok(JsVal::Undefined),
    }
}
fn instance(rt: &mut JsRuntime, class: &str) -> ObjId {
    let proto = rt.dom_interfaces[class];
    rt.alloc_obj(Some(proto), ObjectKind::Stream)
}
fn interface(rt: &mut JsRuntime, name: &'static str, ctor: NativeFn) -> ObjId {
    crate::channels::interface(rt, name, ctor, false).1
}
fn no_new(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultVal {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}
fn pending(rt: &mut JsRuntime) -> ObjId {
    rt.create_promise(PromiseState::Pending)
}
fn fulfilled(rt: &mut JsRuntime) -> ObjId {
    rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined))
}
fn rejected(rt: &mut JsRuntime, reason: JsVal) -> ObjId {
    rt.create_promise(PromiseState::Rejected(reason))
}
fn settle(rt: &mut JsRuntime, p: ObjId, result: ResultVal) {
    let reject = result.is_err();
    rt.settle_promise(p, result.unwrap_or_else(|e| e), reject)
}
fn as_promise(rt: &mut JsRuntime, r: ResultVal) -> ObjId {
    r.and_then(|v| rt.promise_resolve_checked(v))
        .unwrap_or_else(|e| rejected(rt, e))
}
fn promise_method(rt: &mut JsRuntime, r: ResultVal) -> ResultVal {
    match r {
        Ok(v) => Ok(v),
        Err(e) => Ok(JsVal::Object(rejected(rt, e))),
    }
}
fn await_result(rt: &mut JsRuntime, result: ResultVal, owner: ObjId, step: Step) {
    let p = as_promise(rt, result);
    react_to(rt, p, owner, step)
}
fn react_to(rt: &mut JsRuntime, p: ObjId, owner: ObjId, step: Step) {
    rt.attach_reaction(p, None, None, ReactionTarget::Stream(owner, step))
}
fn mark(visit: &mut dyn FnMut(ObjId), v: &JsVal) {
    if let JsVal::Object(o) = v {
        visit(*o)
    }
}
fn result_object(rt: &mut JsRuntime, value: JsVal, done: bool) -> JsVal {
    let o = rt.alloc_plain_obj();
    rt.set_prop_raw(o, "value", value);
    rt.set_prop_raw(o, "done", JsVal::Bool(done));
    JsVal::Object(o)
}
#[derive(Debug, Clone, Copy)]
pub enum Step {
    BodyChunk,
    Upload,
    SourceStart,
    Pull,
    SinkStart,
    Write,
    Close,
    Abort,
    PipeRead,
    PipeWrite,
    PipeReady,
    PipeFinish,
    PipeDrain,
    SourceClosed,
    SinkClosed,
    Cancel,
    TransformResume,
    TransformDone,
    TransformFinish,
    TeeRead,
    TeeClosed,
    IteratorPull,
    IteratorNext,
    IteratorResume,
    IteratorReturn,
}
pub(crate) fn react(rt: &mut JsRuntime, id: ObjId, step: Step, result: ResultVal) {
    match step {
        Step::IteratorResume | Step::IteratorPull | Step::IteratorNext | Step::IteratorReturn => {
            readable::iterator::react(rt, id, step, result)
        }
        Step::TransformResume | Step::TransformDone | Step::TransformFinish => {
            transform::react(rt, id, step, result)
        }
        Step::TeeRead | Step::TeeClosed => readable::tee::react(rt, id, step, result),
        Step::BodyChunk => consume::react(rt, id, result),
        Step::Upload => settle(rt, id, result),
        Step::Cancel => settle(rt, id, result.map(|_| JsVal::Undefined)),
        Step::SourceStart | Step::Pull => readable::react(rt, id, step, result),
        Step::SinkStart | Step::Write | Step::Close | Step::Abort => {
            writable::react(rt, id, step, result)
        }
        _ => pipe::react(rt, id, step, result),
    }
}
pub(crate) fn signal_aborted(rt: &mut JsRuntime, id: ObjId, reason: JsVal) {
    consume::aborted(rt, id, reason.clone());
    pipe::aborted(rt, id, reason)
}
#[derive(Default)]
pub(crate) struct State {
    transforms: transform::State,
    read: readable::State,
    write: writable::State,
    pipes: HashMap<ObjId, pipe::Pipe>,
    consumers: HashMap<ObjId, consume::Job>,
    strategies: HashMap<ObjId, (bool, f64)>,
    sizes: Option<(ObjId, ObjId)>,
}
impl State {
    pub(crate) fn swap_realm_handles(&mut self, sizes: &mut Option<(ObjId, ObjId)>) {
        std::mem::swap(&mut self.sizes, sizes);
    }
    pub(crate) fn consumer_realms(&self) -> impl Iterator<Item = u16> + '_ {
        self.consumers.values().filter_map(|j| j.target_realm())
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &[crate::value::JsObject]) {
        if realm == 0 {
            return;
        }
        self.consumers.retain(|id, job| {
            job.target_realm() != Some(realm)
                && heap.get(id.0).is_none_or(|o| o.realm != realm)
        });
        self.pipes
            .retain(|id, _| heap.get(id.0).is_none_or(|o| o.realm != realm));
    }
    pub(crate) fn consuming(&self) -> bool {
        !self.consumers.is_empty()
    }
    pub(crate) fn roots(&self, mut visit: impl FnMut(ObjId)) {
        if let Some((a, b)) = self.sizes {
            visit(a);
            visit(b)
        }
        for p in self.pipes.keys().chain(self.consumers.keys()) {
            visit(*p)
        }
    }
    pub(crate) fn edges(&self, id: ObjId, mut visit: impl FnMut(ObjId)) {
        self.transforms.edges(id, &mut visit);
        self.read.edges(id, &mut visit);
        self.write.edges(id, &mut visit);
        if let Some(j) = self.consumers.get(&id) {
            j.edges(&mut visit)
        }
        if let Some(p) = self.pipes.get(&id) {
            p.edges(&mut visit)
        }
    }
    pub(crate) fn sweep(&mut self, live: &[bool]) {
        self.transforms.sweep(live);
        self.read.sweep(live);
        self.write.sweep(live);
        self.strategies.retain(|id, _| live[id.0]);
    }
}
#[derive(Clone, Copy)]
struct Strategy {
    high: Option<f64>,
    size: Option<ObjId>,
}
impl Strategy {
    fn parse(rt: &mut JsRuntime, v: &JsVal) -> Result<Self, JsVal> {
        let h = dict(rt, v, "highWaterMark")?;
        let high = if matches!(h, JsVal::Undefined) {
            None
        } else {
            Some(rt.number_checked(&h)?)
        };
        let size = callback(rt, v, "size")?;
        Ok(Self { high, size })
    }
    fn limit(&self, rt: &mut JsRuntime, default: f64) -> Result<f64, JsVal> {
        let h = self.high.unwrap_or(default);
        if h.is_nan() || h < 0. {
            Err(rt.throw_str("RangeError: Invalid highWaterMark"))
        } else {
            Ok(h)
        }
    }
}
fn size(rt: &mut JsRuntime, func: Option<ObjId>, v: &JsVal) -> Result<f64, JsVal> {
    let Some(f) = func else { return Ok(1.) };
    let n = rt.call_function(f, JsVal::Undefined, std::slice::from_ref(v))?;
    rt.number_checked(&n)
}
fn strategy(rt: &mut JsRuntime, a: &[JsVal], bytes: bool) -> ResultVal {
    let high = dict(rt, arg(a, 0), "highWaterMark")?;
    if matches!(high, JsVal::Undefined) {
        return Err(illegal(rt));
    }
    let high = rt.number_checked(&high)?;
    let id = instance(
        rt,
        if bytes {
            "ByteLengthQueuingStrategy"
        } else {
            "CountQueuingStrategy"
        },
    );
    rt.streams.strategies.insert(id, (bytes, high));
    Ok(JsVal::Object(id))
}
fn lookup(rt: &mut JsRuntime, t: JsVal, bytes: bool, high: bool) -> ResultVal {
    let id = require(rt, &t)?;
    let Some(&(b, n)) = rt.streams.strategies.get(&id) else {
        return Err(illegal(rt));
    };
    if b != bytes {
        return Err(illegal(rt));
    }
    if high {
        return Ok(JsVal::Number(n));
    }
    let (cnt, len) = rt.streams.sizes.unwrap();
    Ok(JsVal::Object(if b { len } else { cnt }))
}
pub(crate) fn constructor(name: &str) -> bool {
    matches!(
        name,
        "ByteLengthQueuingStrategy"
            | "CountQueuingStrategy"
            | "ReadableStream"
            | "ReadableStreamDefaultReader"
            | "ReadableStreamBYOBReader"
            | "WritableStream"
            | "WritableStreamDefaultWriter"
            | "TransformStream"
    )
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let c = rt.alloc_native_fn("size", |_, _, _| Ok(JsVal::Number(1.)));
    let b = rt.alloc_native_fn("size", |rt, _, a| rt.get_prop(arg(a, 0), "byteLength"));
    rt.heap[c.0].constructible = false;
    rt.heap[b.0].constructible = false;
    rt.heap[b.0].native_length = 1;
    rt.streams.sizes = Some((c, b));
    macro_rules! queuing {
        ($name:literal,$bytes:literal) => {{
            let p = interface(rt, $name, |rt, _, a| strategy(rt, a, $bytes));
            rt.native_getter(p, "highWaterMark", "get highWaterMark", |rt, t, _| {
                lookup(rt, t, $bytes, true)
            });
            rt.native_getter(p, "size", "get size", |rt, t, _| {
                lookup(rt, t, $bytes, false)
            });
            idl::finish(rt, $name, None, 1, "", "");
        }};
    }
    queuing!("ByteLengthQueuingStrategy", true);
    queuing!("CountQueuingStrategy", false);
    readable::install(rt);
    writable::install(rt);
    pipe::install(rt);
    transform::install(rt);
}

pub(crate) fn extract(rt: &mut JsRuntime, v: &JsVal) -> Result<Option<ObjId>, JsVal> {
    if let &JsVal::Object(o) = v
        && let Some(locked) = readable::locked(rt, o)
    {
        if locked || byte_stream::used(rt, o) {
            return Err(rt.throw_str("TypeError: Body has already been used or is locked"));
        }
        return Ok(Some(o));
    }
    Ok(None)
}
pub(crate) fn split(rt: &mut JsRuntime, id: ObjId) -> Result<(ObjId, ObjId), JsVal> {
    extract(rt, &JsVal::Object(id))?;
    let [a, b] = readable::tee::split(rt, id, true)?;
    Ok((a, b))
}
pub(crate) fn forward(rt: &mut JsRuntime, id: ObjId) -> Result<ObjId, JsVal> {
    let (input, output) = transform::identity(rt)?;
    pipe::connect(rt, id, input)?;
    Ok(output)
}
