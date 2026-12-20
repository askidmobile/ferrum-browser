//! Keep the authoritative areas and quota in the browser. Each realm
//! receives a local read snapshot, then ordered changes from its peers.
//! Writes are acknowledged synchronously, including quota failures.
use super::*;
use ferrum_net::broker::{Network, Renderer};
use ferrum_platform::ipc::{self, Service, Wire};
use ferrum_platform::{wire_enum, wire_fields};

type Rows = Vec<(String, String)>;
wire_fields!(Change {
    key,
    old,
    new,
    url,
    persistent
});
enum Action {
    Open(Url),
    Poll(u64),
    Edit(u64, Url, bool, Option<String>, Option<String>),
    Close(u64),
}
wire_enum!(Action{0=>Open(url),1=>Poll(id),2=>Edit(id,url,persistent,key,value),3=>Close(id)});
#[derive(Default)]
struct Reply {
    id: u64,
    accepted: bool,
    values: Option<(Rows, Rows)>,
    changes: Vec<Change>,
}
wire_fields!(Reply {
    id,
    accepted,
    values,
    changes
});
struct Subscriber {
    url: Url,
    inbox: Arc<Mutex<Inbox>>,
    areas: [Area; 2],
}
impl Subscriber {
    fn answer(&self, id: u64, accepted: bool, opening: bool) -> Reply {
        let changes = std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        let snapshot = |a: &Area| {
            let store = a.bucket.lock().unwrap_or_else(|e| e.into_inner());
            store
                .values
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        // An overflowing event queue must not permanently desynchronize
        // the values even if a background document was suspended.
        let values = (opening || changes.overflow)
            .then(|| (snapshot(&self.areas[0]), snapshot(&self.areas[1])));
        Reply {
            id,
            accepted,
            values,
            changes: changes
                .queue
                .into_iter()
                .map(Arc::unwrap_or_clone)
                .collect(),
        }
    }
}
/// One per top-level browsing context. Clearing subscriptions on a
/// navigation must not destroy the tab's sessionStorage.
#[derive(Default)]
pub struct StorageBroker {
    databases:crate::indexed::broker::Broker,
    session: StorageNamespace,
    next: u64,
    clients: HashMap<u64, Subscriber>,
}
impl StorageBroker {
    pub fn with_session(session: StorageNamespace) -> Self {
        Self {
            session,
            ..Self::default()
        }
    }
    pub fn indexed(&mut self,profile:&StorageNamespace,net:&Network,bytes:&[u8])->ipc::Result<Vec<u8>>{
        self.databases.handle(&profile.databases,net,bytes)
    }
    pub fn navigate(&mut self) {
        self.databases.reset();
        self.clients.clear();
    }
    pub fn handle(
        &mut self,
        profile: &StorageNamespace,
        net: &Network,
        bytes: &[u8],
    ) -> ipc::Result<Vec<u8>> {
        self.handle_with_blank_origin(profile, net, None, bytes)
    }
    pub fn handle_with_blank_origin(
        &mut self,
        profile: &StorageNamespace,
        net: &Network,
        blank_origin: Option<&str>,
        bytes: &[u8],
    ) -> ipc::Result<Vec<u8>> {
        let (document, op) = <(u64, Action)>::decode(bytes)?;
        if document != net.document {
            return Reply::default().encode();
        }
        let answer = match op {
            Action::Open(url) => {
                let top = net.top();
                let is_inherited_blank = top.scheme == "about"
                    && top.opaque.as_deref() == Some("blank")
                    && matches!(url.scheme.as_str(), "http" | "https")
                    && blank_origin == Some(url.origin().as_str());
                let effective_top = if is_inherited_blank { url.clone() } else { top };
                if self.clients.len() >= 64
                    || (!is_inherited_blank
                        && (!net.permits(&url)
                            || !matches!(url.scheme.as_str(), "http" | "https")
                            || !matches!(effective_top.scheme.as_str(), "http" | "https")))
                {
                    return Reply::default().encode();
                }
                let key = partition_key(&effective_top, &url);
                let sub = Subscriber {
                    url,
                    inbox: Arc::default(),
                    areas: [self.session.area(&key), profile.area(&key)],
                };
                for area in &sub.areas {
                    area.subscribe(&sub.inbox);
                }
                self.next = self.next.wrapping_add(1);
                let reply = sub.answer(self.next, true, true);
                self.clients.insert(self.next, sub);
                reply
            }
            Action::Poll(id) => {
                let Some(sub) = self.clients.get(&id) else {
                    return Reply::default().encode();
                };
                sub.answer(id, true, false)
            }
            Action::Edit(id, url, persistent, key, new) => {
                let Some(sub) = self.clients.get(&id) else {
                    return Reply::default().encode();
                };
                let accepted = sub.url.same_origin(&url)
                    && sub.areas[persistent as usize]
                        .edit(&sub.inbox, &url, persistent, key, new)
                        .is_ok();
                sub.answer(id, accepted, false)
            }
            Action::Close(id) => {
                self.clients.remove(&id);
                Reply::default()
            }
        };
        answer.encode()
    }
}
pub(super) struct Replica {
    last_poll: std::cell::Cell<std::time::Instant>,
    host: Renderer,
    id: u64,
}
impl Replica {
    pub(super) fn open(host: &Renderer, url: &Url, state: &State) -> Option<Self> {
        let reply: Reply = host
            .peer
            .request(
                Service::Storage,
                &(host.document, Action::Open(url.clone())),
            )
            .ok()?;
        if !reply.accepted {
            return None;
        }
        let link = Self {
            last_poll: std::cell::Cell::new(std::time::Instant::now()),
            host: host.clone(),
            id: reply.id,
        };
        link.apply(state, reply).ok()?;
        Some(link)
    }
    fn apply(&self, state: &State, reply: Reply) -> Result<(), ()> {
        if self.id != reply.id {
            return Err(());
        }
        let fresh = reply.values.is_some();
        if let Some((session, local)) = reply.values {
            for (area, rows) in [(&state.session, session), (&state.local, local)] {
                let mut data = area.bucket.lock().unwrap_or_else(|e| e.into_inner());
                data.bytes = rows.iter().map(|(k, v)| k.len() + v.len()).sum();
                data.values = rows.into_iter().collect();
            }
        }
        for m in reply.changes {
            if !fresh {
                let url = Url::parse(&m.url).map_err(|_| ())?;
                state.area(m.persistent).edit(
                    &state.inbox,
                    &url,
                    m.persistent,
                    m.key.clone(),
                    m.new.clone(),
                )?;
            }
            state
                .inbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Arc::new(m));
        }
        reply.accepted.then_some(()).ok_or(())
    }
    fn call(&self, action: Action) -> Result<Reply, ()> {
        self.host
            .peer
            .request(Service::Storage, &(self.host.document, action))
            .map_err(|_| ())
    }
    // A long-running script may read its storage repeatedly without
    // yielding. Poll periodically instead of one RPC per property read.
    pub(super) fn refresh_if_needed(&self, state: &State) {
        if self.last_poll.get().elapsed() >= std::time::Duration::from_millis(8) {
            self.poll(state);
        }
    }
    pub(super) fn poll(&self, state: &State) {
        self.last_poll.set(std::time::Instant::now());
        if let Ok(reply) = self.call(Action::Poll(self.id)) {
            let _ = self.apply(state, reply);
        }
    }
    pub(super) fn edit(
        &self,
        state: &State,
        url: &Url,
        persistent: bool,
        key: Option<&String>,
        new: Option<&String>,
    ) -> Result<(), ()> {
        if key.map_or(0, String::len) + new.map_or(0, String::len) > QUOTA {
            return Err(());
        }
        let reply = self.call(Action::Edit(
            self.id,
            url.clone(),
            persistent,
            key.cloned(),
            new.cloned(),
        ))?;
        self.apply(state, reply)
    }
}
impl Drop for Replica {
    fn drop(&mut self) {
        let _ = self.call(Action::Close(self.id));
    }
}
