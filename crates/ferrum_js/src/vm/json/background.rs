//! Large asynchronous body conversions. The decoder has no access to the
//! document or the JS heap. Bounded batches preserve source order (including
//! duplicate keys), and dropping a receiver unblocks a cancelled producer.
use super::{Builder, MAX_SIZE, MAX_VALUES, Parsed, Reader, Scalar, Wide};
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{JsString, ObjectKind, PromiseState},
};
use std::collections::VecDeque;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, SyncSender},
};

const THRESHOLD: usize = 64 * 1024;
const MAX_INPUT: usize = 128 * 1024 * 1024;
const MAX_PENDING: usize = 8;
const BATCH: usize = 256;
const BLOCKS: usize = 8;

enum Op {
    Scalar(Scalar),
    Array,
    Append,
    Object,
    Property(JsString),
}
enum Reply {
    Batch(Vec<Op>),
    End(Result<(), String>),
}

struct Writer {
    tx: SyncSender<Reply>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    buffer: Vec<Op>,
}

impl Writer {
    fn emit(&mut self, op: Op) -> Parsed<()> {
        self.buffer.push(op);
        if self.buffer.len() == BATCH {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Parsed<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let block = std::mem::replace(&mut self.buffer, Vec::with_capacity(BATCH));
        self.tx.send(Reply::Batch(block)).map_err(|_| "Cancelled")?;
        if let Some(wake) = &self.wake {
            wake();
        }
        Ok(())
    }

    fn read(&mut self, bytes: &[u8]) -> Result<(), String> {
        let raw = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let text = String::from_utf8_lossy(raw);
        if text.len() > MAX_SIZE {
            return Err("RangeError: JSON size limit exceeded".into());
        }
        Reader {
            src: &text,
            pos: 0,
            budget: MAX_VALUES,
            wide: &Wide::default(),
        }
        .parse(self)?;
        self.flush().map_err(str::to_owned)
    }
}

impl Builder for Writer {
    type Value = ();
    type Array = ();
    fn scalar(&mut self, value: Scalar) -> Parsed<()> {
        self.emit(Op::Scalar(value))
    }
    fn array(&mut self) -> Parsed<()> {
        self.emit(Op::Array)
    }
    fn append(&mut self, _: &mut (), _: (), _: (u32, u32)) -> Parsed<()> {
        self.emit(Op::Append)
    }
    fn finish_array(&mut self, _: ()) -> Parsed<()> {
        Ok(())
    }
    fn object(&mut self) -> Parsed<()> {
        self.emit(Op::Object)
    }
    fn property(&mut self, _: &(), key: JsString, _: (), _: (u32, u32)) -> Parsed<()> {
        self.emit(Op::Property(key))
    }
}

struct Work {
    input: Vec<u8>,
    writer: Writer,
    owner: std::sync::Weak<()>,
}

fn worker() -> Option<SyncSender<Work>> {
    let (tx, rx) = mpsc::sync_channel::<Work>(MAX_PENDING);
    std::thread::Builder::new()
        .name("ferrum-body-json".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            for mut work in rx {
                if work.owner.strong_count() == 0 {
                    continue;
                }
                let result = work.writer.read(&work.input);
                if work.writer.tx.send(Reply::End(result)).is_ok()
                    && let Some(wake) = &work.writer.wake
                {
                    wake();
                }
            }
        })
        .ok()?;
    Some(tx)
}

struct Job {
    promise: ObjId,
    realm: u16,
    bytes: usize,
    rx: Receiver<Reply>,
    stack: Vec<JsVal>,
    _owner: Arc<()>,
}

