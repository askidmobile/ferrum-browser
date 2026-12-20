//! HTTP/2 client (RFC 9113).
pub(crate) mod hpack;
mod session;
pub(crate) use session::validate_fields;
mod tables;
use crate::{
    HttpClient, HttpRequest, HttpResponse,
    flights::Flights,
    http1::{Fields, Head},
    transport::Stream,
};
use ferrum_platform::{SocketWaiter, SocketWaker};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const MAX_POOLED: usize = 36;
const MAX_CONNS_PER_ORIGIN: usize = 3;
const LOW_STREAMS_THRESHOLD: usize = 16;
const EXPAND_BACKOFF: Duration = Duration::from_secs(5);
const MAX_WAITING: usize = 256;
const MAX_ACTIVE: usize = 32;
pub(super) const PEER_STREAMS_UNKNOWN: usize = usize::MAX;
pub(super) const PEER_STREAMS_UNLIMITED: usize = usize::MAX - 1;

#[derive(Default)]
struct OriginSessions {
    handles: Vec<Handle>,
    expand_after: Option<Instant>,
}

#[derive(Default, Clone)]
pub struct Http2Pool {
    sessions: Arc<Mutex<HashMap<String, OriginSessions>>>,
    connecting: Flights,
}

#[derive(Clone)]
struct Handle {
    jobs: mpsc::SyncSender<Job>,
    waker: SocketWaker,
    open: Arc<AtomicBool>,
    in_flight: Arc<AtomicUsize>,
    peer_max_streams: Arc<AtomicUsize>,
    used: Instant,
    tls: Option<String>,
}

struct InFlightGuard(Arc<AtomicUsize>);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Lease {
    handle: Handle,
    _guard: InFlightGuard,
}

impl Lease {
    fn acquire(handle: Handle) -> Self {
        handle.in_flight.fetch_add(1, Ordering::AcqRel);
        let guard = InFlightGuard(Arc::clone(&handle.in_flight));
        Self {
            handle,
            _guard: guard,
        }
    }
}

enum Lookup {
    Ready(Lease),
    OpenFirst,
    OpenExtra(usize),
}

pub(crate) enum Negotiated {
    Http1(Stream),
    Http2(HttpResponse),
}

enum Failure {
    NotSent(String),
    Retryable(String),
    Failed(String),
}
type Reply = Result<(Head, Vec<u8>), Failure>;
struct Job {
    method: String,
    headers: Vec<u8>,
    payload: Vec<u8>,
    deadline: Instant,
    tx: crate::progress::multiplex::Sender<Reply>,
}
impl Job {
    fn fail(self, why: &str) {
        self.tx.send(Err(Failure::Failed(why.to_string())));
    }
    fn retryable(self, why: &str) {
        self.tx.send(Err(Failure::Retryable(why.to_string())));
    }
    fn not_sent(self, why: &str) {
        self.tx.send(Err(Failure::NotSent(why.to_string())));
    }
}

pub(crate) fn fields(client: &HttpClient, req: &HttpRequest) -> Result<Fields, String> {
    let mut headers = vec![
        (":method".into(), req.method.clone()),
        (":scheme".into(), req.url.scheme.clone()),
        (":authority".into(), req.url.host_header()),
        (":path".into(), req.url.request_target()),
    ];
    headers.extend(client.request_fields(req)?);
    Ok(headers)
}

impl Http2Pool {
    fn lookup(&self, key: &str) -> Result<Lookup, String> {
        let mut pool = self.sessions.lock().map_err(|_| "HTTP/2 pool closed")?;
        let Some(entry) = pool.get_mut(key) else {
            return Ok(Lookup::OpenFirst);
        };
        entry.handles.retain(|h| h.open.load(Ordering::Acquire));
        if entry.handles.is_empty() {
            pool.remove(key);
            return Ok(Lookup::OpenFirst);
        }
        let mut best_idx = 0;
        let mut best_load = usize::MAX;
        let mut best_cap = MAX_ACTIVE;
        let mut low_peer = false;
        for (i, h) in entry.handles.iter().enumerate() {
            let load = h.in_flight.load(Ordering::Acquire);
            let peer_max = h.peer_max_streams.load(Ordering::Acquire);
            let cap = if peer_max >= MAX_ACTIVE {
                MAX_ACTIVE
            } else {
                peer_max.max(1)
            };
            if (1..=LOW_STREAMS_THRESHOLD).contains(&peer_max) {
                low_peer = true;
            }
            if load < best_load {
                best_idx = i;
                best_load = load;
                best_cap = cap;
            }
        }
        let now = Instant::now();
        let can_expand = entry.expand_after.is_none_or(|until| now >= until);
        // When a peer advertises a low SETTINGS_MAX_CONCURRENT_STREAMS (e.g. <= 16)
        // and all active H2 connections for this origin are saturated, open an
        // additional pooled connection (up to MAX_CONNS_PER_ORIGIN) so image/asset
        // bursts do not serialize into tiny waves.
        if best_load >= best_cap
            && low_peer
            && can_expand
            && entry.handles.len() < MAX_CONNS_PER_ORIGIN
        {
            return Ok(Lookup::OpenExtra(entry.handles.len()));
        }
        entry.handles[best_idx].used = now;
        Ok(Lookup::Ready(Lease::acquire(entry.handles[best_idx].clone())))
    }

