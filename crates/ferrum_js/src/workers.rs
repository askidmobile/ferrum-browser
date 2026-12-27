//! Dedicated workers run a separate JS heap on a separate Rust thread.
//! The only connections to their owner are bounded queues of structured
//! clones, partitioned channel subscriptions and a cancellation ticket.
//! A document swap drops the tickets without waiting on network I/O.
use crate::{
    ConsoleEntry, Interrupt, JsRuntime, JsVal, LogLevel, ObjId, channels, events,
    requests::{Transfer, TransferKind, TransferState, next_net_request_id},
    structured::{self, Snapshot},
    value::ObjectKind,
    web_apis::throw_dom_exception,
};
use ferrum_net::{Credentials, HttpRequest, Url};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
mod loader;

const MAX_WORKERS: usize = 16;
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_QUEUE: usize = 64 * 1024 * 1024;
const MAX_TASKS: usize = 1024;
/// Upper bound on seqlock read attempts. A live writer finishes within two
/// relaxed stores, so this only triggers for a writer that aborted between
/// the odd marker and the final store (for example a panic during publish).
const READ_PAIR_MAX_RETRIES: u32 = 1024;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
type ResultValue = Result<JsVal, JsVal>;

/// Heap accounting published by a worker thread for its owner runtime.
/// Workers perform no heap scans while nobody consumes their totals: the
/// owner raises `requested` with a CAS when it needs fresh numbers, and the
/// worker publishes once for each request generation.
///
/// `(objects, bytes)` is a seqlock pair (`version` is even while stable and
/// odd while the worker writes) so the owner never observes a torn snapshot.
/// The worker thread is the only snapshot writer; death is marked once from
/// its scope drop.
#[derive(Default)]
pub(crate) struct WorkerHeapStats {
    version: AtomicU64,
    objects: AtomicU64,
    bytes: AtomicU64,
    /// Monotonic request generation bumped by the owner.
    requested: AtomicU64,
    /// Last request generation a worker snapshot was published for.
    published: AtomicU64,
    dead: AtomicBool,
}

impl WorkerHeapStats {
    /// Raises a request generation with a CAS and returns `true` only when
    /// the worker was idle (no request pending), so the caller wakes it
    /// exactly once per refresh rather than on every panel frame.
    #[inline]
    fn request(&self) -> bool {
        if self.dead.load(Ordering::Acquire) {
            return false;
        }
        let mut requested = self.requested.load(Ordering::Acquire);
        loop {
            if requested != self.published.load(Ordering::Acquire) {
                return false;
            }
            match self.requested.compare_exchange_weak(
                requested,
                requested.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    // A worker that died during the CAS will never publish;
                    // cancel the generation so no request stays pending.
                    if self.dead.load(Ordering::Acquire) {
                        let _ = self.published.compare_exchange(
                            requested,
                            requested.wrapping_add(1),
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        return false;
                    }
                    return true;
                }
                Err(actual) => requested = actual,
            }
        }
    }

    #[inline]
    fn pending(&self) -> Option<u64> {
        if self.dead.load(Ordering::Acquire) {
            return None;
        }
        let requested = self.requested.load(Ordering::Acquire);
        let published = self.published.load(Ordering::Acquire);
        (requested != published).then_some(requested)
    }

    /// Stores one coherent `(objects, bytes)` snapshot. The seqlock writer
    /// runs on the worker thread and on `Scope::drop`; in both cases the
    /// snapshot is only written once no reader needs the old one (only the
    /// worker published, and death is marked before clearing).
    ///
    /// The release fence after the odd marker is what keeps the relaxed pair
    /// stores from becoming visible before it: the `AcqRel` swap orders
    /// itself, but a reader must never observe a stable even `version` with
    /// half-updated fields. The final `Release` store then publishes the
    /// complete pair. On x86-64 the fence is a no-op; on aarch64 it is
    /// required (store-store reordering is otherwise permitted).
    #[inline]
    fn write_pair(&self, objects: u64, bytes: u64) {
        let version = self.version.load(Ordering::Relaxed);
        self.version.swap(version.wrapping_add(1), Ordering::AcqRel);
        std::sync::atomic::fence(Ordering::Release);
        self.objects.store(objects, Ordering::Relaxed);
        self.bytes.store(bytes, Ordering::Relaxed);
        self.version.store(version.wrapping_add(2), Ordering::Release);
    }

