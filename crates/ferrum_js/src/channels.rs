//! Message tasks for entangled ports and origin-partitioned broadcast
//! channels. Only structured clones can enter another document's queue.
//! The browser owns a bus per profile. All references from it are weak.
use crate::events;
use crate::structured::Snapshot;
use crate::value::{NativeFn, ObjectKind};
use crate::web_apis::throw_dom_exception;
use crate::{JsRuntime, JsVal, ObjId};
use std::collections::{HashSet, VecDeque};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

mod broker;
pub use broker::ChannelBroker;

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_QUEUE: usize = 16 * 1024 * 1024;
const MAX_TASKS: usize = 2048;
type ResultValue = Result<JsVal, JsVal>;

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
    fn push(&mut self, m: Message) -> bool {
        if self.queue.len() >= MAX_TASKS || self.bytes + m.data.size > MAX_QUEUE {
            return false;
        }
        self.bytes += m.data.size;
        self.queue.push_back(m);
        true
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
    subscriptions: Vec<ObjId>,
}
impl State {
    pub(crate) fn busy(&self) -> bool {
        self.inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .iter()
            .any(|m| m.subscription.is_some() || self.started.contains(&m.receiver))
    }
    pub(crate) fn trace(&self, rt: &JsRuntime, mut mark: impl FnMut(ObjId)) {
        for m in &self.inbox.lock().unwrap_or_else(|e| e.into_inner()).queue {
            if m.subscription.is_some() || self.started.contains(&m.receiver) {
                mark(m.receiver);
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
fn channel(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ResultValue {
    let p = Some(rt.dom_interfaces["MessagePort"]);
    let a = rt.alloc_obj(p, ObjectKind::MessagePort(None));
    let b = rt.alloc_obj(p, ObjectKind::MessagePort(Some(a)));
    rt.heap[a.0].kind = ObjectKind::MessagePort(Some(b));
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
    let (snapshot,transfers)=crate::structured::prepare(rt,value,args.get(1),true,MAX_MESSAGE)?;
    let data=Arc::new(snapshot);
    if let ObjectKind::MessagePort(Some(receiver)) = rt.heap[id.0].kind {
        let ok = rt
            .channels
            .inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Message {
                receiver,
                data,
                subscription: None,
            });
        if !ok {
            return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
        }
    }
    crate::structured::detach(rt,transfers);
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
                    receiver: other.receiver,
                    data: data.clone(),
                    subscription: Some(Arc::downgrade(&other)),
                });
        }
    }
    Ok(JsVal::Undefined)
}

pub(crate) fn deliver_snapshot(rt: &mut JsRuntime, id: ObjId, message:&crate::structured::Snapshot, origin: &str) {
    let (kind,data)=if message.allowed(rt){("message",message.restore(rt))}else{("messageerror",JsVal::Null)};
    message_event(rt,id,kind,data,origin);
}
pub(crate) fn deliver(rt:&mut JsRuntime,id:ObjId,data:JsVal,origin:&str){
    message_event(rt,id,"message",data,origin);
}
fn message_event(rt:&mut JsRuntime,id:ObjId,kind:&str,data:JsVal,origin:&str){
    let ev = events::create(rt, kind, true);
    rt.set_prop_raw(ev, "data", data);
    rt.set_prop_raw(ev, "origin", JsVal::str(origin));
    rt.set_prop_raw(ev, "lastEventId", JsVal::str(""));
    rt.set_prop_raw(ev, "source", JsVal::Null);
    let ports = rt.alloc_array(Vec::new());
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
    let mut offset = 0;
    // A message handler can post the next task for its scheduler (React and
    // site schedulers do this). Drain newly queued messages too while the
    // 16 ms turn budget allows instead of deferring each hop to the next frame.
    for _ in 0..MAX_TASKS {
        let m = {
            let mut inbox = rt.channels.inbox.lock().unwrap_or_else(|e| e.into_inner());
            let Some(item) = inbox.queue.get(offset) else {
                break;
            };
            if item.subscription.is_none() && !rt.channels.started.contains(&item.receiver) {
                offset += 1;
                continue;
            }
            let m = inbox.queue.remove(offset).unwrap();
            inbox.bytes -= m.data.size;
            m
        };
        let recipient = if let Some(handle) = m.subscription {
            let Some(channel) = handle.upgrade() else {
                continue;
            };
            if channel.closed.load(Ordering::Acquire)
                || !matches!(rt.heap.get(m.receiver.0).map(|o| &o.kind), Some(ObjectKind::Broadcast(current)) if Arc::ptr_eq(current,&channel))
            {
                continue;
            }
            Some(channel)
        } else {
            None
        };
        let realm = rt.heap.get(m.receiver.0).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            continue;
        }
        rt.step_budget = rt.task_budget();
        let origin = recipient.as_ref().map_or("", |s| s.origin.as_str());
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
        rt.channels.start(id);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(p, "close", |rt, t, _| {
        let id = port(rt, t)?;
        if let ObjectKind::MessagePort(Some(peer)) = rt.heap[id.0].kind {
            rt.heap[id.0].kind = ObjectKind::MessagePort(None);
            rt.heap[peer.0].kind = ObjectKind::MessagePort(None);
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
