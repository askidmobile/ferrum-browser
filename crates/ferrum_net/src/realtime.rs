//! Bounded network workers for long-lived connections. These must never
//! occupy the page loader pool. Dropping the owning document interrupts
//! outstanding socket reads and reconnect waits.
mod accept;
pub use accept::websocket_accept;
mod event_source;
mod websocket;
use crate::{CspPolicy, HttpClient, Url};
use std::net::{Shutdown, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

const MAX_WORKERS: usize = 64;
const MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESSAGES: usize = 256;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub enum Kind {
    WebSocket(Vec<String>),
    EventSource { with_credentials: bool },
}

#[derive(Debug)]
pub struct Request {
    pub url: Url,
    pub origin: Url,
    pub csp: Option<CspPolicy>,
    pub kind: Kind,
}

#[derive(Debug)]
pub enum Event {
    Open {
        protocol: String,
    },
    Message {
        event: String,
        data: String,
        id: String,
        origin: String,
    },
    Binary(Vec<u8>),
    Retrying,
    Closed {
        code: u16,
        reason: String,
    },
    Failed,
}
impl Event {
    fn cost(&self) -> usize {
        match self {
            Self::Message {
                event,
                data,
                id,
                origin,
            } => event.len() + data.len() + id.len() + origin.len(),
            Self::Binary(bytes) => bytes.len(),
            _ => 0,
        }
    }
}

enum Command {
    Send { binary: bool, bytes: Vec<u8> },
    Close(Option<u16>, String),
}

#[derive(Default)]
struct Shared {
    socket: Mutex<Option<TcpStream>>,
    stopped: AtomicBool,
    inbound: AtomicUsize,
    outbound: AtomicUsize,
}
impl Shared {
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Ok(mut socket) = self.socket.lock()
            && let Some(tcp) = socket.take()
        {
            let _ = tcp.shutdown(Shutdown::Both);
        }
    }
}

enum Endpoint {
    Local(LocalConnection),
    Remote(crate::broker::RemoteConnection),
}

pub struct Connection(Endpoint);

impl Connection {
    pub fn start(client: HttpClient, request: Request) -> Result<Self, String> {
        if let Some(remote) = &client.renderer {
            return Ok(Self(Endpoint::Remote(
                crate::broker::RemoteConnection::start(remote, request)?,
            )));
        }
        Ok(Self(Endpoint::Local(LocalConnection::start(
            client, request,
        )?)))
    }
    pub fn poll(&self) -> Option<Event> {
        match &self.0 {
            Endpoint::Local(c) => c.poll(),
            Endpoint::Remote(c) => c.poll(),
        }
    }
    pub fn buffered(&self) -> usize {
        match &self.0 {
            Endpoint::Local(c) => c.buffered(),
            Endpoint::Remote(c) => c.buffered(),
        }
    }
    pub fn send(&self, binary: bool, bytes: Vec<u8>) -> bool {
        if bytes.len() > MAX_QUEUED_BYTES {
            return false;
        }
        match &self.0 {
            Endpoint::Local(c) => c.send(binary, bytes),
            Endpoint::Remote(c) => c.send(binary, bytes),
        }
    }
    pub fn close(&self, code: Option<u16>, reason: String) {
        match &self.0 {
            Endpoint::Local(c) => c.close(code, reason),
            Endpoint::Remote(c) => c.close(code, reason),
        }
    }
}

struct LocalConnection {
    rx: mpsc::Receiver<Event>,
    tx: mpsc::SyncSender<Command>,
    shared: Arc<Shared>,
}

fn reserve(queue: &AtomicUsize, size: usize) -> bool {
    queue
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            n.checked_add(size)
                .filter(|&total| total <= MAX_QUEUED_BYTES)
        })
        .is_ok()
}

impl LocalConnection {
    pub fn start(client: HttpClient, request: Request) -> Result<Self, String> {
        if ACTIVE
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_WORKERS).then_some(n + 1)
            })
            .is_err()
        {
            return Err("Too many live connections".into());
        }
        let (tx, commands) = mpsc::sync_channel(MAX_MESSAGES);
        let (events, rx) = mpsc::sync_channel(MAX_MESSAGES);
        let shared = Arc::new(Shared::default());
        let worker = Worker {
            client,
            commands,
            events,
            shared: shared.clone(),
        };
        std::thread::Builder::new()
            .name("ferrum-stream".into())
            .spawn(move || {
                let result = match &request.kind {
                    Kind::WebSocket(protocols) => websocket::run(&worker, &request, protocols),
                    Kind::EventSource { with_credentials } => {
                        event_source::run(&worker, &request, *with_credentials)
                    }
                };
                if result.is_err() && !worker.stopped() {
                    let _ = worker.emit(Event::Failed);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { tx, rx, shared })
    }

    pub fn poll(&self) -> Option<Event> {
        match self.rx.try_recv() {
            Ok(evt) => {
                self.shared.inbound.fetch_sub(evt.cost(), Ordering::AcqRel);
                Some(evt)
            }
            Err(mpsc::TryRecvError::Disconnected) => Some(Event::Failed),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    pub fn buffered(&self) -> usize {
        self.shared.outbound.load(Ordering::Acquire)
    }

    pub fn send(&self, binary: bool, bytes: Vec<u8>) -> bool {
        let size = bytes.len();
        if self.shared.stopped.load(Ordering::Acquire) || !reserve(&self.shared.outbound, size) {
            return false;
        }
        if self.tx.try_send(Command::Send { binary, bytes }).is_err() {
            self.shared.outbound.fetch_sub(size, Ordering::AcqRel);
            return false;
        }
        true
    }

    pub fn close(&self, code: Option<u16>, reason: String) {
        if self.tx.try_send(Command::Close(code, reason)).is_err() {
            self.shared.stop();
        }
    }
}

impl Drop for LocalConnection {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

struct Worker {
    client: HttpClient,
    commands: mpsc::Receiver<Command>,
    events: mpsc::SyncSender<Event>,
    shared: Arc<Shared>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.stop();
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Worker {
    fn stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }
    fn emit(&self, event: Event) -> Result<(), String> {
        let size = event.cost();
        if self.stopped() || !reserve(&self.shared.inbound, size) {
            return Err("Receive queue full".into());
        }
        // Back pressure while a busy document is processing earlier messages.
        self.events
            .send(event)
            .map_err(|_| "Document closed".to_owned())
    }
    fn check(&self) -> Result<(), String> {
        if self.stopped() {
            Err("Stream cancelled".into())
        } else {
            Ok(())
        }
    }
    fn tcp(&self, url: &Url) -> Result<TcpStream, String> {
        self.check()?;
        let tcp = self.client.connect_tcp(url, || self.stopped())?;
        let mut slot = self.shared.socket.lock().map_err(|_| "Stream closed")?;
        self.check()?;
        *slot = Some(tcp.try_clone().map_err(|e| e.to_string())?);
        Ok(tcp)
    }
    fn release(&self) {
        if let Ok(mut slot) = self.shared.socket.lock() {
            slot.take();
        }
    }
    fn upgrade(&self, url: &mut Url) {
        if url.scheme == "http" && self.client.hsts.should_upgrade_to_https(&url.host) {
            url.scheme = "https".into();
            if url.port == Some(80) {
                url.port = None;
            }
        }
    }
}
