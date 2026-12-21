//! Bounded WebCodecs video decoding. Only owned bytes and presentation metadata
//! cross the decoder thread boundary. JavaScript resources stay in the owning VM.
mod bitstream;
mod decoder;
mod frame;
mod worker;

use super::{idl, native_getter_enum as getter, resolved, throw_dom_exception as dom};
use crate::{
    JsRuntime, JsVal, ObjId, channels,
    value::{ObjectKind, PromiseState, Storage},
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

type ResultVal = Result<JsVal, JsVal>;
const MAX_CHUNK: usize = 8 * 1024 * 1024;
const MAX_BYTES: usize = 96 * 1024 * 1024;
const MAX_TIME: f64 = 9_007_199_254_740_991.0;

#[derive(Default)]
pub(crate) struct State {
    decoders: HashMap<ObjId, decoder::Handle>,
    chunks: HashMap<ObjId, Chunk>,
    frames: HashMap<ObjId, frame::Frame>,
    budget: Arc<AtomicUsize>,
    workers: Arc<AtomicUsize>,
}
impl State {
    pub(crate) fn owns(&self, id: ObjId) -> bool {
        self.decoders.contains_key(&id)
            || self.chunks.contains_key(&id)
            || self.frames.contains_key(&id)
    }
    pub(crate) fn busy(&self) -> bool {
        self.decoders.values().any(decoder::Handle::busy)
    }
    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.decoders.keys().copied()
    }
    pub(crate) fn edges(&self, id: ObjId) -> impl Iterator<Item = ObjId> + '_ {
        self.decoders
            .get(&id)
            .into_iter()
            .flat_map(decoder::Handle::edges)
    }
    pub(crate) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        for (&id, d) in &self.decoders {
            if d.busy() {
                mark(id)
            }
        }
    }
    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        let live = |id: &ObjId| marked.get(id.0) == Some(&true);
        self.chunks.retain(|id, _| live(id));
        self.frames.retain(|id, _| live(id));
        self.decoders.retain(|id, _| live(id));
    }
}

// Account the underlying allocation once, including retained clones, submitted
// chunks, pending output frames and old workers shutting down after reset().
struct Bytes {
    data: Vec<u8>,
    budget: Arc<AtomicUsize>,
}
impl Bytes {
    fn new(data: Vec<u8>, budget: &Arc<AtomicUsize>) -> Option<Arc<Self>> {
        budget
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(data.capacity()).filter(|n| *n <= MAX_BYTES)
            })
            .ok()?;
        Some(Arc::new(Self {
            data,
            budget: budget.clone(),
        }))
    }
}
impl Drop for Bytes {
    fn drop(&mut self) {
        self.budget
            .fetch_sub(self.data.capacity(), Ordering::Relaxed);
    }
}

fn invalid(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: Invalid WebCodecs argument")
}
fn state_error(rt: &mut JsRuntime) -> JsVal {
    dom(rt, 11, "InvalidStateError")
}
fn quota(rt: &mut JsRuntime) -> JsVal {
    dom(rt, 22, "QuotaExceededError")
}
fn unsupported(rt: &mut JsRuntime) -> JsVal {
    dom(rt, 9, "NotSupportedError")
}
fn promise(rt: &mut JsRuntime, r: ResultVal) -> ResultVal {
    Ok(match r {
        Ok(v) => resolved(rt, v),
        Err(e) => JsVal::Object(rt.create_promise(PromiseState::Rejected(e))),
    })
}
fn object(rt: &mut JsRuntime, v: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = v {
        Ok(*id)
    } else {
        Err(invalid(rt))
    }
}
fn first(args: &[JsVal]) -> &JsVal {
    args.first().unwrap_or(&JsVal::Undefined)
}
fn integer(rt: &mut JsRuntime, val: &JsVal, min: f64, max: f64) -> Result<f64, JsVal> {
    let n = rt.number_checked(val)?.trunc();
    if n >= min && n <= max {
        Ok(n)
    } else {
        Err(invalid(rt))
    }
}
fn stamp(rt: &mut JsRuntime, init: &JsVal) -> Result<Stamp, JsVal> {
    let ts = rt.get_prop(init, "timestamp")?;
    let timestamp = integer(rt, &ts, -MAX_TIME, MAX_TIME)? as i64;
    let duration = rt.get_prop(init, "duration")?;
    let duration = if matches!(duration, JsVal::Undefined) {
        None
    } else {
        Some(integer(rt, &duration, 0., MAX_TIME)? as i64)
    };
    Ok(Stamp {
        timestamp,
        duration,
    })
}
fn size(rt: &mut JsRuntime, init: &JsVal, x: &str, y: &str) -> Result<Option<(u32, u32)>, JsVal> {
    let a = rt.get_prop(init, x)?;
    let b = rt.get_prop(init, y)?;
    if matches!((&a, &b), (JsVal::Undefined, JsVal::Undefined)) {
        return Ok(None);
    }
    Ok(Some((
        integer(rt, &a, 1., u32::MAX as f64)? as u32,
        integer(rt, &b, 1., u32::MAX as f64)? as u32,
    )))
}
fn view(rt: &mut JsRuntime, v: &JsVal) -> Result<(Storage, usize, usize), JsVal> {
    let id = object(rt, v)?;
    match &rt.heap[id.0].kind {
        ObjectKind::ArrayBuffer(b) if !rt.buffer_limits(b).detached => {
            return Ok((b.clone(), 0, b.len()));
        }
        ObjectKind::TypedArray { view, kind } => {
            if let Some(bytes) = rt.view_bytes(view) {
                let stride = kind.bytes_per_element();
                return Ok((
                    view.buffer.clone(),
                    view.byte_offset,
                    bytes / stride * stride,
                ));
            }
        }
        ObjectKind::DataView { view } => {
            if let Some(bytes) = rt.view_bytes(view) {
                return Ok((view.buffer.clone(), view.byte_offset, bytes));
            }
        }
        _ => {}
    }
    Err(invalid(rt))
}
fn destination(rt: &mut JsRuntime, v: &JsVal, len: usize) -> Result<(Storage, usize), JsVal> {
    let (buf, at, available) = view(rt, v)?;
    if available < len {
        return Err(invalid(rt));
    }
    rt.require_mutable(&buf)?;
    Ok((buf, at))
}
fn transfers(rt: &mut JsRuntime, init: &JsVal) -> Result<Vec<ObjId>, JsVal> {
    let list = rt.get_prop(init, "transfer")?;
    if matches!(list, JsVal::Undefined) {
        return Ok(vec![]);
    }
    let mut result = vec![];
    rt.collect_iterated_with(&list, |rt, item| {
        let id = object(rt, &item)?;
        if result.len() >= 128 || result.contains(&id) {
            return Err(dom(rt, 25, "DataCloneError"));
        }
        result.push(id);
        Ok(())
    })?;
    if result.iter().any(|&id| !rt.transferable(id)) {
        return Err(dom(rt, 25, "DataCloneError"));
    }
    Ok(result)
}

