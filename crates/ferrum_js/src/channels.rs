//! Message tasks for entangled ports and origin-partitioned broadcast
//! channels. Only structured clones can enter another document's queue.
//! The browser owns a bus per profile. All references from it are weak.
use crate::events;
use crate::structured::Snapshot;
use crate::value::{NativeFn, ObjectKind};
use crate::web_apis::throw_dom_exception;
use crate::{JsRuntime, JsVal, ObjId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

mod broker;
pub use broker::ChannelBroker;

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_QUEUE: usize = 16 * 1024 * 1024;
const MAX_TASKS: usize = 2048;
type ResultValue = Result<JsVal, JsVal>;
type Waker = Arc<dyn Fn() + Send + Sync>;

static NEXT_MSG_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PortSide {
    A = 0,
    B = 1,
}

impl PortSide {
    #[inline]
    pub fn peer(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
    #[inline]
    fn idx(self) -> usize {
        self as usize
    }
}

pub struct PortMessage {
    seq: u64,
    data: Arc<Snapshot>,
    ports: Vec<TransferredPort>,
}

/// An in-flight transferred `MessagePort` endpoint carried across realms,
/// iframes, `Tab`s, or `Worker`s. Dropping it without adopting it closes its
/// side of the entangled channel so the peer does not leak queued tasks.
pub struct TransferredPort {
    inner: Option<(Arc<PortPair>, PortSide)>,
}

impl TransferredPort {
    pub(crate) fn entangled(pair: Arc<PortPair>, side: PortSide) -> Self {
        Self {
            inner: Some((pair, side)),
        }
    }
    pub(crate) fn closed() -> Self {
        Self { inner: None }
    }
    fn take(mut self) -> Option<(Arc<PortPair>, PortSide)> {
        self.inner.take()
    }
}

impl Drop for TransferredPort {
    fn drop(&mut self) {
        if let Some((pair, side)) = self.inner.take() {
            pair.mark_side_dropped(side);
        }
    }
}

#[derive(Default)]
struct SideQueue {
    queue: VecDeque<PortMessage>,
    bytes: usize,
    closed: bool,
    waker: Option<Waker>,
}

#[derive(Default)]
struct PortPairInner {
    sides: [SideQueue; 2],
    disentangled: bool,
}

/// Shared bidirectional channel backing an entangled `MessagePort` pair.
/// Safe to pass across same-heap realms, `Child` `Tab` runtimes, and worker threads.
#[derive(Default)]
pub struct PortPair {
    inner: Mutex<PortPairInner>,
    pending: [AtomicUsize; 2],
    disentangled: AtomicBool,
}

impl PortPair {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    #[inline]
    pub(crate) fn has_pending(&self, side: PortSide) -> bool {
        self.pending[side.idx()].load(Ordering::Acquire) > 0
    }

    #[inline]
    pub(crate) fn is_disentangled(&self) -> bool {
        self.disentangled.load(Ordering::Acquire)
    }

    pub(crate) fn can_receive(&self, side: PortSide) -> bool {
        if self.is_disentangled() {
            return false;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !guard.disentangled && !guard.sides[side.idx()].closed
    }

    pub(crate) fn peer_alive(&self, side: PortSide) -> bool {
        if self.is_disentangled() {
            return false;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !guard.disentangled && !guard.sides[side.peer().idx()].closed
    }

    pub(crate) fn set_waker(&self, side: PortSide, waker: Option<Waker>) {
        let old = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut guard.sides[side.idx()].waker, waker)
        };
        drop(old);
    }

    pub(crate) fn can_enqueue_peer(&self, from: PortSide, size: usize) -> bool {
        if self.is_disentangled() {
            return true; // silent no-op on closed/disentangled port
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let dst = &guard.sides[from.peer().idx()];
        if guard.disentangled || dst.closed {
            return true;
        }
        dst.queue.len() < MAX_TASKS && dst.bytes.saturating_add(size) <= MAX_QUEUE
    }

    fn post_to_peer(&self, from: PortSide, data: Arc<Snapshot>, ports: Vec<TransferredPort>) -> bool {
        if self.is_disentangled() {
            return true;
        }
        let (ok, waker, rejected_ports) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.disentangled {
                (true, None, Some(ports))
            } else {
                let peer_idx = from.peer().idx();
                let dst = &mut guard.sides[peer_idx];
                if dst.closed {
                    (true, None, Some(ports))
                } else if dst.queue.len() >= MAX_TASKS
                    || dst.bytes.saturating_add(data.size) > MAX_QUEUE
                {
                    (false, None, Some(ports))
                } else {
                    let seq = NEXT_MSG_SEQ.fetch_add(1, Ordering::Relaxed);
                    dst.bytes += data.size;
                    dst.queue.push_back(PortMessage { seq, data, ports });
                    self.pending[peer_idx].store(dst.queue.len(), Ordering::Release);
                    (true, dst.waker.clone(), None)
                }
            }
        };
        // Drop any rejected `TransferredPort`s strictly outside `self.inner` so
        // mutual port-transfer cycles can never re-enter a locked pair mutex.
        drop(rejected_ports);
        if let Some(wake) = waker {
            wake();
        }
        ok
    }

    fn peek_seq(&self, side: PortSide) -> Option<u64> {
        if !self.has_pending(side) {
            return None;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.sides[side.idx()].queue.front().map(|m| m.seq)
    }

    fn pop(&self, side: PortSide) -> Option<PortMessage> {
        if !self.has_pending(side) {
            return None;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = &mut guard.sides[side.idx()];
        let msg = q.queue.pop_front()?;
        q.bytes = q.bytes.saturating_sub(msg.data.size);
        self.pending[side.idx()].store(q.queue.len(), Ordering::Release);
        Some(msg)
    }

    fn close_and_disentangle(&self, side: PortSide) {
        self.disentangled.store(true, Ordering::Release);
        let (dropped_queue, dropped_waker) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.disentangled = true;
            let q = &mut guard.sides[side.idx()];
            q.closed = true;
            let dropped_queue = std::mem::take(&mut q.queue);
            q.bytes = 0;
            let dropped_waker = q.waker.take();
            self.pending[side.idx()].store(0, Ordering::Release);
            (dropped_queue, dropped_waker)
        };
        drop(dropped_waker);
        drop(dropped_queue);
    }

    pub(crate) fn mark_side_dropped(&self, side: PortSide) {
        let (dropped_queue, dropped_waker) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let q = &mut guard.sides[side.idx()];
            q.closed = true;
            let dropped_queue = std::mem::take(&mut q.queue);
            q.bytes = 0;
            let dropped_waker = q.waker.take();
            self.pending[side.idx()].store(0, Ordering::Release);
            (dropped_queue, dropped_waker)
        };
        drop(dropped_waker);
        drop(dropped_queue);
    }
}

/// Ownership guard for one side of a live JS `MessagePort`. Wrapped in `Arc`
/// inside `ObjectKind::MessagePort` so temporary `ObjectKind::clone()` never
/// triggers `Drop`; only GC sweep or `JsRuntime` teardown closes the side
/// (unless `transferred` was set when moving ownership to a `TransferredPort`).
pub struct PortEndGuard {
    pub(crate) pair: Arc<PortPair>,
    pub(crate) side: PortSide,
    transferred: AtomicBool,
}

impl Drop for PortEndGuard {
    fn drop(&mut self) {
        if !self.transferred.load(Ordering::Acquire) {
            self.pair.mark_side_dropped(self.side);
        }
    }
}

#[derive(Clone)]
pub enum PortState {
    Entangled(Arc<PortEndGuard>),
    Closed,
    Detached,
}

#[derive(Default, Clone)]
pub struct Bus(Arc<Mutex<Vec<Weak<Subscription>>>>, Arc<broker::Registry>);

pub struct Subscription {
    remote: Option<broker::Handle>,
    name: String,
    origin: String,
    partition: String,
    inbox: Weak<Mutex<Inbox>>,
    receiver: ObjId,
    closed: AtomicBool,
}
struct Message {
    seq: u64,
    receiver: ObjId,
    data: Arc<Snapshot>,
    // A GC can race with a sender on another thread. Object IDs alone
    // cannot distinguish a dead channel from a reused arena slot.
    subscription: Option<Weak<Subscription>>,
}
#[derive(Default)]
struct Inbox {
    queue: VecDeque<Message>,
    bytes: usize,
}
impl Inbox {
    fn push(&mut self, mut m: Message) -> bool {
        if self.queue.len() >= MAX_TASKS || self.bytes + m.data.size > MAX_QUEUE {
            return false;
        }
        m.seq = NEXT_MSG_SEQ.fetch_add(1, Ordering::Relaxed);
        self.bytes += m.data.size;
        self.queue.push_back(m);
        true
    }
    fn peek_seq(&self) -> Option<u64> {
        self.queue.front().map(|m| m.seq)
    }
    fn retain(&mut self, keep: impl Fn(ObjId) -> bool) {
        self.queue.retain(|m| keep(m.receiver));
        self.bytes = self.queue.iter().map(|m| m.data.size).sum();
    }
}
#[derive(Default)]
pub(crate) struct State {
    pub(crate) bus: Bus,
    pub(crate) partition: Option<String>,
    inbox: Arc<Mutex<Inbox>>,
    started: HashSet<ObjId>,
    active_ports: HashMap<ObjId, (Weak<PortPair>, PortSide)>,
    by_pair: HashMap<(usize, PortSide), ObjId>,
    subscriptions: Vec<ObjId>,
}
impl State {
    fn register_port(&mut self, id: ObjId, pair: &Arc<PortPair>, side: PortSide, waker: Option<Waker>) {
        let key = (Arc::as_ptr(pair) as usize, side);
        pair.set_waker(side, waker);
        self.active_ports.insert(id, (Arc::downgrade(pair), side));
        self.by_pair.insert(key, id);
    }
    fn unregister_port(&mut self, id: ObjId) {
        self.started.remove(&id);
        if let Some((weak, side)) = self.active_ports.remove(&id) {
            if let Some(pair) = weak.upgrade() {
                pair.set_waker(side, None);
                let key = (Arc::as_ptr(&pair) as usize, side);
                if self.by_pair.get(&key) == Some(&id) {
                    self.by_pair.remove(&key);
                }
            } else {
                self.by_pair.retain(|_, v| *v != id);
            }
        }
    }
    pub(crate) fn update_waker(&self, waker: &Waker) {
        for (weak, side) in self.active_ports.values() {
            if let Some(pair) = weak.upgrade() {
                pair.set_waker(*side, Some(Arc::clone(waker)));
            }
        }
    }
    pub(crate) fn local_peer(&self, guard: &PortEndGuard) -> Option<ObjId> {
        let key = (Arc::as_ptr(&guard.pair) as usize, guard.side.peer());
        self.by_pair.get(&key).copied()
    }
    pub(crate) fn busy(&self) -> bool {
        if self
            .inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .iter()
            .any(|m| m.subscription.is_some() || self.started.contains(&m.receiver))
        {
            return true;
        }
        self.started.iter().any(|id| {
            self.active_ports
                .get(id)
                .and_then(|(w, s)| w.upgrade().map(|p| p.has_pending(*s)))
                .unwrap_or(false)
        })
    }
    pub(crate) fn trace(&self, rt: &JsRuntime, mut mark: impl FnMut(ObjId)) {
        for m in &self.inbox.lock().unwrap_or_else(|e| e.into_inner()).queue {
            if m.subscription.is_some() || self.started.contains(&m.receiver) {
                mark(m.receiver);
            }
        }
        for (&id, (weak, side)) in &self.active_ports {
            let Some(pair) = weak.upgrade() else {
                continue;
            };
            if self.started.contains(&id) && pair.has_pending(*side) {
                mark(id);
                continue;
            }
            if rt.events.observes_messages(id) {
                let peer_local = self
                    .by_pair
                    .contains_key(&(Arc::as_ptr(&pair) as usize, side.peer()));
                // `pair` itself holds +1 strong count and `PortEndGuard` in this
                // heap holds +1, so a live remote peer or in-flight transfer
                // requires strong_count > 2 and an unclosed peer side.
                if !peer_local
                    && pair.can_receive(*side)
                    && pair.peer_alive(*side)
                    && Arc::strong_count(&pair) > 2
                {
                    mark(id);
                }
            }
        }
        for &id in &self.subscriptions {
            if rt.events.observes_messages(id) {
                mark(id);
            }
        }
    }
    pub(crate) fn sweep(&mut self, live: &[bool]) {
        self.started.retain(|o| live[o.0]);
        self.active_ports.retain(|o, _| live[o.0]);
        self.by_pair.retain(|_, o| live[o.0]);
        self.subscriptions.retain(|o| live[o.0]);
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|o| live[o.0]);
    }
    pub(crate) fn start(&mut self, port: ObjId) {
        self.started.insert(port);
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &[crate::value::JsObject]) {
        if realm == 0 {
            return;
        }
        let is_dead = |id: ObjId| heap.get(id.0).is_some_and(|o| o.realm == realm);
        for &id in &self.subscriptions {
            if is_dead(id)
                && let Some(ObjectKind::Broadcast(sub)) = heap.get(id.0).map(|o| &o.kind)
            {
                sub.closed.store(true, Ordering::Release);
            }
        }
        for (&id, (weak, side)) in &self.active_ports {
            if is_dead(id)
                && let Some(pair) = weak.upgrade()
            {
                pair.mark_side_dropped(*side);
            }
        }
        self.active_ports.retain(|&id, _| !is_dead(id));
        self.by_pair.retain(|_, &mut id| !is_dead(id));
        self.subscriptions.retain(|&id| !is_dead(id));
        self.started.retain(|&id| !is_dead(id));
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id| !is_dead(id));
    }
}
impl JsRuntime {
    /// Connect before executing document scripts. Third-party frames can
    /// reach only contexts with the same top-level origin and own origin.
    pub fn connect_channels(&mut self, bus: &Bus, top_origin: &str) {
        self.channels.bus = bus.clone();
        self.channels.partition = Some(top_origin.to_string());
    }
}

