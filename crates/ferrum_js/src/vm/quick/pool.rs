//! Bounded per-process compiler pool. Only compiler threads hold the consumer
//! lock. Producers use try_send, and never wait for a compile or a result.
use super::*;
use std::sync::{Mutex, atomic::AtomicBool};
use std::thread;

#[cfg(test)]
mod tests;

const MAX_WORKERS: usize = 4;
const MAX_BATCH: usize = 8;
const BATCH_BYTES: usize = 4096;
const MAX_SOURCE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Priority {
    Interactive,
    Startup,
    Background,
}

impl Priority {
    fn classify(rt: &JsRuntime) -> Self {
        if !rt.page_visible || rt.workers.dedicated() {
            Self::Background
        } else if rt.scroll_deadline.is_some()
            || matches!(rt.perf.active_stage, PerfStage::JsEvents | PerfStage::JsRaf)
        {
            Self::Interactive
        } else if rt.perf.compile_client.loading || rt.perf.active_stage == PerfStage::JsEval {
            Self::Startup
        } else {
            Self::Background
        }
    }
}

/// Jobs may outlive a document even when the host keeps an Arc to its
/// parsed script. This ticket is never upgraded while compiling.
pub(in crate::vm) struct Client {
    generation: Arc<()>,
    loading: bool,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            generation: Arc::new(()),
            loading: true,
        }
    }
}

impl Client {
    pub(in crate::vm) fn ready_state(&mut self, state: &str) {
        match state {
            "loading" => *self = Self::default(),
            "complete" => self.loading = false,
            _ => {}
        }
    }
}

pub(super) struct Ticket {
    owner: Weak<()>,
    interrupt: Option<(crate::Interrupt, u64)>,
}

impl Ticket {
    pub(super) fn current(rt: &JsRuntime) -> Self {
        Self {
            owner: Arc::downgrade(&rt.perf.compile_client.generation),
            interrupt: crate::interrupt::current(),
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.owner.strong_count() == 0
            || self
                .interrupt
                .as_ref()
                .is_some_and(|(t, generation)| t.version() != *generation)
    }
}

// Reserve headroom for startup and input even under background saturation.
// Charge queued and in-flight work until it leaves the worker, including
// cancellation and all failure paths. The byte charge measures work by
// source span; queue items themselves contain only weak references.
#[derive(Default)]
struct Budget {
    count: AtomicUsize,
    bytes: AtomicUsize,
}

struct Reservation<'a> {
    owner: &'a Budget,
    bytes: usize,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.owner.bytes.fetch_sub(self.bytes, Ordering::Relaxed);
        self.owner.count.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Budget {
    fn reserve(&self, priority: Priority, bytes: usize) -> Option<Reservation<'_>> {
        let eighths = match priority {
            Priority::Interactive => 8,
            Priority::Startup => 7,
            Priority::Background => 6,
        };
        self.count
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < QUEUE * eighths / 8).then(|| n + 1)
            })
            .ok()?;
        let mut guard = Reservation {
            owner: self,
            bytes: 0,
        };
        self.bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes)
                    .filter(|&sum| sum <= MAX_SOURCE_BYTES * eighths / 8)
            })
            .ok()?;
        guard.bytes = bytes;
        Some(guard)
    }

    fn target(&self, maximum: usize) -> usize {
        let jobs = self.count.load(Ordering::Relaxed).div_ceil(MAX_BATCH * 2);
        let bytes = self.bytes.load(Ordering::Relaxed).div_ceil(BATCH_BYTES * 4);
        jobs.max(bytes).clamp(1, maximum)
    }
}

#[derive(Debug)]
struct Work<T> {
    weight: usize,
    item: T,
}

struct Receivers<T> {
    lanes: [mpsc::Receiver<Work<T>>; 3],
    turn: usize,
    held: Option<Work<T>>,
}

impl<T> Receivers<T> {
    // Weighted round robin by job. With all queues continuously ready,
    // every seven pops include four input, two startup and one background.
    fn pop(&mut self) -> Option<Work<T>> {
        if self.held.is_some() {
            return self.held.take();
        }
        use Priority::*;
        const ORDER: [Priority; 7] = [
            Interactive,
            Startup,
            Interactive,
            Background,
            Interactive,
            Startup,
            Interactive,
        ];
        let preferred = ORDER[self.turn];
        for lane in [preferred, Interactive, Startup, Background] {
            if let Ok(work) = self.lanes[lane as usize].try_recv() {
                self.turn = (self.turn + 1) % ORDER.len();
                return Some(work);
            }
        }
        None
    }