#[derive(Clone, Copy)]
struct Stamp {
    timestamp: i64,
    duration: Option<i64>,
}
impl Stamp {
    fn duration(self) -> JsVal {
        self.duration
            .map_or(JsVal::Null, |n| JsVal::Number(n as f64))
    }
}
#[derive(Clone)]
struct Chunk {
    data: Arc<Bytes>,
    stamp: Stamp,
    key: bool,
}
fn create_chunk(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let init = first(args);
    object(rt, init)?;
    let t = rt.get_prop(init, "type")?;
    let key = match &*rt.checked_text(&t)? {
        "key" => true,
        "delta" => false,
        _ => return Err(invalid(rt)),
    };
    let stamp = stamp(rt, init)?;
    let data = rt.get_prop(init, "data")?;
    let detach = transfers(rt, init)?;
    let (buf, at, len) = view(rt, &data)?;
    if len > MAX_CHUNK {
        return Err(quota(rt));
    }
    let data =
        Bytes::new(buf.copy(at..at + len), &rt.video_codecs.budget).ok_or_else(|| quota(rt))?;
    for id in detach {
        rt.take_buffer(id);
    }
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces["EncodedVideoChunk"]),
        ObjectKind::Ordinary,
    );
    rt.video_codecs
        .chunks
        .insert(id, Chunk { data, key, stamp });
    Ok(JsVal::Object(id))
}
fn chunk(rt: &mut JsRuntime, v: &JsVal) -> Result<Chunk, JsVal> {
    let id = object(rt, v)?;
    rt.video_codecs
        .chunks
        .get(&id)
        .cloned()
        .ok_or_else(|| invalid(rt))
}
pub(super) fn install(rt: &mut JsRuntime) {
    if !crate::webcrypto::is_secure_context(rt) {
        return;
    }
    let (_, p) = channels::interface(rt, "EncodedVideoChunk", create_chunk, false);
    getter(rt, p, "type", "get type", |rt, t, _| {
        Ok(JsVal::str(if chunk(rt, &t)?.key { "key" } else { "delta" }))
    });
    getter(rt, p, "timestamp", "get timestamp", |rt, t, _| {
        Ok(JsVal::Number(chunk(rt, &t)?.stamp.timestamp as f64))
    });
    getter(rt, p, "duration", "get duration", |rt, t, _| {
        Ok(chunk(rt, &t)?.stamp.duration())
    });
    getter(rt, p, "byteLength", "get byteLength", |rt, t, _| {
        Ok(JsVal::Number(chunk(rt, &t)?.data.data.len() as f64))
    });
    rt.set_native_method(p, "copyTo", |rt, t, a| {
        let bytes = chunk(rt, &t)?.data;
        let (dst, at) = destination(rt, first(a), bytes.data.len())?;
        dst.write(at, &bytes.data);
        Ok(JsVal::Undefined)
    });
    idl::finish(rt, "EncodedVideoChunk", None, 1, "copyTo", "");
    frame::install(rt);
    decoder::install(rt);
}
pub(crate) use decoder::tick;
