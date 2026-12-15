//! Stream byte queues own their buffers. A BYOB read transfers the whole
//! backing store, preserving the view type and offset. Only the region made
//! available to the source is writable through a pending request.
use super::*;
use crate::value::{BufferView, Storage, TypedKind};
use std::rc::Rc;

mod controller;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
#[derive(Default)]
pub(in crate::streams::readable) struct State {
    pub(super) queues: HashMap<ObjId, Queue>,
    requests: HashMap<ObjId, Option<(ObjId, ObjId)>>,
}
#[derive(Default)]
pub(super) struct Queue {
    pub(super) auto: Option<usize>,
    pub(super) data: Option<(Rc<Vec<u8>>, usize)>,
    chunks: VecDeque<Span>,
    into: VecDeque<Descriptor>,
    request: Option<ObjId>,
}
impl Queue {
    pub(super) fn empty(&self) -> bool {
        self.into.is_empty()
    }
}
#[derive(Clone)]
struct Span {
    buffer: Storage,
    start: usize,
    len: usize,
}
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Default,
    Byob,
    Released,
}
struct Descriptor {
    span: Span,
    capacity: usize,
    kind: Option<TypedKind>,
    mode: Mode,
    filled: usize,
    minimum: usize,
}
impl Descriptor {
    fn width(&self) -> usize {
        self.kind.map_or(1, |k| k.bytes_per_element())
    }
    fn remaining(&self) -> Span {
        Span {
            buffer: self.span.buffer.clone(),
            start: self.span.start + self.filled,
            len: self.span.len - self.filled,
        }
    }
}
impl State {
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(q) = self.queues.get(&id)
            && let Some(r) = q.request
        {
            visit(r)
        }
        if let Some(Some((s, v))) = self.requests.get(&id) {
            visit(*s);
            visit(*v)
        }
    }
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.queues.retain(|o, _| live[o.0]);
        self.requests.retain(|o, _| live[o.0]);
    }
    fn invalidate(&mut self, id: ObjId) {
        if let Some(r) = self.queues.get_mut(&id).unwrap().request.take() {
            self.requests.insert(r, None);
        }
    }
    pub(super) fn clear(&mut self, id: ObjId) {
        self.invalidate(id);
        self.queues.insert(id, Queue::default());
    }
    pub(super) fn release(&mut self, id: ObjId) {
        // Keep the descriptor already in the hands of the underlying source.
        // Its eventual response must be available to the next reader.
        let q = self.queues.get_mut(&id).unwrap();
        q.into.truncate(1);
        if let Some(d) = q.into.front_mut() {
            d.mode = Mode::Released
        }
    }
}
fn queue(rt: &JsRuntime, id: ObjId) -> &Queue {
    &rt.streams.read.binary.queues[&id]
}
fn queue_mut(rt: &mut JsRuntime, id: ObjId) -> &mut Queue {
    rt.streams.read.binary.queues.get_mut(&id).unwrap()
}
fn range(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("RangeError: Byte stream buffer size or offset")
}
fn transfer(rt: &mut JsRuntime, b: &Storage) -> Result<Storage, JsVal> {
    let id = rt.register_buffer(b.clone(), None);
    let data = rt.take_buffer(id).ok_or_else(|| illegal(rt))?;
    Ok(data.into())
}
fn view(rt: &mut JsRuntime, v: &JsVal) -> Result<(Span, Option<TypedKind>), JsVal> {
    let id = require(rt, v)?;
    let (view, kind) = match &rt.heap[id.0].kind {
        ObjectKind::TypedArray { view, kind } => (view, Some(*kind)),
        ObjectKind::DataView { view } => (view, None),
        _ => return Err(illegal(rt)),
    };
    if view.buffer.is_shared() || rt.buffer_limits(&view.buffer).maximum.is_some() {
        return Err(illegal(rt));
    }
    let Some(bytes) = rt.view_bytes(view) else {
        return Err(illegal(rt));
    };
    Ok((
        Span {
            buffer: view.buffer.clone(),
            start: view.byte_offset,
            len: bytes,
        },
        kind,
    ))
}
fn wrap(rt: &mut JsRuntime, span: Span, kind: Option<TypedKind>) -> JsVal {
    let view = BufferView {
        buffer: span.buffer,
        byte_offset: span.start,
        byte_length: Some(span.len),
    };
    let slot = if let Some(kind) = kind {
        ObjectKind::TypedArray { kind, view }
    } else {
        ObjectKind::DataView { view }
    };
    JsVal::Object(rt.alloc_obj(None, slot))
}
fn byte_view(rt: &mut JsRuntime, span: Span) -> JsVal {
    wrap(rt, span, Some(TypedKind::Uint8))
}
fn uint(rt: &mut JsRuntime, v: &JsVal) -> Result<usize, JsVal> {
    let n = rt.number_checked(v)?.trunc();
    if !(0.0..18446744073709551616.).contains(&n) {
        return Err(illegal(rt));
    }
    Ok(n as usize)
}
fn next(rt: &mut JsRuntime, reader: ObjId) -> Result<ObjId, JsVal> {
    if rt.streams.read.readers[&reader].requests.len() >= LIMIT {
        return Err(range(rt));
    }
    let p = pending(rt);
    rt.streams
        .read
        .readers
        .get_mut(&reader)
        .unwrap()
        .requests
        .push_back(p);
    Ok(p)
}
fn deliver(rt: &mut JsRuntime, r: ObjId, v: JsVal, done: bool) {
    if let Some(p) = rt
        .streams
        .read
        .readers
        .get_mut(&r)
        .unwrap()
        .requests
        .pop_front()
    {
        let v = pair(rt, r, v, done);
        settle(rt, p, Ok(v))
    }
}
fn immediate(rt: &mut JsRuntime, r: ObjId, v: JsVal) -> ResultVal {
    let p = pending(rt);
    let v = pair(rt, r, v, true);
    settle(rt, p, Ok(v));
    Ok(JsVal::Object(p))
}
pub(super) fn read_default(rt: &mut JsRuntime, id: ObjId, r: ObjId) -> ResultVal {
    if rt.streams.read.streams[&id].ended {
        return immediate(rt, r, JsVal::Undefined);
    }
    if queue(rt, id).chunks.is_empty()
        && let Some(n) = queue(rt, id).auto
    {
        let q = queue(rt, id);
        if n > MAX_BYTES / (q.into.len() + 1) || q.into.len() >= LIMIT {
            return Err(range(rt));
        }
        let mut data = Vec::new();
        if data.try_reserve_exact(n).is_err() {
            return Err(range(rt));
        }
        data.resize(n, 0u8);
        let span = Span {
            buffer: data.into(),
            start: 0,
            len: n,
        };
        queue_mut(rt, id).into.push_back(Descriptor {
            span,
            capacity: n,
            kind: Some(TypedKind::Uint8),
            mode: Mode::Default,
            filled: 0,
            minimum: 1,
        });
    }
    let p = next(rt, r)?;
    pump(rt, id);
    Ok(JsVal::Object(p))
}
fn read_into(rt: &mut JsRuntime, r: ObjId, v: &JsVal, min: usize) -> ResultVal {
    let (mut span, kind) = view(rt, v)?;
    let bpe = kind.map_or(1, |k| k.bytes_per_element());
    if span.len == 0 || min == 0 {
        return Err(illegal(rt));
    }
    if min > span.len / bpe {
        return Err(range(rt));
    }
    let Some(id) = rt.streams.read.readers[&r].stream else {
        return Err(illegal(rt));
    };
    let s = rt.streams.read.streams.get_mut(&id).unwrap();
    s.disturbed = true;
    if let Some(e) = s.reason.clone() {
        return Err(e);
    }
    let ended = s.ended;
    if queue(rt, id).into.len() >= LIMIT {
        return Err(range(rt));
    }
    let capacity = span.buffer.len();
    span.buffer = transfer(rt, &span.buffer)?;
    if ended && queue(rt, id).into.is_empty() {
        span.len = 0;
        let v = wrap(rt, span, kind);
        return immediate(rt, r, v);
    }
    let p = next(rt, r)?;
    queue_mut(rt, id).into.push_back(Descriptor {
        span,
        capacity,
        kind,
        mode: Mode::Byob,
        filled: 0,
        minimum: min * bpe,
    });
    pump(rt, id);
    Ok(JsVal::Object(p))
}
fn push(rt: &mut JsRuntime, id: ObjId, span: Span) -> Result<(), JsVal> {
    if span.len == 0 {
        return Ok(());
    }
    if queue(rt, id).chunks.len() >= LIMIT
        || rt.streams.read.streams[&id].weight + span.len as f64 > MAX_BYTES as f64
    {
        let e = range(rt);
        error(rt, id, e.clone());
        return Err(e);
    }
    rt.streams.read.streams.get_mut(&id).unwrap().weight += span.len as f64;
    queue_mut(rt, id).chunks.push_back(span);
    Ok(())
}
fn copy(span: &Span, start: usize, len: usize) -> Span {
    let at = span.start + start;
    Span {
        buffer: span.buffer.borrow()[at..at + len].to_vec().into(),
        start: 0,
        len,
    }
}
fn detach(rt: &mut JsRuntime, id: ObjId) -> Result<(), JsVal> {
    let Some(d) = queue(rt, id).into.front() else {
        return Ok(());
    };
    let b = d.span.buffer.clone();
    let buffer = transfer(rt, &b)?;
    rt.streams.read.binary.invalidate(id);
    let q = queue_mut(rt, id);
    let d = q.into.front_mut().unwrap();
    d.span.buffer = buffer;
    if d.mode == Mode::Released {
        let d = q.into.pop_front().unwrap();
        if d.filled > 0 {
            push(rt, id, copy(&d.span, 0, d.filled))?
        }
    }
    Ok(())
}
pub(super) fn enqueue(rt: &mut JsRuntime, id: ObjId, chunk: JsVal) -> ResultVal {
    let (mut span, _) = view(rt, &chunk)?;
    if span.len == 0 {
        return Err(illegal(rt));
    }
    span.buffer = transfer(rt, &span.buffer)?;
    detach(rt, id)?;
    push(rt, id, span)?;
    pump(rt, id);
    Ok(JsVal::Undefined)
}
fn fill(q: &mut Queue, available: usize) -> (usize, bool) {
    let d = q.into.front_mut().unwrap();
    let max = d.span.len.min(d.filled + available);
    let aligned = max - max % d.width();
    let ready = aligned >= d.minimum;
    let to_copy = if ready { aligned } else { max } - d.filled;
    let mut remain = to_copy;
    while remain != 0 {
        let chunk = q.chunks.front_mut().unwrap();
        let n = remain.min(chunk.len);
        let to = d.span.start + d.filled;
        d.span.buffer.local_mut()[to..to + n]
            .copy_from_slice(&chunk.buffer.borrow()[chunk.start..chunk.start + n]);
        d.filled += n;
        remain -= n;
        chunk.start += n;
        chunk.len -= n;
        if chunk.len == 0 {
            q.chunks.pop_front();
        }
    }
    (to_copy, ready)
}
fn commit(rt: &mut JsRuntime, r: ObjId, mut d: Descriptor, done: bool) {
    d.span.len = d.filled;
    let view = wrap(rt, d.span, d.kind);
    deliver(rt, r, view, done)
}
fn fill_pending(rt: &mut JsRuntime, id: ObjId, r: ObjId) {
    // The result object is thenable if script patches Object.prototype.
    // Move every filled descriptor out of the queue before resolving any
    // promises, so nested script cannot observe or modify a finished view.
    let mut ready = Vec::new();
    let state = &mut rt.streams.read;
    let s = state.streams.get_mut(&id).unwrap();
    let q = state.binary.queues.get_mut(&id).unwrap();
    let reader = state.readers.get_mut(&r).unwrap();
    while s.weight > 0. && !reader.requests.is_empty() {
        let Some(d) = q.into.front() else { break };
        if d.mode == Mode::Released || d.span.buffer.len() != d.capacity {
            break;
        }
        let (n, filled) = fill(q, s.weight as usize);
        s.weight -= n as f64;
        if !filled {
            break;
        }
        let mut d = q.into.pop_front().unwrap();
        d.span.len = d.filled;
        ready.push((reader.requests.pop_front().unwrap(), d));
    }
    for (p, d) in ready {
        let value = wrap(rt, d.span, d.kind);
        let v = pair(rt, r, value, false);
        settle(rt, p, Ok(v))
    }
}
fn pump(rt: &mut JsRuntime, id: ObjId) {
    // One input chunk can fill many requests or just a portion of a view.
    // Promise resolution may itself execute script, so re-check state.
    loop {
        let s = &rt.streams.read.streams[&id];
        if s.ended {
            return;
        }
        let Some(r) = s.reader else { break };
        let reader = &rt.streams.read.readers[&r];
        if reader.requests.is_empty() || s.weight == 0. {
            break;
        }
        if reader.byob {
            fill_pending(rt, id, r);
            break;
        } else {
            let q = queue_mut(rt, id);
            if q.into.front().is_some_and(|d| d.mode == Mode::Default) {
                q.into.pop_front();
            }
            let span = q.chunks.pop_front().unwrap();
            rt.streams.read.streams.get_mut(&id).unwrap().weight -= span.len as f64;
            let v = byte_view(rt, span);
            deliver(rt, r, v, false)
        }
    }
    let s = &rt.streams.read.streams[&id];
    if s.close_requested && s.weight == 0. {
        if queue(rt, id).into.front().is_some_and(|d| d.filled != 0) {
            let e = illegal(rt);
            error(rt, id, e)
        } else {
            close(rt, id)
        }
    } else {
        pull(rt, id)
    }
}
pub(super) fn request_close(rt: &mut JsRuntime, id: ObjId) -> ResultVal {
    if rt.streams.read.streams[&id].weight != 0. {
        rt.streams
            .read
            .streams
            .get_mut(&id)
            .unwrap()
            .close_requested = true;
    } else if queue(rt, id)
        .into
        .front()
        .is_some_and(|d| d.filled % d.width() != 0)
    {
        let e = illegal(rt);
        error(rt, id, e.clone());
        return Err(e);
    } else {
        close(rt, id)
    }
    Ok(JsVal::Undefined)
}
// A live network body has no external JS controller. Keep the usual byte
// stream machinery for BYOB descriptors, pending reads, cancellation and tee.
pub(crate) fn incoming(rt: &mut JsRuntime) -> ObjId {
    let (id, _) = super::make(
        rt,
        None,
        None,
        None,
        Strategy {
            high: Some(0.),
            size: None,
        },
        true,
    );
    let s = rt.streams.read.streams.get_mut(&id).unwrap();
    s.started = true;
    id
}
pub(crate) fn receiving(rt: &JsRuntime, id: ObjId) -> bool {
    rt.streams.read.streams.get(&id).is_some_and(Stream::open)
}
pub(crate) fn receive_network(rt: &mut JsRuntime, id: ObjId, chunk: Vec<u8>) {
    if !receiving(rt, id) || chunk.is_empty() {
        return;
    }
    let span = Span {
        start: 0,
        len: chunk.len(),
        buffer: chunk.into(),
    };
    if let Err(e) = detach(rt, id).and_then(|_| push(rt, id, span)) {
        error(rt, id, e);
    } else {
        pump(rt, id);
    }
}
pub(crate) fn finish_incoming(rt: &mut JsRuntime, id: ObjId, reason: Option<JsVal>) {
    if !receiving(rt, id) {
        return;
    }
    if let Some(reason) = reason {
        error(rt, id, reason)
    } else {
        end_source(rt, id)
    }
}
// Buffered HTTP and Blob bodies have an immutable, shareable allocation.
pub(crate) fn make(rt: &mut JsRuntime, data: Rc<Vec<u8>>) -> ObjId {
    let id = incoming(rt);
    let s = rt.streams.read.streams.get_mut(&id).unwrap();
    s.ended = data.is_empty();
    queue_mut(rt, id).data = Some((data, 0));
    id
}
pub(crate) fn used(rt: &JsRuntime, id: ObjId) -> bool {
    rt.streams
        .read
        .streams
        .get(&id)
        .is_some_and(|s| s.disturbed)
}
pub(crate) fn data(rt: &mut JsRuntime, id: ObjId, consume: bool) -> Result<Rc<Vec<u8>>, JsVal> {
    if !used(rt, id)
        && locked(rt, id) == Some(false)
        && let Some((data, _)) = rt
            .streams
            .read
            .binary
            .queues
            .get(&id)
            .and_then(|q| q.data.clone())
    {
        if consume {
            acquire_internal(rt, id)?;
            rt.streams.read.streams.get_mut(&id).unwrap().disturbed = true;
            rt.streams.read.binary.clear(id);
            close(rt, id);
        }
        return Ok(data);
    }
    Err(rt.throw_str("TypeError: Body has already been used or is locked"))
}
pub(super) fn supply(rt: &mut JsRuntime, id: ObjId) {
    while demand(rt, id) {
        let Some((data, pos)) = &mut queue_mut(rt, id).data else {
            break;
        };
        let end = (*pos + CHUNK).min(data.len());
        let span = Span {
            buffer: data[*pos..end].to_vec().into(),
            start: 0,
            len: end - *pos,
        };
        let done = end == data.len();
        *pos = end;
        if let Err(e) = detach(rt, id).and_then(|_| push(rt, id, span)) {
            error(rt, id, e);
            break;
        }
        pump(rt, id);
        if done {
            queue_mut(rt, id).data = None;
            end_source(rt, id);
            break;
        }
    }
    let s = rt.streams.read.streams.get_mut(&id).unwrap();
    s.pulling = false;
    s.again = false;
}
pub(super) fn end_source(rt: &mut JsRuntime, id: ObjId) {
    if request_close(rt, id).is_ok() && rt.streams.read.streams[&id].ended {
        controller::respond_closed(rt, id)
    }
}
pub(super) fn install(rt: &mut JsRuntime) {
    controller::install(rt)
}