    /// Fallback to an existing healthy session when optional pool expansion
    /// fails (e.g. peer enforces a per-client connection cap), and apply a
    /// short cooldown before attempting expansion again.
    fn fallback_lease(&self, key: &str) -> Result<Option<Lease>, String> {
        let mut pool = self.sessions.lock().map_err(|_| "HTTP/2 pool closed")?;
        let Some(entry) = pool.get_mut(key) else {
            return Ok(None);
        };
        entry.handles.retain(|h| h.open.load(Ordering::Acquire));
        if entry.handles.is_empty() {
            pool.remove(key);
            return Ok(None);
        }
        let now = Instant::now();
        entry.expand_after = Some(now + EXPAND_BACKOFF);
        let best = entry
            .handles
            .iter_mut()
            .min_by_key(|h| h.in_flight.load(Ordering::Acquire))
            .unwrap();
        best.used = now;
        Ok(Some(Lease::acquire(best.clone())))
    }

    fn install(
        &self,
        key: &str,
        expected_slot: usize,
        stream: Stream,
        timeout: Duration,
    ) -> Result<Lease, String> {
        let mut pool = self.sessions.lock().map_err(|_| "HTTP/2 pool closed")?;
        pool.retain(|_, entry| {
            entry.handles.retain(|h| h.open.load(Ordering::Acquire));
            !entry.handles.is_empty()
        });
        // A slow handshake may have outlived the bounded wait below.
        if let Some(entry) = pool.get_mut(key)
            && (entry.handles.len() > expected_slot || entry.handles.len() >= MAX_CONNS_PER_ORIGIN)
        {
            let best = entry
                .handles
                .iter_mut()
                .min_by_key(|h| h.in_flight.load(Ordering::Acquire))
                .unwrap();
            best.used = Instant::now();
            return Ok(Lease::acquire(best.clone()));
        }
        let total: usize = pool.values().map(|e| e.handles.len()).sum();
        if total >= MAX_POOLED {
            let victim = pool
                .iter()
                .flat_map(|(k, entry)| {
                    entry
                        .handles
                        .iter()
                        .enumerate()
                        .map(move |(idx, h)| (k.clone(), idx, h.used))
                })
                .min_by_key(|(_, _, used)| *used);
            if let Some((old_key, old_idx, _)) = victim
                && let Some(entry) = pool.get_mut(&old_key)
            {
                entry.handles.swap_remove(old_idx);
                if entry.handles.is_empty() {
                    pool.remove(&old_key);
                }
            }
        }
        let (waiter, waker) = SocketWaiter::new().map_err(|e| e.to_string())?;
        let (jobs, rx) = mpsc::sync_channel(MAX_WAITING);
        let open = Arc::new(AtomicBool::new(true));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peer_max_streams = Arc::new(AtomicUsize::new(PEER_STREAMS_UNKNOWN));
        let handle = Handle {
            jobs,
            waker,
            open: open.clone(),
            in_flight,
            peer_max_streams: peer_max_streams.clone(),
            used: Instant::now(),
            tls: stream.summary(),
        };
        std::thread::Builder::new()
            .name("ferrum-h2".into())
            .spawn(move || session::drive(stream, rx, waiter, open, peer_max_streams, timeout))
            .map_err(|e| e.to_string())?;
        let lease = Lease::acquire(handle.clone());
        let entry = pool.entry(key.to_owned()).or_default();
        entry.expand_after = None;
        entry.handles.push(handle);
        Ok(lease)
    }

