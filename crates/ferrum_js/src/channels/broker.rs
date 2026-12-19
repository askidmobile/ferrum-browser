//! Per-profile routing for BroadcastChannel across renderer processes.
//! Never accept an object ID, origin partition or destination tab from a
//! sending document. The message itself remains opaque in the browser.
use super::{Bus, JsRuntime, MAX_MESSAGE, MAX_QUEUE, MAX_TASKS, Message, ObjectKind, Snapshot};
use ferrum_net::broker::{Network, Renderer};
use ferrum_platform::ipc::{self, Service, Wire};
use ferrum_platform::wire_enum;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

enum Action {
    Open(String, String),
    Post(u64, Vec<u8>),
    Poll(Vec<u64>),
    Close(u64),
}
wire_enum!(Action{0=>Open(origin,name),1=>Post(id,bytes),2=>Poll(ids),3=>Close(id)});

#[derive(Default)]
pub(super) struct Registry(Mutex<Vec<Weak<Route>>>);
struct Route {
    partition: String,
    origin: String,
    name: String,
    id: u64,
    receiver: Weak<Mutex<Queue>>,
}
#[derive(Default)]
struct Queue {
    items: VecDeque<(u64, Arc<Vec<u8>>)>,
    size: usize,
}
impl Queue {
    fn push(&mut self, id: u64, bytes: &Arc<Vec<u8>>) {
        let cost = bytes.len() + 64;
        if self.items.len() < MAX_TASKS && self.size + cost <= MAX_QUEUE {
            self.size += cost;
            self.items.push_back((id, bytes.clone()));
        }
    }
}
#[derive(Default)]
pub struct ChannelBroker {
    inbox: Arc<Mutex<Queue>>,
    next: u64,
    routes: HashMap<u64, Arc<Route>>,
    names: usize,
}
impl ChannelBroker {
    pub fn handle(&mut self, bus: &Bus, net: &Network, bytes: &[u8]) -> ipc::Result<Vec<u8>> {
        let (document, action) = <(u64, Action)>::decode(bytes)?;
        let current = net.document == document;
        match action {
            Action::Open(origin, name) => {
                let mut list = bus.1.0.lock().unwrap_or_else(|e| e.into_inner());
                list.retain(|w| w.strong_count() > 0);
                if !current
                    || !net.permits_origin(&origin)
                    || list.len() >= 4096
                    || self.names + name.len() > MAX_MESSAGE
                {
                    return 0u64.encode();
                }
                self.next = self.next.wrapping_add(1);
                self.names += name.len();
                let entry = Arc::new(Route {
                    partition: net.top().origin(),
                    origin,
                    name,
                    id: self.next,
                    receiver: Arc::downgrade(&self.inbox),
                });
                list.push(Arc::downgrade(&entry));
                self.routes.insert(self.next, entry);
                self.next.encode()
            }
            Action::Post(id, bytes) => {
                let Some(source) = self
                    .routes
                    .get(&id)
                    .filter(|_| current && bytes.len() <= MAX_MESSAGE * 2)
                else {
                    return false.encode();
                };
                let payload = Arc::new(bytes);
                for other in bus
                    .1
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .filter_map(Weak::upgrade)
                {
                    if !Arc::ptr_eq(source, &other)
                        && source.partition == other.partition
                        && source.origin == other.origin
                        && source.name == other.name
                        && let Some(q) = other.receiver.upgrade()
                    {
                        q.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(other.id, &payload);
                    }
                }
                true.encode()
            }
            Action::Poll(ids) => {
                let mut events = Vec::<(u64, Vec<u8>)>::new();
                if current && ids.len() <= 4096 {
                    let keys: HashSet<_> = ids.into_iter().collect();
                    let mut q = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
                    let mut cost = 0;
                    q.items.retain(|(id, payload)| {
                        if !keys.contains(id) {
                            return true;
                        }
                        cost += payload.len() + 64;
                        events.push((*id, (**payload).clone()));
                        false
                    });
                    q.size -= cost;
                }
                events.encode()
            }
            Action::Close(id) => {
                if current && let Some(s) = self.routes.remove(&id) {
                    self.names -= s.name.len();
                    let mut q = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
                    q.items.retain(|(dest, _)| *dest != id);
                    q.size = q.items.iter().map(|(_, p)| p.len() + 64).sum();
                }
                true.encode()
            }
        }
    }
}

pub(super) struct Handle {
    host: Renderer,
    id: u64,
    closed: AtomicBool,
}
impl Handle {
    pub(super) fn open(host: &Renderer, origin: &str, name: &str) -> Option<Self> {
        let id: u64 = host
            .peer
            .request(
                Service::Channel,
                &(host.document, Action::Open(origin.into(), name.into())),
            )
            .ok()?;
        (id != 0).then(|| Self {
            host: host.clone(),
            id,
            closed: AtomicBool::new(false),
        })
    }
    fn send(&self, action: Action) -> bool {
        self.host
            .peer
            .request(Service::Channel, &(self.host.document, action))
            .unwrap_or(false)
    }
    pub(super) fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.send(Action::Close(self.id));
        }
    }
    pub(super) fn broadcast(&self, data: &Snapshot) -> bool {
        data.to_packet()
            .is_ok_and(|b| self.send(Action::Post(self.id, b)))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.close();
    }
}
pub(super) fn poll(rt: &JsRuntime) {
    let Some(host) = &rt.http_client.renderer else {
        return;
    };
    if rt.channels.subscriptions.is_empty() {
        return;
    }
    let mut recipients = HashMap::new();
    for receiver in &rt.channels.subscriptions {
        if let Some(o) = rt.heap.get(receiver.0)
            && let ObjectKind::Broadcast(sub) = &o.kind
            && let Some(ticket) = &sub.remote
            && !ticket.closed.load(Ordering::Acquire)
        {
            recipients.insert(ticket.id, sub);
        }
    }
    if recipients.is_empty() {
        return;
    }
    let op = Action::Poll(recipients.keys().copied().collect());
    let Ok(events) = host
        .peer
        .request::<Vec<(u64, Vec<u8>)>>(Service::Channel, &(host.document, op))
    else {
        return;
    };
    for (id, bytes) in events {
        if let Some(sub) = recipients.get(&id)
            && let Ok(value) = Snapshot::from_packet(&bytes, MAX_MESSAGE)
        {
            let mut queue = rt.channels.inbox.lock().unwrap_or_else(|e| e.into_inner());
            if !queue.push(Message {
                seq: 0,
                receiver: sub.receiver,
                data: Arc::new(value),
                subscription: Some(Arc::downgrade(sub)),
            }) {
                break;
            }
        }
    }
}
