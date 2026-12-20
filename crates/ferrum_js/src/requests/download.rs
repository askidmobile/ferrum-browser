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
}
impl Batch {
    pub(super) fn peek_head(&self) -> Option<&HttpResponse> {
        self.head.as_ref()
    }
    pub(super) fn queued_bytes(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum()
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

pub(super) fn drain(rt: &mut JsRuntime, id: u64) -> bool {
    let Some(p) = rt.requests.pending.get(&id) else {
        return false;
    };
    let Some(inbox) = &p.incoming else {
        return false;
    };
    let Batch {
        head,
        chunks,
        uploaded,
    } = {
        let mut batch = inbox.lock().unwrap_or_else(|e| e.into_inner());
        // Coalesce the first upload notification only when an active short
        // XHR timeout deadline is imminent, so timeout event ordering does
        // not race loopback writes while requests without a short timeout
        // deliver upload progress immediately.
        if p.xhr
            && batch.uploaded.is_some()
            && batch.head.is_none()
            && p.done.get().is_none()
            && p.deadline.is_some_and(|d| {
                d.saturating_duration_since(Instant::now()) <= Duration::from_millis(100)
            })
        {
            return false;
        }
        std::mem::take(&mut *batch)
    };
    let realm = p.realm;
    if p.xhr {
        if realm != 0 && !rt.realms.is_active(realm) {
            return false;
        }
        let mut changed = false;
        if let Some(n) = uploaded
            && let Some(owner) = rt.requests.pending.get(&id).map(|p| p.owner)
        {
            rt.with_realm(realm, |rt| {
                rt.begin_task();
                crate::xhr::uploaded(rt, owner, id, n);
            });
            rt.drain_microtasks_reclaiming();
            changed = true;
        }
        if let Some(mut head) = head
            && let Some(p) = rt.requests.pending.get_mut(&id)
        {
            let owner = p.owner;
            p.info.status = head.status;
            p.info.from_cache = head.from_cache;
            if head.status != 0 {
                p.info.content_type = head.content_type().unwrap_or_default().to_owned();
            }
            p.info.state = TransferState::Streaming;
            rt.requests.bump_activity();
            rt.with_realm(realm, |rt| {
                rt.begin_task();
                crate::xhr::headers(rt, owner, id, &mut head);
            });
            rt.drain_microtasks_reclaiming();
            changed = true;
        }
        for data in chunks {
            let Some(p) = rt.requests.pending.get_mut(&id) else {
                break;
            };
            let owner = p.owner;
            p.info.size_bytes += data.len();
            p.info.state = TransferState::Streaming;
            rt.requests.bump_activity();
            rt.with_realm(realm, |rt| {
                rt.begin_task();
                crate::xhr::append(rt, owner, id, data);
            });
            rt.drain_microtasks_reclaiming();
            changed = true;
        }
        return changed;
    }
    let mut changed = false;
    if let Some(head) = head {
        let (owner, initial, method) = (p.owner, p.info.url.clone(), p.info.method.clone());
        if let Some(p_mut) = rt.requests.pending.get_mut(&id) {
            p_mut.info.status = head.status;
            p_mut.info.from_cache = head.from_cache;
            if head.status != 0 {
                p_mut.info.content_type = head.content_type().unwrap_or_default().to_owned();
            }
            p_mut.info.state = TransferState::Streaming;
        }
        rt.requests.bump_activity();
        rt.with_realm(realm, |rt| {
            rt.begin_task();
            let stream = Some(byte_stream::incoming(rt));
            rt.requests.pending.get_mut(&id).unwrap().stream = stream;
            let value = body::received(rt, head, &initial, &method, stream);
            rt.settle_promise(owner, value, false);
        });
        rt.drain_microtasks_reclaiming();
        changed = true;
    }
    let mut chunks = chunks.into_iter();
    loop {
        let Some(p) = rt.requests.pending.get(&id) else {
            return changed;
        };
        let Some(stream) = p.stream else {
            return changed;
        };
        // A microtask may have aborted the request or cancelled the reader.
        if let Some(reason) = p.signal.and_then(|s| aborted(rt, s)) {
            complete(rt, id, Err("Request cancelled".into()), false, Some(reason));
            return true;
        }
        if !byte_stream::receiving(rt, stream) {
            rt.requests.cancel(id, &mut rt.transfers);
            return true;
        }
        let Some(data) = chunks.next() else {
            return changed;
        };
        if let Some(p_mut) = rt.requests.pending.get_mut(&id) {
            p_mut.info.size_bytes += data.len();
            p_mut.info.state = TransferState::Streaming;
        }
        rt.requests.bump_activity();
        rt.with_realm(realm, |rt| {
            rt.begin_task();
            byte_stream::receive_network(rt, stream, data);
        });
        rt.drain_microtasks_reclaiming();
        changed = true;
    }
}
