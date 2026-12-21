//! Move response fragments from a worker or IPC thread to the document.
//! Never run script or hold the inbox lock while invoking a JS callback.
use super::*;
use ferrum_net::{ResponsePart, ResponseReceiver};
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct Batch {
    uploaded: Option<usize>,
    head: Option<HttpResponse>,
    chunks: VecDeque<Vec<u8>>,
    offset: usize,
}
impl Batch {
    pub(super) fn peek_head(&self) -> Option<&HttpResponse> {
        self.head.as_ref()
    }
    pub(super) fn queued_bytes(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum::<usize>() - self.offset
    }
}
pub(super) type Inbox = Arc<Mutex<Batch>>;

pub(super) fn attach(
    p: &mut Pending,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
) -> ResponseReceiver {
    let inbox = Inbox::default();
    p.incoming = Some(inbox.clone());
    let alive = Arc::downgrade(&p.alive);
    Arc::new(move |part| {
        if alive.upgrade().is_none() {
            return false;
        }
        let notify = {
            let mut q = inbox.lock().unwrap_or_else(|e| e.into_inner());
            match part {
                ResponsePart::Uploaded(n) => {
                    q.uploaded = Some(n);
                    true
                }
                ResponsePart::Headers(r) => {
                    q.head = Some(r);
                    true
                }
                ResponsePart::Bytes(bytes) => {
                    // The transport bounds total decoded bytes. Coalesce adjacent
                    // small reads within one tick to bound queue overhead too.
                    if let Some(last) = q.chunks.back_mut()
                        && last.len() + bytes.len() <= 64 * 1024
                    {
                        let had = !bytes.is_empty();
                        last.extend_from_slice(&bytes);
                        had
                    } else if !bytes.is_empty() {
                        q.chunks.push_back(bytes);
                        true
                    } else {
                        false
                    }
                }
            }
        };
        if notify && let Some(wake) = &waker {
            wake();
        }
        true
    })
}

// A network callback may carry a whole cached response. Keep the transport
// allocation and a cursor, rather than repeatedly copying the entire tail.
const SLICE_BYTES: usize = 64 * 1024;

enum Part {
    Upload(usize),
    Headers(HttpResponse),
    Data(Vec<u8>),
}

impl Batch {
    fn pop(&mut self, bytes: usize) -> Option<Part> {
        if let Some(n) = self.uploaded.take() {
            return Some(Part::Upload(n));
        }
        if let Some(head) = self.head.take() {
            return Some(Part::Headers(head));
        }
        let first = self.chunks.front()?;
        let limit = SLICE_BYTES.min(bytes);
        if self.offset == 0 && first.len() <= limit {
            return self.chunks.pop_front().map(Part::Data);
        }
        let end = (self.offset + limit).min(first.len());
        let out = first[self.offset..end].to_vec();
        if end == first.len() {
            self.offset = 0;
            self.chunks.pop_front();
        } else {
            self.offset = end;
        }
        Some(Part::Data(out))
    }
}

// Exactly one delivery unit. The outer loop rechecks the shared frame
// deadline, cancellation and the agent's Promise checkpoint between units.
pub(super) fn deliver(rt: &mut JsRuntime, id: u64, bytes: &mut usize) -> bool {
    let Some(p) = rt.requests.pending.get(&id) else {
        return false;
    };
    let Some(inbox) = &p.incoming else {
        return false;
    };
    let (realm, owner, xhr) = (p.realm, p.owner, p.xhr);
    if xhr && !rt.is_live_context_realm(realm) {
        rt.requests.cancel(id, &mut rt.transfers);
        return true;
    }
    if let Some(stream) = p.stream
        && !byte_stream::receiving(rt, stream)
    {
        rt.requests.cancel(id, &mut rt.transfers);
        return true;
    }
    let part = {
        let mut batch = inbox.lock().unwrap_or_else(|e| e.into_inner());
        // Coalesce the first upload notification only when a short XHR
        // timeout is imminent and the final status is not known yet.
        if xhr
            && batch.uploaded.is_some()
            && batch.head.is_none()
            && p.done.get().is_none()
            && p.deadline.is_some_and(|d| {
                d.saturating_duration_since(Instant::now()) <= Duration::from_millis(100)
            })
        {
            return false;
        }
        batch.pop(*bytes)
    };
    let Some(part) = part else { return false };
    if matches!(part, Part::Upload(_)) && !xhr {
        return true;
    }
    rt.with_realm(realm, |rt| {
        rt.begin_task();
        match part {
            Part::Upload(n) => crate::xhr::uploaded(rt, owner, id, n),
            Part::Headers(mut head) => {
                let p = rt.requests.pending.get_mut(&id).unwrap();
                p.info.status = head.status;
                p.info.from_cache = head.from_cache;
                if head.status != 0 {
                    p.info.content_type = head.content_type().unwrap_or_default().to_owned();
                }
                p.info.state = TransferState::Streaming;
                if xhr {
                    crate::xhr::headers(rt, owner, id, &mut head);
                } else {
                    let (initial, method) = (p.info.url.clone(), p.info.method.clone());
                    let stream = byte_stream::incoming(rt);
                    rt.requests.pending.get_mut(&id).unwrap().stream = Some(stream);
                    let value = body::received(rt, head, &initial, &method, Some(stream));
                    rt.settle_promise(owner, value, false);
                }
            }
            Part::Data(data) => {
                let p = rt.requests.pending.get_mut(&id).unwrap();
                *bytes -= data.len();
                p.info.size_bytes += data.len();
                p.info.state = TransferState::Streaming;
                if xhr {
                    crate::xhr::append(rt, owner, id, data);
                } else if let Some(stream) = p.stream {
                    byte_stream::receive_network(rt, stream, data);
                }
            }
        }
    });
    rt.requests.bump_activity();
    rt.drain_microtasks_reclaiming();
    true
}