    /// Share the first TCP/TLS negotiation within an origin and top-level
    /// site. Never hold the pool lock over DNS, a handshake or a response.
    pub(crate) fn exchange(
        &self,
        client: &HttpClient,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<Negotiated, String> {
        let key = client.connection_key(req);
        let mut retry =
            req.body.is_none() && !req.stream_body && matches!(req.method.as_str(), "GET" | "HEAD");
        loop {
            let lease = match self.lookup(&key)? {
                Lookup::Ready(l) => l,
                Lookup::OpenFirst => {
                    let delay = client.connect_timeout.min(Duration::from_millis(1400));
                    let _opening =
                        self.connecting
                            .enter(&key, delay, || client.request_cancelled(req));
                    if client.request_cancelled(req) {
                        return Err("Request cancelled".into());
                    }
                    match self.lookup(&key)? {
                        Lookup::Ready(l) => l,
                        Lookup::OpenFirst | Lookup::OpenExtra(_) => {
                            let stream = client.open_stream(req, true)?;
                            // Plain HTTP/2 is only reached with explicit prior knowledge.
                            if let Stream::Secure(tls) = &stream
                                && tls.negotiated_protocol() != b"h2"
                            {
                                return Ok(Negotiated::Http1(stream));
                            }
                            retry = false;
                            self.install(&key, 0, stream, client.read_timeout)?
                        }
                    }
                }
                Lookup::OpenExtra(slot) => {
                    let flight_key = format!("{key}\0h2-slot-{slot}");
                    let delay = client.connect_timeout.min(Duration::from_millis(1400));
                    let opening = self.connecting.enter(&flight_key, delay, || {
                        client.request_cancelled(req)
                    });
                    if client.request_cancelled(req) {
                        return Err("Request cancelled".into());
                    }
                    match self.lookup(&key)? {
                        Lookup::Ready(l) => l,
                        Lookup::OpenExtra(new_slot) if new_slot == slot && opening.is_some() => {
                            match client.open_stream(req, true) {
                                Ok(stream) => {
                                    if let Stream::Secure(tls) = &stream
                                        && tls.negotiated_protocol() != b"h2"
                                    {
                                        return Ok(Negotiated::Http1(stream));
                                    }
                                    retry = false;
                                    match self.install(&key, new_slot, stream, client.read_timeout) {
                                        Ok(lease) => lease,
                                        Err(err) => {
                                            if client.request_cancelled(req) {
                                                return Err("Request cancelled".into());
                                            }
                                            if let Some(existing) = self.fallback_lease(&key)? {
                                                existing
                                            } else {
                                                return Err(err);
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    if client.request_cancelled(req) {
                                        return Err("Request cancelled".into());
                                    }
                                    if let Some(existing) = self.fallback_lease(&key)? {
                                        existing
                                    } else {
                                        return Err(err);
                                    }
                                }
                            }
                        }
                        Lookup::OpenFirst | Lookup::OpenExtra(_) => continue,
                    }
                }
            };
            if client.request_cancelled(req) {
                return Err("Request cancelled".into());
            }
            match lease.handle.send(client, req, start) {
                Ok(response) => return Ok(Negotiated::Http2(response)),
                Err(Failure::NotSent(_)) if retry => {
                    // The idle worker died with this job still in its queue.
                    retry = false;
                    lease.handle.open.store(false, Ordering::Release);
                }
                Err(Failure::Retryable(_)) if retry => {
                    // RFC 9113 §8.7: an idempotent bodyless GET/HEAD sent on a reused
                    // pooled session that died or refused the stream before delivering
                    // any response headers is safe to retry once on a fresh connection.
                    retry = false;
                    lease.handle.open.store(false, Ordering::Release);
                }
                Err(Failure::Failed(e) | Failure::Retryable(e) | Failure::NotSent(e)) => {
                    return Err(e);
                }
            }
        }
    }
}

impl Handle {
    fn send(
        &self,
        client: &HttpClient,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<HttpResponse, Failure> {
        let headers = fields(client, req)
            .and_then(|f| hpack::encode(&f))
            .map_err(Failure::Failed)?;
        let (tx, rx) = crate::progress::multiplex::channel(req);
        let timeout = client
            .read_timeout
            .clamp(Duration::from_millis(50), Duration::from_secs(120));
        let job = Job {
            method: req.method.clone(),
            headers,
            payload: req.body.clone().unwrap_or_default(),
            deadline: Instant::now() + timeout,
            tx,
        };
        match self.jobs.try_send(job) {
            Ok(()) => {
                self.waker.wake();
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(Failure::NotSent("HTTP/2 connection closed".into()));
            }
            Err(mpsc::TrySendError::Full(_)) => {
                return Err(Failure::Failed("HTTP/2 connection saturated".into()));
            }
        }
        // Stream idle timeouts are enforced by the worker. Bound the total
        // lifetime as well even if a peer sends just enough data to keep going.
        let wait_res = rx.wait(
            client,
            req,
            self.tls.as_deref(),
            start,
            Instant::now() + timeout.saturating_mul(8),
            "HTTP/2 connection ended before response",
        );
        let (result, sent) = match wait_res {
            Ok(pair) => pair,
            Err(e) => {
                // Wake the H2 worker immediately so abandoned/cancelled streams
                // send RST_STREAM(CANCEL) without waiting for a poll timeout.
                self.waker.wake();
                return Err(Failure::Failed(e));
            }
        };
        let (head, bytes) = result?;
        client
            .finish_multiplexed(req, head, bytes, self.tls.clone(), start, sent)
            .map_err(Failure::Failed)
    }
}