    fn batch(&mut self, out: &mut Vec<T>) {
        let mut bytes: usize = 0;
        while out.len() < MAX_BATCH && bytes < BATCH_BYTES {
            let Some(work) = self.pop() else { break };
            // A job beyond the byte quantum should run by itself. Save the
            // next selected item rather than putting it behind newer jobs.
            if !out.is_empty() && work.weight > BATCH_BYTES - bytes {
                self.held = Some(work);
                break;
            }
            bytes = bytes.saturating_add(work.weight);
            out.push(work.item);
        }
    }
}

fn channels<T>() -> ([mpsc::SyncSender<Work<T>>; 3], Receivers<T>) {
    let pairs: [_; 3] = std::array::from_fn(|_| mpsc::sync_channel(QUEUE));
    let send = std::array::from_fn(|i| pairs[i].0.clone());
    (
        send,
        Receivers {
            lanes: pairs.map(|(_, rx)| rx),
            turn: 0,
            held: None,
        },
    )
}

type Task = (Job, Reservation<'static>);
struct Pool {
    max: usize,
    threads: [OnceLock<thread::Thread>; MAX_WORKERS],
    starting: AtomicBool,
    budget: Budget,
    send: [mpsc::SyncSender<Work<Task>>; 3],
    receivers: Mutex<Receivers<Task>>,
}

impl Pool {
    fn new() -> Self {
        let (send, receivers) = channels();
        let cores = thread::available_parallelism().map_or(1, usize::from);
        Self {
            max: (cores / 2).clamp(1, MAX_WORKERS),
            threads: std::array::from_fn(|_| OnceLock::new()),
            starting: AtomicBool::new(false),
            budget: Budget::default(),
            send,
            receivers: Mutex::new(receivers),
        }
    }

    fn start(&'static self, id: usize) -> bool {
        if self.threads[id].get().is_some() {
            return true;
        }
        if self.starting.swap(true, Ordering::AcqRel) {
            return false;
        }
        if self.threads[id].get().is_none()
            && let Ok(handle) = thread::Builder::new()
                .name(format!("ferrum-js-compile-{id}"))
                .spawn(move || self.run(id))
        {
            let _ = self.threads[id].set(handle.thread().clone());
        }
        self.starting.store(false, Ordering::Release);
        self.threads[id].get().is_some()
    }

    fn run(&'static self, id: usize) {
        let mut batch = Vec::with_capacity(MAX_BATCH);
        loop {
            let target = self.budget.target(self.max);
            if id >= target {
                thread::park();
                continue;
            }
            // Only worker zero expands the pool. A short burst never creates
            // all workers on the submitting document's thread.
            if id == 0 {
                for other in 1..target {
                    if self.threads[other].get().is_none() && !self.start(other) {
                        break;
                    }
                }
            }
            self.receivers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .batch(&mut batch);
            if batch.is_empty() {
                // unpark retains a token even when a submission races this
                // transition to sleep. Worker zero is always woken on enqueue.
                thread::park();
            } else {
                let size = batch.len();
                for (job, _reservation) in batch.drain(..) {
                    job.run(id, size);
                }
            }
        }
    }

    fn submit(&'static self, job: Job, priority: Priority, weight: usize) -> Result<(), Reject> {
        let guard = self
            .budget
            .reserve(priority, weight)
            .ok_or(Reject::QueueFull)?;
        if !self.start(0) {
            return Err(Reject::Unavailable);
        }
        self.send[priority as usize]
            .try_send(Work {
                weight,
                item: (job, guard),
            })
            .map_err(|_| Reject::QueueFull)?;
        for slot in &self.threads[..self.budget.target(self.max)] {
            if let Some(thread) = slot.get() {
                thread.unpark();
            }
        }
        Ok(())
    }
}

pub(super) fn submit(job: Job, ast: &FunctionAst, rt: &JsRuntime) -> Result<Priority, Reject> {
    static POOL: OnceLock<Pool> = OnceLock::new();
    let source = ast.source.as_ref().ok_or(Reject::Limit)?;
    let weight = source.end.saturating_sub(source.start) as usize;
    let priority = Priority::classify(rt);
    POOL.get_or_init(Pool::new).submit(job, priority, weight)?;
    Ok(priority)
}