    /// Returns the last published pair, or `None` once the worker is dead.
    /// Retries instead of returning a torn pair when a publish is in flight;
    /// the writer only performs two stores while the version is odd. The retry
    /// budget is bounded so a writer that aborted between the marker stores
    /// (leaving the version odd forever) cannot spin the owner indefinitely;
    /// after it runs out the caller simply keeps the previous totals.
    #[inline]
    fn read_pair(&self) -> Option<(u64, u64)> {
        let mut spins = 0u32;
        let mut retries = 0u32;
        loop {
            if self.dead.load(Ordering::Acquire) {
                return None;
            }
            let first = self.version.load(Ordering::Acquire);
            if first & 1 == 0 {
                let objects = self.objects.load(Ordering::Relaxed);
                let bytes = self.bytes.load(Ordering::Relaxed);
                // Acquire fence orders the pair loads before the confirming
                // version load on weak memory models.
                std::sync::atomic::fence(Ordering::Acquire);
                if self.version.load(Ordering::Relaxed) == first
                    && !self.dead.load(Ordering::Acquire)
                {
                    return Some((objects, bytes));
                }
            }
            retries = retries.wrapping_add(1);
            if retries >= READ_PAIR_MAX_RETRIES {
                return None;
            }
            spins = spins.wrapping_add(1);
            if spins < 64 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }

    #[inline]
    fn publish(&self, objects: u64, bytes: u64, generation: u64) {
        if self.dead.load(Ordering::Acquire) {
            return;
        }
        self.write_pair(objects, bytes);
        self.published.store(generation, Ordering::Release);
    }

    /// Clears the owner-facing snapshot and pending generation when the
    /// worker scope is dropped, so a dead worker reports zero heap and never
    /// leaves a request waiting for a reply that cannot arrive. Readers that
    /// see `dead` already return `None`; the seqlock is cleared only after
    /// the flag so a concurrent reader that already passed the check simply
    /// retries on the odd version.
    fn mark_dead(&self) {
        self.dead.store(true, Ordering::Release);
        self.write_pair(0, 0);
        let mut requested = self.requested.load(Ordering::Acquire);
        loop {
            self.published.store(requested, Ordering::Release);
            let latest = self.requested.load(Ordering::Acquire);
            if latest == requested {
                break;
            }
            requested = latest;
        }
    }
}

/// Minimum interval between worker heap scans when the owner requests
/// refreshes faster than four times a second (panel scans, heap accounting
/// reads, collections); workers still scan only on demand.
const WORKER_HEAP_MIN_INTERVAL_MS: f64 = 250.0;

struct Slot;
impl Slot {
    fn reserve() -> Option<Self> {
        ACTIVE
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_WORKERS).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}
enum Task {
    Data(Snapshot, Vec<crate::channels::TransferredPort>),
    Error(String, String),
    Log(ConsoleEntry),
    Transfers(Vec<Transfer>),
}
impl Task {
    fn size(&self) -> usize {
        match self {
            Self::Data(data, _) => data.size,
            Self::Error(msg, url) => msg.len() + url.len(),
            Self::Log(entry) => entry.text.len(),
            Self::Transfers(items) => items.iter().map(|t| t.url.len() + 96).sum(),
        }
    }
}
#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    bytes: usize,
    pending_languages: Option<Vec<String>>,
    woken: bool,
    closed: bool,
}
#[derive(Default)]
struct Mailbox {
    queue: Mutex<Queue>,
    wake: Condvar,
}
impl Mailbox {
    fn can_accept(&self, size: usize) -> bool {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.closed || (q.tasks.len() < MAX_TASKS && size <= MAX_QUEUE.saturating_sub(q.bytes))
    }
    fn send(&self, task: Task) -> bool {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return true;
        }
        if q.tasks.len() >= MAX_TASKS || task.size() > MAX_QUEUE - q.bytes {
            return false;
        }
        q.bytes += task.size();
        q.tasks.push_back(task);
        self.wake.notify_one();
        true
    }
    fn set_languages(&self, languages: Vec<String>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return;
        }
        q.pending_languages = Some(languages);
        self.wake.notify_one();
    }
    fn take_languages(&self) -> Option<Vec<String>> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.pending_languages.take()
    }
    fn receive(&self) -> Option<Task> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let t = q.tasks.pop_front()?;
        q.bytes -= t.size();
        Some(t)
    }
    fn ready(&self) -> bool {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.closed || !q.tasks.is_empty() || q.pending_languages.is_some()
    }
    fn finished(&self) -> bool {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.closed && q.tasks.is_empty()
    }
    fn wake_up(&self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.woken = true;
        self.wake.notify_one();
    }
    fn wait(&self, ms: u64) {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let (mut q, _) = self
            .wake
            .wait_timeout_while(q, Duration::from_millis(ms), |q| {
                !q.closed && q.tasks.is_empty() && q.pending_languages.is_none() && !q.woken
            })
            .unwrap_or_else(|e| e.into_inner());
        q.woken = false;
    }
    fn close(&self, discard: bool) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        if discard {
            q.tasks.clear();
            q.bytes = 0;
            q.pending_languages = None;
        }
        self.wake.notify_one();
    }
}
struct Pipe {
    realm: u16,
    input: Arc<Mailbox>,
    output: Arc<Mailbox>,
    control: Interrupt,
    active_transfers: Arc<Mutex<Vec<Transfer>>>,
    activity_gen: Arc<AtomicU64>,
    heap: Arc<WorkerHeapStats>,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.control.cancel();
        self.input.close(true);
        self.output.close(true);
    }
}
struct Scope {
    outgoing: Arc<Mailbox>,
    incoming: Arc<Mailbox>,
    module: bool,
    closing: bool,
    active_transfers: Arc<Mutex<Vec<Transfer>>>,
    activity_gen: Arc<AtomicU64>,
    heap: Arc<WorkerHeapStats>,
    parent_waker: Option<Arc<dyn Fn() + Send + Sync>>,
}
impl Drop for Scope {
    fn drop(&mut self) {
        // The worker thread is gone: clear its published snapshot, cancel
        // any pending refresh and stop reporting heap to the owner.
        self.heap.mark_dead();
        let remaining = std::mem::take(
            &mut *self
                .active_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if !remaining.is_empty() {
            let canceled: Vec<Transfer> = remaining
                .into_iter()
                .map(|item| {
                    let start = item.started_at;
                    item.cancel(start)
                })
                .collect();
            self.outgoing.send(Task::Transfers(canceled));
        }
        self.activity_gen.fetch_add(1, Ordering::Relaxed);
        self.incoming.close(true);
        self.outgoing.close(false);
        if let Some(w) = &self.parent_waker {
            w();
        }
    }
}
type SharedWaker = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;
#[derive(Default)]
pub(crate) struct State {
    scope: Option<Scope>,
    // Terminated handles still accept postMessage, but never deliver it.
    children: HashMap<ObjId, Option<Pipe>>,
    rr_cursor: usize,
    pub(crate) isolated: bool,
    net_waker: SharedWaker,
    local_activity_gen: u64,
}
impl State {
    pub(crate) fn document(isolated: bool) -> Self {
        Self {
            isolated,
            ..Default::default()
        }
    }
    pub(crate) fn set_net_waker(&mut self, waker: &Arc<dyn Fn() + Send + Sync>) {
        *self.net_waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(waker));
    }
    pub(crate) fn dedicated(&self) -> bool {
        self.scope.is_some()
    }
    pub(crate) fn busy(&self) -> bool {
        self.children.values().flatten().any(|p| p.output.ready())
    }
    pub(crate) fn live_count(&self) -> usize {
        self.children
            .values()
            .flatten()
            .filter(|p| !p.output.finished())
            .count()
    }
    pub(crate) fn active_transfer_count(&self) -> usize {
        self.children
            .values()
            .flatten()
            .map(|p| {
                p.active_transfers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .len()
            })
            .sum()
    }
    pub(crate) fn activity_gen(&self) -> u64 {
        self.children
            .values()
            .flatten()
            .fold(self.local_activity_gen, |acc, p| {
                acc.wrapping_add(p.activity_gen.load(Ordering::Relaxed))
            })
    }

