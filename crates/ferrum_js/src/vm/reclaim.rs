//! Incremental destruction of inert data *after* reachability is decided.
//! Only the owning VM touches this queue. Object IDs in discarded values
//! are inert integers and must never be traced or dereferenced again.
use super::*;
use std::mem::size_of;
use std::time::Duration;

#[cfg(test)]
mod tests;
pub mod generational;

pub use generational::{
    GenerationalGcStats, GenerationalState, IncrementalPhaseSnapshot, MinorGcStats,
};

const MIN_DEAD: usize = 8192;
const MAX_BUFFERS: usize = 65_536;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_BUFFER_BYTES: usize = 32 * 1024;
const MAX_ARRAY_LEN: usize = 256;
const GROUP: usize = 32;

enum Buffer {
    Properties(usize, Slots<PropSlot, JsString>),
    Array(usize, ArrayPayload),
}

impl Buffer {
    fn release(self) -> usize {
        match self {
            Self::Properties(cost, props) => {
                drop(props);
                cost
            }
            Self::Array(cost, values) => {
                drop(values);
                cost
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    work: VecDeque<Buffer>,
    /// Wholly dead object-arena pages awaiting their destructors. They are
    /// drained outside the GC pause to keep collection latency bounded.
    chunks: VecDeque<Box<HeapChunk>>,
    bytes: usize,
}

// Object references do not own their targets. Keep symbols, accessors,
// and any unknown storage on the immediate path. Charge shared string
// allocations in full even if multiple properties share the same data.
#[inline]
fn charge(bytes: usize, value: &JsVal) -> Option<usize> {
    let n = match value {
        JsVal::Object(_) | JsVal::Null | JsVal::Undefined | JsVal::Bool(_) | JsVal::Number(_) => {
            bytes
        }
        JsVal::Str(s) => bytes.saturating_add(s.buffer_bytes()),
        _ => return None,
    };
    (n <= MAX_BUFFER_BYTES).then_some(n)
}

impl Queue {
    pub(super) fn busy(&self) -> bool {
        !self.work.is_empty() || !self.chunks.is_empty()
    }

    pub(super) fn pending_buffers(&self) -> usize {
        self.work.len()
    }

    pub(super) fn pending_chunks(&self) -> usize {
        self.chunks.len()
    }

    /// Bytes still held by the deferred-release queue: retired property and
    /// array buffers plus whole object-arena pages waiting for destruction.
    pub(super) fn pending_bytes(&self) -> u64 {
        let pages = (self.chunks.len() as u64)
            .saturating_mul(HeapArena::page_allocation_bytes() as u64);
        (self.bytes as u64).saturating_add(pages)
    }

    pub(super) fn has_pending_chunks(&self) -> bool {
        !self.chunks.is_empty()
    }

    // A collection may have reserved space but found only ineligible
    // objects. Do not keep an empty multi-megabyte ring in an idle realm.
    pub(super) fn release_if_empty(&mut self) {
        if self.work.is_empty() {
            debug_assert_eq!(self.bytes, 0);
            self.work = VecDeque::new();
        }
        if self.chunks.is_empty() {
            self.chunks = VecDeque::new();
        }
    }

    pub(super) fn prepare(&mut self, dead: usize) -> bool {
        if dead < MIN_DEAD || self.work.len() == MAX_BUFFERS {
            return false;
        }
        self.work
            .try_reserve_exact(dead.min(MAX_BUFFERS - self.work.len()))
            .is_ok()
    }

    pub(super) fn enqueue_chunk(&mut self, chunk: Box<HeapChunk>) {
        self.chunks.push_back(chunk);
    }

    // Take only the vector, never the cell, a closure, a host handle, a
    // typed array store, or a WeakRef/registry. The original slot can be
    // cleared and reused immediately, including before the next tick.
    pub(super) fn detach(&mut self, cell: &mut JsObject, keep_props: bool) {
        if self.work.len() == MAX_BUFFERS || self.bytes >= MAX_BYTES || !cell.alive {
            return;
        }
        let remaining = MAX_BYTES - self.bytes;
        match &mut cell.kind {
            ObjectKind::Ordinary
                if !cell.props.is_empty()
                    && cell.props.is_small()
                    && (!keep_props || cell.props.capacity() > 8) =>
            {
                let size = cell
                    .props
                    .capacity()
                    .saturating_mul(size_of::<(JsString, PropSlot)>());
                if size > remaining.min(MAX_BUFFER_BYTES) {
                    return;
                }
                let Some(n) = cell.props.iter().try_fold(size, |bytes, (key, slot)| {
                    if slot.functions.is_some() || slot.accessor {
                        return None;
                    }
                    charge(bytes.saturating_add(key.buffer_bytes()), &slot.value)
                }) else {
                    return;
                };
                if n <= remaining {
                    self.work
                        .push_back(Buffer::Properties(n, std::mem::take(&mut cell.props)));
                    self.bytes += n;
                }
            }
            ObjectKind::Array(items) if !items.is_empty() && items.len() <= MAX_ARRAY_LEN => {
                let size = items.heap_bytes();
                if size == 0 || size > remaining.min(MAX_BUFFER_BYTES) {
                    return;
                }
                let Some(n) = items.iter().try_fold(size, |bytes, item| charge(bytes, &item))
                else {
                    return;
                };
                if n <= remaining {
                    self.work.push_back(Buffer::Array(n, std::mem::take(items)));
                    self.bytes += n;
                }
            }
            _ => {}
        }
    }

    fn drain(&mut self, deadline: Instant) {
        while let Some(chunk) = self.chunks.pop_front() {
            drop(chunk);
            if Instant::now() >= deadline
                || crate::interrupt::requested()
                || crate::interrupt::yield_requested()
            {
                self.release_if_empty();
                return;
            }
        }
        while !self.work.is_empty() {
            for _ in 0..GROUP {
                let Some(buffer) = self.work.pop_front() else {
                    break;
                };
                self.bytes -= buffer.release();
            }
            if Instant::now() >= deadline
                || crate::interrupt::requested()
                || crate::interrupt::yield_requested()
            {
                break;
            }
        }
        self.release_if_empty();
    }
}

impl JsRuntime {
    pub(super) fn reclaim_slice(&mut self, scrolling: bool) {
        if !self.gc_reclaim.busy()
            || self.call_depth != 0
            || crate::interrupt::requested()
            || crate::interrupt::yield_requested()
        {
            return;
        }
        self.with_perf_stage(
            PerfStage::JsGc,
            |rt| {
                format!(
                    "GC release ({} buffers, {} pages)",
                    rt.gc_reclaim.work.len(),
                    rt.gc_reclaim.chunks.len()
                )
            },
            |rt| {
                rt.gc_reclaim.drain(
                    Instant::now() + Duration::from_micros(if scrolling { 250 } else { 1000 }),
                )
            },
        );
    }
}