pub(super) fn duplicate(rt: &mut JsRuntime, v: &JsVal) -> ResultVal {
    let (span, _) = view(rt, v)?;
    Ok(byte_view(rt, copy(&span, 0, span.len)))
}

// A byte tee can forward a branch's destination to the original source.
// No second buffer of that size is allocated. The other branch receives
// a copy of just the bytes produced by this read.
pub(super) fn destination(rt: &mut JsRuntime, id: ObjId) -> Option<JsVal> {
    let d = queue(rt, id).into.front()?;
    if d.mode == Mode::Released {
        return None;
    }
    let span = d.remaining();
    Some(byte_view(rt, span))
}
pub(super) fn forward(rt: &mut JsRuntime, reader: ObjId, view: JsVal) -> ResultVal {
    read_into(rt, reader, &view, 1)
}
pub(super) fn receive(rt: &mut JsRuntime, id: ObjId, chunk: &JsVal, done: bool) -> ResultVal {
    let (span, _) = view(rt, chunk)?;
    let Some(d) = queue(rt, id).into.front() else {
        return Err(illegal(rt));
    };
    if span.start != d.span.start + d.filled
        || span.buffer.len() != d.capacity
        || span.len > d.span.len - d.filled
    {
        return Err(range(rt));
    }
    let buffer = transfer(rt, &span.buffer)?;
    if done {
        queue_mut(rt, id).into.front_mut().unwrap().span.buffer = buffer;
        return Ok(JsVal::Undefined);
    }
    controller::accept(rt, id, buffer, span.len, false)
}

pub(crate) fn buffered(rt: &JsRuntime, id: ObjId) -> bool {
    rt.streams
        .read
        .binary
        .queues
        .get(&id)
        .is_some_and(|q| q.data.is_some())
}