pub(crate) fn is_transferable_port(rt: &JsRuntime, id: ObjId) -> bool {
    matches!(
        &rt.heap[id.0].kind,
        ObjectKind::MessagePort(PortState::Entangled(_))
    )
}

pub(crate) fn transfer_port(rt: &mut JsRuntime, id: ObjId) -> TransferredPort {
    rt.channels.unregister_port(id);
    let prev = std::mem::replace(
        &mut rt.heap[id.0].kind,
        ObjectKind::MessagePort(PortState::Detached),
    );
    match prev {
        ObjectKind::MessagePort(PortState::Entangled(guard)) => {
            guard.transferred.store(true, Ordering::Release);
            TransferredPort::entangled(Arc::clone(&guard.pair), guard.side)
        }
        _ => TransferredPort::closed(),
    }
}

pub(crate) fn adopt_port(rt: &mut JsRuntime, port: TransferredPort) -> ObjId {
    let proto = Some(rt.dom_interfaces["MessagePort"]);
    if let Some((pair, side)) = port.take() {
        let guard = Arc::new(PortEndGuard {
            pair: Arc::clone(&pair),
            side,
            transferred: AtomicBool::new(false),
        });
        let id = rt.alloc_obj(proto, ObjectKind::MessagePort(PortState::Entangled(guard)));
        let waker = rt.requests.net_waker.clone();
        rt.channels.register_port(id, &pair, side, waker);
        id
    } else {
        rt.alloc_obj(proto, ObjectKind::MessagePort(PortState::Closed))
    }
}