    /// Sum of live object counts and accounted heap bytes published by
    /// dedicated workers owned by this runtime. Each worker's pair is read
    /// through its seqlock so a concurrent publish never yields mixed
    /// numbers; dead workers contribute nothing.
    pub(crate) fn heap_totals(&self) -> (usize, u64) {
        self.children
            .values()
            .flatten()
            .fold((0usize, 0u64), |(objects, bytes), p| {
                let Some((worker_objects, worker_bytes)) = p.heap.read_pair() else {
                    return (objects, bytes);
                };
                (
                    objects.saturating_add(worker_objects as usize),
                    bytes.saturating_add(worker_bytes),
                )
            })
    }

    /// Asks every live worker to publish a fresh heap snapshot on its next
    /// turn. Workers otherwise skip the full heap scan entirely.
    pub(crate) fn request_heap_refresh(&self) {
        for pipe in self.children.values().flatten() {
            if pipe.heap.request() {
                pipe.input.wake_up();
            }
        }
    }
    pub(crate) fn collect_active_transfers(&self, out: &mut Vec<Transfer>) {
        for pipe in self.children.values().flatten() {
            let guard = pipe
                .active_transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for item in guard.iter() {
                let mut snap = item.clone();
                snap.duration_ms = snap.started_at.elapsed().as_millis() as u64;
                out.push(snap);
            }
        }
    }
    /// Moves still-active worker transfers into `transfers` as `Canceled`,
    /// skipping any ID already recorded in `transfers[skip_from..]` (e.g. a
    /// completion drained from the worker mailbox during `terminate()`).
    fn cancel_pipe_transfers(pipe: &Pipe, transfers: &mut Vec<Transfer>, skip_from: usize) -> bool {
        let mut guard = pipe
            .active_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return false;
        }
        let skip_from = skip_from.min(transfers.len());
        let already: std::collections::HashSet<u64> =
            transfers[skip_from..].iter().map(|t| t.id).collect();
        for item in guard.drain(..) {
            if already.contains(&item.id) {
                continue;
            }
            let start = item.started_at;
            transfers.push(item.cancel(start));
        }
        true
    }
    pub(crate) fn trace(&self, rt: &JsRuntime, mut mark: impl FnMut(ObjId)) {
        for (&id, child) in &self.children {
            if child.is_some()
                && (rt.events.observes_any(id) || child.as_ref().is_some_and(|p| p.output.ready()))
            {
                mark(id)
            }
        }
    }
    pub(crate) fn sweep(&mut self, live: &[bool]) {
        self.children.retain(|id, _| live[id.0]);
    }
    pub(crate) fn discard_realm(&mut self, realm: u16) {
        if realm == 0 {
            return;
        }
        for slot in self.children.values_mut() {
            if slot.as_ref().is_some_and(|p| p.realm == realm) {
                *slot = None;
                self.local_activity_gen = self.local_activity_gen.wrapping_add(1);
            }
        }
    }
    pub(crate) fn closing(&self) -> bool {
        crate::interrupt::requested() || self.scope.as_ref().is_some_and(|s| s.closing)
    }
    pub(crate) fn set_languages(&self, languages: &[String]) {
        for pipe in self.children.values().flatten() {
            pipe.input.set_languages(languages.to_vec());
        }
    }
}
fn start(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultValue {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: Worker requires new"));
    };
    let init = loader::Init::parse(rt, args)?;
    let slot = Slot::reserve().ok_or_else(|| throw_dom_exception(rt, 22, "QuotaExceededError"))?;
    let initial_active = if init.transfer_id != 0 {
        let req = HttpRequest::subresource_get(init.url.clone(), &init.origin);
        vec![Transfer::with_id_and_kind(
            init.transfer_id,
            &req,
            TransferKind::Worker,
            TransferState::Pending,
            init.started_at,
        )]
    } else {
        Vec::new()
    };
    let active_transfers = Arc::new(Mutex::new(initial_active));
    let activity_gen = Arc::new(AtomicU64::new(1));
    let heap = Arc::new(WorkerHeapStats::default());
    let shared_waker = Arc::clone(&rt.workers.net_waker);
    let parent_waker: Option<Arc<dyn Fn() + Send + Sync>> = Some(Arc::new(move || {
        if let Some(w) = shared_waker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
        {
            w();
        }
    }));
    let pipe = Pipe {
        realm: rt.realms.current,
        input: Arc::default(),
        output: Arc::default(),
        control: Interrupt::default(),
        active_transfers: Arc::clone(&active_transfers),
        activity_gen: Arc::clone(&activity_gen),
        heap: Arc::clone(&heap),
    };
    let scope = Scope {
        incoming: pipe.input.clone(),
        outgoing: pipe.output.clone(),
        module: init.module,
        closing: false,
        active_transfers,
        activity_gen,
        heap,
        parent_waker,
    };
    let control = pipe.control.clone();
    std::thread::Builder::new()
        .name("Ferrum dedicated worker".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let _slot = slot;
            control.run(0, || run(init, scope));
        })
        .map_err(|_| throw_dom_exception(rt, 0, "OperationError"))?;
    rt.workers.children.insert(id, Some(pipe));
    rt.workers.local_activity_gen = rt.workers.local_activity_gen.wrapping_add(1);
    Ok(JsVal::Object(id))
}
fn post(rt: &mut JsRuntime, target: Option<Arc<Mailbox>>, args: &[JsVal]) -> ResultValue {
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: missing message"));
    };
    let (snapshot, transfers) = structured::prepare(rt, value, args.get(1), true, MAX_MESSAGE)?;
    if target.as_ref().is_some_and(|t| !t.can_accept(snapshot.size)) {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let ports = structured::commit_transfer(rt, transfers);
    if target.is_some_and(|target| !target.send(Task::Data(snapshot, ports))) {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    Ok(JsVal::Undefined)
}
fn child(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.workers.children.contains_key(&id)
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: incompatible Worker receiver"))
}
fn deliver(rt: &mut JsRuntime, id: ObjId, task: Task) {
    rt.begin_task();
    match task {
        Task::Data(snapshot, ports) => {
            channels::deliver_snapshot_with_ports(rt, id, &snapshot, ports, "");
        }
        Task::Error(message, filename) => {
            let ev = events::create_as(rt, "ErrorEvent", "error", true);
            rt.set_prop_raw(ev, "message", JsVal::str(&message));
            rt.set_prop_raw(ev, "filename", JsVal::str(filename));
            rt.set_prop_raw(ev, "lineno", JsVal::Number(0.0));
            rt.set_prop_raw(ev, "colno", JsVal::Number(0.0));
            rt.set_prop_raw(ev, "error", JsVal::Null);
            rt.set_prop_raw(ev, "cancelable", JsVal::Bool(true));
            if !events::dispatch(rt, id, ev) {
                rt.push_console_entry(ConsoleEntry {
                    level: LogLevel::Error,
                    text: format!("Worker: {message}"),
                });
            }
            rt.drain_microtasks();
        }
        Task::Log(entry) => rt.push_console_entry(entry),
        Task::Transfers(items) => {
            rt.transfers.extend(items);
            rt.workers.local_activity_gen = rt.workers.local_activity_gen.wrapping_add(1);
        }
    }
}
/// Dedicated-worker half of HTML "report an exception": an error the
/// `WorkerGlobalScope` did not handle is fired at the owning `Worker`
/// (with a null `error`, since values never cross realms). Returns `true`
/// in a dedicated worker (where the parent decides whether to log if
/// uncanceled) and `false` in a window realm.
pub(crate) fn propagate_error(rt: &JsRuntime, message: &str) -> bool {
    if let Some(scope) = &rt.workers.scope {
        scope.outgoing.send(Task::Error(
            message.to_owned(),
            rt.document_base_url.to_string(),
        ));
        true
    } else {
        false
    }
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    tick_budgeted(rt, f64::INFINITY, 128)
}

pub(crate) fn tick_budgeted(rt: &mut JsRuntime, deadline: f64, max_msgs: usize) -> bool {
    if !rt.workers.busy() || rt.agent_checkpoint_pending() || crate::interrupt::requested() {
        return false;
    }
    let mut handles: Vec<_> = rt
        .workers
        .children
        .iter()
        .filter_map(|(id, p)| p.as_ref().map(|p| (*id, p.realm, p.output.clone())))
        .collect();
    if handles.is_empty() {
        return false;
    }
    handles.sort_by_key(|(id, _, _)| id.0);
    let len = handles.len();
    let start = rt.workers.rr_cursor % len;
    let mut count = 0usize;
    let mut per_worker = vec![0usize; len];
    // Interleaved round-robin across workers so a noisy worker hitting `max_msgs`
    // or `deadline` never starves other active workers during sustained scrolling.
    loop {
        let mut progressed = false;
        for step in 0..len {
            if rt.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || count >= max_msgs
                || (count > 0 && (crate::interrupt::yield_requested() || rt.now_ms() >= deadline))
            {
                return count != 0;
            }
            let idx = (start + step) % len;
            let (id, realm, ref out) = handles[idx];
            if !rt.is_live_context_realm(realm) {
                rt.workers.children.insert(id, None);
                continue;
            }
            if per_worker[idx] >= 32 {
                continue;
            }
            if let Some(task) = out.receive() {
                rt.workers.rr_cursor = (idx + 1) % len;
                rt.with_realm(realm, |rt| deliver(rt, id, task));
                count += 1;
                per_worker[idx] += 1;
                progressed = true;
                if count >= max_msgs
                    || rt.agent_checkpoint_pending()
                    || crate::interrupt::requested()
                {
                    return true;
                }
            } else if out.finished() {
                rt.workers.children.insert(id, None);
            }
        }
        if !progressed {
            break;
        }
    }
    count != 0
}
fn sync_worker_transfers(
    rt: &mut JsRuntime,
    out: &Mailbox,
    active_slot: &Mutex<Vec<Transfer>>,
    activity_gen: &AtomicU64,
    parent_waker: &Option<Arc<dyn Fn() + Send + Sync>>,
    last_gen: &mut u64,
) {
    let mut notify = false;
    let has_batch = !rt.transfers.is_empty();
    let cur_gen = rt.net_activity_gen();
    // Publish the active snapshot BEFORE emitting completions, so a racing
    // `terminate()` on the owner thread never sees a transfer both as a
    // drained completion and as a stale in-flight entry.
    if has_batch || cur_gen != *last_gen {
        *last_gen = cur_gen;
        let active = rt.collect_active_transfers();
        *active_slot.lock().unwrap_or_else(|e| e.into_inner()) = active;
        notify = true;
    }
    if has_batch {
        let batch = std::mem::take(&mut rt.transfers);
        out.send(Task::Transfers(batch));
        notify = true;
    }
    if notify {
        activity_gen.fetch_add(1, Ordering::Relaxed);
        if let Some(w) = parent_waker {
            w();
        }
    }
}

fn run(init: loader::Init, scope: Scope) {
    if crate::interrupt::requested() {
        return;
    }
    let input = scope.incoming.clone();
    let out = scope.outgoing.clone();
    let active_slot = scope.active_transfers.clone();
    let activity_gen = scope.activity_gen.clone();
    let parent_waker = scope.parent_waker.clone();
    let module = init.module;
    let filename = init.url.to_string();
    let loaded = match init.load() {
        Ok((script, done_transfer)) => {
            active_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            if let Some(t) = done_transfer {
                out.send(Task::Transfers(vec![t]));
            }
            activity_gen.fetch_add(1, Ordering::Relaxed);
            if let Some(w) = &parent_waker {
                w();
            }
            script
        }
        Err((e, failed_transfer)) => {
            active_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            if let Some(t) = failed_transfer {
                out.send(Task::Transfers(vec![t]));
            }
            activity_gen.fetch_add(1, Ordering::Relaxed);
            out.send(Task::Error(e, filename));
            if let Some(w) = &parent_waker {
                w();
            }
            return;
        }
    };
    if crate::interrupt::requested() {
        return;
    }
    let credentials = loaded.credentials;
    let source = loaded.source;
    let heap_stats = Arc::clone(&scope.heap);
    let state = State {
        scope: Some(scope),
        isolated: loaded.isolated,
        ..Default::default()
    };
    let mut rt = JsRuntime::new_realm(
        ferrum_html::Document::new(),
        loaded.origin,
        loaded.http,
        state,
    );
    // A dedicated worker inherits the creating tab's AST budget; its own
    // script source, importScripts() and module graph share that limit.
    rt.set_ast_budget(loaded.ast_budget);
    rt.set_languages(loaded.languages);
    let worker_wake = input.clone();
    rt.set_net_waker(Arc::new(move || worker_wake.wake_up()));
    if let Some(langs) = input.take_languages() {
        rt.set_languages(langs);
    }
    rt.csp = loaded.policy;
    rt.set_js_profiling_allowed(loaded.profiling);
    if loaded.url.scheme == "data" {
        rt.frames.opaque = true;
    } else {
        rt.connect_channels(&loaded.bus, &loaded.partition);
        // The worker gets the creator's storage key, including the top-level site.
        // In an isolated renderer the host independently authorizes that origin.
        rt.indexed.profile = loaded.databases;
        rt.indexed.partition = loaded.database_partition;
    }
    rt.document_base_url = loaded.url;
    install_scope(&mut rt, loaded.name);
    let mut last_net_gen = 0u64;
    let mut last_heap_publish = -1.0f64;
    let status = if module {
        run_module(
            &mut rt,
            &input,
            &out,
            &active_slot,
            &activity_gen,
            &parent_waker,
            &mut last_net_gen,
            &heap_stats,
            &mut last_heap_publish,
            &source,
            credentials,
        )
        .map_err(|e| rt.format_console_val(&e, 0))
    } else {
        let res = rt.eval_script(&source).map(|_| ());
        res
    };
    sync_worker_transfers(
        &mut rt,
        &out,
        &active_slot,
        &activity_gen,
        &parent_waker,
        &mut last_net_gen,
    );
    drop(source);
    if let Err(msg) = status {
        out.send(Task::Error(msg, filename));
        if let Some(w) = &parent_waker {
            w();
        }
        return;
    }
    publish_worker_heap(&rt, &heap_stats, &mut last_heap_publish);
    while !rt.workers.closing() {
        if let Some(langs) = input.take_languages() {
            rt.set_languages(langs);
        }
        for _ in 0..32 {
            let Some(task) = input.receive() else { break };
            if let Some(langs) = input.take_languages() {
                rt.set_languages(langs);
            }
            let global = rt.global_obj;
            deliver(&mut rt, global, task);
            if rt.workers.closing() {
                break;
            }
        }
        if !rt.workers.closing() {
            if let Some(langs) = input.take_languages() {
                rt.set_languages(langs);
            }
            rt.tick_timers_and_raf();
            publish_worker_heap(&rt, &heap_stats, &mut last_heap_publish);
        }
        for entry in rt.console.drain(..).take(128) {
            out.send(Task::Log(entry));
        }
        sync_worker_transfers(
            &mut rt,
            &out,
            &active_slot,
            &activity_gen,
            &parent_waker,
            &mut last_net_gen,
        );
        if !rt.workers.closing() && !rt.channels.busy() {
            input.wait(if rt.has_active_animations() { 4 } else { 32 });
        }
    }
}
#[allow(clippy::too_many_arguments)]
fn run_module(
    rt: &mut JsRuntime,
    input: &Mailbox,
    out: &Mailbox,
    active_slot: &Mutex<Vec<Transfer>>,
    activity_gen: &AtomicU64,
    parent_waker: &Option<Arc<dyn Fn() + Send + Sync>>,
    last_net_gen: &mut u64,
    heap_stats: &WorkerHeapStats,
    last_heap_publish: &mut f64,
    text: &str,
    credentials: Credentials,
) -> Result<(), JsVal> {
    let root = rt.worker_module(text, credentials)?;
    sync_worker_transfers(rt, out, active_slot, activity_gen, parent_waker, last_net_gen);
    publish_worker_heap(rt, heap_stats, last_heap_publish);
    while !rt.workers.closing() {
        if let Some(langs) = input.take_languages() {
            rt.set_languages(langs);
        }
        rt.begin_task();
        if rt.poll_worker_module(root)? {
            rt.drain_microtasks();
            sync_worker_transfers(rt, out, active_slot, activity_gen, parent_waker, last_net_gen);
            publish_worker_heap(rt, heap_stats, last_heap_publish);
            break;
        }
        rt.tick_timers_and_raf();
        sync_worker_transfers(rt, out, active_slot, activity_gen, parent_waker, last_net_gen);
        publish_worker_heap(rt, heap_stats, last_heap_publish);
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

/// Returns the request generation to publish for, or `None` when no consumer
/// asked for fresh totals or the refresh rate limit has not elapsed.
fn heap_publish_due(heap: &WorkerHeapStats, now_ms: f64, last_ms: &mut f64) -> Option<u64> {
    let requested = heap.pending()?;
    if *last_ms >= 0.0 && now_ms - *last_ms < WORKER_HEAP_MIN_INTERVAL_MS {
        return None;
    }
    *last_ms = now_ms;
    Some(requested)
}

/// Publishes the worker heap totals when the owner asked for a refresh.
/// Workers are independent runtimes; their owner reads the seqlock snapshot
/// without touching the worker thread. An idle worker with no consumer
/// performs no heap scan at all.
fn publish_worker_heap(rt: &JsRuntime, heap: &WorkerHeapStats, last_ms: &mut f64) {
    let Some(requested) = heap_publish_due(heap, rt.now_ms(), last_ms) else {
        return;
    };
    let stats = rt.heap_memory_stats();
    heap.publish(
        stats.live_objects.saturating_add(stats.worker_objects) as u64,
        stats.total_bytes,
        requested,
    );
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let (_, proto) = channels::interface(rt, "Worker", start, true);
    for name in ["onmessage", "onmessageerror", "onerror"] {
        rt.set_hidden(proto, name, JsVal::Null)
    }
    rt.set_native_method(proto, "postMessage", |rt, this, args| {
        let id = child(rt, this)?;
        let input = rt.workers.children[&id].as_ref().map(|p| p.input.clone());
        post(rt, input, args)
    });
    rt.set_native_method(proto, "terminate", |rt, this, _| {
        let id = child(rt, this)?;
        if let Some(Some(pipe)) = rt.workers.children.insert(id, None) {
            // Drain any already-emitted transfers before tearing down the pipe,
            // and mark still-active worker transfers as Canceled.
            let drained_from = rt.transfers.len();
            while let Some(task) = pipe.output.receive() {
                if let Task::Transfers(items) = task {
                    rt.transfers.extend(items);
                }
            }
            State::cancel_pipe_transfers(&pipe, &mut rt.transfers, drained_from);
            rt.workers.local_activity_gen = rt.workers.local_activity_gen.wrapping_add(1);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_global("crossOriginIsolated", JsVal::Bool(rt.workers.isolated));
    rt.set_global(
        "isSecureContext",
        JsVal::Bool(crate::webcrypto::is_secure_context(rt)),
    );
}
fn install_scope(rt: &mut JsRuntime, name: String) {
    let illegal: crate::value::NativeFn =
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor"));
    let (_, scope) = channels::interface(rt, "WorkerGlobalScope", illegal, true);
    let (_, dedicated) = channels::interface(rt, "DedicatedWorkerGlobalScope", illegal, true);
    rt.heap[dedicated.0].set_proto(Some(scope));
    rt.heap[rt.global_obj.0].set_proto(Some(dedicated));
    rt.set_global("name", JsVal::str(name));
    rt.set_global("origin", JsVal::str(rt.base_url.web_origin()));
    for name in ["onmessage", "onmessageerror", "onerror"] {
        rt.set_global(name, JsVal::Null)
    }
    let (_, proto) = channels::interface(rt, "WorkerLocation", illegal, false);
    let location = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    let url = &rt.document_base_url;
    let fields = [
        ("href", url.to_string()),
        ("protocol", format!("{}:", url.scheme)),
        ("origin", url.web_origin()),
        ("hostname", url.host.clone()),
        ("host", url.host_header()),
        ("pathname", url.path.clone()),
        (
            "search",
            url.query
                .as_ref()
                .map(|q| format!("?{q}"))
                .unwrap_or_default(),
        ),
        (
            "hash",
            url.fragment
                .as_ref()
                .map(|f| format!("#{f}"))
                .unwrap_or_default(),
        ),
        ("port", url.port.map(|p| p.to_string()).unwrap_or_default()),
    ];
    for (key, text) in fields {
        rt.set_prop_raw(location, key, JsVal::str(text));
    }
    rt.set_native_method(proto, "toString", |rt, this, _| rt.get_prop(&this, "href"));
    rt.set_global("location", JsVal::Object(location));
    rt.set_global_fn("postMessage", |rt, _, args| {
        let output = rt.workers.scope.as_ref().map(|s| s.outgoing.clone());
        post(rt, output, args)
    });
    rt.set_global_fn("close", |rt, _, _| {
        if let Some(scope) = &mut rt.workers.scope {
            scope.closing = true;
        }
        Ok(JsVal::Undefined)
    });
    rt.set_global_fn("importScripts", loader::import_scripts);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipe_with_heap(input: Arc<Mailbox>, heap: Arc<WorkerHeapStats>) -> State {
        State {
            children: HashMap::from([(
                ObjId::new(0),
                Some(Pipe {
                    realm: 0,
                    input,
                    output: Arc::default(),
                    control: Interrupt::default(),
                    active_transfers: Arc::new(Mutex::new(Vec::new())),
                    activity_gen: Arc::new(AtomicU64::new(0)),
                    heap,
                }),
            )]),
            ..Default::default()
        }
    }

    #[test]
    fn worker_heap_refresh_is_on_demand() {
        let heap = WorkerHeapStats::default();
        // No consumer: nothing is pending, so an idle worker never scans.
        assert_eq!(heap.pending(), None);
        assert_eq!(heap.read_pair(), Some((0, 0)));
        let mut last_ms = -1.0;
        assert_eq!(heap_publish_due(&heap, 1000.0, &mut last_ms), None);
        assert!(heap.request(), "first request must wake the worker");
        assert_eq!(heap.pending(), Some(1));
        assert!(!heap.request(), "already pending: no extra wake or generation");
        assert_eq!(heap.pending(), Some(1));
        // The worker publishes once for the pending generation.
        assert_eq!(heap_publish_due(&heap, 1000.0, &mut last_ms), Some(1));
        assert_eq!(last_ms, 1000.0);
        heap.publish(42, 4242, 1);
        assert_eq!(heap.read_pair(), Some((42, 4242)));
        assert_eq!(heap.pending(), None, "published snapshot clears the request");
        // Idle again: the worker loop does not scan while nothing is pending.
        assert_eq!(heap_publish_due(&heap, 1200.0, &mut last_ms), None);
        // A later request wakes for a fresh generation; scans are rate-limited.
        assert!(heap.request(), "a later request wakes again");
        assert_eq!(heap.pending(), Some(2));
        assert_eq!(
            heap_publish_due(&heap, 1100.0, &mut last_ms),
            None,
            "a refresh within 250 ms of the previous scan is deferred"
        );
        assert_eq!(heap.pending(), Some(2), "the request stays pending while deferred");
        assert_eq!(heap_publish_due(&heap, 1250.0, &mut last_ms), Some(2));
        heap.publish(43, 4343, 2);
        assert_eq!(heap.read_pair(), Some((43, 4343)));
        assert_eq!(heap.pending(), None);
    }

    #[test]
    fn owner_refresh_wakes_waiter_only_once_per_pending_generation() {
        let input = Arc::new(Mailbox::default());
        let heap = Arc::new(WorkerHeapStats::default());
        let state = pipe_with_heap(Arc::clone(&input), Arc::clone(&heap));
        state.request_heap_refresh();
        assert_eq!(heap.pending(), Some(1));
        {
            let q = input.queue.lock().unwrap_or_else(|e| e.into_inner());
            assert!(q.woken, "first request must wake the worker mailbox");
        }
        // A second refresh while the first is still pending does not spam wake-ups.
        {
            let mut q = input.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.woken = false;
        }
        state.request_heap_refresh();
        {
            let q = input.queue.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!q.woken, "duplicate pending refresh must not wake again");
        }
        assert_eq!(heap.pending(), Some(1));
        // Publishing the pending generation allows the next request to wake again.
        heap.publish(7, 700, 1);
        state.request_heap_refresh();
        assert_eq!(heap.pending(), Some(2));
        {
            let q = input.queue.lock().unwrap_or_else(|e| e.into_inner());
            assert!(q.woken, "a new generation must wake the worker again");
        }
        assert_eq!(state.heap_totals(), (7, 700));
    }

    #[test]
    fn dead_worker_reports_zero_heap_and_cancels_pending_requests() {
        let input = Arc::new(Mailbox::default());
        let heap = Arc::new(WorkerHeapStats::default());
        let state = pipe_with_heap(Arc::clone(&input), Arc::clone(&heap));
        heap.publish(500, 50_000, 0);
        assert_eq!(state.heap_totals(), (500, 50_000));

        // A pending generation must not stay pending after the worker dies,
        // or every later refresh would be suppressed by the stale request.
        assert!(heap.request());
        assert_eq!(heap.pending(), Some(1));
        heap.mark_dead();
        assert_eq!(heap.pending(), None, "death must cancel the pending request");
        assert!(!heap.request(), "a dead worker must not be woken");
        assert_eq!(state.heap_totals(), (0, 0), "dead workers contribute nothing");
        assert_eq!(heap.read_pair(), None);

        // The owner refresh path stays silent for a dead worker.
        {
            let mut q = input.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.woken = false;
        }
        state.request_heap_refresh();
        {
            let q = input.queue.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!q.woken, "dead worker must not be woken");
        }

        // A publish racing death is dropped rather than resurrecting totals.
        heap.publish(1, 1, 2);
        assert_eq!(state.heap_totals(), (0, 0));
        assert_eq!(heap.read_pair(), None);
    }

    #[test]
    fn published_heap_pairs_are_read_coherently() {
        let heap = Arc::new(WorkerHeapStats::default());
        heap.publish(1, 2, 0);
        let reader = Arc::clone(&heap);
        let writer = Arc::clone(&heap);
        let stop = Arc::new(AtomicBool::new(false));
        let writer_stop = Arc::clone(&stop);
        // The writer keeps publishing pairs where bytes == objects * 2.
        let writer_thread = std::thread::spawn(move || {
            let mut i = 1u64;
            while !writer_stop.load(Ordering::Relaxed) {
                writer.publish(i, i * 2, i);
                i = i.wrapping_add(1);
            }
        });
        for _ in 0..20_000 {
            if let Some((objects, bytes)) = reader.read_pair() {
                assert_eq!(
                    bytes,
                    objects * 2,
                    "seqlock must never expose a torn snapshot: {objects} vs {bytes}"
                );
            }
        }
        stop.store(true, Ordering::Relaxed);
        writer_thread.join().expect("writer thread must join");
    }
}