impl Job {
    // Only freshly allocated, unpublished containers are modified here.
    // Write ordinary own properties, even for "__proto__" or accessor names.
    fn apply(&mut self, rt: &mut JsRuntime, block: Vec<Op>) {
        for op in block {
            match op {
                Op::Scalar(v) => self.stack.push(v.into_js()),
                Op::Array => self.stack.push(JsVal::Object(rt.alloc_array(Vec::new()))),
                Op::Object => self.stack.push(JsVal::Object(rt.alloc_plain_obj())),
                Op::Append | Op::Property(_) => {
                    let value = self.stack.pop().unwrap();
                    let Some(&JsVal::Object(id)) = self.stack.last() else {
                        unreachable!()
                    };
                    if let Op::Property(name) = op {
                        rt.set_prop_raw(id, &name, value);
                    } else {
                        let ObjectKind::Array(items) = &mut rt.heap[id.0].kind else {
                            unreachable!()
                        };
                        items.push_value(value);
                    }
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Queue {
    worker: Option<SyncSender<Work>>,
    jobs: VecDeque<Job>,
}

impl Queue {
    pub(crate) fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.jobs.iter().flat_map(|j| {
            std::iter::once(j.promise).chain(j.stack.iter().filter_map(|v| match v {
                JsVal::Object(id) => Some(*id),
                _ => None,
            }))
        })
    }

    pub(crate) fn realms(&self) -> impl Iterator<Item = u16> + '_ {
        self.jobs.iter().map(|j| j.realm)
    }

    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &crate::value::HeapArena) {
        self.jobs
            .retain(|j| j.realm != realm && heap[j.promise.0].realm != realm);
        if !self.busy() {
            self.worker = None;
        }
    }
}

// Failure to start a worker or pressure on its input queue preserves the
// ordinary conversion path, including its syntax and size errors.
pub(crate) fn submit(
    rt: &mut JsRuntime,
    realm: u16,
    promise: Option<ObjId>,
    data: Vec<u8>,
) -> Result<ObjId, Vec<u8>> {
    let bytes = data.len();
    let q = &mut rt.requests.json;
    if bytes < THRESHOLD
        || q.jobs.len() >= MAX_PENDING
        || bytes > MAX_INPUT.saturating_sub(q.jobs.iter().map(|j| j.bytes).sum())
    {
        return Err(data);
    }
    if q.worker.is_none() {
        q.worker = worker();
    }
    let Some(worker) = &q.worker else {
        return Err(data);
    };
    let (tx, rx) = mpsc::sync_channel(BLOCKS);
    let owner = Arc::new(());
    let work = Work {
        input: data,
        writer: Writer {
            tx,
            wake: rt.requests.net_waker.clone(),
            buffer: Vec::with_capacity(BATCH),
        },
        owner: Arc::downgrade(&owner),
    };
    if let Err(e) = worker.try_send(work) {
        return Err(match e {
            mpsc::TrySendError::Full(w) | mpsc::TrySendError::Disconnected(w) => w.input,
        });
    }
    let promise = promise.unwrap_or_else(|| rt.create_promise(PromiseState::Pending));
    rt.requests.json.jobs.push_back(Job {
        promise,
        realm,
        bytes,
        rx,
        stack: Vec::new(),
        _owner: owner,
    });
    Ok(promise)
}

pub(crate) fn stop(rt: &mut JsRuntime) {
    let jobs = std::mem::take(&mut rt.requests.json);
    for j in jobs.jobs {
        rt.with_realm(j.realm, |rt| {
            let e = crate::web_apis::throw_dom_exception(rt, 20, "AbortError");
            rt.settle_promise(j.promise, e, true);
        });
    }
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if !rt.requests.json.busy() {
        return false;
    }
    let start = rt.now_ms();
    let end = rt
        .scroll_deadline
        .map_or(start + 3., |d| (start + 1.5).min(d));
    let mut changed = false;
    // One queue per agent. The worker emits results in order, so only
    // its first job can have a block available.
    for _ in 0..128 {
        if crate::interrupt::requested()
            || crate::interrupt::yield_requested()
            || rt.agent_checkpoint_pending()
            || changed && rt.now_ms() >= end
        {
            break;
        }
        let Some(mut job) = rt.requests.json.jobs.pop_front() else {
            break;
        };
        let reply = match job.rx.try_recv() {
            Ok(msg) => msg,
            Err(mpsc::TryRecvError::Empty) => {
                rt.requests.json.jobs.push_front(job);
                break;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Reply::End(Err("TypeError: JSON worker stopped".into()))
            }
        };
        changed = true;
        match reply {
            Reply::Batch(block) => {
                rt.with_realm(job.realm, |rt| job.apply(rt, block));
                rt.requests.json.jobs.push_front(job);
            }
            Reply::End(result) => {
                rt.begin_task();
                rt.with_realm(job.realm, |rt| match result {
                    Ok(()) => {
                        debug_assert_eq!(job.stack.len(), 1);
                        rt.settle_promise(job.promise, job.stack.pop().unwrap(), false);
                    }
                    Err(error) => {
                        let e = rt.throw_str(error);
                        rt.settle_promise(job.promise, e, true);
                    }
                });
                rt.drain_microtasks_reclaiming();
            }
        }
    }
    if !rt.requests.json.busy() {
        rt.requests.json.worker = None;
    }
    changed
}