fn channel(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultValue {
    let p = Some(rt.dom_interfaces["MessagePort"]);
    let pair = PortPair::new();
    let guard_a = Arc::new(PortEndGuard {
        pair: Arc::clone(&pair),
        side: PortSide::A,
        transferred: AtomicBool::new(false),
    });
    let guard_b = Arc::new(PortEndGuard {
        pair: Arc::clone(&pair),
        side: PortSide::B,
        transferred: AtomicBool::new(false),
    });
    let a = rt.alloc_obj(p, ObjectKind::MessagePort(PortState::Entangled(guard_a)));
    let b = rt.alloc_obj(p, ObjectKind::MessagePort(PortState::Entangled(guard_b)));
    let waker = rt.requests.net_waker.clone();
    rt.channels.register_port(a, &pair, PortSide::A, waker.clone());
    rt.channels.register_port(b, &pair, PortSide::B, waker);
    let o = rt.alloc_obj(
        Some(rt.dom_interfaces["MessageChannel"]),
        ObjectKind::MessageChannel,
    );
    rt.set_prop_raw(o, "port1", JsVal::Object(a));
    rt.set_prop_raw(o, "port2", JsVal::Object(b));
    Ok(JsVal::Object(o))
}
fn port(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(o) = this
        && matches!(rt.heap[o.0].kind, ObjectKind::MessagePort(_))
    {
        Ok(o)
    } else {
        Err(rt.throw_str("TypeError: expected MessagePort"))
    }
}
fn send(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultValue {
    let id = port(rt, this)?;
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: missing message"));
    };
    let (snapshot, transfers) = crate::structured::prepare(rt, value, args.get(1), true, MAX_MESSAGE)?;
    // WHATWG HTML §9.3.2: transferring the source port or its entangled target port throws DataCloneError.
    let source_pair = match &rt.heap[id.0].kind {
        ObjectKind::MessagePort(PortState::Entangled(g)) => Some((Arc::clone(&g.pair), g.side)),
        _ => None,
    };
    for &pid in &transfers.ports {
        if pid == id {
            return Err(throw_dom_exception(rt, 25, "DataCloneError"));
        }
        if let Some((ref pair, _)) = source_pair
            && let ObjectKind::MessagePort(PortState::Entangled(pg)) = &rt.heap[pid.0].kind
            && Arc::ptr_eq(pair, &pg.pair)
        {
            return Err(throw_dom_exception(rt, 25, "DataCloneError"));
        }
    }
    if let Some((ref pair, side)) = source_pair
        && !pair.can_enqueue_peer(side, snapshot.size)
    {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let transferred_ports = crate::structured::commit_transfer(rt, transfers);
    let data = Arc::new(snapshot);
    if let Some((pair, side)) = source_pair
        && !pair.post_to_peer(side, data, transferred_ports)
    {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    Ok(JsVal::Undefined)
}
fn subscribe(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultValue {
    let Some(v) = args.first() else {
        return Err(rt.throw_str("TypeError: broadcast name required"));
    };
    if rt.frames.opaque || !matches!(rt.base_url.scheme.as_str(), "http" | "https") {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    }
    let name = rt.val_to_string(v);
    let origin = rt.base_url.origin();
    let partition = rt
        .channels
        .partition
        .clone()
        .unwrap_or_else(|| origin.clone());
    let receiver = rt.alloc_obj(
        Some(rt.dom_interfaces["BroadcastChannel"]),
        ObjectKind::Ordinary,
    );
    let remote = if let Some(host) = &rt.http_client.renderer {
        let Some(handle) = broker::Handle::open(host, &origin, &name) else {
            return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
        };
        Some(handle)
    } else {
        None
    };
    let sub = Arc::new(Subscription {
        remote,
        name,
        origin,
        partition,
        receiver,
        inbox: Arc::downgrade(&rt.channels.inbox),
        closed: AtomicBool::new(false),
    });
    let bus = rt.channels.bus.clone();
    let mut list = bus.0.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|s| {
        s.upgrade()
            .is_some_and(|p| !p.closed.load(Ordering::Acquire))
    });
    if list.len() >= 4096 {
        drop(list);
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    list.push(Arc::downgrade(&sub));
    drop(list);
    rt.channels.subscriptions.push(receiver);
    rt.set_prop_raw(receiver, "name", JsVal::str(&sub.name));
    rt.heap[receiver.0].kind = ObjectKind::Broadcast(sub);
    Ok(JsVal::Object(receiver))
}
fn subscription(rt: &mut JsRuntime, this: JsVal) -> Result<Arc<Subscription>, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::Broadcast(s) = &rt.heap[id.0].kind
    {
        Ok(s.clone())
    } else {
        Err(rt.throw_str("TypeError: expected BroadcastChannel"))
    }
}
fn broadcast(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultValue {
    let source = subscription(rt, this)?;
    if source.closed.load(Ordering::Acquire) {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: missing message"));
    };
    let data = Arc::new(Snapshot::capture(rt, value, MAX_MESSAGE)?);
    if let Some(ticket) = &source.remote {
        if !ticket.broadcast(&data) {
            return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
        }
        return Ok(JsVal::Undefined);
    }
    for other in rt
        .channels
        .bus
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
    {
        if Arc::ptr_eq(&source, &other)
            || other.closed.load(Ordering::Acquire)
            || other.name != source.name
            || other.origin != source.origin
            || other.partition != source.partition
        {
            continue;
        }
        if let Some(inbox) = other.inbox.upgrade() {
            inbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Message {
                    seq: 0,
                    receiver: other.receiver,
                    data: data.clone(),
                    subscription: Some(Arc::downgrade(&other)),
                });
        }
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn deliver_snapshot(
    rt: &mut JsRuntime,
    id: ObjId,
    message: &crate::structured::Snapshot,
    origin: &str,
) {
    deliver_snapshot_with_ports(rt, id, message, Vec::new(), origin);
}
pub(crate) fn deliver_snapshot_with_ports(
    rt: &mut JsRuntime,
    id: ObjId,
    message: &crate::structured::Snapshot,
    ports: Vec<TransferredPort>,
    origin: &str,
) {
    let (kind, data, adopted) = if message.allowed(rt) {
        let adopted: Vec<ObjId> = ports.into_iter().map(|tp| adopt_port(rt, tp)).collect();
        let data = message.restore_with_ports(rt, &adopted);
        ("message", data, adopted)
    } else {
        ("messageerror", JsVal::Null, Vec::new())
    };
    message_event_with_ports(rt, id, kind, data, origin, adopted);
}
pub(crate) fn deliver(rt: &mut JsRuntime, id: ObjId, data: JsVal, origin: &str) {
    message_event_with_ports(rt, id, "message", data, origin, Vec::new());
}
fn message_event_with_ports(
    rt: &mut JsRuntime,
    id: ObjId,
    kind: &str,
    data: JsVal,
    origin: &str,
    port_ids: Vec<ObjId>,
) {
    let ev = events::create(rt, kind, true);
    rt.set_prop_raw(ev, "data", data);
    rt.set_prop_raw(ev, "origin", JsVal::str(origin));
    rt.set_prop_raw(ev, "lastEventId", JsVal::str(""));
    rt.set_prop_raw(ev, "source", JsVal::Null);
    let ports = rt.alloc_frozen_array(port_ids.into_iter().map(JsVal::Object).collect());
    rt.set_prop_raw(ev, "ports", JsVal::Object(ports));
    events::dispatch(rt, id, ev);
    rt.drain_microtasks();
}
pub(crate) fn tick(rt: &mut JsRuntime, frame_deadline: f64) -> bool {
    broker::poll(rt);
    if !rt.channels.busy() {
        return false;
    }
    let mut ran = false;
    let end = (rt.now_ms() + 16.).min(frame_deadline);
    // A message handler can post the next task for its scheduler (React and
    // site schedulers do this). Drain newly queued messages too while the
    // 16 ms turn budget allows instead of deferring each hop to the next frame.
    for _ in 0..MAX_TASKS {
        // Pick the earliest pending message across started MessagePorts and
        // BroadcastChannel subscriptions using the shared FIFO sequence number
        // so continuously busy MessagePorts never starve BroadcastChannel tasks.
        let mut next_port: Option<(u64, ObjId, Arc<PortPair>, PortSide)> = None;
        for &pid in &rt.channels.started {
            let Some((weak, side)) = rt.channels.active_ports.get(&pid) else {
                continue;
            };
            let Some(pair) = weak.upgrade() else {
                continue;
            };
            if let Some(seq) = pair.peek_seq(*side)
                && next_port.as_ref().is_none_or(|(best, ..)| seq < *best)
            {
                next_port = Some((seq, pid, pair, *side));
            }
        }
        let next_broadcast_seq = rt
            .channels
            .inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek_seq();
        let take_port = match (next_port.as_ref(), next_broadcast_seq) {
            (Some((p_seq, ..)), Some(b_seq)) => *p_seq <= b_seq,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if take_port && let Some((_, pid, pair, side)) = next_port {
            if let Some(msg) = pair.pop(side) {
                let realm = rt.heap.get(pid.0).map_or(0, |o| o.realm);
                if (realm == 0 || rt.realms.is_active(realm))
                    && matches!(
                        rt.heap.get(pid.0).map(|o| &o.kind),
                        Some(ObjectKind::MessagePort(PortState::Entangled(_)))
                    )
                {
                    rt.step_budget = rt.task_budget();
                    rt.with_realm(realm, |rt| {
                        deliver_snapshot_with_ports(rt, pid, &msg.data, msg.ports, "");
                    });
                    ran = true;
                }
            }
            if rt.agent_checkpoint_pending() || rt.now_ms() >= end || crate::interrupt::requested() {
                break;
            }
            continue;
        }
        // Drain next BroadcastChannel message from inbox.
        let m = {
            let mut inbox = rt.channels.inbox.lock().unwrap_or_else(|e| e.into_inner());
            let Some(m) = inbox.queue.pop_front() else {
                break;
            };
            inbox.bytes = inbox.bytes.saturating_sub(m.data.size);
            m
        };
        let Some(handle) = m.subscription else {
            continue;
        };
        let Some(channel) = handle.upgrade() else {
            continue;
        };
        if channel.closed.load(Ordering::Acquire)
            || !matches!(rt.heap.get(m.receiver.0).map(|o| &o.kind), Some(ObjectKind::Broadcast(current)) if Arc::ptr_eq(current, &channel))
        {
            continue;
        }
        let realm = rt.heap.get(m.receiver.0).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            continue;
        }
        rt.step_budget = rt.task_budget();
        let origin = channel.origin.as_str();
        rt.with_realm(realm, |rt| {
            deliver_snapshot(rt, m.receiver, &m.data, origin);
        });
        ran = true;
        if rt.agent_checkpoint_pending()
            || rt.now_ms() >= end
            || crate::interrupt::requested()
            || crate::interrupt::yield_requested()
        {
            break;
        }
    }
    ran
}

pub(crate) fn interface(
    rt: &mut JsRuntime,
    name: &'static str,
    ctor: NativeFn,
    target: bool,
) -> (ObjId, ObjId) {
    let base = if target {
        events::prototype(rt, "EventTarget").unwrap_or(rt.object_proto)
    } else {
        rt.object_proto
    };
    let p = rt.alloc_obj(Some(base), ObjectKind::Ordinary);
    rt.dom_interfaces.insert(name, p);
    let c = rt.alloc_native_fn(name, ctor);
    rt.set_hidden(p, "constructor", JsVal::Object(c));
    rt.set_hidden(p, "@@toStringTag", JsVal::str(name));
    rt.set_hidden(c, "prototype", JsVal::Object(p));
    rt.set_global(name, JsVal::Object(c));
    (c, p)
}
pub(crate) fn install(rt: &mut JsRuntime) {
    interface(rt, "MessageChannel", channel, false);
    let (_, p) = interface(
        rt,
        "MessagePort",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        true,
    );
    let (_, b) = interface(rt, "BroadcastChannel", subscribe, true);
    for target in [p, b] {
        for key in ["onmessage", "onmessageerror"] {
            rt.set_hidden(target, key, JsVal::Null);
        }
    }
    rt.set_native_method(p, "postMessage", send);
    rt.set_native_method(p, "start", |rt, t, _| {
        let id = port(rt, t)?;
        if matches!(
            rt.heap[id.0].kind,
            ObjectKind::MessagePort(PortState::Entangled(_))
        ) {
            rt.channels.start(id);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(p, "close", |rt, t, _| {
        let id = port(rt, t)?;
        rt.channels.unregister_port(id);
        let prev = std::mem::replace(
            &mut rt.heap[id.0].kind,
            ObjectKind::MessagePort(PortState::Closed),
        );
        match prev {
            ObjectKind::MessagePort(PortState::Entangled(guard)) => {
                guard.transferred.store(true, Ordering::Release);
                guard.pair.close_and_disentangle(guard.side);
            }
            ObjectKind::MessagePort(PortState::Detached) => {
                rt.heap[id.0].kind = ObjectKind::MessagePort(PortState::Detached);
            }
            _ => {}
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(b, "postMessage", broadcast);
    rt.set_native_method(b, "close", |rt, t, _| {
        let sub = subscription(rt, t)?;
        sub.closed.store(true, Ordering::Release);
        if let Some(ticket) = &sub.remote {
            ticket.close();
        }
        rt.channels.subscriptions.retain(|&id| id != sub.receiver);
        Ok(JsVal::Undefined)
    });
}
